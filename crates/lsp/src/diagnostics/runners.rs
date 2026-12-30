//! Individual compiler and static linter subprocess runners.

use std::collections::HashSet;
use std::path::Path;

use krakozhia_protocol::lsp::StaticDiagnostic;

use super::parsers;
use crate::config::LspConfig;
use crate::diagnostics::filter_by_ext;
use crate::process::{CommandOutput, run_command_bounded};

const MAX_DIAG_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIAG_STDERR_BYTES: usize = 256 * 1024;

pub(super) struct RunnerContext<'a> {
    pub cfg: &'a LspConfig,
    pub repo_dir: &'a Path,
    pub canon_repo: Option<&'a Path>,
}

enum ExecResult {
    Ran(CommandOutput),
    NotFound,
    OtherFailure,
}

#[derive(Clone, Copy)]
enum OutputCapture {
    None,
    Stdout,
    Stderr,
    Both,
}

type FileLinterParser = fn(&str, &Path, Option<&Path>) -> Vec<StaticDiagnostic>;
type ProjectLinterParser = fn(&str, &Path, &Path, Option<&Path>) -> Vec<StaticDiagnostic>;

impl RunnerContext<'_> {
    async fn parse_in_blocking<F>(&self, out: &mut Vec<StaticDiagnostic>, f: F)
    where
        F: FnOnce(&Path, Option<&Path>) -> Vec<StaticDiagnostic> + Send + 'static,
    {
        let repo_dir = self.repo_dir.to_path_buf();
        let canon_repo = self.canon_repo.map(Path::to_path_buf);
        let parsed = tokio::task::spawn_blocking(move || f(&repo_dir, canon_repo.as_deref()))
            .await
            .unwrap_or_default();
        out.extend(parsed);
    }

    async fn parse_project_stdout(
        &self,
        project_root: &Path,
        stdout: Vec<u8>,
        parser: ProjectLinterParser,
        out: &mut Vec<StaticDiagnostic>,
    ) {
        let base_dir = project_root.to_path_buf();
        self.parse_in_blocking(out, move |repo_dir, canon_repo| {
            let text = String::from_utf8_lossy(&stdout);
            parser(&text, &base_dir, repo_dir, canon_repo)
        })
        .await;
    }
}

pub(super) struct FileLinterSpec<'a> {
    pub program: &'a str,
    pub prefix_args: Vec<String>,
    pub files: &'a [String],
    pub parse_stderr: bool,
    pub parser: FileLinterParser,
}

pub(super) struct NodeInstallCommand {
    pub program: &'static str,
    pub args: Vec<String>,
}

pub(super) async fn run_file_linter(
    ctx: &RunnerContext<'_>,
    spec: FileLinterSpec<'_>,
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let mut args = spec.prefix_args;
    push_safe_rel_paths(&mut args, spec.files);
    let capture = if spec.parse_stderr {
        OutputCapture::Stderr
    } else {
        OutputCapture::Stdout
    };
    if let ExecResult::Ran(output) = exec_optional(
        spec.program,
        &args,
        ctx.repo_dir,
        &[],
        ctx.cfg.diagnostic_timeout,
        capture,
        warnings,
    )
    .await
    {
        if spec.parse_stderr && output.stderr_truncated {
            warnings.push(format!("{} stderr truncated", spec.program));
        } else if !spec.parse_stderr && output.stdout_truncated {
            warnings.push(format!("{} output truncated at 8 MiB", spec.program));
        }
        let raw_bytes = if spec.parse_stderr {
            output.stderr
        } else {
            output.stdout
        };
        let parser = spec.parser;
        ctx.parse_in_blocking(out, move |repo_dir, canon_repo| {
            let raw = String::from_utf8_lossy(&raw_bytes);
            parser(&raw, repo_dir, canon_repo)
        })
        .await;
    }
}

pub(super) async fn run_cargo_clippy(
    ctx: &RunnerContext<'_>,
    ws_dir: &Path,
    project_root: &Path,
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    // Keep warnings at warning level so untouched files only report compiler errors.
    let args = vec![
        "clippy".to_string(),
        "--workspace".to_string(),
        "--all-targets".to_string(),
        "--message-format=json".to_string(),
    ];
    let envs = ctx.cfg.cargo_env(ws_dir);
    if let ExecResult::Ran(output) = exec_optional(
        "cargo",
        &args,
        project_root,
        &envs,
        ctx.cfg.diagnostic_timeout,
        OutputCapture::Stdout,
        warnings,
    )
    .await
    {
        if output.stdout_truncated {
            warnings.push("cargo clippy output truncated at 8 MiB".to_string());
        }
        ctx.parse_project_stdout(
            project_root,
            output.stdout,
            parsers::parse_cargo_clippy_json,
            out,
        )
        .await;
    }
}

