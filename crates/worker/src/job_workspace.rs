//! Ephemeral per-job full-repo workspace materialization and skill filtering.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use krakozhia_artifacts::{
    ArtifactError, ArtifactKey, ArtifactStore, extract_repo_snapshot_async, remove_read_only_tree,
    write_under_root,
};
use krakozhia_protocol::lang::{infer_review_language, normalize_language};
use krakozhia_protocol::lsp::{LSP_MCP_SERVER_NAME, LSP_MCP_TOOL_NAMES};
use krakozhia_protocol::sanitize_inline;
use krakozhia_protocol::skill::{
    SkillsBundleEntry, SkillsBundleManifest, skill_matches_any_path, skill_matches_repo,
};
use krakozhia_protocol::temporal::ReviewActivityContext;
use serde_json::json;
use uuid::Uuid;

use crate::skills_cache::{SkillsBundleLease, WorkspaceError, sanitize_segment};

const DEFAULT_CATALOG_INTRO: &str = "Consult any skill below whose domain, language, or framework matches the reviewed diff. Read its `SKILL.md` and relevant files under its `references/` directory before reporting findings in that domain.";

/// Removes leftover `<work_root>/jobs` directories left behind by a previous crash or OOMKill.
pub(crate) fn prune_leftover_jobs(work_root: &Path) {
    let jobs_root = work_root.join("jobs");
    if jobs_root.exists() {
        remove_read_only_tree(&jobs_root);
    }
}

fn cleanup_job_dir_sync(job_dir: &Path, jobs_root: &Path) {
    remove_read_only_tree(job_dir);
    let mut cur = job_dir.parent();
    while let Some(dir) = cur {
        if dir == jobs_root || !dir.starts_with(jobs_root) {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

struct JobDirGuard {
    job_dir: Option<PathBuf>,
    jobs_root: PathBuf,
}

impl JobDirGuard {
    fn new(job_dir: PathBuf, jobs_root: PathBuf) -> Self {
        Self {
            job_dir: Some(job_dir),
            jobs_root,
        }
    }

    async fn cleanup(mut self) {
        if let Some(dir) = self.job_dir.take() {
            let jobs_root = self.jobs_root.clone();
            let _ =
                tokio::task::spawn_blocking(move || cleanup_job_dir_sync(&dir, &jobs_root)).await;
        }
    }
}

impl Drop for JobDirGuard {
    fn drop(&mut self) {
        let Some(dir) = self.job_dir.take() else {
            return;
        };
        let jobs_root = self.jobs_root.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || cleanup_job_dir_sync(&dir, &jobs_root));
        } else {
            cleanup_job_dir_sync(&dir, &jobs_root);
        }
    }
}

struct TouchedFile<'a> {
    path: &'a String,
    lang: Option<&'static str>,
}

