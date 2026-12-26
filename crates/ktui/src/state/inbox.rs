use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
use krakozhia_protocol::review::{ReviewStatus, ReviewSummary};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReviewNotice {
    pub id: String,
    pub project: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunningPollUpdate {
    pub new_reviews: Vec<NewReviewNotice>,
    pub running_closed: bool,
}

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
    pub(crate) const ALL: [Self; 6] = [
        Self::Active,
        Self::Open,
        Self::Changes,
        Self::Approved,
        Self::Archived,
        Self::All,
    ];

    pub(crate) const fn label(self) -> &'static str {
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

    fn matches(self, summary: &ReviewSummary) -> bool {
        match self {
            Self::Active => summary.review.status != ReviewStatus::Archived,
            Self::Open => summary.review.status == ReviewStatus::Open,
            Self::Changes => summary.review.status == ReviewStatus::ChangesRequested,
            Self::Approved => summary.review.status == ReviewStatus::Approved,
            Self::Archived => summary.review.status == ReviewStatus::Archived,
            Self::All => true,
        }
    }

    pub const fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub const fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    pub const fn includes_completed(self) -> bool {
        matches!(
            self,
            Self::Active | Self::Approved | Self::Archived | Self::All
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxState {
    pub status_filter: InboxStatusFilter,
    pub search_query: String,
    pub selected_index: usize,
    pub reviews: Vec<ReviewSummary>,
    running_reviews: Vec<ReviewSummary>,
    completed_reviews: Vec<ReviewSummary>,
    pub has_snapshot: bool,
    max_seen_created_at: Option<DateTime<Utc>>,
    pub loading: bool,
}

const fn review_status_sort_rank(status: ReviewStatus) -> u8 {
    match status {
        ReviewStatus::Open | ReviewStatus::ChangesRequested => 0,
        ReviewStatus::Approved => 1,
        ReviewStatus::Archived => 2,
    }
}

fn cmp_review_summary_desc(a: &ReviewSummary, b: &ReviewSummary) -> Ordering {
    review_status_sort_rank(a.review.status)
        .cmp(&review_status_sort_rank(b.review.status))
        .then_with(|| Reverse(a.review.updated_at).cmp(&Reverse(b.review.updated_at)))
        .then_with(|| a.review.id.cmp(&b.review.id))
}

fn is_positive_timestamp(ts: DateTime<Utc>) -> bool {
    ts.timestamp() > 0 || (ts.timestamp() == 0 && ts.timestamp_subsec_nanos() > 0)
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn matches_search(summary: &ReviewSummary, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let review = &summary.review;
    [
        review.id.as_str(),
        review.title.as_str(),
        review.branch.as_str(),
        review.repo_full_name.as_str(),
        review.project.as_str(),
    ]
    .into_iter()
    .any(|field| contains_ascii_case_insensitive(field, query))
}

impl InboxState {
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

    pub fn select_review_by_id(&mut self, review_id: &str) -> bool {
        let Some(pos) = self
            .filtered_reviews_iter()
            .position(|summary| summary.review.id == review_id)
        else {
            return false;
        };
        self.selected_index = pos;
        true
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

    pub(super) fn apply_running_reviews(
        &mut self,
        reviews: Vec<ReviewSummary>,
    ) -> RunningPollUpdate {
        let prev_id = self.selected_review_id();
        let had_snapshot = self.has_snapshot;
        let prev_max_created = self.max_seen_created_at;
        let seen_ids: HashSet<&str> = if had_snapshot {
            self.reviews.iter().map(|r| r.review.id.as_str()).collect()
        } else {
            HashSet::new()
        };
        let running_closed = had_snapshot && !self.running_reviews.is_empty() && {
            let next_running_ids: HashSet<&str> =
                reviews.iter().map(|r| r.review.id.as_str()).collect();
            self.running_reviews
                .iter()
                .any(|r| !next_running_ids.contains(r.review.id.as_str()))
        };

        let mut new_reviews = Vec::new();
        for summary in &reviews {
            let review = &summary.review;
            let positive_ts = is_positive_timestamp(review.created_at);
            if had_snapshot
                && positive_ts
                && review.status != ReviewStatus::Archived
                && !review.id.is_empty()
                && !seen_ids.contains(review.id.as_str())
                && prev_max_created.is_none_or(|max| review.created_at > max)
            {
                new_reviews.push(NewReviewNotice {
                    id: review.id.clone(),
                    project: review.project.clone(),
                    title: review.title.clone(),
                });
            }
            if positive_ts {
                self.max_seen_created_at = Some(
                    self.max_seen_created_at
                        .map_or(review.created_at, |prev| prev.max(review.created_at)),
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

    pub(super) fn apply_completed_reviews(&mut self, reviews: Vec<ReviewSummary>) {
        let prev_id = self.selected_review_id();
        self.completed_reviews = reviews;
        self.rebuild_merged_reviews(prev_id.as_deref());
    }

    pub(super) fn remove_review(&mut self, review_id: &str) {
        self.running_reviews.retain(|r| r.review.id != review_id);
        self.completed_reviews.retain(|r| r.review.id != review_id);
        self.reviews.retain(|r| r.review.id != review_id);
        self.clamp_selection();
    }

    fn filtered_reviews_iter(&self) -> impl Iterator<Item = &ReviewSummary> + '_ {
        let query = self.search_query.trim();
        self.reviews
            .iter()
            .filter(|summary| self.status_filter.matches(summary))
            .filter(move |summary| matches_search(summary, query))
    }

    pub(crate) fn filtered_reviews(&self) -> Vec<&ReviewSummary> {
        self.filtered_reviews_iter().collect()
    }

    pub fn filtered_review_count(&self) -> usize {
        self.filtered_reviews_iter().count()
    }

    pub fn selected_review(&self) -> Option<&ReviewSummary> {
        self.filtered_reviews_iter().nth(self.selected_index)
    }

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

    #[test]
    fn cmp_review_summary_desc_orders_tiers_and_timestamps() {
        let mut rows = [
            make_summary("arch", "p", ReviewStatus::Archived, 900),
            make_summary("appr", "p", ReviewStatus::Approved, 800),
            make_summary("open_old", "p", ReviewStatus::Open, 100),
            make_summary("open_b", "p", ReviewStatus::Open, 200),
            make_summary("open_a", "p", ReviewStatus::Open, 200),
        ];
        rows.sort_by(cmp_review_summary_desc);
        let ids: Vec<&str> = rows.iter().map(|r| r.review.id.as_str()).collect();
        assert_eq!(ids, vec!["open_a", "open_b", "open_old", "appr", "arch"]);
    }
}
