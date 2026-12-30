//! One-shot compiler and linter runner scoped to workspace changes.

mod parsers;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use krakozhia_protocol::lsp::{StaticDiagnostic, StaticDiagnosticSeverity};

use crate::config::LspConfig;
use crate::process::{CommandOutput, run_command_bounded};

const MAX_DIAG_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIAG_STDERR_BYTES: usize = 256 * 1024;
const MAX_DIAGNOSTICS_RETURNED: usize = 200;

/// Aggregated result from running applicable static diagnostics for one revision.
#[derive(Debug, Default)]
pub(crate) struct DiagnosticsSummary {
    pub diagnostics: Vec<StaticDiagnostic>,
    pub total_diagnostics: usize,
    pub truncated: bool,
    pub warnings: Vec<String>,
    pub counts_by_tool: BTreeMap<String, u64>,
}

enum ExecResult {
    Ran(CommandOutput),
    NotFound,
    OtherFailure,
}

/// Runs applicable compilers and static linters before cold LSP indexing begins.
pub(crate) async fn run_static_diagnostics(
    cfg: &LspConfig,
    ws_dir: &Path,
    repo_dir: &Path,
    changed_files: &[String],
    compile_db_dir: Option<&Path>,
    modified_lockfiles: &HashSet<String>,
) -> DiagnosticsSummary {
    let mut raw_diags = Vec::new();
    let mut warnings = Vec::new();

    let rust_roots = collect_cargo_roots(repo_dir, changed_files);
    for root in rust_roots {
        run_cargo_clippy(cfg, ws_dir, &root, repo_dir, &mut raw_diags, &mut warnings).await;
    }

    let go_roots = collect_project_roots(repo_dir, changed_files, &["go"], &["go.mod"]);
    for root in go_roots {
        run_go_checks(cfg, &root, repo_dir, &mut raw_diags, &mut warnings).await;
    }

    let ts_files = filter_by_ext(changed_files, &["ts", "tsx", "js", "jsx", "mjs", "cjs"]);
    if !ts_files.is_empty() {
        let ts_roots = collect_project_roots(
            repo_dir,
            &ts_files,
            &["ts", "tsx", "js", "jsx", "mjs", "cjs"],
            &["tsconfig.json", "package.json"],
        );
        for root in ts_roots {
            ensure_node_modules(cfg, &root, repo_dir, modified_lockfiles, &mut warnings).await;
            if root.join("tsconfig.json").is_file() {
                run_tsc(cfg, &root, repo_dir, &mut raw_diags, &mut warnings).await;
            }
        }
        run_oxlint(cfg, repo_dir, &ts_files, &mut raw_diags, &mut warnings).await;
    }

    let c_files = filter_by_ext(
        changed_files,
        &["c", "h", "cc", "cpp", "cxx", "hh", "hpp", "hxx"],
    );
    if !c_files.is_empty()
        && let Some(db_dir) = compile_db_dir
    {
        run_clang_tidy(
            cfg,
            repo_dir,
            db_dir,
            &c_files,
            &mut raw_diags,
            &mut warnings,
        )
        .await;
    }

    let swift_files = filter_by_ext(changed_files, &["swift"]);
    if !swift_files.is_empty() {
        run_swift_format(cfg, repo_dir, &swift_files, &mut raw_diags, &mut warnings).await;
    }

    let py_files = filter_by_ext(changed_files, &["py", "pyi"]);
    if !py_files.is_empty() {
        run_ruff(cfg, repo_dir, &py_files, &mut raw_diags, &mut warnings).await;
    }

    let sh_files = filter_by_ext(changed_files, &["sh", "bash"]);
    if !sh_files.is_empty() {
        run_shellcheck(cfg, repo_dir, &sh_files, &mut raw_diags, &mut warnings).await;
    }

    let wf_files: Vec<String> = changed_files
        .iter()
        .filter(|p| {
            p.starts_with(".github/workflows/") && (p.ends_with(".yml") || p.ends_with(".yaml"))
        })
        .cloned()
        .collect();
    if !wf_files.is_empty() {
        run_actionlint(cfg, repo_dir, &wf_files, &mut raw_diags, &mut warnings).await;
    }

    let k8s_files = filter_kubeconform_candidates(repo_dir, changed_files);
    if !k8s_files.is_empty() {
        run_kubeconform(cfg, repo_dir, &k8s_files, &mut raw_diags, &mut warnings).await;
    }

    let docker_files: Vec<String> = changed_files
        .iter()
        .filter(|p| {
            let base = p.rsplit('/').next().unwrap_or(p).to_ascii_lowercase();
            base == "dockerfile" || base.starts_with("dockerfile.")
        })
        .cloned()
        .collect();
    if !docker_files.is_empty() {
        run_hadolint(cfg, repo_dir, &docker_files, &mut raw_diags, &mut warnings).await;
    }

    let (diagnostics, total_diagnostics, truncated, counts_by_tool) =
        finalize_diagnostics(raw_diags, changed_files);

    DiagnosticsSummary {
        diagnostics,
        total_diagnostics,
        truncated,
        warnings,
        counts_by_tool,
    }
}