fn filter_bundle_skills(
    manifest: &SkillsBundleManifest,
    ctx: &ReviewActivityContext,
    touched_paths: &[String],
    explicit_assigned: Option<&[String]>,
    lens: Option<&str>,
) -> Vec<SkillsBundleEntry> {
    if let Some(assigned) = explicit_assigned {
        return manifest
            .skills
            .iter()
            .filter(|sk| {
                assigned
                    .iter()
                    .any(|name| name.trim().eq_ignore_ascii_case(sk.name.trim()))
            })
            .cloned()
            .collect();
    }

    let touched_files: Vec<TouchedFile<'_>> = touched_paths
        .iter()
        .map(|path| {
            let inferred = infer_review_language(path);
            TouchedFile {
                path,
                lang: (!inferred.is_empty()).then_some(inferred),
            }
        })
        .collect();
    let gate_langs: Vec<String> = ctx
        .gate
        .languages
        .iter()
        .filter_map(|l| normalize_language(l).ok())
        .collect();

    manifest
        .skills
        .iter()
        .filter(|sk| {
            if !sk.repo_patterns.is_empty()
                && !skill_matches_repo(&sk.repo_patterns, &ctx.repo_full_name)
            {
                return false;
            }
            let skill_langs: Vec<String> = sk
                .languages
                .iter()
                .filter_map(|l| normalize_language(l).ok())
                .collect();
            let has_langs = !skill_langs.is_empty();
            let has_paths = !sk.path_patterns.is_empty();
            let content_match = if !touched_files.is_empty() {
                match (has_langs, has_paths) {
                    (true, true) => touched_files.iter().any(|file| {
                        file.lang
                            .is_some_and(|lang| skill_langs.iter().any(|s| s == lang))
                            && skill_matches_any_path(
                                &sk.path_patterns,
                                std::slice::from_ref(file.path),
                            )
                    }),
                    (true, false) => touched_files.iter().any(|file| {
                        file.lang
                            .is_some_and(|lang| skill_langs.iter().any(|s| s == lang))
                    }),
                    (false, true) => skill_matches_any_path(&sk.path_patterns, touched_paths),
                    (false, false) => true,
                }
            } else {
                let lang_ok =
                    !has_langs || skill_langs.iter().any(|lang| gate_langs.contains(lang));
                lang_ok && !has_paths
            };
            if !content_match {
                return false;
            }
            if let Some(target_lens) = lens
                && !sk.lenses.is_empty()
                && !sk
                    .lenses
                    .iter()
                    .any(|l| l.trim().eq_ignore_ascii_case(target_lens))
            {
                return false;
            }
            true
        })
        .cloned()
        .collect()
}

/// Prepared ephemeral job workspace containing the full extracted repository.
pub struct JobWorkspace {
    /// Ephemeral job directory holding `repo/`, `before/`, `diff.patch`, optional `delta.patch`, `review.json`, and outputs.
    pub job_dir: PathBuf,
    /// Full repository directory passed as CLI `cwd` (`<job_dir>/repo`).
    pub repo_dir: PathBuf,
    /// Optional delta diff file (`<job_dir>/delta.patch`) for Revision 2+ delta audits.
    pub delta_patch_path: Option<PathBuf>,
    /// Optional previous revision repository directory for delta audits (`<job_dir>/base/repo`).
    pub base_repo_dir: Option<PathBuf>,
    pub review_json_path: PathBuf,
    pub prior_decisions_path: Option<PathBuf>,
    pub static_diagnostics_path: Option<PathBuf>,
    pub lsp_mcp_enabled: bool,
    pub host_skills_path: PathBuf,
    /// Matched skill directories passed via `--add-dir` to the reviewer CLI.
    pub skill_dirs: Vec<PathBuf>,
    /// Matched review skill entries filtered against full `meta.json` changed paths.
    pub staged_skills: Vec<SkillsBundleEntry>,
    dir_guard: JobDirGuard,
    _bundle_lease: Option<SkillsBundleLease>,
}

impl JobWorkspace {
    /// Removes the ephemeral per-attempt job directory and empty parent directories.
    pub async fn cleanup(self) {
        self.dir_guard.cleanup().await;
    }
}

/// Parameters for materializing one full-repo reviewer job workspace.
pub struct MaterializeJobRequest<'a> {
    pub work_root: &'a Path,
    pub artifacts: &'a ArtifactStore,
    pub bundle_root: &'a Path,
    pub bundle_manifest: &'a SkillsBundleManifest,
    /// Optional active skills bundle lease held until workspace cleanup.
    pub bundle_lease: Option<SkillsBundleLease>,
    pub ctx: &'a ReviewActivityContext,
    pub node_key: &'a str,
    /// Optional explicit skill names assigned by the planner.
    pub skill_filter: Option<&'a [String]>,
    pub lens_slug: Option<&'a str>,
    /// When true in delta mode, scope skill path matching to `meta.delta_changed_files`.
    pub use_delta_skill_scope: bool,
    /// When true, stage `STATIC_DIAGNOSTICS.md` if `ctx.static_diagnostics_md` is non-empty.
    pub stage_static_diagnostics: bool,
    /// When set, write `.agents/mcp_config.json` pointing `krakozhia_lsp` at this URL.
    pub lsp_mcp_url: Option<&'a str>,
}

