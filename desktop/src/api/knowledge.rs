use std::collections::{HashMap, HashSet};

use crate::pb;

use super::client::{
    AI_MERGE_RPC_TIMEOUT, EMBED_RPC_TIMEOUT, GrpcClient, RpcCall, knowledge_client, rpc_request,
    rpc_request_with_timeout,
};
use super::ops::EnrichmentJobItem;
use super::reviews::{ReviewSummary, proto_enum, ts_seconds};
use super::tutorials::TutorialSummaryItem;

/// Normalized record kind used in graph links, related records, and background job targets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum KnowledgeRecordKind {
    #[default]
    Unspecified,
    Doc,
    Note,
    Github,
    Learning,
    Resource,
    Review,
    Tutorial,
    Benchmark,
    Other(String),
}

impl KnowledgeRecordKind {
    /// Parses a backend string kind such as `"doc"`, `"review"`, or `"github_item"`.
    pub fn from_proto_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "unspecified" => Self::Unspecified,
            "doc" | "document" => Self::Doc,
            "note" => Self::Note,
            "github" | "github_item" => Self::Github,
            "learning" => Self::Learning,
            "resource" => Self::Resource,
            "review" => Self::Review,
            "tutorial" => Self::Tutorial,
            "benchmark" => Self::Benchmark,
            other => Self::Other(other.to_string()),
        }
    }

    /// Returns a compact lowercase label for badges and tables.
    pub fn label(&self) -> &str {
        match self {
            Self::Unspecified => "record",
            Self::Doc => "doc",
            Self::Note => "note",
            Self::Github => "github",
            Self::Learning => "learning",
            Self::Resource => "resource",
            Self::Review => "review",
            Self::Tutorial => "tutorial",
            Self::Benchmark => "benchmark",
            Self::Other(other) => other.as_str(),
        }
    }
}

/// Splits a comma-separated input into unique lowercase tokens, keeping order.
pub fn parse_csv_tokens(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in raw.split(',') {
        let token = part.trim().to_ascii_lowercase();
        if !token.is_empty() && seen.insert(token.clone()) {
            out.push(token);
        }
    }
    out
}

/// Formats string slices as a canonical comma-separated list for form inputs.
pub fn format_csv_tokens(tokens: &[String]) -> String {
    tokens.join(", ")
}

/// Formats a numeric benchmark measurement cleanly with optional unit suffix.
pub fn format_benchmark_value(value: f64, unit: &str) -> String {
    if !value.is_finite() {
        return "-".to_string();
    }
    let abs = value.abs();
    let raw = if abs == 0.0 {
        "0".to_string()
    } else if abs >= 100.0 {
        trim_decimal_zeros(format!("{value:.1}"))
    } else if abs >= 1.0 {
        trim_decimal_zeros(format!("{value:.2}"))
    } else {
        trim_decimal_zeros(format!("{value:.3}"))
    };
    let trimmed_unit = unit.trim();
    if trimmed_unit.is_empty() {
        raw
    } else {
        format!("{raw} {trimmed_unit}")
    }
}

fn trim_decimal_zeros(mut s: String) -> String {
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_string() } else { s }
}

/// Formats optional benchmark delta percentage (`+2.5%`, `-1.2%`, or `-`).
pub fn format_benchmark_delta(delta_pct: Option<f64>) -> String {
    match delta_pct.filter(|d| d.is_finite()) {
        Some(delta) => {
            let clean = if delta.abs() < 0.05 { 0.0 } else { delta };
            format!("{clean:+.1}%")
        }
        None => "-".to_string(),
    }
}

/// Revisioned Markdown knowledge document returned by `KnowledgeService`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentItem {
    pub id: String,
    pub project: String,
    pub name: String,
    pub doc_type: String,
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub current_revision: i32,
    pub revision: i32,
    pub content_md: String,
    pub source_agent: String,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl From<pb::Document> for DocumentItem {
    fn from(doc: pb::Document) -> Self {
        Self {
            id: doc.id,
            project: doc.project,
            name: doc.name,
            doc_type: doc.doc_type,
            title: doc.title,
            summary: doc.summary,
            tags: doc.tags,
            current_revision: doc.current_revision,
            revision: doc.revision,
            content_md: doc.content_md,
            source_agent: doc.source_agent,
            created_at: ts_seconds(doc.created_at),
            updated_at: ts_seconds(doc.updated_at),
        }
    }
}

/// Response returned by `KnowledgeService.GetDocument`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentFetchResult {
    pub kind: String,
    pub document: Option<DocumentItem>,
}

