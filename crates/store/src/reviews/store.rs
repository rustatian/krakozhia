//! PostgreSQL JSONB persistence layer for reviews, revisions, audits, and findings.

use chrono::Utc;
use krakozhia_protocol::audit::{
    MarkFindingsFixedRequest, ReviewAudit, ReviewAuditDetailResponse, ReviewAuditStatus,
    ReviewStep, ReviewerScope, SetFindingDecisionRequest, StageConfirmedRequest, StartAuditRequest,
    SubmitFixPlanRequest, TriageFindingsRequest,
};
use krakozhia_protocol::review::{
    Review, ReviewDetail, ReviewStatus, ReviewSummary, SaveReviewNotesRequest,
    SaveReviewNotesResponse,
};
use sqlx::{Postgres, Row, Transaction};

use super::model::{
    AuditTransitionResult, CreateAuditResult, DeletedReviewArtifacts, MarkFindingsFixedResult,
    NewRevisionParams, PendingAuditWakeup, RecordedPrompt, ResetStepResult, ReviewState,
    ReviewWatchState, SaveAuditResultInput, StoredFile, StoredPromptRecord,
};
use crate::{Store, StoreError, format_review_url};

impl Store {
    /// Creates a new review row with revision 1 metadata in the JSONB `reviews` table.
    pub async fn create_review(
        &self,
        project: &str,
        params: &NewRevisionParams,
    ) -> Result<ReviewState, StoreError> {
        let now = Utc::now();
        let state = ReviewState::create(project, params, now)?;
        self.insert_review_state(&state).await
    }

    /// Inserts an already-validated `ReviewState` row into the JSONB `reviews` table.
    pub async fn insert_review_state(
        &self,
        state: &ReviewState,
    ) -> Result<ReviewState, StoreError> {
        sqlx::query(
            "INSERT INTO reviews (id, project, status, updated_at, state)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&state.review.id)
        .bind(&state.review.project)
        .bind(state.review.status.as_str())
        .bind(state.review.updated_at)
        .bind(sqlx::types::Json(state))
        .execute(&self.pool)
        .await?;
        Ok(state.clone())
    }

    /// Appends a new revision to `review_id` and cancels active audits for prior revisions.
    pub async fn add_review_revision(
        &self,
        review_id: &str,
        params: &NewRevisionParams,
        expected_revision: Option<i32>,
    ) -> Result<(ReviewState, i32), StoreError> {
        let now = Utc::now();
        let (rev, state) = self
            .mutate_review(review_id, |st| {
                st.add_revision(params, expected_revision, now)
            })
            .await?;
        Ok((state, rev))
    }

    /// Lists review summaries ordered with active reviews before `approved` and `archived`.
    pub async fn list_reviews(
        &self,
        project: Option<&str>,
        status: Option<ReviewStatus>,
        include_archived: bool,
        limit: i64,
    ) -> Result<Vec<ReviewSummary>, StoreError> {
        let clamped_limit = if limit <= 0 { 50 } else { limit.min(200) };
        let clean_project = project
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
        let status_str = status.map(|s| s.as_str());

        let rows = sqlx::query(
            "SELECT state
             FROM reviews
             WHERE ($1::text IS NULL OR project = $1)
               AND (
                   ($2::text IS NOT NULL AND status = $2)
                   OR ($2::text IS NULL AND ($4::boolean OR status <> 'archived'))
               )
             ORDER BY
                 CASE status
                     WHEN 'approved' THEN 1
                     WHEN 'archived' THEN 2
                     ELSE 0
                 END ASC,
                 updated_at DESC,
                 id ASC
             LIMIT $3",
        )
        .bind(clean_project)
        .bind(status_str)
        .bind(clamped_limit)
        .bind(include_archived)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let state: sqlx::types::Json<ReviewState> = row.try_get("state")?;
            out.push(state.0.to_summary(""));
        }
        Ok(out)
    }

