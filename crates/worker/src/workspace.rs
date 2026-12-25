//! RustFS-backed snapshot and skill cache with per-key locks and refcount leases.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures::stream::{self, StreamExt as _, TryStreamExt as _};
use krakozhia_artifacts::{
    ArtifactError, ArtifactKey, ArtifactStore, create_dir_all_private, extract_skill_tar_zst_async,
    extract_snapshot_tar_zst_async, remove_read_only_tree, write_under_root,
};
use krakozhia_protocol::audit::InjectedContextItem;
use krakozhia_protocol::temporal::{AuditManifest, AuditManifestSkill};
use krakozhia_protocol::url::encode_path_segment;
use serde_json::json;
use thiserror::Error;
use uuid::Uuid;

/// Embedded bundled `krakozhia` skill written into every reviewer workspace.
pub const KRAKOZHIA_SKILL_MD: &str = include_str!("../../../skills/krakozhia/SKILL.md");

const COMPLETE_MARKER: &str = ".complete";
const MAX_CACHED_SNAPSHOTS: usize = 4;
const MAX_CACHED_SKILLS: usize = 64;
const MAX_CONCURRENT_SKILL_LEASES: usize = 8;
const MAX_INJECTED_IMPACT_BYTES: usize = 256 * 1024;
const DEFAULT_CATALOG_INTRO: &str = "Consult any skill below whose domain, language, or framework matches the reviewed diff. Read its `SKILL.md` and relevant files under its `references/` directory before reporting findings in that domain.";

/// Error returned while fetching, extracting, or caching workspaces.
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

/// Active refcount lease protecting a cached directory from eviction.
pub struct CacheLease {
    path: PathBuf,
    in_use: Arc<Mutex<HashMap<PathBuf, usize>>>,
}

impl CacheLease {
    /// Returns the leased directory path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CacheLease {
    fn drop(&mut self) {
        let mut guard = self.in_use.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = guard.get_mut(&self.path) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.remove(&self.path);
            }
        }
    }
}

/// Thread-safe RustFS extraction cache under `<work_root>/_cache/{snapshots,skills}`.
#[derive(Clone)]
pub struct LocalCache {
    root: PathBuf,
    key_locks: Arc<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>>,
    in_use: Arc<Mutex<HashMap<PathBuf, usize>>>,
}