impl From<pb::GetDocumentResponse> for DocumentFetchResult {
    fn from(resp: pb::GetDocumentResponse) -> Self {
        Self {
            kind: resp.kind,
            document: resp.document.map(Into::into),
        }
    }
}

/// Explicit incoming `record_links` row returned by `KnowledgeService.ListLinks`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordLinkItem {
    pub id: i64,
    pub source_kind: KnowledgeRecordKind,
    pub source_id: String,
    pub target_kind: KnowledgeRecordKind,
    pub target_id: String,
    pub relation: String,
    pub source: String,
    pub note: String,
    pub created_at: Option<i64>,
}

impl From<pb::RecordLink> for RecordLinkItem {
    fn from(link: pb::RecordLink) -> Self {
        Self {
            id: link.id,
            source_kind: KnowledgeRecordKind::from_proto_str(&link.source_kind),
            source_id: link.source_id,
            target_kind: KnowledgeRecordKind::from_proto_str(&link.target_kind),
            target_id: link.target_id,
            relation: link.relation,
            source: link.source,
            note: link.note,
            created_at: ts_seconds(link.created_at),
        }
    }
}

/// Graph-linked or semantically related record returned by `KnowledgeService.FindRelated`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RelatedRecordItem {
    pub kind: KnowledgeRecordKind,
    pub id: String,
    pub project: String,
    pub record_type: String,
    pub state: String,
    pub title: String,
    pub relation: String,
    pub direction: String,
    pub depth: i32,
    pub note: String,
    pub distance: Option<f64>,
    pub url: String,
}

impl From<pb::RelatedRecord> for RelatedRecordItem {
    fn from(rec: pb::RelatedRecord) -> Self {
        Self {
            kind: KnowledgeRecordKind::from_proto_str(&rec.kind),
            id: rec.id,
            project: rec.project,
            record_type: rec.r#type,
            state: rec.state,
            title: rec.title,
            relation: rec.relation,
            direction: rec.direction,
            depth: rec.depth,
            note: rec.note,
            distance: rec.distance,
            url: rec.url,
        }
    }
}

/// Multi-hop graph links and semantic neighbors returned by `KnowledgeService.FindRelated`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RelatedRecordsResult {
    pub kind: String,
    pub id: String,
    pub graph_links: Vec<RelatedRecordItem>,
    pub semantic_neighbors: Vec<RelatedRecordItem>,
}

impl From<pb::FindRelatedResponse> for RelatedRecordsResult {
    fn from(resp: pb::FindRelatedResponse) -> Self {
        Self {
            kind: resp.kind,
            id: resp.id,
            graph_links: resp.graph_links.into_iter().map(Into::into).collect(),
            semantic_neighbors: resp
                .semantic_neighbors
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// Operational memory note returned by `KnowledgeService`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoteItem {
    pub id: String,
    pub project: String,
    pub note_type: String,
    pub name: String,
    pub description: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub content: String,
    pub content_hash: String,
    pub source_agent: String,
    pub updated_at: Option<i64>,
}

impl From<pb::Note> for NoteItem {
    fn from(note: pb::Note) -> Self {
        Self {
            id: note.id,
            project: note.project,
            note_type: note.note_type,
            name: note.name,
            description: note.description,
            summary: note.summary,
            tags: note.tags,
            content: note.content,
            content_hash: note.content_hash,
            source_agent: note.source_agent,
            updated_at: ts_seconds(note.updated_at),
        }
    }
}

/// Recorded benchmark metric row returned in project detail views.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BenchmarkItem {
    pub id: i64,
    pub project: String,
    pub suite: String,
    pub metric: String,
    pub value: f64,
    pub unit: String,
    pub baseline_id: Option<i64>,
    pub delta_pct: Option<f64>,
    pub git_commit: String,
    pub branch: String,
    pub environment: String,
    pub status: pb::BenchmarkStatus,
    pub notes: String,
    pub document_id: Option<String>,
    pub source_agent: String,
    pub recorded_at: Option<i64>,
}

impl From<pb::Benchmark> for BenchmarkItem {
    fn from(b: pb::Benchmark) -> Self {
        Self {
            id: b.id,
            project: b.project,
            suite: b.suite,
            metric: b.metric,
            value: b.value,
            unit: b.unit,
            baseline_id: b.baseline_id,
            delta_pct: b.delta_pct,
            git_commit: b.git_commit,
            branch: b.branch,
            environment: b.environment,
            status: proto_enum(b.status),
            notes: b.notes,
            document_id: b.document_id,
            source_agent: b.source_agent,
            recorded_at: ts_seconds(b.recorded_at),
        }
    }
}

/// Synced GitHub repository metadata mapped to a project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubRepoItem {
    pub full_name: String,
    pub owner: String,
    pub name: String,
    pub project: String,
    pub description: String,
    pub is_private: bool,
    pub is_archived: bool,
    pub has_discussions: bool,
    pub pushed_at: Option<i64>,
    pub last_synced_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub installation_id: Option<i64>,
    pub default_branch: String,
    pub html_url: String,
    pub visibility: String,
    pub topics: Vec<String>,
    pub primary_language: String,
    pub stargazers_count: i32,
    pub forks_count: i32,
    pub open_issues_count: i32,
    pub open_prs_count: i32,
    pub latest_release_tag: String,
    pub latest_release_at: Option<i64>,
    pub last_webhook_at: Option<i64>,
}

