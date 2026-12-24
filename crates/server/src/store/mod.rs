//! PostgreSQL store error types, pool wrapper, enum codecs, and shared helpers.

use std::collections::BTreeSet;

use krakozhia_api::error::{ApiError, ErrorCode};
use krakozhia_api::secrets::{redact_error, scan_secrets};
use krakozhia_api::types::{
    FileChangeType, ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditPromptPhase,
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewFindingCategory, ReviewFindingHumanDecision,
    ReviewFindingLikelihood, ReviewFindingReference, ReviewFindingSeverity, ReviewFindingSide,
    ReviewFindingTriageStatus, ReviewStatus, RevisionStatus, SnapshotOrigin, StoreStats,
};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use thiserror::Error;
use uuid::Uuid;

pub mod anchors;
pub mod audits;
pub mod kb;
pub mod migrate;
pub mod reviews;
pub mod skills;
pub mod triage;
pub mod workspace;

pub(crate) const MAX_CODE_REFERENCES: usize = 12;
pub(crate) const MAX_REFERENCE_SNIPPET_BYTES: usize = 8 * 1024;
const MAX_LANGUAGE_LEN: usize = 32;
const MAX_AUDIT_NODE_KEY_LEN: usize = 64;
const MAX_AUDIT_ERROR_CHARS: usize = 800;
const MAX_SNIPPET_LINES: usize = 30;
const MAX_SNIPPET_BYTES: usize = 4096;

/// Error returned by PostgreSQL store operations.
#[derive(Debug, Error)]
pub enum StoreError {
    /// Requested record does not exist.
    #[error("{0}")]
    NotFound(String),
    /// Caller supplied invalid input.
    #[error("{0}")]
    InvalidArgument(String),
    /// Operation conflicts with the current record state.
    #[error("{0}")]
    Conflict(String),
    /// PostgreSQL driver or query error.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// JSON encoding or decoding error.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    /// Other unexpected store error.
    #[error("{0}")]
    Other(String),
}

impl StoreError {
    /// Converts a store error to a structured HTTP API error without exposing raw SQL internals.
    pub fn to_api_error(&self) -> ApiError {
        match self {
            Self::NotFound(msg) => ApiError::not_found(msg.clone()),
            Self::InvalidArgument(msg) => ApiError::invalid_argument(msg.clone()),
            Self::Conflict(msg) => ApiError::conflict(msg.clone()),
            Self::Database(_) => ApiError::internal("database error"),
            Self::Serialization(_) => ApiError::internal("serialization error"),
            Self::Other(msg) => ApiError::internal(msg.clone()),
        }
    }
}

/// Shared PostgreSQL connection pool wrapper for reviews, audits, and review skills.
#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

impl Store {
    /// Opens a PostgreSQL connection pool from `dsn`.
    pub async fn connect(dsn: &str) -> Result<Self, StoreError> {
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .connect(dsn)
            .await?;
        Ok(Self { pool })
    }

    /// Wraps an existing PostgreSQL connection pool.
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Returns a reference to the inner PostgreSQL connection pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Verifies database connectivity.
    pub async fn ping(&self) -> Result<(), StoreError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    /// Returns aggregate row counts from PostgreSQL.
    pub async fn stats(&self) -> Result<StoreStats, StoreError> {
        let row = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM reviews) AS reviews,
                (SELECT COUNT(*) FROM kb_documents) AS kb_documents,
                (SELECT COUNT(*) FROM kb_benchmarks) AS kb_benchmarks",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(StoreStats {
            reviews: sqlx::Row::get(&row, "reviews"),
            kb_documents: sqlx::Row::get(&row, "kb_documents"),
            kb_benchmarks: sqlx::Row::get(&row, "kb_benchmarks"),
        })
    }
}

/// Formats a canonical review URL from an optional public base URL and review identifier.
pub fn format_review_url(public_url: &str, review_id: &str) -> String {
    let base = public_url.trim().trim_end_matches('/');
    format!("{base}/reviews/{review_id}")
}

pub(crate) struct ResolvedNode {
    pub(crate) node_key: String,
    pub(crate) reviewer: String,
}

