//! Single-bundle ETag-cached skills directory and full-repo job materialization.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use krakozhia_artifacts::{
    ArtifactError, ArtifactKey, ArtifactStore, create_dir_all_private, extract_repo_snapshot_async,
    extract_skills_bundle, remove_read_only_tree, write_under_root,
};
use krakozhia_protocol::lang::normalize_language;
use krakozhia_protocol::skill::{SkillsBundleEntry, SkillsBundleManifest, skill_matches_any_path};
use krakozhia_protocol::temporal::ReviewActivityContext;
use serde_json::json;
use thiserror::Error;
use uuid::Uuid;

/// Embedded bundled `krakozhia` skill written into every reviewer workspace.
pub const KRAKOZHIA_SKILL_MD: &str = include_str!("../../../skills/krakozhia/SKILL.md");

const DEFAULT_CATALOG_INTRO: &str = "Consult any skill below whose domain, language, or framework matches the reviewed diff. Read its `SKILL.md` and relevant files under its `references/` directory before reporting findings in that domain.";
const STALE_TMP_MAX_AGE: Duration = Duration::from_secs(5 * 60);
const STALE_BUNDLE_MAX_AGE: Duration = Duration::from_secs(30 * 60);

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

/// Lease preventing `SkillsBundleCache` from pruning an extracted bundle directory while in use.
pub struct SkillsBundleLease {
    name: String,
    active_leases: Arc<Mutex<HashMap<String, usize>>>,
}

