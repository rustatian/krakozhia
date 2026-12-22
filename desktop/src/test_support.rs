use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{Notify, watch};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::codec::CompressionEncoding;
use tonic::codegen::BoxStream;
use tonic::{Request, Response, Status};

use crate::pb::git_hub_service_server::{GitHubService, GitHubServiceServer};
use crate::pb::knowledge_service_server::{KnowledgeService, KnowledgeServiceServer};
use crate::pb::ops_service_server::{OpsService, OpsServiceServer};
use crate::pb::workspace_service_server::{WorkspaceService, WorkspaceServiceServer};
use crate::pb::{
    GetGitHubItemRequest, GetGitHubItemResponse, GetMetaRequest, GetMetaResponse, GitHubCheckRun,
    GitHubComment, GitHubEvent, GitHubEventKind, GitHubItem, GitHubRepo, Learning,
    LearningCategory, LearningStatus, ListGitHubItemsRequest, ListGitHubItemsResponse,
    ListGitHubReposRequest, ListGitHubReposResponse, RecordKind, SearchHit, SearchRequest,
    SearchResponse, StoreStats, SyncGitHubRequest, SyncGitHubResponse, UpdateLearningStatusRequest,
    UpdateLearningStatusResponse, WatchGitHubEventsRequest, WatchGitHubEventsResponse,
    WatchJobsRequest, WatchJobsResponse, WatchWorkspaceRequest, WatchWorkspaceResponse,
    WorkspaceActivityItem, WorkspaceActivityKind, WorkspaceDelta, WorkspaceHealth,
    WorkspaceJobsSnapshot, WorkspaceProjectSummary, WorkspaceSnapshot, watch_workspace_response,
};