struct AsyncTempDir(Option<tempfile::TempDir>);

impl AsyncTempDir {
    fn path(&self) -> &Path {
        self.0.as_ref().expect("temp dir still owned").path()
    }

    fn take(&mut self) -> Option<tempfile::TempDir> {
        self.0.take()
    }

    async fn cleanup(mut self) {
        if let Some(dir) = self.0.take() {
            let _ = tokio::task::spawn_blocking(move || drop(dir)).await;
        }
    }
}

impl Drop for AsyncTempDir {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || drop(dir));
            } else {
                drop(dir);
            }
        }
    }
}

struct GolangciReportOutcome {
    diagnostics: Vec<StaticDiagnostic>,
    warning: Option<String>,
}

struct GoCheckBins<'a> {
    golangci_bin: &'a str,
    go_bin: &'a str,
    temp_root: &'a Path,
}

pub(super) async fn run_go_checks(
    ctx: &RunnerContext<'_>,
    project_root: &Path,
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let temp_root = std::env::temp_dir();
    let bins = GoCheckBins {
        golangci_bin: "golangci-lint",
        go_bin: "go",
        temp_root: &temp_root,
    };
    run_go_checks_with_bins(ctx, project_root, &bins, out, warnings).await;
}

async fn run_go_checks_with_bins(
    ctx: &RunnerContext<'_>,
    project_root: &Path,
    bins: &GoCheckBins<'_>,
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let envs = ctx.cfg.go_env();
    let temp_root = bins.temp_root.to_path_buf();
    let mut report_dir = match tokio::task::spawn_blocking(move || {
        tempfile::Builder::new()
            .prefix("krakozhia-golangci-")
            .tempdir_in(&temp_root)
    })
    .await
    {
        Ok(Ok(dir)) => AsyncTempDir(Some(dir)),
        Ok(Err(err)) => {
            warnings.push(format!(
                "failed to create temp dir for golangci-lint report: {err}"
            ));
            return;
        }
        Err(err) => {
            warnings.push(format!(
                "failed to create temp dir for golangci-lint report: {err}"
            ));
            return;
        }
    };
    let report_path = report_dir.path().join("report.json");
    let lint_args = vec![
        "run".to_string(),
        "--output.json.path".to_string(),
        report_path.to_string_lossy().into_owned(),
        "--output.text.path=".to_string(),
        "--show-stats=false".to_string(),
    ];
    match exec_optional(
        bins.golangci_bin,
        &lint_args,
        project_root,
        &envs,
        ctx.cfg.diagnostic_timeout,
        OutputCapture::Stderr,
        warnings,
    )
    .await
    {
        ExecResult::Ran(output) => {
            let owned_dir = report_dir.take();
            let base_dir = project_root.to_path_buf();
            let repo_dir = ctx.repo_dir.to_path_buf();
            let canon_repo = ctx.canon_repo.map(Path::to_path_buf);
            let outcome = tokio::task::spawn_blocking(move || {
                let res = read_golangci_report(
                    &report_path,
                    &output,
                    &base_dir,
                    &repo_dir,
                    canon_repo.as_deref(),
                    MAX_DIAG_STDOUT_BYTES,
                );
                drop(owned_dir);
                res
            })
            .await;
            match outcome {
                Ok(parsed) => {
                    out.extend(parsed.diagnostics);
                    if let Some(warning) = parsed.warning {
                        warnings.push(warning);
                    }
                }
                Err(err) => {
                    warnings.push(format!("failed to read golangci-lint JSON report: {err}"));
                }
            }
        }
        ExecResult::NotFound => {
            report_dir.cleanup().await;
            let vet_args = vec!["vet".to_string(), "-json".to_string(), "./...".to_string()];
            if let ExecResult::Ran(output) = exec_optional(
                bins.go_bin,
                &vet_args,
                project_root,
                &envs,
                ctx.cfg.diagnostic_timeout,
                OutputCapture::Stdout,
                warnings,
            )
            .await
            {
                if output.stdout_truncated {
                    warnings.push("go vet output truncated at 8 MiB".to_string());
                }
                ctx.parse_project_stdout(
                    project_root,
                    output.stdout,
                    parsers::parse_go_vet_json,
                    out,
                )
                .await;
            }
        }
        ExecResult::OtherFailure => {
            report_dir.cleanup().await;
        }
    }
}

