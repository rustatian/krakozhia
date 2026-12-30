//! One-shot compiler and linter runner scoped to workspace changes.

mod parsers;
mod runners;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use krakozhia_protocol::lsp::{StaticDiagnostic, StaticDiagnosticSeverity};

use self::runners::{
    FileLinterSpec, NodeInstallCommand, RunnerContext, plan_node_install_command, run_cargo_clippy,
    run_clang_tidy, run_file_linter, run_go_checks, run_kubeconform, run_node_install, run_tsc,
};
use crate::config::LspConfig;
use crate::workspace::paths::{MarkerSearchMode, find_ancestor_with_marker};

const MAX_DIAGNOSTICS_RETURNED: usize = 200;

#[derive(Default)]
struct DiagnosticsPlan {
    canon_repo: Option<PathBuf>,
    rust_roots: Vec<PathBuf>,
    go_roots: Vec<PathBuf>,
    ts_files: Vec<String>,
    node_installs: Vec<(PathBuf, NodeInstallCommand)>,
    tsc_roots: Vec<PathBuf>,
    k8s_files: Vec<String>,
}

/// Aggregated result from running applicable static diagnostics for one revision.
#[derive(Debug, Default)]
pub(crate) struct DiagnosticsSummary {
    pub diagnostics: Vec<StaticDiagnostic>,
    pub total_diagnostics: usize,
    pub truncated: bool,
    pub warnings: Vec<String>,
    pub counts_by_tool: BTreeMap<String, u64>,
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
    let plan = tokio::task::spawn_blocking({
        let repo_dir = repo_dir.to_path_buf();
        let changed_files = changed_files.to_vec();
        let modified_lockfiles = modified_lockfiles.clone();
        let kubeconform_cache_dir = cfg.kubeconform_cache_dir();
        move || {
            build_diagnostics_plan(
                &repo_dir,
                &changed_files,
                &modified_lockfiles,
                &kubeconform_cache_dir,
            )
        }
    })
    .await
    .unwrap_or_default();

    let ctx = RunnerContext {
        cfg,
        repo_dir,
        canon_repo: plan.canon_repo.as_deref(),
    };
    let mut raw_diags = Vec::new();
    let mut warnings = Vec::new();

    for root in &plan.rust_roots {
        run_cargo_clippy(&ctx, ws_dir, root, &mut raw_diags, &mut warnings).await;
    }

    for root in &plan.go_roots {
        run_go_checks(&ctx, root, &mut raw_diags, &mut warnings).await;
    }

    if !plan.ts_files.is_empty() {
        for (root, cmd) in &plan.node_installs {
            run_node_install(&ctx, root, cmd, &mut warnings).await;
        }
        for root in &plan.tsc_roots {
            run_tsc(&ctx, root, &mut raw_diags, &mut warnings).await;
        }
        run_file_linter(
            &ctx,
            FileLinterSpec {
                program: "oxlint",
                prefix_args: vec!["--format".to_string(), "json".to_string(), "--".to_string()],
                files: &plan.ts_files,
                parse_stderr: false,
                parser: parsers::parse_oxlint_json,
            },
            &mut raw_diags,
            &mut warnings,
        )
        .await;
    }

    let c_files = filter_by_ext(
        changed_files,
        &["c", "h", "cc", "cpp", "cxx", "hh", "hpp", "hxx"],
    );
    if !c_files.is_empty()
        && let Some(db_dir) = compile_db_dir
    {
        run_clang_tidy(&ctx, db_dir, &c_files, &mut raw_diags, &mut warnings).await;
    }

    let swift_files = filter_by_ext(changed_files, &["swift"]);
    if !swift_files.is_empty() {
        run_file_linter(
            &ctx,
            FileLinterSpec {
                program: "swift",
                prefix_args: vec![
                    "format".to_string(),
                    "lint".to_string(),
                    "--strict".to_string(),
                    "--".to_string(),
                ],
                files: &swift_files,
                parse_stderr: true,
                parser: parsers::parse_swift_format_output,
            },
            &mut raw_diags,
            &mut warnings,
        )
        .await;
    }

    let py_files = filter_by_ext(changed_files, &["py", "pyi"]);
    if !py_files.is_empty() {
        run_file_linter(
            &ctx,
            FileLinterSpec {
                program: "ruff",
                prefix_args: vec![
                    "check".to_string(),
                    "--output-format".to_string(),
                    "json".to_string(),
                    "--".to_string(),
                ],
                files: &py_files,
                parse_stderr: false,
                parser: parsers::parse_ruff_json,
            },
            &mut raw_diags,
            &mut warnings,
        )
        .await;
    }

