use chrono::{DateTime, Utc};

use krakozhia_client::{ListReviewsParams, cmp_review_summary_desc};
use krakozhia_protocol::events::{
    WorkspaceActivityItem, WorkspaceDelta, WorkspaceDeltaChange, WorkspaceProjectSummary,
    WorkspaceSnapshot,
};
use krakozhia_protocol::review::{ReviewStatus, ReviewSummary, StoreStats};

const DEFAULT_WATCH_LIMIT: usize = 50;
const MAX_RECENT_ACTIVITY: usize = 64;

/// Status filter tabs displayed in the Reviews inbox.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InboxStatusFilter {
    #[default]
    Active,
    Open,
    Changes,
    Approved,
    Archived,
    Draft,
    All,
}

impl InboxStatusFilter {
    pub const ALL: [Self; 7] = [
        Self::Active,
        Self::Open,
        Self::Changes,
        Self::Approved,
        Self::Archived,
        Self::Draft,
        Self::All,
    ];

    /// Short display label for the inbox tab bar.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Open => "Open",
            Self::Changes => "Changes",
            Self::Approved => "Approved",
            Self::Archived => "Archived",
            Self::Draft => "Draft",
            Self::All => "All",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Active => 0,
            Self::Open => 1,
            Self::Changes => 2,
            Self::Approved => 3,
            Self::Archived => 4,
            Self::Draft => 5,
            Self::All => 6,
        }
    }

    /// Returns true when `summary` matches this filter tab.
    pub fn matches(self, summary: &ReviewSummary) -> bool {
        match self {
            Self::Active => summary.review.status != ReviewStatus::Archived,
            Self::Open => summary.review.status == ReviewStatus::Open,
            Self::Changes => summary.review.status == ReviewStatus::ChangesRequested,
            Self::Approved => summary.review.status == ReviewStatus::Approved,
            Self::Archived => summary.review.status == ReviewStatus::Archived,
            Self::Draft => summary.review.status == ReviewStatus::Draft,
            Self::All => true,
        }
    }

    /// Converts this filter tab into a single-request `ListReviews` HTTP query.
    pub fn to_list_filter(self, project: &str, limit: i64) -> ListReviewsParams {
        let status = match self {
            Self::Active => None,
            Self::All => Some("all".to_string()),
            Self::Open => Some(ReviewStatus::Open.as_str().to_string()),
            Self::Changes => Some(ReviewStatus::ChangesRequested.as_str().to_string()),
            Self::Approved => Some(ReviewStatus::Approved.as_str().to_string()),
            Self::Archived => Some(ReviewStatus::Archived.as_str().to_string()),
            Self::Draft => Some(ReviewStatus::Draft.as_str().to_string()),
        };
        let trimmed_project = project.trim();
        ListReviewsParams {
            project: (!trimmed_project.is_empty()).then(|| trimmed_project.to_string()),
            status,
            include_archived: self == Self::All,
            limit,
        }
    }

    /// Advances to the next filter tab with wrap-around.
    pub const fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// Moves to the previous filter tab with wrap-around.
    pub const fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// State owned by the Reviews inbox screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxState {
    pub status_filter: InboxStatusFilter,
    pub selected_project: Option<String>,
    pub search_query: String,
    pub selected_index: usize,
    pub activity_scroll: usize,
    pub reviews: Vec<ReviewSummary>,
    pub listed_reviews: Option<Vec<ReviewSummary>>,
    pub projects: Vec<WorkspaceProjectSummary>,
    pub recent_activity: Vec<WorkspaceActivityItem>,
    pub stats: Option<StoreStats>,
    pub has_snapshot: bool,
    pub reviews_snapshot_capped: bool,
    pub max_seen_created_at: Option<DateTime<Utc>>,
    pub last_seq: u64,
    pub loading: bool,
    pub error: Option<String>,
}

/// Returns true when `ts` is strictly after the Unix epoch.
pub fn is_positive_timestamp(ts: DateTime<Utc>) -> bool {
    ts.timestamp() > 0 || (ts.timestamp() == 0 && ts.timestamp_subsec_nanos() > 0)
}

