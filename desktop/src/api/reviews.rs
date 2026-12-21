use std::time::Duration;

use crate::pb;
use crate::pb::watch_review_events_response::Payload as WatchPayload;

use super::client::{
    DEFAULT_INITIAL_BACKOFF, GrpcClient, STREAM_HEALTHY_RESET_AFTER, SYNC_BRANCH_RPC_TIMEOUT,
    StreamFrame, StreamSubscription, review_client, rpc_request, rpc_request_with_timeout,
    tutorial_client,
};

pub(crate) fn proto_enum<E: TryFrom<i32> + Default>(raw: i32) -> E {
    E::try_from(raw).unwrap_or_default()
}

pub(crate) fn ts_seconds(ts: Option<prost_types::Timestamp>) -> Option<i64> {
    ts.map(|t| t.seconds)
}

/// Optional code excerpt attached to findings, comments, why-notes, or diagram nodes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeReference {
    pub file_path: String,
    pub symbol: String,
    pub start_line: i32,
    pub end_line: i32,
    pub snippet: String,
}

impl From<pb::CodeReference> for CodeReference {
    fn from(r: pb::CodeReference) -> Self {
        Self {
            file_path: r.file_path,
            symbol: r.symbol,
            start_line: r.start_line,
            end_line: r.end_line,
            snippet: r.snippet,
        }
    }
}

impl From<CodeReference> for pb::CodeReference {
    fn from(r: CodeReference) -> Self {
        Self {
            file_path: r.file_path,
            symbol: r.symbol,
            start_line: r.start_line,
            end_line: r.end_line,
            snippet: r.snippet,
        }
    }
}

/// Visual grouping container for structured architecture diagrams.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewDiagramGroup {
    pub id: String,
    pub title: String,
    pub tone: String,
}

impl From<pb::ReviewDiagramGroup> for ReviewDiagramGroup {
    fn from(g: pb::ReviewDiagramGroup) -> Self {
        Self {
            id: g.id,
            title: g.title,
            tone: g.tone,
        }
    }
}

/// Clickable node rendered in the structured `ReviewDiagram` DAG.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewDiagramNode {
    pub id: String,
    pub group: String,
    pub label: String,
    pub detail: String,
    pub role: String,
    pub references: Vec<CodeReference>,
}

impl From<pb::ReviewDiagramNode> for ReviewDiagramNode {
    fn from(n: pb::ReviewDiagramNode) -> Self {
        Self {
            id: n.id,
            group: n.group,
            label: n.label,
            detail: n.detail,
            role: n.role,
            references: n.references.into_iter().map(Into::into).collect(),
        }
    }
}

/// Directed edge between two `ReviewDiagramNode` IDs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewDiagramEdge {
    pub from: String,
    pub to: String,
    pub label: String,
    pub style: String,
}

impl From<pb::ReviewDiagramEdge> for ReviewDiagramEdge {
    fn from(e: pb::ReviewDiagramEdge) -> Self {
        Self {
            from: e.from,
            to: e.to,
            label: e.label,
            style: e.style,
        }
    }
}

/// Structured architecture diagram attached to a review revision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewDiagram {
    pub title: String,
    pub subtitle: String,
    pub direction: String,
    pub groups: Vec<ReviewDiagramGroup>,
    pub nodes: Vec<ReviewDiagramNode>,
    pub edges: Vec<ReviewDiagramEdge>,
}

impl From<pb::ReviewDiagram> for ReviewDiagram {
    fn from(d: pb::ReviewDiagram) -> Self {
        Self {
            title: d.title,
            subtitle: d.subtitle,
            direction: d.direction,
            groups: d.groups.into_iter().map(Into::into).collect(),
            nodes: d.nodes.into_iter().map(Into::into).collect(),
            edges: d.edges.into_iter().map(Into::into).collect(),
        }
    }
}

/// Compact audit progress summary displayed in the Reviews inbox.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewAuditSummary {
    pub audit_id: String,
    pub revision: i32,
    pub status: pb::AuditStatus,
    pub total_reviewers: i32,
    pub done_reviewers: i32,
    pub failed_reviewers: i32,
    pub total_findings: i32,
    pub confirmed_count: i32,
    pub dismissed_count: i32,
    pub approved_fix_count: i32,
    pub fixed_count: i32,
}

impl From<pb::ReviewAuditSummary> for ReviewAuditSummary {
    fn from(s: pb::ReviewAuditSummary) -> Self {
        Self {
            audit_id: s.audit_id,
            revision: s.revision,
            status: proto_enum(s.status),
            total_reviewers: s.total_reviewers,
            done_reviewers: s.done_reviewers,
            failed_reviewers: s.failed_reviewers,
            total_findings: s.total_findings,
            confirmed_count: s.confirmed_count,
            dismissed_count: s.dismissed_count,
            approved_fix_count: s.approved_fix_count,
            fixed_count: s.fixed_count,
        }
    }
}

/// Core code review record returned across `ReviewService`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewInfo {
    pub id: String,
    pub project: String,
    pub repo_full_name: String,
    pub title: String,
    pub branch: String,
    pub base_ref: String,
    pub base_sha: String,
    pub design_doc_id: String,
    pub status: pb::ReviewStatus,
    pub current_revision: i32,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub updated_at_nanos: i32,
}

impl From<pb::Review> for ReviewInfo {
    fn from(r: pb::Review) -> Self {
        let updated_at_nanos = r.updated_at.as_ref().map_or(0, |ts| ts.nanos);
        Self {
            id: r.id,
            project: r.project,
            repo_full_name: r.repo_full_name,
            title: r.title,
            branch: r.branch,
            base_ref: r.base_ref,
            base_sha: r.base_sha,
            design_doc_id: r.design_doc_id,
            status: proto_enum(r.status),
            current_revision: r.current_revision,
            created_at: ts_seconds(r.created_at),
            updated_at: ts_seconds(r.updated_at),
            updated_at_nanos,
        }
    }
}

/// Row returned by `ReviewService.ListReviews`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewSummary {
    pub url: String,
    pub review: ReviewInfo,
    pub file_count: i32,
    pub added_lines: i32,
    pub deleted_lines: i32,
    pub open_comment_count: i32,
    pub latest_revision_status: pb::RevisionStatus,
    pub audit_summary: Option<ReviewAuditSummary>,
}

impl From<pb::ReviewSummary> for ReviewSummary {
    fn from(s: pb::ReviewSummary) -> Self {
        Self {
            url: s.url,
            review: s.review.map(Into::into).unwrap_or_default(),
            file_count: s.file_count,
            added_lines: s.added_lines,
            deleted_lines: s.deleted_lines,
            open_comment_count: s.open_comment_count,
            latest_revision_status: proto_enum(s.latest_revision_status),
            audit_summary: s.audit_summary.map(Into::into),
        }
    }
}

/// Compact revision descriptor for revision and compare dropdown selectors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewRevisionInfo {
    pub revision: i32,
    pub head_sha: String,
    pub step_summary_md: String,
    pub status: pb::RevisionStatus,
    pub source_agent: String,
    pub created_at: Option<i64>,
}

impl From<pb::ReviewRevisionInfo> for ReviewRevisionInfo {
    fn from(r: pb::ReviewRevisionInfo) -> Self {
        Self {
            revision: r.revision,
            head_sha: r.head_sha,
            step_summary_md: r.step_summary_md,
            status: proto_enum(r.status),
            source_agent: r.source_agent,
            created_at: ts_seconds(r.created_at),
        }
    }
}

/// Executed check result reported in a review revision's overview notes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewTestEntry {
    pub command: String,
    pub scope: String,
    pub passed: bool,
    pub summary: String,
}

impl From<pb::ReviewTestEntry> for ReviewTestEntry {
    fn from(t: pb::ReviewTestEntry) -> Self {
        Self {
            command: t.command,
            scope: t.scope,
            passed: t.passed,
            summary: t.summary,
        }
    }
}

/// Full metadata and agent-authored notes for one review revision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewRevision {
    pub review_id: String,
    pub revision: i32,
    pub head_sha: String,
    pub summary_md: String,
    pub step_summary_md: String,
    pub tests: Vec<ReviewTestEntry>,
    pub reading_order: Vec<String>,
    pub diagram: Option<ReviewDiagram>,
    pub diagram_mermaid: String,
    pub guidance_from_revision: i32,
    pub snapshot_origin: pb::SnapshotOrigin,
    pub status: pb::RevisionStatus,
    pub source_agent: String,
    pub created_at: Option<i64>,
}

impl From<pb::ReviewRevision> for ReviewRevision {
    fn from(r: pb::ReviewRevision) -> Self {
        Self {
            review_id: r.review_id,
            revision: r.revision,
            head_sha: r.head_sha,
            summary_md: r.summary_md,
            step_summary_md: r.step_summary_md,
            tests: r.tests.into_iter().map(Into::into).collect(),
            reading_order: r.reading_order,
            diagram: r.diagram.map(Into::into),
            diagram_mermaid: r.diagram_mermaid,
            guidance_from_revision: r.guidance_from_revision,
            snapshot_origin: proto_enum(r.snapshot_origin),
            status: proto_enum(r.status),
            source_agent: r.source_agent,
            created_at: ts_seconds(r.created_at),
        }
    }
}

/// Linked design document snapshot rendered inside the Review Overview tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewDesignDoc {
    pub id: String,
    pub title: String,
    pub current_revision: i32,
    pub revision: i32,
    pub content_md: String,
}

impl From<pb::Document> for ReviewDesignDoc {
    fn from(d: pb::Document) -> Self {
        Self {
            id: d.id,
            title: d.title,
            current_revision: d.current_revision,
            revision: d.revision,
            content_md: d.content_md,
        }
    }
}

/// File entry returned when requesting `FILES_MODE_METADATA`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewFileMeta {
    pub id: i64,
    pub review_id: String,
    pub revision: i32,
    pub path: String,
    pub old_path: String,
    pub change_type: pb::FileChangeType,
    pub language: String,
    pub added_lines: i32,
    pub deleted_lines: i32,
    pub before_sha: String,
    pub after_sha: String,
    pub omitted_reason: String,
    pub viewed: bool,
}

impl From<pb::ReviewFileMeta> for ReviewFileMeta {
    fn from(f: pb::ReviewFileMeta) -> Self {
        Self {
            id: f.id,
            review_id: f.review_id,
            revision: f.revision,
            path: f.path,
            old_path: f.old_path,
            change_type: proto_enum(f.change_type),
            language: f.language,
            added_lines: f.added_lines,
            deleted_lines: f.deleted_lines,
            before_sha: f.before_sha,
            after_sha: f.after_sha,
            omitted_reason: f.omitted_reason,
            viewed: f.viewed,
        }
    }
}

