//! Review workspace lifecycle, incremental sync, idle LSP reaping, and LRU eviction.

pub(crate) mod compile_db;
mod eviction;
pub(crate) mod paths;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::Utc;
use krakozhia_artifacts::{
    ArtifactKey, ArtifactStore, SyncedRepoSnapshot, create_dir_all_private, remove_read_only_tree,
    sync_repo_snapshot_async, validate_relative_path, write_file_atomic,
};
use krakozhia_protocol::error::validate_review_id;
use krakozhia_protocol::lsp::{
    LspServerState, LspServerStatus, LspWorkspaceDeleteResponse, LspWorkspacePrepareRequest,
    LspWorkspacePrepareResponse,
};
use krakozhia_protocol::review::FileChangeType;
use tokio::sync::{Mutex, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

use self::compile_db::ensure_compile_commands;
use self::eviction::{
    EvictionCandidate, disk_usage_pct, next_trash_path, probe_compile_db_dir,
    scan_existing_workspaces, select_next_eviction_target,
};
use crate::config::LspConfig;
use crate::diagnostics::run_static_diagnostics;
use crate::error::LspServiceError;
use crate::lsp_client::{LspLanguage, LspSession, LspTargetKey, detect_lsp_targets};
use crate::metrics::MetricsRegistry;

const MANAGED_FILES_NAME: &str = "managed_files.json";

/// Active workspace and running LSP process counts reported on `/metrics`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeCounts {
    pub active_workspaces: usize,
    pub running_servers: usize,
}

/// In-memory handle to one materialized review workspace.
pub(crate) struct WorkspaceEntry {
    pub review_id: String,
    pub ws_dir: PathBuf,
    pub repo_dir: PathBuf,
    lifecycle: Arc<RwLock<()>>,
    lsp_sessions: Mutex<HashMap<LspTargetKey, Arc<LspSession>>>,
    session_start_locks: Mutex<HashMap<LspTargetKey, Arc<Mutex<()>>>>,
    compile_db_dir: RwLock<Option<PathBuf>>,
    last_used_epoch_secs: AtomicI64,
}

impl WorkspaceEntry {
    fn new(
        review_id: String,
        ws_dir: PathBuf,
        last_used_epoch_secs: i64,
        compile_db_dir: Option<PathBuf>,
    ) -> Self {
        let repo_dir = ws_dir.join("repo");
        Self {
            review_id,
            ws_dir,
            repo_dir,
            lifecycle: Arc::new(RwLock::new(())),
            lsp_sessions: Mutex::new(HashMap::new()),
            session_start_locks: Mutex::new(HashMap::new()),
            compile_db_dir: RwLock::new(compile_db_dir),
            last_used_epoch_secs: AtomicI64::new(last_used_epoch_secs),
        }
    }

    pub(crate) fn touch(&self) {
        self.last_used_epoch_secs
            .store(Utc::now().timestamp(), Ordering::Release);
    }

    fn last_used_epoch_secs(&self) -> i64 {
        self.last_used_epoch_secs.load(Ordering::Acquire)
    }

    async fn drain_sessions(&self) -> Vec<Arc<LspSession>> {
        self.lsp_sessions
            .lock()
            .await
            .drain()
            .map(|(_, s)| s)
            .collect()
    }

    async fn session_start_lock(&self, key: &LspTargetKey) -> Arc<Mutex<()>> {
        let mut locks = self.session_start_locks.lock().await;
        locks
            .entry(key.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    async fn session_count(&self) -> usize {
        self.lsp_sessions.lock().await.len()
    }
}

struct ReconcileInput<'a> {
    entry: &'a WorkspaceEntry,
    targets: &'a [LspTargetKey],
    synced: &'a SyncedRepoSnapshot,
    compile_db_changed: bool,
    compile_db_dir: Option<&'a Path>,
}

struct DetachedWorkspace {
    sessions: Vec<Arc<LspSession>>,
    trash_path: Option<PathBuf>,
    removed_on_disk: bool,
}

enum TrashMoveResult {
    Missing,
    Moved(PathBuf),
    RenameFailed,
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

