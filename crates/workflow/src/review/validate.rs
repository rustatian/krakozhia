//! Update validators for `ReviewWorkflow`.

use std::collections::{BTreeMap, BTreeSet};

use krakozhia_protocol::audit::{
    ReviewAuditDetailResponse, ReviewAuditStatus, TriageDecisionInput,
};
use krakozhia_protocol::finding::{ReviewFinding, ReviewFindingTriageStatus};
use krakozhia_protocol::review::ReviewStatus;
use krakozhia_protocol::temporal::{
    CancelAuditInput, PushRevisionInput, SubmitFixPlanInput, SubmitTriageInput,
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
        if input.status == ReviewStatus::Approved
            && let Some(latest) = &self.detail.latest_audit
            && latest.audit.revision == self.detail.review.current_revision
            && matches!(
                latest.audit.status,
                ReviewAuditStatus::Reviewing
                    | ReviewAuditStatus::AwaitingTriage
                    | ReviewAuditStatus::FixesApproved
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

fn validate_triage_decisions(
    findings: &[ReviewFinding],
    decisions: &[TriageDecisionInput],
) -> Result<(), BoxErr> {
    let ids: BTreeSet<i64> = findings.iter().map(|f| f.id).collect();
    let mut dup_target: BTreeMap<i64, i64> = findings
        .iter()
        .filter_map(|f| f.duplicate_of_id.map(|dup| (f.id, dup)))
        .collect();
    let mut effective_status: BTreeMap<i64, ReviewFindingTriageStatus> =
        findings.iter().map(|f| (f.id, f.triage_status)).collect();
    let mut seen_decisions: BTreeSet<i64> = BTreeSet::new();
    for dec in decisions {
        if !seen_decisions.insert(dec.finding_id) {
            return Err(val_err(format!(
                "duplicate triage decision for finding {}",
                dec.finding_id
            )));
        }
        if !ids.contains(&dec.finding_id) {
            return Err(val_err(format!("finding {} not found", dec.finding_id)));
        }
        if dec.triage_status == ReviewFindingTriageStatus::Pending {
            return Err(val_err(format!(
                "finding {} triage_status must be confirmed or dismissed",
                dec.finding_id
            )));
        }
        effective_status.insert(dec.finding_id, dec.triage_status);
        if let Some(dup_id) = dec.duplicate_of_id {
            if dup_id == dec.finding_id {
                return Err(val_err(format!(
                    "finding {} cannot duplicate itself",
                    dec.finding_id
                )));
            }
            if !ids.contains(&dup_id) {
                return Err(val_err(format!("duplicate target {dup_id} not found")));
            }
            dup_target.insert(dec.finding_id, dup_id);
        } else {
            dup_target.remove(&dec.finding_id);
        }
    }
    for (&fid, &target) in &dup_target {
        if dup_target.contains_key(&target) {
            return Err(val_err(format!(
                "duplicate chain detected: {fid} -> {target}"
            )));
        }
        if effective_status.get(&target) == Some(&ReviewFindingTriageStatus::Dismissed)
            && seen_decisions.contains(&fid)
            && effective_status.get(&fid) != Some(&ReviewFindingTriageStatus::Dismissed)
        {
            return Err(val_err(format!(
                "finding {fid} cannot duplicate dismissed finding {target}"
            )));
        }
    }
    for finding in findings {
        let is_primary = !dup_target.contains_key(&finding.id);
        if is_primary
            && finding.triage_status == ReviewFindingTriageStatus::Pending
            && !seen_decisions.contains(&finding.id)
        {
            return Err(val_err(format!(
                "missing triage decision for pending primary finding {}",
                finding.id
            )));
        }
    }
    Ok(())
}
