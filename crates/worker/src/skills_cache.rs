//! Single-bundle ETag-cached skills directory under `<work_root>/_skills_bundle`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use krakozhia_artifacts::{
    ArtifactError, ArtifactKey, ArtifactStore, create_dir_all_private, extract_skills_bundle,
    remove_read_only_tree,
};
use krakozhia_protocol::skill::SkillsBundleManifest;
use thiserror::Error;
use uuid::Uuid;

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
}