pub(crate) fn api_err(err: ApiError) -> StoreError {
    match err.code {
        ErrorCode::InvalidArgument => StoreError::InvalidArgument(err.message),
        ErrorCode::NotFound => StoreError::NotFound(err.message),
        ErrorCode::Conflict => StoreError::Conflict(err.message),
        _ => StoreError::Other(err.message),
    }
}

pub(crate) fn generate_prefixed_id(prefix: &str) -> String {
    let hex_id = Uuid::new_v4().simple().to_string();
    format!("{prefix}{}", &hex_id[..16])
}

pub(crate) fn validate_project_name(raw: &str) -> Result<String, StoreError> {
    let clean = raw.trim();
    if clean.is_empty() {
        return Err(StoreError::InvalidArgument(
            "project name is required".to_string(),
        ));
    }
    if clean
        .chars()
        .any(|c| matches!(c, '/' | '#' | ' ' | '\t' | '\r' | '\n'))
    {
        return Err(StoreError::InvalidArgument(format!(
            "project name \"{clean}\" cannot contain '/', '#', or whitespace"
        )));
    }
    Ok(clean.to_string())
}

pub(crate) fn normalize_project(raw: &str) -> Result<String, StoreError> {
    let clean = raw.trim();
    if clean.is_empty() || clean.eq_ignore_ascii_case("general") {
        return Ok(String::new());
    }
    validate_project_name(clean)
}

pub(crate) fn normalize_review_path(raw: &str) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidArgument(
            "file path is required".to_string(),
        ));
    }
    if trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(StoreError::InvalidArgument(format!(
            "invalid file path \"{raw}\""
        )));
    }
    if trimmed.starts_with('/') {
        return Err(StoreError::InvalidArgument(format!(
            "file path \"{raw}\" must be repository-relative"
        )));
    }
    let mut stack = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.pop().is_none() {
                return Err(StoreError::InvalidArgument(format!(
                    "invalid relative file path \"{raw}\""
                )));
            }
            continue;
        }
        stack.push(seg);
    }
    if stack.is_empty() {
        return Err(StoreError::InvalidArgument(format!(
            "invalid relative file path \"{raw}\""
        )));
    }
    Ok(stack.join("/"))
}

pub(crate) fn normalize_repo_full_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let clean = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let Some((owner, repo)) = clean.split_once('/') else {
        return String::new();
    };
    if is_safe_repo_segment(owner) && is_safe_repo_segment(repo) {
        format!("{owner}/{repo}")
    } else {
        String::new()
    }
}

fn is_safe_repo_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." {
        return false;
    }
    seg.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn normalize_language(raw: &str) -> Result<String, StoreError> {
    let lowered = raw.trim().to_ascii_lowercase();
    if lowered.is_empty() {
        return Err(StoreError::InvalidArgument(
            "language cannot be empty".to_string(),
        ));
    }
    let canonical = match lowered.as_str() {
        "golang" => "go",
        "rs" => "rust",
        "c++" | "cxx" | "cc" => "cpp",
        "c#" | "cs" => "csharp",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "tf" | "hcl" => "terraform",
        "sh" | "bash" | "zsh" | "fish" => "shell",
        "dockerfile" => "docker",
        "k8s" => "kubernetes",
        "yml" => "yaml",
        "rb" => "ruby",
        "kt" => "kotlin",
        "md" => "markdown",
        other => other,
    };
    if canonical == "none" || canonical == "all" {
        return Err(StoreError::InvalidArgument(format!(
            "reserved language keyword \"{raw}\""
        )));
    }
    if canonical.len() > MAX_LANGUAGE_LEN {
        return Err(StoreError::InvalidArgument(format!(
            "language \"{raw}\" exceeds {MAX_LANGUAGE_LEN} characters"
        )));
    }
    for (idx, byte) in canonical.bytes().enumerate() {
        let is_alnum = byte.is_ascii_lowercase() || byte.is_ascii_digit();
        if idx == 0 && !is_alnum {
            return Err(StoreError::InvalidArgument(format!(
                "invalid language \"{raw}\""
            )));
        }
        if !is_alnum && byte != b'-' && byte != b'_' {
            return Err(StoreError::InvalidArgument(format!(
                "invalid language \"{raw}\""
            )));
        }
    }
    Ok(canonical.to_string())
}

