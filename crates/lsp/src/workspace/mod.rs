//! Review workspace lifecycle, incremental sync, idle LSP reaping, and LRU eviction.

pub(crate) mod compile_db;
pub(crate) mod paths;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::Utc;
use krakozhia_artifacts::{
    ArtifactKey, ArtifactStore, create_dir_all_private, remove_read_only_tree,
    sync_repo_snapshot_async, validate_relative_path, write_file_atomic,
};
use krakozhia_protocol::error::validate_review_id;
use krakozhia_protocol::lsp::{
    LspServerState, LspServerStatus, LspWorkspaceDeleteResponse, LspWorkspacePrepareRequest,
    LspWorkspacePrepareResponse,
};
use krakozhia_protocol::review::FileChangeType;
use tokio::sync::{Mutex, RwLock};

use self::compile_db::ensure_compile_commands;
use crate::config::LspConfig;
use crate::diagnostics::run_static_diagnostics;
use crate::error::LspServiceError;
use crate::lsp_client::{LspLanguage, LspSession, LspTargetKey, detect_lsp_targets};
use crate::metrics::MetricsRegistry;

const MANAGED_FILES_NAME: &str = "managed_files.json";

/// In-memory handle to one materialized review workspace.
pub(crate) struct WorkspaceEntry {
    pub review_id: String,
    pub ws_dir: PathBuf,
    pub repo_dir: PathBuf,
    pub lifecycle: Arc<RwLock<()>>,
    lsp_sessions: Mutex<HashMap<LspTargetKey, Arc<LspSession>>>,
    compile_db_dir: RwLock<Option<PathBuf>>,
    last_used_epoch_secs: AtomicI64,
}

impl WorkspaceEntry {
    fn new(review_id: String, ws_dir: PathBuf) -> Self {
        let repo_dir = ws_dir.join("repo");
        Self {
            review_id,
            ws_dir,
            repo_dir,
            lifecycle: Arc::new(RwLock::new(())),
            lsp_sessions: Mutex::new(HashMap::new()),
            compile_db_dir: RwLock::new(None),
            last_used_epoch_secs: AtomicI64::new(Utc::now().timestamp()),
        }
    }

    pub(crate) fn touch(&self) {
        self.last_used_epoch_secs
            .store(Utc::now().timestamp(), Ordering::Release);
    }

    fn last_used_epoch_secs(&self) -> i64 {
        self.last_used_epoch_secs.load(Ordering::Acquire)
    }

    async fn shutdown_all_sessions(&self) {
        let sessions: Vec<Arc<LspSession>> = self
            .lsp_sessions
            .lock()
            .await
            .drain()
            .map(|(_, s)| s)
            .collect();
        for session in sessions {
            session.shutdown().await;
        }
    }