impl From<pb::GitHubRepo> for GitHubRepoItem {
    fn from(r: pb::GitHubRepo) -> Self {
        Self {
            full_name: r.full_name,
            owner: r.owner,
            name: r.name,
            project: r.project,
            description: r.description,
            is_private: r.is_private,
            is_archived: r.is_archived,
            has_discussions: r.has_discussions,
            pushed_at: ts_seconds(r.pushed_at),
            last_synced_at: ts_seconds(r.last_synced_at),
            updated_at: ts_seconds(r.updated_at),
            installation_id: r.installation_id,
            default_branch: r.default_branch,
            html_url: r.html_url,
            visibility: r.visibility,
            topics: r.topics,
            primary_language: r.primary_language,
            stargazers_count: r.stargazers_count,
            forks_count: r.forks_count,
            open_issues_count: r.open_issues_count,
            open_prs_count: r.open_prs_count,
            latest_release_tag: r.latest_release_tag,
            latest_release_at: ts_seconds(r.latest_release_at),
            last_webhook_at: ts_seconds(r.last_webhook_at),
        }
    }
}

/// Synced GitHub issue, pull request, or discussion record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubItemRecord {
    pub id: String,
    pub repo_full_name: String,
    pub owner: String,
    pub project: String,
    pub kind: String,
    pub number: i32,
    pub state: String,
    pub issue_type: String,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub milestone_title: String,
    pub parent_number: Option<i32>,
    pub sub_issues_total: i32,
    pub sub_issues_completed: i32,
    pub url: String,
    pub github_created_at: Option<i64>,
    pub github_updated_at: Option<i64>,
    pub synced_at: Option<i64>,
    pub author_login: String,
    pub assignees: Vec<String>,
    pub requested_reviewers: Vec<String>,
    pub is_draft: bool,
    pub head_ref: String,
    pub head_sha: String,
    pub base_ref: String,
    pub base_sha: String,
    pub additions: i32,
    pub deletions: i32,
    pub changed_files: i32,
    pub mergeable_state: String,
    pub review_decision: String,
    pub checks_state: String,
    pub checks_passed: i32,
    pub checks_failed: i32,
    pub checks_pending: i32,
    pub comment_count: i32,
    pub closed_at: Option<i64>,
    pub merged_at: Option<i64>,
}

impl From<pb::GitHubItem> for GitHubItemRecord {
    fn from(item: pb::GitHubItem) -> Self {
        Self {
            id: item.id,
            repo_full_name: item.repo_full_name,
            owner: item.owner,
            project: item.project,
            kind: item.kind,
            number: item.number,
            state: item.state,
            issue_type: item.issue_type,
            title: item.title,
            body: item.body,
            labels: item.labels,
            milestone_title: item.milestone_title,
            parent_number: item.parent_number,
            sub_issues_total: item.sub_issues_total,
            sub_issues_completed: item.sub_issues_completed,
            url: item.url,
            github_created_at: ts_seconds(item.github_created_at),
            github_updated_at: ts_seconds(item.github_updated_at),
            synced_at: ts_seconds(item.synced_at),
            author_login: item.author_login,
            assignees: item.assignees,
            requested_reviewers: item.requested_reviewers,
            is_draft: item.is_draft,
            head_ref: item.head_ref,
            head_sha: item.head_sha,
            base_ref: item.base_ref,
            base_sha: item.base_sha,
            additions: item.additions,
            deletions: item.deletions,
            changed_files: item.changed_files,
            mergeable_state: item.mergeable_state,
            review_decision: item.review_decision,
            checks_state: item.checks_state,
            checks_passed: item.checks_passed,
            checks_failed: item.checks_failed,
            checks_pending: item.checks_pending,
            comment_count: item.comment_count,
            closed_at: ts_seconds(item.closed_at),
            merged_at: ts_seconds(item.merged_at),
        }
    }
}

