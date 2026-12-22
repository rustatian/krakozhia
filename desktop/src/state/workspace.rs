use gpui::{Context, Entity, Global, Task};

use crate::api::{
    ApiError, GrpcClient, ReviewSummary, ServerMeta, StoreSummary, StreamEvent,
    WorkspaceStreamItem, WorkspaceWatchSubscription,
};
use crate::pb::{self, WatchWorkspaceRequest, workspace_delta::Change as DeltaChange};

const MAX_RECENT_ACTIVITY: usize = 64;
const DEFAULT_WATCH_LIMIT: i32 = 50;
const DEFAULT_ACTIVITY_LIMIT: i32 = 30;

fn ts_seconds(ts: Option<prost_types::Timestamp>) -> Option<i64> {
    ts.map(|t| t.seconds)
}

fn proto_enum<E: TryFrom<i32> + Default>(raw: i32) -> E {
    E::try_from(raw).unwrap_or_default()
}

/// Live connection health of the `WorkspaceService.WatchWorkspace` stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum WorkspaceStreamStatus {
    #[default]
    Disconnected,
    Connecting,
    Live {
        last_seq: u64,
    },
    Reconnecting {
        attempt: u32,
        last_error: String,
    },
    Unavailable(String),
    Failed {
        message: String,
        unauthenticated: bool,
    },
}

impl WorkspaceStreamStatus {
    /// Returns true once `WatchWorkspace` is actively streaming frames.
    pub fn is_live(&self) -> bool {
        matches!(self, Self::Live { .. })
    }

    /// Returns a concise single-line label for chrome pills and tooltips.
    pub fn short_label(&self) -> String {
        match self {
            Self::Disconnected => "Offline".to_string(),
            Self::Connecting => "Connecting".to_string(),
            Self::Live { .. } => "Live".to_string(),
            Self::Reconnecting { attempt, .. } => format!("Reconnecting #{attempt}"),
            Self::Unavailable(_) => "Stream N/A".to_string(),
            Self::Failed { .. } => "Stream Error".to_string(),
        }
    }
}

/// Membership effect on `candidate_learnings` after applying one learning update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateChange {
    Added,
    Removed,
    Unchanged,
}

/// Server runtime health and worker presence streamed by `WatchWorkspace`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceHealthState {
    pub version: String,
    pub public_url: String,
    pub temporal_ui_url: String,
    pub inference_enabled: bool,
    pub github_sync_enabled: bool,
    pub github_webhook_enabled: bool,
    pub last_github_webhook_at: Option<i64>,
    pub temporal_enabled: bool,
    pub database_status: String,
    pub inference_status: String,
    pub active_review_agents: i32,
    pub online_tutorial_workers: i32,
    pub sampled_at: Option<i64>,
}

impl From<pb::WorkspaceHealth> for WorkspaceHealthState {
    fn from(h: pb::WorkspaceHealth) -> Self {
        Self {
            version: h.version,
            public_url: h.public_url,
            temporal_ui_url: h.temporal_ui_url,
            inference_enabled: h.inference_enabled,
            github_sync_enabled: h.github_sync_enabled,
            github_webhook_enabled: h.github_webhook_enabled,
            last_github_webhook_at: ts_seconds(h.last_github_webhook_at),
            temporal_enabled: h.temporal_enabled,
            database_status: h.database_status,
            inference_status: h.inference_status,
            active_review_agents: h.active_review_agents,
            online_tutorial_workers: h.online_tutorial_workers,
            sampled_at: ts_seconds(h.sampled_at),
        }
    }
}

/// Per-project knowledge and workflow rollup delivered by `WatchWorkspace`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceProjectItem {
    pub project: String,
    pub documents: i64,
    pub notes: i64,
    pub active_learnings: i64,
    pub candidate_learnings: i64,
    pub open_reviews: i64,
    pub active_tutorials: i64,
    pub open_prs: i64,
    pub open_issues: i64,
    pub active_jobs: i64,
    pub failed_jobs: i64,
    pub benchmarks: i64,
    pub last_updated_at: Option<i64>,
}

impl From<pb::WorkspaceProjectSummary> for WorkspaceProjectItem {
    fn from(p: pb::WorkspaceProjectSummary) -> Self {
        Self {
            project: p.project,
            documents: p.documents,
            notes: p.notes,
            active_learnings: p.active_learnings,
            candidate_learnings: p.candidate_learnings,
            open_reviews: p.open_reviews,
            active_tutorials: p.active_tutorials,
            open_prs: p.open_prs,
            open_issues: p.open_issues,
            active_jobs: p.active_jobs,
            failed_jobs: p.failed_jobs,
            benchmarks: p.benchmarks,
            last_updated_at: ts_seconds(p.last_updated_at),
        }
    }
}

/// Individual enrichment job entry included in `WorkspaceJobsState`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceJobItem {
    pub id: i64,
    pub job_type: String,
    pub target_kind: String,
    pub target_id: String,
    pub project: String,
    pub status: pb::JobStatus,
    pub attempts: i32,
    pub last_error: String,
    pub lease_owner: String,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl From<pb::EnrichmentJob> for WorkspaceJobItem {
    fn from(j: pb::EnrichmentJob) -> Self {
        Self {
            id: j.id,
            job_type: j.job_type,
            target_kind: j.target_kind,
            target_id: j.target_id,
            project: j.project,
            status: proto_enum(j.status),
            attempts: j.attempts,
            last_error: j.last_error,
            lease_owner: j.lease_owner,
            created_at: ts_seconds(j.created_at),
            updated_at: ts_seconds(j.updated_at),
        }
    }
}