    async fn session_count(&self) -> usize {
        self.lsp_sessions.lock().await.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EvictionCandidate {
    review_id: String,
    last_used_epoch_secs: i64,
}

/// Shared manager owning all cached workspaces and their child LSP server pools.
#[derive(Clone)]
pub struct WorkspaceManager {
    artifacts: ArtifactStore,
    cfg: LspConfig,
    metrics: Arc<MetricsRegistry>,
    workspaces: Arc<RwLock<HashMap<String, Arc<WorkspaceEntry>>>>,
}

impl WorkspaceManager {
    /// Creates a new manager backed by `artifacts` and `cfg`.
    pub fn new(artifacts: ArtifactStore, cfg: LspConfig, metrics: Arc<MetricsRegistry>) -> Self {
        Self {
            artifacts,
            cfg,
            metrics,
            workspaces: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Returns a reference to the active configuration.
    pub fn config(&self) -> &LspConfig {
        &self.cfg
    }

    /// Returns current `(active_workspaces, running_lsp_servers)` counts for metrics.
    pub async fn runtime_counts(&self) -> (usize, usize) {
        let entries: Vec<Arc<WorkspaceEntry>> =
            self.workspaces.read().await.values().cloned().collect();
        let mut servers = 0usize;
        for entry in &entries {
            servers += entry.session_count().await;
        }
        (entries.len(), servers)
    }

    /// Returns current disk usage percentage for `cache_dir` when available.
    pub fn cache_disk_usage_pct(&self) -> Option<u64> {
        disk_usage_pct(&self.cfg.cache_dir)
    }

    /// Downloads and syncs a revision snapshot, runs static diagnostics, and warms matching LSPs.
    pub async fn prepare(
        &self,
        req: LspWorkspacePrepareRequest,
    ) -> Result<LspWorkspacePrepareResponse, LspServiceError> {
        validate_review_id(&req.review_id)
            .map_err(|err| LspServiceError::InvalidArgument(err.message))?;
        if req.revision < 1 {
            return Err(LspServiceError::InvalidArgument(
                "revision must be at least 1".to_string(),
            ));
        }
        let snapshot_key = ArtifactKey::parse(&req.snapshot_key)?;
        for rel in &req.changed_files {
            validate_relative_path(rel)?;
        }

        create_dir_all_private(&self.cfg.workspaces_dir())?;
        let archive_bytes = self.artifacts.get_bytes(&snapshot_key).await?;
        self.evict_if_needed(&req.review_id).await;

        let (entry, _write_guard) = loop {
            let candidate = self.get_or_insert_entry(&req.review_id).await;
            let guard = Arc::clone(&candidate.lifecycle).write_owned().await;
            let still_current = self
                .workspaces
                .read()
                .await
                .get(&req.review_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &candidate));
            if still_current {
                break (candidate, guard);
            }
        };
        entry.touch();

        create_dir_all_private(&entry.ws_dir)?;
        let managed_path = entry.ws_dir.join(MANAGED_FILES_NAME);
        let prev_managed = load_managed_files(&managed_path);

        let synced =
            sync_repo_snapshot_async(archive_bytes, entry.repo_dir.clone(), prev_managed).await?;
        save_managed_files(&managed_path, &synced.managed_files)?;

        let changed_files = resolve_changed_files(&req.changed_files, &synced.meta.changed_files);
        let prev_compile_db = entry.compile_db_dir.read().await.clone();
        let compile_db_dir = ensure_compile_commands(
            &entry.repo_dir,
            &entry.ws_dir.join("meta"),
            &self.cfg.php_config_bin,
        )
        .await?;
        let compile_db_changed = prev_compile_db != compile_db_dir;
        *entry.compile_db_dir.write().await = compile_db_dir.clone();

        let modified_lockfiles: HashSet<String> = synced
            .created_paths
            .iter()
            .chain(synced.modified_paths.iter())
            .filter(|p| krakozhia_protocol::skill::is_review_lockfile(p))
            .cloned()
            .collect();

        // Run one-shot static diagnostics before warming cold LSPs so clippy releases RAM first.
        let diag_summary = run_static_diagnostics(
            &self.cfg,
            &entry.ws_dir,
            &entry.repo_dir,
            &changed_files,
            compile_db_dir.as_deref(),
            &modified_lockfiles,
        )
        .await;
        for (tool, count) in &diag_summary.counts_by_tool {
            self.metrics.add_diagnostics(tool, *count);
        }

        let mut warnings = diag_summary.warnings;
        let targets = detect_lsp_targets(
            &entry.repo_dir,
            &changed_files,
            &req.languages,
            compile_db_dir.as_deref(),
        );
        let mut touched_paths: Vec<String> = synced
            .created_paths
            .iter()
            .chain(synced.modified_paths.iter())
            .chain(synced.deleted_paths.iter())
            .cloned()
            .collect();
        touched_paths.sort();

        let active_lsps = self
            .reconcile_lsp_sessions(
                &entry,
                &targets,
                &synced.created_paths,
                &synced.modified_paths,
                &synced.deleted_paths,
                &touched_paths,
                compile_db_changed,
                compile_db_dir.as_deref(),
                &mut warnings,
            )
            .await;

        entry.touch();
        self.metrics.inc_prepare("ok");

        Ok(LspWorkspacePrepareResponse {
            workspace_id: req.review_id,
            revision: req.revision,
            active_lsps,
            warnings,
            diagnostics: diag_summary.diagnostics,
            total_diagnostics: diag_summary.total_diagnostics,
            diagnostics_truncated: diag_summary.truncated,
        })
    }

    /// Deletes a workspace from disk and terminates all child LSP processes for it.
    pub async fn delete(
        &self,
        review_id: &str,
    ) -> Result<LspWorkspaceDeleteResponse, LspServiceError> {
        validate_review_id(review_id)
            .map_err(|err| LspServiceError::InvalidArgument(err.message))?;

        let entry = self.workspaces.read().await.get(review_id).cloned();
        let ws_dir = self.cfg.workspaces_dir().join(review_id);
        let mut removed = false;

        if let Some(entry) = entry {
            let _guard = entry.lifecycle.write().await;
            entry.shutdown_all_sessions().await;
            if ws_dir.exists() {
                let dir_to_remove = ws_dir.clone();
                let _ = tokio::task::spawn_blocking(move || remove_read_only_tree(&dir_to_remove))
                    .await;
            }
            self.workspaces.write().await.remove(review_id);
            removed = true;
        } else if ws_dir.exists() {
            let dir_to_remove = ws_dir.clone();
            let _ =
                tokio::task::spawn_blocking(move || remove_read_only_tree(&dir_to_remove)).await;
            removed = true;
        }
        Ok(LspWorkspaceDeleteResponse {
            workspace_id: review_id.to_string(),
            removed,
        })
    }

    /// Looks up an active workspace in memory or reloads an existing on-disk workspace.
    pub(crate) async fn get_or_reload_workspace(
        &self,
        workspace_id: &str,
    ) -> Result<Arc<WorkspaceEntry>, LspServiceError> {
        validate_review_id(workspace_id)
            .map_err(|err| LspServiceError::InvalidArgument(err.message))?;

        if let Some(entry) = self.workspaces.read().await.get(workspace_id).cloned() {
            entry.touch();
            return Ok(entry);
        }

        let ws_dir = self.cfg.workspaces_dir().join(workspace_id);
        if ws_dir.join("repo").is_dir() && ws_dir.join(MANAGED_FILES_NAME).is_file() {
            let entry = self.get_or_insert_entry(workspace_id).await;
            let meta_dir = ws_dir.join("meta");
            if ws_dir.join("repo/compile_commands.json").is_file() {
                *entry.compile_db_dir.write().await = Some(ws_dir.join("repo"));
            } else if meta_dir.join("compile_commands.json").is_file() {
                *entry.compile_db_dir.write().await = Some(meta_dir);
            }
            entry.touch();
            return Ok(entry);
        }

        Err(LspServiceError::NotFound(format!(
            "workspace {workspace_id} not found"
        )))
    }

    /// Returns an alive LSP session for `rel_path`, lazily starting one if needed.
    pub(crate) async fn ensure_session_for_file(
        &self,
        entry: &WorkspaceEntry,
        rel_path: &str,
    ) -> Result<Arc<LspSession>, LspServiceError> {
        let clean_rel = validate_relative_path(rel_path)?;
        let Some(language) = LspLanguage::from_file_path(&clean_rel) else {
            return Err(LspServiceError::InvalidArgument(format!(
                "no LSP server configured for {clean_rel}"
            )));
        };
        let compile_db_dir = entry.compile_db_dir.read().await.clone();
        let targets = detect_lsp_targets(
            &entry.repo_dir,
            std::slice::from_ref(&clean_rel),
            &[],
            compile_db_dir.as_deref(),
        );
        let Some(key) = targets.into_iter().find(|t| t.language == language) else {
            return Err(LspServiceError::Unavailable(format!(
                "no {} project root found for {clean_rel}",
                language.server_name()
            )));
        };

        let existing = entry.lsp_sessions.lock().await.get(&key).cloned();
        if let Some(session) = existing {
            if session.is_alive() {
                session.touch();
                return Ok(session);
            }
            session.shutdown().await;
            entry.lsp_sessions.lock().await.remove(&key);
        }

        let (session, status) = LspSession::start(
            key.clone(),
            &self.cfg,
            &entry.ws_dir,
            &entry.repo_dir,
            compile_db_dir.as_deref(),
        )
        .await?;
        if status.state == LspServerState::Failed {
            session.shutdown().await;
            return Err(LspServiceError::Unavailable(format!(
                "{} failed during startup",
                language.server_name()
            )));
        }
        let mut sessions = entry.lsp_sessions.lock().await;
        if let Some(winner) = sessions.get(&key).cloned()
            && winner.is_alive()
        {
            drop(sessions);
            session.shutdown().await;
            winner.touch();
            return Ok(winner);
        }
        sessions.insert(key, Arc::clone(&session));
        Ok(session)
    }

    /// Shuts down idle LSP child processes while keeping cached workspace files on disk.
    pub async fn reap_idle_lsps(&self) -> usize {
        let cutoff = Utc::now().timestamp() - self.cfg.idle_timeout.as_secs() as i64;
        let entries: Vec<Arc<WorkspaceEntry>> =
            self.workspaces.read().await.values().cloned().collect();
        let mut reaped = 0usize;

        for entry in entries {
            let Ok(_guard) = entry.lifecycle.try_read() else {
                continue;
            };
            let to_stop: Vec<Arc<LspSession>> = {
                let mut sessions = entry.lsp_sessions.lock().await;
                let stale_keys: Vec<LspTargetKey> = sessions
                    .iter()
                    .filter(|(_, s)| !s.is_alive() || s.last_used_epoch_secs() <= cutoff)
                    .map(|(k, _)| k.clone())
                    .collect();
                let mut removed = Vec::with_capacity(stale_keys.len());
                for key in stale_keys {
                    if let Some(session) = sessions.remove(&key) {
                        removed.push(session);
                    }
                }
                removed
            };
            for session in to_stop {
                session.shutdown().await;
                reaped += 1;
            }
        }
        reaped
    }

    /// Shuts down all running LSP server processes gracefully.
    pub async fn shutdown_all(&self) {
        let entries: Vec<Arc<WorkspaceEntry>> =
            self.workspaces.read().await.values().cloned().collect();
        for entry in entries {
            entry.shutdown_all_sessions().await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn reconcile_lsp_sessions(
        &self,
        entry: &WorkspaceEntry,
        targets: &[LspTargetKey],
        created: &[String],
        modified: &[String],
        deleted: &[String],
        touched_paths: &[String],
        compile_db_changed: bool,
        compile_db_dir: Option<&Path>,
        warnings: &mut Vec<String>,
    ) -> Vec<LspServerStatus> {
        let mut to_restart = Vec::new();
        let existing_keys: Vec<LspTargetKey> =
            entry.lsp_sessions.lock().await.keys().cloned().collect();

        for key in existing_keys {
            let manifest_changed = touched_paths
                .iter()
                .any(|p| key.language.is_manifest_path(p));
            let c_db_changed = key.language == LspLanguage::C && compile_db_changed;
            let alive = entry
                .lsp_sessions
                .lock()
                .await
                .get(&key)
                .is_some_and(|s| s.is_alive());
            if !alive || manifest_changed || c_db_changed {
                to_restart.push(key);
            }
        }
        for key in to_restart {
            if let Some(session) = entry.lsp_sessions.lock().await.remove(&key) {
                session.shutdown().await;
            }
        }

        // Sync incremental file changes into remaining warm LSP sessions.
        let warm_sessions: Vec<Arc<LspSession>> =
            entry.lsp_sessions.lock().await.values().cloned().collect();
        for session in warm_sessions {
            session.sync_changes(created, modified, deleted).await;
        }

        let mut active_lsps = Vec::new();
        for key in targets {
            let existing = entry.lsp_sessions.lock().await.get(key).cloned();
            if let Some(session) = existing {
                active_lsps.push(session.status().await);
                continue;
            }
            match LspSession::start(
                key.clone(),
                &self.cfg,
                &entry.ws_dir,
                &entry.repo_dir,
                compile_db_dir,
            )
            .await
            {
                Ok((session, status)) => {
                    if status.state == LspServerState::Failed {
                        session.shutdown().await;
                        warnings.push(format!(
                            "{} failed during warmup: {}",
                            key.language.server_name(),
                            status.detail
                        ));
                    } else {
                        entry.lsp_sessions.lock().await.insert(key.clone(), session);
                    }
                    active_lsps.push(status);
                }
                Err(err) => {
                    warnings.push(format!(
                        "{} unavailable: {}",
                        key.language.server_name(),
                        err.client_message()
                    ));
                    active_lsps.push(LspServerStatus {
                        language: key.language.as_str().to_string(),
                        server: key.language.server_name().to_string(),
                        state: LspServerState::Unavailable,
                        root_rel_path: key.root_rel_path.clone(),
                        detail: err.client_message().to_string(),
                    });
                }
            }
        }
        active_lsps
    }

    async fn get_or_insert_entry(&self, review_id: &str) -> Arc<WorkspaceEntry> {
        let mut map = self.workspaces.write().await;
        map.entry(review_id.to_string())
            .or_insert_with(|| {
                let ws_dir = self.cfg.workspaces_dir().join(review_id);
                Arc::new(WorkspaceEntry::new(review_id.to_string(), ws_dir))
            })
            .clone()
    }

    async fn evict_if_needed(&self, protected_id: &str) {
        let mut skipped = HashSet::new();
        loop {
            let disk_pct = disk_usage_pct(&self.cfg.cache_dir);
            let candidates: Vec<EvictionCandidate> = {
                let map = self.workspaces.read().await;
                map.values()
                    .filter(|e| !skipped.contains(&e.review_id))
                    .map(|e| EvictionCandidate {
                        review_id: e.review_id.clone(),
                        last_used_epoch_secs: e.last_used_epoch_secs(),
                    })
                    .collect()
            };
            let total_count = self.workspaces.read().await.len();
            let Some(victim_id) = select_next_eviction_target(
                &candidates,
                protected_id,
                total_count,
                disk_pct,
                self.cfg.lru_high_water_pct,
                self.cfg.max_workspaces,
            ) else {
                break;
            };

            let maybe_entry = self.workspaces.read().await.get(&victim_id).cloned();
            let Some(entry) = maybe_entry else {
                continue;
            };
            let Ok(_guard) = entry.lifecycle.try_write() else {
                skipped.insert(victim_id);
                continue;
            };
            entry.shutdown_all_sessions().await;
            let ws_dir = entry.ws_dir.clone();
            let _ = tokio::task::spawn_blocking(move || remove_read_only_tree(&ws_dir)).await;
            self.workspaces.write().await.remove(&victim_id);
        }
    }
}

fn select_next_eviction_target(
    candidates: &[EvictionCandidate],
    protected_id: &str,
    total_workspaces: usize,
    disk_pct: Option<u64>,
    high_water_pct: u64,
    max_workspaces: usize,
) -> Option<String> {
    let over_disk = disk_pct.is_some_and(|pct| pct >= high_water_pct);
    let over_count = total_workspaces > max_workspaces;
    if !over_disk && !over_count {
        return None;
    }
    candidates
        .iter()
        .filter(|c| c.review_id != protected_id)
        .min_by_key(|c| (c.last_used_epoch_secs, &c.review_id))
        .map(|c| c.review_id.clone())
}

fn resolve_changed_files(
    requested: &[String],
    meta_changed: &[krakozhia_protocol::review::RevisionChangedFile],
) -> Vec<String> {
    if !requested.is_empty() {
        return requested.to_vec();
    }
    meta_changed
        .iter()
        .filter(|f| f.change_type != FileChangeType::Deleted && f.omitted_reason.is_empty())
        .filter_map(|f| validate_relative_path(&f.path).ok())
        .collect()
}

fn load_managed_files(managed_path: &Path) -> BTreeSet<String> {
    if let Ok(raw) = fs::read(managed_path)
        && let Ok(parsed) = serde_json::from_slice::<BTreeSet<String>>(&raw)
    {
        return parsed;
    }
    BTreeSet::new()
}

fn save_managed_files(
    managed_path: &Path,
    files: &BTreeSet<String>,
) -> Result<(), LspServiceError> {
    let encoded = serde_json::to_vec(files)
        .map_err(|err| LspServiceError::Internal(format!("managed_files encode failed: {err}")))?;
    write_file_atomic(managed_path, &encoded, 0o600, true)?;
    Ok(())
}

#[cfg(unix)]
fn disk_usage_pct(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // Safety: c_path is NUL-terminated and stat is a valid writable statvfs struct.
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let total = u128::from(stat.f_blocks);
    let avail = u128::from(stat.f_bavail);
    if total == 0 {
        return None;
    }
    let used = total.saturating_sub(avail);
    u64::try_from((used * 100) / total).ok()
}

#[cfg(not(unix))]
fn disk_usage_pct(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_next_eviction_target_picks_oldest_unprotected_only_when_over_threshold() {
        let candidates = vec![
            EvictionCandidate {
                review_id: "rev_active".to_string(),
                last_used_epoch_secs: 1,
            },
            EvictionCandidate {
                review_id: "rev_oldest".to_string(),
                last_used_epoch_secs: 10,
            },
            EvictionCandidate {
                review_id: "rev_newer".to_string(),
                last_used_epoch_secs: 20,
            },
        ];

        assert_eq!(
            select_next_eviction_target(&candidates, "rev_active", 3, Some(50), 80, 5),
            None
        );
        assert_eq!(
            select_next_eviction_target(&candidates, "rev_active", 3, Some(80), 80, 5).as_deref(),
            Some("rev_oldest")
        );
        assert_eq!(
            select_next_eviction_target(&candidates, "rev_active", 3, Some(20), 80, 2).as_deref(),
            Some("rev_oldest")
        );
        assert_eq!(
            select_next_eviction_target(&candidates[..1], "rev_active", 1, Some(95), 80, 1),
            None
        );
    }
}