pub(crate) fn normalize_languages(raw: &[String]) -> Result<Vec<String>, StoreError> {
    let mut seen = BTreeSet::new();
    for item in raw {
        if item.trim().is_empty() {
            continue;
        }
        seen.insert(normalize_language(item)?);
    }
    Ok(seen.into_iter().collect())
}

pub(crate) fn infer_review_language(repo_path: &str) -> &'static str {
    let normalized = repo_path.replace('\\', "/");
    let trimmed = normalized.trim();
    let base = trimmed
        .rsplit_once('/')
        .map_or(trimmed, |(_, file)| file)
        .to_ascii_lowercase();
    if base == "dockerfile" || base.starts_with("dockerfile.") {
        return "docker";
    }
    let ext = base.rsplit_once('.').map_or("", |(_, extension)| extension);
    match ext {
        "go" => "go",
        "rs" => "rust",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => "cpp",
        "php" => "php",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "sql" => "sql",
        "yaml" | "yml" => "yaml",
        "json" => "json",
        "md" | "mdx" => "markdown",
        "sh" | "bash" | "zsh" | "fish" => "shell",
        "toml" => "toml",
        "html" | "htm" => "html",
        "css" => "css",
        "swift" => "swift",
        "py" => "python",
        "tf" | "hcl" => "terraform",
        "rb" => "ruby",
        "kt" => "kotlin",
        "cs" => "csharp",
        "proto" => "protobuf",
        _ => "",
    }
}

pub(crate) fn normalize_reviewer_name(raw: &str) -> Result<String, StoreError> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty()
        || !clean
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(StoreError::InvalidArgument(format!(
            "invalid reviewer name \"{raw}\""
        )));
    }
    Ok(clean)
}

pub(crate) fn normalize_node_key(raw: &str) -> Result<String, StoreError> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty()
        || clean.len() > MAX_AUDIT_NODE_KEY_LEN
        || !clean.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b':' | b'-' | b'_')
        })
    {
        return Err(StoreError::InvalidArgument(format!(
            "invalid audit node_key \"{raw}\""
        )));
    }
    Ok(clean)
}

pub(crate) fn resolve_node_key_and_reviewer(
    node_key_raw: &str,
    reviewer_raw: &str,
) -> Result<ResolvedNode, StoreError> {
    let nk = node_key_raw.trim();
    let rv = reviewer_raw.trim();
    if nk.is_empty() {
        if rv.is_empty() {
            return Err(StoreError::InvalidArgument(
                "node_key or reviewer is required".to_string(),
            ));
        }
        let reviewer = normalize_reviewer_name(rv)?;
        return Ok(ResolvedNode {
            node_key: reviewer.clone(),
            reviewer,
        });
    }
    let node_key = normalize_node_key(nk)?;
    let reviewer_src = if rv.is_empty() {
        node_key
            .split_once(':')
            .filter(|(prefix, _)| !prefix.is_empty())
            .map_or(node_key.as_str(), |(prefix, _)| prefix)
    } else {
        rv
    };
    let reviewer = normalize_reviewer_name(reviewer_src)?;
    Ok(ResolvedNode { node_key, reviewer })
}

pub(crate) fn scan_labeled_secrets(label: &str, text: &str) -> Result<(), StoreError> {
    if text.is_empty() {
        return Ok(());
    }
    if let Some(found) = scan_secrets(text) {
        return Err(StoreError::InvalidArgument(format!(
            "{label} matched secret rule {} on line {}",
            found.rule, found.line
        )));
    }
    Ok(())
}

pub(crate) fn sanitize_audit_error(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let redacted = redact_error(trimmed, MAX_AUDIT_ERROR_CHARS);
    if scan_secrets(trimmed).is_none() && trimmed.chars().count() > MAX_AUDIT_ERROR_CHARS {
        format!("{redacted}...")
    } else {
        redacted
    }
}

pub(crate) fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect()
}

pub(crate) fn count_lines(text: &str) -> usize {
    split_lines(text).len()
}

