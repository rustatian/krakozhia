//! Review, revision, file, and notes persistence.

use std::collections::{HashMap, HashSet};

use krakozhia_api::types::{
    AddRevisionRequest, CreateReviewRequest, Review, ReviewAuditSummary, ReviewDetail,
    ReviewDiagram, ReviewDiagramEdge, ReviewDiagramGroup, ReviewDiagramNode, ReviewFile,
    ReviewFileInput, ReviewFileMeta, ReviewRevision, ReviewRevisionInfo, ReviewStatus,
    ReviewSummary, ReviewTestEntry, RevisionStatus, SaveReviewNotesRequest,
    SaveReviewNotesResponse, SnapshotOrigin,
};
use sqlx::postgres::PgRow;
use sqlx::{Postgres, Row, Transaction};

use super::{
    Store, StoreError, file_change_type_str, format_review_url, generate_prefixed_id,
    normalize_code_references, normalize_repo_full_name, normalize_review_path, parse_audit_status,
    parse_file_change_type, parse_review_status, parse_revision_status, parse_snapshot_origin,
    review_status_str, revision_status_str, scan_labeled_secrets, snapshot_origin_str,
    validate_project_name,
};

const MAX_DIAGRAM_GROUPS: usize = 16;
const MAX_DIAGRAM_NODES: usize = 64;
const MAX_DIAGRAM_EDGES: usize = 128;
const MAX_FILE_SHA_BYTES: usize = 128;

/// Lightweight review status and revision snapshot for SSE stream attach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReviewWatchState {
    /// Current review lifecycle status.
    pub status: ReviewStatus,
    /// Current review revision number.
    pub current_revision: i32,
}

impl Store {
    /// Creates a review and revision 1 in draft state.
    pub async fn create_review(
        &self,
        req: &CreateReviewRequest,
    ) -> Result<ReviewDetail, StoreError> {
        let project = validate_project_name(&req.project)?;
        let title = req.title.trim();
        if title.is_empty() {
            return Err(StoreError::InvalidArgument("title is required".to_string()));
        }
        let files = validate_and_normalize_files(&req.files)?;
        scan_labeled_secrets("title", title)?;
        let design_doc_md = req.design_doc_md.trim();
        scan_labeled_secrets("design_doc_md", design_doc_md)?;
        let impact_md = req.impact_md.trim();
        scan_labeled_secrets("impact_md", impact_md)?;
        check_files_secrets(&files)?;

        let review_id = generate_prefixed_id("rev_");
        let repo_full_name = normalize_repo_full_name(&req.repo_full_name);

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO reviews (
                id, project, repo_full_name, title, branch, base_ref, base_sha,
                design_doc_md, status, current_revision
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 1)",
        )
        .bind(&review_id)
        .bind(&project)
        .bind(&repo_full_name)
        .bind(title)
        .bind(req.branch.trim())
        .bind(req.base_ref.trim())
        .bind(req.base_sha.trim())
        .bind(design_doc_md)
        .bind(review_status_str(ReviewStatus::Draft))
        .execute(&mut *tx)
        .await?;

        insert_revision_and_files(
            &mut tx,
            NewRevision {
                review_id: &review_id,
                revision: 1,
                base_sha: req.base_sha.trim(),
                head_sha: req.head_sha.trim(),
                impact_md,
                snapshot_origin: req.snapshot_origin,
                source_agent: req.source_agent.trim(),
                files: &files,
            },
        )
        .await?;