    let sh_files = filter_by_ext(changed_files, &["sh", "bash"]);
    if !sh_files.is_empty() {
        run_file_linter(
            &ctx,
            FileLinterSpec {
                program: "shellcheck",
                prefix_args: vec!["--format=json1".to_string(), "--".to_string()],
                files: &sh_files,
                parse_stderr: false,
                parser: parsers::parse_shellcheck_json,
            },
            &mut raw_diags,
            &mut warnings,
        )
        .await;
    }

    let wf_files: Vec<String> = changed_files
        .iter()
        .filter(|p| is_workflow_yaml(p))
        .cloned()
        .collect();
    if !wf_files.is_empty() {
        run_file_linter(
            &ctx,
            FileLinterSpec {
                program: "actionlint",
                prefix_args: vec![
                    "-format".to_string(),
                    "{{json .}}".to_string(),
                    "--".to_string(),
                ],
                files: &wf_files,
                parse_stderr: false,
                parser: parsers::parse_actionlint_json,
            },
            &mut raw_diags,
            &mut warnings,
        )
        .await;
    }

    if !plan.k8s_files.is_empty() {
        run_kubeconform(&ctx, &plan.k8s_files, &mut raw_diags, &mut warnings).await;
    }

    let docker_files: Vec<String> = changed_files
        .iter()
        .filter(|p| is_dockerfile(p))
        .cloned()
        .collect();
    if !docker_files.is_empty() {
        run_file_linter(
            &ctx,
            FileLinterSpec {
                program: "hadolint",
                prefix_args: vec!["--format".to_string(), "json".to_string(), "--".to_string()],
                files: &docker_files,
                parse_stderr: false,
                parser: parsers::parse_hadolint_json,
            },
            &mut raw_diags,
            &mut warnings,
        )
        .await;
    }

    finalize_diagnostics(raw_diags, changed_files, warnings)
}

fn finalize_diagnostics(
    raw_diags: Vec<StaticDiagnostic>,
    changed_files: &[String],
    warnings: Vec<String>,
) -> DiagnosticsSummary {
    let changed_set: HashSet<&str> = changed_files.iter().map(String::as_str).collect();
    // Keep all Error diagnostics (including untouched callers broken by signature changes);
    // scope Warning/Info diagnostics to changed files.
    let mut filtered: Vec<StaticDiagnostic> = raw_diags
        .into_iter()
        .filter(|diag| {
            diag.severity == StaticDiagnosticSeverity::Error
                || changed_set.contains(diag.path.as_str())
        })
        .collect();

    filtered.sort_by(|a, b| {
        (
            a.severity, &a.path, a.line, a.column, &a.tool, &a.code, &a.message,
        )
            .cmp(&(
                b.severity, &b.path, b.line, b.column, &b.tool, &b.code, &b.message,
            ))
    });
    filtered.dedup();

    let mut counts_by_tool = BTreeMap::new();
    for diag in &filtered {
        *counts_by_tool.entry(diag.tool.clone()).or_insert(0) += 1;
    }

    let total_diagnostics = filtered.len();
    let truncated = total_diagnostics > MAX_DIAGNOSTICS_RETURNED;
    filtered.truncate(MAX_DIAGNOSTICS_RETURNED);

    DiagnosticsSummary {
        diagnostics: filtered,
        total_diagnostics,
        truncated,
        warnings,
        counts_by_tool,
    }
}

pub(super) fn filter_by_ext(files: &[String], exts: &[&str]) -> Vec<String> {
    files
        .iter()
        .filter(|rel| {
            rel.rsplit_once('.')
                .is_some_and(|(_, ext)| exts.iter().any(|e| ext.eq_ignore_ascii_case(e)))
        })
        .cloned()
        .collect()
}

fn is_workflow_yaml(rel: &str) -> bool {
    rel.starts_with(".github/workflows/")
        && (has_ext_ignore_case(rel, "yml") || has_ext_ignore_case(rel, "yaml"))
}

fn is_dockerfile(rel: &str) -> bool {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    base.eq_ignore_ascii_case("dockerfile")
        || base
            .get(..11)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("dockerfile."))
}