pub(crate) fn extract_line_snippet(text: &str, start_line: i32, end_line: i32) -> String {
    let lines = split_lines(text);
    if lines.is_empty() || start_line < 1 || end_line < start_line {
        return String::new();
    }
    let start_idx = (start_line - 1) as usize;
    if start_idx >= lines.len() {
        return String::new();
    }
    let end_idx = (end_line as usize)
        .min(lines.len())
        .min(start_idx.saturating_add(MAX_SNIPPET_LINES));
    let snippet = lines[start_idx..end_idx].join("\n");
    truncate_utf8_bytes(&snippet, MAX_SNIPPET_BYTES)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut cut = 0;
    for (idx, _) in s.char_indices() {
        if idx > max_bytes {
            break;
        }
        cut = idx;
    }
    s[..cut].to_string()
}

pub(crate) fn normalize_code_references(
    refs: &[ReviewFindingReference],
) -> Result<Vec<ReviewFindingReference>, StoreError> {
    if refs.is_empty() {
        return Ok(Vec::new());
    }
    if refs.len() > MAX_CODE_REFERENCES {
        return Err(StoreError::InvalidArgument(format!(
            "at most {MAX_CODE_REFERENCES} references are allowed per entry"
        )));
    }
    let mut out = Vec::with_capacity(refs.len());
    for entry in refs {
        let file_path = normalize_review_path(&entry.file_path)
            .map_err(|err| StoreError::InvalidArgument(format!("reference file_path: {err}")))?;
        let symbol = entry.symbol.trim();
        if symbol.contains('\0') {
            return Err(StoreError::InvalidArgument(format!(
                "binary NUL byte in reference symbol for {file_path}"
            )));
        }
        scan_labeled_secrets("reference_symbol", symbol)?;

        let mut start_line = entry.start_line;
        let mut end_line = entry.end_line;
        if start_line < 0 || end_line < 0 {
            return Err(StoreError::InvalidArgument(
                "reference line numbers must be non-negative".to_string(),
            ));
        }
        if start_line == 0 && end_line > 0 {
            start_line = end_line;
        }
        if start_line > 0 && end_line == 0 {
            end_line = start_line;
        }
        if end_line > 0 && end_line < start_line {
            return Err(StoreError::InvalidArgument(format!(
                "reference end_line {end_line} precedes start_line {start_line}"
            )));
        }

        let normalized_eol = entry.snippet.replace("\r\n", "\n").replace('\r', "\n");
        let snippet = normalized_eol
            .trim_start_matches('\n')
            .trim_end_matches(['\n', ' ', '\t']);
        if snippet.contains('\0') {
            return Err(StoreError::InvalidArgument(format!(
                "binary NUL byte in reference snippet for {file_path}"
            )));
        }
        if snippet.trim().is_empty() {
            return Err(StoreError::InvalidArgument(format!(
                "reference snippet is required for {file_path}"
            )));
        }
        if snippet.len() > MAX_REFERENCE_SNIPPET_BYTES {
            return Err(StoreError::InvalidArgument(format!(
                "reference snippet for {file_path} exceeds {MAX_REFERENCE_SNIPPET_BYTES} bytes"
            )));
        }
        scan_labeled_secrets("reference_snippet", snippet)?;

        out.push(ReviewFindingReference {
            file_path,
            symbol: symbol.to_string(),
            start_line,
            end_line,
            snippet: snippet.to_string(),
        });
    }
    Ok(out)
}

pub(crate) fn parse_review_status(raw: &str) -> Result<ReviewStatus, StoreError> {
    match raw {
        "draft" => Ok(ReviewStatus::Draft),
        "open" => Ok(ReviewStatus::Open),
        "changes_requested" => Ok(ReviewStatus::ChangesRequested),
        "approved" => Ok(ReviewStatus::Approved),
        "archived" => Ok(ReviewStatus::Archived),
        _ => Err(StoreError::Other(format!(
            "unknown review status \"{raw}\""
        ))),
    }
}

pub(crate) fn revision_status_str(status: RevisionStatus) -> &'static str {
    match status {
        RevisionStatus::Draft => "draft",
        RevisionStatus::Ready => "ready",
    }
}