/// Aggregated project view returned by `KnowledgeService.GetProjectDetail`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectDetailData {
    pub project: String,
    pub documents: Vec<DocumentItem>,
    pub notes: Vec<NoteItem>,
    pub benchmarks: Vec<BenchmarkItem>,
    pub github_repos: Vec<GitHubRepoItem>,
    pub github_items: Vec<GitHubItemRecord>,
    pub reviews: Vec<ReviewSummary>,
    pub tutorials: Vec<TutorialSummaryItem>,
    pub resources: Vec<ResourceItem>,
    pub jobs: Vec<EnrichmentJobItem>,
}

impl From<pb::GetProjectDetailResponse> for ProjectDetailData {
    fn from(resp: pb::GetProjectDetailResponse) -> Self {
        Self {
            project: resp.project,
            documents: resp.documents.into_iter().map(Into::into).collect(),
            notes: resp.notes.into_iter().map(Into::into).collect(),
            benchmarks: resp.benchmarks.into_iter().map(Into::into).collect(),
            github_repos: resp.github_repos.into_iter().map(Into::into).collect(),
            github_items: resp.github_items.into_iter().map(Into::into).collect(),
            reviews: resp.reviews.into_iter().map(Into::into).collect(),
            tutorials: resp.tutorials.into_iter().map(Into::into).collect(),
            resources: resp.resources.into_iter().map(Into::into).collect(),
            jobs: resp.jobs.into_iter().map(Into::into).collect(),
        }
    }
}

/// Single revision of global `AGENTS.md` instructions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlobalInstructionsItem {
    pub revision: i32,
    pub content_md: String,
    pub content_hash: String,
    pub source_agent: String,
    pub created_at: Option<i64>,
}

impl From<pb::GlobalInstructions> for GlobalInstructionsItem {
    fn from(item: pb::GlobalInstructions) -> Self {
        Self {
            revision: item.revision,
            content_md: item.content_md,
            content_hash: item.content_hash,
            source_agent: item.source_agent,
            created_at: ts_seconds(item.created_at),
        }
    }
}

/// Revision fetch result from `KnowledgeService.GetGlobalInstructions`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlobalInstructionsFetch {
    pub instructions: GlobalInstructionsItem,
    pub latest_revision: i32,
}

impl From<pb::GetGlobalInstructionsResponse> for GlobalInstructionsFetch {
    fn from(resp: pb::GetGlobalInstructionsResponse) -> Self {
        Self {
            instructions: resp.instructions.unwrap_or_default().into(),
            latest_revision: resp.latest_revision,
        }
    }
}

/// Result of `KnowledgeService.SaveGlobalInstructions`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveGlobalInstructionsResult {
    pub revision: i32,
    pub content_hash: String,
    pub unchanged: bool,
}

impl From<pb::SaveGlobalInstructionsResponse> for SaveGlobalInstructionsResult {
    fn from(resp: pb::SaveGlobalInstructionsResponse) -> Self {
        Self {
            revision: resp.revision,
            content_hash: resp.content_hash,
            unchanged: resp.unchanged,
        }
    }
}

/// Stored engineering or workflow learning returned by `KnowledgeService`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LearningItem {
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

impl From<pb::Learning> for LearningItem {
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

impl LearningItem {
    /// Converts the domain learning back to protobuf for local `WorkspaceStore` updates.
    pub fn to_pb(&self) -> pb::Learning {
        let to_ts =
            |secs: Option<i64>| secs.map(|seconds| prost_types::Timestamp { seconds, nanos: 0 });
        pb::Learning {
            id: self.id.clone(),
            project: self.project.clone(),
            languages: self.languages.clone(),
            category: self.category as i32,
            title: self.title.clone(),
            content: self.content.clone(),
            evidence: self.evidence.clone(),
            status: self.status as i32,
            source_agent: self.source_agent.clone(),
            created_at: to_ts(self.created_at),
            updated_at: to_ts(self.updated_at),
        }
    }
}

/// Embedding overlap match returned alongside learning listings and saves.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SimilarLearningItem {
    pub id: String,
    pub project: String,
    pub status: pb::LearningStatus,
    pub title: String,
    pub distance: f64,
}

impl From<pb::SimilarLearningRef> for SimilarLearningItem {
    fn from(r: pb::SimilarLearningRef) -> Self {
        Self {
            id: r.id,
            project: r.project,
            status: proto_enum(r.status),
            title: r.title,
            distance: r.distance,
        }
    }
}