fn finalize_diagnostics(
    raw_diags: Vec<StaticDiagnostic>,
    changed_files: &[String],
) -> (Vec<StaticDiagnostic>, usize, bool, BTreeMap<String, u64>) {
    let changed_set: HashSet<&str> = changed_files.iter().map(String::as_str).collect();
    // Keep all Error diagnostics (including untouched callers broken by signature changes);
    // scope Warning/Info diagnostics to changed files.
    let mut seen = BTreeSet::new();
    let mut filtered = Vec::new();
    for diag in raw_diags {
        if diag.severity != StaticDiagnosticSeverity::Error
            && !changed_set.contains(diag.path.as_str())
        {
            continue;
        }
        let dedup_key = (
            diag.severity,
            diag.path.clone(),
            diag.line,
            diag.column,
            diag.tool.clone(),
            diag.code.clone(),
            diag.message.clone(),
        );
        if seen.insert(dedup_key) {
            filtered.push(diag);
        }
    }

    filtered.sort_by(|a, b| {
        (a.severity, &a.path, a.line, a.column, &a.tool)
            .cmp(&(b.severity, &b.path, b.line, b.column, &b.tool))
    });

    let mut counts_by_tool = BTreeMap::new();
    for diag in &filtered {
        *counts_by_tool.entry(diag.tool.clone()).or_insert(0) += 1;
    }

    let total_diagnostics = filtered.len();
    let truncated = total_diagnostics > MAX_DIAGNOSTICS_RETURNED;
    filtered.truncate(MAX_DIAGNOSTICS_RETURNED);
    (filtered, total_diagnostics, truncated, counts_by_tool)
}

async fn run_cargo_clippy(
    cfg: &LspConfig,
    ws_dir: &Path,
    project_root: &Path,
    repo_dir: &Path,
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
    let envs = vec![
        (
            "CARGO_HOME".to_string(),
            cfg.cargo_home_dir().to_string_lossy().into_owned(),
        ),
        (
            "CARGO_TARGET_DIR".to_string(),
            ws_dir.join("target").to_string_lossy().into_owned(),
        ),
        ("CARGO_BUILD_JOBS".to_string(), cfg.max_jobs.to_string()),
    ];
    if let ExecResult::Ran(output) = exec_optional(
        "cargo",
        &args,
        project_root,
        &envs,
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        out.extend(parsers::parse_cargo_clippy_json(
            &stdout,
            project_root,
            repo_dir,
        ));
    }
}

async fn run_go_checks(
    cfg: &LspConfig,
    project_root: &Path,
    repo_dir: &Path,
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let envs = vec![
        (
            "GOMODCACHE".to_string(),
            cfg.gomod_dir().to_string_lossy().into_owned(),
        ),
        (
            "GOCACHE".to_string(),
            cfg.gobuild_dir().to_string_lossy().into_owned(),
        ),
        (
            "GOPATH".to_string(),
            cfg.gopath_dir().to_string_lossy().into_owned(),
        ),
        ("GOMAXPROCS".to_string(), cfg.max_jobs.to_string()),
    ];
    let lint_args = vec![
        "run".to_string(),
        "--output.json.path".to_string(),
        "stdout".to_string(),
        "--show-stats=false".to_string(),
    ];
    match exec_optional(
        "golangci-lint",
        &lint_args,
        project_root,
        &envs,
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        ExecResult::Ran(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            out.extend(parsers::parse_golangci_lint_json(
                &stdout,
                project_root,
                repo_dir,
            ));
        }
        ExecResult::NotFound => {
            let vet_args = vec!["vet".to_string(), "-json".to_string(), "./...".to_string()];
            if let ExecResult::Ran(output) = exec_optional(
                "go",
                &vet_args,
                project_root,
                &envs,
                cfg.diagnostic_timeout,
                warnings,
            )
            .await
            {
                let stdout = String::from_utf8_lossy(&output.stdout);
                out.extend(parsers::parse_go_vet_json(&stdout, project_root, repo_dir));
            }
        }
        ExecResult::OtherFailure => {}
    }
}

