use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
use krakozhia_protocol::review::{ReviewStatus, ReviewSummary};

use super::helpers::cmp_review_summary_desc;

/// Newly discovered non-archived review reported after the first inbox poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReviewNotice {
    pub id: String,
    pub project: String,
    pub title: String,
}

/// Outcome of applying a running-only inbox poll.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunningPollUpdate {
    /// Newly discovered non-archived open reviews.
    pub new_reviews: Vec<NewReviewNotice>,
    /// True when at least one previously running review left the running set.
    pub running_closed: bool,
}

/// Status filter tabs displayed in the Reviews inbox.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InboxStatusFilter {
    #[default]
    Active,
    Open,
    Changes,
    Approved,
    Archived,
    All,
}

impl InboxStatusFilter {
    pub const ALL: [Self; 6] = [
        Self::Active,
        Self::Open,
        Self::Changes,
        Self::Approved,
        Self::Archived,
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
            Self::All => 5,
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
            Self::All => true,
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

    /// Returns true when this tab can display completed (`Approved` or `Archived`) reviews.
    pub const fn includes_completed(self) -> bool {
        matches!(
            self,
            Self::Active | Self::Approved | Self::Archived | Self::All
        )
    }
}

/// State owned by the Reviews inbox screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxState {
    pub status_filter: InboxStatusFilter,
    pub search_query: String,
    pub selected_index: usize,
    pub reviews: Vec<ReviewSummary>,
    running_reviews: Vec<ReviewSummary>,
    completed_reviews: Vec<ReviewSummary>,
    pub has_snapshot: bool,
    pub max_seen_created_at: Option<DateTime<Utc>>,
    pub loading: bool,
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
    /// Changes the active status tab and clamps selection.
    pub fn set_status_filter(&mut self, filter: InboxStatusFilter) {
        self.status_filter = filter;
        self.clamp_selection();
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

    fn rebuild_merged_reviews(&mut self, prev_id: Option<&str>) {
        let mut by_id: BTreeMap<String, ReviewSummary> = BTreeMap::new();
        for summary in &self.running_reviews {
            by_id.insert(summary.review.id.clone(), summary.clone());
        }
        for summary in &self.completed_reviews {
            match by_id.get(&summary.review.id) {
                Some(existing) if existing.review.updated_at > summary.review.updated_at => {}
                _ => {
                    by_id.insert(summary.review.id.clone(), summary.clone());
                }
            }
        }
        let mut merged: Vec<ReviewSummary> = by_id.into_values().collect();
        merged.sort_by(cmp_review_summary_desc);
        self.reviews = merged;
        self.restore_selection_by_id(prev_id);
    }

    /// Replaces the running review set from a `RunningOnly` Temporal poll.
    pub fn apply_running_reviews(&mut self, reviews: Vec<ReviewSummary>) -> RunningPollUpdate {
        let prev_id = self.selected_review_id();
        let had_snapshot = self.has_snapshot;
        let prev_max_created = self.max_seen_created_at;
        let seen_ids: HashSet<&str> = self.reviews.iter().map(|r| r.review.id.as_str()).collect();
        let next_running_ids: HashSet<&str> =
            reviews.iter().map(|r| r.review.id.as_str()).collect();
        let running_closed = had_snapshot
            && self
                .running_reviews
                .iter()
                .any(|r| !next_running_ids.contains(r.review.id.as_str()));

        let mut new_reviews = Vec::new();
        for summary in &reviews {
            let review = &summary.review;
            if had_snapshot
                && review.status != ReviewStatus::Archived
                && !review.id.is_empty()
                && !seen_ids.contains(review.id.as_str())
                && is_positive_timestamp(review.created_at)
                && prev_max_created.is_none_or(|max| review.created_at > max)
            {
                new_reviews.push(NewReviewNotice {
                    id: review.id.clone(),
                    project: review.project.clone(),
                    title: review.title.clone(),
                });
            }
        }
        for summary in &reviews {
            if is_positive_timestamp(summary.review.created_at) {
                self.max_seen_created_at = Some(
                    self.max_seen_created_at
                        .map_or(summary.review.created_at, |prev| {
                            prev.max(summary.review.created_at)
                        }),
                );
            }
        }

        self.running_reviews = reviews;
        self.has_snapshot = true;
        self.loading = false;
        self.rebuild_merged_reviews(prev_id.as_deref());
        RunningPollUpdate {
            new_reviews,
            running_closed,
        }
    }

    /// Replaces the completed review set from a `CompletedOnly` Temporal fetch without emitting new-review notices.
    pub fn apply_completed_reviews(&mut self, reviews: Vec<ReviewSummary>) {
        let prev_id = self.selected_review_id();
        self.completed_reviews = reviews;
        self.rebuild_merged_reviews(prev_id.as_deref());
    }

    /// Removes a deleted review ID and clamps selection.
    pub fn remove_review(&mut self, review_id: &str) {
        self.running_reviews.retain(|r| r.review.id != review_id);
        self.completed_reviews.retain(|r| r.review.id != review_id);
        self.reviews.retain(|r| r.review.id != review_id);
        self.clamp_selection();
    }

    fn filtered_reviews_iter(&self) -> impl Iterator<Item = &ReviewSummary> + '_ {
        let query_lower = self.search_query.trim().to_ascii_lowercase();
        self.reviews
            .iter()
            .filter(|summary| self.status_filter.matches(summary))
            .filter(move |summary| matches_search(summary, &query_lower))
    }