/// Downloads `reviews/{id}/rev-{n}-{attempt}.tar.zst`, optional base snapshot, and writes guidance files.
///
/// Removes the ephemeral `job_dir` automatically on error, cancellation, or drop.
pub async fn materialize_repo_job(
    req: MaterializeJobRequest<'_>,
) -> Result<JobWorkspace, WorkspaceError> {
    let snap_key = ArtifactKey::parse(&req.ctx.snapshot_key)?;
    let snap_bytes = req.artifacts.get_bytes(&snap_key).await?;

    let jobs_root = req.work_root.join("jobs");
    let job_dir = jobs_root
        .join(sanitize_segment(&req.ctx.review_id))
        .join(sanitize_segment(req.node_key))
        .join(format!("run-{}", Uuid::new_v4().simple()));
    let dir_guard = JobDirGuard::new(job_dir.clone(), jobs_root);
    let setup_result: Result<PreparedJobDir, WorkspaceError> = async {
        let meta = extract_repo_snapshot_async(snap_bytes, job_dir.clone()).await?;

        let base_repo_dir = if let Some(raw_base_key) = req.ctx.base_snapshot_key.as_deref()
            && !raw_base_key.trim().is_empty()
        {
            let base_key = ArtifactKey::parse(raw_base_key)?;
            let base_bytes = req.artifacts.get_bytes(&base_key).await?;
            let base_dir = job_dir.join("base");
            extract_repo_snapshot_async(base_bytes, base_dir.clone()).await?;
            Some(base_dir.join("repo"))
        } else {
            None
        };

        // Derive the touched-path list from extracted `meta.json` so Temporal payloads stay small
        // while skill path matching covers every changed file (scoped to delta files when requested).
        let active_meta_files = if req.use_delta_skill_scope && !meta.delta_changed_files.is_empty()
        {
            &meta.delta_changed_files
        } else {
            &meta.changed_files
        };
        let full_touched_paths: Vec<String> = if active_meta_files.is_empty() {
            if req.use_delta_skill_scope && !req.ctx.gate.delta_touched_paths.is_empty() {
                req.ctx.gate.delta_touched_paths.clone()
            } else {
                req.ctx.gate.touched_paths.clone()
            }
        } else {
            active_meta_files
                .iter()
                .filter(|f| !matches!(f.omitted_reason.trim(), "binary" | "submodule"))
                .map(|f| f.path.clone())
                .collect()
        };
        let staged_skills = filter_bundle_skills(
            req.bundle_manifest,
            req.ctx,
            &full_touched_paths,
            req.skill_filter,
            req.lens_slug,
        );

        let review_json_bytes = serde_json::to_vec_pretty(&json!({
            "review_id": req.ctx.review_id,
            "audit_id": req.ctx.audit_id,
            "project": req.ctx.project,
            "repo_full_name": req.ctx.repo_full_name,
            "title": req.ctx.title,
            "branch": req.ctx.branch,
            "base_ref": req.ctx.base_ref,
            "base_sha": req.ctx.base_sha,
            "revision": req.ctx.revision,
            "summary_md": req.ctx.summary_md,
            "step_summary_md": req.ctx.step_summary_md,
        }))
        .map_err(|err| WorkspaceError::Artifact(ArtifactError::Json(err)))?;

        let prior_decisions_md = req.ctx.prior_decisions_md.clone();
        let static_diagnostics_md = if req.stage_static_diagnostics {
            req.ctx.static_diagnostics_md.clone()
        } else {
            String::new()
        };
        let lsp_mcp_url = req
            .lsp_mcp_url
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string);
        let setup_job_dir = job_dir.clone();
        let setup_bundle_root = req.bundle_root.to_path_buf();
        let setup_skills = staged_skills.clone();
        let written =
            tokio::task::spawn_blocking(move || -> Result<WrittenGuidance, WorkspaceError> {
                let skill_entries: Vec<StagedSkillDir> = setup_skills
                    .into_iter()
                    .filter_map(|entry| {
                        krakozhia_protocol::skill::validate_skill_name(&entry.name).ok()?;
                        let dir = setup_bundle_root.join(&entry.name);
                        dir.is_dir().then_some(StagedSkillDir { entry, dir })
                    })
                    .collect();

                write_under_root(&setup_job_dir, "review.json", &review_json_bytes, 0o400)?;
                let delta_candidate = setup_job_dir.join("delta.patch");
                let delta_patch_path = delta_candidate.is_file().then_some(delta_candidate);

                let prior_trimmed = prior_decisions_md.trim();
                let prior_decisions_path = if prior_trimmed.is_empty() {
                    None
                } else {
                    write_under_root(
                        &setup_job_dir,
                        "PRIOR_DECISIONS.md",
                        format!("{prior_trimmed}\n").as_bytes(),
                        0o400,
                    )?;
                    Some(setup_job_dir.join("PRIOR_DECISIONS.md"))
                };

                let diag_trimmed = static_diagnostics_md.trim();
                let static_diagnostics_path = if diag_trimmed.is_empty() {
                    None
                } else {
                    write_under_root(
                        &setup_job_dir,
                        "STATIC_DIAGNOSTICS.md",
                        format!("{diag_trimmed}\n").as_bytes(),
                        0o400,
                    )?;
                    Some(setup_job_dir.join("STATIC_DIAGNOSTICS.md"))
                };

                let lsp_mcp_enabled = if let Some(url) = lsp_mcp_url.as_deref() {
                    let mcp_bytes = render_mcp_config_bytes(url)?;
                    write_under_root(&setup_job_dir, ".agents/mcp_config.json", &mcp_bytes, 0o400)?;
                    true
                } else {
                    false
                };

                let catalog = render_catalog(&skill_entries);
                write_under_root(&setup_job_dir, "HOST_SKILLS.md", catalog.as_bytes(), 0o400)?;

                let skill_dirs = skill_entries.into_iter().map(|s| s.dir).collect();
                Ok(WrittenGuidance {
                    delta_patch_path,
                    prior_decisions_path,
                    static_diagnostics_path,
                    lsp_mcp_enabled,
                    skill_dirs,
                })
            })
            .await??;

        Ok(PreparedJobDir {
            delta_patch_path: written.delta_patch_path,
            base_repo_dir,
            prior_decisions_path: written.prior_decisions_path,
            static_diagnostics_path: written.static_diagnostics_path,
            lsp_mcp_enabled: written.lsp_mcp_enabled,
            skill_dirs: written.skill_dirs,
            staged_skills,
        })
    }
    .await;

    match setup_result {
        Ok(parts) => Ok(JobWorkspace {
            repo_dir: job_dir.join("repo"),
            delta_patch_path: parts.delta_patch_path,
            base_repo_dir: parts.base_repo_dir,
            review_json_path: job_dir.join("review.json"),
            prior_decisions_path: parts.prior_decisions_path,
            static_diagnostics_path: parts.static_diagnostics_path,
            lsp_mcp_enabled: parts.lsp_mcp_enabled,
            host_skills_path: job_dir.join("HOST_SKILLS.md"),
            job_dir,
            skill_dirs: parts.skill_dirs,
            staged_skills: parts.staged_skills,
            dir_guard,
            _bundle_lease: req.bundle_lease,
        }),
        Err(err) => {
            dir_guard.cleanup().await;
            Err(err)
        }
    }
}

