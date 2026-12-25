//! Review, revision, file, and notes persistence.

use std::collections::HashMap;

use krakozhia_protocol::audit::ReviewAuditSummary;
use krakozhia_protocol::review::{
    AddRevisionRequest, CreateReviewRequest, Review, ReviewDetail, ReviewRevision,
    ReviewRevisionInfo, ReviewStatus, ReviewSummary, RevisionStatus, SaveReviewNotesRequest,
    SaveReviewNotesResponse,
};

use self::decode::{
    decode_audit_summary_row, decode_review_row, decode_review_summary_row,
    decode_revision_info_row, decode_revision_row,
};
use self::diagram::normalize_review_diagram;
pub(crate) use self::files::load_review_files_tx;
use self::files::{
    NewRevision, check_files_secrets, insert_revision_and_files, validate_and_normalize_files,
};
use crate::{
    Store, StoreError, format_review_url, generate_prefixed_id, normalize_repo_full_name,
    parse_enum, scan_labeled_secrets, validate_project_name,
};

pub(crate) mod decode;
mod diagram;
mod files;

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
        .bind(ReviewStatus::Draft.as_str())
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

    /// Lists review summaries ordered by `updated_at DESC, id ASC`.
    /// When `status` is `None`, archived reviews are excluded unless `include_archived` is true.
    pub async fn list_reviews(
        &self,
        project: Option<&str>,
        status: Option<ReviewStatus>,
        include_archived: bool,
        limit: i64,
    ) -> Result<Vec<ReviewSummary>, StoreError> {
        let clamped_limit = if limit <= 0 { 50 } else { limit.min(200) };
        let project_filter = project.map(str::trim).unwrap_or("");
        let status_filter = status.map(ReviewStatus::as_str).unwrap_or("");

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
               AND (($2 = '' AND ($4::boolean OR r.status <> 'archived')) OR r.status = $2)
             ORDER BY r.updated_at DESC, r.id ASC
             LIMIT $3",
        )
        .bind(project_filter)
        .bind(status_filter)
        .bind(clamped_limit)
        .bind(include_archived)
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
            revisions
                .iter()
                .rev()
                .find(|rev| rev.status == RevisionStatus::Ready)
                .map_or(review.current_revision, |rev| rev.revision)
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

    /// Updates review lifecycle status with approval conflict checks.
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
        if expected_revision.is_some_and(|r| r < 0) {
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
            let Some(exp_rev) = expected_revision.filter(|&r| r > 0) else {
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
                       SELECT 1 FROM review_revisions
                       WHERE review_id = $1 AND revision = $3 AND status = 'ready'
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM review_audits
                       WHERE review_id = $1 AND revision = $3
                         AND status IN ('queued', 'reviewing', 'awaiting_triage')
                   )
                 RETURNING id, project, repo_full_name, title, branch, base_ref, base_sha,
                           design_doc_md, status, current_revision, created_at, updated_at",
            )
            .bind(clean_id)
            .bind(status.as_str())
            .bind(exp_rev)
            .fetch_optional(&self.pool)
            .await?;
            if let Some(row) = row {
                return decode_review_row(&row);
            }
            return Err(self.diagnose_approve_conflict(clean_id, exp_rev).await?);
        }

        let row = sqlx::query(
            "UPDATE reviews
             SET status = $2, updated_at = NOW()
             WHERE id = $1
             RETURNING id, project, repo_full_name, title, branch, base_ref, base_sha,
                       design_doc_md, status, current_revision, created_at, updated_at",
        )
        .bind(clean_id)
        .bind(status.as_str())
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
        if review_id.is_empty() || req.revision < 0 {
            return Err(StoreError::InvalidArgument(
                "review_id and non-negative revision are required".to_string(),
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

        let diagram_json = match req.diagram.as_ref() {
            Some(raw) => Some(serde_json::to_value(normalize_review_diagram(raw)?)?),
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
        .bind(RevisionStatus::Ready.as_str())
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
            status: parse_enum(&final_status_raw)?,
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

    /// Returns lifecycle status and current revision for SSE stream attach.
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
            status: parse_enum(&status_raw)?,
            current_revision,
        })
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
        for row in &rows {
            let (review_id, summary) = decode_audit_summary_row(row)?;
            map.insert(review_id, summary);
        }
        Ok(map)
    }

    async fn diagnose_approve_conflict(
        &self,
        clean_id: &str,
        exp_rev: i32,
    ) -> Result<StoreError, StoreError> {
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
            return Ok(StoreError::NotFound(format!(
                "review \"{clean_id}\" not found"
            )));
        };
        if cur_status == "archived" {
            return Ok(StoreError::Conflict(
                "review is archived, reopen it before approving".to_string(),
            ));
        }
        if !active_audit_status.is_empty() {
            return Ok(StoreError::Conflict(format!(
                "wait for or cancel active audit ({active_audit_status}) before approving"
            )));
        }
        Ok(StoreError::Conflict(format!(
            "review is at revision {cur_rev} ({cur_rev_status}), cannot approve revision {exp_rev}"
        )))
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
        rows.iter().map(decode_revision_info_row).collect()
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
        decode_revision_row(&row)
    }
}
