//! Single explicit Review Graph topology state machine driven by `ReviewerScope` and `ExecutionBranch`.

use krakozhia_protocol::audit::{
    AuditPlan, AuditPlanSelected, AuditRunSeed, ReviewAuditGraphEdge, ReviewAuditNodeKind,
    ReviewAuditRun, ReviewAuditRunStatus, ReviewerScope,
};
use krakozhia_protocol::temporal::{AGY_QUEUE, CODEX_QUEUE, NodeSpec};

use crate::gate::AuditGateResult;
use crate::lenses::{
    CODEX_PROFILE_ULTRA, EFFORT_HIGH, EFFORT_MEDIUM, EFFORT_ULTRA, EFFORT_XHIGH, MODEL_CODEX_ASTRA,
    MODEL_GEMINI_HELIUM_MEDIUM, MODEL_GEMINI_HELIUM_XHIGH, MODEL_GEMINI_NEON_HIGH,
    lookup_specialist_lens,
};
use crate::plan::format_focus_md;

/// Fixed node key for Stage 0 diff gating.
pub const NODE_KEY_GATE: &str = "gate";
/// Fixed node key for Stage 1 specialist planning.
pub const NODE_KEY_PLANNER: &str = "planner";
/// Fixed node key for the independent Codex full reviewer.
pub const NODE_KEY_CODEX_FULL: &str = "codex:full";
/// Fixed node key for the tiny-diff general `agy` reviewer.
pub const NODE_KEY_AGY_GENERAL: &str = "agy:general";
/// Fixed node key for Stage 2 finding synthesis.
pub const NODE_KEY_SYNTHESIZER: &str = "synthesizer";

/// Reviewer slug for `agy` workers.
pub const REVIEWER_AGY: &str = "agy";
/// Reviewer slug for `codex` workers.
pub const REVIEWER_CODEX: &str = "codex";

/// Explicit execution topology selected for an audit pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionBranch {
    /// Run only `codex:full` with no planner, specialist, or synthesizer nodes.
    CodexOnly,
    /// Run `agy:general` (plus optional `codex:full`) and `synthesizer`.
    TinyDiff {
        /// True when `codex:full` runs in parallel.
        include_codex: bool,
    },
    /// Run `planner`, selected specialist lenses (plus optional `codex:full`), and `synthesizer`.
    SpecialistGraph {
        /// True when `codex:full` runs in parallel.
        include_codex: bool,
    },
}

/// Graph mutations applied atomically in one PostgreSQL transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphPatch {
    /// Replacement directed graph edges.
    pub edges: Vec<ReviewAuditGraphEdge>,
    /// Node rows to insert or update.
    pub upsert_runs: Vec<AuditRunSeed>,
}

/// Initial nodes and edges seeded when creating a new audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialGraph {
    /// Initial directed graph edges.
    pub edges: Vec<ReviewAuditGraphEdge>,
    /// Initial node seed rows.
    pub runs: Vec<AuditRunSeed>,
}

/// Metadata recorded on the planner run when applying a validated or fallback plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlannerRunMeta {
    /// Latest planner CLI session ID.
    pub session_id: String,
    /// Summary or fallback rationale.
    pub stage_message: String,
    /// Planner failure message when fallback was used.
    pub error_message: String,
}

/// Target selected when retrying one failed or cancelled audit node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryNodeTarget {
    /// Retry `codex:full` or an `agy` reviewer or specialist node.
    Reviewer {
        /// Resolved node execution specification.
        spec: Box<NodeSpec>,
        /// Prior CLI session ID to resume, if any.
        prior_session_id: String,
    },
    /// Retry `synthesizer` (never allowed for `CodexOnly`).
    Synthesizer,
}

/// Resolves the canonical execution branch for `scope` and Stage 0 `tiny_diff`.
pub const fn branch_for(scope: ReviewerScope, tiny_diff: bool) -> ExecutionBranch {
    match scope {
        ReviewerScope::CodexOnly => ExecutionBranch::CodexOnly,
        ReviewerScope::AgyOnly => {
            if tiny_diff {
                ExecutionBranch::TinyDiff {
                    include_codex: false,
                }
            } else {
                ExecutionBranch::SpecialistGraph {
                    include_codex: false,
                }
            }
        }
        ReviewerScope::Both => {
            if tiny_diff {
                ExecutionBranch::TinyDiff {
                    include_codex: true,
                }
            } else {
                ExecutionBranch::SpecialistGraph {
                    include_codex: true,
                }
            }
        }
    }
}