struct PreparedJobDir {
    delta_patch_path: Option<PathBuf>,
    base_repo_dir: Option<PathBuf>,
    prior_decisions_path: Option<PathBuf>,
    static_diagnostics_path: Option<PathBuf>,
    lsp_mcp_enabled: bool,
    skill_dirs: Vec<PathBuf>,
    staged_skills: Vec<SkillsBundleEntry>,
}

struct WrittenGuidance {
    delta_patch_path: Option<PathBuf>,
    prior_decisions_path: Option<PathBuf>,
    static_diagnostics_path: Option<PathBuf>,
    lsp_mcp_enabled: bool,
    skill_dirs: Vec<PathBuf>,
}

fn render_mcp_config_bytes(server_url: &str) -> Result<Vec<u8>, WorkspaceError> {
    let mut tools = serde_json::Map::with_capacity(LSP_MCP_TOOL_NAMES.len());
    for tool_name in LSP_MCP_TOOL_NAMES {
        tools.insert(tool_name.to_string(), json!({ "eager": true }));
    }
    let payload = json!({
        "mcpServers": {
            LSP_MCP_SERVER_NAME: {
                "serverUrl": server_url,
                "tools": tools,
            }
        }
    });
    serde_json::to_vec_pretty(&payload)
        .map_err(|err| WorkspaceError::Artifact(ArtifactError::Json(err)))
}

