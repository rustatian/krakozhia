//! Finding triage, human fix-queue decisions, fix plans, and fixed-revision linking.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    MarkFindingsFixedRequest, ReviewAuditDetailResponse, ReviewAuditStatus,
    SetFindingDecisionRequest, StageConfirmedRequest, SubmitFixPlanRequest, TriageFindingsRequest,
};
use krakozhia_protocol::finding::{ReviewFindingHumanDecision, ReviewFindingTriageStatus};

use super::model::{MarkFindingsFixedResult, ReviewState, to_audit_detail};
use crate::StoreError;

impl ReviewState {
    /// Applies main-agent triage decisions, rejecting duplicate IDs and duplicate chains.
    pub fn triage_findings(
        &mut self,
        req: &TriageFindingsRequest,
        now: DateTime<Utc>,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let stored = self.audit_mut(req.audit_id.trim())?;
        if stored.audit.status.is_terminal() {
            return Err(StoreError::Conflict(format!(
                "cannot triage findings on a \"{}\" audit",
                stored.audit.status.as_str()
            )));
        }

        let mut seen_ids = HashSet::with_capacity(req.decisions.len());
        let mut incoming_dups: HashMap<i64, i64> = HashMap::new();
        for dec in &req.decisions {
            if !seen_ids.insert(dec.finding_id) {
                return Err(StoreError::InvalidArgument(format!(
                    "duplicate triage decision for finding_id {}",
                    dec.finding_id
                )));
            }
            if let Some(target_id) = dec.duplicate_of_id {
                if target_id == dec.finding_id {
                    return Err(StoreError::InvalidArgument(format!(
                        "finding {} cannot be marked duplicate of itself",
                        dec.finding_id
                    )));
                }
                incoming_dups.insert(dec.finding_id, target_id);
            }
        }

        let existing_dups: HashMap<i64, Option<i64>> = stored
            .findings
            .iter()
            .map(|f| (f.id, f.duplicate_of_id))
            .collect();
        for dec in &req.decisions {
            if !existing_dups.contains_key(&dec.finding_id) {
                return Err(StoreError::NotFound(format!(
                    "finding {} not found on audit {}",
                    dec.finding_id, stored.audit.id
                )));
            }
            if let Some(target_id) = dec.duplicate_of_id {
                let Some(existing_target_dup) = existing_dups.get(&target_id) else {
                    return Err(StoreError::NotFound(format!(
                        "duplicate target finding {target_id} not found on audit {}",
                        stored.audit.id
                    )));
                };
                if existing_target_dup.is_some() || incoming_dups.contains_key(&target_id) {
                    return Err(StoreError::InvalidArgument(format!(
                        "duplicate chain rejected: finding {target_id} is itself a duplicate"
                    )));
                }
            }
        }

        for dec in &req.decisions {
            if let Some(f) = stored.findings.iter_mut().find(|f| f.id == dec.finding_id) {
                f.triage_status = dec.triage_status;
                if let Some(likelihood) = dec.likelihood {
                    f.likelihood = likelihood;
                }
                if dec.duplicate_of_id.is_some() {
                    f.duplicate_of_id = dec.duplicate_of_id;
                } else if dec.triage_status == ReviewFindingTriageStatus::Confirmed {
                    f.duplicate_of_id = None;
                }
                f.main_agent_note = dec.main_agent_note.trim().to_string();
                f.updated_at = now;
            }
        }

        stored.audit.triage_summary_md = req.summary_md.trim().to_string();
        stored.audit.status = ReviewAuditStatus::AwaitingHuman;
        stored.audit.updated_at = now;
        let detail = to_audit_detail(stored);
        self.review.updated_at = now;
        Ok(detail)
    }

    /// Updates human fix-queue decision on one primary finding.
    pub fn set_finding_decision(
        &mut self,
        audit_id: &str,
        finding_id: i64,
        req: &SetFindingDecisionRequest,
        now: DateTime<Utc>,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let stored = self.audit_mut(audit_id)?;
        if stored.audit.status.is_terminal() {
            return Err(StoreError::Conflict(format!(
                "cannot update finding decision on a \"{}\" audit",
                stored.audit.status.as_str()
            )));
        }
        let Some(finding) = stored.findings.iter_mut().find(|f| f.id == finding_id) else {
            return Err(StoreError::NotFound(format!(
                "finding {finding_id} not found on audit \"{audit_id}\""
            )));
        };
        if finding.duplicate_of_id.is_some() {
            return Err(StoreError::Conflict(
                "cannot set human decision on a duplicate finding".to_string(),
            ));
        }
        finding.human_decision = req.decision;
        finding.updated_at = now;
        stored.audit.updated_at = now;
        let detail = to_audit_detail(stored);
        self.review.updated_at = now;
        Ok(detail)
    }