/// Seeds the initial graph rows before Stage 0 gate runs.
pub fn initial_graph(scope: ReviewerScope) -> InitialGraph {
    let mut runs = vec![AuditRunSeed {
        node_key: NODE_KEY_GATE.to_string(),
        reviewer: REVIEWER_AGY.to_string(),
        node_kind: ReviewAuditNodeKind::Gate,
        label: "Gate".to_string(),
        status: ReviewAuditRunStatus::Queued,
        ..Default::default()
    }];
    let mut edges = Vec::new();

    match scope {
        ReviewerScope::CodexOnly => {
            let codex = codex_full_node_spec();
            runs.push(seed_from_spec(
                &codex,
                ReviewAuditNodeKind::Reviewer,
                ReviewAuditRunStatus::Queued,
            ));
            edges.push(edge(NODE_KEY_GATE, NODE_KEY_CODEX_FULL, "full", ""));
        }
        ReviewerScope::AgyOnly => {
            runs.push(planner_seed(ReviewAuditRunStatus::Queued, ""));
            runs.push(synthesizer_seed());
            edges.push(edge(NODE_KEY_GATE, NODE_KEY_PLANNER, "plan", ""));
        }
        ReviewerScope::Both => {
            let codex = codex_full_node_spec();
            runs.push(planner_seed(ReviewAuditRunStatus::Queued, ""));
            runs.push(seed_from_spec(
                &codex,
                ReviewAuditNodeKind::Reviewer,
                ReviewAuditRunStatus::Queued,
            ));
            runs.push(synthesizer_seed());
            edges.push(edge(NODE_KEY_GATE, NODE_KEY_PLANNER, "plan", ""));
            edges.push(edge(NODE_KEY_GATE, NODE_KEY_CODEX_FULL, "full", ""));
        }
    }

    InitialGraph { edges, runs }
}

/// Computes the atomic graph patch after Stage 0 gate finishes.
pub fn gate_patch(scope: ReviewerScope, gate: &AuditGateResult) -> GraphPatch {
    let branch = branch_for(scope, gate.tiny_diff);
    let mut upsert_runs = vec![AuditRunSeed {
        node_key: NODE_KEY_GATE.to_string(),
        reviewer: REVIEWER_AGY.to_string(),
        node_kind: ReviewAuditNodeKind::Gate,
        label: "Gate".to_string(),
        status: ReviewAuditRunStatus::Completed,
        stage_message: format!(
            "{} file(s), {} line(s){}",
            gate.non_doc_files,
            gate.changed_lines,
            if gate.tiny_diff { " (tiny diff)" } else { "" }
        ),
        ..Default::default()
    }];
    let mut edges = Vec::new();

    match branch {
        ExecutionBranch::CodexOnly => {
            edges.push(edge(NODE_KEY_GATE, NODE_KEY_CODEX_FULL, "full", ""));
        }
        ExecutionBranch::TinyDiff { include_codex } => {
            let general = agy_general_node_spec();
            upsert_runs.push(planner_seed(
                ReviewAuditRunStatus::Skipped,
                "tiny-diff fast path",
            ));
            upsert_runs.push(seed_from_spec(
                &general,
                ReviewAuditNodeKind::Reviewer,
                ReviewAuditRunStatus::Queued,
            ));
            if include_codex {
                edges.push(edge(NODE_KEY_GATE, NODE_KEY_CODEX_FULL, "full", ""));
                edges.push(edge(NODE_KEY_CODEX_FULL, NODE_KEY_SYNTHESIZER, "raw", ""));
            }
            edges.push(edge(NODE_KEY_GATE, NODE_KEY_AGY_GENERAL, "tiny diff", ""));
            edges.push(edge(NODE_KEY_AGY_GENERAL, NODE_KEY_SYNTHESIZER, "raw", ""));
        }
        ExecutionBranch::SpecialistGraph { include_codex } => {
            upsert_runs.push(planner_seed(ReviewAuditRunStatus::Running, ""));
            edges.push(edge(NODE_KEY_GATE, NODE_KEY_PLANNER, "plan", ""));
            if include_codex {
                edges.push(edge(NODE_KEY_GATE, NODE_KEY_CODEX_FULL, "full", ""));
            }
        }
    }

    GraphPatch { edges, upsert_runs }
}

