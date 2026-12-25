//! Pure JSONB review state structs and read-only projection helpers.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditDetailResponse, ReviewAuditNodeKind, ReviewAuditPromptPhase,
    ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus, ReviewAuditSummary, ReviewStep,
    SynthesizerOutput,
};
use krakozhia_protocol::diff::DiffHunk;
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingTriageStatus,
};
use krakozhia_protocol::review::{
    McpReviewFileStats, Review, ReviewDetail, ReviewFileInput, ReviewFileManifest, ReviewFileMeta,
    ReviewRevision, ReviewRevisionInfo, ReviewStatus, ReviewSummary, RevisionStatus,
    SnapshotOrigin,
};
use krakozhia_protocol::temporal::{PlannedSpecialist, SkippedSpecialist, VerifiedFinding};
use serde::{Deserialize, Serialize};

use crate::{StoreError, format_review_url};

/// Stored metadata and parsed hunks for one file inside a revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFile {
    /// Lightweight file metadata excluding full contents.
    pub meta: ReviewFileMeta,
    /// Pre-parsed unified diff hunks for MCP and create responses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hunks: Vec<DiffHunk>,
}

/// Stored revision record paired with its immutable RustFS snapshot key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredRevision {
    /// Revision metadata, notes, impact report, and diagram.
    pub revision: ReviewRevision,
    /// RustFS key for the immutable `snapshot.tar.zst` tarball.
    pub snapshot_key: String,
    /// File metadata and parsed hunks (without full file bodies).
    #[serde(default)]
    pub files: Vec<StoredFile>,
}

/// Prompt history record linking an audit step attempt to its RustFS archive key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPromptRecord {
    /// Review-scoped monotonic identifier.
    pub id: i64,
    /// Owning audit identifier.
    pub audit_id: String,
    /// Graph node key.
    pub node_key: String,
    /// 1-based attempt number for `(node_key, phase)`.
    pub attempt: i32,
    /// Prompt phase.
    pub phase: ReviewAuditPromptPhase,
    /// RustFS key pointing to compressed `PromptArchive`.
    pub artifact_key: String,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
}

/// Stored multi-agent audit record embedded inside `ReviewState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAudit {
    /// Audit metadata and graph edges.
    pub audit: ReviewAudit,
    /// Per-step execution records.
    #[serde(default)]
    pub runs: Vec<ReviewAuditRun>,
    /// Findings recorded for this audit.
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
    /// Prompt history records referencing RustFS archives.
    #[serde(default)]
    pub prompts: Vec<StoredPromptRecord>,
}

/// Single JSONB document persisted per review in the `reviews` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewState {
    /// Top-level review metadata.
    pub review: Review,
    /// Ordered revision records (`revision` ascending).
    #[serde(default)]
    pub revisions: Vec<StoredRevision>,
    /// Audits executed against revisions of this review.
    #[serde(default)]
    pub audits: Vec<StoredAudit>,
    /// Next review-scoped file ID.
    #[serde(default = "default_seq_id")]
    pub next_file_id: i64,
    /// Next review-scoped audit run ID.
    #[serde(default = "default_seq_id")]
    pub next_run_id: i64,
    /// Next review-scoped finding ID.
    #[serde(default = "default_seq_id")]
    pub next_finding_id: i64,
    /// Next review-scoped prompt record ID.
    #[serde(default = "default_seq_id")]
    pub next_prompt_id: i64,
}

const fn default_seq_id() -> i64 {
    1
}

/// Validated metadata and snapshot key used to create a revision inside `ReviewState`.
#[derive(Debug, Clone, Default)]
pub struct NewRevisionParams {
    /// Optional `owner/repo` slug.
    pub repo_full_name: String,
    /// Review title (required on create, optional update on new revision).
    pub title: String,
    /// Branch name (used on create).
    pub branch: String,
    /// Base ref name (used on create).
    pub base_ref: String,
    /// Base commit SHA.
    pub base_sha: String,
    /// Head commit SHA.
    pub head_sha: String,
    /// Optional inline design document Markdown.
    pub design_doc_md: String,
    /// Optional deterministic impact report Markdown.
    pub impact_md: String,
    /// Snapshot origin kind.
    pub snapshot_origin: SnapshotOrigin,
    /// Source agent identifier.
    pub source_agent: String,
    /// RustFS object key for the immutable `snapshot.tar.zst` tarball.
    pub snapshot_key: String,
    /// Uploaded files (validated for paths, secrets, and size limits).
    pub files: Vec<ReviewFileInput>,
}

