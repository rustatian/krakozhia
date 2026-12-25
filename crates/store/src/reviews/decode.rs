//! PostgreSQL row decoders for reviews, revisions, files, and summaries.

use krakozhia_protocol::audit::ReviewAuditSummary;
use krakozhia_protocol::review::{
    FileChangeType, Review, ReviewFile, ReviewFileMeta, ReviewRevision, ReviewRevisionInfo,
    ReviewStatus, ReviewSummary, ReviewTestEntry, RevisionStatus, SnapshotOrigin,
};
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::{StoreError, format_review_url, parse_enum};

pub(crate) fn decode_review_row(row: &PgRow) -> Result<Review, StoreError> {
    let status_raw: String = row.try_get("status")?;
    Ok(Review {
        id: row.try_get("id")?,
        project: row.try_get("project")?,
        repo_full_name: row.try_get("repo_full_name")?,
        title: row.try_get("title")?,
        branch: row.try_get("branch")?,
        base_ref: row.try_get("base_ref")?,
        base_sha: row.try_get("base_sha")?,
        design_doc_md: row.try_get("design_doc_md")?,
        status: parse_enum::<ReviewStatus>(&status_raw)?,
        current_revision: row.try_get("current_revision")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

pub(crate) fn decode_review_summary_row(row: &PgRow) -> Result<ReviewSummary, StoreError> {
    let review = decode_review_row(row)?;
    let latest_rev_status_raw: String = row.try_get("latest_revision_status")?;
    let url = format_review_url("", &review.id);
    Ok(ReviewSummary {
        url,
        review,
        file_count: row.try_get("file_count")?,
        added_lines: row.try_get("added_lines")?,
        deleted_lines: row.try_get("deleted_lines")?,
        latest_revision_status: parse_enum::<RevisionStatus>(&latest_rev_status_raw)?,
        audit_summary: None,
    })
}

pub(crate) fn decode_review_file_row(row: &PgRow) -> Result<ReviewFile, StoreError> {
    let ct_raw: String = row.try_get("change_type")?;
    Ok(ReviewFile {
        id: row.try_get("id")?,
        review_id: row.try_get("review_id")?,
        revision: row.try_get("revision")?,
        path: row.try_get("path")?,
        old_path: row.try_get("old_path")?,
        change_type: parse_enum::<FileChangeType>(&ct_raw)?,
        language: row.try_get("language")?,
        added_lines: row.try_get("added_lines")?,
        deleted_lines: row.try_get("deleted_lines")?,
        before_content: row.try_get("before_content")?,
        after_content: row.try_get("after_content")?,
        before_sha: row.try_get("before_sha")?,
        after_sha: row.try_get("after_sha")?,
        unified_diff: row.try_get("unified_diff")?,
        omitted_reason: row.try_get("omitted_reason")?,
    })
}

pub(crate) fn decode_review_file_meta_row(row: &PgRow) -> Result<ReviewFileMeta, StoreError> {
    let ct_raw: String = row.try_get("change_type")?;
    Ok(ReviewFileMeta {
        id: row.try_get("id")?,
        review_id: row.try_get("review_id")?,
        revision: row.try_get("revision")?,
        path: row.try_get("path")?,
        old_path: row.try_get("old_path")?,
        change_type: parse_enum::<FileChangeType>(&ct_raw)?,
        language: row.try_get("language")?,
        added_lines: row.try_get("added_lines")?,
        deleted_lines: row.try_get("deleted_lines")?,
        before_sha: row.try_get("before_sha")?,
        after_sha: row.try_get("after_sha")?,
        omitted_reason: row.try_get("omitted_reason")?,
    })
}

pub(crate) fn decode_revision_info_row(row: &PgRow) -> Result<ReviewRevisionInfo, StoreError> {
    let status_raw: String = row.try_get("status")?;
    Ok(ReviewRevisionInfo {
        revision: row.try_get("revision")?,
        head_sha: row.try_get("head_sha")?,
        step_summary_md: row.try_get("step_summary_md")?,
        status: parse_enum::<RevisionStatus>(&status_raw)?,
        source_agent: row.try_get("source_agent")?,
        created_at: row.try_get("created_at")?,
    })
}

pub(crate) fn decode_revision_row(row: &PgRow) -> Result<ReviewRevision, StoreError> {
    let tests_val: serde_json::Value = row.try_get("tests_json")?;
    let tests: Vec<ReviewTestEntry> = serde_json::from_value(tests_val)?;
    let diagram_val: Option<serde_json::Value> = row.try_get("diagram_json")?;
    let diagram = match diagram_val {
        Some(val) if !val.is_null() => Some(serde_json::from_value(val)?),
        _ => None,
    };
    let origin_raw: String = row.try_get("snapshot_origin")?;
    let status_raw: String = row.try_get("status")?;
    Ok(ReviewRevision {
        review_id: row.try_get("review_id")?,
        revision: row.try_get("revision")?,
        base_sha: row.try_get("base_sha")?,
        head_sha: row.try_get("head_sha")?,
        summary_md: row.try_get("summary_md")?,
        step_summary_md: row.try_get("step_summary_md")?,
        impact_md: row.try_get("impact_md")?,
        tests,
        diagram,
        diagram_mermaid: row.try_get("diagram_mermaid")?,
        guidance_from_revision: row.try_get("guidance_from_revision")?,
        snapshot_origin: parse_enum::<SnapshotOrigin>(&origin_raw)?,
        status: parse_enum::<RevisionStatus>(&status_raw)?,
        source_agent: row.try_get("source_agent")?,
        created_at: row.try_get("created_at")?,
    })
}

pub(crate) fn decode_audit_summary_row(
    row: &PgRow,
) -> Result<(String, ReviewAuditSummary), StoreError> {
    let review_id: String = row.try_get("review_id")?;
    let status_raw: String = row.try_get("status")?;
    Ok((
        review_id,
        ReviewAuditSummary {
            audit_id: row.try_get("id")?,
            revision: row.try_get("revision")?,
            status: parse_enum(&status_raw)?,
            total_reviewers: row.try_get("total_reviewers")?,
            done_reviewers: row.try_get("done_reviewers")?,
            failed_reviewers: row.try_get("failed_reviewers")?,
            total_findings: row.try_get("total_findings")?,
            confirmed_count: row.try_get("confirmed_count")?,
            dismissed_count: row.try_get("dismissed_count")?,
            approved_fix_count: row.try_get("approved_fix_count")?,
            fixed_count: row.try_get("fixed_count")?,
        },
    ))
}
