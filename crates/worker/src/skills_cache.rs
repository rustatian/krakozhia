//! Single-bundle ETag-cached skills directory under `<work_root>/_skills_bundle`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use krakozhia_artifacts::{
    ArtifactError, ArtifactKey, ArtifactStore, create_dir_all_private, extract_skills_bundle,
    remove_read_only_tree, write_file_atomic,
};
use krakozhia_protocol::skill::{GLOBAL_RULES_FILE, SkillsBundleManifest, validate_global_rules};
use thiserror::Error;
use uuid::Uuid;

const STALE_TMP_MAX_AGE: Duration = Duration::from_secs(5 * 60);
const STALE_BUNDLE_MAX_AGE: Duration = Duration::from_secs(30 * 60);

/// Error returned while refreshing skills or materializing a full-repo review job.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("{0}")]
    Artifact(#[from] ArtifactError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Join(#[from] tokio::task::JoinError),
}

struct CachedBundleState {
    etag: String,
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
    pub dir: PathBuf,
    pub manifest: SkillsBundleManifest,
    /// Pins `dir` against stale-bundle pruning until dropped.
    pub lease: Option<SkillsBundleLease>,
}

/// Caches the single `skills/bundle.tar.zst` archive under `<work_root>/_skills_bundle` by ETag.
#[derive(Clone)]
pub struct SkillsBundleCache {
    root: PathBuf,
    global_agents_path: Option<PathBuf>,
    state: Arc<Mutex<Option<CachedBundleState>>>,
    active_leases: Arc<Mutex<HashMap<String, usize>>>,
}

impl SkillsBundleCache {
    /// Creates a skills bundle cache rooted under `<work_root>/_skills_bundle`.
    pub fn new(work_root: &Path) -> Self {
        Self {
            root: work_root.join("_skills_bundle"),
            global_agents_path: None,
            state: Arc::new(Mutex::new(None)),
            active_leases: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Creates a cache that also syncs root `GLOBAL_RULES.md` to `global_agents_path`.
    pub fn with_global_agents_path(work_root: &Path, global_agents_path: PathBuf) -> Self {
        Self {
            root: work_root.join("_skills_bundle"),
            global_agents_path: Some(global_agents_path),
            state: Arc::new(Mutex::new(None)),
            active_leases: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns `<HOME>/.gemini/AGENTS.md` when `HOME` is set and non-empty.
    pub fn default_global_agents_path() -> Option<PathBuf> {
        std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join(".gemini").join("AGENTS.md"))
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
            self.sync_global_rules(None).await?;
            return Ok(CachedSkillsBundle {
                dir: self.root.clone(),
                manifest: SkillsBundleManifest::default(),
                lease: None,
            });
        };

        let target_name = sanitize_segment(&etag);
        // Acquire a lease before checking or extracting so concurrent refreshes do not prune this directory.
        let lease = self.acquire_lease(&target_name);
        let target_dir = self.root.join(&target_name);

        let cached_manifest = {
            let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .as_ref()
                .filter(|current| current.etag == etag)
                .map(|current| current.manifest.clone())
        };
        if let Some(manifest) = cached_manifest {
            let check_dir = target_dir.clone();
            if tokio::task::spawn_blocking(move || check_dir.is_dir()).await? {
                self.sync_global_rules(Some(&target_dir)).await?;
                return Ok(CachedSkillsBundle {
                    dir: target_dir,
                    manifest,
                    lease: Some(lease),
                });
            }
        }

        let check_target = target_dir.clone();
        if let Some(manifest) =
            tokio::task::spawn_blocking(move || read_cached_manifest(&check_target)).await??
        {
            self.store_cached(etag, manifest.clone());
            self.sync_global_rules(Some(&target_dir)).await?;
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
                        match read_cached_manifest(&final_dir)? {
                            Some(manifest) => manifest,
                            None => return Err(WorkspaceError::Io(err)),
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

        self.store_cached(etag, manifest.clone());
        self.sync_global_rules(Some(&target_dir)).await?;
        Ok(CachedSkillsBundle {
            dir: target_dir,
            manifest,
            lease: Some(lease),
        })
    }

    async fn sync_global_rules(&self, bundle_dir: Option<&Path>) -> Result<(), WorkspaceError> {
        let Some(target) = self.global_agents_path.clone() else {
            return Ok(());
        };
        let owned_bundle = bundle_dir.map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || sync_global_agents_md(owned_bundle.as_deref(), &target))
            .await?
    }

    fn store_cached(&self, etag: String, manifest: SkillsBundleManifest) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(CachedBundleState { etag, manifest });
    }
}

fn sync_global_agents_md(bundle_dir: Option<&Path>, target: &Path) -> Result<(), WorkspaceError> {
    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        tracing::warn!(
            path = %target.display(),
            "refusing to overwrite existing AGENTS.md symlink"
        );
        return Ok(());
    }
    let source = bundle_dir
        .map(|dir| dir.join(GLOBAL_RULES_FILE))
        .filter(|path| path.is_file());
    let Some(src_path) = source else {
        match fs::remove_file(target) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(WorkspaceError::Io(err)),
        }
    };
    let bytes = fs::read(&src_path)?;
    validate_global_rules(&bytes)
        .map_err(|err| WorkspaceError::Artifact(ArtifactError::InvalidPath(err.to_string())))?;
    if target.is_file()
        && let Ok(existing) = fs::read(target)
        && existing == bytes
    {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        create_dir_all_private(parent)?;
    }
    write_file_atomic(target, &bytes, 0o600, true)?;
    Ok(())
}