/// Live enrichment queue snapshot projected from `WorkspaceJobsSnapshot`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceJobsState {
    pub jobs: Vec<WorkspaceJobItem>,
    pub pending: i64,
    pub running: i64,
    pub done: i64,
    pub failed: i64,
    pub sampled_at: Option<i64>,
}

impl From<pb::WorkspaceJobsSnapshot> for WorkspaceJobsState {
    fn from(snap: pb::WorkspaceJobsSnapshot) -> Self {
        let pending = *snap.counts_by_status.get("pending").unwrap_or(&0);
        let running = *snap.counts_by_status.get("running").unwrap_or(&0);
        let done = *snap.counts_by_status.get("done").unwrap_or(&0);
        let failed = *snap.counts_by_status.get("failed").unwrap_or(&0);
        Self {
            jobs: snap.jobs.into_iter().map(Into::into).collect(),
            pending,
            running,
            done,
            failed,
            sampled_at: ts_seconds(snap.sampled_at),
        }
    }
}

/// Projected learning record used in the Dashboard candidate triage queue.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceLearningItem {
    pub id: String,
    pub project: String,
    pub languages: Vec<String>,
    pub category: pb::LearningCategory,
    pub title: String,
    pub content: String,
    pub evidence: String,
    pub status: pb::LearningStatus,
    pub source_agent: String,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl From<pb::Learning> for WorkspaceLearningItem {
    fn from(l: pb::Learning) -> Self {
        Self {
            id: l.id,
            project: l.project,
            languages: l.languages,
            category: proto_enum(l.category),
            title: l.title,
            content: l.content,
            evidence: l.evidence,
            status: proto_enum(l.status),
            source_agent: l.source_agent,
            created_at: ts_seconds(l.created_at),
            updated_at: ts_seconds(l.updated_at),
        }
    }
}

/// Projected active tutorial summary held inside `WorkspaceState`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceTutorialItem {
    pub url: String,
    pub id: String,
    pub review_id: Option<String>,
    pub project: String,
    pub title: String,
    pub subtitle: String,
    pub language: String,
    pub status: pb::TutorialStatus,
    pub status_message: String,
    pub error_message: String,
    pub worker_id: String,
    pub step_count: i32,
    pub completed_step_count: i32,
    pub open_comment_count: i32,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub updated_at_nanos: i32,
}

impl WorkspaceTutorialItem {
    /// Returns true while the tutorial stays active (requested, generating, or ready).
    pub fn is_active(&self) -> bool {
        matches!(
            self.status,
            pb::TutorialStatus::Requested
                | pb::TutorialStatus::Generating
                | pb::TutorialStatus::Ready
        )
    }
}

impl From<pb::TutorialSummary> for WorkspaceTutorialItem {
    fn from(summary: pb::TutorialSummary) -> Self {
        let t = summary.tutorial.unwrap_or_default();
        let updated_at_nanos = t.updated_at.as_ref().map_or(0, |ts| ts.nanos);
        Self {
            url: summary.url,
            id: t.id,
            review_id: t.review_id,
            project: t.project,
            title: t.title,
            subtitle: t.subtitle,
            language: t.language,
            status: proto_enum(t.status),
            status_message: t.status_message,
            error_message: t.error_message,
            worker_id: t.worker_id,
            step_count: summary.step_count,
            completed_step_count: summary.completed_step_count,
            open_comment_count: summary.open_comment_count,
            created_at: ts_seconds(t.created_at),
            updated_at: ts_seconds(t.updated_at),
            updated_at_nanos,
        }
    }
}

/// Timeline event emitted by `WorkspaceSnapshot.recent_activity` or `activity_appended`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceActivityEntry {
    pub seq: u64,
    pub kind: pb::WorkspaceActivityKind,
    pub action: String,
    pub project: String,
    pub target_id: String,
    pub title: String,
    pub detail: String,
    pub occurred_at: Option<i64>,
}

impl From<pb::WorkspaceActivityItem> for WorkspaceActivityEntry {
    fn from(item: pb::WorkspaceActivityItem) -> Self {
        Self {
            seq: item.seq,
            kind: proto_enum(item.kind),
            action: item.action,
            project: item.project,
            target_id: item.target_id,
            title: item.title,
            detail: item.detail,
            occurred_at: ts_seconds(item.occurred_at),
        }
    }
}

/// Complete client-side projection of live `WorkspaceService.WatchWorkspace` state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceState {
    pub stream_status: WorkspaceStreamStatus,
    pub has_snapshot: bool,
    pub reviews_snapshot_capped: bool,
    pub tutorials_snapshot_capped: bool,
    pub last_seq: u64,
    pub health: Option<WorkspaceHealthState>,
    pub stats: Option<StoreSummary>,
    pub reviews: Vec<ReviewSummary>,
    pub candidate_learnings: Vec<WorkspaceLearningItem>,
    pub tutorials: Vec<WorkspaceTutorialItem>,
    pub projects: Vec<WorkspaceProjectItem>,
    pub jobs: WorkspaceJobsState,
    pub recent_activity: Vec<WorkspaceActivityEntry>,
}

/// Sort key matching backend `(updated_at, id)` ordering across reviews and tutorials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecordSortKey<'a> {
    pub updated_at: Option<i64>,
    pub updated_at_nanos: i32,
    pub id: &'a str,
}

fn cmp_updated_at_desc(a: RecordSortKey<'_>, b: RecordSortKey<'_>) -> std::cmp::Ordering {
    let ts_a = a
        .updated_at
        .map_or((i64::MIN, 0), |s| (s, a.updated_at_nanos));
    let ts_b = b
        .updated_at
        .map_or((i64::MIN, 0), |s| (s, b.updated_at_nanos));
    std::cmp::Reverse(ts_a).cmp(&std::cmp::Reverse(ts_b))
}

