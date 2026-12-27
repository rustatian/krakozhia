//! Persisted review history upsert, hybrid search, and resolution analytics store modules.

mod search;
mod stats;
mod sync;

use std::fmt::Write as _;

use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFinding, ReviewFindingReference, ReviewFindingTriageStatus,
};
use krakozhia_protocol::kb::validate_kb_project_slug;
use krakozhia_protocol::truncate_utf8;
use sha2::{Digest, Sha256};
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::store::{StoreError, parse_enum};

pub use search::KbReviewSearchParams;
pub use sync::{ExistingFindingEmbedding, FindingEmbeddingUpdate};

const MAX_EMBED_SEARCH_TEXT_BYTES: usize = 6 * 1024;

/// Normalizes a review's project field into a valid `kb_projects.slug`.
pub(crate) fn normalize_review_project_slug(raw: &str) -> String {
    if let Ok(valid) = validate_kb_project_slug(raw) {
        return valid;
    }
    let mut cleaned = String::new();
    let mut prev_dot = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        let mapped = if lower.is_ascii_alphanumeric() || matches!(lower, '_' | '-') {
            prev_dot = false;
            lower
        } else if lower == '.' {
            if prev_dot || cleaned.is_empty() {
                continue;
            }
            prev_dot = true;
            '.'
        } else if !cleaned.is_empty() && !cleaned.ends_with('-') {
            prev_dot = false;
            '-'
        } else {
            continue;
        };
        if cleaned.is_empty() && !mapped.is_ascii_alphanumeric() {
            continue;
        }
        cleaned.push(mapped);
        if cleaned.len() >= 64 {
            break;
        }
    }
    let trimmed = cleaned.trim_end_matches(['.', '-']);
    validate_kb_project_slug(trimmed).unwrap_or_else(|_| "general".to_string())
}

/// Resolves the canonical verification status for a finding during sync.
pub(crate) fn effective_verification_status(f: &ReviewFinding) -> FindingVerificationStatus {
    if f.verification_status != FindingVerificationStatus::Pending {
        return f.verification_status;
    }
    match f.triage_status {
        ReviewFindingTriageStatus::Confirmed => FindingVerificationStatus::Verified,
        ReviewFindingTriageStatus::Dismissed => FindingVerificationStatus::VerifierDismissed,
        ReviewFindingTriageStatus::Pending => FindingVerificationStatus::Pending,
    }
}

/// Resolves the canonical verifier note for a finding during sync.
pub(crate) fn effective_verifier_note(f: &ReviewFinding) -> &str {
    let note = f.verifier_note.trim();
    if !note.is_empty() {
        note
    } else {
        f.main_agent_note.trim()
    }
}

/// Prepared search text and SHA-256 content hash for one review finding.
pub(crate) struct FindingSearchText {
    pub text: String,
    pub sha256: String,
}

/// Builds bounded searchable text and its SHA-256 hash for trigram indexing and embedding reuse.
pub(crate) fn build_finding_search_text(f: &ReviewFinding) -> FindingSearchText {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "[{} / {}] {}",
        f.category.as_str(),
        f.severity.as_str(),
        f.title.trim()
    );
    if !f.file_path.trim().is_empty() {
        let _ = writeln!(
            out,
            "file: {}:{}-{}",
            f.file_path.trim(),
            f.start_line,
            f.end_line
        );
    }
    let verifier_note = effective_verifier_note(f);
    if !verifier_note.is_empty() {
        let _ = writeln!(out, "verifier: {verifier_note}");
    }
    if !f.dispute_note.trim().is_empty() {
        let _ = writeln!(out, "dispute: {}", f.dispute_note.trim());
    }
    if !f.body_md.trim().is_empty() {
        let _ = writeln!(out, "{}", f.body_md.trim());
    }
    if !f.trigger_md.trim().is_empty() {
        let _ = writeln!(out, "trigger: {}", f.trigger_md.trim());
    }
    let text = truncate_utf8(out.trim(), MAX_EMBED_SEARCH_TEXT_BYTES).to_string();
    let sha256 = hex::encode(Sha256::digest(text.as_bytes()));
    FindingSearchText { text, sha256 }
}

pub(crate) fn decode_finding_row(row: &PgRow) -> Result<ReviewFinding, StoreError> {
    let references: sqlx::types::Json<Vec<ReviewFindingReference>> = row.get("references_json");
    let orig_sev_raw: Option<String> = row.get("original_severity");
    let original_severity = orig_sev_raw.as_deref().map(parse_enum).transpose()?;
    let verification_status: FindingVerificationStatus =
        parse_enum(row.get("verification_status"))?;
    let verifier_note: String = row.get("verifier_note");
    let triage_status = match verification_status {
        FindingVerificationStatus::Verified | FindingVerificationStatus::Unverified => {
            ReviewFindingTriageStatus::Confirmed
        }
        FindingVerificationStatus::VerifierDismissed
        | FindingVerificationStatus::HumanDismissed => ReviewFindingTriageStatus::Dismissed,
        FindingVerificationStatus::Pending | FindingVerificationStatus::Disputed => {
            ReviewFindingTriageStatus::Pending
        }
    };
    Ok(ReviewFinding {
        id: row.get("finding_id"),
        audit_id: row.get("audit_id"),
        review_id: row.get("review_id"),
        revision: row.get("revision"),
        node_key: row.get("node_key"),
        found_by_nodes: row.get("found_by_nodes"),
        anchor_verified: row.get("anchor_verified"),
        duplicate_of_id: row.get("duplicate_of_id"),
        severity: parse_enum(row.get("severity"))?,
        original_severity,
        likelihood: parse_enum(row.get("likelihood"))?,
        category: parse_enum(row.get("category"))?,
        file_path: row.get("file_path"),
        side: parse_enum(row.get("side"))?,
        start_line: row.get("start_line"),
        end_line: row.get("end_line"),
        code_snippet: row.get("code_snippet"),
        title: row.get("title"),
        body_md: row.get("body_md"),
        trigger_md: row.get("trigger_md"),
        suggested_fix_md: row.get("suggested_fix_md"),
        references: references.0,
        triage_status,
        main_agent_note: verifier_note.clone(),
        verification_status,
        verifier_note,
        dispute_note: row.get("dispute_note"),
        human_decision: parse_enum(row.get("human_decision"))?,
        fixed_in_revision: row.get("fixed_in_revision"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_review_project_slug_sanitizes_unusual_names() {
        let cases = [
            ("krakozhia", "krakozhia"),
            ("redlamp.me", "redlamp.me"),
            ("reflection_read", "reflection_read"),
            ("My Repo / Name", "my-repo-name"),
            ("a..b", "a.b"),
            ("---", "general"),
            ("", "general"),
        ];
        for (input, want) in cases {
            assert_eq!(normalize_review_project_slug(input), want, "input={input}");
        }
    }
}