pub(crate) const TEST_BEARER_TOKEN: &str = "krakozhia-test-bearer-token";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedSearch {
    pub query: String,
    pub kind: i32,
    pub limit: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedLearningUpdate {
    pub id: String,
    pub status: LearningStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedGitHubItemsRequest {
    pub owner: String,
    pub repo_full_name: String,
    pub project: String,
    pub kind: String,
    pub state: String,
    pub query: String,
    pub limit: i32,
    pub cursor: String,
}

pub(crate) enum MockGetMetaMode {
    Normal(Option<StoreStats>),
    FailFirstNThenOk {
        remaining_failures: AtomicU32,
        stats: Option<StoreStats>,
    },
    HoldUntilNotified {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        stats: Option<StoreStats>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MockWatchJobsMode {
    Steady,
    ImmediateCloseTwiceThenItem,
    HealthyResetSequence { hold: std::time::Duration },
}

#[derive(Default)]
pub(crate) struct MockSearchMode {
    pub server_tag: String,
    pub hold_until_drop: Option<Arc<AtomicBool>>,
    pub entered_tx: Option<async_channel::Sender<()>>,
}

pub(crate) struct MockServerConfig {
    pub version: String,
    pub get_meta: MockGetMetaMode,
    pub watch_jobs: MockWatchJobsMode,
    pub search: MockSearchMode,
    pub workspace_snapshot: Option<WorkspaceSnapshot>,
    pub github_repos: Vec<GitHubRepo>,
    pub github_items: Vec<GitHubItem>,
    pub github_comments: Vec<GitHubComment>,
    pub github_check_runs: Vec<GitHubCheckRun>,
}

impl Default for MockServerConfig {
    fn default() -> Self {
        Self {
            version: "0.9.0-test".to_string(),
            get_meta: MockGetMetaMode::Normal(Some(default_store_stats())),
            watch_jobs: MockWatchJobsMode::Steady,
            search: MockSearchMode::default(),
            workspace_snapshot: None,
            github_repos: Vec::new(),
            github_items: Vec::new(),
            github_comments: Vec::new(),
            github_check_runs: Vec::new(),
        }
    }
}

pub(crate) fn default_store_stats() -> StoreStats {
    StoreStats {
        documents: 14,
        chunks: 92,
        notes: 7,
        benchmarks: 4,
        github_repos: 2,
        github_items: 11,
        learnings: 25,
        candidate_learnings: 3,
        resources: 9,
        reviews: 3,
        jobs_by_status: HashMap::new(),
        ..Default::default()
    }
}

struct GitHubSubscriber {
    item_id: String,
    tx: tokio::sync::mpsc::UnboundedSender<Result<WatchGitHubEventsResponse, Status>>,
}

struct MockState {
    config: MockServerConfig,
    searches: Mutex<Vec<RecordedSearch>>,
    learning_updates: Mutex<Vec<RecordedLearningUpdate>>,
    github_items: Mutex<Vec<GitHubItem>>,
    github_comments: Mutex<Vec<GitHubComment>>,
    github_check_runs: Mutex<Vec<GitHubCheckRun>>,
    github_item_requests: Mutex<Vec<RecordedGitHubItemsRequest>>,
    github_watch_requests: Mutex<Vec<WatchGitHubEventsRequest>>,
    workspace_subscribers:
        Mutex<Vec<tokio::sync::mpsc::UnboundedSender<Result<WatchWorkspaceResponse, Status>>>>,
    github_subscribers: Mutex<Vec<GitHubSubscriber>>,
    watch_attempt: AtomicU32,
    shutdown: watch::Receiver<bool>,
}

fn require_bearer<T>(req: &Request<T>) -> Result<(), Status> {
    let expected = format!("Bearer {TEST_BEARER_TOKEN}");
    match req
        .metadata()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
    {
        Some(actual) if actual == expected => Ok(()),
        _ => Err(Status::unauthenticated("missing or invalid bearer token")),
    }
}

fn meta_response(version: &str, stats: Option<StoreStats>) -> GetMetaResponse {
    GetMetaResponse {
        version: version.to_string(),
        public_url: "https://kb.lab.rustatian.me".to_string(),
        temporal_ui_url: "https://temporal.lab.rustatian.me".to_string(),
        inference_enabled: true,
        github_sync_enabled: true,
        temporal_enabled: true,
        database_status: "ok".to_string(),
        inference_status: "ok".to_string(),
        stats,
        ..Default::default()
    }
}

struct MockOpsService {
    state: Arc<MockState>,
}

#[tonic::async_trait]
impl OpsService for MockOpsService {
    async fn get_meta(
        &self,
        request: Request<GetMetaRequest>,
    ) -> Result<Response<GetMetaResponse>, Status> {
        require_bearer(&request)?;
        match &self.state.config.get_meta {
            MockGetMetaMode::Normal(stats) => Ok(Response::new(meta_response(
                &self.state.config.version,
                stats.clone(),
            ))),
            MockGetMetaMode::FailFirstNThenOk {
                remaining_failures,
                stats,
            } => {
                let prev = remaining_failures
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                    .unwrap_or(0);
                if prev > 0 {
                    return Err(Status::unavailable("transient metadata failure"));
                }
                Ok(Response::new(meta_response(
                    &self.state.config.version,
                    stats.clone(),
                )))
            }
            MockGetMetaMode::HoldUntilNotified {
                entered,
                release,
                stats,
            } => {
                entered.notify_waiters();
                release.notified().await;
                Ok(Response::new(meta_response(
                    &self.state.config.version,
                    stats.clone(),
                )))
            }
        }
    }

    async fn watch_jobs(
        &self,
        request: Request<WatchJobsRequest>,
    ) -> Result<Response<BoxStream<WatchJobsResponse>>, Status> {
        require_bearer(&request)?;
        let attempt = self.state.watch_attempt.fetch_add(1, Ordering::SeqCst);
        let mode = self.state.config.watch_jobs;
        let mut shutdown = self.state.shutdown.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(4);

        tokio::spawn(async move {
            match mode {
                MockWatchJobsMode::Steady => {
                    let mut counts = HashMap::new();
                    counts.insert("done".to_string(), 3);
                    let _ = tx
                        .send(Ok(WatchJobsResponse {
                            jobs: Vec::new(),
                            counts_by_status: counts,
                            sampled_at: None,
                        }))
                        .await;
                    tokio::select! {
                        _ = tx.closed() => {}
                        _ = shutdown.wait_for(|&stopped| stopped) => {}
                    }
                }
                MockWatchJobsMode::ImmediateCloseTwiceThenItem => {
                    if attempt == 0 {
                        // Drop sender right away (EOF without delivering any frame).
                    } else if attempt == 1 {
                        let _ = tx
                            .send(Err(Status::unavailable("early error without frame")))
                            .await;
                    } else {
                        let mut counts = HashMap::new();
                        counts.insert("done".to_string(), 7);
                        let _ = tx
                            .send(Ok(WatchJobsResponse {
                                jobs: Vec::new(),
                                counts_by_status: counts,
                                sampled_at: None,
                            }))
                            .await;
                        tokio::select! {
                            _ = tx.closed() => {}
                            _ = shutdown.wait_for(|&stopped| stopped) => {}
                        }
                    }
                }
                MockWatchJobsMode::HealthyResetSequence { hold } => {
                    if attempt == 0 {
                        // Drop immediately before delivering any item -> attempt 1.
                    } else if attempt == 1 {
                        let mut counts = HashMap::new();
                        counts.insert("done".to_string(), 1);
                        let _ = tx
                            .send(Ok(WatchJobsResponse {
                                jobs: Vec::new(),
                                counts_by_status: counts,
                                sampled_at: None,
                            }))
                            .await;
                        // Immediate drop after item (uptime < healthy_reset_after) -> attempt 2.
                    } else if attempt == 2 {
                        let mut counts = HashMap::new();
                        counts.insert("done".to_string(), 2);
                        let _ = tx
                            .send(Ok(WatchJobsResponse {
                                jobs: Vec::new(),
                                counts_by_status: counts,
                                sampled_at: None,
                            }))
                            .await;
                        tokio::time::sleep(hold).await;
                        // Drop after >= healthy_reset_after -> resets backoff to attempt 1.
                    } else {
                        let mut counts = HashMap::new();
                        counts.insert("done".to_string(), 3);
                        let _ = tx
                            .send(Ok(WatchJobsResponse {
                                jobs: Vec::new(),
                                counts_by_status: counts,
                                sampled_at: None,
                            }))
                            .await;
                        tokio::select! {
                            _ = tx.closed() => {}
                            _ = shutdown.wait_for(|&stopped| stopped) => {}
                        }
                    }
                }
            }
        });

        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }
}

struct MockKnowledgeService {
    state: Arc<MockState>,
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn build_hit(
    kind: &str,
    id: &str,
    doc_id: &str,
    project: &str,
    title: &str,
    url: &str,
) -> SearchHit {
    SearchHit {
        kind: kind.to_string(),
        id: id.to_string(),
        document_id: doc_id.to_string(),
        project: project.to_string(),
        r#type: "spec".to_string(),
        state: String::new(),
        title: title.to_string(),
        heading_path: "Overview".to_string(),
        description: "Mock search hit".to_string(),
        snippet: format!("Snippet for {title}"),
        url: url.to_string(),
        superseded_by: String::new(),
        related: Vec::new(),
        updated_at: None,
        distance: Some(0.12),
        text_score: Some(0.95),
        rerank_score: Some(0.98),
        score: 0.98,
    }
}

#[tonic::async_trait]
impl KnowledgeService for MockKnowledgeService {
    async fn search(
        &self,
        request: Request<SearchRequest>,
    ) -> Result<Response<SearchResponse>, Status> {
        require_bearer(&request)?;
        if let Some(flag) = &self.state.config.search.hold_until_drop {
            let _guard = DropFlag(Arc::clone(flag));
            if let Some(entered_tx) = &self.state.config.search.entered_tx {
                let _ = entered_tx.try_send(());
            }
            std::future::pending::<()>().await;
        }

        let req = request.into_inner();
        self.state
            .searches
            .lock()
            .expect("lock mock searches")
            .push(RecordedSearch {
                query: req.query.clone(),
                kind: req.kind,
                limit: req.limit,
            });

        let tag = &self.state.config.search.server_tag;
        let hits = if req.query.contains("github") {
            vec![build_hit(
                "github",
                "rustatian/krakozhia#pr:115",
                "",
                "rustatian/krakozhia",
                &format!("{tag}PR 115"),
                "https://github.com/rustatian/krakozhia/pull/115",
            )]
        } else if req.kind == RecordKind::Doc as i32 {
            vec![
                build_hit(
                    "doc",
                    &format!("{tag}krakozhia/doc-only-1#0"),
                    &format!("{tag}krakozhia/doc-only-1"),
                    "krakozhia",
                    &format!("{tag}Doc Filter Hit 1"),
                    "",
                ),
                build_hit(
                    "doc",
                    &format!("{tag}krakozhia/doc-only-2#0"),
                    &format!("{tag}krakozhia/doc-only-2"),
                    "krakozhia",
                    &format!("{tag}Doc Filter Hit 2"),
                    "",
                ),
            ]
        } else {
            vec![
                build_hit(
                    "doc",
                    &format!("{tag}krakozhia/gpui-grpc-rewrite-plan#0"),
                    &format!("{tag}krakozhia/gpui-grpc-rewrite-plan"),
                    "krakozhia",
                    &format!("{tag}GPUI Desktop Client Plan ({})", req.query),
                    "",
                ),
                build_hit(
                    "note",
                    &format!("{tag}overview-note"),
                    "",
                    "krakozhia",
                    &format!("{tag}Overview Note"),
                    "",
                ),
            ]
        };

        Ok(Response::new(SearchResponse {
            hits,
            embed_ms: 8.5,
            query_ms: 4.2,
            rerank_ms: 11.1,
            degraded: false,
        }))
    }

    async fn sync_git_hub(
        &self,
        request: Request<SyncGitHubRequest>,
    ) -> Result<Response<SyncGitHubResponse>, Status> {
        require_bearer(&request)?;
        Ok(Response::new(SyncGitHubResponse {
            owners: 1,
            repos_scanned: self.state.config.github_repos.len() as i32,
            items_upserted: 0,
            items_changed: 0,
            errors: Vec::new(),
        }))
    }

    async fn update_learning_status(
        &self,
        request: Request<UpdateLearningStatusRequest>,
    ) -> Result<Response<UpdateLearningStatusResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let status = LearningStatus::try_from(req.status).unwrap_or(LearningStatus::Unspecified);
        self.state
            .learning_updates
            .lock()
            .expect("lock mock learning updates")
            .push(RecordedLearningUpdate {
                id: req.id.clone(),
                status,
            });
        let base = self
            .state
            .config
            .workspace_snapshot
            .as_ref()
            .and_then(|snap| snap.candidate_learnings.iter().find(|l| l.id == req.id))
            .cloned()
            .unwrap_or_else(|| Learning {
                id: req.id.clone(),
                project: "krakozhia".to_string(),
                languages: vec!["rust".to_string()],
                category: LearningCategory::Engineering as i32,
                title: format!("Learning {}", req.id),
                content: "Keep APIs direct.".to_string(),
                ..Default::default()
            });
        let updated = Learning {
            status: req.status,
            ..base
        };
        Ok(Response::new(UpdateLearningStatusResponse {
            learning: Some(updated),
        }))
    }
}

fn default_workspace_snapshot(config: &MockServerConfig) -> WorkspaceSnapshot {
    if let Some(custom) = &config.workspace_snapshot {
        return custom.clone();
    }
    let stats = match &config.get_meta {
        MockGetMetaMode::Normal(s)
        | MockGetMetaMode::FailFirstNThenOk { stats: s, .. }
        | MockGetMetaMode::HoldUntilNotified { stats: s, .. } => s.clone(),
    };
    let mut job_counts = HashMap::new();
    job_counts.insert("done".to_string(), 3);
    WorkspaceSnapshot {
        seq: 1,
        health: Some(WorkspaceHealth {
            version: config.version.clone(),
            public_url: "https://kb.lab.rustatian.me".to_string(),
            temporal_ui_url: "https://temporal.lab.rustatian.me".to_string(),
            inference_enabled: true,
            github_sync_enabled: true,
            temporal_enabled: true,
            database_status: "ok".to_string(),
            inference_status: "ok".to_string(),
            active_review_agents: 1,
            online_tutorial_workers: 1,
            sampled_at: None,
            ..Default::default()
        }),
        stats,
        reviews: Vec::new(),
        candidate_learnings: Vec::new(),
        tutorials: Vec::new(),
        projects: vec![WorkspaceProjectSummary {
            project: "krakozhia".to_string(),
            documents: 14,
            notes: 7,
            active_learnings: 25,
            candidate_learnings: 3,
            open_reviews: 1,
            active_tutorials: 0,
            active_jobs: 0,
            failed_jobs: 0,
            benchmarks: 4,
            last_updated_at: None,
            ..Default::default()
        }],
        jobs: Some(WorkspaceJobsSnapshot {
            jobs: Vec::new(),
            counts_by_status: job_counts,
            sampled_at: None,
        }),
        recent_activity: vec![WorkspaceActivityItem {
            seq: 1,
            kind: WorkspaceActivityKind::Document as i32,
            action: "spec".to_string(),
            project: "krakozhia".to_string(),
            target_id: "krakozhia/gpui-grpc-rewrite-plan".to_string(),
            title: "GPUI Desktop Client Plan".to_string(),
            detail: "spec".to_string(),
            occurred_at: None,
        }],
    }
}

struct MockWorkspaceService {
    state: Arc<MockState>,
}

#[tonic::async_trait]
impl WorkspaceService for MockWorkspaceService {
    async fn watch_workspace(
        &self,
        request: Request<WatchWorkspaceRequest>,
    ) -> Result<Response<BoxStream<WatchWorkspaceResponse>>, Status> {
        require_bearer(&request)?;
        let snapshot = default_workspace_snapshot(&self.state.config);
        let (push_tx, mut push_rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = push_tx.send(Ok(WatchWorkspaceResponse {
            payload: Some(watch_workspace_response::Payload::Snapshot(snapshot)),
        }));
        self.state
            .workspace_subscribers
            .lock()
            .expect("lock mock workspace subscribers")
            .push(push_tx);

        let (stream_tx, stream_rx) = tokio::sync::mpsc::channel(32);
        let mut shutdown = self.state.shutdown.clone();
        tokio::spawn(async move {
            let is_stopped = |rx: &watch::Receiver<bool>| *rx.borrow();
            while !is_stopped(&shutdown) {
                tokio::select! {
                    msg = push_rx.recv() => {
                        let Some(frame) = msg else { break; };
                        if stream_tx.send(frame).await.is_err() {
                            break;
                        }
                    }
                    changed = shutdown.changed() => {
                        if changed.is_err() || is_stopped(&shutdown) {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(stream_rx),
        )))
    }
}

struct MockGitHubService {
    state: Arc<MockState>,
}

#[tonic::async_trait]
impl GitHubService for MockGitHubService {
    async fn list_git_hub_repos(
        &self,
        request: Request<ListGitHubReposRequest>,
    ) -> Result<Response<ListGitHubReposResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let query = req.query.trim().to_ascii_lowercase();
        let repos = self
            .state
            .config
            .github_repos
            .iter()
            .filter(|r| req.owner.is_empty() || r.owner == req.owner)
            .filter(|r| req.project.is_empty() || r.project == req.project)
            .filter(|r| req.include_archived || !r.is_archived)
            .filter(|r| query.is_empty() || r.full_name.to_ascii_lowercase().contains(&query))
            .cloned()
            .collect();
        Ok(Response::new(ListGitHubReposResponse { repos }))
    }

    async fn list_git_hub_items(
        &self,
        request: Request<ListGitHubItemsRequest>,
    ) -> Result<Response<ListGitHubItemsResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        self.state
            .github_item_requests
            .lock()
            .expect("lock mock github item requests")
            .push(RecordedGitHubItemsRequest {
                owner: req.owner.clone(),
                repo_full_name: req.repo_full_name.clone(),
                project: req.project.clone(),
                kind: req.kind.clone(),
                state: req.state.clone(),
                query: req.query.clone(),
                limit: req.limit,
                cursor: req.cursor.clone(),
            });
        let query = req.query.trim().to_ascii_lowercase();
        let mut items: Vec<GitHubItem> = self
            .state
            .github_items
            .lock()
            .expect("lock mock github items")
            .iter()
            .filter(|it| req.owner.is_empty() || it.owner == req.owner)
            .filter(|it| req.repo_full_name.is_empty() || it.repo_full_name == req.repo_full_name)
            .filter(|it| req.project.is_empty() || it.project == req.project)
            .filter(|it| req.kind.is_empty() || it.kind == req.kind)
            .filter(|it| {
                req.state.is_empty()
                    || req.state == "all"
                    || (req.state == "open" && (it.state == "open" || it.state == "draft"))
                    || it.state == req.state
            })
            .filter(|it| query.is_empty() || it.title.to_ascii_lowercase().contains(&query))
            .cloned()
            .collect();
        let mut next_cursor = String::new();
        if req.limit > 0 && items.len() > req.limit as usize {
            items.truncate(req.limit as usize);
            next_cursor = "page-2".to_string();
        }
        Ok(Response::new(ListGitHubItemsResponse {
            items,
            next_cursor,
        }))
    }

    async fn get_git_hub_item(
        &self,
        request: Request<GetGitHubItemRequest>,
    ) -> Result<Response<GetGitHubItemResponse>, Status> {
        require_bearer(&request)?;
        let id = request.into_inner().id;
        let Some(item) = self
            .state
            .github_items
            .lock()
            .expect("lock mock github items")
            .iter()
            .find(|it| it.id == id)
            .cloned()
        else {
            return Err(Status::not_found(format!("github item not found: {id}")));
        };
        let repo = self
            .state
            .config
            .github_repos
            .iter()
            .find(|r| r.full_name == item.repo_full_name)
            .cloned();
        let comments = self
            .state
            .github_comments
            .lock()
            .expect("lock mock github comments")
            .iter()
            .filter(|c| c.item_id == item.id)
            .cloned()
            .collect();
        let check_runs = self
            .state
            .github_check_runs
            .lock()
            .expect("lock mock github check runs")
            .iter()
            .filter(|c| {
                c.repo_full_name == item.repo_full_name
                    && !item.head_sha.is_empty()
                    && c.head_sha == item.head_sha
            })
            .cloned()
            .collect();
        Ok(Response::new(GetGitHubItemResponse {
            item: Some(item),
            repo,
            comments,
            check_runs,
        }))
    }

    async fn watch_git_hub_events(
        &self,
        request: Request<WatchGitHubEventsRequest>,
    ) -> Result<Response<BoxStream<WatchGitHubEventsResponse>>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let req_item_id = req.item_id.clone();
        self.state
            .github_watch_requests
            .lock()
            .expect("lock mock github watch requests")
            .push(req.clone());
        let (push_tx, mut push_rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = push_tx.send(Ok(WatchGitHubEventsResponse {
            event: Some(GitHubEvent {
                seq: 0,
                kind: GitHubEventKind::Connected as i32,
                owner: req.owner,
                repo_full_name: req.repo_full_name,
                item_id: req.item_id,
                ..Default::default()
            }),
        }));
        self.state
            .github_subscribers
            .lock()
            .expect("lock mock github subscribers")
            .push(GitHubSubscriber {
                item_id: req_item_id,
                tx: push_tx,
            });

        let (stream_tx, stream_rx) = tokio::sync::mpsc::channel(32);
        let mut shutdown = self.state.shutdown.clone();
        tokio::spawn(async move {
            let is_stopped = |rx: &watch::Receiver<bool>| *rx.borrow();
            while !is_stopped(&shutdown) {
                tokio::select! {
                    msg = push_rx.recv() => {
                        let Some(frame) = msg else { break; };
                        if stream_tx.send(frame).await.is_err() {
                            break;
                        }
                    }
                    _ = stream_tx.closed() => {
                        break;
                    }
                    changed = shutdown.changed() => {
                        if changed.is_err() || is_stopped(&shutdown) {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(stream_rx),
        )))
    }
}

pub(crate) struct MockGrpcServer {
    pub grpc_url: String,
    state: Arc<MockState>,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockGrpcServer {
    pub(crate) fn start_with(config: MockServerConfig) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let initial_github_items = config.github_items.clone();
        let initial_github_comments = config.github_comments.clone();
        let initial_github_check_runs = config.github_check_runs.clone();
        let state = Arc::new(MockState {
            config,
            searches: Mutex::new(Vec::new()),
            learning_updates: Mutex::new(Vec::new()),
            github_items: Mutex::new(initial_github_items),
            github_comments: Mutex::new(initial_github_comments),
            github_check_runs: Mutex::new(initial_github_check_runs),
            github_item_requests: Mutex::new(Vec::new()),
            github_watch_requests: Mutex::new(Vec::new()),
            workspace_subscribers: Mutex::new(Vec::new()),
            github_subscribers: Mutex::new(Vec::new()),
            watch_attempt: AtomicU32::new(0),
            shutdown: shutdown_rx.clone(),
        });
        let state_for_server = Arc::clone(&state);
        let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();

        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("build mock server runtime");
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind loopback port");
                let addr = listener.local_addr().expect("mock server local_addr");
                addr_tx.send(addr).expect("send mock server addr");

                let ops_svc = OpsServiceServer::new(MockOpsService {
                    state: Arc::clone(&state_for_server),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let kb_svc = KnowledgeServiceServer::new(MockKnowledgeService {
                    state: Arc::clone(&state_for_server),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let ws_svc = WorkspaceServiceServer::new(MockWorkspaceService {
                    state: Arc::clone(&state_for_server),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let gh_svc = GitHubServiceServer::new(MockGitHubService {
                    state: state_for_server,
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let mut server_shutdown = shutdown_rx;
                tonic::transport::Server::builder()
                    .add_service(ops_svc)
                    .add_service(kb_svc)
                    .add_service(ws_svc)
                    .add_service(gh_svc)
                    .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                        let _ = server_shutdown.wait_for(|&stopped| stopped).await;
                    })
                    .await
                    .expect("serve mock grpc");
            });
        });

        let addr = addr_rx.recv().expect("receive mock server address");
        Self {
            grpc_url: format!("http://{addr}"),
            state,
            shutdown_tx,
            thread: Some(thread),
        }
    }

    pub(crate) fn recorded_searches(&self) -> Vec<RecordedSearch> {
        self.state
            .searches
            .lock()
            .expect("lock mock searches")
            .clone()
    }

    pub(crate) fn recorded_learning_updates(&self) -> Vec<RecordedLearningUpdate> {
        self.state
            .learning_updates
            .lock()
            .expect("lock mock learning updates")
            .clone()
    }

    pub(crate) fn push_workspace_delta(&self, delta: WorkspaceDelta) {
        let mut subscribers = self
            .state
            .workspace_subscribers
            .lock()
            .expect("lock mock workspace subscribers");
        subscribers.retain(|tx| {
            tx.send(Ok(WatchWorkspaceResponse {
                payload: Some(watch_workspace_response::Payload::Delta(delta.clone())),
            }))
            .is_ok()
        });
    }

    #[allow(dead_code)]
    pub(crate) fn recorded_github_item_requests(&self) -> Vec<RecordedGitHubItemsRequest> {
        self.state
            .github_item_requests
            .lock()
            .expect("lock mock github item requests")
            .clone()
    }

    #[allow(dead_code)]
    pub(crate) fn set_github_items(&self, items: Vec<GitHubItem>) {
        *self
            .state
            .github_items
            .lock()
            .expect("lock mock github items") = items;
    }

    #[allow(dead_code)]
    pub(crate) fn set_github_comments(&self, comments: Vec<GitHubComment>) {
        *self
            .state
            .github_comments
            .lock()
            .expect("lock mock github comments") = comments;
    }

    #[allow(dead_code)]
    pub(crate) fn set_github_check_runs(&self, check_runs: Vec<GitHubCheckRun>) {
        *self
            .state
            .github_check_runs
            .lock()
            .expect("lock mock github check runs") = check_runs;
    }

    #[allow(dead_code)]
    pub(crate) fn recorded_github_watch_requests(&self) -> Vec<WatchGitHubEventsRequest> {
        self.state
            .github_watch_requests
            .lock()
            .expect("lock mock github watch requests")
            .clone()
    }

    #[allow(dead_code)]
    pub(crate) fn active_github_subscribers_for_item(&self, item_id: &str) -> usize {
        let mut subscribers = self
            .state
            .github_subscribers
            .lock()
            .expect("lock mock github subscribers");
        subscribers.retain(|sub| !sub.tx.is_closed());
        subscribers
            .iter()
            .filter(|sub| sub.item_id == item_id)
            .count()
    }

    #[allow(dead_code)]
    pub(crate) fn push_github_event(&self, event: GitHubEvent) {
        let mut subscribers = self
            .state
            .github_subscribers
            .lock()
            .expect("lock mock github subscribers");
        subscribers.retain(|sub| {
            sub.tx
                .send(Ok(WatchGitHubEventsResponse {
                    event: Some(event.clone()),
                }))
                .is_ok()
        });
    }
}

impl Drop for MockGrpcServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn draw_frames(cx: &mut gpui::VisualTestContext, count: usize) {
    for _ in 0..count {
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
    }
}

pub(crate) fn pump_until(
    cx: &gpui::VisualTestContext,
    description: &str,
    mut cond: impl FnMut() -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        cx.run_until_parked();
        if cond() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for: {description}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
