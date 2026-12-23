use std::collections::{HashMap, HashSet};

use crate::api::{
    ReviewAuditDetail, ReviewComment, ReviewCommentThread, ReviewDetail, ReviewSummary,
};
use crate::diff::{DiffDocument, FoldKey};
use crate::pb;

use super::guards::is_blocking_audit_status;

/// Tabs available on the review detail screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DetailTab {
    #[default]
    Changes,
    Graph,
    Findings,
    OverviewDiscussion,
}

impl DetailTab {
    pub const ALL: [Self; 4] = [
        Self::Graph,
        Self::Findings,
        Self::Changes,
        Self::OverviewDiscussion,
    ];

    /// Display label for the detail tab bar.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Graph => "Graph",
            Self::Findings => "Findings",
            Self::Changes => "Changes",
            Self::OverviewDiscussion => "Overview",
        }
    }
}

/// Cache key identifying one loaded file snapshot or inter-revision diff.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileCacheKey {
    pub revision: i32,
    pub compare_revision: i32,
    pub path: String,
}

/// Target attached to an open draft composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerTarget {
    InlineComment {
        file_path: String,
        side: pb::CommentSide,
        start_line: i32,
        end_line: i32,
        code_snippet: String,
    },
    ThreadReply {
        parent_id: i64,
    },
    GeneralComment,
    AskFinding {
        finding_id: i64,
        audit_id: String,
    },
}

/// Active draft input buffer in the review detail view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerState {
    pub target: ComposerTarget,
    pub body: String,
}

impl ComposerState {
    /// Returns true when the composer contains non-whitespace draft text.
    pub fn has_text(&self) -> bool {
        !self.body.trim().is_empty()
    }
}

/// Banner notifying the user that a newer revision is ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionNotice {
    pub revision: i32,
    pub message: String,
}

/// State owned by the active review detail workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailState {
    pub review_id: String,
    pub viewed_revision: i32,
    pub compare_revision: i32,
    pub active_tab: DetailTab,
    pub user_picked_tab: bool,
    pub detail: Option<ReviewDetail>,
    pub selected_file_index: usize,
    pub selected_finding_index: usize,
    pub selected_graph_node_index: usize,
    pub selected_thread_index: usize,
    pub reading_order_index: usize,
    pub findings_node_filter: Option<String>,
    pub show_hidden_findings: bool,
    pub focused_mode: bool,
    pub findings_only: bool,
    pub hunk_only: bool,
    pub file_filter: String,
    pub file_filter_active: bool,
    pub changes_focus_tree: bool,
    pub tree_cursor: usize,
    pub collapsed_dirs: HashSet<String>,
    pub expanded_folds: HashSet<FoldKey>,
    pub file_cache: HashMap<FileCacheKey, DiffDocument>,
    pub diff_scroll: usize,
    pub detail_scroll: usize,
    pub composer: Option<ComposerState>,
    pub pending_revision_notice: Option<RevisionNotice>,
    pub agent_status: pb::AgentPresenceStatus,
    pub watchers: i32,
    pub replying_comment_id: i64,
    pub loading: bool,
    pub busy: bool,
    pub error: Option<String>,
}

impl DetailState {
    /// Creates an empty detail state for `review_id`.
    pub fn new(review_id: impl Into<String>) -> Self {
        Self {
            review_id: review_id.into(),
            viewed_revision: 0,
            compare_revision: 0,
            active_tab: DetailTab::Changes,
            user_picked_tab: false,
            detail: None,
            selected_file_index: 0,
            selected_finding_index: 0,
            selected_graph_node_index: 0,
            selected_thread_index: 0,
            reading_order_index: 0,
            findings_node_filter: None,
            show_hidden_findings: false,
            focused_mode: false,
            findings_only: false,
            hunk_only: true,
            file_filter: String::new(),
            file_filter_active: false,
            changes_focus_tree: false,
            tree_cursor: 0,
            collapsed_dirs: HashSet::new(),
            expanded_folds: HashSet::new(),
            file_cache: HashMap::new(),
            diff_scroll: 0,
            detail_scroll: 0,
            composer: None,
            pending_revision_notice: None,
            agent_status: pb::AgentPresenceStatus::Unspecified,
            watchers: 0,
            replying_comment_id: 0,
            loading: false,
            busy: false,
            error: None,
        }
    }

    /// Switches to `tab` and prevents future automatic tab overrides.
    pub fn select_tab(&mut self, tab: DetailTab) {
        self.active_tab = tab;
        self.user_picked_tab = true;
    }

    /// Returns true when an open composer holds non-whitespace draft text.
    pub fn has_unsaved_drafts(&self) -> bool {
        self.composer.as_ref().is_some_and(ComposerState::has_text)
    }

    /// Replaces the loaded detail and auto-selects `Graph` when an audit is active.
    pub fn apply_detail(&mut self, detail: ReviewDetail) {
        if !detail.review.id.is_empty() {
            self.review_id = detail.review.id.clone();
        }
        if detail.revision.revision > 0 {
            self.viewed_revision = detail.revision.revision;
        }
        let has_active_audit = detail
            .latest_audit
            .as_ref()
            .is_some_and(|audit| is_blocking_audit_status(audit.audit.status));
        if !self.user_picked_tab && has_active_audit {
            self.active_tab = DetailTab::Graph;
        }
        self.detail = Some(detail);
        self.prune_stale_findings_node_filter();
    }