/// Finding paired with its originating `ReviewStep`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepFindingRecord {
    /// Step that produced this finding.
    pub step: ReviewStep,
    /// Anchor-verified normalized finding payload.
    pub finding: VerifiedFinding,
}

/// Planner outcome persisted by `save_audit_result`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavePlanResult {
    /// True when deterministic fallback replaced the LLM planner output.
    pub used_fallback: bool,
    /// Concise plan summary.
    #[serde(default)]
    pub summary: String,
    /// Optional error message explaining fallback.
    #[serde(default)]
    pub error_message: String,
    /// Selected specialist steps.
    #[serde(default)]
    pub planned: Vec<PlannedSpecialist>,
    /// Skipped specialist steps with reasons.
    #[serde(default)]
    pub skipped: Vec<SkippedSpecialist>,
    /// Optional RustFS prompt archive key.
    #[serde(default)]
    pub prompt_key: String,
    /// CLI session ID captured during planning.
    #[serde(default)]
    pub session_id: String,
    /// Activity start timestamp.
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    /// Activity finish timestamp.
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

/// Finding-producing step outcome persisted by `save_audit_result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveStepResult {
    /// Executed review step.
    pub step: ReviewStep,
    /// True when the step succeeded.
    pub succeeded: bool,
    /// Redacted error message when failed.
    #[serde(default)]
    pub error_message: String,
    /// Normalized findings emitted by this step.
    #[serde(default)]
    pub findings: Vec<StepFindingRecord>,
    /// Optional RustFS prompt archive key.
    #[serde(default)]
    pub prompt_key: String,
    /// CLI session ID captured during execution.
    #[serde(default)]
    pub session_id: String,
    /// Activity start timestamp.
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    /// Activity finish timestamp.
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

/// Synthesizer outcome persisted by `save_audit_result`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSynthesisResult {
    /// Sanitized synthesizer output when succeeded.
    #[serde(default)]
    pub output: Option<SynthesizerOutput>,
    /// Reason synthesizer was skipped.
    #[serde(default)]
    pub skipped_reason: Option<String>,
    /// Redacted error message when failed.
    #[serde(default)]
    pub error_message: String,
    /// Optional RustFS prompt archive key.
    #[serde(default)]
    pub prompt_key: String,
    /// CLI session ID captured during synthesis.
    #[serde(default)]
    pub session_id: String,
    /// Activity start timestamp.
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    /// Activity finish timestamp.
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

/// Input passed to `save_audit_result` at the end of `ReviewWorkflow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveAuditResultInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Planner outcome when `plan_review` executed.
    #[serde(default)]
    pub plan: Option<SavePlanResult>,
    /// Finding-producing step outcomes in deterministic synthesis order.
    #[serde(default)]
    pub steps: Vec<SaveStepResult>,
    /// Synthesizer outcome when synthesis ran or was skipped.
    #[serde(default)]
    pub synthesis: Option<SaveSynthesisResult>,
    /// Optional terminal workflow failure message.
    #[serde(default)]
    pub terminal_error: Option<String>,
    /// True when this workflow execution retried one step.
    #[serde(default)]
    pub is_single_step_retry: bool,
    /// Starting finding ID used by `synthesize_findings` for new findings in `steps`.
    #[serde(default = "default_seq_id")]
    pub first_finding_id: i64,
}

/// Result of a guarded audit transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditTransitionResult {
    /// Updated audit detail response.
    pub detail: ReviewAuditDetailResponse,
    /// True when the stored state changed.
    pub changed: bool,
}

/// Result returned when attempting to create an audit record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateAuditResult {
    /// True when a new audit record was created.
    pub created: bool,
    /// Created audit detail when `created` is true.
    pub detail: Option<ReviewAuditDetailResponse>,
    /// Prior CLI session IDs keyed by `node_key` for resume.
    pub prior_sessions: BTreeMap<String, String>,
    /// First finding ID reserved as the starting synthesis ID for this audit.
    pub first_finding_id: i64,
}

/// Artifact keys owned by a deleted review for best-effort RustFS cleanup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeletedReviewArtifacts {
    /// Review identifier prefix owner.
    pub review_id: String,
    /// Revision numbers whose snapshot prefixes should be deleted.
    pub revisions: Vec<i32>,
    /// Audit IDs whose artifact prefixes should be deleted.
    pub audit_ids: Vec<String>,
    /// Active audit IDs whose Temporal workflows should be cancelled.
    pub active_audit_ids: Vec<String>,
    /// Previous review project slug for workspace activity.
    pub project: String,
    /// Previous review title for workspace activity.
    pub title: String,
}

