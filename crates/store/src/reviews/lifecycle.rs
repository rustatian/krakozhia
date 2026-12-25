//! Review creation, revision updates, note promotion, and lifecycle status transitions.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use krakozhia_protocol::diff::parse_unified_diff_hunks;
use krakozhia_protocol::review::{
    FileChangeType, MAX_REVIEW_FILE_BYTES, Review, ReviewFileInput, ReviewFileMeta, ReviewRevision,
    ReviewStatus, RevisionStatus, SaveReviewNotesRequest, normalize_repo_full_name,
};

use super::audit::cancel_stored_audit;
use super::diagram::normalize_review_diagram;
use super::model::{NewRevisionParams, ReviewState, StoredFile, StoredRevision};
use crate::{
    StoreError, generate_prefixed_id, normalize_project, normalize_review_path,
    scan_labeled_secrets,
};

const MAX_REVIEW_TITLE_CHARS: usize = 200;

impl ReviewState {
    /// Creates a new `ReviewState` with revision 1 after validating inputs and scanning secrets.
    pub fn create(
        project: &str,
        params: &NewRevisionParams,
        now: DateTime<Utc>,
    ) -> Result<Self, StoreError> {
        let clean_project = normalize_project(project)?;
        if clean_project.is_empty() {
            return Err(StoreError::InvalidArgument(
                "project name is required".to_string(),
            ));
        }
        let title = clean_title(&params.title, true)?;
        validate_revision_text(params)?;
        let review_id = generate_prefixed_id("rev_");
        let mut state = Self {
            review: Review {
                id: review_id,
                project: clean_project,
                repo_full_name: normalize_repo_full_name(&params.repo_full_name),
                title,
                branch: params.branch.trim().to_string(),
                base_ref: params.base_ref.trim().to_string(),
                base_sha: params.base_sha.trim().to_string(),
                design_doc_md: params.design_doc_md.trim().to_string(),
                status: ReviewStatus::Draft,
                current_revision: 1,
                created_at: now,
                updated_at: now,
            },
            revisions: Vec::new(),
            audits: Vec::new(),
            next_file_id: 1,
            next_run_id: 1,
            next_finding_id: 1,
            next_prompt_id: 1,
        };
        let files = state.build_stored_files(1, &params.files)?;
        state.revisions.push(StoredRevision {
            revision: ReviewRevision {
                review_id: state.review.id.clone(),
                revision: 1,
                base_sha: params.base_sha.trim().to_string(),
                head_sha: params.head_sha.trim().to_string(),
                impact_md: params.impact_md.trim().to_string(),
                snapshot_origin: params.snapshot_origin,
                status: RevisionStatus::Draft,
                source_agent: params.source_agent.trim().to_string(),
                created_at: now,
                ..Default::default()
            },
            snapshot_key: params.snapshot_key.trim().to_string(),
            files,
        });
        Ok(state)
    }

    /// Appends the next revision to this review and returns the created revision number.
    pub fn add_revision(
        &mut self,
        params: &NewRevisionParams,
        expected_revision: Option<i32>,
        now: DateTime<Utc>,
    ) -> Result<i32, StoreError> {
        if self.review.status == ReviewStatus::Archived {
            return Err(StoreError::Conflict(
                "cannot add revision to an archived review".to_string(),
            ));
        }
        validate_revision_text(params)?;
        let title = clean_title(&params.title, false)?;
        let next_rev = self.review.current_revision + 1;
        if let Some(expected) = expected_revision
            && expected != next_rev
        {
            return Err(StoreError::Conflict(format!(
                "review revision changed concurrently (expected {expected}, next {next_rev})"
            )));
        }
        let files = self.build_stored_files(next_rev, &params.files)?;
        let base_sha = if params.base_sha.trim().is_empty() {
            self.review.base_sha.clone()
        } else {
            params.base_sha.trim().to_string()
        };
        let mut prior_guidance_rev = 0;
        if let Some(prev) = self.revisions.iter().rev().find(|r| {
            r.revision.status == RevisionStatus::Ready && !r.revision.summary_md.is_empty()
        }) {
            prior_guidance_rev = prev.revision.revision;
        }
        self.revisions.push(StoredRevision {
            revision: ReviewRevision {
                review_id: self.review.id.clone(),
                revision: next_rev,
                base_sha,
                head_sha: params.head_sha.trim().to_string(),
                impact_md: params.impact_md.trim().to_string(),
                guidance_from_revision: prior_guidance_rev,
                snapshot_origin: params.snapshot_origin,
                status: RevisionStatus::Draft,
                source_agent: params.source_agent.trim().to_string(),
                created_at: now,
                ..Default::default()
            },
            snapshot_key: params.snapshot_key.trim().to_string(),
            files,
        });
        if !title.is_empty() {
            self.review.title = title;
        }
        let repo = normalize_repo_full_name(&params.repo_full_name);
        if !repo.is_empty() {
            self.review.repo_full_name = repo;
        }
        if !params.design_doc_md.trim().is_empty() {
            self.review.design_doc_md = params.design_doc_md.trim().to_string();
        }
        self.review.current_revision = next_rev;
        self.review.updated_at = now;
        if self.review.status == ReviewStatus::Approved {
            self.review.status = ReviewStatus::Open;
        }
        Ok(next_rev)
    }