        tx.commit().await?;
        self.get_review(&review_id, Some(1), true).await
    }

    /// Appends a new draft revision snapshot to an existing review.
    pub async fn add_review_revision(
        &self,
        review_id: &str,
        req: &AddRevisionRequest,
    ) -> Result<ReviewDetail, StoreError> {
        let clean_id = review_id.trim();
        if clean_id.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        let files = validate_and_normalize_files(&req.files)?;
        let title = req.title.trim();
        scan_labeled_secrets("title", title)?;
        let design_doc_md = req.design_doc_md.trim();
        scan_labeled_secrets("design_doc_md", design_doc_md)?;
        let impact_md = req.impact_md.trim();
        scan_labeled_secrets("impact_md", impact_md)?;
        check_files_secrets(&files)?;

        let mut tx = self.pool.begin().await?;
        let current: Option<(i32,)> =
            sqlx::query_as("SELECT current_revision FROM reviews WHERE id = $1 FOR UPDATE")
                .bind(clean_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((current_rev,)) = current else {
            return Err(StoreError::NotFound(format!(
                "review \"{clean_id}\" not found"
            )));
        };

        let next_rev = current_rev + 1;
        let base_sha = req.base_sha.trim();
        insert_revision_and_files(
            &mut tx,
            NewRevision {
                review_id: clean_id,
                revision: next_rev,
                base_sha,
                head_sha: req.head_sha.trim(),
                impact_md,
                snapshot_origin: req.snapshot_origin,
                source_agent: req.source_agent.trim(),
                files: &files,
            },
        )
        .await?;

        let repo_full_name = normalize_repo_full_name(&req.repo_full_name);
        sqlx::query(
            "UPDATE reviews
             SET current_revision = $2,
                 title = CASE WHEN $3 <> '' THEN $3 ELSE title END,
                 repo_full_name = CASE WHEN repo_full_name = '' AND $4 <> '' THEN $4 ELSE repo_full_name END,
                 design_doc_md = CASE WHEN $5 <> '' THEN $5 ELSE design_doc_md END,
                 base_sha = CASE WHEN $6 <> '' THEN $6 ELSE base_sha END,
                 status = CASE WHEN status = 'approved' THEN 'open' ELSE status END,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(clean_id)
        .bind(next_rev)
        .bind(title)
        .bind(repo_full_name)
        .bind(design_doc_md)
        .bind(base_sha)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        self.get_review(clean_id, Some(next_rev), true).await
    }

    /// Lists review summaries ordered by most recently updated first.
    /// Excludes archived reviews when `status` is `None`.
    pub async fn list_reviews(
        &self,
        project: Option<&str>,
        status: Option<ReviewStatus>,
        limit: i64,
    ) -> Result<Vec<ReviewSummary>, StoreError> {
        let clamped_limit = if limit <= 0 { 50 } else { limit.min(200) };
        let project_filter = project.map(str::trim).unwrap_or("");
        let status_filter = status.map(review_status_str).unwrap_or("");

        let rows = sqlx::query(
            "SELECT r.id, r.project, r.repo_full_name, r.title, r.branch, r.base_ref, r.base_sha,
                    r.design_doc_md, r.status, r.current_revision, r.created_at, r.updated_at,
                    COALESCE(f.file_count, 0)::int AS file_count,
                    COALESCE(f.added_lines, 0)::int AS added_lines,
                    COALESCE(f.deleted_lines, 0)::int AS deleted_lines,
                    COALESCE(rev.status, 'draft') AS latest_revision_status
             FROM reviews r
             LEFT JOIN review_revisions rev
               ON rev.review_id = r.id AND rev.revision = r.current_revision
             LEFT JOIN (
                 SELECT review_id, revision,
                        COUNT(*) FILTER (WHERE change_type <> 'context') AS file_count,
                        COALESCE(SUM(added_lines), 0) AS added_lines,
                        COALESCE(SUM(deleted_lines), 0) AS deleted_lines
                 FROM review_files
                 GROUP BY review_id, revision
             ) f ON f.review_id = r.id AND f.revision = r.current_revision
             WHERE ($1 = '' OR r.project = $1)
               AND (($2 = '' AND r.status <> 'archived') OR r.status = $2)
             ORDER BY r.updated_at DESC, r.id ASC
             LIMIT $3",
        )
        .bind(project_filter)
        .bind(status_filter)
        .bind(clamped_limit)
        .fetch_all(&self.pool)
        .await?;

        let mut summaries = Vec::with_capacity(rows.len());
        let mut review_ids = Vec::with_capacity(rows.len());
        for row in &rows {
            let summary = decode_review_summary_row(row)?;
            review_ids.push(summary.review.id.clone());
            summaries.push(summary);
        }

        let audit_map = self.load_audit_summaries(&review_ids).await?;
        for summary in &mut summaries {
            summary.audit_summary = audit_map.get(&summary.review.id).cloned();
        }
        Ok(summaries)
    }

    /// Loads one review and revision detail with full file bodies or metadata only.
    pub async fn get_review(
        &self,
        review_id: &str,
        revision: Option<i32>,
        include_files: bool,
    ) -> Result<ReviewDetail, StoreError> {
        let clean_id = review_id.trim();
        if clean_id.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review id is required".to_string(),
            ));
        }
        let requested_rev = revision.unwrap_or(0);
        if requested_rev < 0 {
            return Err(StoreError::InvalidArgument(
                "revision must be non-negative".to_string(),
            ));
        }

        let row = sqlx::query(
            "SELECT id, project, repo_full_name, title, branch, base_ref, base_sha,
                    design_doc_md, status, current_revision, created_at, updated_at
             FROM reviews
             WHERE id = $1",
        )
        .bind(clean_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "review \"{clean_id}\" not found"
            )));
        };
        let review = decode_review_row(&row)?;

        let revisions = self.list_revision_info(clean_id).await?;
        let target_rev = if requested_rev == 0 {
            latest_ready_revision(&revisions, review.current_revision)
        } else {
            requested_rev
        };
        let rev = self.get_revision(clean_id, target_rev).await?;

        let (files, files_meta) = if include_files {
            (
                self.load_review_files(clean_id, target_rev).await?,
                Vec::new(),
            )
        } else {
            (
                Vec::new(),
                self.load_review_files_meta(clean_id, target_rev).await?,
            )
        };

        let mut latest_audit = self.get_latest_audit(clean_id, Some(target_rev)).await?;
        if latest_audit.is_none() {
            latest_audit = self.get_latest_audit(clean_id, None).await?;
        }

        Ok(ReviewDetail {
            url: format_review_url("", &review.id),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online: false,
            review,
            revisions,
            revision: rev,
            files,
            files_meta,
            latest_audit,
        })
    }

    /// Updates a review lifecycle status.
    /// Approving requires a non-archived review, a matching `expected_revision` pointing to a ready revision,
    /// and no active audit (`queued`, `reviewing`, or `awaiting_triage`) on that revision.
    pub async fn update_review_status(
        &self,
        review_id: &str,
        status: ReviewStatus,
        expected_revision: Option<i32>,
    ) -> Result<Review, StoreError> {
        let clean_id = review_id.trim();
        if clean_id.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review id is required".to_string(),
            ));
        }
        if let Some(rev) = expected_revision
            && rev < 0
        {
            return Err(StoreError::InvalidArgument(
                "expected_revision must be non-negative".to_string(),
            ));
        }
        if status == ReviewStatus::Draft {
            return Err(StoreError::InvalidArgument(
                "cannot transition review status to draft".to_string(),
            ));
        }

        if status == ReviewStatus::Approved {
            let Some(exp_rev) = expected_revision.filter(|&rev| rev > 0) else {
                return Err(StoreError::InvalidArgument(
                    "expected_revision is required to approve a review".to_string(),
                ));
            };
            let row = sqlx::query(
                "UPDATE reviews
                 SET status = $2, updated_at = NOW()
                 WHERE id = $1
                   AND status <> 'archived'
                   AND current_revision = $3
                   AND EXISTS (
                       SELECT 1
                       FROM review_revisions
                       WHERE review_id = $1 AND revision = $3 AND status = 'ready'
                   )
                   AND NOT EXISTS (
                       SELECT 1
                       FROM review_audits
                       WHERE review_id = $1
                         AND revision = $3
                         AND status IN ('queued', 'reviewing', 'awaiting_triage')
                   )
                 RETURNING id, project, repo_full_name, title, branch, base_ref, base_sha,
                           design_doc_md, status, current_revision, created_at, updated_at",
            )
            .bind(clean_id)
            .bind(review_status_str(status))
            .bind(exp_rev)
            .fetch_optional(&self.pool)
            .await?;
            if let Some(row) = row {
                return decode_review_row(&row);
            }

            let diag: Option<(String, i32, String, String)> = sqlx::query_as(
                "SELECT r.status,
                        r.current_revision,
                        COALESCE(rr.status, ''),
                        COALESCE((
                            SELECT status FROM review_audits
                            WHERE review_id = r.id
                              AND revision = r.current_revision
                              AND status IN ('queued', 'reviewing', 'awaiting_triage')
                            ORDER BY created_at DESC, id DESC
                            LIMIT 1
                        ), '')
                 FROM reviews r
                 LEFT JOIN review_revisions rr
                   ON rr.review_id = r.id AND rr.revision = r.current_revision
                 WHERE r.id = $1",
            )
            .bind(clean_id)
            .fetch_optional(&self.pool)
            .await?;
            let Some((cur_status, cur_rev, cur_rev_status, active_audit_status)) = diag else {
                return Err(StoreError::NotFound(format!(
                    "review \"{clean_id}\" not found"
                )));
            };
            if cur_status == "archived" {
                return Err(StoreError::Conflict(
                    "review is archived, reopen it before approving".to_string(),
                ));
            }
            if !active_audit_status.is_empty() {
                return Err(StoreError::Conflict(format!(
                    "wait for or cancel active audit ({active_audit_status}) before approving"
                )));
            }
            return Err(StoreError::Conflict(format!(
                "review is at revision {cur_rev} ({cur_rev_status}), cannot approve revision {exp_rev}"
            )));
        }

        let row = sqlx::query(
            "UPDATE reviews
             SET status = $2, updated_at = NOW()
             WHERE id = $1
             RETURNING id, project, repo_full_name, title, branch, base_ref, base_sha,
                       design_doc_md, status, current_revision, created_at, updated_at",
        )
        .bind(clean_id)
        .bind(review_status_str(status))
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "review \"{clean_id}\" not found"
            )));
        };
        decode_review_row(&row)
    }

    /// Deletes a review and cascades to child revisions, files, and audits.
    pub async fn delete_review(&self, review_id: &str) -> Result<(), StoreError> {
        let clean_id = review_id.trim();
        let res = sqlx::query("DELETE FROM reviews WHERE id = $1")
            .bind(clean_id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!(
                "review \"{clean_id}\" not found"
            )));
        }
        Ok(())
    }

    /// Validates and saves review notes and promotes the revision to ready.
    pub async fn save_review_notes(
        &self,
        req: &SaveReviewNotesRequest,
        public_url: &str,
    ) -> Result<SaveReviewNotesResponse, StoreError> {
        let review_id = req.review_id.trim();
        if review_id.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        if req.revision < 0 {
            return Err(StoreError::InvalidArgument(
                "revision must be non-negative".to_string(),
            ));
        }

        let title = req.title.trim();
        let design_doc_md = req.design_doc_md.trim();
        let summary_md = req.summary_md.trim();
        let step_summary_md = req.step_summary_md.trim();
        let diagram_mermaid = req.diagram_mermaid.trim();
        scan_labeled_secrets("title", title)?;
        scan_labeled_secrets("design_doc_md", design_doc_md)?;
        scan_labeled_secrets("summary_md", summary_md)?;
        scan_labeled_secrets("step_summary_md", step_summary_md)?;
        scan_labeled_secrets("diagram_mermaid", diagram_mermaid)?;
        for (idx, test) in req.tests.iter().enumerate() {
            scan_labeled_secrets(&format!("tests[{idx}].command"), &test.command)?;
            scan_labeled_secrets(&format!("tests[{idx}].scope"), &test.scope)?;
            scan_labeled_secrets(&format!("tests[{idx}].summary"), &test.summary)?;
        }

        let diagram = match req.diagram.as_ref() {
            Some(raw) => Some(normalize_review_diagram(raw)?),
            None => None,
        };
        let diagram_json = match diagram {
            Some(ref d) => Some(serde_json::to_value(d)?),
            None => None,
        };
        let tests_json = serde_json::to_value(&req.tests)?;

        let mut tx = self.pool.begin().await?;
        let current: Option<(i32,)> =
            sqlx::query_as("SELECT current_revision FROM reviews WHERE id = $1 FOR UPDATE")
                .bind(review_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((current_rev,)) = current else {
            return Err(StoreError::NotFound(format!(
                "review \"{review_id}\" not found"
            )));
        };

        let target_rev = if req.revision == 0 {
            current_rev
        } else {
            req.revision
        };
        let (exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM review_revisions WHERE review_id = $1 AND revision = $2)",
        )
        .bind(review_id)
        .bind(target_rev)
        .fetch_one(&mut *tx)
        .await?;
        if !exists {
            return Err(StoreError::NotFound(format!(
                "revision {target_rev} not found on review \"{review_id}\""
            )));
        }
        if target_rev > 1 && step_summary_md.is_empty() {
            return Err(StoreError::InvalidArgument(format!(
                "step_summary_md is required for revision {target_rev} to explain changes since revision {}",
                target_rev - 1
            )));
        }

        sqlx::query(
            "UPDATE review_revisions
             SET summary_md = $3,
                 step_summary_md = $4,
                 tests_json = $5,
                 diagram_mermaid = $6,
                 diagram_json = $7,
                 guidance_from_revision = 0,
                 source_agent = CASE WHEN $8 <> '' THEN $8 ELSE source_agent END,
                 status = $9
             WHERE review_id = $1 AND revision = $2",
        )
        .bind(review_id)
        .bind(target_rev)
        .bind(summary_md)
        .bind(step_summary_md)
        .bind(tests_json)
        .bind(diagram_mermaid)
        .bind(diagram_json)
        .bind(req.source_agent.trim())
        .bind(revision_status_str(RevisionStatus::Ready))
        .execute(&mut *tx)
        .await?;

        let (final_status_raw,): (String,) = sqlx::query_as(
            "UPDATE reviews
             SET title = CASE WHEN $2 <> '' THEN $2 ELSE title END,
                 design_doc_md = CASE WHEN $3 <> '' THEN $3 ELSE design_doc_md END,
                 status = CASE WHEN status IN ('draft', 'changes_requested') THEN 'open' ELSE status END,
                 updated_at = NOW()
             WHERE id = $1
             RETURNING status",
        )
        .bind(review_id)
        .bind(title)
        .bind(design_doc_md)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(SaveReviewNotesResponse {
            review_id: review_id.to_string(),
            revision: target_rev,
            status: parse_review_status(&final_status_raw)?,
            url: format_review_url(public_url, review_id),
        })
    }

    /// Returns the highest audited revision strictly before `revision`, if any.
    pub async fn get_latest_audited_revision_before(
        &self,
        review_id: &str,
        revision: i32,
    ) -> Result<Option<i32>, StoreError> {
        let clean_id = review_id.trim();
        if clean_id.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        if revision <= 1 {
            return Ok(None);
        }
        let (max_rev,): (i32,) = sqlx::query_as(
            "SELECT COALESCE(MAX(a.revision), 0)::int
             FROM review_audits a
             WHERE a.review_id = $1
               AND a.revision < $2
               AND (
                   a.status IN ('awaiting_triage', 'awaiting_human', 'fixes_approved', 'completed')
                   OR EXISTS (
                       SELECT 1 FROM review_audit_runs r
                       WHERE r.audit_id = a.id
                         AND r.status = 'completed'
                         AND r.node_kind IN ('reviewer', 'specialist')
                   )
               )",
        )
        .bind(clean_id)
        .bind(revision)
        .fetch_one(&self.pool)
        .await?;
        Ok((max_rev > 0).then_some(max_rev))
    }

    /// Returns the lifecycle status and current revision for `review_id`.
    pub async fn get_review_watch_state(
        &self,
        review_id: &str,
    ) -> Result<ReviewWatchState, StoreError> {
        let clean_id = review_id.trim();
        if clean_id.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        let row: Option<(String, i32)> =
            sqlx::query_as("SELECT status, current_revision FROM reviews WHERE id = $1")
                .bind(clean_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some((status_raw, current_revision)) = row else {
            return Err(StoreError::NotFound(format!(
                "review \"{clean_id}\" not found"
            )));
        };
        Ok(ReviewWatchState {
            status: parse_review_status(&status_raw)?,
            current_revision,
        })
    }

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

    pub(crate) async fn load_audit_summaries(
        &self,
        review_ids: &[String],
    ) -> Result<HashMap<String, ReviewAuditSummary>, StoreError> {
        if review_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query(
            "WITH latest AS (
                 SELECT DISTINCT ON (review_id) id, review_id, revision, status
                 FROM review_audits
                 WHERE review_id = ANY($1)
                 ORDER BY review_id, created_at DESC, id DESC
             )
             SELECT l.review_id, l.id, l.revision, l.status,
                    COALESCE(r.total_reviewers, 0)::int AS total_reviewers,
                    COALESCE(r.done_reviewers, 0)::int AS done_reviewers,
                    COALESCE(r.failed_reviewers, 0)::int AS failed_reviewers,
                    COALESCE(f.total_findings, 0)::int AS total_findings,
                    COALESCE(f.confirmed_count, 0)::int AS confirmed_count,
                    COALESCE(f.dismissed_count, 0)::int AS dismissed_count,
                    COALESCE(f.approved_fix_count, 0)::int AS approved_fix_count,
                    COALESCE(f.fixed_count, 0)::int AS fixed_count
             FROM latest l
             LEFT JOIN (
                 SELECT audit_id,
                        COUNT(*) FILTER (WHERE status <> 'skipped' AND node_kind IN ('reviewer', 'specialist')) AS total_reviewers,
                        COUNT(*) FILTER (WHERE status = 'completed' AND node_kind IN ('reviewer', 'specialist')) AS done_reviewers,
                        COUNT(*) FILTER (WHERE status = 'failed' AND node_kind IN ('reviewer', 'specialist')) AS failed_reviewers
                 FROM review_audit_runs
                 GROUP BY audit_id
             ) r ON r.audit_id = l.id
             LEFT JOIN (
                 SELECT audit_id,
                        COUNT(*) FILTER (WHERE duplicate_of_id IS NULL) AS total_findings,
                        COUNT(*) FILTER (WHERE duplicate_of_id IS NULL AND triage_status = 'confirmed') AS confirmed_count,
                        COUNT(*) FILTER (WHERE duplicate_of_id IS NULL AND triage_status = 'dismissed') AS dismissed_count,
                        COUNT(*) FILTER (WHERE duplicate_of_id IS NULL AND human_decision = 'approved') AS approved_fix_count,
                        COUNT(*) FILTER (WHERE duplicate_of_id IS NULL AND fixed_in_revision > 0) AS fixed_count
                 FROM review_findings
                 GROUP BY audit_id
             ) f ON f.audit_id = l.id",
        )
        .bind(review_ids)
        .fetch_all(&self.pool)
        .await?;

        let mut map = HashMap::with_capacity(rows.len());
        for row in rows {
            let review_id: String = row.try_get("review_id")?;
            let status_raw: String = row.try_get("status")?;
            map.insert(
                review_id,
                ReviewAuditSummary {
                    audit_id: row.try_get("id")?,
                    revision: row.try_get("revision")?,
                    status: parse_audit_status(&status_raw)?,
                    total_reviewers: row.try_get("total_reviewers")?,
                    done_reviewers: row.try_get("done_reviewers")?,
                    failed_reviewers: row.try_get("failed_reviewers")?,
                    total_findings: row.try_get("total_findings")?,
                    confirmed_count: row.try_get("confirmed_count")?,
                    dismissed_count: row.try_get("dismissed_count")?,
                    approved_fix_count: row.try_get("approved_fix_count")?,
                    fixed_count: row.try_get("fixed_count")?,
                },
            );
        }
        Ok(map)
    }

    async fn list_revision_info(
        &self,
        review_id: &str,
    ) -> Result<Vec<ReviewRevisionInfo>, StoreError> {
        let rows = sqlx::query(
            "SELECT revision, head_sha, step_summary_md, status, source_agent, created_at
             FROM review_revisions
             WHERE review_id = $1
             ORDER BY revision ASC",
        )
        .bind(review_id)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let status_raw: String = row.try_get("status")?;
            out.push(ReviewRevisionInfo {
                revision: row.try_get("revision")?,
                head_sha: row.try_get("head_sha")?,
                step_summary_md: row.try_get("step_summary_md")?,
                status: parse_revision_status(&status_raw)?,
                source_agent: row.try_get("source_agent")?,
                created_at: row.try_get("created_at")?,
            });
        }
        Ok(out)
    }

    async fn get_revision(
        &self,
        review_id: &str,
        revision: i32,
    ) -> Result<ReviewRevision, StoreError> {
        let row = sqlx::query(
            "SELECT review_id, revision, base_sha, head_sha, summary_md, step_summary_md,
                    impact_md, tests_json, diagram_mermaid, diagram_json,
                    guidance_from_revision, snapshot_origin, status, source_agent, created_at
             FROM review_revisions
             WHERE review_id = $1 AND revision = $2",
        )
        .bind(review_id)
        .bind(revision)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "revision {revision} not found on review \"{review_id}\""
            )));
        };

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
            snapshot_origin: parse_snapshot_origin(&origin_raw)?,
            status: parse_revision_status(&status_raw)?,
            source_agent: row.try_get("source_agent")?,
            created_at: row.try_get("created_at")?,
        })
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
        status: parse_review_status(&status_raw)?,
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
        latest_revision_status: parse_revision_status(&latest_rev_status_raw)?,
        audit_summary: None,
    })
}