/// Computes the atomic graph patch after Stage 1 planning finishes.
pub fn plan_patch(scope: ReviewerScope, plan: &AuditPlan, meta: &PlannerRunMeta) -> GraphPatch {
    let include_codex = scope.includes_codex();
    let stage_message = if !meta.stage_message.trim().is_empty() {
        meta.stage_message.clone()
    } else if plan.planner_used_fallback {
        "Fallback plan applied".to_string()
    } else {
        "Planned".to_string()
    };
    let mut upsert_runs = vec![AuditRunSeed {
        node_key: NODE_KEY_PLANNER.to_string(),
        reviewer: REVIEWER_AGY.to_string(),
        node_kind: ReviewAuditNodeKind::Planner,
        label: "Planner".to_string(),
        model: MODEL_GEMINI_NEON_HIGH.to_string(),
        reasoning_effort: EFFORT_HIGH.to_string(),
        status: ReviewAuditRunStatus::Completed,
        stage_message,
        session_id: meta.session_id.clone(),
        error_message: meta.error_message.clone(),
        ..Default::default()
    }];

    let mut edges = vec![edge(NODE_KEY_GATE, NODE_KEY_PLANNER, "plan", "")];
    if include_codex {
        edges.push(edge(NODE_KEY_GATE, NODE_KEY_CODEX_FULL, "full", ""));
        edges.push(edge(NODE_KEY_CODEX_FULL, NODE_KEY_SYNTHESIZER, "raw", ""));
    }

    for item in &plan.selected {
        let spec = specialist_node_spec(item);
        upsert_runs.push(seed_from_spec(
            &spec,
            ReviewAuditNodeKind::Specialist,
            ReviewAuditRunStatus::Queued,
        ));
        edges.push(edge(NODE_KEY_PLANNER, &item.node_key, "lens", ""));
        edges.push(edge(&item.node_key, NODE_KEY_SYNTHESIZER, "raw", ""));
    }
    for skipped in &plan.skipped {
        let label = lookup_specialist_lens(&skipped.lens)
            .map(|spec| spec.label)
            .unwrap_or(skipped.lens.as_str());
        upsert_runs.push(AuditRunSeed {
            node_key: skipped.node_key.clone(),
            reviewer: REVIEWER_AGY.to_string(),
            node_kind: ReviewAuditNodeKind::Specialist,
            label: label.to_string(),
            status: ReviewAuditRunStatus::Skipped,
            skip_reason: skipped.reason.clone(),
            ..Default::default()
        });
        edges.push(edge(
            NODE_KEY_PLANNER,
            &skipped.node_key,
            "skipped",
            "dashed",
        ));
    }

    GraphPatch { edges, upsert_runs }
}

/// Builds the retry execution target for one node using persisted `scope` and run rows.
pub fn build_retry_node_spec(
    scope: ReviewerScope,
    node_key: &str,
    existing_runs: &[ReviewAuditRun],
) -> Result<RetryNodeTarget, String> {
    let clean = node_key.trim();
    if clean == NODE_KEY_SYNTHESIZER {
        if !scope.includes_agy() {
            return Err("synthesizer retry is not available for codex-only audits".to_string());
        }
        return Ok(RetryNodeTarget::Synthesizer);
    }
    if clean == NODE_KEY_GATE || clean == NODE_KEY_PLANNER {
        return Err(format!("node {clean:?} cannot be retried directly"));
    }
    let Some(existing) = existing_runs.iter().find(|r| r.node_key == clean) else {
        return Err(format!("audit node {clean:?} not found"));
    };
    if clean == NODE_KEY_CODEX_FULL {
        if !scope.includes_codex() {
            return Err("codex:full is not enabled for this audit".to_string());
        }
        return Ok(RetryNodeTarget::Reviewer {
            spec: Box::new(codex_full_node_spec()),
            prior_session_id: existing.session_id.clone(),
        });
    }
    if !scope.includes_agy() {
        return Err(format!(
            "node {clean:?} is not enabled for codex-only audits"
        ));
    }
    if clean == NODE_KEY_AGY_GENERAL {
        return Ok(RetryNodeTarget::Reviewer {
            spec: Box::new(agy_general_node_spec()),
            prior_session_id: existing.session_id.clone(),
        });
    }
    if let Some(lens_spec) = lookup_specialist_lens(clean) {
        return Ok(RetryNodeTarget::Reviewer {
            spec: Box::new(NodeSpec {
                node_key: lens_spec.node_key.to_string(),
                reviewer: REVIEWER_AGY.to_string(),
                lens: lens_spec.lens.to_string(),
                label: if existing.label.trim().is_empty() {
                    lens_spec.label.to_string()
                } else {
                    existing.label.clone()
                },
                model: if existing.model.trim().is_empty() {
                    lens_spec.default_model.to_string()
                } else {
                    existing.model.clone()
                },
                reasoning_effort: if existing.reasoning_effort.trim().is_empty() {
                    lens_spec.default_effort.to_string()
                } else {
                    existing.reasoning_effort.clone()
                },
                focus_md: existing.focus_md.clone(),
                target_bundles: existing.target_bundles.clone(),
                assigned_skills: existing.assigned_skills.clone(),
                enable_subagents: false,
                codex_profile: String::new(),
            }),
            prior_session_id: existing.session_id.clone(),
        });
    }
    Err(format!("unsupported retry node {clean:?}"))
}