impl LocalCache {
    /// Creates a cache rooted under `<work_root>/_cache`.
    pub fn new(work_root: &Path) -> Self {
        Self {
            root: work_root.join("_cache"),
            key_locks: Arc::new(Mutex::new(HashMap::new())),
            in_use: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Ensures a revision snapshot tarball is extracted and returns an active lease.
    pub async fn lease_snapshot(
        &self,
        artifacts: &ArtifactStore,
        snapshot_key: &str,
    ) -> Result<CacheLease, WorkspaceError> {
        let key = ArtifactKey::parse(snapshot_key)?;
        let cache_dir = self
            .root
            .join("snapshots")
            .join(sanitize_cache_name(key.as_str()));
        self.ensure_extracted(&cache_dir, || async {
            let bytes = artifacts.get_bytes(&key).await?;
            let tmp_dir = sibling_tmp_dir(&cache_dir, ".tmp-");
            let res = extract_snapshot_tar_zst_async(bytes, tmp_dir.clone(), 0o400).await;
            finalize_extraction(res, tmp_dir, &cache_dir).await
        })
        .await
    }

    /// Ensures a skill tarball is extracted; returns `Ok(None)` when missing in RustFS.
    pub async fn lease_skill(
        &self,
        artifacts: &ArtifactStore,
        skill: &AuditManifestSkill,
    ) -> Result<Option<CacheLease>, WorkspaceError> {
        let key = ArtifactKey::parse(&skill.artifact_key)?;
        let cache_dir = self.root.join("skills").join(format!(
            "{}-{}",
            sanitize_cache_name(&skill.name),
            sanitize_cache_name(&skill.content_hash)
        ));
        let overlay = skill.overlay_md.clone();
        let expected_hash = skill.content_hash.clone();
        match self
            .ensure_extracted(&cache_dir, || async {
                let bytes = artifacts.get_bytes(&key).await?;
                let tmp_dir = sibling_tmp_dir(&cache_dir, ".tmp-");
                let res = extract_skill_tar_zst_async(
                    bytes,
                    tmp_dir.clone(),
                    overlay,
                    Some(expected_hash),
                )
                .await;
                finalize_extraction(res, tmp_dir, &cache_dir).await
            })
            .await
        {
            Ok(lease) => Ok(Some(lease)),
            Err(WorkspaceError::Artifact(err)) if err.is_not_found() => {
                tracing::warn!(
                    skill = %skill.name,
                    key = %skill.artifact_key,
                    "skill bundle missing in RustFS; skipping skill"
                );
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Removes unreferenced child directories under `subdir` (`"snapshots"` or `"skills"`).
    pub async fn evict_unused_under(&self, subdir: &str) -> Result<usize, WorkspaceError> {
        self.evict_unused_excess(subdir, 0).await
    }

    /// Keeps up to `keep_newest` idle entries under `subdir` and deletes the rest safely.
    pub async fn evict_unused_excess(
        &self,
        subdir: &str,
        keep_newest: usize,
    ) -> Result<usize, WorkspaceError> {
        let dir = self.root.join(subdir);
        let in_use = Arc::clone(&self.in_use);
        tokio::task::spawn_blocking(move || {
            let Ok(entries) = fs::read_dir(&dir) else {
                return 0;
            };
            let mut to_remove = Vec::new();
            {
                // Hold `in_use` across scanning and renaming to `.evict-*` so a concurrent
                // `ensure_extracted` never acquires a path while deletion runs.
                let guard = in_use.lock().unwrap_or_else(PoisonError::into_inner);
                let active: HashSet<&PathBuf> = guard.keys().collect();
                let mut idle = Vec::new();
                for entry in entries.flatten() {
                    let path = entry.path();
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if name.starts_with(".tmp-") || name.starts_with(".evict-") {
                        continue;
                    }
                    if active.contains(&path) {
                        continue;
                    }
                    let modified = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH);
                    idle.push(IdleCacheEntry { path, modified });
                }
                if idle.len() <= keep_newest {
                    return 0;
                }
                idle.sort_by_key(|a| std::cmp::Reverse(a.modified));
                for entry in idle.into_iter().skip(keep_newest) {
                    let tombstone = sibling_tmp_dir(&entry.path, ".evict-");
                    if fs::rename(&entry.path, &tombstone).is_ok() {
                        to_remove.push(tombstone);
                    }
                }
            }
            let removed = to_remove.len();
            for path in to_remove {
                remove_read_only_tree(&path);
            }
            removed
        })
        .await
        .map_err(WorkspaceError::from)
    }

    /// Returns true if `path` currently has at least one active lease.
    pub fn is_leased(&self, path: &Path) -> bool {
        let guard = self.in_use.lock().unwrap_or_else(PoisonError::into_inner);
        guard.get(path).copied().unwrap_or(0) > 0
    }

    async fn ensure_extracted<F, Fut>(
        &self,
        cache_dir: &Path,
        populate: F,
    ) -> Result<CacheLease, WorkspaceError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), WorkspaceError>>,
    {
        let key_lock = {
            let mut guard = self
                .key_locks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Arc::clone(
                guard
                    .entry(cache_dir.to_path_buf())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        let _lock = key_lock.lock().await;
        // Register the lease before checking or populating so concurrent eviction skips this path.
        let lease = {
            let mut guard = self.in_use.lock().unwrap_or_else(PoisonError::into_inner);
            *guard.entry(cache_dir.to_path_buf()).or_insert(0) += 1;
            CacheLease {
                path: cache_dir.to_path_buf(),
                in_use: Arc::clone(&self.in_use),
            }
        };
        let marker = cache_dir.join(COMPLETE_MARKER);
        let ready = tokio::task::spawn_blocking(move || marker.exists())
            .await
            .map_err(WorkspaceError::from)?;
        let res = if ready { Ok(()) } else { populate().await };
        drop(_lock);
        {
            let mut guard = self
                .key_locks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if Arc::strong_count(&key_lock) == 2 {
                guard.remove(cache_dir);
            }
        }
        res?;
        Ok(lease)
    }
}

async fn finalize_extraction(
    extract_res: Result<(), ArtifactError>,
    tmp_dir: PathBuf,
    dest_dir: &Path,
) -> Result<(), WorkspaceError> {
    let dest = dest_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        if let Err(err) = extract_res {
            remove_read_only_tree(&tmp_dir);
            return Err(WorkspaceError::Artifact(err));
        }
        if let Some(parent) = dest.parent() {
            create_dir_all_private(parent)?;
        }
        write_under_root(&tmp_dir, COMPLETE_MARKER, b"", 0o400)?;
        if dest.exists() {
            remove_read_only_tree(&dest);
        }
        if let Err(err) = fs::rename(&tmp_dir, &dest) {
            remove_read_only_tree(&tmp_dir);
            if dest.join(COMPLETE_MARKER).exists() {
                return Ok(());
            }
            return Err(WorkspaceError::Io(err));
        }
        Ok(())
    })
    .await?
}

/// Prepared per-job workspace keeping all cache leases alive until dropped.
pub struct JobWorkspace {
    /// Ephemeral per-attempt job directory holding schema, output, review.json, and DESIGN_DOC.md.
    pub job_dir: PathBuf,
    /// Reviewer CLI working directory holding `HOST_SKILLS.md` and `.agents/skills`.
    pub work_dir: PathBuf,
    /// Read-only target snapshot directory.
    pub snapshot_dir: PathBuf,
    /// Optional read-only base snapshot directory for delta reviews.
    pub base_snapshot_dir: Option<PathBuf>,
    /// Fresh `review.json` path written inside `job_dir`.
    pub review_json_path: PathBuf,
    /// Optional fresh `DESIGN_DOC.md` path written inside `job_dir`.
    pub design_doc_path: Option<PathBuf>,
    /// Optional materialized `PRIOR_TRIAGE.md` path.
    pub prior_triage_path: Option<PathBuf>,
    /// Read-only materialized `KRAKOZHIA_SKILL.md` path.
    pub krakozhia_skill_path: PathBuf,
    /// Read-only materialized `HOST_SKILLS.md` path.
    pub host_skills_path: PathBuf,
    /// Active skill directories passed as `--add-dir` to `agy`.
    pub skill_dirs: Vec<PathBuf>,
    /// Injected context metadata recorded in `PromptArchive`.
    pub injected_context: Vec<InjectedContextItem>,
    _leases: Vec<CacheLease>,
}

struct IdleCacheEntry {
    path: PathBuf,
    modified: std::time::SystemTime,
}

impl JobWorkspace {
    /// Removes the per-attempt directory, releases cache leases, and evicts excess idle entries.
    pub async fn cleanup_and_evict(mut self, cache: &LocalCache) {
        let dir = self.work_dir.clone();
        self._leases.clear();
        let _ = tokio::task::spawn_blocking(move || remove_read_only_tree(&dir)).await;
        let _ = cache
            .evict_unused_excess("snapshots", MAX_CACHED_SNAPSHOTS)
            .await;
        let _ = cache.evict_unused_excess("skills", MAX_CACHED_SKILLS).await;
    }
}

/// Materializes snapshot, optional base snapshot, skills, catalog, and job dir concurrently.
pub async fn prepare_job_workspace(
    work_root: &Path,
    cache: &LocalCache,
    artifacts: &ArtifactStore,
    manifest: &AuditManifest,
    node_key: &str,
    skills: &[AuditManifestSkill],
) -> Result<JobWorkspace, WorkspaceError> {
    let base_fut = async {
        match manifest.base_snapshot_key.as_deref() {
            Some(key) if !key.trim().is_empty() => {
                let lease = cache.lease_snapshot(artifacts, key).await?;
                Ok::<Option<CacheLease>, WorkspaceError>(Some(lease))
            }
            _ => Ok(None),
        }
    };
    let (snap_lease, base_lease) = tokio::try_join!(
        cache.lease_snapshot(artifacts, &manifest.snapshot_key),
        base_fut
    )?;

    let snapshot_dir = snap_lease.path().to_path_buf();
    let base_snapshot_dir = base_lease.as_ref().map(|lease| lease.path().to_path_buf());
    let mut leases = Vec::with_capacity(skills.len() + 2);
    leases.push(snap_lease);
    if let Some(lease) = base_lease {
        leases.push(lease);
    }

    let leased_skills = stream::iter(skills.iter().cloned())
        .map(|skill| async move {
            let lease = cache.lease_skill(artifacts, &skill).await?;
            Ok::<_, WorkspaceError>((skill, lease))
        })
        .buffered(MAX_CONCURRENT_SKILL_LEASES)
        .try_collect::<Vec<_>>()
        .await?;

    let mut skill_entries = Vec::with_capacity(leased_skills.len());
    let mut skill_dirs = Vec::with_capacity(leased_skills.len());
    for (skill, opt_lease) in leased_skills {
        if let Some(lease) = opt_lease {
            let path = lease.path().to_path_buf();
            skill_dirs.push(path.clone());
            skill_entries.push((skill, path));
            leases.push(lease);
        }
    }

    let review_dir = work_root
        .join("jobs")
        .join(sanitize_cache_name(&manifest.review_id));
    let work_dir = review_dir
        .join(sanitize_cache_name(node_key))
        .join(format!("run-{}", Uuid::new_v4().simple()));
    let job_dir = work_dir.join("job");

    let prior_triage_md = manifest.prior_triage_md.clone();
    let bundles_md = manifest.bundles_md.clone();
    let design_doc_md = manifest.design_doc_md.clone();
    let has_impact = manifest.has_impact_md;
    let bundle_count = manifest.bundle_count;
    let review_json_bytes = serde_json::to_vec_pretty(&json!({
        "review_id": manifest.review_id,
        "audit_id": manifest.audit_id,
        "project": manifest.project,
        "repo_full_name": manifest.repo_full_name,
        "title": manifest.title,
        "branch": manifest.branch,
        "base_ref": manifest.base_ref,
        "base_sha": manifest.base_sha,
        "revision": manifest.revision,
        "summary_md": manifest.summary_md,
        "step_summary_md": manifest.step_summary_md,
        "tests": manifest.tests,
        "diagram_mermaid": manifest.diagram_mermaid,
    }))
    .unwrap_or_default();

    let setup_work_dir = work_dir.clone();
    let setup_job_dir = job_dir.clone();
    let setup_snap_dir = snapshot_dir.clone();
    let setup_skill_dirs = skill_dirs.clone();
    let (
        review_json_path,
        design_doc_path,
        krakozhia_skill_path,
        host_skills_path,
        prior_triage_path,
        injected_context,
    ) = tokio::task::spawn_blocking(move || -> Result<_, WorkspaceError> {
        create_dir_all_private(&setup_job_dir)?;

        write_under_root(&setup_job_dir, "review.json", &review_json_bytes, 0o400)?;
        let review_json_path = setup_job_dir.join("review.json");

        let design_doc_path = if !design_doc_md.trim().is_empty() {
            write_under_root(
                &setup_job_dir,
                "DESIGN_DOC.md",
                format!("{}\n", design_doc_md.trim()).as_bytes(),
                0o400,
            )?;
            Some(setup_job_dir.join("DESIGN_DOC.md"))
        } else {
            None
        };

        let krak_skill = format!("{}\n", KRAKOZHIA_SKILL_MD.trim());
        write_under_root(
            &setup_work_dir,
            ".agents/skills/krakozhia/SKILL.md",
            krak_skill.as_bytes(),
            0o400,
        )?;
        let krak_path = setup_job_dir.join("KRAKOZHIA_SKILL.md");
        write_under_root(
            &setup_job_dir,
            "KRAKOZHIA_SKILL.md",
            krak_skill.as_bytes(),
            0o400,
        )?;

        let prior_path = if !prior_triage_md.trim().is_empty() {
            write_under_root(
                &setup_job_dir,
                "PRIOR_TRIAGE.md",
                format!("{}\n", prior_triage_md.trim()).as_bytes(),
                0o400,
            )?;
            Some(setup_job_dir.join("PRIOR_TRIAGE.md"))
        } else {
            None
        };

        let catalog = render_catalog(&krak_path, &setup_skill_dirs, &skill_entries);
        write_under_root(&setup_work_dir, "HOST_SKILLS.md", catalog.as_bytes(), 0o400)?;
        let host_skills_path = setup_work_dir.join("HOST_SKILLS.md");
        sync_skill_symlinks(&setup_work_dir, &skill_entries)?;

        let mut injected = Vec::new();
        if !bundles_md.trim().is_empty() {
            injected.push(InjectedContextItem {
                name: "BUNDLES.md".to_string(),
                kind: "bundles".to_string(),
                description: format!("{bundle_count} logical file bundle(s)"),
                content_md: bundles_md,
            });
        }
        if !design_doc_md.trim().is_empty() {
            injected.push(InjectedContextItem {
                name: "DESIGN_DOC.md".to_string(),
                kind: "design_doc".to_string(),
                description: "Inline design document".to_string(),
                content_md: design_doc_md,
            });
        }
        if has_impact {
            let impact_md =
                read_bounded_utf8(&setup_snap_dir.join("IMPACT.md"), MAX_INJECTED_IMPACT_BYTES);
            if !impact_md.is_empty() {
                injected.push(InjectedContextItem {
                    name: "IMPACT.md".to_string(),
                    kind: "impact".to_string(),
                    description: "Impact report".to_string(),
                    content_md: impact_md,
                });
            }
        }
        if !prior_triage_md.trim().is_empty() {
            injected.push(InjectedContextItem {
                name: "PRIOR_TRIAGE.md".to_string(),
                kind: "prior_triage".to_string(),
                description: "Prior revision triage verdicts".to_string(),
                content_md: prior_triage_md,
            });
        }
        for (skill, _) in &skill_entries {
            if !skill.overlay_md.trim().is_empty() {
                injected.push(InjectedContextItem {
                    name: format!("{} (overlay)", skill.name),
                    kind: "skill_overlay".to_string(),
                    description: skill.description.clone(),
                    content_md: skill.overlay_md.clone(),
                });
            }
        }
        injected.push(InjectedContextItem {
            name: "HOST_SKILLS.md".to_string(),
            kind: "skills_catalog".to_string(),
            description: format!("{} skill(s) available", skill_entries.len() + 1),
            content_md: catalog,
        });
        Ok((
            review_json_path,
            design_doc_path,
            krak_path,
            host_skills_path,
            prior_path,
            injected,
        ))
    })
    .await??;

    Ok(JobWorkspace {
        job_dir,
        work_dir,
        snapshot_dir,
        base_snapshot_dir,
        review_json_path,
        design_doc_path,
        prior_triage_path,
        krakozhia_skill_path,
        host_skills_path,
        skill_dirs,
        injected_context,
        _leases: leases,
    })
}

fn read_bounded_utf8(path: &Path, limit: usize) -> String {
    let Ok(file) = File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::new();
    if file.take(limit as u64).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn render_catalog(
    krak_path: &Path,
    skill_dirs: &[PathBuf],
    entries: &[(AuditManifestSkill, PathBuf)],
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Available Host Skills\n\n{DEFAULT_CATALOG_INTRO}\n");
    if !skill_dirs.is_empty() {
        out.push_str("Host skill roots: ");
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

#[cfg(unix)]
fn sync_skill_symlinks(
    work_dir: &Path,
    entries: &[(AuditManifestSkill, PathBuf)],
) -> Result<(), WorkspaceError> {
    let skills_base = work_dir.join(".agents/skills");
    create_dir_all_private(&skills_base)?;
    for (skill, dir) in entries {
        let name = sanitize_cache_name(&skill.name);
        if name == "krakozhia" {
            continue;
        }
        let target = fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        std::os::unix::fs::symlink(&target, skills_base.join(&name))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn sync_skill_symlinks(
    _work_dir: &Path,
    _entries: &[(AuditManifestSkill, PathBuf)],
) -> Result<(), WorkspaceError> {
    Ok(())
}

fn sanitize_cache_name(raw: &str) -> String {
    let encoded = encode_path_segment(raw.trim());
    if encoded.is_empty() {
        "item".to_string()
    } else {
        encoded.replace(['/', '\\', ':'], "_")
    }
}

fn sibling_tmp_dir(dest: &Path, prefix: &str) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("{prefix}{}", Uuid::new_v4().simple()))
}