    /// Returns visible reviews matching the active tab and search query.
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
    use krakozhia_protocol::review::Review;

    fn ts(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).expect("ts")
    }

    fn make_summary(id: &str, project: &str, status: ReviewStatus, updated: i64) -> ReviewSummary {
        ReviewSummary {
            review: Review {
                id: id.to_string(),
                project: project.to_string(),
                title: format!("Review {id}"),
                branch: format!("feat/{id}"),
                status,
                current_revision: 1,
                created_at: ts(updated),
                updated_at: ts(updated),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn status_filter_matches_six_tabs() {
        let reviews = [
            make_summary("open", "p", ReviewStatus::Open, 1),
            make_summary("changes", "p", ReviewStatus::ChangesRequested, 2),
            make_summary("approved", "p", ReviewStatus::Approved, 3),
            make_summary("archived", "p", ReviewStatus::Archived, 4),
        ];
        let cases: [(InboxStatusFilter, &[&str]); 6] = [
            (InboxStatusFilter::Active, &["open", "changes", "approved"]),
            (InboxStatusFilter::Open, &["open"]),
            (InboxStatusFilter::Changes, &["changes"]),
            (InboxStatusFilter::Approved, &["approved"]),
            (InboxStatusFilter::Archived, &["archived"]),
            (
                InboxStatusFilter::All,
                &["open", "changes", "approved", "archived"],
            ),
        ];
        for (filter, expected) in cases {
            let actual: Vec<&str> = reviews
                .iter()
                .filter(|r| filter.matches(r))
                .map(|r| r.review.id.as_str())
                .collect();
            assert_eq!(actual, expected, "{filter:?}");
        }
        assert_eq!(InboxStatusFilter::All.next(), InboxStatusFilter::Active);
        assert_eq!(InboxStatusFilter::Active.prev(), InboxStatusFilter::All);
    }

    #[test]
    fn running_and_completed_merge_detects_new_and_closed_reviews() {
        let mut inbox = InboxState::default();
        inbox.apply_completed_reviews(vec![make_summary(
            "r_done",
            "krakozhia",
            ReviewStatus::Approved,
            500,
        )]);
        assert!(!inbox.has_snapshot);

        let first = inbox.apply_running_reviews(vec![make_summary(
            "r_open",
            "krakozhia",
            ReviewStatus::Open,
            100,
        )]);
        assert!(first.new_reviews.is_empty());
        assert!(!first.running_closed);
        assert_eq!(inbox.reviews.len(), 2);

        let added = inbox.apply_running_reviews(vec![
            make_summary("r_open", "krakozhia", ReviewStatus::Open, 100),
            make_summary("r_new", "rapira", ReviewStatus::Open, 600),
        ]);
        assert_eq!(added.new_reviews.len(), 1);
        assert_eq!(added.new_reviews[0].id, "r_new");

        // Newer completed row beats older running row; older completed row does not.
        inbox.apply_completed_reviews(vec![make_summary(
            "r_open",
            "krakozhia",
            ReviewStatus::Approved,
            50,
        )]);
        assert_eq!(
            inbox
                .reviews
                .iter()
                .find(|r| r.review.id == "r_open")
                .map(|r| r.review.status),
            Some(ReviewStatus::Open)
        );
        inbox.apply_completed_reviews(vec![make_summary(
            "r_open",
            "krakozhia",
            ReviewStatus::Approved,
            700,
        )]);
        assert_eq!(
            inbox
                .reviews
                .iter()
                .find(|r| r.review.id == "r_open")
                .map(|r| r.review.status),
            Some(ReviewStatus::Approved)
        );

        let closed = inbox.apply_running_reviews(Vec::new());
        assert!(closed.running_closed);
    }
}
