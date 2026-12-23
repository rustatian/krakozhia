use std::collections::{HashMap, HashSet};

use crate::api::{ReviewAuditDetail, ReviewAuditRun};
use crate::pb;

use super::guards::can_retry_in_audit;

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
    pub node_kind: String,
    pub model: String,
    pub reasoning_effort: String,
    pub assigned_skills: Vec<String>,
    pub target_bundles: Vec<String>,
    pub status: pb::AuditRunStatus,
    pub raw_finding_count: i32,
    pub note: Option<String>,
    pub can_retry: bool,
    pub can_filter_findings: bool,
    pub column: usize,
    pub row: usize,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

/// Routed edge between two placed nodes in a `GraphLayout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphEdgeView {
    pub from_node: String,
    pub to_node: String,
    pub from_col: usize,
    pub from_row: usize,
    pub to_col: usize,
    pub to_row: usize,
    pub label: String,
    pub dashed: bool,
    pub is_back_edge: bool,
}

/// Deterministic layered layout and summary counts for a Review Graph audit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphLayout {
    pub columns: Vec<GraphColumn>,
    pub edges: Vec<GraphEdgeView>,
    pub is_legacy: bool,
    pub has_cycles: bool,
    pub total_runs: usize,
    pub completed_runs: usize,
    pub running_runs: usize,
    pub failed_runs: usize,
    pub skipped_runs: usize,
    pub queued_runs: usize,
    pub raw_findings: i32,
}

#[derive(Clone, Copy)]
enum VisitState {
    Unseen,
    InStack,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct EdgePair {
    from: usize,
    to: usize,
}

#[derive(Clone, Copy)]
struct NodeSlot {
    column: usize,
    row: usize,
}

struct DfsBackEdges<'a> {
    adj: &'a [Vec<usize>],
    visit: Vec<VisitState>,
    back_edges: HashSet<EdgePair>,
}

impl DfsBackEdges<'_> {
    fn visit_node(&mut self, u: usize) {
        self.visit[u] = VisitState::InStack;
        for &v in &self.adj[u] {
            match self.visit[v] {
                VisitState::Unseen => self.visit_node(v),
                VisitState::InStack => {
                    self.back_edges.insert(EdgePair { from: u, to: v });
                }
                VisitState::Done => {}
            }
        }
        self.visit[u] = VisitState::Done;
    }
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

fn column_rank(run: &ReviewAuditRun) -> usize {
    let key = run.effective_node_key();
    if run.node_kind == "gate" || key == "gate" {
        return 0;
    }
    if run.node_kind == "planner" || key == "planner" || key == "codex:full" {
        return 1;
    }
    if run.node_kind == "specialist" {
        return 2;
    }
    if run.node_kind == "reviewer" {
        return 3;
    }
    if run.node_kind == "synthesizer" || key == "synthesizer" {
        return 4;
    }
    5
}

fn row_rank(run: &ReviewAuditRun) -> usize {
    let key = run.effective_node_key();
    if run.node_kind == "gate" || key == "gate" {
        return 0;
    }
    if run.node_kind == "planner" || key == "planner" {
        return 1;
    }
    if key == "codex:full" {
        return 2;
    }
    if run.node_kind == "specialist" {
        return 3;
    }
    if run.node_kind == "reviewer" {
        return 4;
    }
    if run.node_kind == "synthesizer" || key == "synthesizer" {
        return 5;
    }
    6
}