/// Lazy-loaded file contents and unified patch returned by `GetReviewFile`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewFile {
    pub id: i64,
    pub review_id: String,
    pub revision: i32,
    pub path: String,
    pub old_path: String,
    pub change_type: pb::FileChangeType,
    pub language: String,
    pub added_lines: i32,
    pub deleted_lines: i32,
    pub before_content: String,
    pub after_content: String,
    pub before_sha: String,
    pub after_sha: String,
    pub unified_diff: String,
    pub omitted_reason: String,
    pub viewed: bool,
}

impl From<pb::ReviewFile> for ReviewFile {
    fn from(f: pb::ReviewFile) -> Self {
        Self {
            id: f.id,
            review_id: f.review_id,
            revision: f.revision,
            path: f.path,
            old_path: f.old_path,
            change_type: proto_enum(f.change_type),
            language: f.language,
            added_lines: f.added_lines,
            deleted_lines: f.deleted_lines,
            before_content: f.before_content,
            after_content: f.after_content,
            before_sha: f.before_sha,
            after_sha: f.after_sha,
            unified_diff: f.unified_diff,
            omitted_reason: f.omitted_reason,
            viewed: f.viewed,
        }
    }
}

/// Inter-revision file diff contents returned by `CompareReviewFile`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompareFileResult {
    pub path: String,
    pub old_path: String,
    pub change_type: pb::FileChangeType,
    pub language: String,
    pub before_content: String,
    pub after_content: String,
    pub omitted_reason: String,
    pub unchanged: bool,
}

impl From<pb::CompareReviewFileResponse> for CompareFileResult {
    fn from(r: pb::CompareReviewFileResponse) -> Self {
        Self {
            path: r.path,
            old_path: r.old_path,
            change_type: proto_enum(r.change_type),
            language: r.language,
            before_content: r.before_content,
            after_content: r.after_content,
            omitted_reason: r.omitted_reason,
            unchanged: r.unchanged,
        }
    }
}

/// Inline comment record on a review revision or general discussion thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewComment {
    pub id: i64,
    pub review_id: String,
    pub revision: i32,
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

impl From<pb::ReviewComment> for ReviewComment {
    fn from(c: pb::ReviewComment) -> Self {
        Self {
            id: c.id,
            review_id: c.review_id,
            revision: c.revision,
            parent_id: c.parent_id,
            file_path: c.file_path,
            side: proto_enum(c.side),
            start_line: c.start_line,
            end_line: c.end_line,
            code_snippet: c.code_snippet,
            author: proto_enum(c.author),
            body: c.body,
            status: proto_enum(c.status),
            references: c.references.into_iter().map(Into::into).collect(),
            created_at: ts_seconds(c.created_at),
            updated_at: ts_seconds(c.updated_at),
        }
    }
}

/// Grouped root comment and its single-level replies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewCommentThread {
    pub root: ReviewComment,
    pub replies: Vec<ReviewComment>,
}

impl From<pb::ReviewCommentThread> for ReviewCommentThread {
    fn from(t: pb::ReviewCommentThread) -> Self {
        Self {
            root: t.root.map(Into::into).unwrap_or_default(),
            replies: t.replies.into_iter().map(Into::into).collect(),
        }
    }
}

/// Directed edge in a Review Graph execution DAG.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewGraphEdge {
    pub from_node: String,
    pub to_node: String,
    pub label: String,
    pub style: String,
}

impl From<pb::ReviewGraphEdge> for ReviewGraphEdge {
    fn from(e: pb::ReviewGraphEdge) -> Self {
        Self {
            from_node: e.from_node,
            to_node: e.to_node,
            label: e.label,
            style: e.style,
        }
    }
}

/// Top-level Temporal audit metadata for a review revision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewAudit {
    pub id: String,
    pub review_id: String,
    pub revision: i32,
    pub mode: pb::AuditMode,
    pub base_revision: i32,
    pub workflow_id: String,
    pub workflow_run_id: String,
    pub status: pb::AuditStatus,
    pub triage_summary_md: String,
    pub error_message: String,
    pub graph_edges: Vec<ReviewGraphEdge>,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl From<pb::ReviewAudit> for ReviewAudit {
    fn from(a: pb::ReviewAudit) -> Self {
        Self {
            id: a.id,
            review_id: a.review_id,
            revision: a.revision,
            mode: proto_enum(a.mode),
            base_revision: a.base_revision,
            workflow_id: a.workflow_id,
            workflow_run_id: a.workflow_run_id,
            status: proto_enum(a.status),
            triage_summary_md: a.triage_summary_md,
            error_message: a.error_message,
            graph_edges: a.graph_edges.into_iter().map(Into::into).collect(),
            created_at: ts_seconds(a.created_at),
            updated_at: ts_seconds(a.updated_at),
        }
    }
}

/// Single reviewer or Review Graph node run status inside an audit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewAuditRun {
    pub id: i64,
    pub audit_id: String,
    pub reviewer: String,
    pub node_key: String,
    pub node_kind: String,
    pub label: String,
    pub model: String,
    pub reasoning_effort: String,
    pub assigned_skills: Vec<String>,
    pub raw_finding_count: i32,
    pub skip_reason: String,
    pub status: pb::AuditRunStatus,
    pub stage_message: String,
    pub session_id: String,
    pub summary_md: String,
    pub error_message: String,
    pub has_prompt: bool,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl ReviewAuditRun {
    /// Returns the trimmed `node_key`, falling back to `reviewer` for legacy runs.
    pub fn effective_node_key(&self) -> &str {
        let key = self.node_key.trim();
        if key.is_empty() {
            self.reviewer.trim()
        } else {
            key
        }
    }

    /// Returns the trimmed display `label`, falling back to `effective_node_key`.
    pub fn display_label(&self) -> &str {
        let lbl = self.label.trim();
        if lbl.is_empty() {
            self.effective_node_key()
        } else {
            lbl
        }
    }

    /// Returns true when the backend accepts retries for this node kind and key.
    pub fn is_retryable_node(&self) -> bool {
        !matches!(self.node_kind.as_str(), "gate" | "planner")
            && !matches!(self.effective_node_key(), "gate" | "planner")
    }

    /// Returns true when this run can be retried in the given audit lifecycle state.
    pub fn can_retry_in_audit(&self, audit_status: pb::AuditStatus) -> bool {
        matches!(
            audit_status,
            pb::AuditStatus::AwaitingTriage
                | pb::AuditStatus::AwaitingHuman
                | pb::AuditStatus::Failed
        ) && self.status == pb::AuditRunStatus::Failed
            && self.is_retryable_node()
    }

    /// Returns true when clicking this node should open `Findings` filtered to it.
    pub fn can_filter_findings(&self) -> bool {
        self.status == pb::AuditRunStatus::Completed
            && matches!(self.node_kind.as_str(), "reviewer" | "specialist" | "")
            && !matches!(
                self.effective_node_key(),
                "gate" | "planner" | "synthesizer"
            )
    }
}

impl From<pb::ReviewAuditRun> for ReviewAuditRun {
    fn from(r: pb::ReviewAuditRun) -> Self {
        Self {
            id: r.id,
            audit_id: r.audit_id,
            reviewer: r.reviewer,
            node_key: r.node_key,
            node_kind: r.node_kind,
            label: r.label,
            model: r.model,
            reasoning_effort: r.reasoning_effort,
            assigned_skills: r.assigned_skills,
            raw_finding_count: r.raw_finding_count,
            skip_reason: r.skip_reason,
            status: proto_enum(r.status),
            stage_message: r.stage_message,
            session_id: r.session_id,
            summary_md: r.summary_md,
            error_message: r.error_message,
            has_prompt: r.has_prompt,
            started_at: ts_seconds(r.started_at),
            finished_at: ts_seconds(r.finished_at),
            updated_at: ts_seconds(r.updated_at),
        }
    }
}

/// Threaded Q&A or rebuttal message attached to a `ReviewFinding`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewFindingMessage {
    pub id: i64,
    pub finding_id: i64,
    pub reply_to_message_id: i64,
    pub author: pb::FindingMessageAuthor,
    pub reviewer: String,
    pub stance: pb::FindingStance,
    pub body_md: String,
    pub references: Vec<CodeReference>,
    pub created_at: Option<i64>,
}

impl From<pb::ReviewFindingMessage> for ReviewFindingMessage {
    fn from(m: pb::ReviewFindingMessage) -> Self {
        Self {
            id: m.id,
            finding_id: m.finding_id,
            reply_to_message_id: m.reply_to_message_id,
            author: proto_enum(m.author),
            reviewer: m.reviewer,
            stance: proto_enum(m.stance),
            body_md: m.body_md,
            references: m.references.into_iter().map(Into::into).collect(),
            created_at: ts_seconds(m.created_at),
        }
    }
}

/// AI reviewer finding with triage and human fix-queue state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewFinding {
    pub id: i64,
    pub audit_id: String,
    pub review_id: String,
    pub revision: i32,
    pub reviewer: String,
    pub node_key: String,
    pub found_by_nodes: Vec<String>,
    pub anchor_verified: Option<bool>,
    pub duplicate_of_id: Option<i64>,
    pub severity: pb::FindingSeverity,
    pub likelihood: pb::FindingLikelihood,
    pub category: pb::FindingCategory,
    pub file_path: String,
    pub side: pb::CommentSide,
    pub start_line: i32,
    pub end_line: i32,
    pub code_snippet: String,
    pub title: String,
    pub body_md: String,
    pub trigger_md: String,
    pub suggested_fix_md: String,
    pub references: Vec<CodeReference>,
    pub triage_status: pb::FindingTriageStatus,
    pub main_agent_note: String,
    pub main_agent_rebuttals: i32,
    pub human_decision: pb::FindingFixDecision,
    pub fixed_in_revision: i32,
    pub messages: Vec<ReviewFindingMessage>,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl ReviewFinding {
    /// Returns the trimmed `node_key`, falling back to `reviewer` for legacy findings.
    pub fn effective_node_key(&self) -> &str {
        let key = self.node_key.trim();
        if key.is_empty() {
            self.reviewer.trim()
        } else {
            key
        }
    }

    /// Returns true when the finding originates from `filter_node_key` or lists it in `found_by_nodes`.
    pub fn matches_node_filter(&self, filter_node_key: &str) -> bool {
        self.effective_node_key() == filter_node_key
            || self
                .found_by_nodes
                .iter()
                .any(|node| node.trim() == filter_node_key)
    }
}