pub(crate) fn parse_revision_status(raw: &str) -> Result<RevisionStatus, StoreError> {
    match raw {
        "draft" => Ok(RevisionStatus::Draft),
        "ready" => Ok(RevisionStatus::Ready),
        _ => Err(StoreError::Other(format!(
            "unknown revision status \"{raw}\""
        ))),
    }
}

pub(crate) fn snapshot_origin_str(origin: SnapshotOrigin) -> &'static str {
    match origin {
        SnapshotOrigin::Commit => "commit",
        SnapshotOrigin::WorkingTree => "working_tree",
    }
}

pub(crate) fn parse_snapshot_origin(raw: &str) -> Result<SnapshotOrigin, StoreError> {
    match raw {
        "commit" => Ok(SnapshotOrigin::Commit),
        "working_tree" => Ok(SnapshotOrigin::WorkingTree),
        _ => Err(StoreError::Other(format!(
            "unknown snapshot origin \"{raw}\""
        ))),
    }
}

pub(crate) fn file_change_type_str(ct: FileChangeType) -> &'static str {
    match ct {
        FileChangeType::Added => "added",
        FileChangeType::Modified => "modified",
        FileChangeType::Deleted => "deleted",
        FileChangeType::Renamed => "renamed",
        FileChangeType::Context => "context",
    }
}

pub(crate) fn parse_file_change_type(raw: &str) -> Result<FileChangeType, StoreError> {
    match raw {
        "added" => Ok(FileChangeType::Added),
        "modified" => Ok(FileChangeType::Modified),
        "deleted" => Ok(FileChangeType::Deleted),
        "renamed" => Ok(FileChangeType::Renamed),
        "context" => Ok(FileChangeType::Context),
        _ => Err(StoreError::Other(format!("unknown change_type \"{raw}\""))),
    }
}

pub(crate) fn finding_side_str(side: ReviewFindingSide) -> &'static str {
    match side {
        ReviewFindingSide::After => "after",
        ReviewFindingSide::Before => "before",
        ReviewFindingSide::General => "general",
    }
}

pub(crate) fn parse_finding_side(raw: &str) -> Result<ReviewFindingSide, StoreError> {
    match raw {
        "after" => Ok(ReviewFindingSide::After),
        "before" => Ok(ReviewFindingSide::Before),
        "general" => Ok(ReviewFindingSide::General),
        _ => Err(StoreError::Other(format!("unknown finding side \"{raw}\""))),
    }
}

pub(crate) fn audit_mode_str(mode: ReviewAuditMode) -> &'static str {
    match mode {
        ReviewAuditMode::Full => "full",
        ReviewAuditMode::Delta => "delta",
    }
}

pub(crate) fn parse_audit_mode(raw: &str) -> Result<ReviewAuditMode, StoreError> {
    match raw {
        "full" => Ok(ReviewAuditMode::Full),
        "delta" => Ok(ReviewAuditMode::Delta),
        _ => Err(StoreError::Other(format!("unknown audit mode \"{raw}\""))),
    }
}

pub(crate) fn audit_status_str(status: ReviewAuditStatus) -> &'static str {
    match status {
        ReviewAuditStatus::Queued => "queued",
        ReviewAuditStatus::Reviewing => "reviewing",
        ReviewAuditStatus::AwaitingTriage => "awaiting_triage",
        ReviewAuditStatus::AwaitingHuman => "awaiting_human",
        ReviewAuditStatus::FixesApproved => "fixes_approved",
        ReviewAuditStatus::Completed => "completed",
        ReviewAuditStatus::Failed => "failed",
        ReviewAuditStatus::Cancelled => "cancelled",
    }
}

pub(crate) fn parse_audit_status(raw: &str) -> Result<ReviewAuditStatus, StoreError> {
    match raw {
        "queued" => Ok(ReviewAuditStatus::Queued),
        "reviewing" => Ok(ReviewAuditStatus::Reviewing),
        "awaiting_triage" => Ok(ReviewAuditStatus::AwaitingTriage),
        "awaiting_human" => Ok(ReviewAuditStatus::AwaitingHuman),
        "fixes_approved" => Ok(ReviewAuditStatus::FixesApproved),
        "completed" => Ok(ReviewAuditStatus::Completed),
        "failed" => Ok(ReviewAuditStatus::Failed),
        "cancelled" => Ok(ReviewAuditStatus::Cancelled),
        _ => Err(StoreError::Other(format!("unknown audit status \"{raw}\""))),
    }
}

