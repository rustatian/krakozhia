use krakozhia_protocol::audit::{
    ReviewAuditDetailResponse, ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditRunStatus,
};

use super::guards::finding_matches_node_filter;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphColumn {
    pub label: &'static str,
    pub nodes: Vec<GraphNodeView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNodeView {
    pub node_key: String,
    pub label: String,
    pub node_kind: ReviewAuditNodeKind,
    pub model: String,
    pub assigned_skills: Vec<String>,
    pub status: ReviewAuditRunStatus,
    pub raw_finding_count: i32,
    pub note: Option<String>,
    pub can_filter_findings: bool,
    pub column: usize,
    pub row: usize,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

/// Deterministic 4-stage column layout and summary counts for a Review Graph audit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphLayout {
    pub columns: Vec<GraphColumn>,
    pub total_runs: usize,
    pub completed_runs: usize,
    pub running_runs: usize,
    pub failed_runs: usize,
    pub skipped_runs: usize,
    pub queued_runs: usize,
    pub raw_findings: i32,
}

impl GraphLayout {
    /// Returns nodes flattened column by column.
    pub fn flattened_nodes(&self) -> Vec<&GraphNodeView> {
        let mut out = Vec::with_capacity(self.total_runs);
        for col in &self.columns {
            out.extend(&col.nodes);
        }
        out
    }
}

const fn stage_bucket(kind: ReviewAuditNodeKind) -> usize {
    match kind {
        ReviewAuditNodeKind::Planner => 0,
        ReviewAuditNodeKind::Specialist | ReviewAuditNodeKind::Reviewer => 1,
        ReviewAuditNodeKind::Deduplicator | ReviewAuditNodeKind::Synthesizer => 2,
        ReviewAuditNodeKind::Verifier => 3,
    }
}

fn run_display_label(run: &ReviewAuditRun) -> &str {
    let label = run.label.trim();
    if label.is_empty() {
        run.node_key.trim()
    } else {
        label
    }
}

fn effective_raw_finding_count(run: &ReviewAuditRun, audit: &ReviewAuditDetailResponse) -> i32 {
    if matches!(
        run.node_kind,
        ReviewAuditNodeKind::Deduplicator | ReviewAuditNodeKind::Synthesizer
    ) {
        return if run.status == ReviewAuditRunStatus::Completed {
            audit
                .findings
                .iter()
                .filter(|finding| finding.duplicate_of_id.is_none())
                .count() as i32
        } else {
            0
        };
    }
    if run.raw_finding_count > 0 {
        return run.raw_finding_count;
    }
    if run.node_kind.is_reviewer() {
        let key = run.node_key.trim();
        return audit
            .findings
            .iter()
            .filter(|finding| finding_matches_node_filter(finding, key))
            .count() as i32;
    }
    0
}

fn node_status_note(run: &ReviewAuditRun) -> Option<String> {
    let raw = match run.status {
        ReviewAuditRunStatus::Skipped => run.skip_reason.trim(),
        ReviewAuditRunStatus::Failed => run.error_message.trim(),
        ReviewAuditRunStatus::Running => run.stage_message.trim(),
        _ => "",
    };
    (!raw.is_empty()).then(|| raw.to_string())
}

fn column_label(bucket_idx: usize, nodes: &[GraphNodeView]) -> &'static str {
    match bucket_idx {
        0 => "Planner",
        2 => "Deduplicator",
        3 => "Verifiers",
        _ if nodes
            .iter()
            .all(|n| n.node_kind == ReviewAuditNodeKind::Specialist) =>
        {
            "Specialists"
        }
        _ => "Reviewers",
    }
}