impl From<pb::ReviewFinding> for ReviewFinding {
    fn from(f: pb::ReviewFinding) -> Self {
        Self {
            id: f.id,
            audit_id: f.audit_id,
            review_id: f.review_id,
            revision: f.revision,
            reviewer: f.reviewer,
            node_key: f.node_key,
            found_by_nodes: f.found_by_nodes,
            anchor_verified: f.anchor_verified,
            duplicate_of_id: f.duplicate_of_id,
            severity: proto_enum(f.severity),
            likelihood: proto_enum(f.likelihood),
            category: proto_enum(f.category),
            file_path: f.file_path,
            side: proto_enum(f.side),
            start_line: f.start_line,
            end_line: f.end_line,
            code_snippet: f.code_snippet,
            title: f.title,
            body_md: f.body_md,
            trigger_md: f.trigger_md,
            suggested_fix_md: f.suggested_fix_md,
            references: f.references.into_iter().map(Into::into).collect(),
            triage_status: proto_enum(f.triage_status),
            main_agent_note: f.main_agent_note,
            main_agent_rebuttals: f.main_agent_rebuttals,
            human_decision: proto_enum(f.human_decision),
            fixed_in_revision: f.fixed_in_revision,
            messages: f.messages.into_iter().map(Into::into).collect(),
            created_at: ts_seconds(f.created_at),
            updated_at: ts_seconds(f.updated_at),
        }
    }
}

/// Complete audit detail including runs, findings, and Temporal URL.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewAuditDetail {
    pub audit: ReviewAudit,
    pub runs: Vec<ReviewAuditRun>,
    pub findings: Vec<ReviewFinding>,
    pub workflow_url: String,
}

impl From<pb::ReviewAuditDetail> for ReviewAuditDetail {
    fn from(d: pb::ReviewAuditDetail) -> Self {
        Self {
            audit: d.audit.map(Into::into).unwrap_or_default(),
            runs: d.runs.into_iter().map(Into::into).collect(),
            findings: d.findings.into_iter().map(Into::into).collect(),
            workflow_url: d.workflow_url,
        }
    }
}

/// Context item injected into a reviewer prompt for the Prompts modal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InjectedContextItem {
    pub name: String,
    pub kind: String,
    pub description: String,
    pub content_md: String,
}

impl From<pb::InjectedContextItem> for InjectedContextItem {
    fn from(i: pb::InjectedContextItem) -> Self {
        Self {
            name: i.name,
            kind: i.kind,
            description: i.description,
            content_md: i.content_md,
        }
    }
}

/// Per-reviewer stored audit prompt and injected context list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewAuditRunPrompt {
    pub reviewer: String,
    pub status: pb::AuditRunStatus,
    pub prompt_md: String,
    pub injected_context: Vec<InjectedContextItem>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

impl From<pb::ReviewAuditRunPrompt> for ReviewAuditRunPrompt {
    fn from(p: pb::ReviewAuditRunPrompt) -> Self {
        Self {
            reviewer: p.reviewer,
            status: proto_enum(p.status),
            prompt_md: p.prompt_md,
            injected_context: p.injected_context.into_iter().map(Into::into).collect(),
            started_at: ts_seconds(p.started_at),
            finished_at: ts_seconds(p.finished_at),
        }
    }
}

/// Full review workbench state returned by `ReviewService.GetReview`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewDetail {
    pub url: String,
    pub audit_workflow_url: String,
    pub agent_online: bool,
    pub review: ReviewInfo,
    pub design_doc: Option<ReviewDesignDoc>,
    pub revisions: Vec<ReviewRevisionInfo>,
    pub revision: ReviewRevision,
    pub files_meta: Vec<ReviewFileMeta>,
    pub compare_files_meta: Vec<ReviewFileMeta>,
    pub comments: Vec<ReviewCommentThread>,
    pub latest_audit: Option<ReviewAuditDetail>,
}

impl From<pb::GetReviewResponse> for ReviewDetail {
    fn from(r: pb::GetReviewResponse) -> Self {
        let mut files_meta: Vec<ReviewFileMeta> =
            r.files_meta.into_iter().map(Into::into).collect();
        if files_meta.is_empty() && !r.files.is_empty() {
            files_meta = r
                .files
                .into_iter()
                .map(|f| ReviewFileMeta {
                    id: f.id,
                    review_id: f.review_id,
                    revision: f.revision,
                    path: f.path,
                    old_path: f.old_path,
                    change_type: proto_enum(f.change_type),
                    language: f.language,
                    added_lines: f.added_lines,
                    deleted_lines: f.deleted_lines,
                    before_sha: f.before_sha,
                    after_sha: f.after_sha,
                    omitted_reason: f.omitted_reason,
                    viewed: f.viewed,
                })
                .collect();
        }
        Self {
            url: r.url,
            audit_workflow_url: r.audit_workflow_url,
            agent_online: r.agent_online,
            review: r.review.map(Into::into).unwrap_or_default(),
            design_doc: r.design_doc.map(Into::into),
            revisions: r.revisions.into_iter().map(Into::into).collect(),
            revision: r.revision.map(Into::into).unwrap_or_default(),
            files_meta,
            compare_files_meta: r.compare_files_meta.into_iter().map(Into::into).collect(),
            comments: r.comments.into_iter().map(Into::into).collect(),
            latest_audit: r.latest_audit.map(Into::into),
        }
    }
}

/// Initial state snapshot emitted when subscribing to `WatchReviewEvents`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewInitialState {
    pub review_id: String,
    pub review_status: pb::ReviewStatus,
    pub current_revision: i32,
    pub agent_status: pb::AgentPresenceStatus,
    pub watchers: i32,
    pub replying_comment_id: i64,
}

impl From<pb::ReviewInitialState> for ReviewInitialState {
    fn from(s: pb::ReviewInitialState) -> Self {
        Self {
            review_id: s.review_id,
            review_status: proto_enum(s.review_status),
            current_revision: s.current_revision,
            agent_status: proto_enum(s.agent_status),
            watchers: s.watchers,
            replying_comment_id: s.replying_comment_id,
        }
    }
}

/// Live review stream event emitted after initial state sync.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewStreamEvent {
    pub event: String,
    pub review_id: String,
    pub revision: i32,
    pub status: String,
    pub audit_id: String,
    pub audit_status: String,
    pub finding_id: i64,
    pub comment: Option<ReviewComment>,
    pub file_id: i64,
    pub viewed: Option<bool>,
    pub agent_status: pb::AgentPresenceStatus,
    pub watchers: i32,
    pub replying_comment_id: i64,
    pub audit_detail: Option<ReviewAuditDetail>,
    pub review_summary: Option<ReviewSummary>,
}

impl From<pb::ReviewEvent> for ReviewStreamEvent {
    fn from(e: pb::ReviewEvent) -> Self {
        Self {
            event: e.event,
            review_id: e.review_id,
            revision: e.revision,
            status: e.status,
            audit_id: e.audit_id,
            audit_status: e.audit_status,
            finding_id: e.finding_id,
            comment: e.comment.map(Into::into),
            file_id: e.file_id,
            viewed: e.viewed,
            agent_status: proto_enum(e.agent_status),
            watchers: e.watchers,
            replying_comment_id: e.replying_comment_id,
            audit_detail: e.audit_detail.map(Into::into),
            review_summary: e.review_summary.map(Into::into),
        }
    }
}

/// Typed item delivered on `ReviewEventSubscription`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewStreamItem {
    InitialState(ReviewInitialState),
    Event(Box<ReviewStreamEvent>),
}

/// Owns a `WatchReviewEvents` stream task and aborts it on drop.
pub type ReviewEventSubscription = StreamSubscription<ReviewStreamItem>;

/// Parameters for `ReviewService.ListReviews`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListReviewsFilter {
    pub project: String,
    pub status: pb::ReviewStatus,
    pub all_statuses: bool,
    pub limit: i32,
}

/// Parameters for `ReviewService.GetReview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetReviewParams {
    pub review_id: String,
    pub revision: i32,
    pub files_mode: pb::FilesMode,
    pub compare_revision: i32,
}

impl GetReviewParams {
    /// Creates metadata-mode `GetReview` parameters matching lazy diff loading.
    pub fn metadata(review_id: impl Into<String>, revision: i32, compare_revision: i32) -> Self {
        Self {
            review_id: review_id.into(),
            revision,
            files_mode: pb::FilesMode::Metadata,
            compare_revision,
        }
    }
}

/// Parameters for `ReviewService.CompareReviewFile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareReviewFileParams {
    pub review_id: String,
    pub base_revision: i32,
    pub head_revision: i32,
    pub path: String,
}

/// Parameters for `ReviewService.CreateReviewComment`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateReviewCommentParams {
    pub review_id: String,
    pub revision: i32,
    pub parent_id: Option<i64>,
    pub file_path: String,
    pub side: pb::CommentSide,
    pub start_line: i32,
    pub end_line: i32,
    pub code_snippet: String,
    pub body: String,
    pub references: Vec<CodeReference>,
}

/// Parameters for `ReviewService.StartReviewAudit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartReviewAuditParams {
    pub review_id: String,
    pub revision: i32,
    pub mode: pb::AuditMode,
    pub base_revision: i32,
    pub reviewers: Vec<String>,
}

/// Parameters for `ReviewService.SubmitReviewFixPlan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitFixPlanParams {
    pub review_id: String,
    pub audit_id: String,
    pub approved_finding_ids: Vec<i64>,
    pub use_queued: bool,
}

/// Result returned by `ReviewService.SyncReviewBranch`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncBranchResult {
    pub review_id: String,
    pub revision: i32,
    pub head_sha: String,
    pub base_sha: String,
    pub status: pb::ReviewStatus,
    pub synced: bool,
    pub up_to_date: bool,
    pub commit_count: i32,
    pub message: String,
    pub url: String,
}

impl From<pb::SyncReviewBranchResponse> for SyncBranchResult {
    fn from(r: pb::SyncReviewBranchResponse) -> Self {
        Self {
            review_id: r.review_id,
            revision: r.revision,
            head_sha: r.head_sha,
            base_sha: r.base_sha,
            status: proto_enum(r.status),
            synced: r.synced,
            up_to_date: r.up_to_date,
            commit_count: r.commit_count,
            message: r.message,
            url: r.url,
        }
    }
}

/// Result returned by `TutorialService.RequestTutorialFromReview`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreatedTutorial {
    pub id: String,
    pub title: String,
    pub url: String,
}