fn decode_review_file_row(row: &PgRow) -> Result<ReviewFile, StoreError> {
    let ct_raw: String = row.try_get("change_type")?;
    Ok(ReviewFile {
        id: row.try_get("id")?,
        review_id: row.try_get("review_id")?,
        revision: row.try_get("revision")?,
        path: row.try_get("path")?,
        old_path: row.try_get("old_path")?,
        change_type: parse_file_change_type(&ct_raw)?,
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

fn decode_review_file_meta_row(row: &PgRow) -> Result<ReviewFileMeta, StoreError> {
    let ct_raw: String = row.try_get("change_type")?;
    Ok(ReviewFileMeta {
        id: row.try_get("id")?,
        review_id: row.try_get("review_id")?,
        revision: row.try_get("revision")?,
        path: row.try_get("path")?,
        old_path: row.try_get("old_path")?,
        change_type: parse_file_change_type(&ct_raw)?,
        language: row.try_get("language")?,
        added_lines: row.try_get("added_lines")?,
        deleted_lines: row.try_get("deleted_lines")?,
        before_sha: row.try_get("before_sha")?,
        after_sha: row.try_get("after_sha")?,
        omitted_reason: row.try_get("omitted_reason")?,
    })
}

struct NewRevision<'a> {
    review_id: &'a str,
    revision: i32,
    base_sha: &'a str,
    head_sha: &'a str,
    impact_md: &'a str,
    snapshot_origin: SnapshotOrigin,
    source_agent: &'a str,
    files: &'a [ReviewFileInput],
}

async fn insert_revision_and_files(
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
    .bind(snapshot_origin_str(rev.snapshot_origin))
    .bind(revision_status_str(RevisionStatus::Draft))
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
        .bind(file_change_type_str(file.change_type))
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

fn validate_and_normalize_files(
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

fn check_files_secrets(files: &[ReviewFileInput]) -> Result<(), StoreError> {
    for file in files {
        if !file.omitted_reason.is_empty() {
            continue;
        }
        scan_labeled_secrets(&format!("{} (after)", file.path), &file.after_content)?;
        scan_labeled_secrets(&format!("{} (before)", file.path), &file.before_content)?;
        scan_labeled_secrets(&format!("{} (diff)", file.path), &file.unified_diff)?;
    }
    Ok(())
}

fn latest_ready_revision(revisions: &[ReviewRevisionInfo], fallback: i32) -> i32 {
    revisions
        .iter()
        .rev()
        .find(|rev| rev.status == RevisionStatus::Ready)
        .map_or(fallback, |rev| rev.revision)
}

fn clean_diagram_text(label: &str, raw: &str, required: bool) -> Result<String, StoreError> {
    if raw.contains('\0') {
        return Err(StoreError::InvalidArgument(format!(
            "binary NUL byte in {label}"
        )));
    }
    let clean = raw.trim();
    if required && clean.is_empty() {
        return Err(StoreError::InvalidArgument(format!("{label} is required")));
    }
    scan_labeled_secrets(label, clean)?;
    Ok(clean.to_string())
}

fn validate_diagram_enum(label: &str, raw: &str, allowed: &[&str]) -> Result<String, StoreError> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() || allowed.contains(&clean.as_str()) {
        return Ok(clean);
    }
    Err(StoreError::InvalidArgument(format!(
        "invalid {label} \"{raw}\""
    )))
}

fn normalize_review_diagram(raw: &ReviewDiagram) -> Result<ReviewDiagram, StoreError> {
    if raw.nodes.is_empty() {
        return Err(StoreError::InvalidArgument(
            "diagram requires at least one node".to_string(),
        ));
    }
    if raw.groups.len() > MAX_DIAGRAM_GROUPS {
        return Err(StoreError::InvalidArgument(format!(
            "diagram allows at most {MAX_DIAGRAM_GROUPS} groups"
        )));
    }
    if raw.nodes.len() > MAX_DIAGRAM_NODES {
        return Err(StoreError::InvalidArgument(format!(
            "diagram allows at most {MAX_DIAGRAM_NODES} nodes"
        )));
    }
    if raw.edges.len() > MAX_DIAGRAM_EDGES {
        return Err(StoreError::InvalidArgument(format!(
            "diagram allows at most {MAX_DIAGRAM_EDGES} edges"
        )));
    }

    let title = clean_diagram_text("diagram.title", &raw.title, false)?;
    let subtitle = clean_diagram_text("diagram.subtitle", &raw.subtitle, false)?;
    let direction = validate_diagram_enum("diagram.direction", &raw.direction, &["lr", "tb"])?;

    let mut group_ids = HashSet::with_capacity(raw.groups.len());
    let mut groups = Vec::with_capacity(raw.groups.len());
    for (idx, group) in raw.groups.iter().enumerate() {
        let id = clean_diagram_text(&format!("diagram.groups[{idx}].id"), &group.id, true)?;
        if !group_ids.insert(id.clone()) {
            return Err(StoreError::InvalidArgument(format!(
                "duplicate diagram group id \"{id}\""
            )));
        }
        let g_title =
            clean_diagram_text(&format!("diagram.groups[{idx}].title"), &group.title, true)?;
        let tone = validate_diagram_enum(
            &format!("diagram.groups[{idx}].tone"),
            &group.tone,
            &["neutral", "blue", "green", "amber", "red", "purple"],
        )?;
        groups.push(ReviewDiagramGroup {
            id,
            title: g_title,
            tone,
        });
    }

    let mut node_ids = HashSet::with_capacity(raw.nodes.len());
    let mut nodes = Vec::with_capacity(raw.nodes.len());
    for (idx, node) in raw.nodes.iter().enumerate() {
        let id = clean_diagram_text(&format!("diagram.nodes[{idx}].id"), &node.id, true)?;
        if !node_ids.insert(id.clone()) {
            return Err(StoreError::InvalidArgument(format!(
                "duplicate diagram node id \"{id}\""
            )));
        }
        let group = clean_diagram_text(&format!("diagram.nodes[{idx}].group"), &node.group, false)?;
        if !group.is_empty() && !group_ids.contains(&group) {
            return Err(StoreError::InvalidArgument(format!(
                "diagram node \"{id}\" references unknown group \"{group}\""
            )));
        }
        let label = clean_diagram_text(&format!("diagram.nodes[{idx}].label"), &node.label, true)?;
        let detail =
            clean_diagram_text(&format!("diagram.nodes[{idx}].detail"), &node.detail, false)?;
        let role = validate_diagram_enum(
            &format!("diagram.nodes[{idx}].role"),
            &node.role,
            &[
                "default", "entry", "guard", "io", "warn", "error", "shutdown",
            ],
        )?;
        let references = normalize_code_references(&node.references)?;
        nodes.push(ReviewDiagramNode {
            id,
            group,
            label,
            detail,
            role,
            references,
        });
    }

    let mut edges = Vec::with_capacity(raw.edges.len());
    for (idx, edge) in raw.edges.iter().enumerate() {
        let from = clean_diagram_text(&format!("diagram.edges[{idx}].from"), &edge.from, true)?;
        let to = clean_diagram_text(&format!("diagram.edges[{idx}].to"), &edge.to, true)?;
        if !node_ids.contains(&from) {
            return Err(StoreError::InvalidArgument(format!(
                "diagram edge references unknown source node \"{from}\""
            )));
        }
        if !node_ids.contains(&to) {
            return Err(StoreError::InvalidArgument(format!(
                "diagram edge references unknown target node \"{to}\""
            )));
        }
        let label = clean_diagram_text(&format!("diagram.edges[{idx}].label"), &edge.label, false)?;
        let style = validate_diagram_enum(
            &format!("diagram.edges[{idx}].style"),
            &edge.style,
            &["solid", "dashed"],
        )?;
        edges.push(ReviewDiagramEdge {
            from,
            to,
            label,
            style,
        });
    }

    Ok(ReviewDiagram {
        title,
        subtitle,
        direction,
        groups,
        nodes,
        edges,
    })
}