    /// Loads the full JSONB `ReviewState` for `review_id`.
    pub async fn get_review_state(&self, review_id: &str) -> Result<ReviewState, StoreError> {
        let clean = review_id.trim();
        let row = sqlx::query("SELECT state FROM reviews WHERE id = $1")
            .bind(clean)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "review \"{clean}\" not found"
            )));
        };
        let state: sqlx::types::Json<ReviewState> = row.try_get("state")?;
        Ok(state.0)
    }

    /// Returns `ReviewDetail`, its immutable `snapshot_key`, and stored file entries.
    pub async fn get_review_detail(
        &self,
        review_id: &str,
        revision: Option<i32>,
    ) -> Result<(ReviewDetail, String, Vec<StoredFile>), StoreError> {
        let state = self.get_review_state(review_id).await?;
        state.to_detail(revision, "")
    }

    /// Saves review notes onto a revision and promotes draft reviews to `open`.
    pub async fn save_review_notes(
        &self,
        req: &SaveReviewNotesRequest,
        public_url: &str,
    ) -> Result<SaveReviewNotesResponse, StoreError> {
        let now = Utc::now();
        let (revision, state) = self
            .mutate_review(&req.review_id, |st| st.save_notes(req, now))
            .await?;
        Ok(SaveReviewNotesResponse {
            review_id: state.review.id.clone(),
            revision,
            status: state.review.status,
            url: format_review_url(public_url, &state.review.id),
        })
    }

    /// Updates review status with optional optimistic revision checking.
    pub async fn update_review_status(
        &self,
        review_id: &str,
        status: ReviewStatus,
        expected_revision: Option<i32>,
    ) -> Result<Review, StoreError> {
        let now = Utc::now();
        let (review, _) = self
            .mutate_review(review_id, |st| {
                st.update_status(status, expected_revision, now)
            })
            .await?;
        Ok(review)
    }

    /// Deletes a review row and returns its artifact prefixes and active audit IDs.
    pub async fn delete_review(
        &self,
        review_id: &str,
    ) -> Result<DeletedReviewArtifacts, StoreError> {
        let clean = review_id.trim();
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query("SELECT state FROM reviews WHERE id = $1 FOR UPDATE")
            .bind(clean)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "review \"{clean}\" not found"
            )));
        };
        let state: sqlx::types::Json<ReviewState> = row.try_get("state")?;
        let deleted = state.0.deleted_artifacts();
        sqlx::query("DELETE FROM reviews WHERE id = $1")
            .bind(clean)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(deleted)
    }

    /// Creates a new audit inside `ReviewState` for `review_id`.
    pub async fn create_audit(
        &self,
        review_id: &str,
        req: &StartAuditRequest,
        scope: ReviewerScope,
        tiny_diff: bool,
        only_if_first: bool,
    ) -> Result<CreateAuditResult, StoreError> {
        let now = Utc::now();
        let (res, _) = self
            .mutate_review(review_id, |st| {
                st.create_audit(req, scope, tiny_diff, only_if_first, now)
            })
            .await?;
        Ok(res)
    }

    /// Stores the Temporal workflow run ID for `audit_id`.
    pub async fn set_audit_workflow_run(
        &self,
        review_id: &str,
        audit_id: &str,
        run_id: &str,
    ) -> Result<bool, StoreError> {
        let (changed, _) = self
            .mutate_review(review_id, |st| st.set_audit_workflow_run(audit_id, run_id))
            .await?;
        Ok(changed)
    }

    /// Persists full or single-step retry workflow results idempotently.
    pub async fn save_audit_result(
        &self,
        input: &SaveAuditResultInput,
    ) -> Result<AuditTransitionResult, StoreError> {
        let now = Utc::now();
        let (res, _) = self
            .mutate_review(&input.review_id, |st| st.save_audit_result(input, now))
            .await?;
        Ok(res)
    }

    /// Cancels `audit_id` under `review_id` unless already terminal.
    pub async fn cancel_audit(
        &self,
        review_id: &str,
        audit_id: &str,
        reason: &str,
    ) -> Result<AuditTransitionResult, StoreError> {
        let now = Utc::now();
        let (res, _) = self
            .mutate_review(review_id, |st| st.cancel_audit(audit_id, reason, now))
            .await?;
        Ok(res)
    }

    /// Resets a failed retryable step to `queued` and moves the audit back to `reviewing`.
    pub async fn reset_step_for_retry(
        &self,
        review_id: &str,
        audit_id: &str,
        step: ReviewStep,
    ) -> Result<ResetStepResult, StoreError> {
        let now = Utc::now();
        let (res, _) = self
            .mutate_review(review_id, |st| st.reset_step_for_retry(audit_id, step, now))
            .await?;
        Ok(res)
    }

    /// Reverts a step retry using a CAS check (`reviewing` + `queued`).
    pub async fn revert_step_retry(
        &self,
        review_id: &str,
        audit_id: &str,
        step: ReviewStep,
        previous_audit_status: ReviewAuditStatus,
        previous_audit_error: &str,
        previous_run_error: &str,
    ) -> Result<bool, StoreError> {
        let now = Utc::now();
        let (reverted, _) = self
            .mutate_review(review_id, |st| {
                st.revert_step_retry(
                    audit_id,
                    step,
                    previous_audit_status,
                    previous_audit_error,
                    previous_run_error,
                    now,
                )
            })
            .await?;
        Ok(reverted)
    }

    /// Registers a RustFS prompt archive key idempotently for `(step, phase, artifact_key)`.
    pub async fn record_prompt_key(
        &self,
        review_id: &str,
        audit_id: &str,
        step: ReviewStep,
        artifact_key: &str,
        explicit_attempt: i32,
    ) -> Result<RecordedPrompt, StoreError> {
        let now = Utc::now();
        let (res, _) = self
            .mutate_review(review_id, |st| {
                st.record_prompt_key(audit_id, step, artifact_key, explicit_attempt, now)
            })
            .await?;
        Ok(res)
    }

    /// Loads stored prompt records for `audit_id`.
    pub async fn get_audit_prompts(
        &self,
        review_id: &str,
        audit_id: &str,
    ) -> Result<Vec<StoredPromptRecord>, StoreError> {
        let state = self.get_review_state(review_id).await?;
        state.audit_prompts(audit_id)
    }

    /// Returns detail for one audit under `review_id`.
    pub async fn get_audit_detail(
        &self,
        review_id: &str,
        audit_id: &str,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let state = self.get_review_state(review_id).await?;
        state.audit_detail(audit_id)
    }

    /// Returns the newest audit detail for `review_id`, optionally filtered by `revision`.
    pub async fn get_latest_audit(
        &self,
        review_id: &str,
        revision: Option<i32>,
    ) -> Result<Option<ReviewAuditDetailResponse>, StoreError> {
        let state = self.get_review_state(review_id).await?;
        Ok(state.latest_audit(revision))
    }

    /// Lists audits for `review_id` newest first.
    pub async fn list_audits(&self, review_id: &str) -> Result<Vec<ReviewAudit>, StoreError> {
        let state = self.get_review_state(review_id).await?;
        Ok(state.list_audits())
    }

    /// Lists active audits for `review_id`.
    pub async fn list_active_audits_for_review(
        &self,
        review_id: &str,
        before_revision: Option<i32>,
        exclude_audit_id: Option<&str>,
    ) -> Result<Vec<ReviewAudit>, StoreError> {
        let state = self.get_review_state(review_id).await?;
        Ok(state.active_audits(before_revision, exclude_audit_id))
    }

    /// Applies main-agent triage decisions inside `ReviewState`.
    pub async fn triage_findings(
        &self,
        req: &TriageFindingsRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let now = Utc::now();
        let (detail, _) = self
            .mutate_review(&req.review_id, |st| st.triage_findings(req, now))
            .await?;
        Ok(detail)
    }

    /// Sets human fix-queue decision on one finding under `review_id` / `audit_id`.
    pub async fn set_finding_decision(
        &self,
        review_id: &str,
        audit_id: &str,
        finding_id: i64,
        req: &SetFindingDecisionRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let now = Utc::now();
        let (detail, _) = self
            .mutate_review(review_id, |st| {
                st.set_finding_decision(audit_id, finding_id, req, now)
            })
            .await?;
        Ok(detail)
    }

    /// Stages all confirmed primary pending findings as approved for fixing.
    pub async fn stage_confirmed_findings(
        &self,
        review_id: &str,
        req: &StageConfirmedRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let now = Utc::now();
        let (detail, _) = self
            .mutate_review(review_id, |st| st.stage_confirmed_findings(req, now))
            .await?;
        Ok(detail)
    }

    /// Submits the human fix plan for an audit.
    pub async fn submit_fix_plan(
        &self,
        review_id: &str,
        req: &SubmitFixPlanRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let now = Utc::now();
        let (detail, _) = self
            .mutate_review(review_id, |st| st.submit_fix_plan(req, now))
            .await?;
        Ok(detail)
    }

    /// Marks findings fixed in `req.fixed_in_revision`.
    pub async fn mark_findings_fixed(
        &self,
        req: &MarkFindingsFixedRequest,
    ) -> Result<MarkFindingsFixedResult, StoreError> {
        let now = Utc::now();
        let (res, _) = self
            .mutate_review(&req.review_id, |st| st.mark_findings_fixed(req, now))
            .await?;
        Ok(res)
    }

    /// Returns compact watch state for `GET /api/v1/reviews/{id}/events`.
    pub async fn get_review_watch_state(
        &self,
        review_id: &str,
    ) -> Result<ReviewWatchState, StoreError> {
        let state = self.get_review_state(review_id).await?;
        Ok(ReviewWatchState {
            status: state.review.status,
            current_revision: state.review.current_revision,
        })
    }

    /// Returns the newest audited revision strictly before `revision`.
    pub async fn get_latest_audited_revision_before(
        &self,
        review_id: &str,
        revision: i32,
    ) -> Result<Option<i32>, StoreError> {
        let state = self.get_review_state(review_id).await?;
        Ok(state.latest_audited_revision_before(revision))
    }

    /// Returns a pending agent wakeup event for the latest audit, if any.
    pub async fn get_pending_audit_wakeup(
        &self,
        review_id: &str,
    ) -> Result<Option<PendingAuditWakeup>, StoreError> {
        let state = self.get_review_state(review_id).await?;
        Ok(state.pending_audit_wakeup())
    }

    async fn mutate_review<T, F>(
        &self,
        review_id: &str,
        mutator: F,
    ) -> Result<(T, ReviewState), StoreError>
    where
        F: FnOnce(&mut ReviewState) -> Result<T, StoreError>,
    {
        let clean = review_id.trim();
        let mut tx: Transaction<'_, Postgres> = self.pool.begin().await?;
        let row = sqlx::query("SELECT state FROM reviews WHERE id = $1 FOR UPDATE")
            .bind(clean)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "review \"{clean}\" not found"
            )));
        };
        let mut state = row.try_get::<sqlx::types::Json<ReviewState>, _>("state")?.0;
        let out = mutator(&mut state)?;
        sqlx::query(
            "UPDATE reviews
             SET status = $2, updated_at = $3, state = $4
             WHERE id = $1
               AND (status IS DISTINCT FROM $2 OR state IS DISTINCT FROM $4)",
        )
        .bind(clean)
        .bind(state.review.status.as_str())
        .bind(state.review.updated_at)
        .bind(sqlx::types::Json(&state))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((out, state))
    }
}