    /// Saves review notes onto a revision, validates diagram & secrets, and promotes status.
    pub fn save_notes(
        &mut self,
        req: &SaveReviewNotesRequest,
        now: DateTime<Utc>,
    ) -> Result<i32, StoreError> {
        if self.review.status == ReviewStatus::Archived {
            return Err(StoreError::Conflict(
                "cannot update notes on an archived review".to_string(),
            ));
        }
        let summary_md = req.summary_md.trim();
        if summary_md.is_empty() {
            return Err(StoreError::InvalidArgument(
                "summary_md is required".to_string(),
            ));
        }
        scan_labeled_secrets("summary_md", summary_md)?;
        scan_labeled_secrets("step_summary_md", req.step_summary_md.trim())?;
        scan_labeled_secrets("design_doc_md", req.design_doc_md.trim())?;
        scan_labeled_secrets("diagram_mermaid", req.diagram_mermaid.trim())?;
        for (idx, test) in req.tests.iter().enumerate() {
            scan_labeled_secrets(&format!("tests[{idx}].command"), &test.command)?;
            scan_labeled_secrets(&format!("tests[{idx}].summary"), &test.summary)?;
        }
        let title = clean_title(&req.title, false)?;
        let diagram = match &req.diagram {
            Some(raw) => Some(normalize_review_diagram(raw)?),
            None => None,
        };
        let target_rev = if req.revision > 0 {
            req.revision
        } else {
            self.review.current_revision
        };
        let Some(stored_rev) = self
            .revisions
            .iter_mut()
            .find(|r| r.revision.revision == target_rev)
        else {
            return Err(StoreError::NotFound(format!(
                "revision {target_rev} not found on review {}",
                self.review.id
            )));
        };
        stored_rev.revision.summary_md = summary_md.to_string();
        if !req.step_summary_md.trim().is_empty() {
            stored_rev.revision.step_summary_md = req.step_summary_md.trim().to_string();
        }
        stored_rev.revision.tests = req.tests.clone();
        stored_rev.revision.diagram = diagram;
        stored_rev.revision.diagram_mermaid = req.diagram_mermaid.trim().to_string();
        if !req.source_agent.trim().is_empty() {
            stored_rev.revision.source_agent = req.source_agent.trim().to_string();
        }
        stored_rev.revision.status = RevisionStatus::Ready;

        if !title.is_empty() {
            self.review.title = title;
        }
        if !req.design_doc_md.trim().is_empty() {
            self.review.design_doc_md = req.design_doc_md.trim().to_string();
        }
        if self.review.status == ReviewStatus::Draft {
            self.review.status = ReviewStatus::Open;
        }
        self.review.updated_at = now;
        Ok(target_rev)
    }