fn has_ext_ignore_case(rel: &str, want: &str) -> bool {
    rel.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case(want))
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn filter_kubeconform_candidates(repo_dir: &Path, files: &[String]) -> Vec<String> {
    files
        .iter()
        .filter(|rel| {
            if !(has_ext_ignore_case(rel, "yaml") || has_ext_ignore_case(rel, "yml")) {
                return false;
            }
            if rel
                .get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(".github/"))
            {
                return false;
            }
            let base = rel.rsplit('/').next().unwrap_or(rel.as_str());
            if base.eq_ignore_ascii_case("kustomization.yaml")
                || base.eq_ignore_ascii_case("chart.yaml")
                || base.eq_ignore_ascii_case("values.yaml")
            {
                return false;
            }
            if !(contains_ascii_ignore_case(rel, "k8s/")
                || contains_ascii_ignore_case(rel, "manifests/")
                || contains_ascii_ignore_case(rel, "kubernetes/")
                || contains_ascii_ignore_case(rel, "deploy/"))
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

fn build_diagnostics_plan(
    repo_dir: &Path,
    changed_files: &[String],
    modified_lockfiles: &HashSet<String>,
    kubeconform_cache_dir: &Path,
) -> DiagnosticsPlan {
    let canon_repo = fs::canonicalize(repo_dir).ok();
    let rust_roots = collect_project_roots(
        repo_dir,
        changed_files,
        &["rs"],
        &["Cargo.toml"],
        MarkerSearchMode::Highest,
    );
    let go_roots = collect_project_roots(
        repo_dir,
        changed_files,
        &["go"],
        &["go.mod"],
        MarkerSearchMode::Nearest,
    );
    let ts_files = filter_by_ext(changed_files, &["ts", "tsx", "js", "jsx", "mjs", "cjs"]);
    let (node_installs, tsc_roots) = if ts_files.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        let installs = collect_roots_from_files(
            repo_dir,
            &ts_files,
            &["pnpm-lock.yaml", "package-lock.json"],
            MarkerSearchMode::Nearest,
        )
        .into_iter()
        .filter_map(|root| {
            let cmd = plan_node_install_command(repo_dir, &root, modified_lockfiles)?;
            Some((root, cmd))
        })
        .collect();
        let tsc = collect_roots_from_files(
            repo_dir,
            &ts_files,
            &["tsconfig.json"],
            MarkerSearchMode::Nearest,
        )
        .into_iter()
        .filter(|root| !is_empty_files_base_tsconfig(&root.join("tsconfig.json")))
        .collect();
        (installs, tsc)
    };
    let k8s_files = filter_kubeconform_candidates(repo_dir, changed_files);
    if !k8s_files.is_empty() {
        let _ = fs::create_dir_all(kubeconform_cache_dir);
    }
    DiagnosticsPlan {
        canon_repo,
        rust_roots,
        go_roots,
        ts_files,
        node_installs,
        tsc_roots,
        k8s_files,
    }
}

fn is_empty_files_base_tsconfig(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(obj) = parsed.as_object() else {
        return false;
    };
    obj.get("files")
        .and_then(serde_json::Value::as_array)
        .is_some_and(Vec::is_empty)
        && !obj.contains_key("include")
}

fn collect_project_roots(
    repo_dir: &Path,
    changed_files: &[String],
    exts: &[&str],
    markers: &[&str],
    mode: MarkerSearchMode,
) -> Vec<PathBuf> {
    let matched = filter_by_ext(changed_files, exts);
    if matched.is_empty() {
        return Vec::new();
    }
    collect_roots_from_files(repo_dir, &matched, markers, mode)
}

fn collect_roots_from_files(
    repo_dir: &Path,
    files: &[String],
    markers: &[&str],
    mode: MarkerSearchMode,
) -> Vec<PathBuf> {
    if mode == MarkerSearchMode::Highest && markers.iter().any(|m| repo_dir.join(m).is_file()) {
        return vec![repo_dir.to_path_buf()];
    }
    let mut roots = BTreeSet::new();
    for rel in files {
        if let Some(root) = find_ancestor_with_marker(repo_dir, rel, markers, mode) {
            roots.insert(root);
        }
    }
    roots.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn finalize_diagnostics_sorts_dedups_scopes_and_truncates() {
        let warn_a = StaticDiagnostic {
            tool: "tsc".to_string(),
            severity: StaticDiagnosticSeverity::Warning,
            path: "a.ts".to_string(),
            line: 2,
            column: 3,
            code: "TS6133".to_string(),
            message: "unused var".to_string(),
        };
        let err_z = StaticDiagnostic {
            tool: "cargo-clippy".to_string(),
            severity: StaticDiagnosticSeverity::Error,
            path: "z.rs".to_string(),
            line: 4,
            column: 1,
            code: "E0308".to_string(),
            message: "broken caller".to_string(),
        };
        let info_other = StaticDiagnostic {
            tool: "ruff".to_string(),
            severity: StaticDiagnosticSeverity::Info,
            path: "untouched.py".to_string(),
            line: 1,
            column: 1,
            code: "I001".to_string(),
            message: "skip untouched info".to_string(),
        };
        let info_changed = StaticDiagnostic {
            tool: "ruff".to_string(),
            severity: StaticDiagnosticSeverity::Info,
            path: "a.ts".to_string(),
            line: 3,
            column: 1,
            code: "I002".to_string(),
            message: "keep changed info".to_string(),
        };
        let raw = vec![
            warn_a.clone(),
            warn_a,
            info_other,
            err_z,
            info_changed,
            StaticDiagnostic {
                tool: "cargo-clippy".to_string(),
                severity: StaticDiagnosticSeverity::Warning,
                path: "untouched.rs".to_string(),
                line: 9,
                column: 1,
                code: "dead_code".to_string(),
                message: "old warning".to_string(),
            },
        ];
        let changed = vec!["a.ts".to_string()];
        let summary = finalize_diagnostics(raw, &changed, vec!["w1".to_string()]);
        assert_eq!(summary.total_diagnostics, 3);
        assert!(!summary.truncated);
        assert_eq!(summary.warnings, vec!["w1"]);
        assert_eq!(summary.diagnostics[0].path, "z.rs");
        assert_eq!(summary.diagnostics[1].path, "a.ts");
        assert_eq!(
            summary.diagnostics[1].severity,
            StaticDiagnosticSeverity::Warning
        );
        assert_eq!(
            summary.diagnostics[2].severity,
            StaticDiagnosticSeverity::Info
        );
        assert_eq!(summary.counts_by_tool.get("tsc"), Some(&1));

        let many: Vec<StaticDiagnostic> = (0..205)
            .map(|i| StaticDiagnostic {
                tool: "oxlint".to_string(),
                severity: StaticDiagnosticSeverity::Error,
                path: format!("f{i:03}.ts"),
                line: 1,
                column: 1,
                code: "E".to_string(),
                message: "err".to_string(),
            })
            .collect();
        let capped = finalize_diagnostics(many, &[], Vec::new());
        assert!(capped.truncated);
        assert_eq!(capped.total_diagnostics, 205);
        assert_eq!(capped.diagnostics.len(), MAX_DIAGNOSTICS_RETURNED);
        assert_eq!(capped.counts_by_tool.get("oxlint"), Some(&205));
    }

    #[test]
    fn collect_project_roots_handles_nested_cargo_workspace_without_root_manifest() {
        let tmp = TempDir::new().unwrap();
        let member = tmp.path().join("backend/crates/api/src");
        fs::create_dir_all(&member).unwrap();
        fs::write(tmp.path().join("backend/Cargo.toml"), "[workspace]\n").unwrap();
        fs::write(
            tmp.path().join("backend/crates/api/Cargo.toml"),
            "[package]\n",
        )
        .unwrap();
        fs::write(member.join("lib.rs"), "pub fn f() {}\n").unwrap();

        let roots = collect_project_roots(
            tmp.path(),
            &["backend/crates/api/src/lib.rs".to_string()],
            &["rs"],
            &["Cargo.toml"],
            MarkerSearchMode::Highest,
        );
        assert_eq!(roots, vec![tmp.path().join("backend")]);
    }

    #[test]
    fn plan_diagnostics_separates_lockfile_roots_and_skips_empty_base_tsconfig() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path();
        fs::create_dir_all(repo.join("web")).unwrap();
        fs::write(repo.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
        fs::write(repo.join("tsconfig.json"), r#"{ "files": [] }"#).unwrap();
        fs::write(repo.join("root.ts"), "export const x = 1;\n").unwrap();
        fs::write(repo.join("web/package.json"), r#"{ "name": "web" }"#).unwrap();
        fs::write(repo.join("web/tsconfig.json"), r#"{ "include": ["."] }"#).unwrap();
        fs::write(repo.join("web/app.ts"), "export const y = 2;\n").unwrap();

        let web_only = build_diagnostics_plan(
            repo,
            &["web/app.ts".to_string()],
            &HashSet::new(),
            &repo.join("kubeconform"),
        );
        assert_eq!(web_only.node_installs.len(), 1);
        assert_eq!(web_only.node_installs[0].0, repo);
        assert_eq!(web_only.node_installs[0].1.program, "pnpm");
        assert_eq!(web_only.tsc_roots, vec![repo.join("web")]);

        let with_root = build_diagnostics_plan(
            repo,
            &["root.ts".to_string(), "web/app.ts".to_string()],
            &HashSet::new(),
            &repo.join("kubeconform"),
        );
        assert_eq!(with_root.node_installs.len(), 1);
        assert_eq!(with_root.node_installs[0].0, repo);
        assert_eq!(with_root.tsc_roots, vec![repo.join("web")]);
    }

    #[test]
    fn is_empty_files_base_tsconfig_matches_only_empty_files_without_include() {
        let tmp = TempDir::new().unwrap();
        let cases = [
            ("base.json", r#"{ "files": [] }"#, true),
            (
                "with-include.json",
                r#"{ "files": [], "include": ["src"] }"#,
                false,
            ),
            ("no-files.json", r#"{ "compilerOptions": {} }"#, false),
            (
                "commented.json",
                "{\n  // comment\n  \"files\": []\n}\n",
                false,
            ),
        ];
        for (name, content, expected) in cases {
            let path = tmp.path().join(name);
            fs::write(&path, content).unwrap();
            assert_eq!(is_empty_files_base_tsconfig(&path), expected, "{name}");
        }
    }
}