    /// Indexes pre-restart workspaces immediately and removes leftover `.trash-*` trees asynchronously.
    pub async fn load_existing_workspaces(&self) {
        let workspaces_dir = self.cfg.workspaces_dir();
        let scanned =
            tokio::task::spawn_blocking(move || scan_existing_workspaces(&workspaces_dir))
                .await
                .unwrap_or_default();
        if !scanned.workspaces.is_empty() {
            let mut map = self.workspaces.write().await;
            for item in scanned.workspaces {
                map.entry(item.review_id.clone()).or_insert_with(|| {
                    let ws_dir = self.cfg.workspaces_dir().join(&item.review_id);
                    Arc::new(WorkspaceEntry::new(
                        item.review_id,
                        ws_dir,
                        item.last_used_epoch_secs,
                        item.compile_db_dir,
                    ))
                });
            }
        }
        if !scanned.trash_dirs.is_empty() {
            let trash_dirs = scanned.trash_dirs;
            tokio::task::spawn_blocking(move || {
                for dir in trash_dirs {
                    remove_read_only_tree(&dir);
                }
            });
        }
    }

    /// Returns a reference to the active configuration.
    pub fn config(&self) -> &LspConfig {
        &self.cfg
    }

    /// Returns current active workspace and running LSP process counts for metrics.
    pub async fn runtime_counts(&self) -> RuntimeCounts {
        let entries: Vec<Arc<WorkspaceEntry>> =
            self.workspaces.read().await.values().cloned().collect();
        let mut running_servers = 0usize;
        for entry in &entries {
            running_servers += entry.session_count().await;
        }
        RuntimeCounts {
            active_workspaces: entries.len(),
            running_servers,
        }
    }