/// Result of `mark_findings_fixed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkFindingsFixedResult {
    /// Updated audit detail for the last affected audit.
    pub detail: ReviewAuditDetailResponse,
    /// True when an audit transitioned from `fixes_approved` to `completed`.
    pub completed_audit: bool,
}

/// Pending audit wakeup sent when an implementing agent attaches to SSE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAuditWakeup {
    /// SSE event name (`audit.updated` or `findings.fix_approved`).
    pub event: String,
    /// Audit revision number.
    pub revision: i32,
    /// Audit identifier.
    pub audit_id: String,
    /// Audit status slug.
    pub audit_status: String,
}

/// Result of `record_prompt_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedPrompt {
    /// Persisted or existing prompt record.
    pub record: StoredPromptRecord,
    /// True when a new prompt entry was appended.
    pub inserted: bool,
}

/// Result of `reset_step_for_retry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetStepResult {
    /// Updated audit detail with the target step queued and audit `reviewing`.
    pub detail: ReviewAuditDetailResponse,
    /// Previous audit status saved for CAS revert.
    pub previous_audit_status: ReviewAuditStatus,
    /// Previous audit error message saved for CAS revert.
    pub previous_audit_error: String,
    /// Previous step error message saved for CAS revert.
    pub previous_run_error: String,
    /// Prior CLI session ID for the retried step.
    pub prior_session_id: String,
    /// Planner focus bullets persisted on the run, if any.
    pub focus_bullets: Vec<String>,
    /// Assigned diff bundles persisted on the run, if any.
    pub target_bundles: Vec<String>,
    /// Assigned skills persisted on the run, if any.
    pub assigned_skills: Vec<String>,
    /// Starting finding ID for newly emitted findings in this retry run.
    pub first_finding_id: i64,
    /// Findings from other steps (and protected findings) to keep during re-synthesis.
    pub preserved_findings: Vec<ReviewFinding>,
}

/// Compact review watch state used by `GET /api/v1/reviews/{id}/events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewWatchState {
    /// Current lifecycle status.
    pub status: ReviewStatus,
    /// Current revision number.
    pub current_revision: i32,
}

impl ReviewState {
    /// Returns the newest audited revision strictly before `revision`.
    pub fn latest_audited_revision_before(&self, revision: i32) -> Option<i32> {
        self.audits
            .iter()
            .filter(|a| {
                a.audit.revision < revision && a.audit.status != ReviewAuditStatus::Cancelled
            })
            .map(|a| a.audit.revision)
            .max()
    }

    /// Returns any pending agent wakeup event for the newest active audit.
    pub fn pending_audit_wakeup(&self) -> Option<PendingAuditWakeup> {
        let latest = self.audits.last()?;
        let event = match latest.audit.status {
            ReviewAuditStatus::AwaitingTriage => "audit.updated",
            ReviewAuditStatus::FixesApproved => "findings.fix_approved",
            _ => return None,
        };
        Some(PendingAuditWakeup {
            event: event.to_string(),
            revision: latest.audit.revision,
            audit_id: latest.audit.id.clone(),
            audit_status: latest.audit.status.as_str().to_string(),
        })
    }

    /// Builds a `ReviewSummary` from this state.
    pub fn to_summary(&self, public_url: &str) -> ReviewSummary {
        let latest_rev = self.revisions.last();
        let (file_count, added_lines, deleted_lines, latest_revision_status) = match latest_rev {
            Some(rev) => {
                let added: i32 = rev.files.iter().map(|f| f.meta.added_lines).sum();
                let deleted: i32 = rev.files.iter().map(|f| f.meta.deleted_lines).sum();
                (rev.files.len() as i32, added, deleted, rev.revision.status)
            }
            None => (0, 0, 0, RevisionStatus::Draft),
        };
        let audit_summary = self.audits.last().map(build_audit_summary);
        ReviewSummary {
            url: format_review_url(public_url, &self.review.id),
            review: self.review.clone(),
            file_count,
            added_lines,
            deleted_lines,
            latest_revision_status,
            audit_summary,
        }
    }

