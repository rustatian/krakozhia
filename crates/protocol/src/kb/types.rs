//! Knowledge base constants and wire DTOs.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Vector dimension count stored for knowledge base chunk embeddings.
pub const KB_EMBEDDING_DIMENSIONS: usize = 1536;
/// Default embedding model identifier for knowledge base chunks.
pub const KB_EMBEDDING_MODEL: &str = "gemini-embedding-2";
/// Maximum byte length allowed for one knowledge base document body.
pub const KB_MAX_DOC_BYTES: usize = 1024 * 1024;
/// Maximum number of chunks allowed for one knowledge base document.
pub const KB_MAX_CHUNKS: usize = 512;
/// Default limit for list endpoints and list tools.
pub const KB_DEFAULT_LIST_LIMIT: i64 = 50;
/// Maximum limit for list endpoints and list tools.
pub const KB_MAX_LIST_LIMIT: i64 = 200;
/// Default limit for knowledge base search requests.
pub const KB_DEFAULT_SEARCH_LIMIT: i64 = 10;
/// Maximum limit for knowledge base search requests.
pub const KB_MAX_SEARCH_LIMIT: i64 = 50;

fn empty_json_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// Classification for a knowledge base entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbDocumentKind {
    /// Structured reference document.
    #[default]
    Doc,
    /// Short engineering note or decision record.
    Note,
}

impl_str_enum!(KbDocumentKind, "kb document kind", {
    Doc => "doc",
    Note => "note",
});

/// Project record stored in the knowledge base.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbProject {
    pub slug: String,
    pub name: String,
    pub parent_slug: Option<String>,
    pub description: String,
    pub repo_full_name: String,
    pub metadata_json: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Request payload to create or update a knowledge base project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpsertKbProjectRequest {
    /// Canonical project slug.
    pub slug: String,
    /// Human-readable project name.
    pub name: String,
    /// Optional slug of the parent project.
    #[serde(default)]
    pub parent_slug: Option<String>,
    /// Short description of the project.
    #[serde(default)]
    pub description: String,
    /// Associated repository full name in `owner/repo` format.
    #[serde(default)]
    pub repo_full_name: String,
    /// Arbitrary JSON object metadata for this project.
    #[serde(default = "empty_json_object")]
    pub metadata_json: Value,
}

/// Request payload to list knowledge base projects.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListKbProjectsRequest {
    /// Optional parent slug filter.
    #[serde(default)]
    pub parent_slug: Option<String>,
}

/// Wrapper response containing knowledge base projects.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbListProjectsResponse {
    pub projects: Vec<KbProject>,
}

/// Metadata summary for a knowledge base document without its body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbDocumentSummary {
    pub id: String,
    pub project_slug: String,
    pub kind: KbDocumentKind,
    pub title: String,
    pub source_ref: String,
    pub tags: Vec<String>,
    pub content_sha256: String,
    pub embedding_model: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Full knowledge base document including its Markdown body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbDocumentDetail {
    pub id: String,
    pub project_slug: String,
    pub kind: KbDocumentKind,
    pub title: String,
    pub source_ref: String,
    pub body_md: String,
    pub tags: Vec<String>,
    pub content_sha256: String,
    pub embedding_model: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Request payload to create or update a knowledge base document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SaveKbDocRequest {
    /// Owning project slug.
    pub project_slug: String,
    /// Entry classification.
    #[serde(default)]
    pub kind: KbDocumentKind,
    /// Document title.
    pub title: String,
    /// Markdown document body.
    pub body_md: String,
    /// Optional logical source reference for idempotent updates.
    #[serde(default)]
    pub source_ref: String,
    /// Optional list of tags to normalize and attach.
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Response returned after saving a knowledge base document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveKbDocResponse {
    pub document: KbDocumentDetail,
    pub chunk_count: usize,
    pub embedded_chunks: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Request payload to fetch one knowledge base document by ID or project and source reference.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetKbDocRequest {
    /// Stable document identifier.
    #[serde(default)]
    pub id: Option<String>,
    /// Project slug used with `source_ref`.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Source reference used with `project_slug`.
    #[serde(default)]
    pub source_ref: Option<String>,
}

/// Request payload to list knowledge base documents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListKbDocsRequest {
    /// Optional project slug scope.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Include documents from ancestor projects when true.
    #[serde(default)]
    pub include_parents: bool,
    /// Include documents from descendant projects when true.
    #[serde(default)]
    pub include_children: bool,
    /// Optional exact source reference filter.
    #[serde(default)]
    pub source_ref: Option<String>,
    /// Optional document kind filter.
    #[serde(default)]
    pub kind: Option<KbDocumentKind>,
    /// Optional tags that matching documents must contain.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional maximum number of documents to return.
    #[serde(default)]
    pub limit: Option<i64>,
}

/// Wrapper response containing knowledge base document summaries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbListDocsResponse {
    pub documents: Vec<KbDocumentSummary>,
}

/// Request payload to search knowledge base documents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KbSearchRequest {
    /// Search query text.
    pub query: String,
    /// Optional project slug scope.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Include documents from ancestor projects when true.
    #[serde(default)]
    pub include_parents: bool,
    /// Include documents from descendant projects when true.
    #[serde(default)]
    pub include_children: bool,
    /// Optional document kind filter.
    #[serde(default)]
    pub kind: Option<KbDocumentKind>,
    /// Optional tags that matching documents must contain.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional maximum number of search hits to return.
    #[serde(default)]
    pub limit: Option<i64>,
}