fn read_golangci_report(
    report_path: &Path,
    output: &CommandOutput,
    base_dir: &Path,
    repo_dir: &Path,
    canon_repo: Option<&Path>,
    max_bytes: usize,
) -> GolangciReportOutcome {
    use std::io::Read as _;

    let file = match std::fs::File::open(report_path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let warning = match output.exit_code {
                Some(code) if code != 0 => {
                    let stderr_text = String::from_utf8_lossy(&output.stderr);
                    let detail = stderr_text
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .map(|line| krakozhia_protocol::sanitize_inline(line, Some(200)))
                        .unwrap_or_default();
                    if detail.is_empty() {
                        Some(format!(
                            "golangci-lint exited with status {code} without writing JSON report"
                        ))
                    } else {
                        Some(format!(
                            "golangci-lint exited with status {code} without writing JSON report: {detail}"
                        ))
                    }
                }
                Some(_) | None => None,
            };
            return GolangciReportOutcome {
                diagnostics: Vec::new(),
                warning,
            };
        }
        Err(err) => {
            return GolangciReportOutcome {
                diagnostics: Vec::new(),
                warning: Some(format!("failed to read golangci-lint JSON report: {err}")),
            };
        }
    };

    let limit = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    if let Err(err) = file.take(limit).read_to_end(&mut bytes) {
        return GolangciReportOutcome {
            diagnostics: Vec::new(),
            warning: Some(format!("failed to read golangci-lint JSON report: {err}")),
        };
    }
    if bytes.len() > max_bytes {
        return GolangciReportOutcome {
            diagnostics: Vec::new(),
            warning: Some("golangci-lint output truncated at 8 MiB".to_string()),
        };
    }
    let text = String::from_utf8_lossy(&bytes);
    match parsers::parse_golangci_lint_json(&text, base_dir, repo_dir, canon_repo) {
        Ok(diagnostics) => GolangciReportOutcome {
            diagnostics,
            warning: None,
        },
        Err(err) => GolangciReportOutcome {
            diagnostics: Vec::new(),
            warning: Some(format!("golangci-lint JSON parse failed: {err}")),
        },
    }
}

/// Inspects lockfiles and `node_modules` synchronously; callers run this in `spawn_blocking`.
pub(super) fn plan_node_install_command(
    repo_dir: &Path,
    project_root: &Path,
    modified_lockfiles: &HashSet<String>,
) -> Option<NodeInstallCommand> {
    let rel_root = project_root
        .strip_prefix(repo_dir)
        .ok()
        .map(crate::workspace::paths::path_to_posix)
        .unwrap_or_default();
    let lock_path = |name: &str| {
        if rel_root.is_empty() {
            name.to_string()
        } else {
            format!("{rel_root}/{name}")
        }
    };
    let has_nm = project_root.join("node_modules").is_dir();
    if project_root.join("pnpm-lock.yaml").is_file() {
        if has_nm && !modified_lockfiles.contains(&lock_path("pnpm-lock.yaml")) {
            return None;
        }
        Some(NodeInstallCommand {
            program: "pnpm",
            args: vec![
                "install".to_string(),
                "--frozen-lockfile".to_string(),
                "--ignore-scripts".to_string(),
                "--ignore-pnpmfile".to_string(),
                "--prefer-offline".to_string(),
            ],
        })
    } else if project_root.join("package-lock.json").is_file() {
        if has_nm && !modified_lockfiles.contains(&lock_path("package-lock.json")) {
            return None;
        }
        Some(NodeInstallCommand {
            program: "npm",
            args: vec!["ci".to_string(), "--ignore-scripts".to_string()],
        })
    } else {
        None
    }
}

pub(super) async fn run_node_install(
    ctx: &RunnerContext<'_>,
    project_root: &Path,
    cmd: &NodeInstallCommand,
    warnings: &mut Vec<String>,
) {
    let envs = ctx.cfg.pnpm_env();
    if let ExecResult::Ran(output) = exec_optional(
        cmd.program,
        &cmd.args,
        project_root,
        &envs,
        ctx.cfg.diagnostic_timeout,
        OutputCapture::None,
        warnings,
    )
    .await
        && output.exit_code != Some(0)
    {
        warnings.push(format!(
            "{} dependency install failed with exit code {:?}",
            cmd.program, output.exit_code
        ));
    }
}

pub(super) async fn run_tsc(
    ctx: &RunnerContext<'_>,
    project_root: &Path,
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let args = vec![
        "--noEmit".to_string(),
        "--pretty".to_string(),
        "false".to_string(),
    ];
    if let ExecResult::Ran(output) = exec_optional(
        "tsc",
        &args,
        project_root,
        &[],
        ctx.cfg.diagnostic_timeout,
        OutputCapture::Stdout,
        warnings,
    )
    .await
    {
        if output.stdout_truncated {
            warnings.push("tsc output truncated at 8 MiB".to_string());
        }
        ctx.parse_project_stdout(project_root, output.stdout, parsers::parse_tsc_output, out)
            .await;
    }
}