fn matches_search(summary: &ReviewSummary, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let review = &summary.review;
    review.id.to_ascii_lowercase().contains(query_lower)
        || review.title.to_ascii_lowercase().contains(query_lower)
        || review.branch.to_ascii_lowercase().contains(query_lower)
        || review
            .repo_full_name
            .to_ascii_lowercase()
            .contains(query_lower)
        || review.project.to_ascii_lowercase().contains(query_lower)
}

impl InboxState {
    /// Returns true when `filter` can be projected from the live workspace snapshot.
    pub fn can_project_from_workspace(&self, filter: InboxStatusFilter) -> bool {
        self.has_snapshot
            && !self.reviews_snapshot_capped
            && !matches!(filter, InboxStatusFilter::All | InboxStatusFilter::Archived)
    }

    /// Changes the active status tab, clears stale listed rows, and clamps selection.
    pub fn set_status_filter(&mut self, filter: InboxStatusFilter) {
        if self.status_filter != filter {
            self.status_filter = filter;
            self.listed_reviews = None;
        }
        self.clamp_selection();
    }

    fn record_created_at(&mut self, summary: &ReviewSummary) {
        if is_positive_timestamp(summary.review.created_at) {
            self.max_seen_created_at = Some(
                self.max_seen_created_at
                    .map_or(summary.review.created_at, |prev| {
                        prev.max(summary.review.created_at)
                    }),
            );
        }
    }

    fn selected_review_id(&self) -> Option<String> {
        self.filtered_reviews_iter()
            .nth(self.selected_index)
            .map(|summary| summary.review.id.clone())
    }

    fn restore_selection_by_id(&mut self, previous_id: Option<&str>) {
        let mut found = None;
        let mut len = 0usize;
        for (idx, summary) in self.filtered_reviews_iter().enumerate() {
            if found.is_none() && previous_id == Some(summary.review.id.as_str()) {
                found = Some(idx);
            }
            len += 1;
        }
        if let Some(pos) = found {
            self.selected_index = pos;
        } else if len == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= len {
            self.selected_index = len - 1;
        }
    }

    /// Selects `review_id` when it is visible in the current inbox view.
    pub fn select_review_by_id(&mut self, review_id: &str) -> bool {
        let pos = self
            .filtered_reviews_iter()
            .position(|summary| summary.review.id == review_id);
        if let Some(pos) = pos {
            self.selected_index = pos;
            return true;
        }
        false
    }

    /// Replaces workspace reviews and metadata from a `WorkspaceSnapshot`.
    pub fn apply_snapshot(&mut self, snap: WorkspaceSnapshot) {
        let prev_id = self.selected_review_id();
        self.has_snapshot = true;
        self.reviews_snapshot_capped = snap.reviews.len() >= DEFAULT_WATCH_LIMIT;
        self.last_seq = snap.seq;
        self.stats = Some(snap.stats);
        for summary in &snap.reviews {
            self.record_created_at(summary);
        }
        self.reviews = snap
            .reviews
            .into_iter()
            .filter(|summary| summary.review.status != ReviewStatus::Archived)
            .collect();
        self.reviews.sort_by(cmp_review_summary_desc);
        self.projects = snap.projects;
        self.recent_activity = snap
            .recent_activity
            .into_iter()
            .take(MAX_RECENT_ACTIVITY)
            .collect();
        self.restore_selection_by_id(prev_id.as_deref());
    }

