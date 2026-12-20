use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::pb;
use crate::pb::watch_tutorial_events_response::Payload as WatchTutorialPayload;

use super::ApiError;
use super::client::{
    DEFAULT_INITIAL_BACKOFF, GrpcClient, RpcCall, STREAM_HEALTHY_RESET_AFTER, StreamFrame,
    StreamSubscription, rpc_request, rpc_request_with_timeout, tutorial_client,
};
use super::reviews::{CodeReference, ReviewDiagram, proto_enum, ts_seconds};

const ARCHIVE_RPC_TIMEOUT: Duration = Duration::from_secs(120);
const ARCHIVE_WRITE_QUEUE_CAPACITY: usize = 8;
static TEMP_ARCHIVE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns true when the tutorial status is in the active work queue (`Requested`, `Generating`, or `Ready`).
pub fn is_active_tutorial_status(status: pb::TutorialStatus) -> bool {
    matches!(
        status,
        pb::TutorialStatus::Requested | pb::TutorialStatus::Generating | pb::TutorialStatus::Ready
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialScopeItem {
    pub title: String,
    pub summary: String,
    pub files: Vec<String>,
}

impl From<pb::TutorialScopeItem> for TutorialScopeItem {
    fn from(item: pb::TutorialScopeItem) -> Self {
        Self {
            title: item.title,
            summary: item.summary,
            files: item.files,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialOmittedItem {
    pub title: String,
    pub reason: String,
    pub review_file_path: String,
    pub review_start_line: i32,
    pub review_end_line: i32,
    pub snippet: String,
}

impl From<pb::TutorialOmittedItem> for TutorialOmittedItem {
    fn from(item: pb::TutorialOmittedItem) -> Self {
        Self {
            title: item.title,
            reason: item.reason,
            review_file_path: item.review_file_path,
            review_start_line: item.review_start_line,
            review_end_line: item.review_end_line,
            snippet: item.snippet,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialScope {
    pub included: Vec<TutorialScopeItem>,
    pub omitted: Vec<TutorialOmittedItem>,
}

impl From<pb::TutorialScope> for TutorialScope {
    fn from(scope: pb::TutorialScope) -> Self {
        Self {
            included: scope.included.into_iter().map(Into::into).collect(),
            omitted: scope.omitted.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialSourceLink {
    pub title: String,
    pub url: String,
    pub note: String,
}

impl From<pb::TutorialSourceLink> for TutorialSourceLink {
    fn from(link: pb::TutorialSourceLink) -> Self {
        Self {
            title: link.title,
            url: link.url,
            note: link.note,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialSourceGroup {
    pub group: String,
    pub links: Vec<TutorialSourceLink>,
}

impl From<pb::TutorialSourceGroup> for TutorialSourceGroup {
    fn from(group: pb::TutorialSourceGroup) -> Self {
        Self {
            group: group.group,
            links: group.links.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialComparisonCard {
    pub title: String,
    pub tone: String,
    pub summary: String,
    pub points: Vec<String>,
}

impl From<pb::TutorialComparisonCard> for TutorialComparisonCard {
    fn from(card: pb::TutorialComparisonCard) -> Self {
        Self {
            title: card.title,
            tone: card.tone,
            summary: card.summary,
            points: card.points,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialExplorerItem {
    pub id: String,
    pub label: String,
    pub meta: String,
    pub tone: String,
    pub detail_md: String,
    pub steps: Vec<String>,
}

impl From<pb::TutorialExplorerItem> for TutorialExplorerItem {
    fn from(item: pb::TutorialExplorerItem) -> Self {
        Self {
            id: item.id,
            label: item.label,
            meta: item.meta,
            tone: item.tone,
            detail_md: item.detail_md,
            steps: item.steps,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialExplorer {
    pub mode: pb::TutorialExplorerMode,
    pub prompt: String,
    pub items: Vec<TutorialExplorerItem>,
}

impl From<pb::TutorialExplorer> for TutorialExplorer {
    fn from(explorer: pb::TutorialExplorer) -> Self {
        Self {
            mode: proto_enum(explorer.mode),
            prompt: explorer.prompt,
            items: explorer.items.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialVisual {
    pub kind: pb::TutorialVisualKind,
    pub title: String,
    pub subtitle: String,
    pub diagram: Option<ReviewDiagram>,
    pub cards: Vec<TutorialComparisonCard>,
    pub explorer: Option<TutorialExplorer>,
}

impl From<pb::TutorialVisual> for TutorialVisual {
    fn from(visual: pb::TutorialVisual) -> Self {
        Self {
            kind: proto_enum(visual.kind),
            title: visual.title,
            subtitle: visual.subtitle,
            diagram: visual.diagram.map(Into::into),
            cards: visual.cards.into_iter().map(Into::into).collect(),
            explorer: visual.explorer.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialCallout {
    pub kind: pb::TutorialCalloutKind,
    pub title: String,
    pub body_md: String,
}

impl From<pb::TutorialCallout> for TutorialCallout {
    fn from(callout: pb::TutorialCallout) -> Self {
        Self {
            kind: proto_enum(callout.kind),
            title: callout.title,
            body_md: callout.body_md,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialSection {
    pub id: String,
    pub title: String,
    pub file_path: String,
    pub start_line: i32,
    pub end_line: i32,
    pub intro_md: String,
    pub after_md: String,
    pub hint_md: String,
    pub command: String,
    pub callouts: Vec<TutorialCallout>,
}

impl From<pb::TutorialSection> for TutorialSection {
    fn from(section: pb::TutorialSection) -> Self {
        Self {
            id: section.id,
            title: section.title,
            file_path: section.file_path,
            start_line: section.start_line,
            end_line: section.end_line,
            intro_md: section.intro_md,
            after_md: section.after_md,
            hint_md: section.hint_md,
            command: section.command,
            callouts: section.callouts.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialCheck {
    pub command: String,
    pub passed: bool,
    pub output_excerpt: String,
}

impl From<pb::TutorialCheck> for TutorialCheck {
    fn from(check: pb::TutorialCheck) -> Self {
        Self {
            command: check.command,
            passed: check.passed,
            output_excerpt: check.output_excerpt,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialStep {
    pub id: i64,
    pub tutorial_id: String,
    pub step_index: i32,
    pub title: String,
    pub summary_md: String,
    pub commit_sha: String,
    pub completed: bool,
    pub visuals: Vec<TutorialVisual>,
    pub sections: Vec<TutorialSection>,
    pub checks: Vec<TutorialCheck>,
    pub created_at: Option<i64>,
}

impl From<pb::TutorialStep> for TutorialStep {
    fn from(step: pb::TutorialStep) -> Self {
        Self {
            id: step.id,
            tutorial_id: step.tutorial_id,
            step_index: step.step_index,
            title: step.title,
            summary_md: step.summary_md,
            commit_sha: step.commit_sha,
            completed: step.completed,
            visuals: step.visuals.into_iter().map(Into::into).collect(),
            sections: step.sections.into_iter().map(Into::into).collect(),
            checks: step.checks.into_iter().map(Into::into).collect(),
            created_at: ts_seconds(step.created_at),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialFileMeta {
    pub id: i64,
    pub tutorial_id: String,
    pub step_index: i32,
    pub path: String,
    pub change_type: pb::FileChangeType,
    pub language: String,
    pub added_lines: i32,
    pub deleted_lines: i32,
}

impl From<pb::TutorialFileMeta> for TutorialFileMeta {
    fn from(meta: pb::TutorialFileMeta) -> Self {
        Self {
            id: meta.id,
            tutorial_id: meta.tutorial_id,
            step_index: meta.step_index,
            path: meta.path,
            change_type: proto_enum(meta.change_type),
            language: meta.language,
            added_lines: meta.added_lines,
            deleted_lines: meta.deleted_lines,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialFile {
    pub id: i64,
    pub tutorial_id: String,
    pub step_index: i32,
    pub path: String,
    pub change_type: pb::FileChangeType,
    pub language: String,
    pub added_lines: i32,
    pub deleted_lines: i32,
    pub before_content: String,
    pub after_content: String,
    pub unified_diff: String,
}

impl From<pb::TutorialFile> for TutorialFile {
    fn from(file: pb::TutorialFile) -> Self {
        Self {
            id: file.id,
            tutorial_id: file.tutorial_id,
            step_index: file.step_index,
            path: file.path,
            change_type: proto_enum(file.change_type),
            language: file.language,
            added_lines: file.added_lines,
            deleted_lines: file.deleted_lines,
            before_content: file.before_content,
            after_content: file.after_content,
            unified_diff: file.unified_diff,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialNote {
    pub id: i64,
    pub tutorial_id: String,
    pub step_index: i32,
    pub file_path: String,
    pub start_line: i32,
    pub end_line: i32,
    pub order_index: i32,
    pub category: pb::TutorialNoteCategory,
    pub body_md: String,
    pub references: Vec<CodeReference>,
    pub created_at: Option<i64>,
}

impl From<pb::TutorialNote> for TutorialNote {
    fn from(note: pb::TutorialNote) -> Self {
        Self {
            id: note.id,
            tutorial_id: note.tutorial_id,
            step_index: note.step_index,
            file_path: note.file_path,
            start_line: note.start_line,
            end_line: note.end_line,
            order_index: note.order_index,
            category: proto_enum(note.category),
            body_md: note.body_md,
            references: note.references.into_iter().map(Into::into).collect(),
            created_at: ts_seconds(note.created_at),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialComment {
    pub id: i64,
    pub tutorial_id: String,
    pub step_index: i32,
    pub parent_id: Option<i64>,
    pub file_path: String,
    pub side: pb::CommentSide,
    pub start_line: i32,
    pub end_line: i32,
    pub code_snippet: String,
    pub author: pb::CommentAuthor,
    pub body: String,
    pub status: pb::CommentStatus,
    pub references: Vec<CodeReference>,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl From<pb::TutorialComment> for TutorialComment {
    fn from(comment: pb::TutorialComment) -> Self {
        Self {
            id: comment.id,
            tutorial_id: comment.tutorial_id,
            step_index: comment.step_index,
            parent_id: comment.parent_id,
            file_path: comment.file_path,
            side: proto_enum(comment.side),
            start_line: comment.start_line,
            end_line: comment.end_line,
            code_snippet: comment.code_snippet,
            author: proto_enum(comment.author),
            body: comment.body,
            status: proto_enum(comment.status),
            references: comment.references.into_iter().map(Into::into).collect(),
            created_at: ts_seconds(comment.created_at),
            updated_at: ts_seconds(comment.updated_at),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialCommentThread {
    pub root: TutorialComment,
    pub replies: Vec<TutorialComment>,
}

impl From<pb::TutorialCommentThread> for TutorialCommentThread {
    fn from(thread: pb::TutorialCommentThread) -> Self {
        Self {
            root: thread.root.map(Into::into).unwrap_or_default(),
            replies: thread.replies.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialRecord {
    pub id: String,
    pub review_id: Option<String>,
    pub project: String,
    pub title: String,
    pub subtitle: String,
    pub language: String,
    pub focus_prompt: String,
    pub status: pb::TutorialStatus,
    pub status_message: String,
    pub error_message: String,
    pub overview_md: String,
    pub scope: TutorialScope,
    pub diagram: ReviewDiagram,
    pub sources: Vec<TutorialSourceGroup>,
    pub source_agent: String,
    pub source_conversation_id: String,
    pub worker_id: String,
    pub heartbeat_at: Option<i64>,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub updated_at_nanos: i32,
}

impl From<pb::Tutorial> for TutorialRecord {
    fn from(t: pb::Tutorial) -> Self {
        let updated_at_nanos = t.updated_at.as_ref().map_or(0, |ts| ts.nanos);
        Self {
            id: t.id,
            review_id: t.review_id.filter(|s| !s.is_empty()),
            project: t.project,
            title: t.title,
            subtitle: t.subtitle,
            language: t.language,
            focus_prompt: t.focus_prompt,
            status: proto_enum(t.status),
            status_message: t.status_message,
            error_message: t.error_message,
            overview_md: t.overview_md,
            scope: t.scope.map(Into::into).unwrap_or_default(),
            diagram: t.diagram.map(Into::into).unwrap_or_default(),
            sources: t.sources.into_iter().map(Into::into).collect(),
            source_agent: t.source_agent,
            source_conversation_id: t.source_conversation_id,
            worker_id: t.worker_id,
            heartbeat_at: ts_seconds(t.heartbeat_at),
            created_at: ts_seconds(t.created_at),
            updated_at: ts_seconds(t.updated_at),
            updated_at_nanos,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialSummaryItem {
    pub url: String,
    pub tutorial: TutorialRecord,
    pub step_count: i32,
    pub completed_step_count: i32,
    pub open_comment_count: i32,
}

impl From<pb::TutorialSummary> for TutorialSummaryItem {
    fn from(summary: pb::TutorialSummary) -> Self {
        Self {
            url: summary.url,
            tutorial: summary.tutorial.map(Into::into).unwrap_or_default(),
            step_count: summary.step_count,
            completed_step_count: summary.completed_step_count,
            open_comment_count: summary.open_comment_count,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorialDetailData {
    pub url: String,
    pub worker_online: bool,
    pub tutorial: TutorialRecord,
    pub steps: Vec<TutorialStep>,
    pub files: Vec<TutorialFile>,
    pub files_meta: Vec<TutorialFileMeta>,
    pub notes: Vec<TutorialNote>,
    pub comments: Vec<TutorialCommentThread>,
}

impl From<pb::GetTutorialResponse> for TutorialDetailData {
    fn from(resp: pb::GetTutorialResponse) -> Self {
        Self {
            url: resp.url,
            worker_online: resp.worker_online,
            tutorial: resp.tutorial.map(Into::into).unwrap_or_default(),
            steps: resp.steps.into_iter().map(Into::into).collect(),
            files: resp.files.into_iter().map(Into::into).collect(),
            files_meta: resp.files_meta.into_iter().map(Into::into).collect(),
            notes: resp.notes.into_iter().map(Into::into).collect(),
            comments: resp.comments.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ListTutorialsFilter {
    pub project: String,
    pub status: Option<pb::TutorialStatus>,
    pub all_statuses: bool,
    pub limit: i32,
}

#[derive(Debug, Clone, Default)]
pub struct CreateTutorialCommentInput {
    pub tutorial_id: String,
    pub step_index: i32,
    pub parent_id: Option<i64>,
    pub file_path: String,
    pub side: pb::CommentSide,
    pub start_line: i32,
    pub end_line: i32,
    pub code_snippet: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TutorialArchiveDownload {
    pub filename: String,
    pub bytes_written: usize,
    pub total_bytes: i64,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TutorialInitialState {
    pub tutorial_id: String,
    pub status: pb::TutorialStatus,
    pub worker_status: pb::WorkerPresenceStatus,
    pub workers: i32,
    pub replying_comment_id: i64,
}

impl From<pb::TutorialInitialState> for TutorialInitialState {
    fn from(init: pb::TutorialInitialState) -> Self {
        Self {
            tutorial_id: init.tutorial_id,
            status: proto_enum(init.status),
            worker_status: proto_enum(init.worker_status),
            workers: init.workers,
            replying_comment_id: init.replying_comment_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TutorialEventDelta {
    pub event: String,
    pub tutorial_id: String,
    pub review_id: Option<String>,
    pub project: String,
    pub status: pb::TutorialStatus,
    pub status_message: String,
    pub error_message: String,
    pub step_index: Option<i32>,
    pub completed: Option<bool>,
    pub comment: Option<TutorialComment>,
    pub worker_status: pb::WorkerPresenceStatus,
    pub workers: i32,
    pub replying_comment_id: i64,
    pub next_after_comment: i64,
    pub comment_status: pb::CommentStatus,
    pub tutorial_summary: Option<TutorialSummaryItem>,
}

impl From<pb::TutorialEvent> for TutorialEventDelta {
    fn from(ev: pb::TutorialEvent) -> Self {
        Self {
            event: ev.event,
            tutorial_id: ev.tutorial_id,
            review_id: ev.review_id.filter(|s| !s.is_empty()),
            project: ev.project,
            status: proto_enum(ev.status),
            status_message: ev.status_message,
            error_message: ev.error_message,
            step_index: ev.step_index,
            completed: ev.completed,
            comment: ev.comment.map(Into::into),
            worker_status: proto_enum(ev.worker_status),
            workers: ev.workers,
            replying_comment_id: ev.replying_comment_id,
            next_after_comment: ev.next_after_comment,
            comment_status: proto_enum(ev.comment_status),
            tutorial_summary: ev.tutorial_summary.map(Into::into),
        }
    }
}

#[derive(Debug, Clone)]
pub enum TutorialStreamItem {
    InitialState(TutorialInitialState),
    Event(Box<TutorialEventDelta>),
}

pub type TutorialEventSubscription = StreamSubscription<TutorialStreamItem>;

enum ArchiveWriterMsg {
    Chunk(Vec<u8>),
    Commit,
}

struct TempPathGuard {
    path: PathBuf,
    armed: bool,
}

impl TempPathGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn sibling_temp_archive_path(dest: &Path) -> PathBuf {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let seq = TEMP_ARCHIVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    parent.join(format!(".krakozhia-archive-{pid}-{seq}.tmp"))
}

fn write_archive_blocking(
    dest: &Path,
    mut rx: mpsc::Receiver<ArchiveWriterMsg>,
) -> Result<usize, ApiError> {
    let temp_path = sibling_temp_archive_path(dest);
    let mut file = File::create(&temp_path)
        .map_err(|err| ApiError::Transport(format!("failed to create temp archive: {err}")))?;
    let mut guard = TempPathGuard::new(temp_path);
    let mut bytes_written = 0usize;

    while let Some(msg) = rx.blocking_recv() {
        match msg {
            ArchiveWriterMsg::Chunk(bytes) => {
                if !bytes.is_empty() {
                    file.write_all(&bytes).map_err(|err| {
                        ApiError::Transport(format!("failed to write archive chunk: {err}"))
                    })?;
                    bytes_written += bytes.len();
                }
            }
            ArchiveWriterMsg::Commit => {
                file.flush().map_err(|err| {
                    ApiError::Transport(format!("failed to flush tutorial archive: {err}"))
                })?;
                drop(file);
                std::fs::rename(&guard.path, dest).map_err(|err| {
                    ApiError::Transport(format!("failed to finalize tutorial archive: {err}"))
                })?;
                guard.disarm();
                return Ok(bytes_written);
            }
        }
    }

    Err(ApiError::Transport(
        "archive download cancelled before completion".to_string(),
    ))
}

impl GrpcClient {
    /// Lists tutorials matching the requested project and status filter.
    pub fn list_tutorials(&self, filter: ListTutorialsFilter) -> RpcCall<Vec<TutorialSummaryItem>> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request(pb::ListTutorialsRequest {
                project: filter.project,
                review_id: String::new(),
                status: filter.status.unwrap_or_default() as i32,
                all_statuses: filter.all_statuses,
                limit: filter.limit.max(1),
            });
            let resp = client.list_tutorials(req).await?.into_inner();
            Ok(resp.tutorials.into_iter().map(Into::into).collect())
        })
    }

    /// Loads tutorial metadata, steps, files metadata, notes, and comment threads without full file bodies.
    pub fn get_tutorial(&self, tutorial_id: String) -> RpcCall<TutorialDetailData> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request(pb::GetTutorialRequest {
                tutorial_id,
                files_mode: pb::FilesMode::Metadata as i32,
            });
            let resp = client.get_tutorial(req).await?.into_inner();
            Ok(resp.into())
        })
    }

    /// Lazy-loads full file contents and diffs for one tutorial step.
    pub fn get_tutorial_step_files(
        &self,
        tutorial_id: String,
        step_index: i32,
    ) -> RpcCall<Vec<TutorialFile>> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request(pb::GetTutorialStepFilesRequest {
                tutorial_id,
                step_index,
            });
            let resp = client.get_tutorial_step_files(req).await?.into_inner();
            Ok(resp.files.into_iter().map(Into::into).collect())
        })
    }

    /// Persists step completion state for one tutorial step.
    pub fn set_tutorial_step_completed(
        &self,
        tutorial_id: String,
        step_index: i32,
        completed: bool,
    ) -> RpcCall<TutorialStep> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request(pb::SetTutorialStepCompletedRequest {
                tutorial_id,
                step_index,
                completed,
            });
            let resp = client.set_tutorial_step_completed(req).await?.into_inner();
            Ok(resp.step.map(Into::into).unwrap_or_default())
        })
    }

    /// Requeues a failed or cancelled tutorial job.
    pub fn retry_tutorial(&self, tutorial_id: String) -> RpcCall<TutorialRecord> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request(pb::RetryTutorialRequest { tutorial_id });
            let resp = client.retry_tutorial(req).await?.into_inner();
            Ok(resp.tutorial.map(Into::into).unwrap_or_default())
        })
    }

    /// Cancels a requested or generating tutorial job.
    pub fn cancel_tutorial(&self, tutorial_id: String) -> RpcCall<TutorialRecord> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request(pb::CancelTutorialRequest { tutorial_id });
            let resp = client.cancel_tutorial(req).await?.into_inner();
            Ok(resp.tutorial.map(Into::into).unwrap_or_default())
        })
    }

    /// Permanently deletes a tutorial.
    pub fn delete_tutorial(&self, tutorial_id: String) -> RpcCall<String> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request(pb::DeleteTutorialRequest { tutorial_id });
            let resp = client.delete_tutorial(req).await?.into_inner();
            Ok(resp.deleted)
        })
    }

    /// Creates a new root Q&A question or single-level human reply on a tutorial.
    pub fn create_tutorial_comment(
        &self,
        input: CreateTutorialCommentInput,
    ) -> RpcCall<TutorialComment> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request(pb::CreateTutorialCommentRequest {
                tutorial_id: input.tutorial_id,
                step_index: input.step_index,
                parent_id: input.parent_id,
                file_path: input.file_path,
                side: input.side as i32,
                start_line: input.start_line,
                end_line: input.end_line,
                code_snippet: input.code_snippet,
                body: input.body,
                references: Vec::new(),
            });
            let resp = client.create_tutorial_comment(req).await?.into_inner();
            Ok(resp.comment.map(Into::into).unwrap_or_default())
        })
    }

    /// Resolves or reopens a root tutorial Q&A comment thread.
    pub fn update_tutorial_comment_status(
        &self,
        tutorial_id: String,
        comment_id: i64,
        status: pb::CommentStatus,
    ) -> RpcCall<TutorialComment> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request(pb::UpdateTutorialCommentStatusRequest {
                tutorial_id,
                comment_id,
                status: status as i32,
            });
            let resp = client
                .update_tutorial_comment_status(req)
                .await?
                .into_inner();
            Ok(resp.comment.map(Into::into).unwrap_or_default())
        })
    }

    /// Streams a `.tar.gz` tutorial snapshot over gRPC to a sibling temp file and renames atomically on clean EOF.
    pub fn download_tutorial_archive_to_path(
        &self,
        tutorial_id: String,
        step_index: Option<i32>,
        destination: PathBuf,
    ) -> RpcCall<TutorialArchiveDownload> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let req = rpc_request_with_timeout(
                pb::DownloadTutorialArchiveRequest {
                    tutorial_id,
                    step_index,
                },
                ARCHIVE_RPC_TIMEOUT,
            );
            let mut stream = client.download_tutorial_archive(req).await?.into_inner();

            let (tx, rx) = mpsc::channel(ARCHIVE_WRITE_QUEUE_CAPACITY);
            let dest_for_writer = destination.clone();
            let writer_handle =
                tokio::task::spawn_blocking(move || write_archive_blocking(&dest_for_writer, rx));

            let mut filename = String::new();
            let mut total_bytes = 0i64;
            let mut received_bytes = 0usize;
            let mut writer_closed = false;
            let mut stream_err = None;
            loop {
                match stream.message().await {
                    Ok(Some(chunk)) => {
                        if filename.is_empty() && !chunk.filename.is_empty() {
                            filename = chunk.filename;
                        }
                        if chunk.total_bytes > 0 {
                            total_bytes = chunk.total_bytes;
                        }
                        if !chunk.data.is_empty() {
                            received_bytes = received_bytes.saturating_add(chunk.data.len());
                            if tx.send(ArchiveWriterMsg::Chunk(chunk.data)).await.is_err() {
                                writer_closed = true;
                                break;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(status) => {
                        stream_err = Some(ApiError::from(status));
                        break;
                    }
                }
            }

            if stream_err.is_none() && !writer_closed {
                if received_bytes == 0 {
                    stream_err = Some(ApiError::Transport(
                        "archive stream ended without data".to_string(),
                    ));
                } else if total_bytes > 0 && received_bytes as i64 != total_bytes {
                    stream_err = Some(ApiError::Transport(format!(
                        "archive stream truncated: received {received_bytes} of {total_bytes} bytes"
                    )));
                }
            }

            if let Some(err) = stream_err {
                drop(tx);
                let _ = writer_handle.await;
                return Err(err);
            }

            let _ = tx.send(ArchiveWriterMsg::Commit).await;
            drop(tx);

            let bytes_written = writer_handle
                .await
                .map_err(|err| ApiError::Transport(format!("archive writer panicked: {err}")))??;
            if filename.is_empty() {
                filename = destination
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("tutorial.tar.gz")
                    .to_string();
            }
            if total_bytes <= 0 {
                total_bytes = bytes_written as i64;
            }
            Ok(TutorialArchiveDownload {
                filename,
                bytes_written,
                total_bytes,
                path: destination,
            })
        })
    }

    /// Subscribes to live presence, status, step-completion, and comment deltas for one tutorial.
    pub fn watch_tutorial_events(&self, tutorial_id: String) -> TutorialEventSubscription {
        self.watch_tutorial_events_with_backoff(
            tutorial_id,
            DEFAULT_INITIAL_BACKOFF,
            STREAM_HEALTHY_RESET_AFTER,
        )
    }

    fn watch_tutorial_events_with_backoff(
        &self,
        tutorial_id: String,
        initial_backoff: Duration,
        healthy_reset_after: Duration,
    ) -> TutorialEventSubscription {
        self.spawn_watch_stream(
            64,
            initial_backoff,
            healthy_reset_after,
            "tutorial event stream closed",
            move |conn| {
                let tutorial_id = tutorial_id.clone();
                async move {
                    let mut client = tutorial_client(&conn);
                    let req = tonic::Request::new(pb::WatchTutorialEventsRequest {
                        tutorial_id,
                        role: pb::StreamRole::Viewer as i32,
                        after_comment: 0,
                    });
                    Ok(client.watch_tutorial_events(req).await?.into_inner())
                }
            },
            |msg| match msg.payload {
                Some(WatchTutorialPayload::InitialState(init)) => {
                    StreamFrame::Item(TutorialStreamItem::InitialState(init.into()))
                }
                Some(WatchTutorialPayload::Event(ev)) => {
                    let is_deleted = ev.event == "tutorial.deleted";
                    let item = TutorialStreamItem::Event(Box::new(ev.into()));
                    if is_deleted {
                        StreamFrame::TerminalItem(item)
                    } else {
                        StreamFrame::Item(item)
                    }
                }
                None => StreamFrame::Skip,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::codec::CompressionEncoding;

    use crate::api::{ConnectionConfig, StreamEvent};
    use crate::pb::tutorial_service_server::{TutorialService, TutorialServiceServer};

    use super::*;

    enum ScriptedTutorialAttempt {
        Frames(Vec<Result<pb::WatchTutorialEventsResponse, tonic::Status>>),
        DelayedFrames {
            frames: Vec<Result<pb::WatchTutorialEventsResponse, tonic::Status>>,
            hold: Duration,
        },
        ArchiveChunks(Vec<Result<pb::DownloadTutorialArchiveResponse, tonic::Status>>),
    }

    struct ScriptedTutorialSvc {
        connects: Arc<AtomicUsize>,
        watch_attempts: Mutex<VecDeque<ScriptedTutorialAttempt>>,
        archive_attempts: Mutex<VecDeque<ScriptedTutorialAttempt>>,
    }

    #[tonic::async_trait]
    impl TutorialService for ScriptedTutorialSvc {
        async fn create_tutorial(
            &self,
            _: tonic::Request<pb::CreateTutorialRequest>,
        ) -> Result<tonic::Response<pb::CreateTutorialResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn request_tutorial_from_review(
            &self,
            _: tonic::Request<pb::RequestTutorialFromReviewRequest>,
        ) -> Result<tonic::Response<pb::RequestTutorialFromReviewResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn list_tutorials(
            &self,
            _: tonic::Request<pb::ListTutorialsRequest>,
        ) -> Result<tonic::Response<pb::ListTutorialsResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn get_tutorial(
            &self,
            _: tonic::Request<pb::GetTutorialRequest>,
        ) -> Result<tonic::Response<pb::GetTutorialResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn delete_tutorial(
            &self,
            _: tonic::Request<pb::DeleteTutorialRequest>,
        ) -> Result<tonic::Response<pb::DeleteTutorialResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn push_tutorial_steps(
            &self,
            _: tonic::Request<pb::PushTutorialStepsRequest>,
        ) -> Result<tonic::Response<pb::PushTutorialStepsResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn claim_tutorial(
            &self,
            _: tonic::Request<pb::ClaimTutorialRequest>,
        ) -> Result<tonic::Response<pb::ClaimTutorialResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn heartbeat_tutorial(
            &self,
            _: tonic::Request<pb::HeartbeatTutorialRequest>,
        ) -> Result<tonic::Response<pb::HeartbeatTutorialResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn update_tutorial_status(
            &self,
            _: tonic::Request<pb::UpdateTutorialStatusRequest>,
        ) -> Result<tonic::Response<pb::UpdateTutorialStatusResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn retry_tutorial(
            &self,
            _: tonic::Request<pb::RetryTutorialRequest>,
        ) -> Result<tonic::Response<pb::RetryTutorialResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn cancel_tutorial(
            &self,
            _: tonic::Request<pb::CancelTutorialRequest>,
        ) -> Result<tonic::Response<pb::CancelTutorialResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn get_tutorial_step_files(
            &self,
            _: tonic::Request<pb::GetTutorialStepFilesRequest>,
        ) -> Result<tonic::Response<pb::GetTutorialStepFilesResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn set_tutorial_step_completed(
            &self,
            _: tonic::Request<pb::SetTutorialStepCompletedRequest>,
        ) -> Result<tonic::Response<pb::SetTutorialStepCompletedResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn create_tutorial_comment(
            &self,
            _: tonic::Request<pb::CreateTutorialCommentRequest>,
        ) -> Result<tonic::Response<pb::CreateTutorialCommentResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }
        async fn update_tutorial_comment_status(
            &self,
            _: tonic::Request<pb::UpdateTutorialCommentStatusRequest>,
        ) -> Result<tonic::Response<pb::UpdateTutorialCommentStatusResponse>, tonic::Status>
        {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn download_tutorial_archive(
            &self,
            _: tonic::Request<pb::DownloadTutorialArchiveRequest>,
        ) -> Result<
            tonic::Response<tonic::codegen::BoxStream<pb::DownloadTutorialArchiveResponse>>,
            tonic::Status,
        > {
            let next = self.archive_attempts.lock().expect("lock").pop_front();
            let (tx, rx) = mpsc::channel(8);
            tokio::spawn(async move {
                if let Some(ScriptedTutorialAttempt::ArchiveChunks(chunks)) = next {
                    for chunk in chunks {
                        if tx.send(chunk).await.is_err() {
                            return;
                        }
                    }
                }
            });
            Ok(tonic::Response::new(Box::pin(
                tokio_stream::wrappers::ReceiverStream::new(rx),
            )))
        }

        async fn watch_tutorial_events(
            &self,
            _: tonic::Request<pb::WatchTutorialEventsRequest>,
        ) -> Result<
            tonic::Response<tonic::codegen::BoxStream<pb::WatchTutorialEventsResponse>>,
            tonic::Status,
        > {
            self.connects.fetch_add(1, Ordering::SeqCst);
            let next = self.watch_attempts.lock().expect("lock").pop_front();
            let (tx, rx) = mpsc::channel(16);
            tokio::spawn(async move {
                match next {
                    Some(ScriptedTutorialAttempt::Frames(frames)) => {
                        for frame in frames {
                            if tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                    }
                    Some(ScriptedTutorialAttempt::DelayedFrames { frames, hold }) => {
                        for frame in frames {
                            if tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                        tokio::time::sleep(hold).await;
                    }
                    _ => std::future::pending::<()>().await,
                }
            });
            Ok(tonic::Response::new(Box::pin(
                tokio_stream::wrappers::ReceiverStream::new(rx),
            )))
        }

        async fn watch_global_tutorial_events(
            &self,
            _: tonic::Request<pb::WatchGlobalTutorialEventsRequest>,
        ) -> Result<
            tonic::Response<tonic::codegen::BoxStream<pb::WatchGlobalTutorialEventsResponse>>,
            tonic::Status,
        > {
            Err(tonic::Status::unimplemented("unused"))
        }
    }

    struct ScriptedTutorialServer {
        grpc_url: String,
        connects: Arc<AtomicUsize>,
        shutdown_tx: Option<oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl ScriptedTutorialServer {
        fn start(
            watch_attempts: Vec<ScriptedTutorialAttempt>,
            archive_attempts: Vec<ScriptedTutorialAttempt>,
        ) -> Self {
            let connects = Arc::new(AtomicUsize::new(0));
            let svc = ScriptedTutorialSvc {
                connects: Arc::clone(&connects),
                watch_attempts: Mutex::new(VecDeque::from(watch_attempts)),
                archive_attempts: Mutex::new(VecDeque::from(archive_attempts)),
            };
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (shutdown_tx, shutdown_rx) = oneshot::channel();
            let thread = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build runtime");
                rt.block_on(async move {
                    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
                    let addr = listener.local_addr().expect("addr");
                    let _ = ready_tx.send(format!("grpc://{addr}"));
                    let service = TutorialServiceServer::new(svc)
                        .send_compressed(CompressionEncoding::Gzip)
                        .accept_compressed(CompressionEncoding::Gzip);
                    tonic::transport::Server::builder()
                        .add_service(service)
                        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                            let _ = shutdown_rx.await;
                        })
                        .await
                        .expect("serve");
                });
            });
            Self {
                grpc_url: ready_rx.recv().expect("ready"),
                connects,
                shutdown_tx: Some(shutdown_tx),
                thread: Some(thread),
            }
        }
    }

    impl Drop for ScriptedTutorialServer {
        fn drop(&mut self) {
            if let Some(tx) = self.shutdown_tx.take() {
                let _ = tx.send(());
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn connected_client(grpc_url: String) -> GrpcClient {
        let client = GrpcClient::new().expect("create GrpcClient");
        client
            .configure(&ConnectionConfig {
                grpc_url,
                token: "test-token".to_string(),
            })
            .expect("configure client");
        client
    }

    fn watch_ev_frame(event: &str) -> pb::WatchTutorialEventsResponse {
        pb::WatchTutorialEventsResponse {
            payload: Some(WatchTutorialPayload::Event(pb::TutorialEvent {
                event: event.to_string(),
                tutorial_id: "tut_1".to_string(),
                status: pb::TutorialStatus::Ready as i32,
                ..Default::default()
            })),
        }
    }

    #[test]
    fn tutorial_proto_conversions_table() {
        let pb_summary = pb::TutorialSummary {
            url: "krakozhia://tutorials/tut_1".to_string(),
            tutorial: Some(pb::Tutorial {
                id: "tut_1".to_string(),
                review_id: Some("rev_1".to_string()),
                project: "krakozhia".to_string(),
                title: "Mini VFS".to_string(),
                subtitle: "VFS internals".to_string(),
                language: "rust".to_string(),
                focus_prompt: "focus lookup".to_string(),
                status: pb::TutorialStatus::Ready as i32,
                overview_md: "## Overview".to_string(),
                scope: Some(pb::TutorialScope {
                    included: vec![pb::TutorialScopeItem {
                        title: "Lookup".to_string(),
                        summary: "Core path check".to_string(),
                        files: vec!["src/vfs.rs".to_string()],
                    }],
                    omitted: vec![pb::TutorialOmittedItem {
                        title: "POSIX locks".to_string(),
                        reason: "out of 30% budget".to_string(),
                        review_file_path: "crates/lock.rs".to_string(),
                        review_start_line: 12,
                        review_end_line: 30,
                        snippet: "fn lock() {}".to_string(),
                    }],
                }),
                ..Default::default()
            }),
            step_count: 3,
            completed_step_count: 1,
            open_comment_count: 2,
        };
        let summary = TutorialSummaryItem::from(pb_summary);
        assert_eq!(summary.tutorial.id, "tut_1");
        assert_eq!(summary.tutorial.review_id.as_deref(), Some("rev_1"));
        assert_eq!(summary.tutorial.status, pb::TutorialStatus::Ready);
        assert_eq!(summary.tutorial.scope.omitted[0].review_start_line, 12);
        assert_eq!(summary.step_count, 3);
        assert_eq!(summary.completed_step_count, 1);
        assert_eq!(summary.open_comment_count, 2);

        let replied_ev = TutorialEventDelta::from(pb::TutorialEvent {
            event: "comment.replied".to_string(),
            tutorial_id: "tut_1".to_string(),
            comment_status: pb::CommentStatus::Addressed as i32,
            next_after_comment: 42,
            comment: Some(pb::TutorialComment {
                id: 42,
                parent_id: Some(7),
                author: pb::CommentAuthor::Agent as i32,
                status: pb::CommentStatus::Addressed as i32,
                body: "Because of sandboxing.".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(replied_ev.event, "comment.replied");
        assert_eq!(replied_ev.comment_status, pb::CommentStatus::Addressed);
        assert_eq!(replied_ev.next_after_comment, 42);
        assert_eq!(replied_ev.comment.unwrap().author, pb::CommentAuthor::Agent);

        let visual = TutorialVisual::from(pb::TutorialVisual {
            kind: pb::TutorialVisualKind::Explorer as i32,
            title: "Modes".to_string(),
            subtitle: "Matrix".to_string(),
            explorer: Some(pb::TutorialExplorer {
                mode: pb::TutorialExplorerMode::Matrix as i32,
                prompt: "Pick cell".to_string(),
                items: vec![pb::TutorialExplorerItem {
                    id: "c1".to_string(),
                    label: "Cell 1".to_string(),
                    tone: "aqua".to_string(),
                    steps: vec!["Step A".to_string()],
                    ..Default::default()
                }],
            }),
            ..Default::default()
        });
        assert_eq!(visual.kind, pb::TutorialVisualKind::Explorer);
        let explorer = visual.explorer.expect("explorer");
        assert_eq!(explorer.mode, pb::TutorialExplorerMode::Matrix);
        assert_eq!(explorer.items[0].tone, "aqua");
    }

    #[gpui::test]
    async fn watch_tutorial_events_skip_healthy_reset_and_terminal_delete(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let server = ScriptedTutorialServer::start(
            vec![
                ScriptedTutorialAttempt::DelayedFrames {
                    frames: vec![
                        Ok(pb::WatchTutorialEventsResponse { payload: None }),
                        Ok(pb::WatchTutorialEventsResponse {
                            payload: Some(WatchTutorialPayload::InitialState(
                                pb::TutorialInitialState {
                                    tutorial_id: "tut_1".to_string(),
                                    status: pb::TutorialStatus::Ready as i32,
                                    worker_status: pb::WorkerPresenceStatus::Online as i32,
                                    workers: 1,
                                    replying_comment_id: 0,
                                },
                            )),
                        }),
                        Ok(watch_ev_frame("step.completed")),
                    ],
                    hold: Duration::from_millis(60),
                },
                ScriptedTutorialAttempt::Frames(vec![Ok(watch_ev_frame("tutorial.deleted"))]),
            ],
            Vec::new(),
        );
        let client = connected_client(server.grpc_url.clone());
        let sub = client.watch_tutorial_events_with_backoff(
            "tut_1".to_string(),
            Duration::from_millis(15),
            Duration::from_millis(40),
        );

        let evs: Vec<StreamEvent<TutorialStreamItem>> = cx
            .spawn(async move |_| {
                let mut collected = Vec::new();
                while let Ok(ev) = sub.receiver.recv().await {
                    collected.push(ev);
                }
                collected
            })
            .await;

        assert!(matches!(evs.first(), Some(StreamEvent::Connected)));
        assert!(matches!(
            evs.get(1),
            Some(StreamEvent::Item(TutorialStreamItem::InitialState(_)))
        ));
        assert!(matches!(
            evs.get(2),
            Some(StreamEvent::Item(TutorialStreamItem::Event(ev))) if ev.event == "step.completed"
        ));
        assert!(matches!(
            evs.get(3),
            Some(StreamEvent::Reconnecting { attempt: 1, .. })
        ));
        assert!(matches!(evs.get(4), Some(StreamEvent::Connected)));
        assert!(matches!(
            evs.get(5),
            Some(StreamEvent::Item(TutorialStreamItem::Event(ev))) if ev.event == "tutorial.deleted"
        ));
        assert_eq!(evs.len(), 6);
        assert_eq!(server.connects.load(Ordering::SeqCst), 2);
    }

    #[gpui::test]
    async fn download_tutorial_archive_writes_atomic_and_cleans_up_on_error(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().expect("tempdir");
        let ok_path = dir.path().join("tour.tar.gz");
        let fail_path = dir.path().join("broken.tar.gz");
        let truncated_path = dir.path().join("truncated.tar.gz");
        let empty_path = dir.path().join("empty.tar.gz");

        let server = ScriptedTutorialServer::start(
            Vec::new(),
            vec![
                ScriptedTutorialAttempt::ArchiveChunks(vec![
                    Ok(pb::DownloadTutorialArchiveResponse {
                        filename: "mini-vfs.tar.gz".to_string(),
                        data: b"part1-".to_vec(),
                        total_bytes: 12,
                    }),
                    Ok(pb::DownloadTutorialArchiveResponse {
                        filename: String::new(),
                        data: b"part2!".to_vec(),
                        total_bytes: 12,
                    }),
                ]),
                ScriptedTutorialAttempt::ArchiveChunks(vec![
                    Ok(pb::DownloadTutorialArchiveResponse {
                        filename: "broken.tar.gz".to_string(),
                        data: b"partial-bytes".to_vec(),
                        total_bytes: 100,
                    }),
                    Err(tonic::Status::internal("stream broke")),
                ]),
                ScriptedTutorialAttempt::ArchiveChunks(vec![Ok(
                    pb::DownloadTutorialArchiveResponse {
                        filename: "truncated.tar.gz".to_string(),
                        data: b"partial-10".to_vec(),
                        total_bytes: 100,
                    },
                )]),
                ScriptedTutorialAttempt::ArchiveChunks(Vec::new()),
            ],
        );
        let client = connected_client(server.grpc_url.clone());

        let call_ok =
            client.download_tutorial_archive_to_path("tut_1".to_string(), None, ok_path.clone());
        let downloaded = cx
            .spawn(async move |_| call_ok.recv().await)
            .await
            .expect("download archive ok");
        assert_eq!(downloaded.filename, "mini-vfs.tar.gz");
        assert_eq!(downloaded.bytes_written, 12);
        assert_eq!(downloaded.total_bytes, 12);
        assert_eq!(
            std::fs::read(&ok_path).expect("read archive"),
            b"part1-part2!"
        );

        let call_err = client.download_tutorial_archive_to_path(
            "tut_1".to_string(),
            Some(0),
            fail_path.clone(),
        );
        let err = cx
            .spawn(async move |_| call_err.recv().await)
            .await
            .expect_err("download archive should fail");
        assert!(matches!(err, ApiError::Status { .. }));
        assert!(!fail_path.exists());

        let call_trunc = client.download_tutorial_archive_to_path(
            "tut_1".to_string(),
            None,
            truncated_path.clone(),
        );
        let err_trunc = cx
            .spawn(async move |_| call_trunc.recv().await)
            .await
            .expect_err("truncated clean EOF should fail");
        assert!(matches!(err_trunc, ApiError::Transport(_)));
        assert!(!truncated_path.exists());

        let call_empty =
            client.download_tutorial_archive_to_path("tut_1".to_string(), None, empty_path.clone());
        let err_empty = cx
            .spawn(async move |_| call_empty.recv().await)
            .await
            .expect_err("empty clean EOF should fail");
        assert!(matches!(err_empty, ApiError::Transport(_)));
        assert!(!empty_path.exists());

        let leftover_temps: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read tempdir")
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.contains(".krakozhia-archive-"))
            .collect();
        assert!(
            leftover_temps.is_empty(),
            "leftover temps: {leftover_temps:?}"
        );
    }
}
