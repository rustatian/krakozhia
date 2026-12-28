//! Read-only update validators for `ReviewWorkflow`.

use std::collections::BTreeSet;

use krakozhia_protocol::audit::{ReviewAuditDetailResponse, ReviewAuditStatus};
use krakozhia_protocol::review::ReviewStatus;
use krakozhia_protocol::temporal::{
    CancelAuditInput, PushRevisionInput, SubmitDisputeInput, SubmitFixPlanInput,
    UpdateReviewStatusInput,
};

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

    pub(crate) fn check_submit_dispute(&self, input: &SubmitDisputeInput) -> Result<(), BoxErr> {
        if self.is_closed() {
            return Err(val_err("cannot dispute findings on a closed review"));
        }
        let latest =
            self.require_current_audit(&input.audit_id, "review has no audit to dispute")?;
        if !matches!(
            latest.audit.status,
            ReviewAuditStatus::FixesApproved | ReviewAuditStatus::AwaitingHuman
        ) {
            return Err(val_err(
                "audit must be in fixes_approved or awaiting_human to submit a dispute",
            ));
        }
        if input.disputes.is_empty() {
            return Err(val_err("at least one dispute entry is required"));
        }

        let eligible_ids: BTreeSet<i64> = latest
            .findings
            .iter()
            .filter(|f| f.duplicate_of_id.is_none() && f.verification_status.is_actionable())
            .map(|f| f.id)
            .collect();
        let mut seen = BTreeSet::new();
        for dispute in &input.disputes {
            if !seen.insert(dispute.finding_id) {
                return Err(val_err(format!(
                    "duplicate dispute for finding {}",
                    dispute.finding_id
                )));
            }
            if !eligible_ids.contains(&dispute.finding_id) {
                return Err(val_err(format!(
                    "finding {} is not an eligible actionable primary finding",
                    dispute.finding_id
                )));
            }
            if dispute.note.trim().is_empty() {
                return Err(val_err(format!(
                    "dispute note with proof is required for finding {}",
                    dispute.finding_id
                )));
            }
        }
        Ok(())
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
        if input.approved_finding_ids.is_empty() && input.dismissed_finding_ids.is_empty() {
            return Err(val_err(
                "at least one approved or dismissed finding_id is required",
            ));
        }
        let valid_ids: BTreeSet<i64> = latest
            .findings
            .iter()
            .filter(|f| f.duplicate_of_id.is_none() && f.verification_status.is_actionable())
            .map(|f| f.id)
            .collect();
        let approved_set: BTreeSet<i64> = input.approved_finding_ids.iter().copied().collect();
        for id in &input.approved_finding_ids {
            if !valid_ids.contains(id) {
                return Err(val_err(format!(
                    "finding {id} is not an eligible actionable primary finding"
                )));
            }
        }
        for id in &input.dismissed_finding_ids {
            if !valid_ids.contains(id) {
                return Err(val_err(format!(
                    "dismissed finding {id} is not an eligible actionable primary finding"
                )));
            }
            if approved_set.contains(id) {
                return Err(val_err(format!(
                    "finding {id} cannot be both approved and dismissed"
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
        if input.status == ReviewStatus::Approved
            && let Some(latest) = &self.detail.latest_audit
            && latest.audit.revision == self.detail.review.current_revision
            && matches!(
                latest.audit.status,
                ReviewAuditStatus::Reviewing | ReviewAuditStatus::FixesApproved
            )
        {
            return Err(val_err(format!(
                "cannot approve while audit is {}",
                latest.audit.status.as_str()
            )));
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