async fn ensure_node_modules(
    cfg: &LspConfig,
    project_root: &Path,
    repo_dir: &Path,
    modified_lockfiles: &HashSet<String>,
    warnings: &mut Vec<String>,
) {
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
    let (program, args) = if project_root.join("pnpm-lock.yaml").is_file() {
        if has_nm && !modified_lockfiles.contains(&lock_path("pnpm-lock.yaml")) {
            return;
        }
        (
            "pnpm",
            vec![
                "install".to_string(),
                "--frozen-lockfile".to_string(),
                "--ignore-scripts".to_string(),
                "--prefer-offline".to_string(),
            ],
        )
    } else if project_root.join("package-lock.json").is_file() {
        if has_nm && !modified_lockfiles.contains(&lock_path("package-lock.json")) {
            return;
        }
        (
            "npm",
            vec!["ci".to_string(), "--ignore-scripts".to_string()],
        )
    } else {
        return;
    };
    let envs = vec![(
        "PNPM_STORE_DIR".to_string(),
        cfg.pnpm_store_dir().to_string_lossy().into_owned(),
    )];
    if let ExecResult::Ran(output) = exec_optional(
        program,
        &args,
        project_root,
        &envs,
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
        && output.exit_code != Some(0)
    {
        warnings.push(format!(
            "{program} dependency install failed with exit code {:?}",
            output.exit_code
        ));
    }
}

async fn run_tsc(
    cfg: &LspConfig,
    project_root: &Path,
    repo_dir: &Path,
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
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        out.extend(parsers::parse_tsc_output(&stdout, project_root, repo_dir));
    }
}

async fn run_oxlint(
    cfg: &LspConfig,
    repo_dir: &Path,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let mut args = vec!["--format".to_string(), "json".to_string(), "--".to_string()];
    push_safe_rel_paths(&mut args, files);
    if let ExecResult::Ran(output) = exec_optional(
        "oxlint",
        &args,
        repo_dir,
        &[],
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        out.extend(parsers::parse_oxlint_json(&stdout, repo_dir));
    }
}

async fn run_clang_tidy(
    cfg: &LspConfig,
    repo_dir: &Path,
    compile_db_dir: &Path,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    // Do not insert `--` before source files because clang-tidy treats trailing arguments as compiler flags.
    let mut args = vec![format!("-p={}", compile_db_dir.display())];
    let units: Vec<String> = files
        .iter()
        .filter(|p| {
            let lower = p.to_ascii_lowercase();
            matches!(
                lower.rsplit_once('.').map(|(_, e)| e),
                Some("c" | "cc" | "cpp" | "cxx")
            )
        })
        .cloned()
        .collect();
    if units.is_empty() {
        return;
    }
    push_safe_rel_paths(&mut args, &units);
    if let ExecResult::Ran(output) = exec_optional(
        "clang-tidy",
        &args,
        repo_dir,
        &[],
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        out.extend(parsers::parse_clang_tidy_output(&combined, repo_dir));
    }
}

async fn run_swift_format(
    cfg: &LspConfig,
    repo_dir: &Path,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let mut args = vec![
        "format".to_string(),
        "lint".to_string(),
        "--strict".to_string(),
        "--".to_string(),
    ];
    push_safe_rel_paths(&mut args, files);
    if let ExecResult::Ran(output) = exec_optional(
        "swift",
        &args,
        repo_dir,
        &[],
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let stderr = String::from_utf8_lossy(&output.stderr);
        out.extend(parsers::parse_swift_format_output(&stderr, repo_dir));
    }
}

