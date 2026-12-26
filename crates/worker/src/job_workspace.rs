//! Ephemeral per-job full-repo workspace materialization and skill filtering.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use krakozhia_artifacts::{
    ArtifactError, ArtifactKey, ArtifactStore, extract_repo_snapshot_async, remove_read_only_tree,
    write_under_root,
};
use krakozhia_protocol::lang::normalize_language;
use krakozhia_protocol::sanitize_inline;
use krakozhia_protocol::skill::{SkillsBundleEntry, SkillsBundleManifest, skill_matches_any_path};
use krakozhia_protocol::temporal::ReviewActivityContext;
use serde_json::json;
use uuid::Uuid;

use crate::skills_cache::{SkillsBundleLease, WorkspaceError, sanitize_segment};

/// Embedded bundled `krakozhia` skill written into every reviewer workspace.
pub const KRAKOZHIA_SKILL_MD: &str = include_str!("../../../skills/krakozhia/SKILL.md");

const DEFAULT_CATALOG_INTRO: &str = "Consult any skill below whose domain, language, or framework matches the reviewed diff. Read its `SKILL.md` and relevant files under its `references/` directory before reporting findings in that domain.";

/// Removes leftover `<work_root>/jobs` directories left behind by a previous crash or OOMKill.
pub fn prune_leftover_jobs(work_root: &Path) {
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

    fn disarm(&mut self) -> Option<PathBuf> {
        self.job_dir.take()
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

/// Filters packaged skills matching `ctx` project, languages, `touched_paths`, and optional lens.
pub fn filter_bundle_skills(
    manifest: &SkillsBundleManifest,
    ctx: &ReviewActivityContext,
    touched_paths: &[String],
    explicit_assigned: Option<&[String]>,
    lens: Option<&str>,
) -> Vec<SkillsBundleEntry> {
    if let Some(assigned) = explicit_assigned
        && !assigned.is_empty()
    {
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

    let project = ctx.project.trim();
    let langs: Vec<String> = ctx
        .gate
        .languages
        .iter()
        .filter_map(|l| normalize_language(l).ok())
        .collect();

    manifest
        .skills
        .iter()
        .filter(|sk| {
            let sk_project = sk.project.trim();
            if !sk_project.is_empty() && !sk_project.eq_ignore_ascii_case(project) {
                return false;
            }
            if !sk.languages.is_empty()
                && !sk.languages.iter().any(|l| {
                    normalize_language(l)
                        .ok()
                        .is_some_and(|n| langs.iter().any(|have| have == &n))
                })
            {
                return false;
            }
            if !sk.path_patterns.is_empty()
                && !skill_matches_any_path(&sk.path_patterns, touched_paths)
            {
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
    /// Ephemeral job directory holding `repo/`, `before/`, `diff.patch`, `review.json`, and outputs.
    pub job_dir: PathBuf,
    /// Full repository directory passed as CLI `cwd` (`<job_dir>/repo`).
    pub repo_dir: PathBuf,
    /// Optional previous revision repository directory for delta audits (`<job_dir>/base/repo`).
    pub base_repo_dir: Option<PathBuf>,
    /// Read-only materialized `review.json` path.
    pub review_json_path: PathBuf,
    /// Optional materialized `PRIOR_TRIAGE.md` path.
    pub prior_triage_path: Option<PathBuf>,
    /// Materialized `KRAKOZHIA_SKILL.md` path.
    pub krakozhia_skill_path: PathBuf,
    /// Materialized `HOST_SKILLS.md` path.
    pub host_skills_path: PathBuf,
    /// Matched skill directories passed via `--add-dir` to the reviewer CLI.
    pub skill_dirs: Vec<PathBuf>,
    /// Matched review skill metadata entries (filtered against full `meta.json` changed paths).
    pub staged_skills: Vec<SkillsBundleEntry>,
    dir_guard: JobDirGuard,
    _bundle_lease: Option<SkillsBundleLease>,
}

impl JobWorkspace {
    /// Removes the ephemeral per-attempt job directory and empty parent directories.
    pub async fn cleanup(mut self) {
        if let Some(dir) = self.dir_guard.disarm() {
            let jobs_root = self.dir_guard.jobs_root.clone();
            let _ =
                tokio::task::spawn_blocking(move || cleanup_job_dir_sync(&dir, &jobs_root)).await;
        }
    }
}

/// Named parameters for materializing one full-repo reviewer job workspace.
pub struct MaterializeJobRequest<'a> {
    /// Worker root directory holding `jobs/` and `_skills_bundle/`.
    pub work_root: &'a Path,
    /// RustFS artifact store handle.
    pub artifacts: &'a ArtifactStore,
    /// Extracted cached skills bundle directory.
    pub bundle_root: &'a Path,
    /// Decoded skills bundle manifest.
    pub bundle_manifest: &'a SkillsBundleManifest,
    /// Optional active skills bundle lease held until workspace cleanup.
    pub bundle_lease: Option<SkillsBundleLease>,
    /// Inline Temporal activity context.
    pub ctx: &'a ReviewActivityContext,
    /// Node key used for deterministic workspace grouping.
    pub node_key: &'a str,
    /// Optional explicit skill names assigned by the planner.
    pub skill_filter: Option<&'a [String]>,
    /// Optional specialist lens slug for skill matching.
    pub lens_slug: Option<&'a str>,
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
    let mut dir_guard = JobDirGuard::new(job_dir.clone(), jobs_root.clone());

    let setup_result: Result<JobWorkspace, WorkspaceError> = async {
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

        // Derive the full touched-path list from extracted `meta.json` so Temporal payloads stay small
        // while skill path matching covers every changed file.
        let full_touched_paths: Vec<String> = if meta.changed_files.is_empty() {
            req.ctx.gate.touched_paths.clone()
        } else {
            meta.changed_files
                .iter()
                .filter(|f| !matches!(f.omitted_reason.trim(), "lockfile" | "binary" | "submodule"))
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

        let prior_triage_md = req.ctx.prior_triage_md.clone();
        let setup_job_dir = job_dir.clone();
        let setup_bundle_root = req.bundle_root.to_path_buf();
        let setup_skills = staged_skills.clone();
        let written =
            tokio::task::spawn_blocking(move || -> Result<WrittenGuidance, WorkspaceError> {
                let skill_entries: Vec<(SkillsBundleEntry, PathBuf)> = setup_skills
                    .into_iter()
                    .filter_map(|sk| {
                        krakozhia_protocol::skill::validate_skill_name(&sk.name).ok()?;
                        let dir = setup_bundle_root.join(&sk.name);
                        dir.is_dir().then_some((sk, dir))
                    })
                    .collect();
                let skill_dirs: Vec<PathBuf> =
                    skill_entries.iter().map(|(_, d)| d.clone()).collect();

                write_under_root(&setup_job_dir, "review.json", &review_json_bytes, 0o400)?;
                let review_json_path = setup_job_dir.join("review.json");
                let prior_triage_path =
                    write_optional_md(&setup_job_dir, "PRIOR_TRIAGE.md", &prior_triage_md)?;

                let krak_skill = format!("{}\n", KRAKOZHIA_SKILL_MD.trim());
                write_under_root(
                    &setup_job_dir,
                    "KRAKOZHIA_SKILL.md",
                    krak_skill.as_bytes(),
                    0o400,
                )?;
                let krakozhia_skill_path = setup_job_dir.join("KRAKOZHIA_SKILL.md");

                let catalog = render_catalog(&krakozhia_skill_path, &skill_dirs, &skill_entries);
                write_under_root(&setup_job_dir, "HOST_SKILLS.md", catalog.as_bytes(), 0o400)?;
                let host_skills_path = setup_job_dir.join("HOST_SKILLS.md");

                Ok(WrittenGuidance {
                    review_json_path,
                    prior_triage_path,
                    krakozhia_skill_path,
                    host_skills_path,
                    skill_dirs,
                })
            })
            .await??;

        Ok(JobWorkspace {
            repo_dir: job_dir.join("repo"),
            base_repo_dir,
            job_dir: job_dir.clone(),
            review_json_path: written.review_json_path,
            prior_triage_path: written.prior_triage_path,
            krakozhia_skill_path: written.krakozhia_skill_path,
            host_skills_path: written.host_skills_path,
            skill_dirs: written.skill_dirs,
            staged_skills,
            dir_guard: JobDirGuard::new(job_dir.clone(), jobs_root.clone()),
            _bundle_lease: req.bundle_lease,
        })
    }
    .await;

    match setup_result {
        Ok(ws) => {
            let _ = dir_guard.disarm();
            Ok(ws)
        }
        Err(err) => {
            if let Some(dir) = dir_guard.disarm() {
                let _ = tokio::task::spawn_blocking(move || cleanup_job_dir_sync(&dir, &jobs_root))
                    .await;
            }
            Err(err)
        }
    }
}

struct WrittenGuidance {
    review_json_path: PathBuf,
    prior_triage_path: Option<PathBuf>,
    krakozhia_skill_path: PathBuf,
    host_skills_path: PathBuf,
    skill_dirs: Vec<PathBuf>,
}

fn write_optional_md(
    job_dir: &Path,
    filename: &str,
    text: &str,
) -> Result<Option<PathBuf>, WorkspaceError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    write_under_root(job_dir, filename, format!("{trimmed}\n").as_bytes(), 0o400)?;
    Ok(Some(job_dir.join(filename)))
}

fn render_catalog(
    krak_path: &Path,
    skill_dirs: &[PathBuf],
    entries: &[(SkillsBundleEntry, PathBuf)],
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Available Review Skills\n\n{DEFAULT_CATALOG_INTRO}\n"
    );
    if !skill_dirs.is_empty() {
        out.push_str("Skill roots: ");
        for (i, dir) in skill_dirs.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "`{}`", dir.display());
        }
        out.push_str("\n\n");
    }
    let _ = writeln!(
        out,
        "- `krakozhia` (`{}`): Publish interactive pre-push code reviews, triage findings, and manage skills.",
        krak_path.display()
    );
    for (skill, dir) in entries {
        let path = dir.join("SKILL.md");
        let name = sanitize_inline(&skill.name, None);
        let desc = sanitize_inline(&skill.description, None);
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
    fn filter_bundle_skills_respects_explicit_project_language_path_and_lens() {
        let manifest = SkillsBundleManifest {
            skills: vec![
                SkillsBundleEntry {
                    name: "rust-core".to_string(),
                    languages: vec!["rust".to_string()],
                    lenses: vec!["correctness-security".to_string()],
                    ..Default::default()
                },
                SkillsBundleEntry {
                    name: "other-project".to_string(),
                    project: "other".to_string(),
                    ..Default::default()
                },
                SkillsBundleEntry {
                    name: "workflow-only".to_string(),
                    path_patterns: vec!["**/workflows/**".to_string()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let ctx = ReviewActivityContext {
            project: "krakozhia".to_string(),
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
        assert_eq!(matched, vec!["rust-core", "workflow-only"]);

        let wrong_lens = filter_bundle_skills(&manifest, &ctx, &paths, None, Some("infra-ops"));
        assert_eq!(
            wrong_lens.into_iter().map(|s| s.name).collect::<Vec<_>>(),
            vec!["workflow-only"]
        );

        let explicit = filter_bundle_skills(
            &manifest,
            &ctx,
            &paths,
            Some(&["OTHER-PROJECT".to_string()]),
            None,
        );
        assert_eq!(explicit.len(), 1);
        assert_eq!(explicit[0].name, "other-project");
    }
}