pub(super) async fn run_clang_tidy(
    ctx: &RunnerContext<'_>,
    compile_db_dir: &Path,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    // Do not insert `--` before source files because clang-tidy treats trailing arguments as compiler flags.
    let mut args = vec![format!("-p={}", compile_db_dir.display())];
    let units = filter_by_ext(files, &["c", "cc", "cpp", "cxx"]);
    if units.is_empty() {
        return;
    }
    push_safe_rel_paths(&mut args, &units);
    if let ExecResult::Ran(output) = exec_optional(
        "clang-tidy",
        &args,
        ctx.repo_dir,
        &[],
        ctx.cfg.diagnostic_timeout,
        OutputCapture::Both,
        warnings,
    )
    .await
    {
        if output.stdout_truncated || output.stderr_truncated {
            warnings.push("clang-tidy output truncated".to_string());
        }
        let stdout_bytes = output.stdout;
        let stderr_bytes = output.stderr;
        ctx.parse_in_blocking(out, move |repo_dir, canon_repo| {
            let stdout = String::from_utf8_lossy(&stdout_bytes);
            let stderr = String::from_utf8_lossy(&stderr_bytes);
            let mut diags = parsers::parse_clang_tidy_output(&stdout, repo_dir, canon_repo);
            diags.extend(parsers::parse_clang_tidy_output(
                &stderr, repo_dir, canon_repo,
            ));
            diags
        })
        .await;
    }
}

pub(super) async fn run_kubeconform(
    ctx: &RunnerContext<'_>,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let cache_dir = ctx.cfg.kubeconform_cache_dir();
    let prefix_args = vec![
        "-cache".to_string(),
        cache_dir.to_string_lossy().into_owned(),
        "-output".to_string(),
        "json".to_string(),
        "-skip".to_string(),
        "CustomResourceDefinition".to_string(),
        "-ignore-missing-schemas".to_string(),
        "--".to_string(),
    ];
    run_file_linter(
        ctx,
        FileLinterSpec {
            program: "kubeconform",
            prefix_args,
            files,
            parse_stderr: false,
            parser: parsers::parse_kubeconform_json,
        },
        out,
        warnings,
    )
    .await;
}

async fn exec_optional(
    program: &str,
    args: &[String],
    cwd: &Path,
    envs: &[(String, String)],
    wall_timeout: std::time::Duration,
    capture: OutputCapture,
    warnings: &mut Vec<String>,
) -> ExecResult {
    let (max_stdout, max_stderr) = match capture {
        OutputCapture::None => (0, 0),
        OutputCapture::Stdout => (MAX_DIAG_STDOUT_BYTES, 0),
        OutputCapture::Stderr => (0, MAX_DIAG_STDERR_BYTES),
        OutputCapture::Both => (MAX_DIAG_STDOUT_BYTES, MAX_DIAG_STDERR_BYTES),
    };
    match run_command_bounded(
        program,
        args,
        cwd,
        envs,
        max_stdout,
        max_stderr,
        wall_timeout,
    )
    .await
    {
        Ok(output) if output.timed_out => {
            warnings.push(format!("{program} timed out"));
            ExecResult::OtherFailure
        }
        Ok(output) => {
            record_output_warnings(program, &output, warnings);
            ExecResult::Ran(output)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            warnings.push(format!("{program} is not installed"));
            ExecResult::NotFound
        }
        Err(err) => {
            warnings.push(format!("{program} failed to start: {err}"));
            ExecResult::OtherFailure
        }
    }
}

fn record_output_warnings(program: &str, output: &CommandOutput, warnings: &mut Vec<String>) {
    if output.exit_code.is_none() {
        warnings.push(format!("{program} terminated by signal"));
    }
    if output.stdout_discard_limit_hit {
        warnings.push(format!("{program} stdout exceeded discard limit"));
    }
    if output.stderr_discard_limit_hit {
        warnings.push(format!("{program} stderr exceeded discard limit"));
    }
}