/// Distinct filter facets returned by `KnowledgeService.ListLearnings`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LearningFacetsData {
    pub projects: Vec<String>,
    pub languages: Vec<String>,
}

impl From<pb::LearningFacets> for LearningFacetsData {
    fn from(f: pb::LearningFacets) -> Self {
        Self {
            projects: f.projects,
            languages: f.languages,
        }
    }
}

/// Filter options passed to `KnowledgeService.ListLearnings`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListLearningsFilter {
    pub project: String,
    pub include_general: bool,
    pub languages: Vec<String>,
    pub languages_none: bool,
    pub include_agnostic: bool,
    pub category: pb::LearningCategory,
    pub status: pb::LearningStatus,
    pub all_statuses: bool,
    pub q: String,
    pub limit: i32,
    pub include_overlaps: bool,
    pub include_facets: bool,
}

/// Full list result from `KnowledgeService.ListLearnings`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LearningsListResult {
    pub learnings: Vec<LearningItem>,
    pub overlaps: HashMap<String, Vec<SimilarLearningItem>>,
    pub facets: LearningFacetsData,
}

impl From<pb::ListLearningsResponse> for LearningsListResult {
    fn from(resp: pb::ListLearningsResponse) -> Self {
        let overlaps = resp
            .overlaps
            .into_iter()
            .map(|(k, list)| (k, list.items.into_iter().map(Into::into).collect()))
            .collect();
        Self {
            learnings: resp.learnings.into_iter().map(Into::into).collect(),
            overlaps,
            facets: resp.facets.map(Into::into).unwrap_or_default(),
        }
    }
}

/// Payload used to create or consolidate a learning via `SaveLearning` or `ApplyLearningMerge`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveLearningParams {
    pub id: String,
    pub project: String,
    pub languages: Vec<String>,
    pub category: pb::LearningCategory,
    pub title: String,
    pub content: String,
    pub evidence: String,
    pub status: pb::LearningStatus,
    pub source_agent: String,
    pub create_only: bool,
}

impl From<SaveLearningParams> for pb::SaveLearningRequest {
    fn from(p: SaveLearningParams) -> Self {
        Self {
            id: p.id,
            project: p.project,
            languages: p.languages,
            category: p.category as i32,
            title: p.title,
            content: p.content,
            evidence: p.evidence,
            status: p.status as i32,
            source_agent: p.source_agent,
            create_only: p.create_only,
        }
    }
}

/// Response returned by `KnowledgeService.SaveLearning`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SaveLearningResult {
    pub learning: LearningItem,
    pub warning: String,
    pub similar: Vec<SimilarLearningItem>,
}

/// AI-synthesized consolidation draft returned by `KnowledgeService.DraftLearningMerge`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DraftLearningMergeResult {
    pub source_ids: Vec<String>,
    pub id: String,
    pub project: String,
    pub languages: Vec<String>,
    pub category: pb::LearningCategory,
    pub title: String,
    pub content: String,
    pub evidence: String,
    pub status: pb::LearningStatus,
    pub warnings: Vec<String>,
}

impl From<pb::DraftLearningMergeResponse> for DraftLearningMergeResult {
    fn from(resp: pb::DraftLearningMergeResponse) -> Self {
        Self {
            source_ids: resp.source_ids,
            id: resp.id,
            project: resp.project,
            languages: resp.languages,
            category: proto_enum(resp.category),
            title: resp.title,
            content: resp.content,
            evidence: resp.evidence,
            status: proto_enum(resp.status),
            warnings: resp.warnings,
        }
    }
}

/// Final commit parameters for `KnowledgeService.ApplyLearningMerge`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyLearningMergeParams {
    pub source_ids: Vec<String>,
    pub target: SaveLearningParams,
}

/// Result returned by `KnowledgeService.ApplyLearningMerge`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyLearningMergeResult {
    pub learning: LearningItem,
    pub deleted_ids: Vec<String>,
}

/// Curated external reading pointer returned by `KnowledgeService`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceItem {
    pub id: String,
    pub project: String,
    pub languages: Vec<String>,
    pub topics: Vec<String>,
    pub title: String,
    pub url: String,
    pub when_to_read: String,
    pub notes: String,
    pub source_agent: String,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl From<pb::Resource> for ResourceItem {
    fn from(r: pb::Resource) -> Self {
        Self {
            id: r.id,
            project: r.project,
            languages: r.languages,
            topics: r.topics,
            title: r.title,
            url: r.url,
            when_to_read: r.when_to_read,
            notes: r.notes,
            source_agent: r.source_agent,
            created_at: ts_seconds(r.created_at),
            updated_at: ts_seconds(r.updated_at),
        }
    }
}