/// Returns true when an audit status blocks approving the review.
pub fn is_blocking_audit_status(status: pb::AuditStatus) -> bool {
    matches!(
        status,
        pb::AuditStatus::Queued
            | pb::AuditStatus::Reviewing
            | pb::AuditStatus::AwaitingTriage
            | pb::AuditStatus::RebuttalRunning
    )
}

/// Returns true when an audit has reached a terminal state.
pub fn is_terminal_audit_status(status: pb::AuditStatus) -> bool {
    matches!(
        status,
        pb::AuditStatus::Completed | pb::AuditStatus::Failed | pb::AuditStatus::Cancelled
    )
}

/// Returns true when the human reviewer can interact with the fix queue bar.
pub fn can_interact_with_fix_queue(
    review_status: pb::ReviewStatus,
    audit_status: pb::AuditStatus,
    eligible_count: usize,
    agent_online: bool,
) -> bool {
    if eligible_count == 0
        || matches!(
            review_status,
            pb::ReviewStatus::Approved | pb::ReviewStatus::Archived
        )
    {
        return false;
    }
    audit_status == pb::AuditStatus::AwaitingHuman
        || (audit_status == pb::AuditStatus::AwaitingTriage && !agent_online)
}

/// Returns true when a finding is eligible and active in the main Findings / Changes list.
pub fn is_actionable_finding(finding: &ReviewFinding) -> bool {
    finding.duplicate_of_id.is_none()
        && finding.fixed_in_revision == 0
        && (finding.triage_status != pb::FindingTriageStatus::Dismissed
            || finding.human_decision == pb::FindingFixDecision::Approved)
}

struct CalendarDate {
    year: i64,
    month: u32,
    day: u32,
}

// Howard Hinnant's Euclidean civil-from-days algorithm avoids external date crates.
fn civil_from_days(z: i64) -> CalendarDate {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let mut y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    CalendarDate {
        year: y,
        month: m as u32,
        day: d as u32,
    }
}

/// Formats an optional Unix timestamp into relative age (`just now`, `Nm ago`, `Nh ago`, `Nd ago`, or `YYYY-MM-DD`).
pub fn relative_time_label(epoch_secs: Option<i64>, now_epoch_secs: i64) -> String {
    let Some(ts) = epoch_secs.filter(|&v| v > 0) else {
        return "-".to_string();
    };
    let diff = (now_epoch_secs - ts).max(0);
    if diff < 60 {
        return "just now".to_string();
    }
    if diff < 3600 {
        return format!("{}m ago", diff / 60);
    }
    if diff < 86_400 {
        return format!("{}h ago", diff / 3600);
    }
    if diff < 7 * 86_400 {
        return format!("{}d ago", diff / 86_400);
    }
    let date = civil_from_days(ts.div_euclid(86_400));
    format!("{:04}-{:02}-{:02}", date.year, date.month, date.day)
}