    /// Stages all confirmed primary pending findings as approved for fixing.
    pub fn stage_confirmed_findings(
        &mut self,
        req: &StageConfirmedRequest,
        now: DateTime<Utc>,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let stored = self.audit_mut(req.audit_id.trim())?;
        if stored.audit.status.is_terminal() {
            return Err(StoreError::Conflict(format!(
                "cannot stage findings on a \"{}\" audit",
                stored.audit.status.as_str()
            )));
        }
        for f in &mut stored.findings {
            if f.duplicate_of_id.is_none()
                && f.triage_status == ReviewFindingTriageStatus::Confirmed
                && f.human_decision == ReviewFindingHumanDecision::Pending
            {
                f.human_decision = ReviewFindingHumanDecision::Approved;
                f.updated_at = now;
            }
        }
        stored.audit.updated_at = now;
        let detail = to_audit_detail(stored);
        self.review.updated_at = now;
        Ok(detail)
    }

    /// Finalizes the human fix plan and moves the audit to `fixes_approved` or `completed`.
    pub fn submit_fix_plan(
        &mut self,
        req: &SubmitFixPlanRequest,
        now: DateTime<Utc>,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let stored = self.audit_mut(req.audit_id.trim())?;
        if stored.audit.status.is_terminal() {
            return Err(StoreError::Conflict(format!(
                "cannot submit fix plan on a \"{}\" audit",
                stored.audit.status.as_str()
            )));
        }

        let mut approved_count = 0usize;
        if req.use_queued {
            for f in &stored.findings {
                if f.duplicate_of_id.is_none()
                    && f.human_decision == ReviewFindingHumanDecision::Approved
                {
                    approved_count += 1;
                }
            }
        } else {
            let approved_set: HashSet<i64> = req.approved_finding_ids.iter().copied().collect();
            for f in &mut stored.findings {
                if f.duplicate_of_id.is_some() {
                    continue;
                }
                if approved_set.contains(&f.id) {
                    f.human_decision = ReviewFindingHumanDecision::Approved;
                    approved_count += 1;
                } else {
                    f.human_decision = ReviewFindingHumanDecision::Rejected;
                }
                f.updated_at = now;
            }
        }

        stored.audit.status = if approved_count == 0 {
            ReviewAuditStatus::Completed
        } else {
            ReviewAuditStatus::FixesApproved
        };
        stored.audit.error_message = String::new();
        stored.audit.updated_at = now;
        let detail = to_audit_detail(stored);
        self.review.updated_at = now;
        Ok(detail)
    }

    /// Links fixed findings to `fixed_in_revision` and closes audits with zero remaining fixes.
    pub fn mark_findings_fixed(
        &mut self,
        req: &MarkFindingsFixedRequest,
        now: DateTime<Utc>,
    ) -> Result<MarkFindingsFixedResult, StoreError> {
        if req.finding_ids.is_empty() || req.fixed_in_revision <= 0 {
            return Err(StoreError::InvalidArgument(
                "finding_ids and positive fixed_in_revision are required".to_string(),
            ));
        }
        let ids: BTreeSet<i64> = req.finding_ids.iter().copied().collect();
        if ids.iter().any(|&id| id <= 0) {
            return Err(StoreError::InvalidArgument(
                "finding_ids must be positive".to_string(),
            ));
        }
        if !self
            .revisions
            .iter()
            .any(|r| r.revision.revision == req.fixed_in_revision)
        {
            return Err(StoreError::NotFound(format!(
                "revision {} not found on review {}",
                req.fixed_in_revision, self.review.id
            )));
        }

        let mut matched = 0usize;
        let mut touched_audits = BTreeSet::new();
        for (idx, stored) in self.audits.iter_mut().enumerate() {
            for f in &mut stored.findings {
                if ids.contains(&f.id) {
                    f.fixed_in_revision = req.fixed_in_revision;
                    f.updated_at = now;
                    matched += 1;
                    touched_audits.insert(idx);
                }
            }
        }
        if matched != ids.len() {
            return Err(StoreError::NotFound(format!(
                "one or more finding_ids were not found on review {}",
                self.review.id
            )));
        }

        let mut completed_audit = false;
        let mut last_idx = 0usize;
        for idx in touched_audits {
            last_idx = idx;
            let stored = &mut self.audits[idx];
            let remaining = stored
                .findings
                .iter()
                .filter(|f| {
                    f.human_decision == ReviewFindingHumanDecision::Approved
                        && f.fixed_in_revision == 0
                })
                .count();
            if remaining == 0 && stored.audit.status == ReviewAuditStatus::FixesApproved {
                stored.audit.status = ReviewAuditStatus::Completed;
                stored.audit.error_message = String::new();
                stored.audit.updated_at = now;
                completed_audit = true;
            }
        }
        self.review.updated_at = now;
        Ok(MarkFindingsFixedResult {
            detail: to_audit_detail(&self.audits[last_idx]),
            completed_audit,
        })
    }
}