async fn run_ruff(
    cfg: &LspConfig,
    repo_dir: &Path,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let mut args = vec![
        "check".to_string(),
        "--output-format".to_string(),
        "json".to_string(),
        "--".to_string(),
    ];
    push_safe_rel_paths(&mut args, files);
    if let ExecResult::Ran(output) = exec_optional(
        "ruff",
        &args,
        repo_dir,
        &[],
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        out.extend(parsers::parse_ruff_json(&stdout, repo_dir));
    }
}

async fn run_shellcheck(
    cfg: &LspConfig,
    repo_dir: &Path,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let mut args = vec!["--format=json1".to_string(), "--".to_string()];
    push_safe_rel_paths(&mut args, files);
    if let ExecResult::Ran(output) = exec_optional(
        "shellcheck",
        &args,
        repo_dir,
        &[],
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        out.extend(parsers::parse_shellcheck_json(&stdout, repo_dir));
    }
}

async fn run_actionlint(
    cfg: &LspConfig,
    repo_dir: &Path,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let mut args = vec![
        "-format".to_string(),
        "{{json .}}".to_string(),
        "--".to_string(),
    ];
    push_safe_rel_paths(&mut args, files);
    if let ExecResult::Ran(output) = exec_optional(
        "actionlint",
        &args,
        repo_dir,
        &[],
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        out.extend(parsers::parse_actionlint_json(&stdout, repo_dir));
    }
}

async fn run_kubeconform(
    cfg: &LspConfig,
    repo_dir: &Path,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let cache_dir = cfg.kubeconform_cache_dir();
    let _ = fs::create_dir_all(&cache_dir);
    let mut args = vec![
        "-cache".to_string(),
        cache_dir.to_string_lossy().into_owned(),
        "-output".to_string(),
        "json".to_string(),
        "-skip".to_string(),
        "CustomResourceDefinition".to_string(),
        "-ignore-missing-schemas".to_string(),
        "--".to_string(),
    ];
    push_safe_rel_paths(&mut args, files);
    if let ExecResult::Ran(output) = exec_optional(
        "kubeconform",
        &args,
        repo_dir,
        &[],
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        out.extend(parsers::parse_kubeconform_json(&stdout, repo_dir));
    }
}

async fn run_hadolint(
    cfg: &LspConfig,
    repo_dir: &Path,
    files: &[String],
    out: &mut Vec<StaticDiagnostic>,
    warnings: &mut Vec<String>,
) {
    let mut args = vec!["--format".to_string(), "json".to_string(), "--".to_string()];
    push_safe_rel_paths(&mut args, files);
    if let ExecResult::Ran(output) = exec_optional(
        "hadolint",
        &args,
        repo_dir,
        &[],
        cfg.diagnostic_timeout,
        warnings,
    )
    .await
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        out.extend(parsers::parse_hadolint_json(&stdout, repo_dir));
    }
}