/// Distinct filter facets returned by `KnowledgeService.ListResources`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceFacetsData {
    pub projects: Vec<String>,
    pub languages: Vec<String>,
    pub topics: Vec<String>,
}

impl From<pb::ResourceFacets> for ResourceFacetsData {
    fn from(f: pb::ResourceFacets) -> Self {
        Self {
            projects: f.projects,
            languages: f.languages,
            topics: f.topics,
        }
    }
}

/// Filter options passed to `KnowledgeService.ListResources`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListResourcesFilter {
    pub project: String,
    pub include_general: bool,
    pub languages: Vec<String>,
    pub languages_none: bool,
    pub include_agnostic: bool,
    pub topics: Vec<String>,
    pub q: String,
    pub limit: i32,
    pub include_facets: bool,
}

/// Full list result from `KnowledgeService.ListResources`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourcesListResult {
    pub resources: Vec<ResourceItem>,
    pub facets: ResourceFacetsData,
}

impl From<pb::ListResourcesResponse> for ResourcesListResult {
    fn from(resp: pb::ListResourcesResponse) -> Self {
        Self {
            resources: resp.resources.into_iter().map(Into::into).collect(),
            facets: resp.facets.map(Into::into).unwrap_or_default(),
        }
    }
}

/// Create or update payload for `KnowledgeService.SaveResource`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveResourceParams {
    pub id: String,
    pub project: String,
    pub languages: Vec<String>,
    pub topics: Vec<String>,
    pub title: String,
    pub url: String,
    pub when_to_read: String,
    pub notes: String,
    pub source_agent: String,
}