    /// Builds a `ReviewDetail` (without S3-hydrated full file bodies) for `revision`.
    pub fn to_detail(
        &self,
        revision: Option<i32>,
        public_url: &str,
    ) -> Result<(ReviewDetail, String, Vec<StoredFile>), StoreError> {
        let target = match revision {
            Some(rev) if rev > 0 => self
                .revisions
                .iter()
                .find(|r| r.revision.revision == rev)
                .ok_or_else(|| {
                    StoreError::NotFound(format!(
                        "revision {rev} not found on review {}",
                        self.review.id
                    ))
                })?,
            _ => self.revisions.last().ok_or_else(|| {
                StoreError::NotFound(format!("review {} has no revisions", self.review.id))
            })?,
        };

        let revisions: Vec<ReviewRevisionInfo> = self
            .revisions
            .iter()
            .map(|r| ReviewRevisionInfo {
                revision: r.revision.revision,
                head_sha: r.revision.head_sha.clone(),
                step_summary_md: r.revision.step_summary_md.clone(),
                status: r.revision.status,
                source_agent: r.revision.source_agent.clone(),
                created_at: r.revision.created_at,
            })
            .collect();
        let files_meta: Vec<ReviewFileMeta> = target.files.iter().map(|f| f.meta.clone()).collect();
        let latest_audit = self
            .audits
            .iter()
            .rev()
            .find(|a| a.audit.revision == target.revision.revision)
            .or_else(|| self.audits.last())
            .map(to_audit_detail);

        Ok((
            ReviewDetail {
                url: format_review_url(public_url, &self.review.id),
                audit_workflow_url: String::new(),
                temporal_ui_url: String::new(),
                agent_online: false,
                review: self.review.clone(),
                revisions,
                revision: target.revision.clone(),
                files: Vec::new(),
                files_meta,
                latest_audit,
            },
            target.snapshot_key.clone(),
            target.files.clone(),
        ))
    }

    /// Converts stored file metadata and hunks into `CreateReviewResponse` manifest entries.
    pub fn file_manifests(&self, revision: i32) -> Vec<ReviewFileManifest> {
        let Some(rev) = self
            .revisions
            .iter()
            .find(|r| r.revision.revision == revision)
        else {
            return Vec::new();
        };
        rev.files
            .iter()
            .map(|f| ReviewFileManifest {
                id: f.meta.id,
                path: f.meta.path.clone(),
                old_path: f.meta.old_path.clone(),
                change_type: f.meta.change_type,
                added_lines: f.meta.added_lines,
                deleted_lines: f.meta.deleted_lines,
                omitted_reason: f.meta.omitted_reason.clone(),
                hunks: f.hunks.clone(),
            })
            .collect()
    }

    /// Converts stored file metadata and hunks into MCP `get_review` stats entries.
    pub fn mcp_file_stats(&self, revision: i32) -> Vec<McpReviewFileStats> {
        let Some(rev) = self
            .revisions
            .iter()
            .find(|r| r.revision.revision == revision)
        else {
            return Vec::new();
        };
        rev.files
            .iter()
            .map(|f| McpReviewFileStats {
                id: f.meta.id,
                path: f.meta.path.clone(),
                old_path: f.meta.old_path.clone(),
                change_type: f.meta.change_type,
                language: f.meta.language.clone(),
                added_lines: f.meta.added_lines,
                deleted_lines: f.meta.deleted_lines,
                omitted_reason: f.meta.omitted_reason.clone(),
                hunks: f.hunks.clone(),
            })
            .collect()
    }

    /// Builds `DeletedReviewArtifacts` metadata before deleting this review row.
    pub fn deleted_artifacts(&self) -> DeletedReviewArtifacts {
        DeletedReviewArtifacts {
            review_id: self.review.id.clone(),
            revisions: self.revisions.iter().map(|r| r.revision.revision).collect(),
            audit_ids: self.audits.iter().map(|a| a.audit.id.clone()).collect(),
            active_audit_ids: self
                .audits
                .iter()
                .filter(|a| !a.audit.status.is_terminal())
                .map(|a| a.audit.id.clone())
                .collect(),
            project: self.review.project.clone(),
            title: self.review.title.clone(),
        }
    }

    /// Returns the audit detail for `audit_id`.
    pub fn audit_detail(&self, audit_id: &str) -> Result<ReviewAuditDetailResponse, StoreError> {
        let idx = self.audit_index(audit_id)?;
        Ok(to_audit_detail(&self.audits[idx]))
    }

    /// Returns the newest audit detail optionally filtered by `revision`.
    pub fn latest_audit(&self, revision: Option<i32>) -> Option<ReviewAuditDetailResponse> {
        self.audits
            .iter()
            .rev()
            .find(|a| revision.is_none_or(|r| a.audit.revision == r))
            .map(to_audit_detail)
    }

