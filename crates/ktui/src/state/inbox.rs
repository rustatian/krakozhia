use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};
use krakozhia_protocol::review::{ReviewStatus, ReviewSummary};

use super::guards::is_review_closed;
use super::helpers::cmp_review_summary_desc;

const MAX_RECENT_ACTIVITY: usize = 64;

/// Project summary derived from Temporal review memos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxProjectSummary {
    pub project: String,
    pub open_reviews: usize,
}

/// Recent activity row derived from Temporal review memos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxActivityItem {
    pub action: String,
    pub detail: String,
    pub title: String,
    pub project: String,
}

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
    pub selected_project: Option<String>,
    pub search_query: String,
    pub selected_index: usize,
    pub activity_scroll: usize,
    pub reviews: Vec<ReviewSummary>,
    running_reviews: Vec<ReviewSummary>,
    completed_reviews: Vec<ReviewSummary>,
    pub projects: Vec<InboxProjectSummary>,
    pub recent_activity: Vec<InboxActivityItem>,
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
        self.projects = derive_projects(&merged);
        self.recent_activity = derive_recent_activity(&merged);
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

    /// Removes a deleted review ID and recomputes derived inbox summaries.
    pub fn remove_review(&mut self, review_id: &str) {
        self.running_reviews.retain(|r| r.review.id != review_id);
        self.completed_reviews.retain(|r| r.review.id != review_id);
        self.reviews.retain(|r| r.review.id != review_id);
        self.projects = derive_projects(&self.reviews);
        self.recent_activity = derive_recent_activity(&self.reviews);
        self.clamp_selection();
    }

    fn filtered_reviews_iter(&self) -> impl Iterator<Item = &ReviewSummary> + '_ {
        let query_lower = self.search_query.trim().to_ascii_lowercase();
        self.reviews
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

fn derive_projects(reviews: &[ReviewSummary]) -> Vec<InboxProjectSummary> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for summary in reviews {
        let entry = counts.entry(summary.review.project.clone()).or_insert(0);
        if !is_review_closed(summary.review.status) {
            *entry += 1;
        }
    }
    counts
        .into_iter()
        .map(|(project, open_reviews)| InboxProjectSummary {
            project,
            open_reviews,
        })
        .collect()
}

fn derive_recent_activity(reviews: &[ReviewSummary]) -> Vec<InboxActivityItem> {
    let mut ordered: Vec<&ReviewSummary> = reviews.iter().collect();
    ordered.sort_by_key(|a| std::cmp::Reverse(a.review.updated_at));
    ordered
        .into_iter()
        .take(MAX_RECENT_ACTIVITY)
        .map(|summary| {
            let (action, detail) = match summary.audit_summary.as_ref() {
                Some(audit) => (
                    audit.status.as_str().to_string(),
                    format!("rev {} - {} findings", audit.revision, audit.total_findings),
                ),
                None => (
                    summary.review.status.as_str().to_string(),
                    format!("rev {}", summary.review.current_revision),
                ),
            };
            InboxActivityItem {
                action,
                detail,
                title: summary.review.title.clone(),
                project: summary.review.project.clone(),
            }
        })
        .collect()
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
    fn apply_running_and_completed_reviews_derive_projects_activity_and_detect_new_reviews() {
        let mut inbox = InboxState::default();
        inbox.apply_completed_reviews(vec![make_summary(
            "r_arch",
            "krakozhia",
            ReviewStatus::Archived,
            200,
        )]);
        let initial = inbox.apply_running_reviews(vec![make_summary(
            "r1",
            "krakozhia",
            ReviewStatus::Open,
            100,
        )]);
        assert!(initial.new_reviews.is_empty());
        assert!(inbox.has_snapshot);
        assert_eq!(inbox.reviews.len(), 2);
        assert_eq!(inbox.projects.len(), 1);
        assert_eq!(inbox.projects[0].open_reviews, 1);
        assert_eq!(inbox.recent_activity.len(), 2);

        let update = inbox.apply_running_reviews(vec![
            make_summary("r1", "krakozhia", ReviewStatus::Open, 100),
            make_summary("r_new", "rapira", ReviewStatus::Open, 300),
        ]);
        assert_eq!(update.new_reviews.len(), 1);
        assert_eq!(update.new_reviews[0].id, "r_new");
        assert_eq!(inbox.projects.len(), 2);
    }

    #[test]
    fn filtered_reviews_handles_project_search_and_remove_clamps() {
        let mut inbox = InboxState::default();
        inbox.apply_completed_reviews(vec![make_summary("r2", "beta", ReviewStatus::Archived, 20)]);
        inbox.apply_running_reviews(vec![make_summary("r1", "alpha", ReviewStatus::Open, 10)]);
        inbox.set_status_filter(InboxStatusFilter::Archived);
        inbox.selected_project = Some("beta".to_string());
        inbox.search_query = "R2".to_string();
        let ids: Vec<&str> = inbox
            .filtered_reviews()
            .into_iter()
            .map(|r| r.review.id.as_str())
            .collect();
        assert_eq!(ids, vec!["r2"]);

        inbox.remove_review("r2");
        assert_eq!(inbox.selected_index, 0);
        assert_eq!(inbox.reviews.len(), 1);
    }

    #[test]
    fn running_and_completed_slices_merge_without_evicting_open_reviews_or_false_notices() {
        let mut inbox = InboxState::default();
        // Completed fetch arriving before the first running poll must not arm new-review notices.
        inbox.apply_completed_reviews(vec![
            make_summary("r_done_1", "krakozhia", ReviewStatus::Approved, 500),
            make_summary("r_done_2", "krakozhia", ReviewStatus::Archived, 400),
        ]);
        assert!(!inbox.has_snapshot);

        let first = inbox.apply_running_reviews(vec![make_summary(
            "r_open_old",
            "krakozhia",
            ReviewStatus::Open,
            10,
        )]);
        assert!(first.new_reviews.is_empty());
        assert!(!first.running_closed);
        assert!(inbox.has_snapshot);
        assert_eq!(inbox.reviews.len(), 3);
        assert!(inbox.reviews.iter().any(|r| r.review.id == "r_open_old"));

        // While r_open_old (ts 10) stays in running_reviews, an older completed row (ts 5) must not overwrite it.
        inbox.apply_completed_reviews(vec![
            make_summary("r_open_old", "krakozhia", ReviewStatus::Approved, 5),
            make_summary("r_done_1", "krakozhia", ReviewStatus::Approved, 500),
        ]);
        assert_eq!(
            inbox
                .reviews
                .iter()
                .find(|r| r.review.id == "r_open_old")
                .map(|r| r.review.status),
            Some(ReviewStatus::Open)
        );

        // While r_open_old (ts 10) is still in running_reviews, a newer completed row (ts 600) wins deduplication.
        inbox.apply_completed_reviews(vec![
            make_summary("r_open_old", "krakozhia", ReviewStatus::Approved, 600),
            make_summary("r_done_1", "krakozhia", ReviewStatus::Approved, 500),
        ]);
        assert_eq!(
            inbox
                .reviews
                .iter()
                .find(|r| r.review.id == "r_open_old")
                .map(|r| r.review.status),
            Some(ReviewStatus::Approved)
        );

        // Once the running slice drops r_open_old, running_closed fires and the completed entry remains Approved.
        let closed = inbox.apply_running_reviews(Vec::new());
        assert!(closed.running_closed);
        assert_eq!(
            inbox
                .reviews
                .iter()
                .find(|r| r.review.id == "r_open_old")
                .map(|r| r.review.status),
            Some(ReviewStatus::Approved)
        );
    }
}