pub(crate) fn is_terminal_audit_status(status: ReviewAuditStatus) -> bool {
    matches!(
        status,
        ReviewAuditStatus::Completed | ReviewAuditStatus::Failed | ReviewAuditStatus::Cancelled
    )
}

pub(crate) fn audit_run_status_str(status: ReviewAuditRunStatus) -> &'static str {
    match status {
        ReviewAuditRunStatus::Queued => "queued",
        ReviewAuditRunStatus::Running => "running",
        ReviewAuditRunStatus::Completed => "completed",
        ReviewAuditRunStatus::Failed => "failed",
        ReviewAuditRunStatus::Cancelled => "cancelled",
        ReviewAuditRunStatus::Skipped => "skipped",
    }
}

pub(crate) fn parse_audit_run_status(raw: &str) -> Result<ReviewAuditRunStatus, StoreError> {
    match raw {
        "queued" => Ok(ReviewAuditRunStatus::Queued),
        "running" => Ok(ReviewAuditRunStatus::Running),
        "completed" => Ok(ReviewAuditRunStatus::Completed),
        "failed" => Ok(ReviewAuditRunStatus::Failed),
        "cancelled" => Ok(ReviewAuditRunStatus::Cancelled),
        "skipped" => Ok(ReviewAuditRunStatus::Skipped),
        _ => Err(StoreError::Other(format!(
            "unknown audit run status \"{raw}\""
        ))),
    }
}

pub(crate) fn audit_node_kind_str(kind: ReviewAuditNodeKind) -> &'static str {
    match kind {
        ReviewAuditNodeKind::Gate => "gate",
        ReviewAuditNodeKind::Planner => "planner",
        ReviewAuditNodeKind::Reviewer => "reviewer",
        ReviewAuditNodeKind::Specialist => "specialist",
        ReviewAuditNodeKind::Synthesizer => "synthesizer",
    }
}

pub(crate) fn parse_audit_node_kind(raw: &str) -> Result<ReviewAuditNodeKind, StoreError> {
    match raw {
        "gate" => Ok(ReviewAuditNodeKind::Gate),
        "planner" => Ok(ReviewAuditNodeKind::Planner),
        "reviewer" => Ok(ReviewAuditNodeKind::Reviewer),
        "specialist" => Ok(ReviewAuditNodeKind::Specialist),
        "synthesizer" => Ok(ReviewAuditNodeKind::Synthesizer),
        _ => Err(StoreError::Other(format!(
            "unknown audit node kind \"{raw}\""
        ))),
    }
}

pub(crate) fn finding_severity_str(severity: ReviewFindingSeverity) -> &'static str {
    match severity {
        ReviewFindingSeverity::Critical => "critical",
        ReviewFindingSeverity::High => "high",
        ReviewFindingSeverity::Medium => "medium",
        ReviewFindingSeverity::Low => "low",
    }
}

pub(crate) fn parse_finding_severity(raw: &str) -> Result<ReviewFindingSeverity, StoreError> {
    match raw {
        "critical" => Ok(ReviewFindingSeverity::Critical),
        "high" => Ok(ReviewFindingSeverity::High),
        "medium" => Ok(ReviewFindingSeverity::Medium),
        "low" => Ok(ReviewFindingSeverity::Low),
        _ => Err(StoreError::Other(format!(
            "unknown finding severity \"{raw}\""
        ))),
    }
}

pub(crate) fn finding_likelihood_str(likelihood: ReviewFindingLikelihood) -> &'static str {
    match likelihood {
        ReviewFindingLikelihood::High => "high",
        ReviewFindingLikelihood::Medium => "medium",
        ReviewFindingLikelihood::Low => "low",
    }
}

pub(crate) fn parse_finding_likelihood(raw: &str) -> Result<ReviewFindingLikelihood, StoreError> {
    match raw {
        "high" => Ok(ReviewFindingLikelihood::High),
        "medium" => Ok(ReviewFindingLikelihood::Medium),
        "low" => Ok(ReviewFindingLikelihood::Low),
        _ => Err(StoreError::Other(format!(
            "unknown finding likelihood \"{raw}\""
        ))),
    }
}