    /// Returns current disk usage percentage for `cache_dir` when available.
    pub async fn cache_disk_usage_pct(&self) -> Option<u64> {
        let cache_dir = self.cfg.cache_dir.clone();
        tokio::task::spawn_blocking(move || disk_usage_pct(&cache_dir))
            .await
            .ok()
            .flatten()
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

        let workspaces_dir = self.cfg.workspaces_dir();
        tokio::task::spawn_blocking(move || create_dir_all_private(&workspaces_dir))
            .await
            .map_err(|err| LspServiceError::Internal(format!("workspace mkdir failed: {err}")))??;

        let archive_bytes = self.artifacts.get_bytes(&snapshot_key).await?;
        let (entry, _write_guard) = self.acquire_workspace_write(&req.review_id).await;
        entry.touch();
        self.evict_if_needed(&req.review_id).await;

        let ws_dir_init = entry.ws_dir.clone();
        let managed_path = entry.ws_dir.join(MANAGED_FILES_NAME);
        let prev_managed = tokio::task::spawn_blocking({
            let managed_path = managed_path.clone();
            move || -> Result<BTreeSet<String>, LspServiceError> {
                create_dir_all_private(&ws_dir_init)?;
                Ok(load_managed_files(&managed_path))
            }
        })
        .await
        .map_err(|err| LspServiceError::Internal(format!("managed_files load failed: {err}")))??;

        let synced =
            sync_repo_snapshot_async(archive_bytes, entry.repo_dir.clone(), prev_managed).await?;
        let managed_snapshot = synced.managed_files.clone();
        tokio::task::spawn_blocking(move || save_managed_files(&managed_path, &managed_snapshot))
            .await
            .map_err(|err| {
                LspServiceError::Internal(format!("managed_files save failed: {err}"))
            })??;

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
        let targets = tokio::task::spawn_blocking({
            let repo_dir = entry.repo_dir.clone();
            let changed_files = changed_files.clone();
            let languages = req.languages.clone();
            let compile_db_dir = compile_db_dir.clone();
            move || {
                detect_lsp_targets(
                    &repo_dir,
                    &changed_files,
                    &languages,
                    compile_db_dir.as_deref(),
                )
            }
        })
        .await
        .map_err(|err| LspServiceError::Internal(format!("target discovery failed: {err}")))?;

        let active_lsps = self
            .reconcile_lsp_sessions(
                ReconcileInput {
                    entry: &entry,
                    targets: &targets,
                    synced: &synced,
                    compile_db_changed,
                    compile_db_dir: compile_db_dir.as_deref(),
                },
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

    /// Deletes a workspace atomically by renaming to trash under lock before shutting down LSPs.
    pub async fn delete(
        &self,
        review_id: &str,
    ) -> Result<LspWorkspaceDeleteResponse, LspServiceError> {
        validate_review_id(review_id)
            .map_err(|err| LspServiceError::InvalidArgument(err.message))?;

        let ws_dir = self.cfg.workspaces_dir().join(review_id);
        let needs_entry = self.workspaces.read().await.contains_key(review_id)
            || tokio::task::spawn_blocking({
                let ws_dir = ws_dir.clone();
                move || ws_dir.exists()
            })
            .await
            .unwrap_or(false);
        if !needs_entry {
            return Ok(LspWorkspaceDeleteResponse {
                workspace_id: review_id.to_string(),
                removed: false,
            });
        }

        let (entry, write_guard) = self.acquire_workspace_write(review_id).await;
        let detached = self.detach_workspace(&entry).await;
        drop(write_guard);

        let removed = detached.removed_on_disk;
        finish_detached(detached).await;
        Ok(LspWorkspaceDeleteResponse {
            workspace_id: review_id.to_string(),
            removed,
        })
    }

    /// Acquires a shared lifecycle read lock verified against the current map entry via `Arc::ptr_eq`.
    pub(crate) async fn acquire_workspace_read(
        &self,
        workspace_id: &str,
    ) -> Result<(Arc<WorkspaceEntry>, OwnedRwLockReadGuard<()>), LspServiceError> {
        loop {
            let entry = self.get_or_reload_workspace(workspace_id).await?;
            let guard = Arc::clone(&entry.lifecycle).read_owned().await;
            let still_current = self
                .workspaces
                .read()
                .await
                .get(workspace_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &entry));
            if still_current {
                entry.touch();
                return Ok((entry, guard));
            }
        }
    }

    /// Looks up an active workspace in memory or reloads an existing on-disk workspace.
    async fn get_or_reload_workspace(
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
        let probe = tokio::task::spawn_blocking({
            let ws_dir = ws_dir.clone();
            move || {
                let valid =
                    ws_dir.join("repo").is_dir() && ws_dir.join(MANAGED_FILES_NAME).is_file();
                if !valid {
                    return None;
                }
                Some(probe_compile_db_dir(&ws_dir))
            }
        })
        .await
        .map_err(|err| LspServiceError::Internal(format!("workspace probe failed: {err}")))?;

        let Some(db_dir) = probe else {
            return Err(LspServiceError::NotFound(format!(
                "workspace {workspace_id} not found"
            )));
        };

        let entry = self.get_or_insert_entry(workspace_id).await;
        if let Some(db_dir) = db_dir {
            *entry.compile_db_dir.write().await = Some(db_dir);
        }
        entry.touch();
        Ok(entry)
    }

    /// Returns an alive LSP session for `rel_path`, serializing cold startup per target key.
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
        let targets = tokio::task::spawn_blocking({
            let repo_dir = entry.repo_dir.clone();
            let clean_rel = clean_rel.clone();
            let compile_db_dir = compile_db_dir.clone();
            move || {
                detect_lsp_targets(
                    &repo_dir,
                    std::slice::from_ref(&clean_rel),
                    &[],
                    compile_db_dir.as_deref(),
                )
            }
        })
        .await
        .map_err(|err| LspServiceError::Internal(format!("target discovery failed: {err}")))?;
        let Some(key) = targets.into_iter().find(|t| t.language == language) else {
            return Err(LspServiceError::Unavailable(format!(
                "no {} project root found for {clean_rel}",
                language.server_name()
            )));
        };

        let start_lock = entry.session_start_lock(&key).await;
        let _start_guard = start_lock.lock().await;

        let dead = {
            let mut sessions = entry.lsp_sessions.lock().await;
            match sessions.get(&key) {
                Some(session) if session.is_alive() => {
                    session.touch();
                    return Ok(Arc::clone(session));
                }
                Some(_) => sessions.remove(&key),
                None => None,
            }
        };
        if let Some(dead) = dead {
            dead.shutdown().await;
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
        entry
            .lsp_sessions
            .lock()
            .await
            .insert(key, Arc::clone(&session));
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
            for session in entry.drain_sessions().await {
                session.shutdown().await;
            }
        }
    }

