//! Knowledge base DTOs, constants, validation helpers, and metric comparison utilities.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::error::ApiError;

/// Vector dimension count stored for knowledge base chunk embeddings.
pub const KB_EMBEDDING_DIMENSIONS: usize = 1536;
/// Default embedding model identifier for knowledge base chunks.
pub const KB_EMBEDDING_MODEL: &str = "gemini-embedding-2";
/// Maximum number of unique tags allowed on one knowledge base document.
pub const KB_MAX_TAGS: usize = 32;
/// Maximum byte length allowed for one normalized tag.
pub const KB_MAX_TAG_BYTES: usize = 64;
/// Maximum byte length allowed for one project slug.
pub const KB_MAX_SLUG_BYTES: usize = 64;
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

fn deserialize_optional_nullable<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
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

impl KbDocumentKind {
    /// Returns the lowercase snake_case label for this document kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Doc => "doc",
            Self::Note => "note",
        }
    }
}

impl fmt::Display for KbDocumentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for KbDocumentKind {
    type Err = ApiError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("doc") {
            Ok(Self::Doc)
        } else if trimmed.eq_ignore_ascii_case("note") {
            Ok(Self::Note)
        } else {
            Err(ApiError::invalid_argument(format!(
                "invalid kb document kind: {trimmed}"
            )))
        }
    }
}

/// Project record stored in the knowledge base.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbProject {
    /// Canonical lowercase slug that identifies this project.
    pub slug: String,
    /// Human-readable project name.
    pub name: String,
    /// Optional slug of the parent project.
    pub parent_slug: Option<String>,
    /// Short description of the project.
    pub description: String,
    /// Associated repository full name in `owner/repo` format.
    pub repo_full_name: String,
    /// Arbitrary JSON object metadata for this project.
    pub metadata_json: Value,
    /// Timestamp when the project was created.
    pub created_at: DateTime<Utc>,
    /// Timestamp when the project was last updated.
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

/// Request payload to update selected fields of a knowledge base project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchKbProjectRequest {
    /// Updated human-readable project name.
    #[serde(default)]
    pub name: Option<String>,
    /// Updated parent slug. Omitted leaves it unchanged; `null` clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_nullable"
    )]
    pub parent_slug: Option<Option<String>>,
    /// Updated project description.
    #[serde(default)]
    pub description: Option<String>,
    /// Updated repository full name.
    #[serde(default)]
    pub repo_full_name: Option<String>,
    /// Updated JSON object metadata.
    #[serde(default)]
    pub metadata_json: Option<Value>,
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
    /// Matching project records.
    pub projects: Vec<KbProject>,
}

/// Metadata summary for a knowledge base document without its body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbDocumentSummary {
    /// Stable document identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Entry classification.
    pub kind: KbDocumentKind,
    /// Document title.
    pub title: String,
    /// Logical source reference used for idempotent updates.
    pub source_ref: String,
    /// Normalized unique tags sorted alphabetically.
    pub tags: Vec<String>,
    /// Hex-encoded SHA-256 hash of the document body.
    pub content_sha256: String,
    /// Embedding model used for the document chunks.
    pub embedding_model: String,
    /// Timestamp when the document was created.
    pub created_at: DateTime<Utc>,
    /// Timestamp when the document was last updated.
    pub updated_at: DateTime<Utc>,
}

/// Full knowledge base document including its Markdown body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbDocumentDetail {
    /// Stable document identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Entry classification.
    pub kind: KbDocumentKind,
    /// Document title.
    pub title: String,
    /// Logical source reference used for idempotent updates.
    pub source_ref: String,
    /// Markdown document body.
    pub body_md: String,
    /// Normalized unique tags sorted alphabetically.
    pub tags: Vec<String>,
    /// Hex-encoded SHA-256 hash of the document body.
    pub content_sha256: String,
    /// Embedding model used for the document chunks.
    pub embedding_model: String,
    /// Timestamp when the document was created.
    pub created_at: DateTime<Utc>,
    /// Timestamp when the document was last updated.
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
    /// Saved document with its full body.
    pub document: KbDocumentDetail,
    /// Number of text chunks stored for the document.
    pub chunk_count: usize,
    /// Number of chunks that received vector embeddings.
    pub embedded_chunks: usize,
    /// Optional warning when embedding generation degraded.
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
    /// Matching document summaries.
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
    /// Owning document identifier.
    pub doc_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Entry classification.
    pub kind: KbDocumentKind,
    /// Document title.
    pub title: String,
    /// Logical source reference.
    pub source_ref: String,
    /// Normalized document tags.
    pub tags: Vec<String>,
    /// Nearest Markdown heading for the matching chunk.
    pub heading: String,
    /// Snippet text from the matching chunk.
    pub excerpt: String,
    /// Combined relevance score.
    pub score: f64,
    /// Last update timestamp of the document.
    pub updated_at: DateTime<Utc>,
}