/// Returns the immutable `NodeSpec` for `codex:full`.
pub fn codex_full_node_spec() -> NodeSpec {
    NodeSpec {
        node_key: NODE_KEY_CODEX_FULL.to_string(),
        reviewer: REVIEWER_CODEX.to_string(),
        lens: REVIEWER_CODEX.to_string(),
        label: "Codex Full".to_string(),
        model: MODEL_CODEX_ASTRA.to_string(),
        reasoning_effort: EFFORT_ULTRA.to_string(),
        focus_md: String::new(),
        target_bundles: Vec::new(),
        assigned_skills: Vec::new(),
        enable_subagents: true,
        codex_profile: CODEX_PROFILE_ULTRA.to_string(),
    }
}

/// Returns the immutable `NodeSpec` for `agy:general`.
pub fn agy_general_node_spec() -> NodeSpec {
    NodeSpec {
        node_key: NODE_KEY_AGY_GENERAL.to_string(),
        reviewer: REVIEWER_AGY.to_string(),
        lens: String::new(),
        label: "Agy General".to_string(),
        model: MODEL_GEMINI_HELIUM_XHIGH.to_string(),
        reasoning_effort: EFFORT_XHIGH.to_string(),
        focus_md: String::new(),
        target_bundles: Vec::new(),
        assigned_skills: Vec::new(),
        enable_subagents: false,
        codex_profile: String::new(),
    }
}

/// Converts a validated selected lens into an executable `NodeSpec`.
pub fn specialist_node_spec(planned: &AuditPlanSelected) -> NodeSpec {
    let label = lookup_specialist_lens(&planned.lens)
        .map(|spec| spec.label)
        .unwrap_or(planned.lens.as_str());
    NodeSpec {
        node_key: planned.node_key.clone(),
        reviewer: REVIEWER_AGY.to_string(),
        lens: planned.lens.clone(),
        label: label.to_string(),
        model: planned.model.clone(),
        reasoning_effort: planned.reasoning_effort.clone(),
        focus_md: format_focus_md(&planned.focus_bullets),
        target_bundles: planned.target_bundles.clone(),
        assigned_skills: planned.assigned_skills.clone(),
        enable_subagents: false,
        codex_profile: String::new(),
    }
}

/// Returns the skill-scoping lens slug for a graph node key.
pub fn lens_slug_for_node_key(node_key: &str) -> String {
    let clean = node_key.trim().to_ascii_lowercase();
    if clean == NODE_KEY_CODEX_FULL || clean == REVIEWER_CODEX || clean.starts_with("codex:") {
        return REVIEWER_CODEX.to_string();
    }
    if let Some(lens) = clean.strip_prefix("agy:") {
        if lens == "general" {
            return String::new();
        }
        return lens.to_string();
    }
    String::new()
}

/// Returns the reviewer queue slug (`agy` or `codex`) for a graph node key.
pub fn node_queue_reviewer(node_key: &str, fallback_reviewer: &str) -> &'static str {
    let clean = node_key.trim().to_ascii_lowercase();
    if clean == REVIEWER_CODEX || clean.starts_with("codex:") {
        return REVIEWER_CODEX;
    }
    if clean == REVIEWER_AGY
        || clean.starts_with("agy:")
        || clean == NODE_KEY_PLANNER
        || clean == NODE_KEY_SYNTHESIZER
    {
        return REVIEWER_AGY;
    }
    if fallback_reviewer
        .trim()
        .eq_ignore_ascii_case(REVIEWER_CODEX)
    {
        return REVIEWER_CODEX;
    }
    REVIEWER_AGY
}