    /// Updates review status with optional optimistic revision guard and approval checks.
    pub fn update_status(
        &mut self,
        next: ReviewStatus,
        expected_revision: Option<i32>,
        now: DateTime<Utc>,
    ) -> Result<Review, StoreError> {
        if let Some(expected) = expected_revision
            && expected > 0
            && self.review.current_revision != expected
        {
            return Err(StoreError::Conflict(format!(
                "review revision changed (expected {expected}, current {})",
                self.review.current_revision
            )));
        }
        if next == ReviewStatus::Approved
            && !self.revisions.iter().any(|r| {
                r.revision.revision == self.review.current_revision
                    && r.revision.status == RevisionStatus::Ready
            })
        {
            return Err(StoreError::Conflict(
                "cannot approve a review whose current revision is still draft".to_string(),
            ));
        }
        if next == ReviewStatus::Approved {
            for stored_audit in &mut self.audits {
                if !stored_audit.audit.status.is_terminal() {
                    cancel_stored_audit(stored_audit, "review approved", now);
                }
            }
        } else if next == ReviewStatus::Archived {
            for stored_audit in &mut self.audits {
                if !stored_audit.audit.status.is_terminal() {
                    cancel_stored_audit(stored_audit, "review archived", now);
                }
            }
        }
        self.review.status = next;
        self.review.updated_at = now;
        Ok(self.review.clone())
    }

    fn build_stored_files(
        &mut self,
        revision: i32,
        inputs: &[ReviewFileInput],
    ) -> Result<Vec<StoredFile>, StoreError> {
        let mut seen = HashSet::with_capacity(inputs.len());
        let mut out = Vec::with_capacity(inputs.len());
        for raw in inputs {
            let path = normalize_review_path(&raw.path)?;
            if !seen.insert(path.clone()) {
                return Err(StoreError::InvalidArgument(format!(
                    "duplicate file path \"{path}\" in revision {revision}"
                )));
            }
            let old_path = if raw.old_path.trim().is_empty() {
                String::new()
            } else {
                normalize_review_path(&raw.old_path)?
            };
            let omitted = raw.omitted_reason.trim();
            if omitted.is_empty()
                && (raw.before_content.len() > MAX_REVIEW_FILE_BYTES
                    || raw.after_content.len() > MAX_REVIEW_FILE_BYTES)
            {
                return Err(StoreError::InvalidArgument(format!(
                    "file \"{path}\" exceeds {MAX_REVIEW_FILE_BYTES} bytes without omitted_reason"
                )));
            }
            if raw.before_content.contains('\0')
                || raw.after_content.contains('\0')
                || raw.unified_diff.contains('\0')
            {
                return Err(StoreError::InvalidArgument(format!(
                    "binary NUL byte in file \"{path}\""
                )));
            }
            scan_labeled_secrets(
                &format!("file \"{path}\" before_content"),
                &raw.before_content,
            )?;
            scan_labeled_secrets(
                &format!("file \"{path}\" after_content"),
                &raw.after_content,
            )?;
            scan_labeled_secrets(&format!("file \"{path}\" unified_diff"), &raw.unified_diff)?;

            let id = self.next_file_id;
            self.next_file_id += 1;
            let hunks = if raw.change_type != FileChangeType::Context && omitted.is_empty() {
                parse_unified_diff_hunks(&path, &raw.unified_diff)
            } else {
                Vec::new()
            };
            out.push(StoredFile {
                meta: ReviewFileMeta {
                    id,
                    review_id: self.review.id.clone(),
                    revision,
                    path,
                    old_path,
                    change_type: raw.change_type,
                    language: raw.language.trim().to_ascii_lowercase(),
                    added_lines: raw.added_lines.max(0),
                    deleted_lines: raw.deleted_lines.max(0),
                    before_sha: raw.before_sha.trim().to_string(),
                    after_sha: raw.after_sha.trim().to_string(),
                    omitted_reason: omitted.to_string(),
                },
                hunks,
            });
        }
        Ok(out)
    }
}

fn validate_revision_text(params: &NewRevisionParams) -> Result<(), StoreError> {
    if params.snapshot_key.trim().is_empty() {
        return Err(StoreError::InvalidArgument(
            "snapshot_key is required".to_string(),
        ));
    }
    scan_labeled_secrets("design_doc_md", params.design_doc_md.trim())?;
    scan_labeled_secrets("impact_md", params.impact_md.trim())?;
    Ok(())
}

fn clean_title(raw: &str, required: bool) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    if required && trimmed.is_empty() {
        return Err(StoreError::InvalidArgument("title is required".to_string()));
    }
    if trimmed.chars().count() > MAX_REVIEW_TITLE_CHARS {
        return Err(StoreError::InvalidArgument(format!(
            "title exceeds {MAX_REVIEW_TITLE_CHARS} characters"
        )));
    }
    scan_labeled_secrets("title", trimmed)?;
    Ok(trimmed.to_string())
}