    async fn reconcile_lsp_sessions(
        &self,
        input: ReconcileInput<'_>,
        warnings: &mut Vec<String>,
    ) -> Vec<LspServerStatus> {
        let mut to_restart = Vec::new();
        let existing_keys: Vec<LspTargetKey> = input
            .entry
            .lsp_sessions
            .lock()
            .await
            .keys()
            .cloned()
            .collect();

        for key in existing_keys {
            let manifest_changed = input
                .synced
                .created_paths
                .iter()
                .chain(input.synced.modified_paths.iter())
                .chain(input.synced.deleted_paths.iter())
                .any(|p| key.language.is_manifest_path(p));
            let c_db_changed = key.language == LspLanguage::C && input.compile_db_changed;
            let alive = input
                .entry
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
            if let Some(session) = input.entry.lsp_sessions.lock().await.remove(&key) {
                session.shutdown().await;
            }
        }

        let warm_sessions: Vec<Arc<LspSession>> = input
            .entry
            .lsp_sessions
            .lock()
            .await
            .values()
            .cloned()
            .collect();
        for session in warm_sessions {
            session
                .sync_changes(
                    &input.synced.created_paths,
                    &input.synced.modified_paths,
                    &input.synced.deleted_paths,
                )
                .await;
        }

        let mut active_lsps = Vec::new();
        for key in input.targets {
            let existing = input.entry.lsp_sessions.lock().await.get(key).cloned();
            if let Some(session) = existing {
                active_lsps.push(session.status().await);
                continue;
            }
            match LspSession::start(
                key.clone(),
                &self.cfg,
                &input.entry.ws_dir,
                &input.entry.repo_dir,
                input.compile_db_dir,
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
                        input
                            .entry
                            .lsp_sessions
                            .lock()
                            .await
                            .insert(key.clone(), session);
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

    async fn acquire_workspace_write(
        &self,
        review_id: &str,
    ) -> (Arc<WorkspaceEntry>, OwnedRwLockWriteGuard<()>) {
        loop {
            let candidate = self.get_or_insert_entry(review_id).await;
            let guard = Arc::clone(&candidate.lifecycle).write_owned().await;
            let still_current = self
                .workspaces
                .read()
                .await
                .get(review_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &candidate));
            if still_current {
                return (candidate, guard);
            }
        }
    }

    async fn detach_workspace(&self, entry: &Arc<WorkspaceEntry>) -> DetachedWorkspace {
        let sessions = entry.drain_sessions().await;
        let ws_dir = entry.ws_dir.clone();
        let trash_dir = next_trash_path(&self.cfg.workspaces_dir(), &entry.review_id);
        let move_res = tokio::task::spawn_blocking({
            let ws_dir = ws_dir.clone();
            move || {
                if !ws_dir.exists() {
                    return TrashMoveResult::Missing;
                }
                if fs::rename(&ws_dir, &trash_dir).is_ok() {
                    TrashMoveResult::Moved(trash_dir)
                } else {
                    TrashMoveResult::RenameFailed
                }
            }
        })
        .await
        .unwrap_or(TrashMoveResult::RenameFailed);

        let detached = match move_res {
            TrashMoveResult::Missing => DetachedWorkspace {
                sessions,
                trash_path: None,
                removed_on_disk: false,
            },
            TrashMoveResult::Moved(trash_dir) => DetachedWorkspace {
                sessions,
                trash_path: Some(trash_dir),
                removed_on_disk: true,
            },
            TrashMoveResult::RenameFailed => {
                for session in sessions {
                    session.shutdown().await;
                }
                let removed = tokio::task::spawn_blocking(move || {
                    remove_read_only_tree(&ws_dir);
                    !ws_dir.exists()
                })
                .await
                .unwrap_or(false);
                DetachedWorkspace {
                    sessions: Vec::new(),
                    trash_path: None,
                    removed_on_disk: removed,
                }
            }
        };

        let mut map = self.workspaces.write().await;
        if map
            .get(&entry.review_id)
            .is_some_and(|cur| Arc::ptr_eq(cur, entry))
        {
            map.remove(&entry.review_id);
        }
        detached
    }

    async fn get_or_insert_entry(&self, review_id: &str) -> Arc<WorkspaceEntry> {
        let mut map = self.workspaces.write().await;
        map.entry(review_id.to_string())
            .or_insert_with(|| {
                let ws_dir = self.cfg.workspaces_dir().join(review_id);
                Arc::new(WorkspaceEntry::new(
                    review_id.to_string(),
                    ws_dir,
                    Utc::now().timestamp(),
                    None,
                ))
            })
            .clone()
    }

    async fn evict_if_needed(&self, protected_id: &str) {
        let mut skipped = HashSet::new();
        loop {
            let disk_pct = self.cache_disk_usage_pct().await;
            let (candidates, projected_total) = {
                let map = self.workspaces.read().await;
                let projected = map.len() + usize::from(!map.contains_key(protected_id));
                let list: Vec<EvictionCandidate> = map
                    .values()
                    .filter(|e| !skipped.contains(&e.review_id))
                    .map(|e| EvictionCandidate {
                        review_id: e.review_id.clone(),
                        last_used_epoch_secs: e.last_used_epoch_secs(),
                    })
                    .collect();
                (list, projected)
            };
            let Some(victim_id) = select_next_eviction_target(
                &candidates,
                protected_id,
                projected_total,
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
            let Ok(write_guard) = Arc::clone(&entry.lifecycle).try_write_owned() else {
                skipped.insert(victim_id);
                continue;
            };
            let still_current = self
                .workspaces
                .read()
                .await
                .get(&victim_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &entry));
            if !still_current {
                continue;
            }
            let detached = self.detach_workspace(&entry).await;
            drop(write_guard);
            finish_detached(detached).await;
        }
    }
}

async fn finish_detached(detached: DetachedWorkspace) {
    for session in detached.sessions {
        session.shutdown().await;
    }
    if let Some(trash_dir) = detached.trash_path {
        let _ = tokio::task::spawn_blocking(move || remove_read_only_tree(&trash_dir)).await;
    }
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn load_existing_workspaces_populates_compile_db_and_cleans_trash_in_background() {
        let tmp = TempDir::new().unwrap();
        let ws_dir = tmp.path().join("workspaces/rev_c");
        fs::create_dir_all(ws_dir.join("repo")).unwrap();
        fs::create_dir_all(ws_dir.join("meta")).unwrap();
        fs::write(ws_dir.join("repo/a.c"), "int main(void) { return 0; }\n").unwrap();
        fs::write(ws_dir.join("managed_files.json"), "[\"a.c\"]").unwrap();
        fs::write(ws_dir.join("meta/compile_commands.json"), "[]").unwrap();

        let trash_dir = tmp.path().join("workspaces/.trash-stale");
        fs::create_dir_all(&trash_dir).unwrap();
        fs::write(trash_dir.join("leftover"), "x").unwrap();

        let cfg = LspConfig::from_lookup(|k| match k {
            "KRAKOZHIA_LSP_CACHE_DIR" => Some(tmp.path().to_string_lossy().into_owned()),
            _ => None,
        })
        .unwrap();
        let manager = WorkspaceManager::new(
            ArtifactStore::in_memory(),
            cfg,
            Arc::new(MetricsRegistry::new()),
        );
        manager.load_existing_workspaces().await;

        let entry = manager
            .workspaces
            .read()
            .await
            .get("rev_c")
            .cloned()
            .unwrap();
        assert_eq!(
            *entry.compile_db_dir.read().await,
            Some(ws_dir.join("meta"))
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while trash_dir.exists() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!trash_dir.exists());
    }

    async fn put_readme_snapshot(store: &ArtifactStore, review_id: &str) -> String {
        let key = ArtifactKey::revision_snapshot_attempt(review_id, 1, "a1").unwrap();
        let snap = krakozhia_artifacts::RepoSnapshotInput {
            repo_files: vec![krakozhia_artifacts::SnapshotFileEntry {
                rel_path: "README.md".to_string(),
                content: format!("# {review_id}\n").into_bytes(),
            }],
            ..Default::default()
        };
        store
            .put_bytes_create(
                &key,
                krakozhia_artifacts::pack_repo_snapshot_tar_zst(&snap).unwrap(),
            )
            .await
            .unwrap();
        key.to_string()
    }

    #[tokio::test]
    async fn concurrent_prepare_enforces_max_workspaces_eviction() {
        let tmp = TempDir::new().unwrap();
        let cfg = LspConfig::from_lookup(|k| match k {
            "KRAKOZHIA_LSP_CACHE_DIR" => Some(tmp.path().to_string_lossy().into_owned()),
            "KRAKOZHIA_LSP_MAX_WORKSPACES" => Some("2".to_string()),
            "KRAKOZHIA_LSP_LRU_HIGH_WATER_PCT" => Some("99".to_string()),
            _ => None,
        })
        .unwrap();
        let store = ArtifactStore::in_memory();
        let manager = WorkspaceManager::new(store.clone(), cfg, Arc::new(MetricsRegistry::new()));

        let k1 = put_readme_snapshot(&store, "rev_1").await;
        let k2 = put_readme_snapshot(&store, "rev_2").await;
        let k3 = put_readme_snapshot(&store, "rev_3").await;
        let k4 = put_readme_snapshot(&store, "rev_4").await;

        let req = |id: &str, key: String| LspWorkspacePrepareRequest {
            review_id: id.to_string(),
            revision: 1,
            snapshot_key: key,
            changed_files: vec!["README.md".to_string()],
            languages: Vec::new(),
        };
        manager.prepare(req("rev_1", k1)).await.unwrap();
        manager.prepare(req("rev_2", k2)).await.unwrap();
        {
            let map = manager.workspaces.read().await;
            map["rev_1"]
                .last_used_epoch_secs
                .store(100, Ordering::Release);
            map["rev_2"]
                .last_used_epoch_secs
                .store(200, Ordering::Release);
        }

        let (r3, r4) = tokio::join!(
            manager.prepare(req("rev_3", k3)),
            manager.prepare(req("rev_4", k4))
        );
        r3.unwrap();
        r4.unwrap();

        assert_eq!(manager.runtime_counts().await.active_workspaces, 2);
        let ws_root = tmp.path().join("workspaces");
        assert!(!ws_root.join("rev_1").exists());
        assert!(!ws_root.join("rev_2").exists());
        assert!(ws_root.join("rev_3").is_dir());
        assert!(ws_root.join("rev_4").is_dir());
    }

    #[tokio::test]
    async fn delete_handles_missing_directory_and_rename_failure_fallback() {
        let tmp = TempDir::new().unwrap();
        let cfg = LspConfig::from_lookup(|k| match k {
            "KRAKOZHIA_LSP_CACHE_DIR" => Some(tmp.path().to_string_lossy().into_owned()),
            _ => None,
        })
        .unwrap();
        let store = ArtifactStore::in_memory();
        let manager = WorkspaceManager::new(store.clone(), cfg, Arc::new(MetricsRegistry::new()));

        let k_missing = put_readme_snapshot(&store, "rev_missing").await;
        manager
            .prepare(LspWorkspacePrepareRequest {
                review_id: "rev_missing".to_string(),
                revision: 1,
                snapshot_key: k_missing,
                changed_files: vec!["README.md".to_string()],
                languages: Vec::new(),
            })
            .await
            .unwrap();
        fs::remove_dir_all(tmp.path().join("workspaces/rev_missing")).unwrap();
        let missing_resp = manager.delete("rev_missing").await.unwrap();
        assert!(!missing_resp.removed);
        assert!(!manager.workspaces.read().await.contains_key("rev_missing"));

        #[cfg(unix)]
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;

            let k_locked = put_readme_snapshot(&store, "rev_locked").await;
            manager
                .prepare(LspWorkspacePrepareRequest {
                    review_id: "rev_locked".to_string(),
                    revision: 1,
                    snapshot_key: k_locked,
                    changed_files: vec!["README.md".to_string()],
                    languages: Vec::new(),
                })
                .await
                .unwrap();
            let workspaces_dir = tmp.path().join("workspaces");
            let locked_ws = workspaces_dir.join("rev_locked");
            fs::set_permissions(&workspaces_dir, fs::Permissions::from_mode(0o500)).unwrap();
            let locked_resp = manager.delete("rev_locked").await.unwrap();
            fs::set_permissions(&workspaces_dir, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(!locked_resp.removed);
            assert!(!locked_ws.join("repo").exists());
            assert!(!manager.workspaces.read().await.contains_key("rev_locked"));
        }
    }
}