/// Returns the Temporal task queue name for a graph node key.
pub fn node_queue_name(node_key: &str, fallback_reviewer: &str) -> &'static str {
    if node_queue_reviewer(node_key, fallback_reviewer) == REVIEWER_CODEX {
        CODEX_QUEUE
    } else {
        AGY_QUEUE
    }
}

fn seed_from_spec(
    spec: &NodeSpec,
    node_kind: ReviewAuditNodeKind,
    status: ReviewAuditRunStatus,
) -> AuditRunSeed {
    AuditRunSeed {
        node_key: spec.node_key.clone(),
        reviewer: spec.reviewer.clone(),
        node_kind,
        label: spec.label.clone(),
        model: spec.model.clone(),
        reasoning_effort: spec.reasoning_effort.clone(),
        focus_md: spec.focus_md.clone(),
        target_bundles: spec.target_bundles.clone(),
        assigned_skills: spec.assigned_skills.clone(),
        status,
        ..Default::default()
    }
}

fn planner_seed(status: ReviewAuditRunStatus, skip_reason: &str) -> AuditRunSeed {
    AuditRunSeed {
        node_key: NODE_KEY_PLANNER.to_string(),
        reviewer: REVIEWER_AGY.to_string(),
        node_kind: ReviewAuditNodeKind::Planner,
        label: "Planner".to_string(),
        model: MODEL_GEMINI_NEON_HIGH.to_string(),
        reasoning_effort: EFFORT_HIGH.to_string(),
        status,
        skip_reason: skip_reason.to_string(),
        ..Default::default()
    }
}

fn synthesizer_seed() -> AuditRunSeed {
    AuditRunSeed {
        node_key: NODE_KEY_SYNTHESIZER.to_string(),
        reviewer: REVIEWER_AGY.to_string(),
        node_kind: ReviewAuditNodeKind::Synthesizer,
        label: "Synthesizer".to_string(),
        model: MODEL_GEMINI_HELIUM_MEDIUM.to_string(),
        reasoning_effort: EFFORT_MEDIUM.to_string(),
        status: ReviewAuditRunStatus::Queued,
        ..Default::default()
    }
}

fn edge(from: &str, to: &str, label: &str, style: &str) -> ReviewAuditGraphEdge {
    ReviewAuditGraphEdge {
        from_node: from.to_string(),
        to_node: to.to_string(),
        label: label.to_string(),
        style: style.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_only_topology_excludes_planner_and_synthesizer_and_blocks_synth_retry() {
        let init = initial_graph(ReviewerScope::CodexOnly);
        let keys: Vec<&str> = init.runs.iter().map(|r| r.node_key.as_str()).collect();
        assert_eq!(keys, vec![NODE_KEY_GATE, NODE_KEY_CODEX_FULL]);
        let gate = AuditGateResult {
            non_doc_files: 5,
            changed_lines: 200,
            tiny_diff: false,
            ..Default::default()
        };
        let patched = gate_patch(ReviewerScope::CodexOnly, &gate);
        assert!(patched.edges.iter().all(|e| e.to_node != NODE_KEY_PLANNER));
        assert!(
            patched
                .edges
                .iter()
                .all(|e| e.to_node != NODE_KEY_SYNTHESIZER)
        );
        assert!(
            build_retry_node_spec(ReviewerScope::CodexOnly, NODE_KEY_SYNTHESIZER, &[]).is_err()
        );
    }

    #[test]
    fn both_and_agy_only_cover_tiny_diff_and_specialist_branches() {
        assert_eq!(
            branch_for(ReviewerScope::Both, true),
            ExecutionBranch::TinyDiff {
                include_codex: true
            }
        );
        assert_eq!(
            branch_for(ReviewerScope::AgyOnly, false),
            ExecutionBranch::SpecialistGraph {
                include_codex: false
            }
        );
        let init = initial_graph(ReviewerScope::Both);
        assert!(init.runs.iter().any(|r| r.node_key == NODE_KEY_SYNTHESIZER));
        assert!(init.runs.iter().any(|r| r.node_key == NODE_KEY_CODEX_FULL));
        assert_eq!(node_queue_name(NODE_KEY_CODEX_FULL, ""), CODEX_QUEUE);
        assert_eq!(node_queue_name(NODE_KEY_SYNTHESIZER, ""), AGY_QUEUE);
        assert!(build_retry_node_spec(ReviewerScope::Both, NODE_KEY_SYNTHESIZER, &[]).is_ok());
    }
}