    /// Applies one incremental `WorkspaceDelta`, ignoring strictly older sequences.
    pub fn apply_delta(&mut self, delta: WorkspaceDelta) {
        if delta.seq > 0 && delta.seq < self.last_seq {
            return;
        }
        self.last_seq = self.last_seq.max(delta.seq);

        match delta.change {
            WorkspaceDeltaChange::ReviewUpserted(rev) => {
                let prev_id = self.selected_review_id();
                let rev = *rev;
                self.record_created_at(&rev);
                self.reviews.retain(|r| r.review.id != rev.review.id);
                if rev.review.status != ReviewStatus::Archived {
                    self.reviews.push(rev.clone());
                    self.reviews.sort_by(cmp_review_summary_desc);
                }
                if let Some(listed) = &mut self.listed_reviews {
                    listed.retain(|r| r.review.id != rev.review.id);
                    if self.status_filter.matches(&rev) {
                        listed.push(rev);
                        listed.sort_by(cmp_review_summary_desc);
                    }
                }
                self.restore_selection_by_id(prev_id.as_deref());
                return;
            }
            WorkspaceDeltaChange::ReviewRemovedId(id) => {
                self.remove_review(&id);
            }
            WorkspaceDeltaChange::ProjectsUpdated(projects) => {
                self.projects = projects;
            }
            WorkspaceDeltaChange::StatsUpdated(stats) => {
                self.stats = Some(stats);
            }
            WorkspaceDeltaChange::HealthUpdated(_) => {}
            WorkspaceDeltaChange::ActivityAppended(item) => {
                // Startup-seeded historical items carry seq == 0 and must not dedup each other.
                if item.seq > 0
                    && self
                        .recent_activity
                        .iter()
                        .any(|existing| existing.seq == item.seq)
                {
                    return;
                }
                self.recent_activity.insert(0, item);
                self.recent_activity.truncate(MAX_RECENT_ACTIVITY);
            }
        }
        self.clamp_selection();
    }

    /// Replaces explicit `ListReviews` results for `All`, `Archived`, or capped views.
    pub fn set_listed_reviews(&mut self, mut reviews: Vec<ReviewSummary>) {
        let prev_id = self.selected_review_id();
        for summary in &reviews {
            self.record_created_at(summary);
        }
        reviews.sort_by(cmp_review_summary_desc);
        self.listed_reviews = Some(reviews);
        self.restore_selection_by_id(prev_id.as_deref());
    }

    /// Removes a deleted review ID from both live and explicit listed collections.
    pub fn remove_review(&mut self, review_id: &str) {
        self.reviews.retain(|r| r.review.id != review_id);
        if let Some(listed) = &mut self.listed_reviews {
            listed.retain(|r| r.review.id != review_id);
        }
        self.clamp_selection();
    }