#[cfg(test)]
mod tests {
    use krakozhia_protocol::audit::{
        SpecialistLens, SynthesizerCluster, SynthesizerDismissal, TriageDecisionInput,
    };
    use krakozhia_protocol::finding::ReviewFindingCategory;

    use krakozhia_protocol::audit::{
        ReviewAuditMode, ReviewStep, ReviewerScope, StartAuditRequest, SynthesizerOutput,
    };
    use krakozhia_protocol::review::{
        FileChangeType, ReviewFileInput, ReviewStatus, SaveReviewNotesRequest,
    };
    use krakozhia_protocol::temporal::{PlannedSpecialist, VerifiedFinding};

    use super::super::model::{
        NewRevisionParams, SaveAuditResultInput, SavePlanResult, SaveStepResult,
        SaveSynthesisResult, StepFindingRecord,
    };
    use super::*;

    fn sample_params(snapshot_key: &str) -> NewRevisionParams {
        NewRevisionParams {
            repo_full_name: "owner/repo.git".to_string(),
            title: "Refactor review store".to_string(),
            branch: "feat/jsonb".to_string(),
            base_ref: "main".to_string(),
            base_sha: "abc".to_string(),
            head_sha: "def".to_string(),
            snapshot_key: snapshot_key.to_string(),
            files: vec![ReviewFileInput {
                path: "src/lib.rs".to_string(),
                change_type: FileChangeType::Modified,
                language: "Rust".to_string(),
                added_lines: 3,
                deleted_lines: 1,
                before_content: "fn a() {}\n".to_string(),
                after_content: "fn a() { let _x = 1; }\n".to_string(),
                unified_diff: "@@ -1 +1 @@\n-fn a() {}\n+fn a() { let _x = 1; }\n".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn lifecycle_save_retry_revert_and_triage_invariants() {
        let now = Utc::now();
        let mut state = ReviewState::create(
            "krakozhia",
            &sample_params("revisions/r1/snapshot.tar.zst"),
            now,
        )
        .expect("create state");
        assert_eq!(state.review.repo_full_name, "owner/repo");
        assert!(
            state
                .update_status(ReviewStatus::Approved, None, now)
                .is_err()
        );

        state
            .save_notes(
                &SaveReviewNotesRequest {
                    review_id: state.review.id.clone(),
                    summary_md: "Ready".to_string(),
                    ..Default::default()
                },
                now,
            )
            .expect("save notes");
        assert_eq!(state.review.status, ReviewStatus::Open);

        let created = state
            .create_audit(
                &StartAuditRequest {
                    revision: 1,
                    mode: ReviewAuditMode::Full,
                    ..Default::default()
                },
                ReviewerScope::Both,
                false,
                false,
                now,
            )
            .expect("create audit");
        assert!(created.created);
        let audit_id = created.detail.expect("detail").audit.id;

        let saved = state
            .save_audit_result(
                &SaveAuditResultInput {
                    review_id: state.review.id.clone(),
                    audit_id: audit_id.clone(),
                    plan: Some(SavePlanResult {
                        planned: vec![PlannedSpecialist {
                            lens: SpecialistLens::CorrectnessSecurity,
                            focus_bullets: Vec::new(),
                            target_bundles: Vec::new(),
                            assigned_skills: Vec::new(),
                        }],
                        ..Default::default()
                    }),
                    steps: vec![
                        SaveStepResult {
                            step: ReviewStep::Codex,
                            succeeded: true,
                            error_message: String::new(),
                            findings: vec![StepFindingRecord {
                                step: ReviewStep::Codex,
                                finding: VerifiedFinding {
                                    title: "Dup root".to_string(),
                                    category: ReviewFindingCategory::Bug,
                                    anchor_verified: true,
                                    ..Default::default()
                                },
                            }],
                            prompt_key: String::new(),
                            session_id: String::new(),
                            started_at: None,
                            finished_at: None,
                        },
                        SaveStepResult {
                            step: ReviewStep::CorrectnessSecurity,
                            succeeded: false,
                            error_message: "timeout".to_string(),
                            findings: Vec::new(),
                            prompt_key: String::new(),
                            session_id: String::new(),
                            started_at: None,
                            finished_at: None,
                        },
                    ],
                    synthesis: Some(SaveSynthesisResult {
                        output: Some(SynthesizerOutput {
                            clusters: vec![SynthesizerCluster {
                                canonical_finding_id: 1,
                                duplicate_ids: vec![1],
                                found_by_nodes: vec!["agy:correctness-security".to_string()],
                            }],
                            dismissals: vec![SynthesizerDismissal {
                                finding_id: 1,
                                reason: "noise".to_string(),
                            }],
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    first_finding_id: 1,
                    ..Default::default()
                },
                now,
            )
            .expect("save result");
        assert!(saved.changed);
        assert_eq!(saved.detail.audit.status, ReviewAuditStatus::AwaitingTriage);
        // Canonical cluster root must not be dismissed.
        assert_eq!(
            saved.detail.findings[0].triage_status,
            ReviewFindingTriageStatus::Pending
        );

        // Idempotent retry of save_audit_result does not double-write.
        let again = state
            .save_audit_result(
                &SaveAuditResultInput {
                    review_id: state.review.id.clone(),
                    audit_id: audit_id.clone(),
                    ..Default::default()
                },
                now,
            )
            .expect("second save");
        assert!(!again.changed);

        // Planner cannot be retried; failed specialist can.
        assert!(
            state
                .reset_step_for_retry(&audit_id, ReviewStep::Planner, now)
                .is_err()
        );
        assert!(
            state
                .reset_step_for_retry(&audit_id, ReviewStep::Codex, now)
                .is_err()
        );
        let reset = state
            .reset_step_for_retry(&audit_id, ReviewStep::CorrectnessSecurity, now)
            .expect("reset failed step");
        assert_eq!(
            reset.previous_audit_status,
            ReviewAuditStatus::AwaitingTriage
        );
        assert!(
            state
                .revert_step_retry(
                    &audit_id,
                    ReviewStep::CorrectnessSecurity,
                    reset.previous_audit_status,
                    &reset.previous_audit_error,
                    &reset.previous_run_error,
                    now,
                )
                .expect("revert")
        );

        // Duplicate finding_id in triage request is rejected.
        let err = state.triage_findings(
            &TriageFindingsRequest {
                review_id: state.review.id.clone(),
                audit_id,
                decisions: vec![
                    TriageDecisionInput {
                        finding_id: 1,
                        triage_status: ReviewFindingTriageStatus::Confirmed,
                        likelihood: None,
                        duplicate_of_id: None,
                        main_agent_note: String::new(),
                    },
                    TriageDecisionInput {
                        finding_id: 1,
                        triage_status: ReviewFindingTriageStatus::Dismissed,
                        likelihood: None,
                        duplicate_of_id: None,
                        main_agent_note: String::new(),
                    },
                ],
                ..Default::default()
            },
            now,
        );
        assert!(matches!(err, Err(StoreError::InvalidArgument(_))));
    }

    #[test]
    fn prompt_key_registration_is_idempotent_and_monotonic() {
        let now = Utc::now();
        let mut state = ReviewState::create("krakozhia", &sample_params("k"), now).expect("create");
        let audit_id = state
            .create_audit(
                &StartAuditRequest {
                    revision: 1,
                    ..Default::default()
                },
                ReviewerScope::CodexOnly,
                false,
                false,
                now,
            )
            .expect("audit")
            .detail
            .expect("detail")
            .audit
            .id;

        let first = state
            .record_prompt_key(
                &audit_id,
                ReviewStep::Codex,
                "audits/a/prompts/1.json.zst",
                1,
                now,
            )
            .expect("first prompt");
        assert!(first.inserted);
        assert_eq!(first.record.attempt, 1);

        let dup = state
            .record_prompt_key(
                &audit_id,
                ReviewStep::Codex,
                "audits/a/prompts/1.json.zst",
                2,
                now,
            )
            .expect("dup prompt");
        assert!(!dup.inserted);
        assert_eq!(dup.record.attempt, 1);

        let second = state
            .record_prompt_key(
                &audit_id,
                ReviewStep::Codex,
                "audits/a/prompts/2.json.zst",
                4,
                now,
            )
            .expect("second prompt");
        assert!(second.inserted);
        assert_eq!(second.record.attempt, 4);
    }
}