impl GrpcClient {
    /// Loads aggregated documents, notes, benchmarks, GitHub items, reviews, tutorials, resources, and jobs for one project.
    pub fn get_project_detail(&self, project: String) -> RpcCall<ProjectDetailData> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .get_project_detail(rpc_request(pb::GetProjectDetailRequest { project }))
                .await?
                .into_inner();
            Ok(ProjectDetailData::from(resp))
        })
    }

    /// Fetches a knowledge document at the current (`0`) or a specific historical revision.
    pub fn get_document(&self, id: String, revision: i32) -> RpcCall<DocumentFetchResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .get_document(rpc_request(pb::GetDocumentRequest { id, revision }))
                .await?
                .into_inner();
            Ok(DocumentFetchResult::from(resp))
        })
    }

    /// Lists incoming explicit `record_links` targeting a record.
    pub fn list_links(
        &self,
        target_kind: pb::RecordKind,
        target_id: String,
    ) -> RpcCall<Vec<RecordLinkItem>> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .list_links(rpc_request(pb::ListLinksRequest {
                    target_kind: target_kind as i32,
                    target_id,
                }))
                .await?
                .into_inner();
            Ok(resp.links.into_iter().map(Into::into).collect())
        })
    }

    /// Traverses graph links and semantic neighbors around a knowledge record.
    pub fn find_related(
        &self,
        kind: pb::RecordKind,
        id: String,
        depth: i32,
        limit: i32,
    ) -> RpcCall<RelatedRecordsResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .find_related(rpc_request(pb::FindRelatedRequest {
                    kind: kind as i32,
                    id,
                    depth,
                    limit,
                }))
                .await?
                .into_inner();
            Ok(RelatedRecordsResult::from(resp))
        })
    }

    /// Fetches a single note by ID.
    pub fn get_note(&self, id: String) -> RpcCall<NoteItem> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .get_note(rpc_request(pb::GetNoteRequest { id }))
                .await?
                .into_inner();
            let note = resp
                .note
                .ok_or_else(|| tonic::Status::not_found("note not found"))?;
            Ok(NoteItem::from(note))
        })
    }

    /// Loads global `AGENTS.md` instructions at revision `0` (latest) or an explicit revision.
    pub fn get_global_instructions(&self, revision: i32) -> RpcCall<GlobalInstructionsFetch> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .get_global_instructions(rpc_request(pb::GetGlobalInstructionsRequest { revision }))
                .await?
                .into_inner();
            Ok(GlobalInstructionsFetch::from(resp))
        })
    }

    /// Saves a new global `AGENTS.md` instructions revision.
    pub fn save_global_instructions(
        &self,
        content_md: String,
        source_agent: String,
    ) -> RpcCall<SaveGlobalInstructionsResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .save_global_instructions(rpc_request(pb::SaveGlobalInstructionsRequest {
                    content_md,
                    source_agent,
                }))
                .await?
                .into_inner();
            Ok(SaveGlobalInstructionsResult::from(resp))
        })
    }

    /// Lists learnings with optional facet counts and similarity overlaps.
    pub fn list_learnings(&self, filter: ListLearningsFilter) -> RpcCall<LearningsListResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .list_learnings(rpc_request(pb::ListLearningsRequest {
                    project: filter.project,
                    include_general: filter.include_general,
                    languages: filter.languages,
                    languages_none: filter.languages_none,
                    include_agnostic: filter.include_agnostic,
                    category: filter.category as i32,
                    status: filter.status as i32,
                    all_statuses: filter.all_statuses,
                    q: filter.q,
                    limit: filter.limit,
                    include_overlaps: filter.include_overlaps,
                    include_facets: filter.include_facets,
                }))
                .await?
                .into_inner();
            Ok(LearningsListResult::from(resp))
        })
    }

    /// Creates or saves a learning via `KnowledgeService.SaveLearning`.
    pub fn save_learning(&self, params: SaveLearningParams) -> RpcCall<SaveLearningResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .save_learning(rpc_request_with_timeout(
                    pb::SaveLearningRequest::from(params),
                    EMBED_RPC_TIMEOUT,
                ))
                .await?
                .into_inner();
            let learning = resp.learning.ok_or_else(|| {
                super::ApiError::Transport("missing saved learning in response".to_string())
            })?;
            Ok(SaveLearningResult {
                learning: learning.into(),
                warning: resp.warning,
                similar: resp.similar.into_iter().map(Into::into).collect(),
            })
        })
    }

    /// Atomically updates a learning's project and language scope.
    pub fn update_learning_scope(
        &self,
        id: String,
        project: String,
        languages: Vec<String>,
    ) -> RpcCall<LearningItem> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .update_learning_scope(rpc_request(pb::UpdateLearningScopeRequest {
                    id,
                    project,
                    languages,
                }))
                .await?
                .into_inner();
            let learning = resp.learning.ok_or_else(|| {
                super::ApiError::Transport("missing updated learning in response".to_string())
            })?;
            Ok(learning.into())
        })
    }

    /// Calls `KnowledgeService.DraftLearningMerge` to synthesize a consolidated candidate/active rule.
    pub fn draft_learning_merge(
        &self,
        source_ids: Vec<String>,
    ) -> RpcCall<DraftLearningMergeResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .draft_learning_merge(rpc_request_with_timeout(
                    pb::DraftLearningMergeRequest { source_ids },
                    AI_MERGE_RPC_TIMEOUT,
                ))
                .await?
                .into_inner();
            Ok(DraftLearningMergeResult::from(resp))
        })
    }

    /// Commits a reviewed learning merge and atomically deletes superseded source learnings.
    pub fn apply_learning_merge(
        &self,
        params: ApplyLearningMergeParams,
    ) -> RpcCall<ApplyLearningMergeResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .apply_learning_merge(rpc_request_with_timeout(
                    pb::ApplyLearningMergeRequest {
                        source_ids: params.source_ids,
                        target: Some(pb::SaveLearningRequest::from(params.target)),
                    },
                    EMBED_RPC_TIMEOUT,
                ))
                .await?
                .into_inner();
            let learning = resp.learning.ok_or_else(|| {
                super::ApiError::Transport("missing merged learning in response".to_string())
            })?;
            Ok(ApplyLearningMergeResult {
                learning: learning.into(),
                deleted_ids: resp.deleted_ids,
            })
        })
    }

    /// Deletes a learning by ID.
    pub fn delete_learning(&self, id: String) -> RpcCall<String> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .delete_learning(rpc_request(pb::DeleteLearningRequest { id }))
                .await?
                .into_inner();
            Ok(resp.deleted)
        })
    }

    /// Lists curated reading resources with optional facets.
    pub fn list_resources(&self, filter: ListResourcesFilter) -> RpcCall<ResourcesListResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .list_resources(rpc_request(pb::ListResourcesRequest {
                    project: filter.project,
                    include_general: filter.include_general,
                    languages: filter.languages,
                    languages_none: filter.languages_none,
                    include_agnostic: filter.include_agnostic,
                    topics: filter.topics,
                    q: filter.q,
                    limit: filter.limit,
                    include_facets: filter.include_facets,
                }))
                .await?
                .into_inner();
            Ok(ResourcesListResult::from(resp))
        })
    }

    /// Creates or updates a curated reading resource via `KnowledgeService.SaveResource`.
    pub fn save_resource(&self, params: SaveResourceParams) -> RpcCall<ResourceItem> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .save_resource(rpc_request_with_timeout(
                    pb::SaveResourceRequest {
                        id: params.id,
                        project: params.project,
                        languages: params.languages,
                        topics: params.topics,
                        title: params.title,
                        url: params.url,
                        when_to_read: params.when_to_read,
                        notes: params.notes,
                        source_agent: params.source_agent,
                    },
                    EMBED_RPC_TIMEOUT,
                ))
                .await?
                .into_inner();
            let resource = resp.resource.ok_or_else(|| {
                super::ApiError::Transport("missing saved resource in response".to_string())
            })?;
            Ok(resource.into())
        })
    }

    /// Deletes a curated reading resource by ID.
    pub fn delete_resource(&self, id: String) -> RpcCall<String> {
        self.spawn_unary(move |conn| async move {
            let mut client = knowledge_client(&conn);
            let resp = client
                .delete_resource(rpc_request(pb::DeleteResourceRequest { id }))
                .await?
                .into_inner();
            Ok(resp.deleted)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_format_csv_tokens_table() {
        struct CsvCase {
            raw: &'static str,
            want: &'static [&'static str],
        }
        let cases = [
            CsvCase { raw: "", want: &[] },
            CsvCase {
                raw: " , Go, RUST, go, , typescript ",
                want: &["go", "rust", "typescript"],
            },
            CsvCase {
                raw: "postgres, sql, POSTGRES",
                want: &["postgres", "sql"],
            },
        ];

        for case in cases {
            let parsed = parse_csv_tokens(case.raw);
            let expected: Vec<String> = case.want.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(parsed, expected);
        }
        assert_eq!(
            format_csv_tokens(&["go".to_string(), "rust".to_string()]),
            "go, rust"
        );
    }

    #[test]
    fn format_benchmark_value_and_delta_table() {
        struct ValueCase {
            value: f64,
            unit: &'static str,
            want: &'static str,
        }
        let value_cases = [
            ValueCase {
                value: 82.0,
                unit: "ms",
                want: "82 ms",
            },
            ValueCase {
                value: 2.35,
                unit: "ms",
                want: "2.35 ms",
            },
            ValueCase {
                value: 1234.5,
                unit: "ops/s",
                want: "1234.5 ops/s",
            },
            ValueCase {
                value: 0.005,
                unit: "",
                want: "0.005",
            },
            ValueCase {
                value: f64::NAN,
                unit: "ms",
                want: "-",
            },
        ];
        for case in value_cases {
            assert_eq!(format_benchmark_value(case.value, case.unit), case.want);
        }

        struct DeltaCase {
            delta: Option<f64>,
            want: &'static str,
        }
        let delta_cases = [
            DeltaCase {
                delta: None,
                want: "-",
            },
            DeltaCase {
                delta: Some(f64::INFINITY),
                want: "-",
            },
            DeltaCase {
                delta: Some(-0.02),
                want: "+0.0%",
            },
            DeltaCase {
                delta: Some(12.34),
                want: "+12.3%",
            },
            DeltaCase {
                delta: Some(-4.56),
                want: "-4.6%",
            },
        ];
        for case in delta_cases {
            assert_eq!(format_benchmark_delta(case.delta), case.want);
        }
    }

    #[test]
    fn knowledge_record_kind_parsing_table() {
        struct KindCase {
            raw: &'static str,
            want: KnowledgeRecordKind,
            label: &'static str,
        }
        let cases = [
            KindCase {
                raw: "DOC",
                want: KnowledgeRecordKind::Doc,
                label: "doc",
            },
            KindCase {
                raw: "document",
                want: KnowledgeRecordKind::Doc,
                label: "doc",
            },
            KindCase {
                raw: "note",
                want: KnowledgeRecordKind::Note,
                label: "note",
            },
            KindCase {
                raw: "github_item",
                want: KnowledgeRecordKind::Github,
                label: "github",
            },
            KindCase {
                raw: "review",
                want: KnowledgeRecordKind::Review,
                label: "review",
            },
            KindCase {
                raw: "tutorial",
                want: KnowledgeRecordKind::Tutorial,
                label: "tutorial",
            },
            KindCase {
                raw: "benchmark",
                want: KnowledgeRecordKind::Benchmark,
                label: "benchmark",
            },
            KindCase {
                raw: "chat",
                want: KnowledgeRecordKind::Other("chat".to_string()),
                label: "chat",
            },
        ];
        for case in cases {
            let parsed = KnowledgeRecordKind::from_proto_str(case.raw);
            assert_eq!(parsed, case.want);
            assert_eq!(parsed.label(), case.label);
        }
    }
}