struct StagedSkillDir {
    entry: SkillsBundleEntry,
    dir: PathBuf,
}

fn render_catalog(entries: &[StagedSkillDir]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Available Review Skills\n\n{DEFAULT_CATALOG_INTRO}\n"
    );
    if !entries.is_empty() {
        out.push_str("Skill roots: ");
        for (i, item) in entries.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "`{}`", item.dir.display());
        }
        out.push_str("\n\n");
    }
    for item in entries {
        let path = item.dir.join("SKILL.md");
        let name = sanitize_inline(&item.entry.name, None);
        let desc = sanitize_inline(&item.entry.description, None);
        if desc.is_empty() {
            let _ = writeln!(out, "- `{name}` (`{}`)", path.display());
        } else {
            let _ = writeln!(out, "- `{name}` (`{}`): {desc}", path.display());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use krakozhia_protocol::temporal::AuditManifestGate;

    use super::*;

    #[test]
    fn filter_bundle_skills_respects_explicit_repo_language_path_and_lens() {
        let manifest = SkillsBundleManifest {
            skills: vec![
                SkillsBundleEntry {
                    name: "rust-core".to_string(),
                    languages: vec!["rust".to_string()],
                    lenses: vec!["correctness-security".to_string()],
                    ..Default::default()
                },
                SkillsBundleEntry {
                    name: "roadrunner-only".to_string(),
                    repo_patterns: vec!["roadrunner-server/*".to_string()],
                    ..Default::default()
                },
                SkillsBundleEntry {
                    name: "workflow-only".to_string(),
                    path_patterns: vec!["**/workflows/**".to_string()],
                    ..Default::default()
                },
            ],
        };
        let ctx = ReviewActivityContext {
            project: "aws-lambda".to_string(),
            repo_full_name: "roadrunner-server/aws-lambda".to_string(),
            gate: AuditManifestGate {
                languages: vec!["Rust".to_string()],
                touched_paths: vec!["crates/workflow/src/workflows/review.rs".to_string()],
                ..Default::default()
            },
            ..Default::default()
        };

        let paths = vec!["crates/workflow/src/workflows/review.rs".to_string()];
        let matched: Vec<String> =
            filter_bundle_skills(&manifest, &ctx, &paths, None, Some("correctness-security"))
                .into_iter()
                .map(|s| s.name)
                .collect();
        assert_eq!(
            matched,
            vec!["rust-core", "roadrunner-only", "workflow-only"]
        );

        let wrong_repo = ReviewActivityContext {
            repo_full_name: "other/aws-lambda".to_string(),
            ..ctx.clone()
        };
        let wrong_lens =
            filter_bundle_skills(&manifest, &wrong_repo, &paths, None, Some("infra-ops"));
        assert_eq!(
            wrong_lens.into_iter().map(|s| s.name).collect::<Vec<_>>(),
            vec!["workflow-only"]
        );

        let explicit = filter_bundle_skills(
            &manifest,
            &ctx,
            &paths,
            Some(&["ROADRUNNER-ONLY".to_string()]),
            None,
        );
        assert_eq!(explicit.len(), 1);
        assert_eq!(explicit[0].name, "roadrunner-only");

        // Explicit empty assignment stays empty and never falls through to auto-matching.
        let empty_explicit = filter_bundle_skills(&manifest, &ctx, &paths, Some(&[]), None);
        assert!(empty_explicit.is_empty());

        // Language and path_patterns must match the same touched file (no cross-file false hit).
        let cross_manifest = SkillsBundleManifest {
            skills: vec![SkillsBundleEntry {
                name: "rust-workflow".to_string(),
                languages: vec!["rust".to_string()],
                path_patterns: vec!["**/workflows/**".to_string()],
                ..Default::default()
            }],
        };
        let cross_paths = vec![
            "src/main.rs".to_string(),
            ".github/workflows/ci.yml".to_string(),
        ];
        assert!(filter_bundle_skills(&cross_manifest, &ctx, &cross_paths, None, None).is_empty());
        let cross_hit: Vec<String> =
            filter_bundle_skills(&cross_manifest, &ctx, &paths, None, None)
                .into_iter()
                .map(|s| s.name)
                .collect();
        assert_eq!(cross_hit, vec!["rust-workflow"]);

        // Delta paths override full-branch ctx.gate.languages (rust-core must not match README.md).
        let delta_paths = vec!["README.md".to_string()];
        let delta_matched: Vec<String> = filter_bundle_skills(
            &manifest,
            &ctx,
            &delta_paths,
            None,
            Some("correctness-security"),
        )
        .into_iter()
        .map(|s| s.name)
        .collect();
        assert_eq!(delta_matched, vec!["roadrunner-only"]);
    }

    #[test]
    fn repo_manifest_routes_active_stacks_accurately() {
        struct RouteCase {
            name: &'static str,
            repo: &'static str,
            paths: &'static [&'static str],
            gate_langs: &'static [&'static str],
            lens: Option<&'static str>,
            must_include: &'static [&'static str],
            must_exclude: &'static [&'static str],
        }

        let manifest_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../review-skills/manifest.json");
        let raw = fs::read_to_string(&manifest_path).expect("read review-skills manifest");
        let parsed: krakozhia_protocol::skill::BundleManifestFile =
            serde_json::from_str(&raw).expect("parse manifest");
        let manifest = SkillsBundleManifest {
            skills: parsed
                .skills
                .into_iter()
                .map(|entry| {
                    entry
                        .to_bundle_entry(String::new(), String::new())
                        .expect("normalize manifest skill entry")
                })
                .collect(),
        };

        let cases = [
            RouteCase {
                name: "krakozhia_rust_store",
                repo: "rustatian/krakozhia",
                paths: &["crates/kb/src/store/kb/search.rs"],
                gate_langs: &[],
                lens: None,
                must_include: &["postgres-best-practices", "rust-c-rules"],
                must_exclude: &["typescript-web-rules", "aws-iam", "securing-s3-buckets"],
            },
            RouteCase {
                name: "krakozhia_temporal_activities",
                repo: "rustatian/krakozhia",
                paths: &["crates/worker/src/activities/planner.rs"],
                gate_langs: &[],
                lens: None,
                must_include: &["temporal-developer", "rust-c-rules"],
                must_exclude: &[],
            },
            RouteCase {
                name: "infra_manifests_worker_yaml",
                repo: "rustatian/infrastructure",
                paths: &["k8s/applications/krakozhia/manifests/05-worker.yaml"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["kubernetes-skill"],
                must_exclude: &[],
            },
            RouteCase {
                name: "root_numbered_deployment_yaml",
                repo: "rustatian/infrastructure",
                paths: &["02-deployment.yaml"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["kubernetes-skill"],
                must_exclude: &[],
            },
            RouteCase {
                name: "gha_composite_action_shell",
                repo: "rustatian/krakozhia",
                paths: &[".github/actions/setup/run.sh"],
                gate_langs: &[],
                lens: Some("correctness-security"),
                must_include: &["github-actions-hardening"],
                must_exclude: &[],
            },
            RouteCase {
                name: "gha_dependabot_yaml",
                repo: "rustatian/krakozhia",
                paths: &[".github/dependabot.yml"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["github-actions-hardening"],
                must_exclude: &[],
            },
            RouteCase {
                name: "fish_shell_script",
                repo: "rustatian/dotfiles",
                paths: &["scripts/deploy.fish"],
                gate_langs: &[],
                lens: Some("standards-simplification"),
                must_include: &["docs-and-pr-rules"],
                must_exclude: &[],
            },
            RouteCase {
                name: "temporal_dashboard_json",
                repo: "rustatian/infrastructure",
                paths: &["dashboards/temporal-worker.json"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["temporal-observability", "dashboarding"],
                must_exclude: &[],
            },
            RouteCase {
                name: "non_temporal_dashboard_json",
                repo: "rustatian/infrastructure",
                paths: &["dashboards/postgres-overview.json"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["dashboarding"],
                must_exclude: &["temporal-observability"],
            },
            RouteCase {
                name: "redlamp_tsx",
                repo: "rustatian/redlamp.me",
                paths: &["web/src/App.tsx"],
                gate_langs: &[],
                lens: None,
                must_include: &["typescript-web-rules"],
                must_exclude: &["rust-c-rules", "go-rules", "swift-rules"],
            },
            RouteCase {
                name: "redlamp_ts_db",
                repo: "rustatian/redlamp.me",
                paths: &["server/src/db/queries.ts"],
                gate_langs: &[],
                lens: None,
                must_include: &["typescript-web-rules", "postgres-best-practices"],
                must_exclude: &[],
            },
            RouteCase {
                name: "gcp_terraform_no_aws_false_positive",
                repo: "rustatian/redlamp.me",
                paths: &["infra/main.tf"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["terraform-rules"],
                must_exclude: &["terraform-test", "aws-iam", "securing-s3-buckets"],
            },
            RouteCase {
                name: "terraform_unit_test",
                repo: "rustatian/reflection_read",
                paths: &["infra/tests/cloudrun_unit_test.tftest.hcl"],
                gate_langs: &[],
                lens: Some("tests-verification"),
                must_include: &["terraform-test"],
                must_exclude: &[],
            },
            RouteCase {
                name: "aws_iam_terraform",
                repo: "roadrunner-server/aws-lambda",
                paths: &["infra/aws_iam_roles.tf"],
                gate_langs: &[],
                lens: Some("correctness-security"),
                must_include: &["terraform-rules", "aws-iam", "roadrunner-rules"],
                must_exclude: &[],
            },
            RouteCase {
                name: "aws_s3_terraform",
                repo: "rustatian/infrastructure",
                paths: &["infra/s3_backup_bucket.tf"],
                gate_langs: &[],
                lens: Some("correctness-security"),
                must_include: &["terraform-rules", "securing-s3-buckets"],
                must_exclude: &[],
            },
            RouteCase {
                name: "dockerfile_suffix_style",
                repo: "rapira-rs/benchmarks",
                paths: &["tests/box.Dockerfile"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["dockerfile-rules"],
                must_exclude: &[],
            },
            RouteCase {
                name: "dockerfile_prefix_style",
                repo: "rustatian/krakozhia",
                paths: &["deploy/docker/Dockerfile.worker"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["dockerfile-rules"],
                must_exclude: &[],
            },
            RouteCase {
                name: "talos_config",
                repo: "rustatian/infrastructure",
                paths: &["talos/controlplane.yaml"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["siderolabs"],
                must_exclude: &[],
            },
            RouteCase {
                name: "talconfig_root_yaml",
                repo: "rustatian/infrastructure",
                paths: &["talconfig.yaml"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["siderolabs"],
                must_exclude: &[],
            },
            RouteCase {
                name: "gcp_iam_tf_not_aws",
                repo: "rustatian/redlamp.me",
                paths: &["infra/iam.tf"],
                gate_langs: &[],
                lens: Some("correctness-security"),
                must_include: &["terraform-rules"],
                must_exclude: &["aws-iam", "securing-s3-buckets"],
            },
            RouteCase {
                name: "non_aws_retry_policy_json",
                repo: "rustatian/krakozhia",
                paths: &["config/retry_policy.json"],
                gate_langs: &[],
                lens: Some("correctness-security"),
                must_include: &[],
                must_exclude: &["aws-iam"],
            },
            RouteCase {
                name: "gha_release_workflow_not_k8s",
                repo: "rustatian/krakozhia",
                paths: &[".github/workflows/release-workflow.yml"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["github-actions-hardening"],
                must_exclude: &["kubernetes-skill"],
            },
            RouteCase {
                name: "omni_ts_excluded_by_language",
                repo: "rustatian/redlamp.me",
                paths: &["web/src/omni/client.ts"],
                gate_langs: &[],
                lens: None,
                must_include: &["typescript-web-rules"],
                must_exclude: &["siderolabs"],
            },
            RouteCase {
                name: "omnibox_yaml_excluded_by_path",
                repo: "rustatian/infrastructure",
                paths: &["config/omnibox.yaml"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &[],
                must_exclude: &["siderolabs"],
            },
            RouteCase {
                name: "temporal_plural_activities_go",
                repo: "roadrunner-server/roadrunner",
                paths: &["pkg/orders/activities.go"],
                gate_langs: &[],
                lens: None,
                must_include: &["go-rules", "temporal-developer"],
                must_exclude: &[],
            },
            RouteCase {
                name: "temporal_plural_activities_rs",
                repo: "rustatian/krakozhia",
                paths: &["crates/worker/src/activities.rs"],
                gate_langs: &[],
                lens: None,
                must_include: &["rust-c-rules", "temporal-developer"],
                must_exclude: &[],
            },
            RouteCase {
                name: "user_activity_go_not_temporal",
                repo: "roadrunner-server/roadrunner",
                paths: &["internal/user_activity.go"],
                gate_langs: &[],
                lens: None,
                must_include: &["go-rules"],
                must_exclude: &["temporal-developer"],
            },
            RouteCase {
                name: "terraform_uppercase_ext",
                repo: "rustatian/redlamp.me",
                paths: &["infra/MAIN.TF"],
                gate_langs: &[],
                lens: Some("infra-ops"),
                must_include: &["terraform-rules"],
                must_exclude: &[],
            },
            RouteCase {
                name: "empty_paths_language_fallback",
                repo: "rustatian/reflection_read",
                paths: &[],
                gate_langs: &["go", "swift", "terraform"],
                lens: None,
                must_include: &[
                    "go-rules",
                    "use-modern-go",
                    "swift-rules",
                    "terraform-rules",
                ],
                must_exclude: &[],
            },
        ];

        for case in cases {
            let ctx = ReviewActivityContext {
                repo_full_name: case.repo.to_string(),
                gate: AuditManifestGate {
                    languages: case.gate_langs.iter().map(|s| (*s).to_string()).collect(),
                    ..Default::default()
                },
                ..Default::default()
            };
            let touched_paths: Vec<String> = case.paths.iter().map(|s| (*s).to_string()).collect();
            let matched: Vec<String> =
                filter_bundle_skills(&manifest, &ctx, &touched_paths, None, case.lens)
                    .into_iter()
                    .map(|s| s.name)
                    .collect();
            for expected in case.must_include {
                assert!(
                    matched.iter().any(|name| name == expected),
                    "case {}: expected {expected:?} in {matched:?}",
                    case.name
                );
            }
            for forbidden in case.must_exclude {
                assert!(
                    !matched.iter().any(|name| name == forbidden),
                    "case {}: unexpected {forbidden:?} in {matched:?}",
                    case.name
                );
            }
        }
    }
}