/// Response returned from knowledge base search.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KbSearchResponse {
    /// Ranked search hits.
    pub hits: Vec<KbSearchHit>,
    /// True when vector embeddings contributed to ranking.
    pub used_embeddings: bool,
    /// Optional warning when search fell back to lexical ranking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Stored benchmark result record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbBenchmark {
    /// Stable benchmark identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Benchmark suite name.
    pub suite: String,
    /// Benchmark case name.
    pub name: String,
    /// Git commit SHA associated with this run.
    pub commit_sha: String,
    /// Git branch name associated with this run.
    pub branch: String,
    /// Environment label such as machine or runner name.
    pub env_label: String,
    /// JSON object of measured metrics.
    pub metrics_json: Value,
    /// JSON object of benchmark parameters.
    pub params_json: Value,
    /// Optional Markdown notes for this run.
    pub notes_md: String,
    /// Timestamp when the benchmark was recorded.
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
    /// Baseline numeric value.
    pub baseline: f64,
    /// Current numeric value.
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
    /// Identifier of the compared benchmark record.
    pub benchmark_id: String,
    /// Sorted list of comparable numeric metric deltas.
    pub deltas: Vec<KbMetricDelta>,
}

/// Response returned from querying benchmarks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QueryKbBenchmarksResponse {
    /// Matching benchmark records.
    pub benchmarks: Vec<KbBenchmark>,
    /// Selected baseline benchmark, if requested and found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<KbBenchmark>,
    /// Per-benchmark metric comparisons against `baseline`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comparisons: Vec<KbBenchmarkComparison>,
}

/// Validates and normalizes a knowledge base project slug.
///
/// The normalized slug is trimmed, lowercased ASCII, `1..=64` bytes long,
/// starts with `[a-z0-9]`, uses only `[a-z0-9._-]`, and contains no `".."`.
pub fn validate_kb_project_slug(raw: &str) -> Result<String, ApiError> {
    let slug = raw.trim().to_ascii_lowercase();
    if slug.is_empty() || slug.len() > KB_MAX_SLUG_BYTES {
        return Err(ApiError::invalid_argument(format!(
            "project slug must be 1 to {KB_MAX_SLUG_BYTES} bytes"
        )));
    }
    let bytes = slug.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(ApiError::invalid_argument(
            "project slug must start with an ASCII letter or digit",
        ));
    }
    if slug.contains("..") {
        return Err(ApiError::invalid_argument(
            "project slug must not contain consecutive dots",
        ));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ApiError::invalid_argument(
            "project slug may contain only ASCII letters, digits, '.', '_', and '-'",
        ));
    }
    Ok(slug)
}

/// Normalizes, validates, deduplicates, and sorts knowledge base tags.
pub fn normalize_kb_tags(tags: &[String]) -> Result<Vec<String>, ApiError> {
    let mut unique = BTreeSet::new();
    for tag in tags {
        let normalized = tag.trim().to_lowercase();
        if normalized.is_empty() {
            continue;
        }
        if normalized.chars().any(char::is_control) {
            return Err(ApiError::invalid_argument(
                "tags must not contain control characters",
            ));
        }
        if normalized.contains(',') {
            return Err(ApiError::invalid_argument("tag cannot contain ','"));
        }
        if normalized.len() > KB_MAX_TAG_BYTES {
            return Err(ApiError::invalid_argument(format!(
                "tag must not exceed {KB_MAX_TAG_BYTES} bytes"
            )));
        }
        unique.insert(normalized);
    }
    if unique.len() > KB_MAX_TAGS {
        return Err(ApiError::invalid_argument(format!(
            "at most {KB_MAX_TAGS} unique tags are allowed"
        )));
    }
    Ok(unique.into_iter().collect())
}

/// Validates that `value` is a JSON object and optionally checks that it is not empty.
pub fn validate_json_object(
    value: &Value,
    field: &str,
    require_non_empty: bool,
) -> Result<(), ApiError> {
    let Some(map) = value.as_object() else {
        return Err(ApiError::invalid_argument(format!(
            "{field} must be a JSON object"
        )));
    };
    if require_non_empty && map.is_empty() {
        return Err(ApiError::invalid_argument(format!(
            "{field} must not be empty"
        )));
    }
    Ok(())
}

