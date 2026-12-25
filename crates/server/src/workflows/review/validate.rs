//! Update validators for `ReviewWorkflow`.

use std::collections::BTreeSet;

use krakozhia_protocol::audit::{ReviewAuditDetailResponse, ReviewAuditStatus};
use krakozhia_protocol::finding::ReviewFindingTriageStatus;
use krakozhia_protocol::review::{ReviewStatus, RevisionStatus};
use krakozhia_protocol::temporal::{
    CancelAuditInput, PushRevisionInput, SubmitFixPlanInput, SubmitTriageInput,
    UpdateReviewStatusInput,
};

use super::render::validate_triage_decisions;
use super::{BoxErr, ReviewWorkflow, val_err};

impl ReviewWorkflow {
    fn require_current_audit(
        &self,
        audit_id: &str,
        missing_msg: &str,
    ) -> Result<&ReviewAuditDetailResponse, BoxErr> {
        let Some(latest) = &self.detail.latest_audit else {
            return Err(val_err(missing_msg));
        };
        if latest.audit.revision != self.detail.review.current_revision {
            return Err(val_err("latest audit does not match current revision"));
        }
        if latest.audit.id != audit_id {
            return Err(val_err("audit_id does not match latest audit"));
        }
        Ok(latest)
    }

    pub(crate) fn check_push_revision(&self, input: &PushRevisionInput) -> Result<(), BoxErr> {
        if self.is_closed() {
            return Err(val_err("cannot push a revision to a closed review"));
        }
        if self.has_running_audit() {
            return Err(val_err("cannot push a revision while an audit is running"));
        }
        let next_rev = self.detail.review.current_revision + 1;
        if let Some(expected) = input.expected_revision
            && expected != next_rev
        {
            return Err(val_err(format!(
                "expected next revision {expected}, workflow next revision is {next_rev}"
            )));
        }
        if input.snapshot_key.trim().is_empty() {
            return Err(val_err("snapshot_key is required"));
        }
        Ok(())
    }

    pub(crate) fn check_submit_triage(&self, input: &SubmitTriageInput) -> Result<(), BoxErr> {
        if self.is_closed() {
            return Err(val_err("cannot submit triage on a closed review"));
        }
        let latest =
            self.require_current_audit(&input.audit_id, "review has no audit to triage")?;
        if latest.audit.status != ReviewAuditStatus::AwaitingTriage {
            return Err(val_err("audit is not awaiting triage"));
        }
        validate_triage_decisions(&latest.findings, &input.decisions)
    }

    pub(crate) fn check_submit_fix_plan(&self, input: &SubmitFixPlanInput) -> Result<(), BoxErr> {
        if self.is_closed() {
            return Err(val_err("cannot submit a fix plan on a closed review"));
        }
        let latest =
            self.require_current_audit(&input.audit_id, "review has no audit for fix plan")?;
        if latest.audit.status != ReviewAuditStatus::AwaitingHuman {
            return Err(val_err("audit is not awaiting human review"));
        }
        let valid_ids: BTreeSet<i64> = latest
            .findings
            .iter()
            .filter(|f| {
                f.triage_status == ReviewFindingTriageStatus::Confirmed
                    && f.duplicate_of_id.is_none()
            })
            .map(|f| f.id)
            .collect();
        for id in &input.approved_finding_ids {
            if !valid_ids.contains(id) {
                return Err(val_err(format!(
                    "finding {id} is not an eligible confirmed primary finding"
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn check_update_status(
        &self,
        input: &UpdateReviewStatusInput,
    ) -> Result<(), BoxErr> {
        if self.is_closed() {
            return Err(val_err(format!(
                "cannot change status of a closed review ({})",
                self.detail.review.status.as_str()
            )));
        }
        if let Some(expected) = input.expected_revision
            && expected != self.detail.review.current_revision
        {
            return Err(val_err(format!(
                "expected revision {expected}, current revision is {}",
                self.detail.review.current_revision
            )));
        }
        if input.status == ReviewStatus::Approved {
            if self.detail.revision.status != RevisionStatus::Ready {
                return Err(val_err("revision is not ready for approval"));
            }
            if let Some(latest) = &self.detail.latest_audit
                && latest.audit.revision == self.detail.review.current_revision
                && matches!(
                    latest.audit.status,
                    ReviewAuditStatus::Queued
                        | ReviewAuditStatus::Reviewing
                        | ReviewAuditStatus::AwaitingTriage
                        | ReviewAuditStatus::FixesApproved
                )
            {
                return Err(val_err(format!(
                    "cannot approve while audit is {}",
                    latest.audit.status.as_str()
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn check_cancel_audit(&self, input: &CancelAuditInput) -> Result<(), BoxErr> {
        if self.is_closed() {
            return Err(val_err("cannot cancel an audit on a closed review"));
        }
        let latest =
            self.require_current_audit(&input.audit_id, "review has no audit to cancel")?;
        if latest.audit.status.is_terminal() {
            return Err(val_err(format!(
                "audit is already terminal ({})",
                latest.audit.status.as_str()
            )));
        }
        Ok(())
    }
}