/// Ranked search result chunk returned from hybrid or lexical search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KbSearchHit {
    pub doc_id: String,
    pub project_slug: String,
    pub kind: KbDocumentKind,
    pub title: String,
    pub source_ref: String,
    pub tags: Vec<String>,
    pub heading: String,
    pub excerpt: String,
    pub score: f64,
    pub updated_at: DateTime<Utc>,
}

/// Response returned from knowledge base search.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KbSearchResponse {
    pub hits: Vec<KbSearchHit>,
    pub used_embeddings: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Stored benchmark result record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbBenchmark {
    pub id: String,
    pub project_slug: String,
    pub suite: String,
    pub name: String,
    pub commit_sha: String,
    pub branch: String,
    pub env_label: String,
    pub metrics_json: Value,
    pub params_json: Value,
    pub notes_md: String,
    pub recorded_at: DateTime<Utc>,
}

/// Request payload to record a benchmark run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordKbBenchmarkRequest {
    /// Owning project slug.
    pub project_slug: String,
    /// Benchmark suite name.
    pub suite: String,
    /// Benchmark case name.
    pub name: String,
    /// Non-empty JSON object of measured metrics.
    pub metrics_json: Value,
    /// Optional Git commit SHA.
    #[serde(default)]
    pub commit_sha: String,
    /// Optional Git branch name.
    #[serde(default)]
    pub branch: String,
    /// Optional environment label.
    #[serde(default)]
    pub env_label: String,
    /// Optional JSON object of benchmark parameters.
    #[serde(default = "empty_json_object")]
    pub params_json: Value,
    /// Optional Markdown notes.
    #[serde(default)]
    pub notes_md: String,
}

/// Request payload to query stored benchmarks and optional baseline comparisons.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QueryKbBenchmarksRequest {
    /// Owning project slug.
    pub project_slug: String,
    /// Optional suite filter.
    #[serde(default)]
    pub suite: Option<String>,
    /// Optional benchmark name filter.
    #[serde(default)]
    pub name: Option<String>,
    /// Optional exact commit SHA filter.
    #[serde(default)]
    pub commit_sha: Option<String>,
    /// Optional environment label filter.
    #[serde(default)]
    pub env_label: Option<String>,
    /// Optional benchmark ID to use as the comparison baseline.
    #[serde(default)]
    pub baseline_id: Option<String>,
    /// Optional commit SHA to select a baseline benchmark.
    #[serde(default)]
    pub baseline_commit_sha: Option<String>,
    /// Optional maximum number of benchmark records to return.
    #[serde(default)]
    pub limit: Option<i64>,
}

/// Numeric difference between a baseline metric and a current metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KbMetricDelta {
    /// Dotted metric path inside `metrics_json`.
    pub metric: String,
    pub baseline: f64,
    pub current: f64,
    /// Difference computed as `current - baseline`.
    pub delta: f64,
    /// Percentage change relative to `baseline`, omitted when undefined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_pct: Option<f64>,
}

/// Metric deltas comparing one benchmark record against a selected baseline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KbBenchmarkComparison {
    pub benchmark_id: String,
    pub deltas: Vec<KbMetricDelta>,
}

/// Response returned from querying benchmarks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueryKbBenchmarksResponse {
    pub benchmarks: Vec<KbBenchmark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<KbBenchmark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comparisons: Vec<KbBenchmarkComparison>,
}