/// Validates an optional positive query limit and clamps it to `max_limit`.
pub fn clamp_limit(raw: Option<i64>, default_limit: i64, max_limit: i64) -> Result<i64, ApiError> {
    let Some(limit) = raw else {
        return Ok(default_limit);
    };
    if limit <= 0 {
        return Err(ApiError::invalid_argument(
            "limit must be greater than zero",
        ));
    }
    Ok(limit.min(max_limit))
}

fn flatten_numeric_metrics(value: &Value, prefix: &str, out: &mut BTreeMap<String, f64>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let next_key = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_numeric_metrics(child, &next_key, out);
            }
        }
        Value::Number(num) => {
            if !prefix.is_empty()
                && let Some(val) = num.as_f64()
                && val.is_finite()
            {
                out.insert(prefix.to_string(), val);
            }
        }
        Value::Null | Value::Bool(_) | Value::String(_) | Value::Array(_) => {}
    }
}

/// Computes sorted numeric metric deltas for finite leaf numbers shared by two JSON values.
pub fn compute_metric_deltas(baseline: &Value, current: &Value) -> Vec<KbMetricDelta> {
    let mut base_map = BTreeMap::new();
    let mut curr_map = BTreeMap::new();
    flatten_numeric_metrics(baseline, "", &mut base_map);
    flatten_numeric_metrics(current, "", &mut curr_map);

    let mut deltas = Vec::new();
    for (metric, baseline_val) in base_map {
        let Some(&current_val) = curr_map.get(&metric) else {
            continue;
        };
        let delta = current_val - baseline_val;
        if !delta.is_finite() {
            continue;
        }
        let delta_pct = if baseline_val == 0.0 {
            None
        } else {
            let pct = (delta / baseline_val) * 100.0;
            pct.is_finite().then_some(pct)
        };
        deltas.push(KbMetricDelta {
            metric,
            baseline: baseline_val,
            current: current_val,
            delta,
            delta_pct,
        });
    }
    deltas
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn validate_kb_project_slug_checks_valid_and_invalid_inputs() {
        let max_len = "a".repeat(KB_MAX_SLUG_BYTES);
        let too_long = "a".repeat(KB_MAX_SLUG_BYTES + 1);
        let cases = [
            ("simple", "krakozhia", Ok("krakozhia")),
            ("case_fold_and_trim", "  My_Repo-2.0  ", Ok("my_repo-2.0")),
            ("digit_start", "0abc", Ok("0abc")),
            ("single_char", "z", Ok("z")),
            ("max_len", max_len.as_str(), Ok(max_len.as_str())),
            ("empty", "", Err(())),
            ("whitespace_only", "   ", Err(())),
            ("too_long", too_long.as_str(), Err(())),
            ("leading_dot", ".hidden", Err(())),
            ("leading_dash", "-dash", Err(())),
            ("leading_underscore", "_under", Err(())),
            ("single_dot", ".", Err(())),
            ("double_dot", "..", Err(())),
            ("embedded_double_dot", "a..b", Err(())),
            ("trailing_double_dot", "a..", Err(())),
            ("contains_slash", "a/b", Err(())),
            ("contains_space", "a b", Err(())),
            ("contains_unicode", "proj-ф", Err(())),
        ];

        for (name, input, expected) in cases {
            let actual = validate_kb_project_slug(input);
            match expected {
                Ok(want) => {
                    assert_eq!(actual.as_deref(), Ok(want), "case {name}");
                }
                Err(()) => {
                    let err = actual.expect_err(&format!("case {name} should fail"));
                    assert_eq!(err.code, ErrorCode::InvalidArgument, "case {name}");
                }
            }
        }
    }

    #[test]
    fn normalize_kb_tags_normalizes_and_validates_inputs() {
        let max_tag = "t".repeat(KB_MAX_TAG_BYTES);
        let too_long_tag = "t".repeat(KB_MAX_TAG_BYTES + 1);
        let exact_max_tags: Vec<String> = (0..KB_MAX_TAGS).map(|i| format!("tag-{i:02}")).collect();
        let over_max_tags: Vec<String> = (0..=KB_MAX_TAGS).map(|i| format!("tag-{i:02}")).collect();
        let dup_over_limit: Vec<String> = (0..=KB_MAX_TAGS).map(|_| "Same".to_string()).collect();
        let cases = [
            ("empty_slice", vec![], Ok(vec![])),
            (
                "skip_empty_and_trim_lower_dedup_sort",
                vec![
                    "  Rust ".to_string(),
                    "".to_string(),
                    "   ".to_string(),
                    "api".to_string(),
                    "RUST".to_string(),
                    "Api".to_string(),
                ],
                Ok(vec!["api".to_string(), "rust".to_string()]),
            ),
            ("max_tag_bytes", vec![max_tag.clone()], Ok(vec![max_tag])),
            (
                "max_unique_tags",
                exact_max_tags.clone(),
                Ok(exact_max_tags),
            ),
            (
                "duplicates_do_not_exceed_limit",
                dup_over_limit,
                Ok(vec!["same".to_string()]),
            ),
            ("control_newline", vec!["a\nb".to_string()], Err(())),
            ("control_nul", vec!["a\0b".to_string()], Err(())),
            ("control_del", vec!["a\x7fb".to_string()], Err(())),
            ("contains_comma", vec!["a,b".to_string()], Err(())),
            ("too_long_tag", vec![too_long_tag], Err(())),
            ("multibyte_too_long_tag", vec!["é".repeat(33)], Err(())),
            ("too_many_unique_tags", over_max_tags, Err(())),
        ];

        for (name, input, expected) in cases {
            let actual = normalize_kb_tags(&input);
            match expected {
                Ok(want) => assert_eq!(actual, Ok(want), "case {name}"),
                Err(()) => {
                    let err = actual.expect_err(&format!("case {name} should fail"));
                    assert_eq!(err.code, ErrorCode::InvalidArgument, "case {name}");
                }
            }
        }
    }

    #[test]
    fn validate_json_object_enforces_type_and_non_empty_flag() {
        let cases = [
            ("non_empty_allowed", json!({"a": 1}), false, true),
            ("non_empty_required", json!({"a": 1}), true, true),
            ("empty_allowed", json!({}), false, true),
            ("empty_rejected", json!({}), true, false),
            ("array_rejected", json!([1, 2]), false, false),
            ("null_rejected", json!(null), false, false),
            ("string_rejected", json!("text"), false, false),
            ("number_rejected", json!(42), false, false),
            ("bool_rejected", json!(true), false, false),
        ];

        for (name, value, require_non_empty, want_ok) in cases {
            let actual = validate_json_object(&value, "metrics_json", require_non_empty);
            assert_eq!(actual.is_ok(), want_ok, "case {name}: {actual:?}");
            if let Err(err) = actual {
                assert_eq!(err.code, ErrorCode::InvalidArgument, "case {name}");
                assert!(err.message.contains("metrics_json"), "case {name}");
            }
        }
    }

    #[test]
    fn clamp_limit_handles_defaults_bounds_and_invalid_values() {
        let cases = [
            ("none_uses_default", None, 10, 50, Ok(10)),
            ("in_range", Some(25), 10, 50, Ok(25)),
            ("at_max", Some(50), 10, 50, Ok(50)),
            ("above_max_clamped", Some(120), 10, 50, Ok(50)),
            ("zero_rejected", Some(0), 10, 50, Err(())),
            ("negative_rejected", Some(-5), 10, 50, Err(())),
        ];

        for (name, raw, default_limit, max_limit, expected) in cases {
            let actual = clamp_limit(raw, default_limit, max_limit);
            match expected {
                Ok(want) => assert_eq!(actual, Ok(want), "case {name}"),
                Err(()) => {
                    let err = actual.expect_err(&format!("case {name} should fail"));
                    assert_eq!(err.code, ErrorCode::InvalidArgument, "case {name}");
                }
            }
        }
    }

    #[test]
    fn patch_kb_project_request_distinguishes_omitted_null_and_value_parent_slug() {
        let cases = [
            ("omitted", r#"{}"#, None),
            ("explicit_null", r#"{"parent_slug":null}"#, Some(None)),
            (
                "string_value",
                r#"{"parent_slug":"parent"}"#,
                Some(Some("parent".to_string())),
            ),
        ];

        for (name, raw, want_parent_slug) in cases {
            let parsed: PatchKbProjectRequest = serde_json::from_str(raw).expect("parse patch");
            assert_eq!(parsed.parent_slug, want_parent_slug, "case {name}");
        }
    }

    #[test]
    fn kb_document_kind_supports_serde_display_and_from_str() {
        let roundtrip_cases = [
            ("doc", KbDocumentKind::Doc, "doc", "\"doc\""),
            ("note", KbDocumentKind::Note, "note", "\"note\""),
        ];
        for (name, kind, want_str, want_json) in roundtrip_cases {
            assert_eq!(kind.as_str(), want_str, "case {name}");
            assert_eq!(kind.to_string(), want_str, "case {name}");
            let serialized = serde_json::to_string(&kind).expect("serialize kind");
            assert_eq!(serialized, want_json, "case {name}");
            let decoded: KbDocumentKind = serde_json::from_str(&serialized).expect("decode kind");
            assert_eq!(decoded, kind, "case {name}");
        }

        let parse_cases = [
            ("lower_doc", "doc", Ok(KbDocumentKind::Doc)),
            ("trimmed_upper_doc", "  DOC ", Ok(KbDocumentKind::Doc)),
            ("lower_note", "note", Ok(KbDocumentKind::Note)),
            ("mixed_case_note", " NoTe\t", Ok(KbDocumentKind::Note)),
            ("empty", "", Err(())),
            ("unknown", "spec", Err(())),
        ];
        for (name, input, expected) in parse_cases {
            let actual = KbDocumentKind::from_str(input);
            match expected {
                Ok(want) => assert_eq!(actual, Ok(want), "case {name}"),
                Err(()) => {
                    let err = actual.expect_err(&format!("case {name} should fail"));
                    assert_eq!(err.code, ErrorCode::InvalidArgument, "case {name}");
                }
            }
        }
    }

    #[test]
    fn compute_metric_deltas_flattens_and_handles_edge_cases() {
        let cases = [
            (
                "flat_and_nested_sorted",
                json!({
                    "z_latency_ms": 100.0,
                    "a": {"p99": 20.0, "p50": 10.0},
                    "only_base": 5.0,
                    "label": "v1",
                    "arr": [1, 2],
                    "flag": true,
                    "empty": null
                }),
                json!({
                    "z_latency_ms": 80.0,
                    "a": {"p99": 25.0, "p50": 10.0},
                    "only_curr": 7.0,
                    "label": "v2",
                    "arr": [3, 4],
                    "flag": false,
                    "empty": null
                }),
                vec![
                    KbMetricDelta {
                        metric: "a.p50".to_string(),
                        baseline: 10.0,
                        current: 10.0,
                        delta: 0.0,
                        delta_pct: Some(0.0),
                    },
                    KbMetricDelta {
                        metric: "a.p99".to_string(),
                        baseline: 20.0,
                        current: 25.0,
                        delta: 5.0,
                        delta_pct: Some(25.0),
                    },
                    KbMetricDelta {
                        metric: "z_latency_ms".to_string(),
                        baseline: 100.0,
                        current: 80.0,
                        delta: -20.0,
                        delta_pct: Some(-20.0),
                    },
                ],
            ),
            (
                "zero_baseline_omits_delta_pct",
                json!({"errors": 0.0}),
                json!({"errors": 3.0}),
                vec![KbMetricDelta {
                    metric: "errors".to_string(),
                    baseline: 0.0,
                    current: 3.0,
                    delta: 3.0,
                    delta_pct: None,
                }],
            ),
            (
                "negative_baseline",
                json!({"score": -10.0}),
                json!({"score": -5.0}),
                vec![KbMetricDelta {
                    metric: "score".to_string(),
                    baseline: -10.0,
                    current: -5.0,
                    delta: 5.0,
                    delta_pct: Some(-50.0),
                }],
            ),
            (
                "type_mismatch_and_missing_ignored",
                json!({"m": "10", "n": 1}),
                json!({"m": 10, "n": "1"}),
                vec![],
            ),
            ("non_object_roots_ignored", json!(5), json!(10), vec![]),
            (
                "overflow_delta_skipped",
                json!({"huge": -1e308}),
                json!({"huge": 1e308}),
                vec![],
            ),
            (
                "overflow_delta_pct_omitted",
                json!({"ratio": 1e-308}),
                json!({"ratio": 1e308}),
                vec![KbMetricDelta {
                    metric: "ratio".to_string(),
                    baseline: 1e-308,
                    current: 1e308,
                    delta: 1e308,
                    delta_pct: None,
                }],
            ),
        ];

        for (name, baseline, current, want) in cases {
            let actual = compute_metric_deltas(&baseline, &current);
            assert_eq!(actual, want, "case {name}");
        }
    }
}
