use std::cmp::{Ordering, Reverse};

use crate::api::types::{proto_enum, ts_seconds};
use crate::api::{ListReviewsFilter, ReviewSummary, StoreSummary};
use crate::pb::{self, workspace_delta::Change as DeltaChange};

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
            Self::Active => summary.review.status != pb::ReviewStatus::Archived,
            Self::Open => summary.review.status == pb::ReviewStatus::Open,
            Self::Changes => summary.review.status == pb::ReviewStatus::ChangesRequested,
            Self::Approved => summary.review.status == pb::ReviewStatus::Approved,
            Self::Archived => summary.review.status == pb::ReviewStatus::Archived,
            Self::Draft => summary.review.status == pb::ReviewStatus::Draft,
            Self::All => true,
        }
    }

    /// Converts this filter tab into a `ListReviews` RPC filter.
    pub fn to_list_filter(self, project: &str, limit: i32) -> ListReviewsFilter {
        let status = match self {
            Self::Active | Self::All => pb::ReviewStatus::Unspecified,
            Self::Open => pb::ReviewStatus::Open,
            Self::Changes => pb::ReviewStatus::ChangesRequested,
            Self::Approved => pb::ReviewStatus::Approved,
            Self::Archived => pb::ReviewStatus::Archived,
            Self::Draft => pb::ReviewStatus::Draft,
        };
        ListReviewsFilter {
            project: project.to_string(),
            status,
            all_statuses: self == Self::All,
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

/// Per-project rollup delivered by `WatchWorkspace`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectEntry {
    pub project: String,
    pub open_reviews: i64,
    pub last_updated_at: Option<i64>,
}

impl From<pb::WorkspaceProjectSummary> for ProjectEntry {
    fn from(p: pb::WorkspaceProjectSummary) -> Self {
        Self {
            project: p.project,
            open_reviews: p.open_reviews,
            last_updated_at: ts_seconds(p.last_updated_at),
        }
    }
}

/// Timeline event delivered by `WatchWorkspace`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityEntry {
    pub seq: u64,
    pub kind: pb::WorkspaceActivityKind,
    pub action: String,
    pub project: String,
    pub target_id: String,
    pub title: String,
    pub detail: String,
    pub occurred_at: Option<i64>,
}

impl From<pb::WorkspaceActivityItem> for ActivityEntry {
    fn from(item: pb::WorkspaceActivityItem) -> Self {
        Self {
            seq: item.seq,
            kind: proto_enum(item.kind),
            action: item.action,
            project: item.project,
            target_id: item.target_id,
            title: item.title,
            detail: item.detail,
            occurred_at: ts_seconds(item.occurred_at),
        }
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
    pub projects: Vec<ProjectEntry>,
    pub recent_activity: Vec<ActivityEntry>,
    pub stats: Option<StoreSummary>,
    pub has_snapshot: bool,
    pub reviews_snapshot_capped: bool,
    pub max_seen_created_at: Option<TimestampKey>,
    pub last_seq: u64,
    pub loading: bool,
    pub error: Option<String>,
}

/// Comparable timestamp pair `(seconds, nanos)` for review ordering and watermarks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TimestampKey {
    pub seconds: i64,
    pub nanos: i32,
}

impl TimestampKey {
    /// Builds a positive timestamp key, rejecting missing, zero, or negative values.
    pub const fn from_parts(seconds: i64, nanos: i32) -> Option<Self> {
        if nanos >= 0 && (seconds > 0 || (seconds == 0 && nanos > 0)) {
            Some(Self { seconds, nanos })
        } else {
            None
        }
    }

    /// Converts an optional protobuf timestamp into a positive `TimestampKey`.
    pub fn from_proto(ts: Option<&prost_types::Timestamp>) -> Option<Self> {
        ts.and_then(|t| Self::from_parts(t.seconds, t.nanos))
    }

    fn from_created_at(summary: &ReviewSummary) -> Option<Self> {
        summary
            .review
            .created_at
            .and_then(|seconds| Self::from_parts(seconds, summary.review.created_at_nanos))
    }