/// Groups audit runs into Planner, Reviewers or Specialists, Deduplicator, and Verifiers columns.
pub fn build_review_graph_layout(audit: &ReviewAuditDetailResponse) -> GraphLayout {
    if audit.runs.is_empty() {
        return GraphLayout::default();
    }

    let mut buckets: [Vec<&ReviewAuditRun>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for run in &audit.runs {
        buckets[stage_bucket(run.node_kind)].push(run);
    }

    let mut layout = GraphLayout {
        total_runs: audit.runs.len(),
        ..Default::default()
    };
    for (bucket_idx, bucket) in buckets.into_iter().enumerate() {
        if bucket.is_empty() {
            continue;
        }
        let col_index = layout.columns.len();
        let mut nodes = Vec::with_capacity(bucket.len());
        for (row_index, run) in bucket.into_iter().enumerate() {
            match run.status {
                ReviewAuditRunStatus::Completed => layout.completed_runs += 1,
                ReviewAuditRunStatus::Running => layout.running_runs += 1,
                ReviewAuditRunStatus::Failed => layout.failed_runs += 1,
                ReviewAuditRunStatus::Skipped => layout.skipped_runs += 1,
                ReviewAuditRunStatus::Queued => layout.queued_runs += 1,
                ReviewAuditRunStatus::Cancelled => {}
            }
            let raw_count = effective_raw_finding_count(run, audit);
            if run.node_kind.is_reviewer() {
                layout.raw_findings += raw_count;
            }
            nodes.push(GraphNodeView {
                node_key: run.node_key.trim().to_string(),
                label: run_display_label(run).to_string(),
                node_kind: run.node_kind,
                model: run.model.clone(),
                assigned_skills: run.assigned_skills.clone(),
                status: run.status,
                raw_finding_count: raw_count,
                note: node_status_note(run),
                can_filter_findings: run.status == ReviewAuditRunStatus::Completed
                    && run.node_kind.is_reviewer(),
                column: col_index,
                row: row_index,
                started_at: run.started_at.map(|ts| ts.timestamp()),
                finished_at: run.finished_at.map(|ts| ts.timestamp()),
            });
        }
        let label = column_label(bucket_idx, &nodes);
        layout.columns.push(GraphColumn { label, nodes });
    }

    layout
}

#[cfg(test)]
mod tests {
    use super::*;
    use krakozhia_protocol::finding::ReviewFinding;

    fn make_run(
        key: &str,
        kind: ReviewAuditNodeKind,
        status: ReviewAuditRunStatus,
    ) -> ReviewAuditRun {
        ReviewAuditRun {
            node_key: key.to_string(),
            node_kind: kind,
            label: key.to_string(),
            status,
            ..Default::default()
        }
    }

    fn column_keys(layout: &GraphLayout) -> Vec<Vec<&str>> {
        layout
            .columns
            .iter()
            .map(|col| col.nodes.iter().map(|n| n.node_key.as_str()).collect())
            .collect()
    }

    #[test]
    fn groups_runs_into_four_deterministic_stage_columns() {
        let mut sec = make_run(
            "correctness-security",
            ReviewAuditNodeKind::Specialist,
            ReviewAuditRunStatus::Completed,
        );
        sec.raw_finding_count = 3;
        let mut ver = make_run(
            "verifier-1",
            ReviewAuditNodeKind::Verifier,
            ReviewAuditRunStatus::Completed,
        );
        ver.raw_finding_count = 2;

        let audit = ReviewAuditDetailResponse {
            runs: vec![
                ver,
                make_run(
                    "deduplicator",
                    ReviewAuditNodeKind::Deduplicator,
                    ReviewAuditRunStatus::Completed,
                ),
                sec,
                make_run(
                    "performance-systems",
                    ReviewAuditNodeKind::Specialist,
                    ReviewAuditRunStatus::Running,
                ),
                make_run(
                    "planner",
                    ReviewAuditNodeKind::Planner,
                    ReviewAuditRunStatus::Completed,
                ),
            ],
            findings: vec![
                ReviewFinding {
                    id: 1,
                    node_key: "correctness-security".to_string(),
                    found_by_nodes: vec!["performance-systems".to_string()],
                    ..Default::default()
                },
                ReviewFinding {
                    id: 2,
                    node_key: "performance-systems".to_string(),
                    duplicate_of_id: Some(1),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let layout = build_review_graph_layout(&audit);
        assert_eq!(
            column_keys(&layout),
            vec![
                vec!["planner"],
                vec!["correctness-security", "performance-systems"],
                vec!["deduplicator"],
                vec!["verifier-1"],
            ]
        );
        assert_eq!(layout.columns[0].label, "Planner");
        assert_eq!(layout.columns[1].label, "Specialists");
        assert_eq!(layout.columns[2].label, "Deduplicator");
        assert_eq!(layout.columns[3].label, "Verifiers");
        assert_eq!(layout.columns[1].nodes[0].raw_finding_count, 3);
        assert_eq!(layout.columns[1].nodes[1].raw_finding_count, 2);
        assert_eq!(layout.columns[2].nodes[0].raw_finding_count, 1);
        assert_eq!(layout.columns[3].nodes[0].raw_finding_count, 2);
        assert_eq!(layout.raw_findings, 5);
    }

    #[test]
    fn tiny_diff_and_empty_runs_omit_empty_columns() {
        assert!(
            build_review_graph_layout(&ReviewAuditDetailResponse::default())
                .columns
                .is_empty()
        );
        let audit = ReviewAuditDetailResponse {
            runs: vec![
                make_run(
                    "general",
                    ReviewAuditNodeKind::Reviewer,
                    ReviewAuditRunStatus::Completed,
                ),
                make_run(
                    "verifier-1",
                    ReviewAuditNodeKind::Verifier,
                    ReviewAuditRunStatus::Completed,
                ),
            ],
            ..Default::default()
        };
        let layout = build_review_graph_layout(&audit);
        assert_eq!(
            column_keys(&layout),
            vec![vec!["general"], vec!["verifier-1"]]
        );
        assert_eq!(layout.columns[0].label, "Reviewers");
        assert_eq!(layout.columns[1].label, "Verifiers");
    }
}