    /// Applies an audit detail delta when it matches the viewed revision or audit ID.
    pub fn apply_audit_detail(&mut self, audit_detail: ReviewAuditDetail) -> bool {
        let is_active = is_blocking_audit_status(audit_detail.audit.status);
        let Some(detail) = &mut self.detail else {
            return false;
        };
        let matches_target = audit_detail.audit.revision == detail.revision.revision
            || detail
                .latest_audit
                .as_ref()
                .is_some_and(|cur| cur.audit.id == audit_detail.audit.id);
        let not_older = detail.latest_audit.as_ref().is_none_or(|cur| {
            audit_detail.audit.revision >= cur.audit.revision
                || cur.audit.id == audit_detail.audit.id
        });
        if !matches_target || !not_older {
            return false;
        }
        detail.latest_audit = Some(audit_detail);
        if !self.user_picked_tab && is_active {
            self.active_tab = DetailTab::Graph;
        }
        self.prune_stale_findings_node_filter();
        true
    }

    /// Applies a comment creation, reply, or status delta to loaded threads.
    pub fn apply_comment_delta(
        &mut self,
        comment: ReviewComment,
        parent_status: Option<pb::CommentStatus>,
    ) -> bool {
        let Some(detail) = &mut self.detail else {
            return false;
        };
        if comment.revision > 0 && comment.revision != detail.revision.revision {
            return false;
        }
        match comment.parent_id {
            Some(parent_id) if parent_id > 0 => {
                let Some(thread) = detail.comments.iter_mut().find(|t| t.root.id == parent_id)
                else {
                    return false;
                };
                if let Some(existing) = thread.replies.iter_mut().find(|r| r.id == comment.id) {
                    *existing = comment;
                } else {
                    thread.replies.push(comment);
                }
                if let Some(status) = parent_status {
                    thread.root.status = status;
                    true
                } else {
                    false
                }
            }
            _ => {
                if let Some(thread) = detail.comments.iter_mut().find(|t| t.root.id == comment.id) {
                    thread.root = comment;
                } else {
                    detail.comments.push(ReviewCommentThread {
                        root: comment,
                        replies: Vec::new(),
                    });
                }
                true
            }
        }
    }

    /// Applies a review summary delta when it matches this review and current revision.
    pub fn apply_review_summary_delta(&mut self, summary: ReviewSummary) -> bool {
        let Some(detail) = &mut self.detail else {
            return false;
        };
        if summary.review.id != detail.review.id
            || (summary.review.current_revision > 0
                && summary.review.current_revision != detail.review.current_revision)
        {
            return false;
        }
        detail.review = summary.review;
        true
    }

    /// Updates a file's viewed flag in loaded metadata.
    pub fn apply_file_viewed(&mut self, file_id: i64, viewed: bool) -> bool {
        let Some(detail) = &mut self.detail else {
            return false;
        };
        let Some(meta) = detail.files_meta.iter_mut().find(|f| f.id == file_id) else {
            return false;
        };
        meta.viewed = viewed;
        true
    }

    fn prune_stale_findings_node_filter(&mut self) {
        let Some(filter_key) = self.findings_node_filter.as_deref() else {
            return;
        };
        let exists = self
            .detail
            .as_ref()
            .and_then(|d| d.latest_audit.as_ref())
            .is_some_and(|audit| {
                audit
                    .runs
                    .iter()
                    .any(|run| run.effective_node_key() == filter_key)
            });
        if !exists {
            self.findings_node_filter = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ReviewAudit, ReviewInfo, ReviewRevision};

    #[test]
    fn apply_detail_auto_selects_graph_only_for_active_audit_until_user_picks_tab() {
        let mut state = DetailState::new("rev_1");
        let active_detail = ReviewDetail {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                current_revision: 1,
                ..Default::default()
            },
            revision: ReviewRevision {
                revision: 1,
                ..Default::default()
            },
            latest_audit: Some(ReviewAuditDetail {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    revision: 1,
                    status: pb::AuditStatus::Reviewing,
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        };
        state.apply_detail(active_detail.clone());
        assert_eq!(state.active_tab, DetailTab::Graph);

        state.select_tab(DetailTab::Findings);
        state.apply_detail(active_detail);
        assert_eq!(state.active_tab, DetailTab::Findings);

        let mut idle_state = DetailState::new("rev_2");
        idle_state.apply_detail(ReviewDetail {
            review: ReviewInfo {
                id: "rev_2".to_string(),
                current_revision: 1,
                ..Default::default()
            },
            revision: ReviewRevision {
                revision: 1,
                ..Default::default()
            },
            latest_audit: Some(ReviewAuditDetail {
                audit: ReviewAudit {
                    id: "aud_2".to_string(),
                    revision: 1,
                    status: pb::AuditStatus::Completed,
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(idle_state.active_tab, DetailTab::Changes);
    }

    #[test]
    fn has_unsaved_drafts_ignores_whitespace_only_composer() {
        let mut state = DetailState::new("rev_1");
        assert!(!state.has_unsaved_drafts());

        state.composer = Some(ComposerState {
            target: ComposerTarget::GeneralComment,
            body: "   \n\t ".to_string(),
        });
        assert!(!state.has_unsaved_drafts());

        state.composer = Some(ComposerState {
            target: ComposerTarget::GeneralComment,
            body: "Check error return.".to_string(),
        });
        assert!(state.has_unsaved_drafts());
    }
}