    /// Returns all audit records for this review newest first.
    pub fn list_audits(&self) -> Vec<ReviewAudit> {
        self.audits.iter().rev().map(|a| a.audit.clone()).collect()
    }

    /// Lists non-terminal audits optionally filtered by `exclude_audit_id` or `before_revision`.
    pub fn active_audits(
        &self,
        before_revision: Option<i32>,
        exclude_audit_id: Option<&str>,
    ) -> Vec<ReviewAudit> {
        self.audits
            .iter()
            .filter(|a| {
                !a.audit.status.is_terminal()
                    && exclude_audit_id.is_none_or(|ex| a.audit.id != ex)
                    && before_revision.is_none_or(|rev| a.audit.revision < rev)
            })
            .map(|a| a.audit.clone())
            .collect()
    }

    /// Returns stored prompt records for `audit_id` ordered by `(node_key, phase, attempt)`.
    pub fn audit_prompts(&self, audit_id: &str) -> Result<Vec<StoredPromptRecord>, StoreError> {
        let idx = self.audit_index(audit_id)?;
        let mut prompts = self.audits[idx].prompts.clone();
        prompts.sort_by(|a, b| {
            a.node_key
                .cmp(&b.node_key)
                .then_with(|| a.phase.as_str().cmp(b.phase.as_str()))
                .then_with(|| a.attempt.cmp(&b.attempt))
        });
        Ok(prompts)
    }

    pub(super) fn audit_index(&self, audit_id: &str) -> Result<usize, StoreError> {
        let clean = audit_id.trim();
        self.audits
            .iter()
            .position(|a| a.audit.id == clean)
            .ok_or_else(|| {
                StoreError::NotFound(format!(
                    "audit \"{clean}\" not found on review {}",
                    self.review.id
                ))
            })
    }

    pub(super) fn audit_mut(&mut self, audit_id: &str) -> Result<&mut StoredAudit, StoreError> {
        let idx = self.audit_index(audit_id)?;
        Ok(&mut self.audits[idx])
    }
}

pub(super) const fn is_protected_finding(f: &ReviewFinding) -> bool {
    !matches!(f.triage_status, ReviewFindingTriageStatus::Pending)
        || !matches!(f.human_decision, ReviewFindingHumanDecision::Pending)
        || f.fixed_in_revision > 0
}

pub(super) fn to_audit_detail(stored: &StoredAudit) -> ReviewAuditDetailResponse {
    ReviewAuditDetailResponse {
        audit: stored.audit.clone(),
        runs: stored.runs.clone(),
        findings: stored.findings.clone(),
        workflow_url: String::new(),
    }
}

fn build_audit_summary(stored: &StoredAudit) -> ReviewAuditSummary {
    let mut total_reviewers = 0;
    let mut done_reviewers = 0;
    let mut failed_reviewers = 0;
    for r in &stored.runs {
        if matches!(
            r.node_kind,
            ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
        ) {
            total_reviewers += 1;
            match r.status {
                ReviewAuditRunStatus::Completed | ReviewAuditRunStatus::Skipped => {
                    done_reviewers += 1;
                }
                ReviewAuditRunStatus::Failed => {
                    failed_reviewers += 1;
                }
                _ => {}
            }
        }
    }
    let mut total_findings = 0;
    let mut confirmed_count = 0;
    let mut dismissed_count = 0;
    let mut approved_fix_count = 0;
    let mut fixed_count = 0;
    for f in &stored.findings {
        if f.duplicate_of_id.is_some() {
            continue;
        }
        total_findings += 1;
        match f.triage_status {
            ReviewFindingTriageStatus::Confirmed => confirmed_count += 1,
            ReviewFindingTriageStatus::Dismissed => dismissed_count += 1,
            ReviewFindingTriageStatus::Pending => {}
        }
        if f.human_decision == ReviewFindingHumanDecision::Approved {
            approved_fix_count += 1;
        }
        if f.fixed_in_revision > 0 {
            fixed_count += 1;
        }
    }
    ReviewAuditSummary {
        audit_id: stored.audit.id.clone(),
        revision: stored.audit.revision,
        status: stored.audit.status,
        total_reviewers,
        done_reviewers,
        failed_reviewers,
        total_findings,
        confirmed_count,
        dismissed_count,
        approved_fix_count,
        fixed_count,
    }
}
