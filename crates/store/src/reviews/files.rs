//! Review file validation, secret checks, and SQL persistence helpers.

use std::collections::HashSet;

use krakozhia_protocol::review::{ReviewFile, ReviewFileInput, ReviewFileMeta, RevisionStatus};
use sqlx::{Postgres, Transaction};

use super::decode::{decode_review_file_meta_row, decode_review_file_row};
use crate::{Store, StoreError, normalize_review_path, scan_labeled_secrets};

const MAX_FILE_SHA_BYTES: usize = 128;

pub(crate) struct NewRevision<'a> {
    pub(crate) review_id: &'a str,
    pub(crate) revision: i32,
    pub(crate) base_sha: &'a str,
    pub(crate) head_sha: &'a str,
    pub(crate) impact_md: &'a str,
    pub(crate) snapshot_origin: krakozhia_protocol::review::SnapshotOrigin,
    pub(crate) source_agent: &'a str,
    pub(crate) files: &'a [ReviewFileInput],
}

impl Store {
    pub(crate) async fn load_review_files(
        &self,
        review_id: &str,
        revision: i32,
    ) -> Result<Vec<ReviewFile>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, review_id, revision, path, old_path, change_type, language,
                    added_lines, deleted_lines, before_content, after_content,
                    before_sha, after_sha, unified_diff, omitted_reason
             FROM review_files
             WHERE review_id = $1 AND revision = $2
             ORDER BY id ASC",
        )
        .bind(review_id)
        .bind(revision)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(decode_review_file_row).collect()
    }

    pub(crate) async fn load_review_files_meta(
        &self,
        review_id: &str,
        revision: i32,
    ) -> Result<Vec<ReviewFileMeta>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, review_id, revision, path, old_path, change_type, language,
                    added_lines, deleted_lines, before_sha, after_sha, omitted_reason
             FROM review_files
             WHERE review_id = $1 AND revision = $2
             ORDER BY id ASC",
        )
        .bind(review_id)
        .bind(revision)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(decode_review_file_meta_row).collect()
    }
}

pub(crate) async fn load_review_files_tx(
    tx: &mut Transaction<'_, Postgres>,
    review_id: &str,
    revision: i32,
) -> Result<Vec<ReviewFile>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, review_id, revision, path, old_path, change_type, language,
                added_lines, deleted_lines, before_content, after_content,
                before_sha, after_sha, unified_diff, omitted_reason
         FROM review_files
         WHERE review_id = $1 AND revision = $2
         ORDER BY id ASC",
    )
    .bind(review_id)
    .bind(revision)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(decode_review_file_row).collect()
}

pub(crate) async fn insert_revision_and_files(
    tx: &mut Transaction<'_, Postgres>,
    rev: NewRevision<'_>,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO review_revisions (
            review_id, revision, base_sha, head_sha, impact_md, snapshot_origin, status, source_agent
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(rev.review_id)
    .bind(rev.revision)
    .bind(rev.base_sha)
    .bind(rev.head_sha)
    .bind(rev.impact_md)
    .bind(rev.snapshot_origin.as_str())
    .bind(RevisionStatus::Draft.as_str())
    .bind(rev.source_agent)
    .execute(&mut **tx)
    .await?;

    for file in rev.files {
        sqlx::query(
            "INSERT INTO review_files (
                review_id, revision, path, old_path, change_type, language,
                added_lines, deleted_lines, before_content, after_content,
                before_sha, after_sha, unified_diff, omitted_reason
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(rev.review_id)
        .bind(rev.revision)
        .bind(&file.path)
        .bind(&file.old_path)
        .bind(file.change_type.as_str())
        .bind(&file.language)
        .bind(file.added_lines)
        .bind(file.deleted_lines)
        .bind(&file.before_content)
        .bind(&file.after_content)
        .bind(&file.before_sha)
        .bind(&file.after_sha)
        .bind(&file.unified_diff)
        .bind(&file.omitted_reason)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub(crate) fn validate_and_normalize_files(
    raw_files: &[ReviewFileInput],
) -> Result<Vec<ReviewFileInput>, StoreError> {
    if raw_files.is_empty() {
        return Err(StoreError::InvalidArgument(
            "at least one file is required".to_string(),
        ));
    }
    let mut seen = HashSet::with_capacity(raw_files.len());
    let mut out = Vec::with_capacity(raw_files.len());
    for file in raw_files {
        let clean_path = normalize_review_path(&file.path)?;
        if !seen.insert(clean_path.clone()) {
            return Err(StoreError::InvalidArgument(format!(
                "duplicate file path \"{clean_path}\""
            )));
        }
        let clean_old = if file.old_path.trim().is_empty() {
            String::new()
        } else {
            normalize_review_path(&file.old_path)
                .map_err(|err| StoreError::InvalidArgument(format!("old_path: {err}")))?
        };
        if file.added_lines < 0 || file.deleted_lines < 0 {
            return Err(StoreError::InvalidArgument(format!(
                "line counts must be non-negative for \"{clean_path}\""
            )));
        }
        if file.before_content.contains('\0')
            || file.after_content.contains('\0')
            || file.unified_diff.contains('\0')
        {
            return Err(StoreError::InvalidArgument(format!(
                "binary NUL byte in text content for \"{clean_path}\""
            )));
        }
        let before_sha = file.before_sha.trim();
        let after_sha = file.after_sha.trim();
        for sha in [before_sha, after_sha] {
            if sha.contains('\0') {
                return Err(StoreError::InvalidArgument(format!(
                    "binary NUL byte in file SHA for \"{clean_path}\""
                )));
            }
            if sha.len() > MAX_FILE_SHA_BYTES {
                return Err(StoreError::InvalidArgument(format!(
                    "file SHA exceeds {MAX_FILE_SHA_BYTES} bytes for \"{clean_path}\""
                )));
            }
        }
        out.push(ReviewFileInput {
            path: clean_path,
            old_path: clean_old,
            change_type: file.change_type,
            language: file.language.trim().to_string(),
            added_lines: file.added_lines,
            deleted_lines: file.deleted_lines,
            before_content: file.before_content.clone(),
            after_content: file.after_content.clone(),
            before_sha: before_sha.to_string(),
            after_sha: after_sha.to_string(),
            unified_diff: file.unified_diff.clone(),
            omitted_reason: file.omitted_reason.trim().to_string(),
        });
    }
    Ok(out)
}

pub(crate) fn check_files_secrets(files: &[ReviewFileInput]) -> Result<(), StoreError> {
    for file in files {
        scan_labeled_secrets(&format!("{} (after)", file.path), &file.after_content)?;
        scan_labeled_secrets(&format!("{} (before)", file.path), &file.before_content)?;
        scan_labeled_secrets(&format!("{} (diff)", file.path), &file.unified_diff)?;
    }
    Ok(())
}