/// Orders reviews by `updated_at DESC, id ASC` (matching `internal/store/reviews.go`).
pub fn cmp_review_summary_desc(a: &ReviewSummary, b: &ReviewSummary) -> std::cmp::Ordering {
    let key_a = RecordSortKey {
        updated_at: a.review.updated_at,
        updated_at_nanos: a.review.updated_at_nanos,
        id: &a.review.id,
    };
    let key_b = RecordSortKey {
        updated_at: b.review.updated_at,
        updated_at_nanos: b.review.updated_at_nanos,
        id: &b.review.id,
    };
    cmp_updated_at_desc(key_a, key_b).then_with(|| key_a.id.cmp(key_b.id))
}

/// Orders tutorials by `updated_at DESC, id DESC` (matching `internal/store/tutorials.go`).
pub(crate) fn cmp_tutorial_sort_key_desc(
    a: RecordSortKey<'_>,
    b: RecordSortKey<'_>,
) -> std::cmp::Ordering {
    cmp_updated_at_desc(a, b).then_with(|| std::cmp::Reverse(a.id).cmp(&std::cmp::Reverse(b.id)))
}

fn sort_reviews(reviews: &mut [ReviewSummary]) {
    reviews.sort_by(cmp_review_summary_desc);
}

fn sort_learnings(learnings: &mut [WorkspaceLearningItem]) {
    learnings.sort_by(|a, b| {
        b.updated_at
            .unwrap_or(0)
            .cmp(&a.updated_at.unwrap_or(0))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn sort_tutorials(tutorials: &mut [WorkspaceTutorialItem]) {
    tutorials.sort_by(|a, b| {
        cmp_tutorial_sort_key_desc(
            RecordSortKey {
                updated_at: a.updated_at,
                updated_at_nanos: a.updated_at_nanos,
                id: &a.id,
            },
            RecordSortKey {
                updated_at: b.updated_at,
                updated_at_nanos: b.updated_at_nanos,
                id: &b.id,
            },
        )
    });
}

fn review_attention_tier(summary: &ReviewSummary) -> u8 {
    match summary.review.status {
        pb::ReviewStatus::ChangesRequested => 3,
        pb::ReviewStatus::Open
            if summary.open_comment_count > 0
                || summary
                    .audit_summary
                    .as_ref()
                    .is_some_and(|a| a.confirmed_count > a.fixed_count) =>
        {
            2
        }
        pb::ReviewStatus::Open | pb::ReviewStatus::Draft => 1,
        _ => 0,
    }
}

impl WorkspaceState {
    /// Atomically replaces workspace collections from an initial or resync `WorkspaceSnapshot`.
    pub fn apply_snapshot(&mut self, snap: pb::WorkspaceSnapshot) {
        self.has_snapshot = true;
        self.reviews_snapshot_capped = snap.reviews.len() >= DEFAULT_WATCH_LIMIT as usize;
        self.tutorials_snapshot_capped = snap.tutorials.len() >= DEFAULT_WATCH_LIMIT as usize;
        self.last_seq = snap.seq;
        self.stream_status = WorkspaceStreamStatus::Live { last_seq: snap.seq };
        self.health = snap.health.map(Into::into);
        self.stats = snap.stats.map(Into::into);

        self.reviews = snap
            .reviews
            .into_iter()
            .map(ReviewSummary::from)
            .filter(|r| r.review.status != pb::ReviewStatus::Archived)
            .collect();
        sort_reviews(&mut self.reviews);

        self.candidate_learnings = snap
            .candidate_learnings
            .into_iter()
            .map(WorkspaceLearningItem::from)
            .filter(|l| l.status == pb::LearningStatus::Candidate)
            .collect();
        sort_learnings(&mut self.candidate_learnings);

        self.tutorials = snap
            .tutorials
            .into_iter()
            .map(WorkspaceTutorialItem::from)
            .filter(WorkspaceTutorialItem::is_active)
            .collect();
        sort_tutorials(&mut self.tutorials);

        self.projects = snap.projects.into_iter().map(Into::into).collect();
        self.jobs = snap.jobs.map(Into::into).unwrap_or_default();
        self.recent_activity = snap
            .recent_activity
            .into_iter()
            .map(Into::into)
            .take(MAX_RECENT_ACTIVITY)
            .collect();
    }

    /// Applies one incremental `WorkspaceDelta`, keeping equal-sequence batch frames and ignoring strictly older frames.
    pub fn apply_delta(&mut self, delta: pb::WorkspaceDelta) {
        if delta.seq > 0 && delta.seq < self.last_seq {
            return;
        }
        self.last_seq = self.last_seq.max(delta.seq);
        if self.has_snapshot {
            self.stream_status = WorkspaceStreamStatus::Live {
                last_seq: self.last_seq,
            };
        }

        let Some(change) = delta.change else {
            return;
        };

        match change {
            DeltaChange::ReviewUpserted(pb_rev) => {
                let rev = ReviewSummary::from(pb_rev);
                self.reviews.retain(|r| r.review.id != rev.review.id);
                if rev.review.status != pb::ReviewStatus::Archived {
                    self.reviews.push(rev);
                    sort_reviews(&mut self.reviews);
                }
            }
            DeltaChange::ReviewRemovedId(id) => {
                self.reviews.retain(|r| r.review.id != id);
            }
            DeltaChange::LearningUpserted(pb_learning) => {
                self.upsert_learning(pb_learning);
            }
            DeltaChange::LearningRemovedId(id) => {
                self.candidate_learnings.retain(|l| l.id != id);
            }
            DeltaChange::TutorialUpserted(pb_tut) => {
                let tut = WorkspaceTutorialItem::from(pb_tut);
                self.tutorials.retain(|t| t.id != tut.id);
                if tut.is_active() {
                    self.tutorials.push(tut);
                    sort_tutorials(&mut self.tutorials);
                }
            }
            DeltaChange::TutorialRemovedId(id) => {
                self.tutorials.retain(|t| t.id != id);
            }
            DeltaChange::JobsUpdated(jobs) => {
                self.jobs = jobs.into();
            }
            DeltaChange::ProjectsUpdated(updated) => {
                self.projects = updated.projects.into_iter().map(Into::into).collect();
            }
            DeltaChange::StatsUpdated(stats) => {
                self.stats = Some(stats.into());
            }
            DeltaChange::HealthUpdated(health) => {
                self.health = Some(health.into());
            }
            DeltaChange::ActivityAppended(item) => {
                // Startup-seeded historical items carry seq == 0 and must not dedup each other.
                if item.seq > 0
                    && self
                        .recent_activity
                        .iter()
                        .any(|existing| existing.seq == item.seq)
                {
                    return;
                }
                self.recent_activity.insert(0, item.into());
                self.recent_activity.truncate(MAX_RECENT_ACTIVITY);
            }
        }
    }

    /// Updates or evicts a candidate learning directly after a mutation RPC succeeds.
    pub fn upsert_learning(&mut self, pb_learning: pb::Learning) -> CandidateChange {
        let item = WorkspaceLearningItem::from(pb_learning);
        let before_len = self.candidate_learnings.len();
        self.candidate_learnings.retain(|l| l.id != item.id);
        let was_present = self.candidate_learnings.len() < before_len;
        if item.status == pb::LearningStatus::Candidate {
            self.candidate_learnings.push(item);
            sort_learnings(&mut self.candidate_learnings);
            if was_present {
                CandidateChange::Unchanged
            } else {
                CandidateChange::Added
            }
        } else if was_present {
            CandidateChange::Removed
        } else {
            CandidateChange::Unchanged
        }
    }

    /// Returns the count of reviews that are not yet approved or archived.
    pub fn open_review_count(&self) -> usize {
        self.reviews
            .iter()
            .filter(|r| review_attention_tier(r) > 0)
            .count()
    }

    /// Returns active reviews ordered with changes-requested and commented reviews first.
    pub fn attention_reviews(&self) -> Vec<&ReviewSummary> {
        let mut items: Vec<&ReviewSummary> = self
            .reviews
            .iter()
            .filter(|r| review_attention_tier(r) > 0)
            .collect();
        items.sort_by(|a, b| {
            review_attention_tier(b)
                .cmp(&review_attention_tier(a))
                .then_with(|| cmp_review_summary_desc(a, b))
        });
        items
    }

    /// Returns the number of active tutorials currently stored in state.
    pub fn active_tutorial_count(&self) -> usize {
        self.tutorials.len()
    }

    /// Returns the count of open synced GitHub pull requests from `StoreSummary`.
    pub fn open_github_pr_count(&self) -> i64 {
        self.stats
            .as_ref()
            .map(|s| s.open_github_prs.max(0))
            .unwrap_or(0)
    }

    /// Returns the live candidate learning count, preferring detailed queue size when synced.
    pub fn candidate_learning_count(&self) -> usize {
        if let Some(stats) = &self.stats {
            return (stats.candidate_learnings.max(0) as usize).max(self.candidate_learnings.len());
        }
        self.candidate_learnings.len()
    }

    /// Returns pending plus running enrichment jobs.
    pub fn active_job_count(&self) -> i64 {
        self.jobs.pending + self.jobs.running
    }

    /// Returns failed enrichment job count.
    pub fn failed_job_count(&self) -> i64 {
        self.jobs.failed
    }

    /// Resolves a review title by ID for breadcrumbs and quick-jump items.
    pub fn review_title(&self, id: &str) -> Option<&str> {
        self.reviews
            .iter()
            .find(|r| r.review.id == id)
            .map(|r| r.review.title.as_str())
            .filter(|title| !title.trim().is_empty())
    }

    /// Resolves an active tutorial title by ID for breadcrumbs and quick-jump items.
    pub fn tutorial_title(&self, id: &str) -> Option<&str> {
        self.tutorials
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.title.as_str())
            .filter(|title| !title.trim().is_empty())
    }

    /// Resolves live project metrics by project slug.
    pub fn project_summary(&self, project: &str) -> Option<&WorkspaceProjectItem> {
        self.projects.iter().find(|p| p.project == project)
    }

    /// Converts live health and stats into a `ServerMeta` projection when health is available.
    pub fn to_server_meta(&self) -> Option<ServerMeta> {
        let health = self.health.as_ref()?;
        Some(ServerMeta {
            version: health.version.clone(),
            public_url: health.public_url.clone(),
            temporal_ui_url: health.temporal_ui_url.clone(),
            inference_enabled: health.inference_enabled,
            github_sync_enabled: health.github_sync_enabled,
            temporal_enabled: health.temporal_enabled,
            database_status: health.database_status.clone(),
            inference_status: health.inference_status.clone(),
            stats: self.stats.clone(),
        })
    }
}

/// Global wrapper holding the live `WorkspaceStore` GPUI entity.
#[derive(Clone)]
pub struct WorkspaceStoreGlobal(pub Entity<WorkspaceStore>);

impl Global for WorkspaceStoreGlobal {}

/// Reactive GPUI store owning the global `WorkspaceService.WatchWorkspace` stream.
pub struct WorkspaceStore {
    pub state: WorkspaceState,
    generation: u64,
    subscription: Option<WorkspaceWatchSubscription>,
    pump_task: Option<Task<()>>,
}

impl Default for WorkspaceStore {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceStore {
    /// Creates an empty disconnected `WorkspaceStore`.
    pub fn new() -> Self {
        Self {
            state: WorkspaceState::default(),
            generation: 0,
            subscription: None,
            pump_task: None,
        }
    }

    /// Starts or restarts `WorkspaceService.WatchWorkspace` against the active `GrpcClient`.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.pump_task = None;
        self.subscription = None;
        self.state = WorkspaceState {
            stream_status: WorkspaceStreamStatus::Connecting,
            ..Default::default()
        };
        cx.notify();

        let req = WatchWorkspaceRequest {
            reviews_limit: DEFAULT_WATCH_LIMIT,
            candidate_learnings_limit: DEFAULT_WATCH_LIMIT,
            tutorials_limit: DEFAULT_WATCH_LIMIT,
            jobs_limit: DEFAULT_WATCH_LIMIT,
            activity_limit: DEFAULT_ACTIVITY_LIMIT,
        };
        let sub = cx.global::<GrpcClient>().watch_workspace(req);
        let rx = sub.receiver.clone();
        self.subscription = Some(sub);
        self.pump_task = Some(cx.spawn(async move |view, cx| {
            while let Ok(event) = rx.recv().await {
                let updated = view.update(cx, |this, cx| {
                    if this.generation != generation {
                        return;
                    }
                    match event {
                        StreamEvent::Connected => {
                            if !this.state.has_snapshot {
                                this.state.stream_status = WorkspaceStreamStatus::Connecting;
                            } else {
                                this.state.stream_status = WorkspaceStreamStatus::Live {
                                    last_seq: this.state.last_seq,
                                };
                            }
                        }
                        StreamEvent::Item(WorkspaceStreamItem::Snapshot(snap)) => {
                            this.state.apply_snapshot(*snap);
                        }
                        StreamEvent::Item(WorkspaceStreamItem::Delta(delta)) => {
                            this.state.apply_delta(*delta);
                        }
                        StreamEvent::Reconnecting { attempt, error } => {
                            this.state.stream_status = WorkspaceStreamStatus::Reconnecting {
                                attempt,
                                last_error: error,
                            };
                        }
                        StreamEvent::Failed(err) => {
                            this.state.stream_status = match &err {
                                ApiError::Status {
                                    code: tonic::Code::Unimplemented,
                                    ..
                                } => WorkspaceStreamStatus::Unavailable(err.to_string()),
                                _ => WorkspaceStreamStatus::Failed {
                                    message: err.to_string(),
                                    unauthenticated: err.is_unauthenticated(),
                                },
                            };
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
    }

    /// Stops any active workspace stream and clears cached live state.
    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        self.pump_task = None;
        self.subscription = None;
        self.state = WorkspaceState::default();
        cx.notify();
    }

    /// Applies an optimistic or confirmed learning update locally so triage buttons settle immediately.
    pub fn apply_local_learning_updated(&mut self, learning: pb::Learning, cx: &mut Context<Self>) {
        let change = self.state.upsert_learning(learning);
        if let Some(stats) = &mut self.state.stats {
            let min_len = self.state.candidate_learnings.len() as i64;
            match change {
                CandidateChange::Removed => {
                    stats.candidate_learnings = (stats.candidate_learnings - 1).max(min_len);
                }
                CandidateChange::Added => {
                    stats.candidate_learnings = (stats.candidate_learnings + 1).max(min_len);
                }
                CandidateChange::Unchanged => {}
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use prost_types::Timestamp;

    use super::*;

    fn ts(seconds: i64) -> Option<Timestamp> {
        Some(Timestamp { seconds, nanos: 0 })
    }

    fn pb_review(
        id: &str,
        title: &str,
        status: pb::ReviewStatus,
        updated: i64,
    ) -> pb::ReviewSummary {
        pb::ReviewSummary {
            review: Some(pb::Review {
                id: id.to_string(),
                project: "krakozhia".to_string(),
                title: title.to_string(),
                branch: format!("feat/{id}"),
                status: status as i32,
                current_revision: 1,
                updated_at: ts(updated),
                ..Default::default()
            }),
            file_count: 3,
            added_lines: 20,
            deleted_lines: 5,
            open_comment_count: i32::from(status == pb::ReviewStatus::Open),
            ..Default::default()
        }
    }

    fn pb_learning(id: &str, status: pb::LearningStatus, updated: i64) -> pb::Learning {
        pb::Learning {
            id: id.to_string(),
            project: "krakozhia".to_string(),
            languages: vec!["rust".to_string()],
            category: pb::LearningCategory::Engineering as i32,
            title: format!("Rule {id}"),
            content: "Keep APIs simple.".to_string(),
            status: status as i32,
            updated_at: ts(updated),
            ..Default::default()
        }
    }

    fn pb_tutorial(id: &str, status: pb::TutorialStatus, updated: i64) -> pb::TutorialSummary {
        pb::TutorialSummary {
            tutorial: Some(pb::Tutorial {
                id: id.to_string(),
                project: "krakozhia".to_string(),
                title: format!("Walkthrough {id}"),
                status: status as i32,
                updated_at: ts(updated),
                ..Default::default()
            }),
            step_count: 4,
            completed_step_count: 1,
            open_comment_count: 0,
            ..Default::default()
        }
    }

    fn pb_activity(seq: u64, title: &str) -> pb::WorkspaceActivityItem {
        pb::WorkspaceActivityItem {
            seq,
            kind: pb::WorkspaceActivityKind::Review as i32,
            action: "open".to_string(),
            project: "krakozhia".to_string(),
            target_id: format!("rev_{seq}"),
            title: title.to_string(),
            detail: "rev 1".to_string(),
            occurred_at: ts(1_700_000_000 + seq as i64),
        }
    }

    #[test]
    fn snapshot_filters_and_sorts_entities_cleanly() {
        let mut state = WorkspaceState::default();
        let mut counts = HashMap::new();
        counts.insert("pending".to_string(), 2);
        counts.insert("failed".to_string(), 1);

        state.apply_snapshot(pb::WorkspaceSnapshot {
            seq: 10,
            health: Some(pb::WorkspaceHealth {
                version: "1.2.3".to_string(),
                database_status: "ok".to_string(),
                inference_status: "ok".to_string(),
                active_review_agents: 2,
                online_tutorial_workers: 1,
                ..Default::default()
            }),
            stats: Some(pb::StoreStats {
                documents: 12,
                notes: 8,
                learnings: 15,
                candidate_learnings: 1,
                ..Default::default()
            }),
            reviews: vec![
                pb_review("rev_arch", "Archived", pb::ReviewStatus::Archived, 500),
                pb_review("rev_open", "Open", pb::ReviewStatus::Open, 200),
                pb_review(
                    "rev_cr",
                    "Changes requested",
                    pb::ReviewStatus::ChangesRequested,
                    100,
                ),
            ],
            candidate_learnings: vec![
                pb_learning("l_cand", pb::LearningStatus::Candidate, 100),
                pb_learning("l_active", pb::LearningStatus::Active, 200),
            ],
            tutorials: vec![
                pb_tutorial("tut_ready", pb::TutorialStatus::Ready, 100),
                pb_tutorial("tut_cancel", pb::TutorialStatus::Cancelled, 200),
            ],
            projects: vec![pb::WorkspaceProjectSummary {
                project: "krakozhia".to_string(),
                documents: 12,
                open_reviews: 2,
                ..Default::default()
            }],
            jobs: Some(pb::WorkspaceJobsSnapshot {
                counts_by_status: counts,
                ..Default::default()
            }),
            recent_activity: vec![pb_activity(0, "Seeded 1"), pb_activity(0, "Seeded 2")],
        });

        assert!(state.has_snapshot);
        assert_eq!(state.last_seq, 10);
        assert_eq!(
            state.stream_status,
            WorkspaceStreamStatus::Live { last_seq: 10 }
        );
        assert_eq!(state.reviews.len(), 2);
        assert_eq!(state.candidate_learnings.len(), 1);
        assert_eq!(state.tutorials.len(), 1);
        assert_eq!(state.active_job_count(), 2);
        assert_eq!(state.failed_job_count(), 1);
        assert_eq!(state.recent_activity.len(), 2);

        // attention_reviews places ChangesRequested before Open even if Open is newer.
        let ordered_ids: Vec<&str> = state
            .attention_reviews()
            .into_iter()
            .map(|r| r.review.id.as_str())
            .collect();
        assert_eq!(ordered_ids, vec!["rev_cr", "rev_open"]);
    }

    #[test]
    fn deltas_handle_equal_seq_stale_seq_eviction_and_activity_dedup() {
        let mut state = WorkspaceState::default();
        state.apply_snapshot(pb::WorkspaceSnapshot {
            seq: 10,
            reviews: vec![pb_review("rev_1", "Initial", pb::ReviewStatus::Open, 100)],
            candidate_learnings: vec![pb_learning("l_1", pb::LearningStatus::Candidate, 100)],
            tutorials: vec![pb_tutorial("tut_1", pb::TutorialStatus::Generating, 100)],
            recent_activity: vec![pb_activity(0, "Seeded A"), pb_activity(0, "Seeded B")],
            ..Default::default()
        });

        // Strictly older delta (seq < last_seq) is ignored.
        state.apply_delta(pb::WorkspaceDelta {
            seq: 9,
            change: Some(DeltaChange::ReviewRemovedId("rev_1".to_string())),
        });
        assert_eq!(state.reviews.len(), 1);

        // Equal-seq batched deltas and health updates must both apply.
        state.apply_delta(pb::WorkspaceDelta {
            seq: 10,
            change: Some(DeltaChange::HealthUpdated(pb::WorkspaceHealth {
                version: "1.2.4".to_string(),
                active_review_agents: 3,
                ..Default::default()
            })),
        });
        state.apply_delta(pb::WorkspaceDelta {
            seq: 10,
            change: Some(DeltaChange::StatsUpdated(pb::StoreStats {
                documents: 22,
                ..Default::default()
            })),
        });
        assert_eq!(
            state.health.as_ref().map(|h| h.active_review_agents),
            Some(3)
        );
        assert_eq!(state.stats.as_ref().map(|s| s.documents), Some(22));

        // Archived review, approved learning, and failed tutorial evict from active queues.
        state.apply_delta(pb::WorkspaceDelta {
            seq: 11,
            change: Some(DeltaChange::ReviewUpserted(pb_review(
                "rev_1",
                "Archived",
                pb::ReviewStatus::Archived,
                200,
            ))),
        });
        state.apply_delta(pb::WorkspaceDelta {
            seq: 12,
            change: Some(DeltaChange::LearningUpserted(pb_learning(
                "l_1",
                pb::LearningStatus::Active,
                200,
            ))),
        });
        state.apply_delta(pb::WorkspaceDelta {
            seq: 13,
            change: Some(DeltaChange::TutorialUpserted(pb_tutorial(
                "tut_1",
                pb::TutorialStatus::Failed,
                200,
            ))),
        });
        assert!(state.reviews.is_empty());
        assert!(state.candidate_learnings.is_empty());
        assert!(state.tutorials.is_empty());

        // Activity deduplication applies only when seq > 0, never between seq == 0 rows, capped at 64.
        state.apply_delta(pb::WorkspaceDelta {
            seq: 14,
            change: Some(DeltaChange::ActivityAppended(pb_activity(14, "Live 14"))),
        });
        state.apply_delta(pb::WorkspaceDelta {
            seq: 14,
            change: Some(DeltaChange::ActivityAppended(pb_activity(
                14,
                "Duplicate Live 14",
            ))),
        });
        state.apply_delta(pb::WorkspaceDelta {
            seq: 15,
            change: Some(DeltaChange::ActivityAppended(pb_activity(0, "Seeded C"))),
        });
        assert_eq!(state.recent_activity.len(), 4);
        assert_eq!(state.recent_activity[1].title, "Live 14");

        for seq in 16..100 {
            state.apply_delta(pb::WorkspaceDelta {
                seq,
                change: Some(DeltaChange::ActivityAppended(pb_activity(
                    seq,
                    &format!("Live {seq}"),
                ))),
            });
        }
        assert_eq!(state.recent_activity.len(), MAX_RECENT_ACTIVITY);
        assert_eq!(state.recent_activity[0].seq, 99);
    }

    async fn wait_for_store(
        cx: &mut gpui::TestAppContext,
        store: &Entity<WorkspaceStore>,
        description: &str,
        pred: impl Fn(&WorkspaceStore) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            cx.run_until_parked();
            if store.read_with(cx, |s, _| pred(s)) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {description}"
            );
            cx.background_executor
                .timer(std::time::Duration::from_millis(10))
                .await;
        }
    }

    #[gpui::test]
    async fn workspace_store_receives_snapshot_deltas_and_learning_updates(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        use crate::api::ConnectionConfig;
        use crate::test_support::{
            MockGrpcServer, MockServerConfig, RecordedLearningUpdate, TEST_BEARER_TOKEN,
        };

        cx.executor().allow_parking();
        let server = MockGrpcServer::start_with(MockServerConfig {
            workspace_snapshot: Some(pb::WorkspaceSnapshot {
                seq: 1,
                candidate_learnings: vec![pb_learning("cand_1", pb::LearningStatus::Candidate, 10)],
                ..Default::default()
            }),
            ..Default::default()
        });

        let client = GrpcClient::new().expect("create GrpcClient");
        client
            .configure(&ConnectionConfig {
                grpc_url: server.grpc_url.clone(),
                token: TEST_BEARER_TOKEN.to_string(),
            })
            .expect("configure client");
        cx.update(|cx| {
            cx.set_global(client);
        });

        let store = cx.new(|_| WorkspaceStore::new());
        store.update(cx, |s, cx| s.connect(cx));

        wait_for_store(cx, &store, "initial snapshot", |s| {
            s.state.has_snapshot && s.state.candidate_learnings.len() == 1
        })
        .await;

        server.push_workspace_delta(pb::WorkspaceDelta {
            seq: 2,
            change: Some(DeltaChange::ReviewUpserted(pb_review(
                "rev_live",
                "Live pushed review",
                pb::ReviewStatus::Open,
                50,
            ))),
        });

        wait_for_store(cx, &store, "pushed delta", |s| {
            s.state.last_seq == 2 && s.state.reviews.iter().any(|r| r.review.id == "rev_live")
        })
        .await;

        let call = cx.read_global::<GrpcClient, _>(|client, _| {
            client.update_learning_status("cand_1".to_string(), pb::LearningStatus::Active)
        });
        let updated = cx
            .spawn(async move |_| call.recv().await)
            .await
            .expect("update learning status");
        assert_eq!(updated.status, pb::LearningStatus::Active as i32);
        assert_eq!(
            server.recorded_learning_updates(),
            vec![RecordedLearningUpdate {
                id: "cand_1".to_string(),
                status: pb::LearningStatus::Active,
            }]
        );

        store.update(cx, |s, cx| s.apply_local_learning_updated(updated, cx));
        store.read_with(cx, |s, _| {
            assert!(s.state.candidate_learnings.is_empty());
        });
        store.update(cx, |s, cx| s.disconnect(cx));
    }

    #[gpui::test]
    fn apply_local_learning_updated_preserves_total_above_watch_limit(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let store = cx.new(|_| WorkspaceStore::new());
        store.update(cx, |s, _| {
            let learnings: Vec<pb::Learning> = (0..DEFAULT_WATCH_LIMIT)
                .map(|idx| {
                    pb_learning(
                        &format!("cand_{idx}"),
                        pb::LearningStatus::Candidate,
                        100 + idx as i64,
                    )
                })
                .collect();
            s.state.apply_snapshot(pb::WorkspaceSnapshot {
                seq: 1,
                stats: Some(pb::StoreStats {
                    candidate_learnings: 60,
                    ..Default::default()
                }),
                candidate_learnings: learnings,
                ..Default::default()
            });
        });

        store.update(cx, |s, cx| {
            s.apply_local_learning_updated(
                pb_learning("cand_0", pb::LearningStatus::Active, 200),
                cx,
            );
        });

        store.read_with(cx, |s, _| {
            assert_eq!(s.state.candidate_learnings.len(), 49);
            assert_eq!(s.state.candidate_learning_count(), 59);
        });
    }

    #[gpui::test]
    fn tutorials_snapshot_capped_tracks_limit_and_resets_on_disconnect(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let store = cx.new(|_| WorkspaceStore::new());
        store.update(cx, |s, _| {
            let tutorials: Vec<pb::TutorialSummary> = (0..DEFAULT_WATCH_LIMIT)
                .map(|idx| pb::TutorialSummary {
                    url: format!("krakozhia://tutorials/tut_{idx}"),
                    tutorial: Some(pb::Tutorial {
                        id: format!("tut_{idx}"),
                        project: "krakozhia".to_string(),
                        title: format!("Tutorial {idx}"),
                        status: pb::TutorialStatus::Ready as i32,
                        updated_at: Some(prost_types::Timestamp {
                            seconds: 100 + idx as i64,
                            nanos: 0,
                        }),
                        ..Default::default()
                    }),
                    step_count: 2,
                    completed_step_count: 1,
                    open_comment_count: 0,
                })
                .collect();
            s.state.apply_snapshot(pb::WorkspaceSnapshot {
                seq: 1,
                tutorials,
                ..Default::default()
            });
        });

        store.read_with(cx, |s, _| {
            assert!(s.state.tutorials_snapshot_capped);
            assert_eq!(s.state.tutorials.len(), DEFAULT_WATCH_LIMIT as usize);
        });

        store.update(cx, |s, cx| s.disconnect(cx));
        store.read_with(cx, |s, _| {
            assert!(!s.state.tutorials_snapshot_capped);
            assert!(s.state.tutorials.is_empty());
        });
    }

    #[test]
    fn sort_reviews_and_tutorials_handle_subsecond_nanos_and_id_tiebreak() {
        let mut reviews = vec![
            ReviewSummary {
                review: crate::api::ReviewInfo {
                    id: "rev_a_old".to_string(),
                    updated_at: Some(100),
                    updated_at_nanos: 100,
                    ..Default::default()
                },
                ..Default::default()
            },
            ReviewSummary {
                review: crate::api::ReviewInfo {
                    id: "rev_z_new".to_string(),
                    updated_at: Some(100),
                    updated_at_nanos: 500,
                    ..Default::default()
                },
                ..Default::default()
            },
            ReviewSummary {
                review: crate::api::ReviewInfo {
                    id: "rev_a_tie".to_string(),
                    updated_at: Some(100),
                    updated_at_nanos: 500,
                    ..Default::default()
                },
                ..Default::default()
            },
            ReviewSummary {
                review: crate::api::ReviewInfo {
                    id: "rev_zero".to_string(),
                    updated_at: Some(0),
                    updated_at_nanos: 0,
                    ..Default::default()
                },
                ..Default::default()
            },
            ReviewSummary {
                review: crate::api::ReviewInfo {
                    id: "rev_neg".to_string(),
                    updated_at: Some(-5),
                    updated_at_nanos: 0,
                    ..Default::default()
                },
                ..Default::default()
            },
            ReviewSummary {
                review: crate::api::ReviewInfo {
                    id: "rev_none".to_string(),
                    updated_at: None,
                    updated_at_nanos: 999,
                    ..Default::default()
                },
                ..Default::default()
            },
        ];
        sort_reviews(&mut reviews);
        let review_ids: Vec<&str> = reviews.iter().map(|r| r.review.id.as_str()).collect();
        assert_eq!(
            review_ids,
            vec![
                "rev_a_tie",
                "rev_z_new",
                "rev_a_old",
                "rev_zero",
                "rev_neg",
                "rev_none"
            ]
        );

        let mut tutorials = vec![
            WorkspaceTutorialItem {
                id: "tut_z_old".to_string(),
                updated_at: Some(100),
                updated_at_nanos: 100,
                ..Default::default()
            },
            WorkspaceTutorialItem {
                id: "tut_a_new".to_string(),
                updated_at: Some(100),
                updated_at_nanos: 500,
                ..Default::default()
            },
            WorkspaceTutorialItem {
                id: "tut_m_tie".to_string(),
                updated_at: Some(100),
                updated_at_nanos: 500,
                ..Default::default()
            },
        ];
        sort_tutorials(&mut tutorials);
        let tutorial_ids: Vec<&str> = tutorials.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(tutorial_ids, vec!["tut_m_tie", "tut_a_new", "tut_z_old"]);
    }

    #[test]
    fn workspace_state_maps_github_health_and_project_counts() {
        let mut state = WorkspaceState::default();
        state.apply_snapshot(pb::WorkspaceSnapshot {
            seq: 5,
            health: Some(pb::WorkspaceHealth {
                github_sync_enabled: true,
                github_webhook_enabled: true,
                last_github_webhook_at: ts(1_760_000_123),
                ..Default::default()
            }),
            stats: Some(pb::StoreStats {
                github_repos: 3,
                github_items: 40,
                open_github_prs: 6,
                ..Default::default()
            }),
            projects: vec![pb::WorkspaceProjectSummary {
                project: "krakozhia".to_string(),
                open_prs: 4,
                open_issues: 9,
                ..Default::default()
            }],
            ..Default::default()
        });

        let health = state.health.as_ref().expect("health mapped");
        assert!(health.github_webhook_enabled);
        assert_eq!(health.last_github_webhook_at, Some(1_760_000_123));

        assert_eq!(state.open_github_pr_count(), 6);
        assert_eq!(state.stats.as_ref().map(|s| s.open_github_prs), Some(6));

        let project = state.project_summary("krakozhia").expect("project mapped");
        assert_eq!(project.open_prs, 4);
        assert_eq!(project.open_issues, 9);
    }
}