async fn exec_optional(
    program: &str,
    args: &[String],
    cwd: &Path,
    envs: &[(String, String)],
    wall_timeout: std::time::Duration,
    warnings: &mut Vec<String>,
) -> ExecResult {
    match run_command_bounded(
        program,
        args,
        cwd,
        envs,
        MAX_DIAG_STDOUT_BYTES,
        MAX_DIAG_STDERR_BYTES,
        wall_timeout,
    )
    .await
    {
        Ok(output) if output.timed_out => {
            warnings.push(format!("{program} timed out"));
            ExecResult::OtherFailure
        }
        Ok(output) => ExecResult::Ran(output),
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

fn push_safe_rel_paths(args: &mut Vec<String>, files: &[String]) {
    for rel in files {
        args.push(format!("./{rel}"));
    }
}

fn filter_by_ext(files: &[String], exts: &[&str]) -> Vec<String> {
    files
        .iter()
        .filter(|rel| {
            rel.rsplit_once('.')
                .is_some_and(|(_, ext)| exts.iter().any(|e| ext.eq_ignore_ascii_case(e)))
        })
        .cloned()
        .collect()
}

fn filter_kubeconform_candidates(repo_dir: &Path, files: &[String]) -> Vec<String> {
    files
        .iter()
        .filter(|rel| {
            let lower = rel.to_ascii_lowercase();
            if !(lower.ends_with(".yaml") || lower.ends_with(".yml")) {
                return false;
            }
            if lower.starts_with(".github/") {
                return false;
            }
            let base = lower.rsplit('/').next().unwrap_or(lower.as_str());
            if matches!(base, "kustomization.yaml" | "chart.yaml" | "values.yaml") {
                return false;
            }
            if !(lower.contains("k8s/")
                || lower.contains("manifests/")
                || lower.contains("kubernetes/")
                || lower.contains("deploy/"))
            {
                return false;
            }
            let Ok(text) = fs::read_to_string(repo_dir.join(rel)) else {
                return false;
            };
            !text.contains("{{") && text.contains("apiVersion:") && text.contains("kind:")
        })
        .cloned()
        .collect()
}

fn collect_cargo_roots(repo_dir: &Path, changed_files: &[String]) -> Vec<PathBuf> {
    let rust_files = filter_by_ext(changed_files, &["rs"]);
    if rust_files.is_empty() {
        return Vec::new();
    }
    if repo_dir.join("Cargo.toml").is_file() {
        return vec![repo_dir.to_path_buf()];
    }
    let mut roots = BTreeSet::new();
    for rel in rust_files {
        let mut highest_manifest = None;
        let start = repo_dir.join(&rel);
        let mut current = start.parent();
        while let Some(dir) = current {
            if !dir.starts_with(repo_dir) {
                break;
            }
            if dir.join("Cargo.toml").is_file() {
                highest_manifest = Some(dir.to_path_buf());
            }
            if dir == repo_dir {
                break;
            }
            current = dir.parent();
        }
        if let Some(root) = highest_manifest {
            roots.insert(root);
        }
    }
    roots.into_iter().collect()
}

fn collect_project_roots(
    repo_dir: &Path,
    changed_files: &[String],
    exts: &[&str],
    markers: &[&str],
) -> Vec<PathBuf> {
    let mut roots = BTreeSet::new();
    for rel in filter_by_ext(changed_files, exts) {
        let start = repo_dir.join(&rel);
        let mut current = start.parent();
        while let Some(dir) = current {
            if !dir.starts_with(repo_dir) {
                break;
            }
            if markers.iter().any(|m| dir.join(m).is_file()) {
                roots.insert(dir.to_path_buf());
                break;
            }
            if dir == repo_dir {
                break;
            }
            current = dir.parent();
        }
    }
    roots.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn finalize_diagnostics_keeps_all_errors_and_scopes_warnings_to_changed_files() {
        let raw = vec![
            StaticDiagnostic {
                tool: "cargo-clippy".to_string(),
                severity: StaticDiagnosticSeverity::Error,
                path: "crates/other/src/lib.rs".to_string(),
                line: 4,
                column: 1,
                code: "E0308".to_string(),
                message: "broken caller".to_string(),
            },
            StaticDiagnostic {
                tool: "cargo-clippy".to_string(),
                severity: StaticDiagnosticSeverity::Warning,
                path: "crates/other/src/lib.rs".to_string(),
                line: 9,
                column: 1,
                code: "dead_code".to_string(),
                message: "old warning".to_string(),
            },
            StaticDiagnostic {
                tool: "tsc".to_string(),
                severity: StaticDiagnosticSeverity::Warning,
                path: "web/app.ts".to_string(),
                line: 2,
                column: 3,
                code: "TS6133".to_string(),
                message: "unused var".to_string(),
            },
        ];
        let changed = vec!["web/app.ts".to_string()];
        let (diags, total, truncated, counts) = finalize_diagnostics(raw, &changed);
        assert_eq!(total, 2);
        assert!(!truncated);
        assert_eq!(diags[0].path, "crates/other/src/lib.rs");
        assert_eq!(diags[1].path, "web/app.ts");
        assert_eq!(counts.get("cargo-clippy"), Some(&1));
        assert_eq!(counts.get("tsc"), Some(&1));
    }

    #[test]
    fn collect_cargo_roots_prefers_workspace_root_manifest() {
        let tmp = TempDir::new().unwrap();
        let member = tmp.path().join("crates/api/src");
        fs::create_dir_all(&member).unwrap();
        fs::write(tmp.path().join("Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(tmp.path().join("crates/api/Cargo.toml"), "[package]\n").unwrap();
        fs::write(member.join("lib.rs"), "pub fn f() {}\n").unwrap();

        let roots = collect_cargo_roots(tmp.path(), &["crates/api/src/lib.rs".to_string()]);
        assert_eq!(roots, vec![tmp.path().to_path_buf()]);
    }
}