fn push_safe_rel_paths(args: &mut Vec<String>, files: &[String]) {
    for rel in files {
        args.push(format!("./{rel}"));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn plan_node_install_command_handles_lockfiles_and_node_modules() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let sub = repo.join("web");
        fs::create_dir_all(&sub).unwrap();

        let empty_mods = HashSet::new();
        assert!(plan_node_install_command(&repo, &sub, &empty_mods).is_none());

        fs::write(sub.join("pnpm-lock.yaml"), "lockfileVersion: 9.0\n").unwrap();
        let pnpm = plan_node_install_command(&repo, &sub, &empty_mods).unwrap();
        assert_eq!(pnpm.program, "pnpm");
        assert!(pnpm.args.iter().any(|a| a == "--ignore-pnpmfile"));

        fs::create_dir_all(sub.join("node_modules")).unwrap();
        assert!(plan_node_install_command(&repo, &sub, &empty_mods).is_none());
        let pnpm_mod = HashSet::from(["web/pnpm-lock.yaml".to_string()]);
        assert_eq!(
            plan_node_install_command(&repo, &sub, &pnpm_mod)
                .unwrap()
                .program,
            "pnpm"
        );

        fs::remove_file(sub.join("pnpm-lock.yaml")).unwrap();
        fs::remove_dir_all(sub.join("node_modules")).unwrap();
        fs::write(sub.join("package-lock.json"), "{}").unwrap();
        let npm = plan_node_install_command(&repo, &sub, &empty_mods).unwrap();
        assert_eq!(npm.program, "npm");
        assert!(npm.args.iter().any(|a| a == "ci"));

        fs::create_dir_all(sub.join("node_modules")).unwrap();
        assert!(plan_node_install_command(&repo, &sub, &empty_mods).is_none());
        let npm_mod = HashSet::from(["web/package-lock.json".to_string()]);
        assert_eq!(
            plan_node_install_command(&repo, &sub, &npm_mod)
                .unwrap()
                .program,
            "npm"
        );
    }

    #[tokio::test]
    async fn run_file_linter_warns_on_stderr_truncation_and_parses_diagnostics() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let script = tmp.path().join("mock-swift-lint.sh");
        fs::write(
            &script,
            "#!/bin/sh\n\
             printf './Sources/App.swift:4:1: warning: [Indent] indent by 2 spaces\\n' >&2\n\
             head -c 263000 /dev/zero | tr '\\0' 'x' >&2\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = LspConfig::from_lookup(|_| None).unwrap();
        let ctx = RunnerContext {
            cfg: &cfg,
            repo_dir: &repo,
            canon_repo: None,
        };
        let files = vec!["Sources/App.swift".to_string()];
        let mut diags = Vec::new();
        let mut warnings = Vec::new();
        run_file_linter(
            &ctx,
            FileLinterSpec {
                program: script.to_str().unwrap(),
                prefix_args: Vec::new(),
                files: &files,
                parse_stderr: true,
                parser: parsers::parse_swift_format_output,
            },
            &mut diags,
            &mut warnings,
        )
        .await;
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].path, "Sources/App.swift");
        assert!(
            warnings.iter().any(|w| w.contains("stderr truncated")),
            "expected stderr truncation warning, got: {warnings:?}"
        );
    }

    #[tokio::test]
    async fn exec_optional_warns_on_signal_termination() {
        let tmp = TempDir::new().unwrap();
        let mut warnings = Vec::new();
        let res = exec_optional(
            "sh",
            &["-c".to_string(), "kill -KILL $$".to_string()],
            tmp.path(),
            &[],
            Duration::from_secs(5),
            OutputCapture::Stdout,
            &mut warnings,
        )
        .await;
        assert!(matches!(res, ExecResult::Ran(_)));
        assert!(
            warnings.iter().any(|w| w.contains("terminated by signal")),
            "expected signal warning, got: {warnings:?}"
        );
    }

    #[test]
    fn record_output_warnings_reports_signal_and_discard_limits() {
        let cases = [
            (Some(0), false, false, Vec::<&str>::new()),
            (None, false, false, vec!["tool terminated by signal"]),
            (
                Some(0),
                true,
                false,
                vec!["tool stdout exceeded discard limit"],
            ),
            (
                Some(0),
                false,
                true,
                vec!["tool stderr exceeded discard limit"],
            ),
            (
                None,
                true,
                true,
                vec![
                    "tool terminated by signal",
                    "tool stdout exceeded discard limit",
                    "tool stderr exceeded discard limit",
                ],
            ),
        ];
        for (exit_code, out_hit, err_hit, expected) in cases {
            let output = CommandOutput {
                exit_code,
                timed_out: false,
                stdout: Vec::new(),
                stdout_truncated: out_hit,
                stdout_discard_limit_hit: out_hit,
                stderr: Vec::new(),
                stderr_truncated: err_hit,
                stderr_discard_limit_hit: err_hit,
            };
            let mut warnings = Vec::new();
            record_output_warnings("tool", &output, &mut warnings);
            let actual: Vec<&str> = warnings.iter().map(String::as_str).collect();
            assert_eq!(actual, expected);
        }
    }

    #[tokio::test]
    async fn exec_optional_redirects_unused_streams_to_null() {
        let tmp = TempDir::new().unwrap();
        let cases = [
            (
                OutputCapture::None,
                "[ ! -p /dev/stdout ] && [ ! -p /dev/stderr ] && printf 'x' && printf 'y' >&2",
                b"".as_slice(),
                b"".as_slice(),
            ),
            (
                OutputCapture::Stdout,
                "[ -p /dev/stdout ] && [ ! -p /dev/stderr ] && printf 'x' && printf 'y' >&2",
                b"x".as_slice(),
                b"".as_slice(),
            ),
            (
                OutputCapture::Stderr,
                "[ ! -p /dev/stdout ] && [ -p /dev/stderr ] && printf 'x' && printf 'y' >&2",
                b"".as_slice(),
                b"y".as_slice(),
            ),
            (
                OutputCapture::Both,
                "[ -p /dev/stdout ] && [ -p /dev/stderr ] && printf 'x' && printf 'y' >&2",
                b"x".as_slice(),
                b"y".as_slice(),
            ),
        ];
        for (capture, script, expected_stdout, expected_stderr) in cases {
            let mut warnings = Vec::new();
            let res = exec_optional(
                "sh",
                &["-c".to_string(), script.to_string()],
                tmp.path(),
                &[],
                Duration::from_secs(5),
                capture,
                &mut warnings,
            )
            .await;
            let ExecResult::Ran(output) = res else {
                panic!("expected Ran result");
            };
            assert_eq!(output.exit_code, Some(0), "script failed: {script}");
            assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
            assert_eq!(output.stdout, expected_stdout);
            assert_eq!(output.stderr, expected_stderr);
            assert!(!output.stdout_truncated);
            assert!(!output.stderr_truncated);
        }
    }

    fn write_exec_script(dir: &Path, name: &str, body: &str) -> String {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn run_go_checks_with_bins_isolates_report_and_warns_on_failures() {
        struct GoCheckCase<'a> {
            name: &'a str,
            gl_bin: &'a str,
            go_bin: &'a str,
            expected_len: usize,
            expected_tool: Option<&'a str>,
            expected_warn: Option<&'a str>,
            forbidden_warn: Option<&'a str>,
        }

        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let report_temp_root = tmp.path().join("report-tmp");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&report_temp_root).unwrap();
        let cfg = LspConfig::from_lookup(|_| None).unwrap();
        let ctx = RunnerContext {
            cfg: &cfg,
            repo_dir: &repo,
            canon_repo: None,
        };

        let missing_bin = tmp.path().join("does-not-exist-golangci");
        let missing_bin = missing_bin.to_str().unwrap();

        let valid_args_file = tmp.path().join("valid-args.txt");
        let valid_gl = write_exec_script(
            tmp.path(),
            "gl-valid.sh",
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$@\" > '{}'\n\
                 out=''\n\
                 while [ $# -gt 0 ]; do\n\
                   if [ \"$1\" = '--output.json.path' ]; then out=\"$2\"; shift 2; continue; fi\n\
                   shift\n\
                 done\n\
                 printf 'main.go:1:1: text noise on stdout\\n'\n\
                 printf '%s' '{{\"Issues\":[{{\"FromLinter\":\"govet\",\"Text\":\"bad fmt\",\"Severity\":\"\",\"Pos\":{{\"Filename\":\"./main.go\",\"Line\":7,\"Column\":14}}}}]}}' > \"$out\"\n\
                 exit 1\n",
                valid_args_file.display()
            ),
        );
        let invalid_gl = write_exec_script(
            tmp.path(),
            "gl-invalid.sh",
            "#!/bin/sh\n\
             out=''\n\
             while [ $# -gt 0 ]; do\n\
               if [ \"$1\" = '--output.json.path' ]; then out=\"$2\"; shift 2; continue; fi\n\
               shift\n\
             done\n\
             printf 'not valid json\\n' > \"$out\"\n\
             exit 1\n",
        );
        let exit3_gl = write_exec_script(
            tmp.path(),
            "gl-exit3.sh",
            "#!/bin/sh\n\
             printf '\\nconfig load error: unknown key\\nsecond line\\n' >&2\n\
             exit 3\n",
        );
        let mock_go = write_exec_script(
            tmp.path(),
            "mock-go.sh",
            &format!(
                "#!/bin/sh\n\
                 printf '%s' '{{\"example.com/p\":{{\"printf\":[{{\"posn\":\"{}/main.go:3:9\",\"message\":\"bad printf\"}}]}}}}'\n",
                repo.display()
            ),
        );

        let mut diags = Vec::new();
        let mut warnings = Vec::new();
        let valid_bins = GoCheckBins {
            golangci_bin: &valid_gl,
            go_bin: missing_bin,
            temp_root: &report_temp_root,
        };
        run_go_checks_with_bins(&ctx, &repo, &valid_bins, &mut diags, &mut warnings).await;
        let recorded_args = fs::read_to_string(&valid_args_file).unwrap();
        assert!(recorded_args.contains("--output.text.path=\n"));
        assert!(recorded_args.contains("--output.json.path\n"));
        assert!(
            fs::read_dir(&report_temp_root).unwrap().next().is_none(),
            "temp report dir was not removed after valid run"
        );
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].tool, "golangci-lint");
        assert_eq!(diags[0].path, "main.go");
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");

        let cases = [
            GoCheckCase {
                name: "invalid json",
                gl_bin: invalid_gl.as_str(),
                go_bin: missing_bin,
                expected_len: 0,
                expected_tool: None,
                expected_warn: Some("golangci-lint JSON parse failed"),
                forbidden_warn: Some("truncated"),
            },
            GoCheckCase {
                name: "exit 3 without report",
                gl_bin: exit3_gl.as_str(),
                go_bin: missing_bin,
                expected_len: 0,
                expected_tool: None,
                expected_warn: Some(
                    "golangci-lint exited with status 3 without writing JSON report: config load error: unknown key",
                ),
                forbidden_warn: None,
            },
            GoCheckCase {
                name: "missing golangci falls back to go vet",
                gl_bin: missing_bin,
                go_bin: mock_go.as_str(),
                expected_len: 1,
                expected_tool: Some("go-vet"),
                expected_warn: Some("is not installed"),
                forbidden_warn: None,
            },
        ];

        for case in cases {
            let mut diags = Vec::new();
            let mut warnings = Vec::new();
            let bins = GoCheckBins {
                golangci_bin: case.gl_bin,
                go_bin: case.go_bin,
                temp_root: &report_temp_root,
            };
            run_go_checks_with_bins(&ctx, &repo, &bins, &mut diags, &mut warnings).await;
            assert!(
                fs::read_dir(&report_temp_root).unwrap().next().is_none(),
                "case {}: temp report dir was not removed",
                case.name
            );
            assert_eq!(
                diags.len(),
                case.expected_len,
                "case {}: {diags:?}",
                case.name
            );
            if let Some(tool) = case.expected_tool {
                assert_eq!(diags[0].tool, tool, "case {}", case.name);
            }
            if let Some(needle) = case.expected_warn {
                assert!(
                    warnings.iter().any(|w| w.contains(needle)),
                    "case {}: expected warning containing {needle:?}, got {warnings:?}",
                    case.name
                );
            }
            if let Some(needle) = case.forbidden_warn {
                assert!(
                    warnings.iter().all(|w| !w.contains(needle)),
                    "case {}: unexpected warning containing {needle:?} in {warnings:?}",
                    case.name
                );
            }
        }

        // Verify timeout cleanup removes the temp directory on OtherFailure without startup races.
        let slow_gl = write_exec_script(tmp.path(), "gl-slow.sh", "#!/bin/sh\nsleep 5\n");
        let mut short_cfg = LspConfig::from_lookup(|_| None).unwrap();
        short_cfg.diagnostic_timeout = Duration::from_millis(200);
        let short_ctx = RunnerContext {
            cfg: &short_cfg,
            repo_dir: &repo,
            canon_repo: None,
        };
        let mut diags = Vec::new();
        let mut warnings = Vec::new();
        let timeout_bins = GoCheckBins {
            golangci_bin: &slow_gl,
            go_bin: missing_bin,
            temp_root: &report_temp_root,
        };
        run_go_checks_with_bins(&short_ctx, &repo, &timeout_bins, &mut diags, &mut warnings).await;
        assert!(diags.is_empty());
        assert!(
            warnings.iter().any(|w| w.contains("timed out")),
            "expected timeout warning, got {warnings:?}"
        );
        assert!(
            fs::read_dir(&report_temp_root).unwrap().next().is_none(),
            "timeout temp report dir was not removed"
        );
    }

    #[test]
    fn async_temp_dir_drop_removes_dir_inside_and_outside_tokio_runtime() {
        let outside_dir = tempfile::Builder::new()
            .prefix("krakozhia-drop-sync-")
            .tempdir()
            .unwrap();
        let outside_path = outside_dir.path().to_path_buf();
        assert!(outside_path.exists());
        drop(AsyncTempDir(Some(outside_dir)));
        assert!(!outside_path.exists());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let inside_path = rt.block_on(async {
            let inside_dir = tempfile::Builder::new()
                .prefix("krakozhia-drop-async-")
                .tempdir()
                .unwrap();
            let path = inside_dir.path().to_path_buf();
            assert!(path.exists());
            drop(AsyncTempDir(Some(inside_dir)));
            path
        });
        rt.shutdown_timeout(Duration::from_secs(5));
        assert!(!inside_path.exists());
    }

    #[test]
    fn read_golangci_report_handles_missing_errors_limits_and_stderr() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let missing_path = tmp.path().join("missing.json");
        let dir_path = tmp.path().join("report-dir");
        fs::create_dir_all(&dir_path).unwrap();

        let valid_json = r#"{"Issues":[{"FromLinter":"govet","Text":"bad fmt","Severity":"","Pos":{"Filename":"./main.go","Line":7,"Column":14}}]}"#;
        let fit_path = tmp.path().join("fit.json");
        fs::write(&fit_path, valid_json).unwrap();

        let overflow_path = tmp.path().join("overflow.json");
        fs::write(&overflow_path, format!("{valid_json} ")).unwrap();

        let long_utf8_stderr = "é".repeat(210);
        let expected_long_warn = format!(
            "golangci-lint exited with status 3 without writing JSON report: {}...",
            "é".repeat(98)
        );

        let make_output = |exit_code: Option<i32>, stderr: &str| CommandOutput {
            exit_code,
            timed_out: false,
            stdout: Vec::new(),
            stdout_truncated: false,
            stdout_discard_limit_hit: false,
            stderr: stderr.as_bytes().to_vec(),
            stderr_truncated: false,
            stderr_discard_limit_hit: false,
        };

        struct ReportCase<'a> {
            name: &'a str,
            path: &'a Path,
            exit_code: Option<i32>,
            stderr: &'a str,
            max_bytes: usize,
            expected_len: usize,
            expected_warn: Option<&'a str>,
            warn_is_prefix: bool,
        }

        let cases = [
            ReportCase {
                name: "exit 0 missing file",
                path: &missing_path,
                exit_code: Some(0),
                stderr: "ignored",
                max_bytes: 1024,
                expected_len: 0,
                expected_warn: None,
                warn_is_prefix: false,
            },
            ReportCase {
                name: "signal missing file",
                path: &missing_path,
                exit_code: None,
                stderr: "ignored",
                max_bytes: 1024,
                expected_len: 0,
                expected_warn: None,
                warn_is_prefix: false,
            },
            ReportCase {
                name: "exit 3 empty whitespace stderr",
                path: &missing_path,
                exit_code: Some(3),
                stderr: "  \n\t \n",
                max_bytes: 1024,
                expected_len: 0,
                expected_warn: Some(
                    "golangci-lint exited with status 3 without writing JSON report",
                ),
                warn_is_prefix: false,
            },
            ReportCase {
                name: "exit 3 multibyte utf8 stderr truncated",
                path: &missing_path,
                exit_code: Some(3),
                stderr: &long_utf8_stderr,
                max_bytes: 1024,
                expected_len: 0,
                expected_warn: Some(&expected_long_warn),
                warn_is_prefix: false,
            },
            ReportCase {
                name: "directory instead of report file",
                path: &dir_path,
                exit_code: Some(1),
                stderr: "",
                max_bytes: 1024,
                expected_len: 0,
                expected_warn: Some("failed to read golangci-lint JSON report:"),
                warn_is_prefix: true,
            },
            ReportCase {
                name: "exact fit report",
                path: &fit_path,
                exit_code: Some(1),
                stderr: "",
                max_bytes: valid_json.len(),
                expected_len: 1,
                expected_warn: None,
                warn_is_prefix: false,
            },
            ReportCase {
                name: "overflow by one byte",
                path: &overflow_path,
                exit_code: Some(1),
                stderr: "",
                max_bytes: valid_json.len(),
                expected_len: 0,
                expected_warn: Some("golangci-lint output truncated at 8 MiB"),
                warn_is_prefix: false,
            },
        ];

        for case in cases {
            let output = make_output(case.exit_code, case.stderr);
            let outcome =
                read_golangci_report(case.path, &output, &repo, &repo, None, case.max_bytes);
            assert_eq!(
                outcome.diagnostics.len(),
                case.expected_len,
                "case {}",
                case.name
            );
            match (case.expected_warn, case.warn_is_prefix) {
                (None, _) => assert!(
                    outcome.warning.is_none(),
                    "case {}: {:?}",
                    case.name,
                    outcome.warning
                ),
                (Some(expected), false) => {
                    assert_eq!(
                        outcome.warning.as_deref(),
                        Some(expected),
                        "case {}",
                        case.name
                    );
                }
                (Some(prefix), true) => {
                    let actual = outcome.warning.as_deref().unwrap_or("");
                    assert!(
                        actual.starts_with(prefix),
                        "case {}: got {actual:?}",
                        case.name
                    );
                }
            }
        }
    }
}