    fn filtered_reviews_iter(&self) -> impl Iterator<Item = &ReviewSummary> + '_ {
        let source = self.listed_reviews.as_deref().unwrap_or(&self.reviews);
        let query_lower = self.search_query.trim().to_ascii_lowercase();
        source
            .iter()
            .filter(|summary| self.status_filter.matches(summary))
            .filter(|summary| {
                self.selected_project
                    .as_deref()
                    .is_none_or(|project| summary.review.project == project)
            })
            .filter(move |summary| matches_search(summary, &query_lower))
    }

    /// Returns visible reviews matching the active tab, project, and search query.
    pub fn filtered_reviews(&self) -> Vec<&ReviewSummary> {
        self.filtered_reviews_iter().collect()
    }

    /// Returns the currently highlighted review row, if any.
    pub fn selected_review(&self) -> Option<&ReviewSummary> {
        self.filtered_reviews_iter().nth(self.selected_index)
    }

    /// Keeps `selected_index` within bounds of `filtered_reviews`.
    pub fn clamp_selection(&mut self) {
        let len = self.filtered_reviews_iter().count();
        if len == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= len {
            self.selected_index = len - 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krakozhia_protocol::review::{Review, RevisionStatus};

    fn ts(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).expect("ts")
    }

    fn make_summary(id: &str, project: &str, status: ReviewStatus, updated: i64) -> ReviewSummary {
        ReviewSummary {
            url: String::new(),
            review: Review {
                id: id.to_string(),
                project: project.to_string(),
                repo_full_name: String::new(),
                title: format!("Review {id}"),
                branch: format!("feat/{id}"),
                base_ref: String::new(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status,
                current_revision: 1,
                created_at: ts(updated),
                updated_at: ts(updated),
            },
            file_count: 0,
            added_lines: 0,
            deleted_lines: 0,
            latest_revision_status: RevisionStatus::Ready,
            audit_summary: None,
        }
    }

    #[test]
    fn status_filter_matches_all_seven_tabs() {
        let reviews = [
            make_summary("open", "p", ReviewStatus::Open, 1),
            make_summary("changes", "p", ReviewStatus::ChangesRequested, 2),
            make_summary("approved", "p", ReviewStatus::Approved, 3),
            make_summary("archived", "p", ReviewStatus::Archived, 4),
            make_summary("draft", "p", ReviewStatus::Draft, 5),
        ];

        let cases: [(InboxStatusFilter, &str, &[&str]); 7] = [
            (
                InboxStatusFilter::Active,
                "Active",
                &["open", "changes", "approved", "draft"],
            ),
            (InboxStatusFilter::Open, "Open", &["open"]),
            (InboxStatusFilter::Changes, "Changes", &["changes"]),
            (InboxStatusFilter::Approved, "Approved", &["approved"]),
            (InboxStatusFilter::Archived, "Archived", &["archived"]),
            (InboxStatusFilter::Draft, "Draft", &["draft"]),
            (
                InboxStatusFilter::All,
                "All",
                &["open", "changes", "approved", "archived", "draft"],
            ),
        ];

        for (filter, label, expected_ids) in cases {
            assert_eq!(filter.label(), label);
            let actual: Vec<&str> = reviews
                .iter()
                .filter(|r| filter.matches(r))
                .map(|r| r.review.id.as_str())
                .collect();
            assert_eq!(actual, expected_ids, "filter {filter:?}");
        }
        assert_eq!(InboxStatusFilter::Active.next(), InboxStatusFilter::Open);
        assert_eq!(InboxStatusFilter::All.next(), InboxStatusFilter::Active);
        assert_eq!(InboxStatusFilter::Active.prev(), InboxStatusFilter::All);
    }

    #[test]
    fn snapshot_evicts_archived_and_delta_ignores_stale_sequences() {
        let mut inbox = InboxState::default();
        inbox.apply_snapshot(WorkspaceSnapshot {
            seq: 10,
            reviews: vec![
                make_summary("r1", "krakozhia", ReviewStatus::Open, 100),
                make_summary("r_arch", "krakozhia", ReviewStatus::Archived, 200),
            ],
            recent_activity: vec![
                WorkspaceActivityItem {
                    seq: 0,
                    title: "Seed 1".to_string(),
                    ..Default::default()
                },
                WorkspaceActivityItem {
                    seq: 0,
                    title: "Seed 2".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        assert_eq!(inbox.reviews.len(), 1);
        assert_eq!(inbox.recent_activity.len(), 2);

        inbox.apply_delta(WorkspaceDelta {
            seq: 9,
            change: WorkspaceDeltaChange::ReviewRemovedId("r1".to_string()),
        });
        assert_eq!(inbox.reviews.len(), 1);

        inbox.apply_delta(WorkspaceDelta {
            seq: 10,
            change: WorkspaceDeltaChange::StatsUpdated(StoreStats {
                reviews: 4,
                ..Default::default()
            }),
        });
        assert_eq!(inbox.stats.as_ref().map(|s| s.reviews), Some(4));

        inbox.apply_delta(WorkspaceDelta {
            seq: 11,
            change: WorkspaceDeltaChange::ReviewUpserted(Box::new(make_summary(
                "r1",
                "krakozhia",
                ReviewStatus::Archived,
                300,
            ))),
        });
        assert!(inbox.reviews.is_empty());
    }

    #[test]
    fn filtered_reviews_handles_project_search_and_listed_override() {
        let mut inbox = InboxState::default();
        inbox.set_listed_reviews(vec![
            make_summary("r1", "alpha", ReviewStatus::Open, 10),
            make_summary("r2", "beta", ReviewStatus::Archived, 20),
        ]);
        inbox.set_status_filter(InboxStatusFilter::Archived);
        assert_eq!(inbox.filtered_reviews().len(), 0);

        inbox.set_listed_reviews(vec![
            make_summary("r1", "alpha", ReviewStatus::Open, 10),
            make_summary("r2", "beta", ReviewStatus::Archived, 20),
        ]);
        inbox.selected_project = Some("beta".to_string());
        inbox.search_query = "R2".to_string();
        let ids: Vec<&str> = inbox
            .filtered_reviews()
            .into_iter()
            .map(|r| r.review.id.as_str())
            .collect();
        assert_eq!(ids, vec!["r2"]);
    }

    #[test]
    fn review_upserted_syncs_listed_reviews_for_all_and_archived_tabs() {
        let mut all_inbox = InboxState::default();
        all_inbox.set_status_filter(InboxStatusFilter::All);
        all_inbox.set_listed_reviews(vec![make_summary(
            "r1",
            "krakozhia",
            ReviewStatus::Open,
            10,
        )]);
        all_inbox.apply_delta(WorkspaceDelta {
            seq: 1,
            change: WorkspaceDeltaChange::ReviewUpserted(Box::new(make_summary(
                "r1",
                "krakozhia",
                ReviewStatus::Archived,
                20,
            ))),
        });
        assert_eq!(
            all_inbox
                .filtered_reviews()
                .iter()
                .map(|r| (r.review.id.as_str(), r.review.status))
                .collect::<Vec<_>>(),
            vec![("r1", ReviewStatus::Archived)]
        );

        let mut archived_inbox = InboxState::default();
        archived_inbox.set_status_filter(InboxStatusFilter::Archived);
        archived_inbox.set_listed_reviews(vec![make_summary(
            "r2",
            "krakozhia",
            ReviewStatus::Archived,
            10,
        )]);
        archived_inbox.apply_delta(WorkspaceDelta {
            seq: 2,
            change: WorkspaceDeltaChange::ReviewUpserted(Box::new(make_summary(
                "r2",
                "krakozhia",
                ReviewStatus::Open,
                20,
            ))),
        });
        assert!(archived_inbox.filtered_reviews().is_empty());

        archived_inbox.apply_delta(WorkspaceDelta {
            seq: 3,
            change: WorkspaceDeltaChange::ReviewUpserted(Box::new(make_summary(
                "r3",
                "krakozhia",
                ReviewStatus::Archived,
                30,
            ))),
        });
        assert_eq!(
            archived_inbox
                .filtered_reviews()
                .iter()
                .map(|r| r.review.id.as_str())
                .collect::<Vec<_>>(),
            vec!["r3"]
        );
    }

    #[test]
    fn approval_update_keeps_selected_review_id_across_resort() {
        let mut inbox = InboxState {
            reviews: vec![
                make_summary("r1", "p", ReviewStatus::Open, 200),
                make_summary("r2", "p", ReviewStatus::Open, 100),
            ],
            selected_index: 0,
            ..Default::default()
        };
        inbox.apply_delta(WorkspaceDelta {
            seq: 1,
            change: WorkspaceDeltaChange::ReviewUpserted(Box::new(make_summary(
                "r1",
                "p",
                ReviewStatus::Approved,
                300,
            ))),
        });
        assert_eq!(
            inbox
                .filtered_reviews()
                .iter()
                .map(|r| r.review.id.as_str())
                .collect::<Vec<_>>(),
            vec!["r2", "r1"]
        );
        assert_eq!(inbox.selected_index, 1);
        assert_eq!(
            inbox.selected_review().map(|r| r.review.id.as_str()),
            Some("r1")
        );
    }

    #[test]
    fn remove_review_clamps_selected_index_after_deleting_last_row() {
        let mut inbox = InboxState {
            reviews: vec![
                make_summary("r1", "p", ReviewStatus::Open, 200),
                make_summary("r2", "p", ReviewStatus::Open, 100),
            ],
            selected_index: 1,
            ..Default::default()
        };
        inbox.remove_review("r2");
        assert_eq!(inbox.selected_index, 0);
        inbox.remove_review("r1");
        assert_eq!(inbox.selected_index, 0);
    }
}