pub(crate) fn finding_category_str(category: ReviewFindingCategory) -> &'static str {
    match category {
        ReviewFindingCategory::Bug => "bug",
        ReviewFindingCategory::Security => "security",
        ReviewFindingCategory::Concurrency => "concurrency",
        ReviewFindingCategory::DataLoss => "data_loss",
        ReviewFindingCategory::Standards => "standards",
        ReviewFindingCategory::Spec => "spec",
        ReviewFindingCategory::Test => "test",
        ReviewFindingCategory::Performance => "performance",
        ReviewFindingCategory::Simplification => "simplification",
        ReviewFindingCategory::DeadTest => "dead_test",
        ReviewFindingCategory::Other => "other",
    }
}

pub(crate) fn parse_finding_category(raw: &str) -> Result<ReviewFindingCategory, StoreError> {
    match raw {
        "bug" => Ok(ReviewFindingCategory::Bug),
        "security" => Ok(ReviewFindingCategory::Security),
        "concurrency" => Ok(ReviewFindingCategory::Concurrency),
        "data_loss" => Ok(ReviewFindingCategory::DataLoss),
        "standards" => Ok(ReviewFindingCategory::Standards),
        "spec" => Ok(ReviewFindingCategory::Spec),
        "test" => Ok(ReviewFindingCategory::Test),
        "performance" => Ok(ReviewFindingCategory::Performance),
        "simplification" => Ok(ReviewFindingCategory::Simplification),
        "dead_test" => Ok(ReviewFindingCategory::DeadTest),
        "other" => Ok(ReviewFindingCategory::Other),
        _ => Err(StoreError::Other(format!(
            "unknown finding category \"{raw}\""
        ))),
    }
}

pub(crate) fn triage_status_str(status: ReviewFindingTriageStatus) -> &'static str {
    match status {
        ReviewFindingTriageStatus::Pending => "pending",
        ReviewFindingTriageStatus::Confirmed => "confirmed",
        ReviewFindingTriageStatus::Dismissed => "dismissed",
    }
}

pub(crate) fn parse_triage_status(raw: &str) -> Result<ReviewFindingTriageStatus, StoreError> {
    match raw {
        "pending" => Ok(ReviewFindingTriageStatus::Pending),
        "confirmed" => Ok(ReviewFindingTriageStatus::Confirmed),
        "dismissed" => Ok(ReviewFindingTriageStatus::Dismissed),
        _ => Err(StoreError::Other(format!(
            "unknown triage status \"{raw}\""
        ))),
    }
}

pub(crate) fn human_decision_str(decision: ReviewFindingHumanDecision) -> &'static str {
    match decision {
        ReviewFindingHumanDecision::Pending => "pending",
        ReviewFindingHumanDecision::Approved => "approved",
        ReviewFindingHumanDecision::Rejected => "rejected",
    }
}

pub(crate) fn parse_human_decision(raw: &str) -> Result<ReviewFindingHumanDecision, StoreError> {
    match raw {
        "pending" => Ok(ReviewFindingHumanDecision::Pending),
        "approved" => Ok(ReviewFindingHumanDecision::Approved),
        "rejected" => Ok(ReviewFindingHumanDecision::Rejected),
        _ => Err(StoreError::Other(format!(
            "unknown human decision \"{raw}\""
        ))),
    }
}

pub(crate) fn prompt_phase_str(phase: ReviewAuditPromptPhase) -> &'static str {
    match phase {
        ReviewAuditPromptPhase::Pass1 => "pass1",
        ReviewAuditPromptPhase::Planner => "planner",
        ReviewAuditPromptPhase::Synthesizer => "synthesizer",
    }
}

pub(crate) fn parse_prompt_phase(raw: &str) -> Result<ReviewAuditPromptPhase, StoreError> {
    match raw {
        "pass1" => Ok(ReviewAuditPromptPhase::Pass1),
        "planner" => Ok(ReviewAuditPromptPhase::Planner),
        "synthesizer" => Ok(ReviewAuditPromptPhase::Synthesizer),
        _ => Err(StoreError::Other(format!("unknown prompt phase \"{raw}\""))),
    }
}
