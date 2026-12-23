use crate::pb;

pub(crate) fn proto_enum<E: TryFrom<i32> + Default>(raw: i32) -> E {
    E::try_from(raw).unwrap_or_default()
}

pub(crate) fn ts_seconds(ts: Option<prost_types::Timestamp>) -> Option<i64> {
    ts.map(|t| t.seconds)
}

/// Summary counts returned by `OpsService.GetMeta` and `WorkspaceService.WatchWorkspace`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreSummary {
    pub reviews: i64,
}

impl From<pb::StoreStats> for StoreSummary {
    fn from(s: pb::StoreStats) -> Self {
        Self { reviews: s.reviews }
    }
}

/// Server metadata returned by `OpsService.GetMeta`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerMeta {
    pub version: String,
    pub public_url: String,
    pub temporal_ui_url: String,
    pub temporal_enabled: bool,
    pub database_status: String,
    pub stats: Option<StoreSummary>,
}

impl From<pb::GetMetaResponse> for ServerMeta {
    fn from(resp: pb::GetMetaResponse) -> Self {
        Self {
            version: resp.version,
            public_url: resp.public_url,
            temporal_ui_url: resp.temporal_ui_url,
            temporal_enabled: resp.temporal_enabled,
            database_status: resp.database_status,
            stats: resp.stats.map(StoreSummary::from),
        }
    }
}

/// Agent prompt template returned by `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptTemplateItem {
    pub id: String,
    pub title: String,
    pub description: String,
    pub body_md: String,
    pub category: String,
}

impl From<pb::PromptTemplate> for PromptTemplateItem {
    fn from(t: pb::PromptTemplate) -> Self {
        Self {
            id: t.id,
            title: t.title,
            description: t.description,
            body_md: t.body_md,
            category: t.category,
        }
    }
}

/// Bundled agent skill returned by `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuiltinSkillItem {
    pub name: String,
    pub description: String,
    pub content_md: String,
}

impl From<pb::BuiltinInjectedSkill> for BuiltinSkillItem {
    fn from(s: pb::BuiltinInjectedSkill) -> Self {
        Self {
            name: s.name,
            description: s.description,
            content_md: s.content_md,
        }
    }
}

/// Database-backed review skill summary returned by `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewSkillSummaryItem {
    pub name: String,
    pub description: String,
    pub project: String,
    pub languages: Vec<String>,
    pub path_patterns: Vec<String>,
    pub lenses: Vec<String>,
    pub enabled: bool,
    pub has_overlay: bool,
    pub file_count: i32,
    pub total_bytes: i64,
}

impl From<pb::ReviewSkillSummary> for ReviewSkillSummaryItem {
    fn from(s: pb::ReviewSkillSummary) -> Self {
        Self {
            name: s.name,
            description: s.description,
            project: s.project,
            languages: s.languages,
            path_patterns: s.path_patterns,
            lenses: s.lenses,
            enabled: s.enabled,
            has_overlay: s.has_overlay,
            file_count: s.file_count,
            total_bytes: s.total_bytes,
        }
    }
}

/// Prompt templates, bundled skills, and database review skills from `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptsCatalog {
    pub templates: Vec<PromptTemplateItem>,
    pub skills: Vec<BuiltinSkillItem>,
    pub review_skills: Vec<ReviewSkillSummaryItem>,
}

impl From<pb::GetPromptsResponse> for PromptsCatalog {
    fn from(resp: pb::GetPromptsResponse) -> Self {
        Self {
            templates: resp.templates.into_iter().map(Into::into).collect(),
            skills: resp.skills.into_iter().map(Into::into).collect(),
            review_skills: resp.review_skills.into_iter().map(Into::into).collect(),
        }
    }
}

/// Decoded payload emitted by `WorkspaceService.WatchWorkspace`.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkspaceStreamItem {
    Snapshot(Box<pb::WorkspaceSnapshot>),
    Delta(Box<pb::WorkspaceDelta>),
}

/// Optional code excerpt attached to findings, comments, or diagram nodes.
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
    pub design_doc_md: String,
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
            design_doc_md: r.design_doc_md,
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

/// Compact revision descriptor for revision and compare selectors.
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
    pub target_bundles: Vec<String>,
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
            target_bundles: r.target_bundles,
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

/// Typed item delivered on `WatchReviewEvents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewStreamItem {
    InitialState(ReviewInitialState),
    Event(Box<ReviewStreamEvent>),
}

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

/// Formats an optional Unix timestamp into a relative age label.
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