impl Drop for SkillsBundleLease {
    fn drop(&mut self) {
        let mut guard = self
            .active_leases
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = guard.get_mut(&self.name) {
            if *count <= 1 {
                guard.remove(&self.name);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Resolved extracted skills directory, parsed manifest, and active pruning lease.
pub struct CachedSkillsBundle {
    /// Directory holding extracted skill folders and `manifest.json`.
    pub dir: PathBuf,
    /// Parsed bundle manifest.
    pub manifest: SkillsBundleManifest,
    /// Lease keeping `dir` pinned against stale-bundle pruning until dropped.
    pub lease: Option<SkillsBundleLease>,
}

/// Caches the single `skills/bundle.tar.zst` archive under `<work_root>/_skills_bundle` by ETag.
#[derive(Clone)]
pub struct SkillsBundleCache {
    root: PathBuf,
    state: Arc<Mutex<Option<CachedBundleState>>>,
    active_leases: Arc<Mutex<HashMap<String, usize>>>,
}

impl SkillsBundleCache {
    /// Creates a skills bundle cache rooted under `<work_root>/_skills_bundle`.
    pub fn new(work_root: &Path) -> Self {
        Self {
            root: work_root.join("_skills_bundle"),
            state: Arc::new(Mutex::new(None)),
            active_leases: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn acquire_lease(&self, name: &str) -> SkillsBundleLease {
        let mut guard = self
            .active_leases
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard.entry(name.to_string()).or_insert(0) += 1;
        SkillsBundleLease {
            name: name.to_string(),
            active_leases: Arc::clone(&self.active_leases),
        }
    }

    /// Ensures the extracted bundle matches the current RustFS ETag without holding a lock across I/O.
    pub async fn refresh(
        &self,
        artifacts: &ArtifactStore,
    ) -> Result<CachedSkillsBundle, WorkspaceError> {
        let key = ArtifactKey::skills_bundle();
        let remote_etag = artifacts.head_etag(&key).await?;
        let Some(etag) = remote_etag else {
            return Ok(CachedSkillsBundle {
                dir: self.root.clone(),
                manifest: SkillsBundleManifest::default(),
                lease: None,
            });
        };

        let target_name = sanitize_segment(&etag);
        // Acquire lease before verifying or extracting so concurrent refreshes never prune this ETag dir.
        let lease = self.acquire_lease(&target_name);

        let cached = {
            let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .as_ref()
                .filter(|current| current.etag == etag)
                .map(|current| (current.dir.clone(), current.manifest.clone()))
        };
        if let Some((dir, manifest)) = cached {
            let check_dir = dir.clone();
            let exists = tokio::task::spawn_blocking(move || check_dir.is_dir()).await?;
            if exists {
                return Ok(CachedSkillsBundle {
                    dir,
                    manifest,
                    lease: Some(lease),
                });
            }
        }

        let target_dir = self.root.join(&target_name);
        let check_target = target_dir.clone();
        if let Some(manifest) = tokio::task::spawn_blocking(
            move || -> Result<Option<SkillsBundleManifest>, WorkspaceError> {
                let manifest_path = check_target.join("manifest.json");
                match fs::read_to_string(&manifest_path) {
                    Ok(raw) => {
                        let parsed: SkillsBundleManifest = serde_json::from_str(&raw)
                            .map_err(|err| WorkspaceError::Artifact(ArtifactError::Json(err)))?;
                        Ok(Some(parsed))
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(err) => Err(WorkspaceError::Io(err)),
                }
            },
        )
        .await??
        {
            self.store_cached(etag, target_dir.clone(), manifest.clone());
            return Ok(CachedSkillsBundle {
                dir: target_dir,
                manifest,
                lease: Some(lease),
            });
        }

        let bytes = artifacts.get_bytes(&key).await?;
        let root = self.root.clone();
        let final_dir = target_dir.clone();
        let keep_name = target_name;
        let active_leases = Arc::clone(&self.active_leases);
        let manifest =
            tokio::task::spawn_blocking(move || -> Result<SkillsBundleManifest, WorkspaceError> {
                create_dir_all_private(&root)?;
                let tmp_dir = root.join(format!(".tmp-{}", Uuid::new_v4().simple()));
                let extracted = match extract_skills_bundle(&bytes, &tmp_dir) {
                    Ok(manifest) => manifest,
                    Err(err) => {
                        remove_read_only_tree(&tmp_dir);
                        return Err(WorkspaceError::Artifact(err));
                    }
                };
                let resolved = match fs::rename(&tmp_dir, &final_dir) {
                    Ok(()) => extracted,
                    Err(err) => {
                        remove_read_only_tree(&tmp_dir);
                        let manifest_path = final_dir.join("manifest.json");
                        if let Ok(raw) = fs::read_to_string(&manifest_path) {
                            serde_json::from_str(&raw)
                                .map_err(|e| WorkspaceError::Artifact(ArtifactError::Json(e)))?
                        } else {
                            return Err(WorkspaceError::Io(err));
                        }
                    }
                };
                prune_stale_bundle_entries(
                    &root,
                    &keep_name,
                    &active_leases,
                    STALE_TMP_MAX_AGE,
                    STALE_BUNDLE_MAX_AGE,
                );
                Ok(resolved)
            })
            .await??;

        self.store_cached(etag, target_dir.clone(), manifest.clone());
        Ok(CachedSkillsBundle {
            dir: target_dir,
            manifest,
            lease: Some(lease),
        })
    }

    fn store_cached(&self, etag: String, dir: PathBuf, manifest: SkillsBundleManifest) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(CachedBundleState {
            etag,
            dir,
            manifest,
        });
    }
}

fn prune_stale_bundle_entries(
    root: &Path,
    keep_name: &str,
    active_leases: &Mutex<HashMap<String, usize>>,
    tmp_max_age: Duration,
    bundle_max_age: Duration,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == keep_name {
            continue;
        }
        let is_tmp = name_str.starts_with(".tmp-");
        let max_age = if is_tmp { tmp_max_age } else { bundle_max_age };
        let is_stale = entry
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age >= max_age);
        if !is_stale {
            continue;
        }
        if is_tmp {
            remove_read_only_tree(&entry.path());
            continue;
        }
        // Check lease and atomically park the stale bundle directory under the lock so a concurrent
        // acquire_lease never observes a directory that is already scheduled for deletion.
        let parked = {
            let guard = active_leases.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.contains_key(name_str) {
                None
            } else {
                let tmp_prune = root.join(format!(".tmp-prune-{}", Uuid::new_v4().simple()));
                fs::rename(entry.path(), &tmp_prune)
                    .ok()
                    .map(|()| tmp_prune)
            }
        };
        if let Some(parked_dir) = parked {
            remove_read_only_tree(&parked_dir);
        }
    }
}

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
    /// Optional materialized `DESIGN_DOC.md` path.
    pub design_doc_path: Option<PathBuf>,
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
                .filter(|f| f.omitted_reason.trim().is_empty())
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

                let design_candidate = setup_job_dir.join("DESIGN_DOC.md");
                let design_doc_path = design_candidate.is_file().then_some(design_candidate);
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
                    design_doc_path,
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
            design_doc_path: written.design_doc_path,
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
    design_doc_path: Option<PathBuf>,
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
    if matches!(clean.as_str(), "" | "." | "..") {
        "item".to_string()
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    use krakozhia_protocol::temporal::AuditManifestGate;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn sanitize_segment_rejects_empty_and_dot_traversal() {
        for raw in ["", "   ", ".", "..", " .. "] {
            assert_eq!(sanitize_segment(raw), "item", "input {raw:?}");
        }
        assert_eq!(sanitize_segment("a/b:c"), "a_b_c");
    }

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
                touched_paths: vec!["crates/server/src/workflows/review.rs".to_string()],
                ..Default::default()
            },
            ..Default::default()
        };

        let paths = vec!["crates/server/src/workflows/review.rs".to_string()];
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

    #[test]
    fn prune_stale_bundle_entries_skips_active_and_leased_dirs_and_prunes_released() {
        let tmp = TempDir::new().unwrap();
        let active = tmp.path().join("etag-active");
        let leased = tmp.path().join("etag-leased");
        let stale_old = tmp.path().join("etag-old");
        let stale_tmp = tmp.path().join(".tmp-abandoned");
        fs::create_dir_all(&active).unwrap();
        fs::create_dir_all(&leased).unwrap();
        fs::create_dir_all(&stale_old).unwrap();
        fs::create_dir_all(&stale_tmp).unwrap();

        let cache = SkillsBundleCache::new(tmp.path());
        let lease = cache.acquire_lease("etag-leased");
        prune_stale_bundle_entries(
            tmp.path(),
            "etag-active",
            &cache.active_leases,
            Duration::ZERO,
            Duration::ZERO,
        );

        assert!(active.is_dir());
        assert!(
            leased.is_dir(),
            "leased bundle must not be pruned while active"
        );
        assert!(!stale_old.exists());
        assert!(!stale_tmp.exists());

        drop(lease);
        prune_stale_bundle_entries(
            tmp.path(),
            "etag-active",
            &cache.active_leases,
            Duration::ZERO,
            Duration::ZERO,
        );
        assert!(!leased.exists(), "released bundle must be pruned");
        assert!(
            fs::read_dir(tmp.path())
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().starts_with(".tmp-prune-")),
            "parked prune directories must be removed"
        );
    }

    #[test]
    fn job_dir_guard_cleans_read_only_tree_and_empty_parents_on_drop() {
        let tmp = TempDir::new().unwrap();
        let jobs_root = tmp.path().join("jobs");
        let job_dir = jobs_root.join("rev-1").join("general").join("run-abc");
        write_under_root(&job_dir, "repo/file.rs", b"fn main() {}\n", 0o400).unwrap();

        {
            let _guard = JobDirGuard::new(job_dir.clone(), jobs_root.clone());
        }
        assert!(!job_dir.exists());
        assert!(!jobs_root.join("rev-1").exists());
        assert!(jobs_root.is_dir());

        // Startup pruning wipes crashed leftover jobs tree completely.
        let crashed = jobs_root.join("rev-2").join("planner").join("run-old");
        write_under_root(&crashed, "meta.json", b"{}", 0o400).unwrap();
        prune_leftover_jobs(tmp.path());
        assert!(!jobs_root.exists());
    }
}