impl GrpcClient {
    /// Lists code reviews filtered by project and status.
    pub fn list_reviews(
        &self,
        filter: ListReviewsFilter,
    ) -> super::client::RpcCall<Vec<ReviewSummary>> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .list_reviews(rpc_request(pb::ListReviewsRequest {
                    project: filter.project,
                    status: filter.status as i32,
                    all_statuses: filter.all_statuses,
                    limit: filter.limit,
                }))
                .await?
                .into_inner();
            Ok(resp.reviews.into_iter().map(Into::into).collect())
        })
    }

    /// Fetches a review revision in metadata or full mode with optional compare revision.
    pub fn get_review(&self, params: GetReviewParams) -> super::client::RpcCall<ReviewDetail> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .get_review(rpc_request(pb::GetReviewRequest {
                    review_id: params.review_id,
                    revision: params.revision,
                    files_mode: params.files_mode as i32,
                    compare_revision: params.compare_revision,
                }))
                .await?
                .into_inner();
            Ok(ReviewDetail::from(resp))
        })
    }

    /// Fetches one lazy-loaded file snapshot by `file_id`.
    pub fn get_review_file(
        &self,
        review_id: String,
        file_id: i64,
    ) -> super::client::RpcCall<ReviewFile> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .get_review_file(rpc_request(pb::GetReviewFileRequest { review_id, file_id }))
                .await?
                .into_inner();
            Ok(resp.file.map(Into::into).unwrap_or_default())
        })
    }

    /// Fetches inter-revision diff content between `base_revision` and `head_revision`.
    pub fn compare_review_file(
        &self,
        params: CompareReviewFileParams,
    ) -> super::client::RpcCall<CompareFileResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .compare_review_file(rpc_request(pb::CompareReviewFileRequest {
                    review_id: params.review_id,
                    base_revision: params.base_revision,
                    head_revision: params.head_revision,
                    path: params.path,
                }))
                .await?
                .into_inner();
            Ok(CompareFileResult::from(resp))
        })
    }

    /// Updates a file's viewed checkmark for the current revision.
    pub fn set_review_file_viewed(
        &self,
        review_id: String,
        file_id: i64,
        viewed: bool,
    ) -> super::client::RpcCall<bool> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .set_review_file_viewed(rpc_request(pb::SetReviewFileViewedRequest {
                    review_id,
                    file_id,
                    viewed,
                }))
                .await?
                .into_inner();
            Ok(resp.viewed)
        })
    }

    /// Updates overall review status (`Open`, `Approved`, `Archived`, etc.).
    pub fn update_review_status(
        &self,
        review_id: String,
        status: pb::ReviewStatus,
        expected_revision: i32,
    ) -> super::client::RpcCall<ReviewInfo> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .update_review_status(rpc_request(pb::UpdateReviewStatusRequest {
                    review_id,
                    status: status as i32,
                    expected_revision,
                }))
                .await?
                .into_inner();
            Ok(resp.review.map(Into::into).unwrap_or_default())
        })
    }

    /// Deletes a review permanently.
    pub fn delete_review(&self, review_id: String) -> super::client::RpcCall<String> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .delete_review(rpc_request(pb::DeleteReviewRequest { review_id }))
                .await?
                .into_inner();
            Ok(resp.deleted)
        })
    }

    /// Syncs a GitHub branch review to latest upstream commits.
    pub fn sync_review_branch(
        &self,
        review_id: String,
    ) -> super::client::RpcCall<SyncBranchResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .sync_review_branch(rpc_request_with_timeout(
                    pb::SyncReviewBranchRequest { review_id },
                    SYNC_BRANCH_RPC_TIMEOUT,
                ))
                .await?
                .into_inner();
            Ok(SyncBranchResult::from(resp))
        })
    }

    /// Posts a new review comment or reply.
    pub fn create_review_comment(
        &self,
        params: CreateReviewCommentParams,
    ) -> super::client::RpcCall<ReviewComment> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .create_review_comment(rpc_request(pb::CreateReviewCommentRequest {
                    review_id: params.review_id,
                    revision: params.revision,
                    parent_id: params.parent_id,
                    file_path: params.file_path,
                    side: params.side as i32,
                    start_line: params.start_line,
                    end_line: params.end_line,
                    code_snippet: params.code_snippet,
                    body: params.body,
                    references: params.references.into_iter().map(Into::into).collect(),
                }))
                .await?
                .into_inner();
            Ok(resp.comment.map(Into::into).unwrap_or_default())
        })
    }

    /// Resolves or reopens a root review comment thread.
    pub fn update_review_comment_status(
        &self,
        review_id: String,
        comment_id: i64,
        status: pb::CommentStatus,
    ) -> super::client::RpcCall<ReviewComment> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .update_review_comment_status(rpc_request(pb::UpdateReviewCommentStatusRequest {
                    review_id,
                    comment_id,
                    status: status as i32,
                }))
                .await?
                .into_inner();
            Ok(resp.comment.map(Into::into).unwrap_or_default())
        })
    }

    /// Starts a new full or delta multi-agent Temporal audit.
    pub fn start_review_audit(
        &self,
        params: StartReviewAuditParams,
    ) -> super::client::RpcCall<ReviewAuditDetail> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .start_review_audit(rpc_request(pb::StartReviewAuditRequest {
                    review_id: params.review_id,
                    revision: params.revision,
                    mode: params.mode as i32,
                    base_revision: params.base_revision,
                    reviewers: params.reviewers,
                }))
                .await?
                .into_inner();
            Ok(resp.audit.map(Into::into).unwrap_or_default())
        })
    }

    /// Cancels an active Temporal review audit.
    pub fn cancel_review_audit(
        &self,
        review_id: String,
        audit_id: String,
        reason: String,
    ) -> super::client::RpcCall<ReviewAuditDetail> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .cancel_review_audit(rpc_request(pb::CancelReviewAuditRequest {
                    review_id,
                    audit_id,
                    reason,
                }))
                .await?
                .into_inner();
            Ok(resp.audit.map(Into::into).unwrap_or_default())
        })
    }

    /// Retries a single failed reviewer or Review Graph node run inside an audit.
    pub fn retry_review_audit_run(
        &self,
        review_id: String,
        audit_id: String,
        node_key: String,
        reviewer: String,
    ) -> super::client::RpcCall<ReviewAuditDetail> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .retry_review_audit_run(rpc_request(pb::RetryReviewAuditRunRequest {
                    review_id,
                    audit_id,
                    reviewer,
                    node_key,
                }))
                .await?
                .into_inner();
            Ok(resp.audit.map(Into::into).unwrap_or_default())
        })
    }

    /// Loads per-reviewer prompts and injected KB context for the Prompts modal.
    pub fn get_review_audit_prompts(
        &self,
        review_id: String,
        audit_id: String,
    ) -> super::client::RpcCall<Vec<ReviewAuditRunPrompt>> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .get_review_audit_prompts(rpc_request(pb::GetReviewAuditPromptsRequest {
                    review_id,
                    audit_id,
                }))
                .await?
                .into_inner();
            Ok(resp.prompts.into_iter().map(Into::into).collect())
        })
    }

    /// Dispatches a durable follow-up question to a finding's reviewer agent.
    pub fn ask_review_finding(
        &self,
        review_id: String,
        audit_id: String,
        finding_id: i64,
        body_md: String,
    ) -> super::client::RpcCall<ReviewAuditDetail> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .ask_review_finding(rpc_request(pb::AskReviewFindingRequest {
                    review_id,
                    audit_id,
                    finding_id,
                    body_md,
                }))
                .await?
                .into_inner();
            Ok(resp.audit.map(Into::into).unwrap_or_default())
        })
    }

    /// Persists a single finding's fix-queue decision (`Approved`, `Rejected`, or `Pending`).
    pub fn set_review_finding_decision(
        &self,
        review_id: String,
        audit_id: String,
        finding_id: i64,
        decision: pb::FindingFixDecision,
    ) -> super::client::RpcCall<ReviewAuditDetail> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .set_review_finding_decision(rpc_request(pb::SetReviewFindingDecisionRequest {
                    review_id,
                    audit_id,
                    finding_id,
                    decision: decision as i32,
                }))
                .await?
                .into_inner();
            Ok(resp.audit.map(Into::into).unwrap_or_default())
        })
    }

    /// Stages all confirmed findings into `Approved` fix-queue state.
    pub fn stage_confirmed_findings(
        &self,
        review_id: String,
        audit_id: String,
    ) -> super::client::RpcCall<ReviewAuditDetail> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .stage_confirmed_findings(rpc_request(pb::StageConfirmedFindingsRequest {
                    review_id,
                    audit_id,
                }))
                .await?
                .into_inner();
            Ok(resp.audit.map(Into::into).unwrap_or_default())
        })
    }

    /// Submits the fix queue (either queued findings or no fixes needed) to the coding agent.
    pub fn submit_review_fix_plan(
        &self,
        params: SubmitFixPlanParams,
    ) -> super::client::RpcCall<ReviewAuditDetail> {
        self.spawn_unary(move |conn| async move {
            let mut client = review_client(&conn);
            let resp = client
                .submit_review_fix_plan(rpc_request(pb::SubmitReviewFixPlanRequest {
                    review_id: params.review_id,
                    audit_id: params.audit_id,
                    approved_finding_ids: params.approved_finding_ids,
                    use_queued: params.use_queued,
                }))
                .await?
                .into_inner();
            Ok(resp.audit.map(Into::into).unwrap_or_default())
        })
    }

    /// Requests generation of a Learn the PR tutorial from a review (`Learn PR` modal).
    pub fn request_tutorial_from_review(
        &self,
        review_id: String,
        focus_prompt: String,
    ) -> super::client::RpcCall<CreatedTutorial> {
        self.spawn_unary(move |conn| async move {
            let mut client = tutorial_client(&conn);
            let resp = client
                .request_tutorial_from_review(rpc_request(pb::RequestTutorialFromReviewRequest {
                    review_id,
                    focus_prompt,
                }))
                .await?
                .into_inner();
            let tut = resp.tutorial.unwrap_or_default();
            Ok(CreatedTutorial {
                id: tut.id,
                title: tut.title,
                url: resp.url,
            })
        })
    }

    /// Subscribes as a viewer to `ReviewService.WatchReviewEvents` with reconnect backoff.
    pub fn watch_review_events(&self, review_id: String) -> ReviewEventSubscription {
        self.watch_review_events_with_backoff(
            review_id,
            DEFAULT_INITIAL_BACKOFF,
            STREAM_HEALTHY_RESET_AFTER,
        )
    }

    fn watch_review_events_with_backoff(
        &self,
        review_id: String,
        initial_backoff: Duration,
        healthy_reset_after: Duration,
    ) -> ReviewEventSubscription {
        self.spawn_watch_stream(
            64,
            initial_backoff,
            healthy_reset_after,
            "review event stream closed",
            move |conn| {
                let review_id = review_id.clone();
                async move {
                    let mut client = review_client(&conn);
                    let req = tonic::Request::new(pb::WatchReviewEventsRequest {
                        review_id,
                        role: pb::StreamRole::Viewer as i32,
                        after_comment: 0,
                        ignore_approved: false,
                        ignore_approved_revision: 0,
                    });
                    Ok(client.watch_review_events(req).await?.into_inner())
                }
            },
            |msg| match msg.payload {
                Some(WatchPayload::InitialState(init)) => {
                    StreamFrame::Item(ReviewStreamItem::InitialState(init.into()))
                }
                Some(WatchPayload::Event(ev)) => {
                    let is_deleted = ev.event == "review.deleted";
                    let item = ReviewStreamItem::Event(Box::new(ev.into()));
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
    use super::*;

    #[test]
    fn audit_and_fix_queue_guards_table() {
        struct BlockingCase {
            status: pb::AuditStatus,
            expected: bool,
        }
        let blocking_cases = [
            BlockingCase {
                status: pb::AuditStatus::Queued,
                expected: true,
            },
            BlockingCase {
                status: pb::AuditStatus::Reviewing,
                expected: true,
            },
            BlockingCase {
                status: pb::AuditStatus::AwaitingTriage,
                expected: true,
            },
            BlockingCase {
                status: pb::AuditStatus::RebuttalRunning,
                expected: true,
            },
            BlockingCase {
                status: pb::AuditStatus::AwaitingHuman,
                expected: false,
            },
            BlockingCase {
                status: pb::AuditStatus::Completed,
                expected: false,
            },
        ];
        for case in blocking_cases {
            assert_eq!(
                is_blocking_audit_status(case.status),
                case.expected,
                "blocking {:?}",
                case.status
            );
        }

        struct TerminalCase {
            status: pb::AuditStatus,
            expected: bool,
        }
        let terminal_cases = [
            TerminalCase {
                status: pb::AuditStatus::Completed,
                expected: true,
            },
            TerminalCase {
                status: pb::AuditStatus::Failed,
                expected: true,
            },
            TerminalCase {
                status: pb::AuditStatus::Cancelled,
                expected: true,
            },
            TerminalCase {
                status: pb::AuditStatus::AwaitingHuman,
                expected: false,
            },
        ];
        for case in terminal_cases {
            assert_eq!(
                is_terminal_audit_status(case.status),
                case.expected,
                "terminal {:?}",
                case.status
            );
        }

        struct FixQueueCase {
            name: &'static str,
            review_status: pb::ReviewStatus,
            audit_status: pb::AuditStatus,
            eligible_count: usize,
            agent_online: bool,
            expected: bool,
        }
        let queue_cases = [
            FixQueueCase {
                name: "awaiting_human open review with eligible finding",
                review_status: pb::ReviewStatus::Open,
                audit_status: pb::AuditStatus::AwaitingHuman,
                eligible_count: 2,
                agent_online: true,
                expected: true,
            },
            FixQueueCase {
                name: "awaiting_triage allowed when agent offline",
                review_status: pb::ReviewStatus::Open,
                audit_status: pb::AuditStatus::AwaitingTriage,
                eligible_count: 1,
                agent_online: false,
                expected: true,
            },
            FixQueueCase {
                name: "awaiting_triage blocked when agent online",
                review_status: pb::ReviewStatus::Open,
                audit_status: pb::AuditStatus::AwaitingTriage,
                eligible_count: 1,
                agent_online: true,
                expected: false,
            },
            FixQueueCase {
                name: "approved review blocks fix queue",
                review_status: pb::ReviewStatus::Approved,
                audit_status: pb::AuditStatus::AwaitingHuman,
                eligible_count: 2,
                agent_online: false,
                expected: false,
            },
            FixQueueCase {
                name: "zero eligible findings blocks fix queue",
                review_status: pb::ReviewStatus::Open,
                audit_status: pb::AuditStatus::AwaitingHuman,
                eligible_count: 0,
                agent_online: false,
                expected: false,
            },
        ];
        for case in queue_cases {
            assert_eq!(
                can_interact_with_fix_queue(
                    case.review_status,
                    case.audit_status,
                    case.eligible_count,
                    case.agent_online,
                ),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }
    }

    #[test]
    fn actionable_finding_and_relative_time_table() {
        struct ActionableCase {
            name: &'static str,
            finding: ReviewFinding,
            expected: bool,
        }
        let base = ReviewFinding {
            id: 1,
            triage_status: pb::FindingTriageStatus::Confirmed,
            ..Default::default()
        };
        let actionable_cases = [
            ActionableCase {
                name: "confirmed open finding",
                finding: base.clone(),
                expected: true,
            },
            ActionableCase {
                name: "duplicate excluded",
                finding: ReviewFinding {
                    duplicate_of_id: Some(1),
                    ..base.clone()
                },
                expected: false,
            },
            ActionableCase {
                name: "fixed finding excluded",
                finding: ReviewFinding {
                    fixed_in_revision: 2,
                    ..base.clone()
                },
                expected: false,
            },
            ActionableCase {
                name: "dismissed pending excluded",
                finding: ReviewFinding {
                    triage_status: pb::FindingTriageStatus::Dismissed,
                    human_decision: pb::FindingFixDecision::Pending,
                    ..base
                },
                expected: false,
            },
            ActionableCase {
                name: "dismissed but human approved stays actionable",
                finding: ReviewFinding {
                    id: 2,
                    triage_status: pb::FindingTriageStatus::Dismissed,
                    human_decision: pb::FindingFixDecision::Approved,
                    ..Default::default()
                },
                expected: true,
            },
        ];
        for case in actionable_cases {
            assert_eq!(
                is_actionable_finding(&case.finding),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }

        struct TimeCase {
            name: &'static str,
            ts: Option<i64>,
            now: i64,
            expected: &'static str,
        }
        // 2026-01-15T12:00:00Z = 1768478400
        let now = 1_768_478_400;
        let time_cases = [
            TimeCase {
                name: "missing timestamp",
                ts: None,
                now,
                expected: "-",
            },
            TimeCase {
                name: "zero timestamp",
                ts: Some(0),
                now,
                expected: "-",
            },
            TimeCase {
                name: "negative timestamp",
                ts: Some(-5),
                now,
                expected: "-",
            },
            TimeCase {
                name: "future timestamp",
                ts: Some(now + 120),
                now,
                expected: "just now",
            },
            TimeCase {
                name: "59s boundary",
                ts: Some(now - 59),
                now,
                expected: "just now",
            },
            TimeCase {
                name: "60s boundary",
                ts: Some(now - 60),
                now,
                expected: "1m ago",
            },
            TimeCase {
                name: "3600s boundary",
                ts: Some(now - 3600),
                now,
                expected: "1h ago",
            },
            TimeCase {
                name: "86400s boundary",
                ts: Some(now - 86_400),
                now,
                expected: "1d ago",
            },
            TimeCase {
                name: "7d boundary",
                ts: Some(now - 7 * 86_400),
                now,
                expected: "2026-01-08",
            },
            TimeCase {
                name: "leap day date",
                ts: Some(1_709_208_000), // 2024-02-29T12:00:00Z
                now,
                expected: "2024-02-29",
            },
        ];
        for case in time_cases {
            assert_eq!(
                relative_time_label(case.ts, case.now),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }
    }

    #[test]
    fn review_detail_falls_back_from_full_files_to_files_meta() {
        let proto_with_full_only = pb::GetReviewResponse {
            files: vec![pb::ReviewFile {
                id: 7,
                path: "src/main.rs".to_string(),
                change_type: pb::FileChangeType::Modified as i32,
                added_lines: 3,
                deleted_lines: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let converted = ReviewDetail::from(proto_with_full_only);
        assert_eq!(converted.files_meta.len(), 1);
        assert_eq!(converted.files_meta[0].id, 7);
        assert_eq!(converted.files_meta[0].path, "src/main.rs");
    }

    enum ScriptedAttempt {
        OpenErr(tonic::Status),
        Frames(Vec<Result<pb::WatchReviewEventsResponse, tonic::Status>>),
        DelayedFrames {
            frames: Vec<Result<pb::WatchReviewEventsResponse, tonic::Status>>,
            hold: Duration,
        },
    }

    struct ScriptedReviewSvc {
        attempts: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<ScriptedAttempt>>>,
        connects: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        sync_branch_timeouts: std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>,
        shutdown: tokio::sync::watch::Receiver<bool>,
    }

    #[tonic::async_trait]
    impl pb::review_service_server::ReviewService for ScriptedReviewSvc {
        async fn sync_review_branch(
            &self,
            request: tonic::Request<pb::SyncReviewBranchRequest>,
        ) -> Result<tonic::Response<pb::SyncReviewBranchResponse>, tonic::Status> {
            let header = request
                .metadata()
                .get("grpc-timeout")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            self.sync_branch_timeouts
                .lock()
                .expect("lock timeouts")
                .push(header);
            Ok(tonic::Response::new(pb::SyncReviewBranchResponse {
                review_id: request.into_inner().review_id,
                revision: 2,
                synced: true,
                up_to_date: true,
                ..Default::default()
            }))
        }

        async fn watch_review_events(
            &self,
            _request: tonic::Request<pb::WatchReviewEventsRequest>,
        ) -> Result<
            tonic::Response<tonic::codegen::BoxStream<pb::WatchReviewEventsResponse>>,
            tonic::Status,
        > {
            self.connects
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let next = self.attempts.lock().expect("lock attempts").pop_front();
            match next {
                Some(ScriptedAttempt::OpenErr(status)) => Err(status),
                Some(ScriptedAttempt::Frames(frames)) => {
                    let (tx, rx) = tokio::sync::mpsc::channel(16);
                    tokio::spawn(async move {
                        for frame in frames {
                            if tx.send(frame).await.is_err() {
                                break;
                            }
                        }
                    });
                    Ok(tonic::Response::new(Box::pin(
                        tokio_stream::wrappers::ReceiverStream::new(rx),
                    )))
                }
                Some(ScriptedAttempt::DelayedFrames { frames, hold }) => {
                    let (tx, rx) = tokio::sync::mpsc::channel(16);
                    tokio::spawn(async move {
                        for frame in frames {
                            if tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                        tokio::time::sleep(hold).await;
                    });
                    Ok(tonic::Response::new(Box::pin(
                        tokio_stream::wrappers::ReceiverStream::new(rx),
                    )))
                }
                None => {
                    let (tx, rx) = tokio::sync::mpsc::channel(1);
                    let mut shutdown = self.shutdown.clone();
                    tokio::spawn(async move {
                        let _keep_tx = tx;
                        let _ = shutdown.wait_for(|&stopped| stopped).await;
                    });
                    Ok(tonic::Response::new(Box::pin(
                        tokio_stream::wrappers::ReceiverStream::new(rx),
                    )))
                }
            }
        }
    }

    struct ScriptedReviewServer {
        addr: std::net::SocketAddr,
        connects: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        sync_branch_timeouts: std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>,
        shutdown_tx: tokio::sync::watch::Sender<bool>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl ScriptedReviewServer {
        fn start(attempts: Vec<ScriptedAttempt>) -> Self {
            let (addr_tx, addr_rx) = std::sync::mpsc::channel();
            let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
            let connects = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let connects_bg = std::sync::Arc::clone(&connects);
            let sync_branch_timeouts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let timeouts_bg = std::sync::Arc::clone(&sync_branch_timeouts);
            let queue = std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::VecDeque::from(attempts),
            ));

            let join = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build review stream test runtime");
                rt.block_on(async move {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                        .await
                        .expect("bind review stream test listener");
                    addr_tx
                        .send(listener.local_addr().expect("listener addr"))
                        .expect("send listener addr");
                    let incoming = tokio_stream::wrappers::TcpListenerStream::new(listener);
                    let svc = ScriptedReviewSvc {
                        attempts: queue,
                        connects: connects_bg,
                        sync_branch_timeouts: timeouts_bg,
                        shutdown: shutdown_rx.clone(),
                    };
                    let mut shutdown_srv = shutdown_rx;
                    let server = pb::review_service_server::ReviewServiceServer::new(svc)
                        .accept_compressed(tonic::codec::CompressionEncoding::Gzip)
                        .send_compressed(tonic::codec::CompressionEncoding::Gzip);
                    let _ = tonic::transport::Server::builder()
                        .add_service(server)
                        .serve_with_incoming_shutdown(incoming, async move {
                            let _ = shutdown_srv.wait_for(|&stopped| stopped).await;
                        })
                        .await;
                });
            });

            let addr = addr_rx.recv().expect("receive review stream test addr");
            Self {
                addr,
                connects,
                sync_branch_timeouts,
                shutdown_tx,
                join: Some(join),
            }
        }

        fn grpc_url(&self) -> String {
            format!("grpc://127.0.0.1:{}", self.addr.port())
        }
    }

    impl Drop for ScriptedReviewServer {
        fn drop(&mut self) {
            let _ = self.shutdown_tx.send(true);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn pb_initial_state(rev: i32) -> pb::WatchReviewEventsResponse {
        pb::WatchReviewEventsResponse {
            payload: Some(pb::watch_review_events_response::Payload::InitialState(
                pb::ReviewInitialState {
                    review_id: "rev_1".to_string(),
                    review_status: pb::ReviewStatus::Open as i32,
                    current_revision: rev,
                    agent_status: pb::AgentPresenceStatus::Listening as i32,
                    watchers: 1,
                    replying_comment_id: 0,
                },
            )),
        }
    }

    fn pb_review_event(event: &str) -> pb::WatchReviewEventsResponse {
        pb::WatchReviewEventsResponse {
            payload: Some(pb::watch_review_events_response::Payload::Event(
                pb::ReviewEvent {
                    event: event.to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 1,
                    ..Default::default()
                },
            )),
        }
    }

    #[gpui::test]
    async fn watch_review_events_backoff_skip_terminal_and_auth_failures(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::api::{ConnectionConfig, StreamEvent};

        cx.executor().allow_parking();

        // 1. Immediate EOF twice then InitialState + immediate drop keeps incrementing attempt 1->2->3.
        {
            let server = ScriptedReviewServer::start(vec![
                ScriptedAttempt::Frames(Vec::new()),
                ScriptedAttempt::Frames(Vec::new()),
                ScriptedAttempt::Frames(vec![Ok(pb_initial_state(1))]),
            ]);
            let client = GrpcClient::new().expect("create GrpcClient");
            client
                .configure(&ConnectionConfig {
                    grpc_url: server.grpc_url(),
                    token: "test-token".to_string(),
                })
                .expect("configure client");
            let sub = client.watch_review_events_with_backoff(
                "rev_1".to_string(),
                Duration::from_millis(20),
                STREAM_HEALTHY_RESET_AFTER,
            );
            let events = cx
                .spawn(async move |_| {
                    let mut out = Vec::new();
                    for _ in 0..5 {
                        out.push(sub.receiver.recv().await.expect("recv stream event"));
                    }
                    out
                })
                .await;
            assert!(matches!(
                events[0],
                StreamEvent::Reconnecting { attempt: 1, .. }
            ));
            assert!(matches!(
                events[1],
                StreamEvent::Reconnecting { attempt: 2, .. }
            ));
            assert_eq!(events[2], StreamEvent::Connected);
            assert!(matches!(
                events[3],
                StreamEvent::Item(ReviewStreamItem::InitialState(_))
            ));
            assert!(matches!(
                events[4],
                StreamEvent::Reconnecting { attempt: 3, .. }
            ));
        }

        // 2. Empty payload frames are skipped cleanly.
        {
            let server = ScriptedReviewServer::start(vec![ScriptedAttempt::Frames(vec![
                Ok(pb::WatchReviewEventsResponse { payload: None }),
                Ok(pb_initial_state(2)),
                Ok(pb::WatchReviewEventsResponse { payload: None }),
                Ok(pb_review_event("review.deleted")),
            ])]);
            let client = GrpcClient::new().expect("create GrpcClient");
            client
                .configure(&ConnectionConfig {
                    grpc_url: server.grpc_url(),
                    token: "test-token".to_string(),
                })
                .expect("configure client");
            let sub = client.watch_review_events_with_backoff(
                "rev_1".to_string(),
                Duration::from_millis(20),
                STREAM_HEALTHY_RESET_AFTER,
            );
            let events = cx
                .spawn(async move |_| {
                    let mut out = Vec::new();
                    while let Ok(ev) = sub.receiver.recv().await {
                        out.push(ev);
                    }
                    out
                })
                .await;
            assert_eq!(events.len(), 3);
            assert_eq!(events[0], StreamEvent::Connected);
            assert!(matches!(
                events[1],
                StreamEvent::Item(ReviewStreamItem::InitialState(_))
            ));
            assert!(matches!(
                &events[2],
                StreamEvent::Item(ReviewStreamItem::Event(ev)) if ev.event == "review.deleted"
            ));
        }

        // 3a. Non-delete event followed by immediate drop keeps incrementing backoff (1 -> 2).
        {
            let server = ScriptedReviewServer::start(vec![
                ScriptedAttempt::Frames(Vec::new()),
                ScriptedAttempt::Frames(vec![
                    Ok(pb_initial_state(1)),
                    Ok(pb_review_event("comment.created")),
                ]),
            ]);
            let client = GrpcClient::new().expect("create GrpcClient");
            client
                .configure(&ConnectionConfig {
                    grpc_url: server.grpc_url(),
                    token: "test-token".to_string(),
                })
                .expect("configure client");
            let sub = client.watch_review_events_with_backoff(
                "rev_1".to_string(),
                Duration::from_millis(20),
                STREAM_HEALTHY_RESET_AFTER,
            );
            let events = cx
                .spawn(async move |_| {
                    let mut out = Vec::new();
                    for _ in 0..5 {
                        out.push(sub.receiver.recv().await.expect("recv stream event"));
                    }
                    out
                })
                .await;
            assert!(matches!(
                events[0],
                StreamEvent::Reconnecting { attempt: 1, .. }
            ));
            assert_eq!(events[1], StreamEvent::Connected);
            assert!(matches!(
                events[2],
                StreamEvent::Item(ReviewStreamItem::InitialState(_))
            ));
            assert!(matches!(
                &events[3],
                StreamEvent::Item(ReviewStreamItem::Event(ev)) if ev.event == "comment.created"
            ));
            assert!(matches!(
                events[4],
                StreamEvent::Reconnecting { attempt: 2, .. }
            ));
        }

        // 3b. Staying connected >= healthy_reset_after resets backoff back to attempt 1.
        {
            let server = ScriptedReviewServer::start(vec![
                ScriptedAttempt::Frames(Vec::new()),
                ScriptedAttempt::DelayedFrames {
                    frames: vec![
                        Ok(pb_initial_state(1)),
                        Ok(pb_review_event("comment.created")),
                    ],
                    hold: Duration::from_millis(60),
                },
            ]);
            let client = GrpcClient::new().expect("create GrpcClient");
            client
                .configure(&ConnectionConfig {
                    grpc_url: server.grpc_url(),
                    token: "test-token".to_string(),
                })
                .expect("configure client");
            let sub = client.watch_review_events_with_backoff(
                "rev_1".to_string(),
                Duration::from_millis(15),
                Duration::from_millis(30),
            );
            let events = cx
                .spawn(async move |_| {
                    let mut out = Vec::new();
                    for _ in 0..5 {
                        out.push(sub.receiver.recv().await.expect("recv stream event"));
                    }
                    out
                })
                .await;
            assert!(matches!(
                events[0],
                StreamEvent::Reconnecting { attempt: 1, .. }
            ));
            assert_eq!(events[1], StreamEvent::Connected);
            assert!(matches!(
                events[2],
                StreamEvent::Item(ReviewStreamItem::InitialState(_))
            ));
            assert!(matches!(
                &events[3],
                StreamEvent::Item(ReviewStreamItem::Event(ev)) if ev.event == "comment.created"
            ));
            assert!(matches!(
                events[4],
                StreamEvent::Reconnecting { attempt: 1, .. }
            ));
        }

        // 4. review.deleted as first frame emits Connected + Item and stops without Reconnecting.
        {
            let server = ScriptedReviewServer::start(vec![
                ScriptedAttempt::Frames(vec![
                    Ok(pb_review_event("review.deleted")),
                    Ok(pb_review_event("comment.created")),
                ]),
                ScriptedAttempt::Frames(Vec::new()),
            ]);
            let client = GrpcClient::new().expect("create GrpcClient");
            client
                .configure(&ConnectionConfig {
                    grpc_url: server.grpc_url(),
                    token: "test-token".to_string(),
                })
                .expect("configure client");
            let sub = client.watch_review_events_with_backoff(
                "rev_1".to_string(),
                Duration::from_millis(20),
                STREAM_HEALTHY_RESET_AFTER,
            );
            let events = cx
                .spawn(async move |_| {
                    let mut out = Vec::new();
                    while let Ok(ev) = sub.receiver.recv().await {
                        out.push(ev);
                    }
                    out
                })
                .await;
            assert_eq!(events.len(), 2);
            assert_eq!(events[0], StreamEvent::Connected);
            assert!(matches!(
                &events[1],
                StreamEvent::Item(ReviewStreamItem::Event(ev)) if ev.event == "review.deleted"
            ));
            assert_eq!(server.connects.load(std::sync::atomic::Ordering::SeqCst), 1);
        }

        // 5. Non-retryable Unauthenticated emits StreamEvent::Failed and stops.
        {
            let server = ScriptedReviewServer::start(vec![
                ScriptedAttempt::OpenErr(tonic::Status::unauthenticated("expired token")),
                ScriptedAttempt::Frames(Vec::new()),
            ]);
            let client = GrpcClient::new().expect("create GrpcClient");
            client
                .configure(&ConnectionConfig {
                    grpc_url: server.grpc_url(),
                    token: "test-token".to_string(),
                })
                .expect("configure client");
            let sub = client.watch_review_events_with_backoff(
                "rev_1".to_string(),
                Duration::from_millis(20),
                STREAM_HEALTHY_RESET_AFTER,
            );
            let events = cx
                .spawn(async move |_| {
                    let mut out = Vec::new();
                    while let Ok(ev) = sub.receiver.recv().await {
                        out.push(ev);
                    }
                    out
                })
                .await;
            assert_eq!(events.len(), 1);
            assert!(matches!(&events[0], StreamEvent::Failed(err) if err.is_unauthenticated()));
            assert_eq!(server.connects.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    fn parse_grpc_timeout_ms(raw: &str) -> u64 {
        let len = raw.len();
        assert!(len >= 2, "invalid grpc-timeout header: {raw}");
        let unit = raw.as_bytes()[len - 1] as char;
        let value: u64 = raw[..len - 1]
            .parse()
            .unwrap_or_else(|e| panic!("invalid grpc-timeout digits in {raw}: {e}"));
        match unit {
            'H' => value.saturating_mul(3_600_000),
            'M' => value.saturating_mul(60_000),
            'S' => value.saturating_mul(1_000),
            'm' => value,
            'u' => value / 1_000,
            'n' => value / 1_000_000,
            _ => panic!("unknown grpc-timeout unit in {raw}"),
        }
    }

    #[gpui::test]
    async fn sync_review_branch_sets_extended_grpc_timeout_header(cx: &mut gpui::TestAppContext) {
        use crate::api::ConnectionConfig;

        cx.executor().allow_parking();
        let server = ScriptedReviewServer::start(Vec::new());
        let client = GrpcClient::new().expect("create GrpcClient");
        client
            .configure(&ConnectionConfig {
                grpc_url: server.grpc_url(),
                token: "test-token".to_string(),
            })
            .expect("configure client");

        let call = client.sync_review_branch("rev_1".to_string());
        let res = cx
            .spawn(async move |_| call.recv().await)
            .await
            .expect("sync_review_branch succeeds");
        assert!(res.synced);

        let recorded = server.sync_branch_timeouts.lock().expect("lock timeouts");
        assert_eq!(recorded.len(), 1);
        let timeout_hdr = recorded[0]
            .as_deref()
            .expect("sync_review_branch must send grpc-timeout metadata");
        let ms = parse_grpc_timeout_ms(timeout_hdr);
        assert!(
            ms >= 599_000,
            "expected sync_review_branch timeout near 600s, got {ms}ms ({timeout_hdr})"
        );
    }

    #[test]
    fn review_info_from_proto_preserves_updated_at_nanos() {
        let info = ReviewInfo::from(pb::Review {
            id: "rev_nanos".to_string(),
            updated_at: Some(prost_types::Timestamp {
                seconds: 1_700_000_000,
                nanos: 123_456_789,
            }),
            ..Default::default()
        });
        assert_eq!(info.updated_at, Some(1_700_000_000));
        assert_eq!(info.updated_at_nanos, 123_456_789);
    }

    #[test]
    fn review_audit_detail_decodes_graph_and_legacy_payloads() {
        struct Case {
            name: &'static str,
            proto: pb::ReviewAuditDetail,
            expected_edges: Vec<ReviewGraphEdge>,
            expected_node_key: &'static str,
            expected_node_kind: &'static str,
            expected_label: &'static str,
            expected_run_model: &'static str,
            expected_run_effort: &'static str,
            expected_run_skills: Vec<&'static str>,
            expected_run_raw: i32,
            expected_run_skip: &'static str,
            expected_finding_key: &'static str,
            expected_found_by: Vec<&'static str>,
            expected_anchor: Option<bool>,
        }

        let cases = [
            Case {
                name: "full review graph audit",
                proto: pb::ReviewAuditDetail {
                    audit: Some(pb::ReviewAudit {
                        id: "aud_graph".to_string(),
                        graph_edges: vec![pb::ReviewGraphEdge {
                            from_node: "planner".to_string(),
                            to_node: "agy:infra-ops".to_string(),
                            label: "skipped".to_string(),
                            style: "dashed".to_string(),
                        }],
                        ..Default::default()
                    }),
                    runs: vec![pb::ReviewAuditRun {
                        reviewer: "agy".to_string(),
                        node_key: "agy:correctness-security".to_string(),
                        node_kind: "specialist".to_string(),
                        label: "Correctness & Security".to_string(),
                        model: "gemini-helium-high".to_string(),
                        reasoning_effort: "high".to_string(),
                        assigned_skills: vec![
                            "code-security".to_string(),
                            "rust-async-patterns".to_string(),
                        ],
                        raw_finding_count: 3,
                        skip_reason: "no infra files".to_string(),
                        status: pb::AuditRunStatus::Completed as i32,
                        ..Default::default()
                    }],
                    findings: vec![pb::ReviewFinding {
                        id: 10,
                        reviewer: "codex".to_string(),
                        node_key: "codex:full".to_string(),
                        found_by_nodes: vec![
                            "agy:correctness-security".to_string(),
                            "codex:full".to_string(),
                        ],
                        anchor_verified: Some(true),
                        ..Default::default()
                    }],
                    workflow_url: String::new(),
                },
                expected_edges: vec![ReviewGraphEdge {
                    from_node: "planner".to_string(),
                    to_node: "agy:infra-ops".to_string(),
                    label: "skipped".to_string(),
                    style: "dashed".to_string(),
                }],
                expected_node_key: "agy:correctness-security",
                expected_node_kind: "specialist",
                expected_label: "Correctness & Security",
                expected_run_model: "gemini-helium-high",
                expected_run_effort: "high",
                expected_run_skills: vec!["code-security", "rust-async-patterns"],
                expected_run_raw: 3,
                expected_run_skip: "no infra files",
                expected_finding_key: "codex:full",
                expected_found_by: vec!["agy:correctness-security", "codex:full"],
                expected_anchor: Some(true),
            },
            Case {
                name: "legacy pre-039 audit",
                proto: pb::ReviewAuditDetail {
                    audit: Some(pb::ReviewAudit {
                        id: "aud_legacy".to_string(),
                        ..Default::default()
                    }),
                    runs: vec![pb::ReviewAuditRun {
                        reviewer: "codex".to_string(),
                        status: pb::AuditRunStatus::Completed as i32,
                        ..Default::default()
                    }],
                    findings: vec![pb::ReviewFinding {
                        id: 11,
                        reviewer: "agy".to_string(),
                        anchor_verified: None,
                        ..Default::default()
                    }],
                    workflow_url: String::new(),
                },
                expected_edges: Vec::new(),
                expected_node_key: "",
                expected_node_kind: "",
                expected_label: "",
                expected_run_model: "",
                expected_run_effort: "",
                expected_run_skills: Vec::new(),
                expected_run_raw: 0,
                expected_run_skip: "",
                expected_finding_key: "agy",
                expected_found_by: Vec::new(),
                expected_anchor: None,
            },
        ];

        for case in cases {
            let detail = ReviewAuditDetail::from(case.proto);
            assert_eq!(
                detail.audit.graph_edges, case.expected_edges,
                "{}",
                case.name
            );
            let run = &detail.runs[0];
            assert_eq!(run.node_key, case.expected_node_key, "{}", case.name);
            assert_eq!(run.node_kind, case.expected_node_kind, "{}", case.name);
            assert_eq!(run.label, case.expected_label, "{}", case.name);
            assert_eq!(run.model, case.expected_run_model, "{}", case.name);
            assert_eq!(
                run.reasoning_effort, case.expected_run_effort,
                "{}",
                case.name
            );
            assert_eq!(
                run.assigned_skills, case.expected_run_skills,
                "{}",
                case.name
            );
            assert_eq!(
                run.raw_finding_count, case.expected_run_raw,
                "{}",
                case.name
            );
            assert_eq!(run.skip_reason, case.expected_run_skip, "{}", case.name);
            let finding = &detail.findings[0];
            assert_eq!(
                finding.effective_node_key(),
                case.expected_finding_key,
                "{}",
                case.name
            );
            assert_eq!(
                finding.found_by_nodes, case.expected_found_by,
                "{}",
                case.name
            );
            assert_eq!(
                finding.anchor_verified, case.expected_anchor,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn review_audit_run_and_finding_helpers_match_graph_rules() {
        struct RunCase {
            name: &'static str,
            reviewer: &'static str,
            node_key: &'static str,
            node_kind: &'static str,
            label: &'static str,
            audit_status: pb::AuditStatus,
            status: pb::AuditRunStatus,
            expected_key: &'static str,
            expected_label: &'static str,
            expected_retryable: bool,
            expected_can_retry: bool,
            expected_filterable: bool,
        }

        let run_cases = [
            RunCase {
                name: "gate cannot retry or filter",
                reviewer: "gate",
                node_key: "gate",
                node_kind: "gate",
                label: "Stage 0 Gate",
                audit_status: pb::AuditStatus::Failed,
                status: pb::AuditRunStatus::Completed,
                expected_key: "gate",
                expected_label: "Stage 0 Gate",
                expected_retryable: false,
                expected_can_retry: false,
                expected_filterable: false,
            },
            RunCase {
                name: "planner cannot retry even when failed",
                reviewer: "agy",
                node_key: "planner",
                node_kind: "planner",
                label: "Planner",
                audit_status: pb::AuditStatus::Failed,
                status: pb::AuditRunStatus::Failed,
                expected_key: "planner",
                expected_label: "Planner",
                expected_retryable: false,
                expected_can_retry: false,
                expected_filterable: false,
            },
            RunCase {
                name: "whitespace node_key falling back to gate reviewer is non-retryable",
                reviewer: " gate ",
                node_key: "   ",
                node_kind: "reviewer",
                label: "",
                audit_status: pb::AuditStatus::Failed,
                status: pb::AuditRunStatus::Failed,
                expected_key: "gate",
                expected_label: "gate",
                expected_retryable: false,
                expected_can_retry: false,
                expected_filterable: false,
            },
            RunCase {
                name: "whitespace node_key falling back to planner reviewer is non-retryable",
                reviewer: "planner",
                node_key: "  ",
                node_kind: "",
                label: "",
                audit_status: pb::AuditStatus::AwaitingHuman,
                status: pb::AuditRunStatus::Failed,
                expected_key: "planner",
                expected_label: "planner",
                expected_retryable: false,
                expected_can_retry: false,
                expected_filterable: false,
            },
            RunCase {
                name: "failed specialist can retry in awaiting_human audit",
                reviewer: "agy",
                node_key: "agy:correctness-security",
                node_kind: "specialist",
                label: "",
                audit_status: pb::AuditStatus::AwaitingHuman,
                status: pb::AuditRunStatus::Failed,
                expected_key: "agy:correctness-security",
                expected_label: "agy:correctness-security",
                expected_retryable: true,
                expected_can_retry: true,
                expected_filterable: false,
            },
            RunCase {
                name: "failed specialist cannot retry while reviewing",
                reviewer: "agy",
                node_key: "agy:correctness-security",
                node_kind: "specialist",
                label: "",
                audit_status: pb::AuditStatus::Reviewing,
                status: pb::AuditRunStatus::Failed,
                expected_key: "agy:correctness-security",
                expected_label: "agy:correctness-security",
                expected_retryable: true,
                expected_can_retry: false,
                expected_filterable: false,
            },
            RunCase {
                name: "completed specialist can filter findings",
                reviewer: "agy",
                node_key: "agy:correctness-security",
                node_kind: "specialist",
                label: "",
                audit_status: pb::AuditStatus::AwaitingHuman,
                status: pb::AuditRunStatus::Completed,
                expected_key: "agy:correctness-security",
                expected_label: "agy:correctness-security",
                expected_retryable: true,
                expected_can_retry: false,
                expected_filterable: true,
            },
            RunCase {
                name: "cancelled queued skipped and unspecified cannot filter",
                reviewer: "agy",
                node_key: "agy:infra-ops",
                node_kind: "specialist",
                label: "Infra & Ops",
                audit_status: pb::AuditStatus::Failed,
                status: pb::AuditRunStatus::Cancelled,
                expected_key: "agy:infra-ops",
                expected_label: "Infra & Ops",
                expected_retryable: true,
                expected_can_retry: false,
                expected_filterable: false,
            },
            RunCase {
                name: "queued specialist cannot filter",
                reviewer: "agy",
                node_key: "agy:infra-ops",
                node_kind: "specialist",
                label: "Infra & Ops",
                audit_status: pb::AuditStatus::AwaitingTriage,
                status: pb::AuditRunStatus::Queued,
                expected_key: "agy:infra-ops",
                expected_label: "Infra & Ops",
                expected_retryable: true,
                expected_can_retry: false,
                expected_filterable: false,
            },
            RunCase {
                name: "skipped specialist cannot filter",
                reviewer: "agy",
                node_key: "agy:infra-ops",
                node_kind: "specialist",
                label: "Infra & Ops",
                audit_status: pb::AuditStatus::AwaitingTriage,
                status: pb::AuditRunStatus::Skipped,
                expected_key: "agy:infra-ops",
                expected_label: "Infra & Ops",
                expected_retryable: true,
                expected_can_retry: false,
                expected_filterable: false,
            },
            RunCase {
                name: "unspecified specialist cannot filter",
                reviewer: "agy",
                node_key: "agy:infra-ops",
                node_kind: "specialist",
                label: "Infra & Ops",
                audit_status: pb::AuditStatus::AwaitingTriage,
                status: pb::AuditRunStatus::Unspecified,
                expected_key: "agy:infra-ops",
                expected_label: "Infra & Ops",
                expected_retryable: true,
                expected_can_retry: false,
                expected_filterable: false,
            },
            RunCase {
                name: "synthesizer can retry in awaiting_triage but cannot filter findings",
                reviewer: "agy",
                node_key: "synthesizer",
                node_kind: "synthesizer",
                label: "Synthesizer",
                audit_status: pb::AuditStatus::AwaitingTriage,
                status: pb::AuditRunStatus::Failed,
                expected_key: "synthesizer",
                expected_label: "Synthesizer",
                expected_retryable: true,
                expected_can_retry: true,
                expected_filterable: false,
            },
            RunCase {
                name: "legacy empty node_key falls back to reviewer",
                reviewer: "codex",
                node_key: "",
                node_kind: "",
                label: "",
                audit_status: pb::AuditStatus::AwaitingHuman,
                status: pb::AuditRunStatus::Completed,
                expected_key: "codex",
                expected_label: "codex",
                expected_retryable: true,
                expected_can_retry: false,
                expected_filterable: true,
            },
        ];

        for case in run_cases {
            let run = ReviewAuditRun {
                reviewer: case.reviewer.to_string(),
                node_key: case.node_key.to_string(),
                node_kind: case.node_kind.to_string(),
                label: case.label.to_string(),
                status: case.status,
                ..Default::default()
            };
            assert_eq!(run.effective_node_key(), case.expected_key, "{}", case.name);
            assert_eq!(run.display_label(), case.expected_label, "{}", case.name);
            assert_eq!(
                run.is_retryable_node(),
                case.expected_retryable,
                "{}",
                case.name
            );
            assert_eq!(
                run.can_retry_in_audit(case.audit_status),
                case.expected_can_retry,
                "{}",
                case.name
            );
            assert_eq!(
                run.can_filter_findings(),
                case.expected_filterable,
                "{}",
                case.name
            );
        }

        struct FilterCase {
            name: &'static str,
            reviewer: &'static str,
            node_key: &'static str,
            found_by_nodes: Vec<&'static str>,
            filter_key: &'static str,
            expected: bool,
        }

        let filter_cases = [
            FilterCase {
                name: "matches primary node_key",
                reviewer: "codex",
                node_key: "codex:full",
                found_by_nodes: vec!["agy:correctness-security", "codex:full"],
                filter_key: "codex:full",
                expected: true,
            },
            FilterCase {
                name: "matches trimmed found_by_nodes entry",
                reviewer: "codex",
                node_key: "codex:full",
                found_by_nodes: vec![" agy:correctness-security ", "codex:full"],
                filter_key: "agy:correctness-security",
                expected: true,
            },
            FilterCase {
                name: "rejects unrelated node_key",
                reviewer: "codex",
                node_key: "codex:full",
                found_by_nodes: vec!["agy:correctness-security", "codex:full"],
                filter_key: "agy:infra-ops",
                expected: false,
            },
            FilterCase {
                name: "legacy empty node_key falls back to reviewer",
                reviewer: "agy",
                node_key: "  ",
                found_by_nodes: Vec::new(),
                filter_key: "agy",
                expected: true,
            },
        ];

        for case in filter_cases {
            let finding = ReviewFinding {
                reviewer: case.reviewer.to_string(),
                node_key: case.node_key.to_string(),
                found_by_nodes: case
                    .found_by_nodes
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
                ..Default::default()
            };
            assert_eq!(
                finding.matches_node_filter(case.filter_key),
                case.expected,
                "{}",
                case.name
            );
        }
    }
}