fn read_cached_manifest(dir: &Path) -> Result<Option<SkillsBundleManifest>, WorkspaceError> {
    match fs::read_to_string(dir.join("manifest.json")) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|err| WorkspaceError::Artifact(ArtifactError::Json(err))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(WorkspaceError::Io(err)),
    }
}

pub(crate) fn sanitize_segment(raw: &str) -> String {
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

#[cfg(test)]
mod tests {
    use krakozhia_protocol::skill::MAX_GLOBAL_RULES_BYTES;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn sanitize_segment_and_stale_bundle_pruning_respect_leases() {
        for raw in ["", "   ", ".", "..", " .. "] {
            assert_eq!(sanitize_segment(raw), "item", "input {raw:?}");
        }
        assert_eq!(sanitize_segment("a/b:c"), "a_b_c");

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
        assert!(leased.is_dir());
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
        assert!(!leased.exists());
    }

    #[test]
    fn sync_global_agents_md_writes_removes_and_preserves_symlinks() {
        let tmp = TempDir::new().unwrap();
        let bundle_v1 = tmp.path().join("bundle-v1");
        let bundle_v2 = tmp.path().join("bundle-v2");
        fs::create_dir_all(&bundle_v1).unwrap();
        fs::create_dir_all(&bundle_v2).unwrap();
        fs::write(bundle_v1.join(GLOBAL_RULES_FILE), "# Rules v1\n").unwrap();

        let target = tmp.path().join(".gemini/AGENTS.md");
        sync_global_agents_md(Some(&bundle_v1), &target).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Rules v1\n");

        fs::write(bundle_v1.join(GLOBAL_RULES_FILE), "# Rules v1 updated\n").unwrap();
        sync_global_agents_md(Some(&bundle_v1), &target).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Rules v1 updated\n");

        // Oversized and invalid UTF-8 rules fail without modifying the existing target.
        fs::write(
            bundle_v1.join(GLOBAL_RULES_FILE),
            vec![b'r'; MAX_GLOBAL_RULES_BYTES + 1],
        )
        .unwrap();
        assert!(matches!(
            sync_global_agents_md(Some(&bundle_v1), &target),
            Err(WorkspaceError::Artifact(ArtifactError::InvalidPath(_)))
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Rules v1 updated\n");

        fs::write(bundle_v1.join(GLOBAL_RULES_FILE), [0xff, 0xfe]).unwrap();
        assert!(matches!(
            sync_global_agents_md(Some(&bundle_v1), &target),
            Err(WorkspaceError::Artifact(ArtifactError::InvalidPath(_)))
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Rules v1 updated\n");

        // Restore valid rules before symlink checks below.
        fs::write(bundle_v1.join(GLOBAL_RULES_FILE), "# Rules v1 updated\n").unwrap();

        // Bundle without GLOBAL_RULES.md removes regular target file.
        sync_global_agents_md(Some(&bundle_v2), &target).unwrap();
        assert!(!target.exists());

        #[cfg(unix)]
        {
            let linked_src = tmp.path().join("host-agents.md");
            fs::write(&linked_src, "# Host Rules\n").unwrap();
            std::os::unix::fs::symlink(&linked_src, &target).unwrap();
            sync_global_agents_md(Some(&bundle_v1), &target).unwrap();
            assert!(
                fs::symlink_metadata(&target)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(fs::read_to_string(&linked_src).unwrap(), "# Host Rules\n");
            sync_global_agents_md(None, &target).unwrap();
            assert!(
                fs::symlink_metadata(&target)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }
    }
}