fn effective_raw_finding_count(run: &ReviewAuditRun, audit: &ReviewAuditDetail) -> i32 {
    let key = run.effective_node_key();
    if run.node_kind == "synthesizer" || key == "synthesizer" {
        return if run.status == pb::AuditRunStatus::Completed {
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
    if matches!(run.node_kind.as_str(), "reviewer" | "specialist" | "")
        && !matches!(key, "gate" | "planner")
    {
        return audit
            .findings
            .iter()
            .filter(|finding| finding.matches_node_filter(key))
            .count() as i32;
    }
    0
}

fn node_status_note(run: &ReviewAuditRun) -> Option<String> {
    let raw = match run.status {
        pb::AuditRunStatus::Skipped => run.skip_reason.trim(),
        pb::AuditRunStatus::Failed => run.error_message.trim(),
        pb::AuditRunStatus::Running => run.stage_message.trim(),
        _ => "",
    };
    (!raw.is_empty()).then(|| raw.to_string())
}

fn can_filter_findings(run: &ReviewAuditRun) -> bool {
    run.status == pb::AuditRunStatus::Completed
        && matches!(run.node_kind.as_str(), "reviewer" | "specialist" | "")
        && !matches!(run.effective_node_key(), "gate" | "planner" | "synthesizer")
}

fn column_label(col_index: usize, nodes: &[GraphNodeView]) -> String {
    let all_gate = nodes.iter().all(|n| n.node_kind == "gate");
    if all_gate {
        return "Gate".to_string();
    }
    let all_planner = nodes.iter().all(|n| n.node_kind == "planner");
    if all_planner {
        return "Planner".to_string();
    }
    let all_full = nodes.iter().all(|n| n.node_key == "codex:full");
    if all_full {
        return "Full Review".to_string();
    }
    let all_plan_or_full = nodes
        .iter()
        .all(|n| n.node_kind == "planner" || n.node_key == "codex:full");
    if all_plan_or_full {
        return "Plan / Review".to_string();
    }
    let all_specialist = nodes.iter().all(|n| n.node_kind == "specialist");
    if all_specialist {
        return "Specialists".to_string();
    }
    let all_reviewer = nodes.iter().all(|n| n.node_kind == "reviewer");
    if all_reviewer {
        return "Reviewers".to_string();
    }
    let all_synthesizer = nodes.iter().all(|n| n.node_kind == "synthesizer");
    if all_synthesizer {
        return "Synthesizer".to_string();
    }
    format!("Stage {}", col_index + 1)
}

struct LayerAssignment {
    layers: Vec<usize>,
    back_edges: HashSet<EdgePair>,
}

fn assign_layers(
    ordered_runs: &[&ReviewAuditRun],
    audit: &ReviewAuditDetail,
    node_index: &HashMap<&str, usize>,
) -> LayerAssignment {
    let n = ordered_runs.len();
    if audit.audit.graph_edges.is_empty() {
        let layers = ordered_runs.iter().map(|run| column_rank(run)).collect();
        return LayerAssignment {
            layers,
            back_edges: HashSet::new(),
        };
    }

    let mut adj = vec![Vec::new(); n];
    let mut back_edges = HashSet::new();
    let mut candidate_edges = Vec::new();
    for edge in &audit.audit.graph_edges {
        let (Some(&fi), Some(&ti)) = (
            node_index.get(edge.from_node.as_str()),
            node_index.get(edge.to_node.as_str()),
        ) else {
            continue;
        };
        if fi == ti {
            back_edges.insert(EdgePair { from: fi, to: ti });
            continue;
        }
        adj[fi].push(ti);
        candidate_edges.push(EdgePair { from: fi, to: ti });
    }

    let mut dfs = DfsBackEdges {
        adj: &adj,
        visit: vec![VisitState::Unseen; n],
        back_edges,
    };
    for idx in 0..n {
        if matches!(dfs.visit[idx], VisitState::Unseen) {
            dfs.visit_node(idx);
        }
    }

    let forward_edges: Vec<EdgePair> = candidate_edges
        .into_iter()
        .filter(|pair| !dfs.back_edges.contains(pair))
        .collect();

    let mut layers = vec![0usize; n];
    for _ in 0..n {
        let mut changed = false;
        for edge in &forward_edges {
            if layers[edge.to] < layers[edge.from] + 1 {
                layers[edge.to] = layers[edge.from] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    LayerAssignment {
        layers,
        back_edges: dfs.back_edges,
    }
}

/// Builds a deterministic left-to-right column layout from an audit detail.
pub fn build_review_graph_layout(audit: &ReviewAuditDetail) -> GraphLayout {
    let is_legacy = audit.audit.graph_edges.is_empty();
    if audit.runs.is_empty() {
        return GraphLayout {
            is_legacy,
            ..Default::default()
        };
    }

    let mut ordered_runs: Vec<&ReviewAuditRun> = audit.runs.iter().collect();
    ordered_runs.sort_by_key(|run| row_rank(run));

    let mut node_index = HashMap::with_capacity(ordered_runs.len());
    for (idx, run) in ordered_runs.iter().enumerate() {
        node_index.entry(run.effective_node_key()).or_insert(idx);
    }

    let assignment = assign_layers(&ordered_runs, audit, &node_index);
    let max_layer = assignment.layers.iter().copied().max().unwrap_or(0);
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); max_layer + 1];
    for (idx, &layer) in assignment.layers.iter().enumerate() {
        buckets[layer].push(idx);
    }

    let mut counts = RunCounts::default();
    let mut slots = vec![NodeSlot { column: 0, row: 0 }; ordered_runs.len()];
    let mut columns = Vec::new();
    for bucket in buckets {
        if bucket.is_empty() {
            continue;
        }
        let col_index = columns.len();
        let mut nodes = Vec::with_capacity(bucket.len());
        for (row_index, run_idx) in bucket.into_iter().enumerate() {
            let run = ordered_runs[run_idx];
            match run.status {
                pb::AuditRunStatus::Completed => counts.completed += 1,
                pb::AuditRunStatus::Running => counts.running += 1,
                pb::AuditRunStatus::Failed => counts.failed += 1,
                pb::AuditRunStatus::Skipped => counts.skipped += 1,
                pb::AuditRunStatus::Queued => counts.queued += 1,
                pb::AuditRunStatus::Cancelled | pb::AuditRunStatus::Unspecified => {}
            }
            let raw_count = effective_raw_finding_count(run, audit);
            if matches!(run.node_kind.as_str(), "reviewer" | "specialist" | "") {
                counts.raw_findings += raw_count;
            }
            slots[run_idx] = NodeSlot {
                column: col_index,
                row: row_index,
            };
            nodes.push(GraphNodeView {
                node_key: run.effective_node_key().to_string(),
                label: run.display_label().to_string(),
                node_kind: run.node_kind.clone(),
                model: run.model.clone(),
                reasoning_effort: run.reasoning_effort.clone(),
                assigned_skills: run.assigned_skills.clone(),
                target_bundles: run.target_bundles.clone(),
                status: run.status,
                raw_finding_count: raw_count,
                note: node_status_note(run),
                can_retry: can_retry_in_audit(run, audit.audit.status),
                can_filter_findings: can_filter_findings(run),
                column: col_index,
                row: row_index,
                started_at: run.started_at,
                finished_at: run.finished_at,
            });
        }
        let label = column_label(col_index, &nodes);
        columns.push(GraphColumn {
            index: col_index,
            label,
            nodes,
        });
    }

    let mut edges = Vec::with_capacity(audit.audit.graph_edges.len());
    for edge in &audit.audit.graph_edges {
        let (Some(&fi), Some(&ti)) = (
            node_index.get(edge.from_node.as_str()),
            node_index.get(edge.to_node.as_str()),
        ) else {
            continue;
        };
        let from_slot = slots[fi];
        let to_slot = slots[ti];
        let is_back_edge = assignment
            .back_edges
            .contains(&EdgePair { from: fi, to: ti });
        edges.push(GraphEdgeView {
            from_node: edge.from_node.clone(),
            to_node: edge.to_node.clone(),
            from_col: from_slot.column,
            from_row: from_slot.row,
            to_col: to_slot.column,
            to_row: to_slot.row,
            label: edge.label.clone(),
            dashed: edge.style.eq_ignore_ascii_case("dashed"),
            is_back_edge,
        });
    }

    GraphLayout {
        columns,
        edges,
        is_legacy,
        has_cycles: !assignment.back_edges.is_empty(),
        total_runs: ordered_runs.len(),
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
    use crate::api::{ReviewAudit, ReviewAuditRun, ReviewFinding, ReviewGraphEdge};

    fn make_run(key: &str, kind: &str, status: pb::AuditRunStatus) -> ReviewAuditRun {
        ReviewAuditRun {
            node_key: key.to_string(),
            reviewer: key.to_string(),
            node_kind: kind.to_string(),
            label: key.to_string(),
            status,
            ..Default::default()
        }
    }

    fn make_edge(from: &str, to: &str, style: &str) -> ReviewGraphEdge {
        ReviewGraphEdge {
            from_node: from.to_string(),
            to_node: to.to_string(),
            label: String::new(),
            style: style.to_string(),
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
    fn empty_runs_returns_empty_layout_without_panicking() {
        let audit = ReviewAuditDetail::default();
        let layout = build_review_graph_layout(&audit);
        assert!(layout.columns.is_empty());
        assert!(layout.edges.is_empty());
        assert!(layout.is_legacy);
        assert!(!layout.has_cycles);
        assert_eq!(layout.total_runs, 0);
    }

    #[test]
    fn standard_graph_orders_gate_planner_codex_specialists_synthesizer() {
        let mut specialist = make_run("agy:security", "specialist", pb::AuditRunStatus::Completed);
        specialist.raw_finding_count = 3;
        let mut running = make_run("agy:perf", "specialist", pb::AuditRunStatus::Running);
        running.stage_message = "Scanning loops".to_string();

        let audit = ReviewAuditDetail {
            audit: ReviewAudit {
                status: pb::AuditStatus::Reviewing,
                graph_edges: vec![
                    make_edge("gate", "planner", "solid"),
                    make_edge("gate", "codex:full", "solid"),
                    make_edge("planner", "agy:security", "solid"),
                    make_edge("planner", "agy:perf", "solid"),
                    make_edge("agy:security", "synthesizer", "solid"),
                    make_edge("agy:perf", "synthesizer", "solid"),
                    make_edge("codex:full", "synthesizer", "dashed"),
                ],
                ..Default::default()
            },
            runs: vec![
                make_run("synthesizer", "synthesizer", pb::AuditRunStatus::Queued),
                running,
                make_run("codex:full", "reviewer", pb::AuditRunStatus::Completed),
                specialist,
                make_run("planner", "planner", pb::AuditRunStatus::Completed),
                make_run("gate", "gate", pb::AuditRunStatus::Completed),
            ],
            ..Default::default()
        };

        let layout = build_review_graph_layout(&audit);
        assert_eq!(
            column_keys(&layout),
            vec![
                vec!["gate"],
                vec!["planner", "codex:full"],
                vec!["agy:perf", "agy:security"],
                vec!["synthesizer"],
            ]
        );
        assert!(!layout.is_legacy);
        assert!(!layout.has_cycles);
        assert_eq!(layout.total_runs, 6);
        assert_eq!(layout.completed_runs, 4);
        assert_eq!(layout.running_runs, 1);
        assert_eq!(layout.queued_runs, 1);
        assert_eq!(layout.raw_findings, 3);
        assert!(
            layout
                .edges
                .iter()
                .any(|edge| edge.from_node == "codex:full" && edge.dashed && !edge.is_back_edge)
        );
    }

    #[test]
    fn tiny_diff_graph_skips_planner_and_specialists() {
        let audit = ReviewAuditDetail {
            audit: ReviewAudit {
                status: pb::AuditStatus::Completed,
                graph_edges: vec![
                    make_edge("gate", "codex:full", "solid"),
                    make_edge("codex:full", "synthesizer", "solid"),
                ],
                ..Default::default()
            },
            runs: vec![
                make_run("gate", "gate", pb::AuditRunStatus::Completed),
                make_run("codex:full", "reviewer", pb::AuditRunStatus::Completed),
                make_run("synthesizer", "synthesizer", pb::AuditRunStatus::Completed),
            ],
            ..Default::default()
        };

        let layout = build_review_graph_layout(&audit);
        assert_eq!(
            column_keys(&layout),
            vec![vec!["gate"], vec!["codex:full"], vec!["synthesizer"]]
        );
    }

    #[test]
    fn legacy_empty_edges_falls_back_to_ordered_columns_and_counts_findings() {
        let audit = ReviewAuditDetail {
            audit: ReviewAudit {
                status: pb::AuditStatus::Completed,
                graph_edges: Vec::new(),
                ..Default::default()
            },
            runs: vec![
                make_run("synthesizer", "synthesizer", pb::AuditRunStatus::Completed),
                make_run("agy:security", "specialist", pb::AuditRunStatus::Completed),
                make_run("codex:full", "reviewer", pb::AuditRunStatus::Completed),
                make_run("planner", "planner", pb::AuditRunStatus::Completed),
                make_run("gate", "gate", pb::AuditRunStatus::Completed),
            ],
            findings: vec![
                ReviewFinding {
                    node_key: "agy:security".to_string(),
                    ..Default::default()
                },
                ReviewFinding {
                    node_key: "codex:full".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let layout = build_review_graph_layout(&audit);
        assert!(layout.is_legacy);
        assert!(!layout.has_cycles);
        assert_eq!(
            column_keys(&layout),
            vec![
                vec!["gate"],
                vec!["planner", "codex:full"],
                vec!["agy:security"],
                vec!["synthesizer"],
            ]
        );
        assert_eq!(layout.raw_findings, 2);
    }

    #[test]
    fn cyclic_and_unknown_edges_never_panic_and_flag_back_edges() {
        let audit = ReviewAuditDetail {
            audit: ReviewAudit {
                status: pb::AuditStatus::Failed,
                graph_edges: vec![
                    make_edge("gate", "planner", "solid"),
                    make_edge("planner", "agy:security", "solid"),
                    make_edge("agy:security", "planner", "dashed"),
                    make_edge("agy:security", "agy:security", "dashed"),
                    make_edge("missing", "planner", "solid"),
                ],
                ..Default::default()
            },
            runs: vec![
                make_run("gate", "gate", pb::AuditRunStatus::Completed),
                make_run("planner", "planner", pb::AuditRunStatus::Completed),
                make_run("agy:security", "specialist", pb::AuditRunStatus::Failed),
            ],
            ..Default::default()
        };

        let layout = build_review_graph_layout(&audit);
        assert!(layout.has_cycles);
        assert_eq!(
            column_keys(&layout),
            vec![vec!["gate"], vec!["planner"], vec!["agy:security"]]
        );
        let back_edges: Vec<(&str, &str)> = layout
            .edges
            .iter()
            .filter(|e| e.is_back_edge)
            .map(|e| (e.from_node.as_str(), e.to_node.as_str()))
            .collect();
        assert_eq!(
            back_edges,
            vec![
                ("agy:security", "planner"),
                ("agy:security", "agy:security")
            ]
        );
        assert!(layout.columns[2].nodes[0].can_retry);
    }

    #[test]
    fn effective_finding_counts_cover_raw_fallback_and_synthesizer() {
        let mut explicit_run =
            make_run("agy:security", "specialist", pb::AuditRunStatus::Completed);
        explicit_run.raw_finding_count = 3;

        let fallback_run = make_run("agy:perf", "specialist", pb::AuditRunStatus::Completed);
        let synth_run = make_run("synthesizer", "synthesizer", pb::AuditRunStatus::Completed);

        let audit = ReviewAuditDetail {
            audit: ReviewAudit {
                status: pb::AuditStatus::Completed,
                graph_edges: vec![
                    make_edge("agy:security", "synthesizer", "solid"),
                    make_edge("agy:perf", "synthesizer", "solid"),
                ],
                ..Default::default()
            },
            runs: vec![explicit_run, fallback_run, synth_run],
            findings: vec![
                ReviewFinding {
                    id: 1,
                    node_key: "agy:security".to_string(),
                    found_by_nodes: vec!["agy:security".to_string(), "agy:perf".to_string()],
                    ..Default::default()
                },
                ReviewFinding {
                    id: 2,
                    node_key: "agy:perf".to_string(),
                    ..Default::default()
                },
                ReviewFinding {
                    id: 3,
                    node_key: "agy:perf".to_string(),
                    duplicate_of_id: Some(1),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let layout = build_review_graph_layout(&audit);
        let sec = layout.columns[0]
            .nodes
            .iter()
            .find(|n| n.node_key == "agy:security")
            .expect("security node");
        let perf = layout.columns[0]
            .nodes
            .iter()
            .find(|n| n.node_key == "agy:perf")
            .expect("perf node");
        let synth = &layout.columns[1].nodes[0];

        assert_eq!(sec.raw_finding_count, 3);
        assert_eq!(perf.raw_finding_count, 3);
        assert_eq!(synth.raw_finding_count, 2);
        // Synthesizer must not double-count in the summary total.
        assert_eq!(layout.raw_findings, 6);
    }
}
