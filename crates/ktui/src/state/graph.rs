use krakozhia_protocol::audit::{
    ReviewAuditDetailResponse, ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditRunStatus,
};

use super::helpers::{finding_matches_node_filter, run_display_label};

/// Single vertical column inside a `GraphLayout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphColumn {
    pub index: usize,
    pub label: String,
    pub nodes: Vec<GraphNodeView>,
}

/// Positioned Review Graph node ready for terminal rendering.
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

/// Deterministic 3-stage column layout and summary counts for a Review Graph audit.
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

#[derive(Default)]
struct RunCounts {
    completed: usize,
    running: usize,
    failed: usize,
    skipped: usize,
    queued: usize,
    raw_findings: i32,
}

const fn stage_bucket(kind: ReviewAuditNodeKind) -> usize {
    match kind {
        ReviewAuditNodeKind::Planner => 0,
        ReviewAuditNodeKind::Specialist | ReviewAuditNodeKind::Reviewer => 1,
        ReviewAuditNodeKind::Synthesizer => 2,
    }
}

fn effective_raw_finding_count(run: &ReviewAuditRun, audit: &ReviewAuditDetailResponse) -> i32 {
    if run.node_kind == ReviewAuditNodeKind::Synthesizer {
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
    if matches!(
        run.node_kind,
        ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
    ) {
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

fn can_filter_findings(run: &ReviewAuditRun) -> bool {
    run.status == ReviewAuditRunStatus::Completed
        && matches!(
            run.node_kind,
            ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
        )
}

fn column_label(nodes: &[GraphNodeView]) -> &'static str {
    if nodes
        .iter()
        .all(|n| n.node_kind == ReviewAuditNodeKind::Planner)
    {
        return "Planner";
    }
    if nodes
        .iter()
        .all(|n| n.node_kind == ReviewAuditNodeKind::Specialist)
    {
        return "Specialists";
    }
    if nodes
        .iter()
        .all(|n| n.node_kind == ReviewAuditNodeKind::Synthesizer)
    {
        return "Synthesizer";
    }
    "Reviewers"
}

/// Builds a deterministic left-to-right column layout grouped into Planner, Reviewers/Specialists, and Synthesizer.
pub fn build_review_graph_layout(audit: &ReviewAuditDetailResponse) -> GraphLayout {
    if audit.runs.is_empty() {
        return GraphLayout::default();
    }

    let mut buckets: [Vec<&ReviewAuditRun>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for run in &audit.runs {
        buckets[stage_bucket(run.node_kind)].push(run);
    }

    let mut counts = RunCounts::default();
    let mut columns = Vec::new();
    for bucket in buckets {
        if bucket.is_empty() {
            continue;
        }
        let col_index = columns.len();
        let mut nodes = Vec::with_capacity(bucket.len());
        for (row_index, run) in bucket.into_iter().enumerate() {
            match run.status {
                ReviewAuditRunStatus::Completed => counts.completed += 1,
                ReviewAuditRunStatus::Running => counts.running += 1,
                ReviewAuditRunStatus::Failed => counts.failed += 1,
                ReviewAuditRunStatus::Skipped => counts.skipped += 1,
                ReviewAuditRunStatus::Queued => counts.queued += 1,
                ReviewAuditRunStatus::Cancelled => {}
            }
            let raw_count = effective_raw_finding_count(run, audit);
            if matches!(
                run.node_kind,
                ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
            ) {
                counts.raw_findings += raw_count;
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
                can_filter_findings: can_filter_findings(run),
                column: col_index,
                row: row_index,
                started_at: run.started_at.map(|ts| ts.timestamp()),
                finished_at: run.finished_at.map(|ts| ts.timestamp()),
            });
        }
        let label = column_label(&nodes).to_string();
        columns.push(GraphColumn {
            index: col_index,
            label,
            nodes,
        });
    }

    GraphLayout {
        columns,
        total_runs: audit.runs.len(),
        completed_runs: counts.completed,
        running_runs: counts.running,
        failed_runs: counts.failed,
        skipped_runs: counts.skipped,
        queued_runs: counts.queued,
        raw_findings: counts.raw_findings,
    }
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
    fn groups_runs_into_three_deterministic_stage_columns() {
        let mut sec = make_run(
            "correctness-security",
            ReviewAuditNodeKind::Specialist,
            ReviewAuditRunStatus::Completed,
        );
        sec.raw_finding_count = 3;

        let audit = ReviewAuditDetailResponse {
            runs: vec![
                make_run(
                    "synthesizer",
                    ReviewAuditNodeKind::Synthesizer,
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
                vec!["synthesizer"],
            ]
        );
        assert_eq!(layout.columns[0].label, "Planner");
        assert_eq!(layout.columns[1].label, "Specialists");
        assert_eq!(layout.columns[2].label, "Synthesizer");
        assert_eq!(layout.columns[1].nodes[0].raw_finding_count, 3);
        assert_eq!(layout.columns[1].nodes[1].raw_finding_count, 2);
        assert_eq!(layout.columns[2].nodes[0].raw_finding_count, 1);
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
                    "synthesizer",
                    ReviewAuditNodeKind::Synthesizer,
                    ReviewAuditRunStatus::Completed,
                ),
            ],
            ..Default::default()
        };
        let layout = build_review_graph_layout(&audit);
        assert_eq!(
            column_keys(&layout),
            vec![vec!["general"], vec!["synthesizer"]]
        );
        assert_eq!(layout.columns[0].label, "Reviewers");
    }
}
