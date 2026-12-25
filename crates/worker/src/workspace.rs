//! Single-bundle ETag-cached skills directory and full-repo job materialization.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use krakozhia_artifacts::{
    ArtifactError, ArtifactKey, ArtifactStore, create_dir_all_private, extract_repo_snapshot_async,
    extract_skills_bundle_async, remove_read_only_tree, write_under_root,
};
use krakozhia_protocol::lang::normalize_language;
use krakozhia_protocol::skill::{SkillsBundleEntry, SkillsBundleManifest, skill_matches_any_path};
use krakozhia_protocol::temporal::ReviewActivityContext;
use serde_json::json;
use thiserror::Error;
use tokio::sync::Mutex;
use uuid::Uuid;

/// Embedded bundled `krakozhia` skill written into every reviewer workspace.
pub const KRAKOZHIA_SKILL_MD: &str = include_str!("../../../skills/krakozhia/SKILL.md");

const DEFAULT_CATALOG_INTRO: &str = "Consult any skill below whose domain, language, or framework matches the reviewed diff. Read its `SKILL.md` and relevant files under its `references/` directory before reporting findings in that domain.";

/// Error returned while refreshing skills or materializing a full-repo review job.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    /// RustFS or archive error.
    #[error("{0}")]
    Artifact(#[from] ArtifactError),
    /// Filesystem I/O failure.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// Blocking task join failure.
    #[error("{0}")]
    Join(#[from] tokio::task::JoinError),
}

struct CachedBundleState {
    etag: String,
    dir: PathBuf,
    manifest: SkillsBundleManifest,
}

/// Caches the single `skills/bundle.tar.zst` archive under `<work_root>/_skills_bundle` by ETag.
#[derive(Clone)]
pub struct SkillsBundleCache {
    root: PathBuf,
    state: Arc<Mutex<Option<CachedBundleState>>>,
}

impl SkillsBundleCache {
    /// Creates a skills bundle cache rooted under `<work_root>/_skills_bundle`.
    pub fn new(work_root: &Path) -> Self {
        Self {
            root: work_root.join("_skills_bundle"),
            state: Arc::new(Mutex::new(None)),
        }
    }

    /// Ensures the extracted bundle matches the current RustFS ETag and returns matched skills.
    pub async fn refresh(
        &self,
        artifacts: &ArtifactStore,
    ) -> Result<(PathBuf, SkillsBundleManifest), WorkspaceError> {
        let key = ArtifactKey::skills_bundle();
        let remote_etag = artifacts.head_etag(&key).await?;
        let Some(etag) = remote_etag else {
            return Ok((self.root.clone(), SkillsBundleManifest::default()));
        };

        let mut guard = self.state.lock().await;
        if let Some(current) = guard.as_ref()
            && current.etag == etag
            && current.dir.exists()
        {
            return Ok((current.dir.clone(), current.manifest.clone()));
        }

        let bytes = artifacts.get_bytes(&key).await?;
        let target_dir = self.root.join(sanitize_segment(&etag));
        if !target_dir.exists() {
            let tmp_dir = self.root.join(format!(".tmp-{}", Uuid::new_v4().simple()));
            let manifest = extract_skills_bundle_async(bytes, tmp_dir.clone()).await?;
            let final_dir = target_dir.clone();
            tokio::task::spawn_blocking(move || -> Result<(), WorkspaceError> {
                if let Some(parent) = final_dir.parent() {
                    create_dir_all_private(parent)?;
                }
                if let Err(err) = fs::rename(&tmp_dir, &final_dir) {
                    remove_read_only_tree(&tmp_dir);
                    if !final_dir.exists() {
                        return Err(WorkspaceError::Io(err));
                    }
                }
                Ok(())
            })
            .await??;
            *guard = Some(CachedBundleState {
                etag,
                dir: target_dir.clone(),
                manifest: manifest.clone(),
            });
            return Ok((target_dir, manifest));
        }

        let manifest_path = target_dir.join("manifest.json");
        let manifest: SkillsBundleManifest = tokio::task::spawn_blocking(move || {
            let raw = fs::read_to_string(manifest_path)?;
            serde_json::from_str(&raw)
                .map_err(|err| WorkspaceError::Artifact(ArtifactError::Json(err)))
        })
        .await??;
        *guard = Some(CachedBundleState {
            etag,
            dir: target_dir.clone(),
            manifest: manifest.clone(),
        });
        Ok((target_dir, manifest))
    }
}

/// Filters packaged skills matching `ctx` project, languages, touched paths, and optional lens.
pub fn filter_bundle_skills(
    manifest: &SkillsBundleManifest,
    ctx: &ReviewActivityContext,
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
                && !skill_matches_any_path(&sk.path_patterns, &ctx.gate.touched_paths)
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
    /// Read-only materialized `review.json` path.
    pub review_json_path: PathBuf,
    /// Optional materialized `DESIGN_DOC.md` path.
    pub design_doc_path: Option<PathBuf>,
    /// Optional materialized `PRIOR_TRIAGE.md` path.
    pub prior_triage_path: Option<PathBuf>,
    /// Optional materialized `BUNDLES.md` path.
    pub bundles_md_path: Option<PathBuf>,
    /// Materialized `KRAKOZHIA_SKILL.md` path.
    pub krakozhia_skill_path: PathBuf,
    /// Materialized `HOST_SKILLS.md` path.
    pub host_skills_path: PathBuf,
    /// Matched skill directories passed via `--add-dir` to `agy`.
    pub skill_dirs: Vec<PathBuf>,
}

impl JobWorkspace {
    /// Removes the ephemeral per-attempt job directory.
    pub async fn cleanup(self) {
        let dir = self.job_dir;
        let _ = tokio::task::spawn_blocking(move || remove_read_only_tree(&dir)).await;
    }
}

/// Downloads `reviews/{id}/rev-{n}.tar.zst`, extracts `repo/` and `before/`, and writes guidance files.
pub async fn materialize_repo_job(
    work_root: &Path,
    artifacts: &ArtifactStore,
    bundle_root: &Path,
    ctx: &ReviewActivityContext,
    node_key: &str,
    skills: &[SkillsBundleEntry],
) -> Result<JobWorkspace, WorkspaceError> {
    let snap_key = ArtifactKey::parse(&ctx.snapshot_key)?;
    let snap_bytes = artifacts.get_bytes(&snap_key).await?;

    let job_dir = work_root
        .join("jobs")
        .join(sanitize_segment(&ctx.review_id))
        .join(sanitize_segment(node_key))
        .join(format!("run-{}", Uuid::new_v4().simple()));

    extract_repo_snapshot_async(snap_bytes, job_dir.clone()).await?;

    let skill_entries: Vec<(SkillsBundleEntry, PathBuf)> = skills
        .iter()
        .filter_map(|sk| {
            let dir = bundle_root.join(&sk.name);
            dir.exists().then(|| (sk.clone(), dir))
        })
        .collect();
    let skill_dirs: Vec<PathBuf> = skill_entries.iter().map(|(_, d)| d.clone()).collect();

    let review_json_bytes = serde_json::to_vec_pretty(&json!({
        "review_id": ctx.review_id,
        "audit_id": ctx.audit_id,
        "project": ctx.project,
        "repo_full_name": ctx.repo_full_name,
        "title": ctx.title,
        "branch": ctx.branch,
        "base_ref": ctx.base_ref,
        "base_sha": ctx.base_sha,
        "revision": ctx.revision,
        "summary_md": ctx.summary_md,
        "step_summary_md": ctx.step_summary_md,
        "tests": ctx.tests,
    }))
    .unwrap_or_default();

    let design_doc_md = ctx.design_doc_md.clone();
    let bundles_md = ctx.bundles_md.clone();
    let prior_triage_md = ctx.prior_triage_md.clone();
    let setup_job_dir = job_dir.clone();
    let setup_skill_dirs = skill_dirs.clone();
    let written =
        tokio::task::spawn_blocking(move || -> Result<WrittenGuidance, WorkspaceError> {
            write_under_root(&setup_job_dir, "review.json", &review_json_bytes, 0o400)?;
            let review_json_path = setup_job_dir.join("review.json");

            let design_doc_path =
                write_optional_md(&setup_job_dir, "DESIGN_DOC.md", &design_doc_md)?;
            let bundles_md_path = write_optional_md(&setup_job_dir, "BUNDLES.md", &bundles_md)?;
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

            let catalog = render_catalog(&krakozhia_skill_path, &setup_skill_dirs, &skill_entries);
            write_under_root(&setup_job_dir, "HOST_SKILLS.md", catalog.as_bytes(), 0o400)?;
            let host_skills_path = setup_job_dir.join("HOST_SKILLS.md");

            Ok(WrittenGuidance {
                review_json_path,
                design_doc_path,
                bundles_md_path,
                prior_triage_path,
                krakozhia_skill_path,
                host_skills_path,
            })
        })
        .await??;

    Ok(JobWorkspace {
        repo_dir: job_dir.join("repo"),
        job_dir,
        review_json_path: written.review_json_path,
        design_doc_path: written.design_doc_path,
        prior_triage_path: written.prior_triage_path,
        bundles_md_path: written.bundles_md_path,
        krakozhia_skill_path: written.krakozhia_skill_path,
        host_skills_path: written.host_skills_path,
        skill_dirs,
    })
}

struct WrittenGuidance {
    review_json_path: PathBuf,
    design_doc_path: Option<PathBuf>,
    bundles_md_path: Option<PathBuf>,
    prior_triage_path: Option<PathBuf>,
    krakozhia_skill_path: PathBuf,
    host_skills_path: PathBuf,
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
        if skill.description.trim().is_empty() {
            let _ = writeln!(out, "- `{}` (`{}`)", skill.name, path.display());
        } else {
            let _ = writeln!(
                out,
                "- `{}` (`{}`): {}",
                skill.name,
                path.display(),
                skill.description.trim()
            );
        }
    }
    out
}

fn sanitize_segment(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "item".to_string()
    } else {
        clean
    }
}