    fn from_summary(summary: &ReviewSummary) -> Self {
        match summary.review.updated_at {
            Some(seconds) => Self {
                seconds,
                nanos: summary.review.updated_at_nanos,
            },
            None => Self {
                seconds: i64::MIN,
                nanos: 0,
            },
        }
    }
}

/// Orders reviews by `updated_at DESC, updated_at_nanos DESC, id ASC`.
pub fn cmp_review_summary_desc(a: &ReviewSummary, b: &ReviewSummary) -> Ordering {
    Reverse(TimestampKey::from_summary(a))
        .cmp(&Reverse(TimestampKey::from_summary(b)))
        .then_with(|| a.review.id.cmp(&b.review.id))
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
        if let Some(created) = TimestampKey::from_created_at(summary) {
            self.max_seen_created_at = Some(
                self.max_seen_created_at
                    .map_or(created, |prev| prev.max(created)),
            );
        }
    }

    /// Replaces workspace reviews and metadata from a `WorkspaceSnapshot`.
    pub fn apply_snapshot(&mut self, snap: pb::WorkspaceSnapshot) {
        self.has_snapshot = true;
        self.reviews_snapshot_capped = snap.reviews.len() >= DEFAULT_WATCH_LIMIT;
        self.last_seq = snap.seq;
        self.stats = snap.stats.map(Into::into);
        let mapped: Vec<ReviewSummary> =
            snap.reviews.into_iter().map(ReviewSummary::from).collect();
        for summary in &mapped {
            self.record_created_at(summary);
        }
        self.reviews = mapped
            .into_iter()
            .filter(|summary| summary.review.status != pb::ReviewStatus::Archived)
            .collect();
        self.reviews.sort_by(cmp_review_summary_desc);
        self.projects = snap.projects.into_iter().map(Into::into).collect();
        self.recent_activity = snap
            .recent_activity
            .into_iter()
            .map(Into::into)
            .take(MAX_RECENT_ACTIVITY)
            .collect();
        self.clamp_selection();
    }

    /// Applies one incremental `WorkspaceDelta`, ignoring strictly older sequences.
    pub fn apply_delta(&mut self, delta: pb::WorkspaceDelta) {
        if delta.seq > 0 && delta.seq < self.last_seq {
            return;
        }
        self.last_seq = self.last_seq.max(delta.seq);

        let Some(change) = delta.change else {
            return;
        };
        match change {
            DeltaChange::ReviewUpserted(pb_rev) => {
                let rev = ReviewSummary::from(pb_rev);
                self.record_created_at(&rev);
                self.reviews.retain(|r| r.review.id != rev.review.id);
                if rev.review.status != pb::ReviewStatus::Archived {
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
            }
            DeltaChange::ReviewRemovedId(id) => {
                self.remove_review(&id);
            }
            DeltaChange::ProjectsUpdated(updated) => {
                self.projects = updated.projects.into_iter().map(Into::into).collect();
            }
            DeltaChange::StatsUpdated(stats) => {
                self.stats = Some(stats.into());
            }
            DeltaChange::HealthUpdated(_) => {}
            DeltaChange::ActivityAppended(item) => {
                // Startup-seeded historical items carry seq == 0 and must not dedup each other.
                if item.seq > 0
                    && self
                        .recent_activity
                        .iter()
                        .any(|existing| existing.seq == item.seq)
                {
                    return;
                }
                self.recent_activity.insert(0, item.into());
                self.recent_activity.truncate(MAX_RECENT_ACTIVITY);
            }
        }
        self.clamp_selection();
    }

    /// Replaces explicit `ListReviews` results for `All`, `Archived`, or capped views.
    pub fn set_listed_reviews(&mut self, mut reviews: Vec<ReviewSummary>) {
        for summary in &reviews {
            self.record_created_at(summary);
        }
        reviews.sort_by(cmp_review_summary_desc);
        self.listed_reviews = Some(reviews);
        self.clamp_selection();
    }

    /// Removes a deleted review ID from both live and explicit listed collections.
    pub fn remove_review(&mut self, review_id: &str) {
        self.reviews.retain(|r| r.review.id != review_id);
        if let Some(listed) = &mut self.listed_reviews {
            listed.retain(|r| r.review.id != review_id);
        }
        self.clamp_selection();
    }

    /// Returns visible reviews matching the active tab, project, and search query.
    pub fn filtered_reviews(&self) -> Vec<&ReviewSummary> {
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
            .filter(|summary| matches_search(summary, &query_lower))
            .collect()
    }

    /// Returns the currently highlighted review row, if any.
    pub fn selected_review(&self) -> Option<&ReviewSummary> {
        self.filtered_reviews().get(self.selected_index).copied()
    }

    /// Keeps `selected_index` within bounds of `filtered_reviews`.
    pub fn clamp_selection(&mut self) {
        let len = self.filtered_reviews().len();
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
    use crate::api::ReviewInfo;
    use crate::pb::workspace_delta::Change as DeltaChange;

    fn make_summary(
        id: &str,
        project: &str,
        status: pb::ReviewStatus,
        updated: i64,
    ) -> ReviewSummary {
        ReviewSummary {
            review: ReviewInfo {
                id: id.to_string(),
                project: project.to_string(),
                title: format!("Review {id}"),
                branch: format!("feat/{id}"),
                status,
                current_revision: 1,
                updated_at: Some(updated),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn make_pb_summary(id: &str, status: pb::ReviewStatus, updated: i64) -> pb::ReviewSummary {
        pb::ReviewSummary {
            review: Some(pb::Review {
                id: id.to_string(),
                project: "krakozhia".to_string(),
                title: format!("Review {id}"),
                status: status as i32,
                current_revision: 1,
                updated_at: Some(prost_types::Timestamp {
                    seconds: updated,
                    nanos: 0,
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn status_filter_matches_all_seven_tabs() {
        let reviews = [
            make_summary("open", "p", pb::ReviewStatus::Open, 1),
            make_summary("changes", "p", pb::ReviewStatus::ChangesRequested, 2),
            make_summary("approved", "p", pb::ReviewStatus::Approved, 3),
            make_summary("archived", "p", pb::ReviewStatus::Archived, 4),
            make_summary("draft", "p", pb::ReviewStatus::Draft, 5),
        ];

        struct Case {
            filter: InboxStatusFilter,
            label: &'static str,
            expected_ids: &'static [&'static str],
        }
        let cases = [
            Case {
                filter: InboxStatusFilter::Active,
                label: "Active",
                expected_ids: &["open", "changes", "approved", "draft"],
            },
            Case {
                filter: InboxStatusFilter::Open,
                label: "Open",
                expected_ids: &["open"],
            },
            Case {
                filter: InboxStatusFilter::Changes,
                label: "Changes",
                expected_ids: &["changes"],
            },
            Case {
                filter: InboxStatusFilter::Approved,
                label: "Approved",
                expected_ids: &["approved"],
            },
            Case {
                filter: InboxStatusFilter::Archived,
                label: "Archived",
                expected_ids: &["archived"],
            },
            Case {
                filter: InboxStatusFilter::Draft,
                label: "Draft",
                expected_ids: &["draft"],
            },
            Case {
                filter: InboxStatusFilter::All,
                label: "All",
                expected_ids: &["open", "changes", "approved", "archived", "draft"],
            },
        ];

        for case in cases {
            assert_eq!(case.filter.label(), case.label);
            let actual: Vec<&str> = reviews
                .iter()
                .filter(|r| case.filter.matches(r))
                .map(|r| r.review.id.as_str())
                .collect();
            assert_eq!(actual, case.expected_ids, "filter {:?}", case.filter);
        }
        assert_eq!(InboxStatusFilter::Active.next(), InboxStatusFilter::Open);
        assert_eq!(InboxStatusFilter::All.next(), InboxStatusFilter::Active);
        assert_eq!(InboxStatusFilter::Active.prev(), InboxStatusFilter::All);
    }

    #[test]
    fn snapshot_evicts_archived_and_delta_ignores_stale_sequences() {
        let mut inbox = InboxState::default();
        inbox.apply_snapshot(pb::WorkspaceSnapshot {
            seq: 10,
            reviews: vec![
                make_pb_summary("r1", pb::ReviewStatus::Open, 100),
                make_pb_summary("r_arch", pb::ReviewStatus::Archived, 200),
            ],
            recent_activity: vec![
                pb::WorkspaceActivityItem {
                    seq: 0,
                    title: "Seed 1".to_string(),
                    ..Default::default()
                },
                pb::WorkspaceActivityItem {
                    seq: 0,
                    title: "Seed 2".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        assert_eq!(inbox.reviews.len(), 1);
        assert_eq!(inbox.recent_activity.len(), 2);

        // Strictly older delta is ignored.
        inbox.apply_delta(pb::WorkspaceDelta {
            seq: 9,
            change: Some(DeltaChange::ReviewRemovedId("r1".to_string())),
        });
        assert_eq!(inbox.reviews.len(), 1);

        // Equal-sequence delta applies.
        inbox.apply_delta(pb::WorkspaceDelta {
            seq: 10,
            change: Some(DeltaChange::StatsUpdated(pb::StoreStats { reviews: 4 })),
        });
        assert_eq!(inbox.stats.as_ref().map(|s| s.reviews), Some(4));

        // Archived upsert evicts review from live list.
        inbox.apply_delta(pb::WorkspaceDelta {
            seq: 11,
            change: Some(DeltaChange::ReviewUpserted(make_pb_summary(
                "r1",
                pb::ReviewStatus::Archived,
                300,
            ))),
        });
        assert!(inbox.reviews.is_empty());
    }

    #[test]
    fn filtered_reviews_handles_project_search_and_listed_override() {
        let mut inbox = InboxState::default();
        inbox.set_listed_reviews(vec![
            make_summary("r1", "alpha", pb::ReviewStatus::Open, 10),
            make_summary("r2", "beta", pb::ReviewStatus::Archived, 20),
        ]);
        inbox.set_status_filter(InboxStatusFilter::Archived);
        assert_eq!(inbox.filtered_reviews().len(), 0);

        inbox.set_listed_reviews(vec![
            make_summary("r1", "alpha", pb::ReviewStatus::Open, 10),
            make_summary("r2", "beta", pb::ReviewStatus::Archived, 20),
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
            pb::ReviewStatus::Open,
            10,
        )]);
        all_inbox.apply_delta(pb::WorkspaceDelta {
            seq: 1,
            change: Some(DeltaChange::ReviewUpserted(make_pb_summary(
                "r1",
                pb::ReviewStatus::Archived,
                20,
            ))),
        });
        assert_eq!(
            all_inbox
                .filtered_reviews()
                .iter()
                .map(|r| (r.review.id.as_str(), r.review.status))
                .collect::<Vec<_>>(),
            vec![("r1", pb::ReviewStatus::Archived)]
        );

        let mut archived_inbox = InboxState::default();
        archived_inbox.set_status_filter(InboxStatusFilter::Archived);
        archived_inbox.set_listed_reviews(vec![make_summary(
            "r2",
            "krakozhia",
            pb::ReviewStatus::Archived,
            10,
        )]);
        // Reopening evicts from Archived tab.
        archived_inbox.apply_delta(pb::WorkspaceDelta {
            seq: 2,
            change: Some(DeltaChange::ReviewUpserted(make_pb_summary(
                "r2",
                pb::ReviewStatus::Open,
                20,
            ))),
        });
        assert!(archived_inbox.filtered_reviews().is_empty());

        // Archiving another review adds it to Archived tab.
        archived_inbox.apply_delta(pb::WorkspaceDelta {
            seq: 3,
            change: Some(DeltaChange::ReviewUpserted(make_pb_summary(
                "r3",
                pb::ReviewStatus::Archived,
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
}
