//! Review Graph lens catalog, diff classification, plan validation, and edge builders.

use std::collections::{BTreeMap, BTreeSet};

use krakozhia_api::types::{
    AGY_QUEUE, AuditPlan, AuditPlanBundle, AuditPlanSelected, AuditPlanSkipped, CODEX_QUEUE,
    ReviewAuditGraphEdge,
};
use serde::{Deserialize, Serialize};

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

/// Specialist lens slug for correctness and security analysis.
pub const LENS_CORRECTNESS_SECURITY: &str = "correctness-security";
/// Specialist lens slug for standards and simplification analysis.
pub const LENS_STANDARDS_SIMPLIFICATION: &str = "standards-simplification";
/// Specialist lens slug for tests and verification analysis.
pub const LENS_TESTS_VERIFICATION: &str = "tests-verification";
/// Specialist lens slug for performance and systems analysis.
pub const LENS_PERFORMANCE_SYSTEMS: &str = "performance-systems";
/// Specialist lens slug for infrastructure and operations analysis.
pub const LENS_INFRA_OPS: &str = "infra-ops";

/// Default model assigned to the planner node.
pub const MODEL_GEMINI_NEON_HIGH: &str = "gemini-4-neon-high";
/// Default model assigned to `agy:general` and all specialist nodes.
pub const MODEL_GEMINI_HELIUM_XHIGH: &str = "gemini-helium-xhigh";
/// Default model assigned to the synthesizer node.
pub const MODEL_GEMINI_HELIUM_MEDIUM: &str = "gemini-helium-medium";
/// Default model assigned to `codex:full`.
pub const MODEL_CODEX_ASTRA: &str = "gpt-6.3-astra";

/// Reasoning effort for `codex:full`.
pub const EFFORT_ULTRA: &str = "ultra";
/// Reasoning effort for `agy:general` and specialist nodes.
pub const EFFORT_XHIGH: &str = "xhigh";
/// Reasoning effort for the planner node.
pub const EFFORT_HIGH: &str = "high";
/// Reasoning effort for the synthesizer node.
pub const EFFORT_MEDIUM: &str = "medium";

/// Default Codex profile for `codex:full`.
pub const CODEX_PROFILE_ULTRA: &str = "krakozhia-ultra";

/// Maximum non-documentation changed files eligible for the tiny-diff fast path.
pub const TINY_DIFF_MAX_NON_DOC_FILES: usize = 2;
/// Maximum changed lines eligible for the tiny-diff fast path.
pub const TINY_DIFF_MAX_CHANGED_LINES: usize = 60;
/// Maximum specialist lenses activated in one audit pass.
pub const MAX_ACTIVE_SPECIALIST_LENSES: usize = 4;
/// Maximum planner focus bullets kept per specialist lens.
pub const MAX_FOCUS_BULLETS_PER_LENS: usize = 6;
/// Edit-distance search cap for Myers O(ND) diff line counting.
pub const MAX_MYERS_EDIT_DISTANCE: usize = 256;

/// Definition of one fixed specialist lens in the Review Graph catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpecialistLensSpec {
    /// Lens slug identifier.
    pub lens: &'static str,
    /// Graph node key (`agy:<lens>`).
    pub node_key: &'static str,
    /// Human-readable lens label.
    pub label: &'static str,
    /// Default model identifier.
    pub default_model: &'static str,
    /// Default reasoning effort level.
    pub default_effort: &'static str,
    /// Focus guidance rules referencing `IMPACT.md`.
    pub focus_rules_with_impact_md: &'static str,
    /// Focus guidance rules without naming `IMPACT.md`.
    pub focus_rules_default: &'static str,
    /// Concise activation trigger description.
    pub default_trigger: &'static str,
}

/// Fixed catalog of all 5 specialist review lenses.
pub const SPECIALIST_LENS_CATALOG: &[SpecialistLensSpec] = &[
    SpecialistLensSpec {
        lens: LENS_CORRECTNESS_SECURITY,
        node_key: "agy:correctness-security",
        label: "Correctness & Security",
        default_model: MODEL_GEMINI_HELIUM_XHIGH,
        default_effort: EFFORT_XHIGH,
        focus_rules_with_impact_md: "Focus strictly on logic bugs, concurrency races, state and data safety, authentication and secret handling, injection, unsafe/FFI soundness, and Kubernetes Pod Security Standards. Inspect IMPACT.md callers, route consumers, and SQL readers/writers for broken contracts or unsafe assumptions.",
        focus_rules_default: "Focus strictly on logic bugs, concurrency races, state and data safety, authentication and secret handling, injection, unsafe/FFI soundness, and Kubernetes Pod Security Standards. Inspect callers, route consumers, and SQL readers/writers when available.",
        default_trigger: "Active on code or security-relevant infra diffs.",
    },
    SpecialistLensSpec {
        lens: LENS_STANDARDS_SIMPLIFICATION,
        node_key: "agy:standards-simplification",
        label: "Standards & Simplification",
        default_model: MODEL_GEMINI_HELIUM_XHIGH,
        default_effort: EFFORT_XHIGH,
        focus_rules_with_impact_md: "Focus strictly on Go/Rust/Swift idioms, dead code, unused helpers, unnecessary wrappers, overengineering, net-less-code simplification, and compliance with active review skills. Inspect IMPACT.md untouched callers before flagging unused exports, types, constants, or parameters.",
        focus_rules_default: "Focus strictly on Go/Rust/Swift idioms, dead code, unused helpers, unnecessary wrappers, overengineering, net-less-code simplification, and compliance with active review skills. Inspect untouched callers before flagging unused exports, types, constants, or parameters.",
        default_trigger: "Active on non-trivial code diffs.",
    },
    SpecialistLensSpec {
        lens: LENS_TESTS_VERIFICATION,
        node_key: "agy:tests-verification",
        label: "Tests & Verification",
        default_model: MODEL_GEMINI_HELIUM_XHIGH,
        default_effort: EFFORT_XHIGH,
        focus_rules_with_impact_md: "Focus strictly on dead tests, trivial smoke tests, tautological or mock-only tests, missing edge cases, race/flaky/Windows traps, and accuracy of documented commands and claims. Inspect untouched unit and E2E tests listed in IMPACT.md for broken assertions or outdated contracts.",
        focus_rules_default: "Focus strictly on dead tests, trivial smoke tests, tautological or mock-only tests, missing edge cases, race/flaky/Windows traps, and accuracy of documented commands and claims. Inspect untouched unit and E2E tests for broken assertions or outdated contracts.",
        default_trigger: "Active when test files or behavior-changing code changes.",
    },
    SpecialistLensSpec {
        lens: LENS_PERFORMANCE_SYSTEMS,
        node_key: "agy:performance-systems",
        label: "Performance & Systems",
        default_model: MODEL_GEMINI_HELIUM_XHIGH,
        default_effort: EFFORT_XHIGH,
        focus_rules_with_impact_md: "Focus strictly on C/Rust hot paths, CPU cache layout, locking and allocation overhead, unbounded loops or buffers, and SQL query plans or index usage. Inspect IMPACT.md callers, route consumers, and SQL readers/writers for hidden query or hot-path regressions.",
        focus_rules_default: "Focus strictly on C/Rust hot paths, CPU cache layout, locking and allocation overhead, unbounded loops or buffers, and SQL query plans or index usage. Inspect callers, route consumers, and SQL readers/writers for hidden query or hot-path regressions.",
        default_trigger: "Conditional on C/Rust/SQL hot-path or store changes.",
    },
    SpecialistLensSpec {
        lens: LENS_INFRA_OPS,
        node_key: "agy:infra-ops",
        label: "Infra & Ops",
        default_model: MODEL_GEMINI_HELIUM_XHIGH,
        default_effort: EFFORT_XHIGH,
        focus_rules_with_impact_md: "Focus strictly on Kubernetes manifests, Helm charts, ArgoCD/GitOps config, Talos configs, GitHub Actions workflows, PromQL alerts, and Dockerfiles. Inspect IMPACT.md callers, route consumers, and SQL readers/writers for deployment, queue, or schema mismatches.",
        focus_rules_default: "Focus strictly on Kubernetes manifests, Helm charts, ArgoCD/GitOps config, Talos configs, GitHub Actions workflows, PromQL alerts, and Dockerfiles. Inspect callers, route consumers, and SQL readers/writers for deployment, queue, or schema mismatches.",
        default_trigger: "Conditional on infra, CI, or Dockerfile changes.",
    },
];

/// Compact metadata for one eligible database-backed review skill.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditSkillCandidate {
    /// Skill slug name.
    pub name: String,
    /// Short skill description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Normalized language filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// Normalized path glob filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_patterns: Vec<String>,
    /// Allowed specialist lens slugs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lenses: Vec<String>,
}

/// Deterministic Stage 0 diff classification result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffClassification {
    /// True when changed files exist and none are code files.
    pub docs_only: bool,
    /// True when the diff fits within tiny-diff thresholds.
    pub tiny_diff: bool,
}

/// Stage 0 deterministic gate output passed to planning and workflow routing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditGateResult {
    /// Count of non-documentation changed files.
    #[serde(default)]
    pub non_doc_files: i32,
    /// Total changed lines measured by Stage 0.
    #[serde(default)]
    pub changed_lines: i32,
    /// True when changed files exist and all are docs or config files.
    #[serde(default)]
    pub docs_only: bool,
    /// True when Stage 0 selected the tiny-diff fast path.
    #[serde(default)]
    pub tiny_diff: bool,
    /// Deterministic file review bundles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundles: Vec<AuditPlanBundle>,
    /// Eligible database-backed review skills.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_skills: Vec<AuditSkillCandidate>,
    /// Sorted unique touched repository-relative file paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_paths: Vec<String>,
    /// Sorted unique normalized languages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// True when the audited revision carries a non-empty `impact_md` report.
    #[serde(default)]
    pub impact_md_present: bool,
}

/// Immutable execution settings for one reviewer or specialist node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSpec {
    /// Graph node key.
    pub node_key: String,
    /// Reviewer queue target slug (`agy` or `codex`).
    pub reviewer: String,
    /// Specialist lens slug when applicable.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lens: String,
    /// Display label.
    pub label: String,
    /// Model identifier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Reasoning effort level.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_effort: String,
    /// Planner focus instructions Markdown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub focus_md: String,
    /// Assigned diff bundle IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_bundles: Vec<String>,
    /// Assigned review skill names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assigned_skills: Vec<String>,
    /// Enables subagent execution for supported reviewers.
    #[serde(default)]
    pub enable_subagents: bool,
    /// Optional Codex profile name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub codex_profile: String,
}

/// Resolves a specialist lens specification by lens slug or `agy:<lens>` node key.
pub fn lookup_specialist_lens(raw: &str) -> Option<&'static SpecialistLensSpec> {
    let clean = raw.trim().to_ascii_lowercase();
    let slug = clean.strip_prefix("agy:").unwrap_or(&clean);
    SPECIALIST_LENS_CATALOG
        .iter()
        .find(|spec| spec.lens == slug)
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

/// Classifies a diff as docs-only and/or tiny based on Stage 0 counts.
pub fn classify_diff(
    non_doc_files: usize,
    changed_lines: usize,
    touched_file_count: usize,
) -> DiffClassification {
    DiffClassification {
        docs_only: touched_file_count > 0 && non_doc_files == 0,
        tiny_diff: non_doc_files <= TINY_DIFF_MAX_NON_DOC_FILES
            && changed_lines <= TINY_DIFF_MAX_CHANGED_LINES,
    }
}

/// Computes bounded Myers O(ND) line edit distance capped at 256, falling back to `n + m`.
pub fn myers_edit_distance_capped(before: &str, after: &str) -> usize {
    let before_lines = split_non_empty_trailing_lines(before);
    let after_lines = split_non_empty_trailing_lines(after);

    let mut prefix = 0;
    while prefix < before_lines.len()
        && prefix < after_lines.len()
        && before_lines[prefix] == after_lines[prefix]
    {
        prefix += 1;
    }

    let before_rem = before_lines.len() - prefix;
    let after_rem = after_lines.len() - prefix;
    let mut suffix = 0;
    while suffix < before_rem
        && suffix < after_rem
        && before_lines[before_lines.len() - 1 - suffix]
            == after_lines[after_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a = &before_lines[prefix..before_lines.len() - suffix];
    let b = &after_lines[prefix..after_lines.len() - suffix];
    let n = a.len();
    let m = b.len();
    if n == 0 || m == 0 {
        return n + m;
    }

    let max_d = MAX_MYERS_EDIT_DISTANCE.min(n + m);
    let offset = max_d as isize;
    let mut v = vec![0usize; 2 * max_d + 1];

    for d in 0..=max_d {
        let d_isize = d as isize;
        let mut k = -d_isize;
        while k <= d_isize {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_isize || (k != d_isize && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                return d;
            }
            k += 2;
        }
    }

    n + m
}

fn split_non_empty_trailing_lines(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let stripped = content.strip_suffix('\n').unwrap_or(content);
    stripped.split('\n').collect()
}

/// Sanitizes a planner output against the fixed lens catalog, models, bundles, and candidate skills.
pub fn validate_audit_plan(raw: &AuditPlan, gate: &AuditGateResult) -> Result<AuditPlan, String> {
    let valid_bundles: BTreeSet<&str> = gate.bundles.iter().map(|b| b.id.as_str()).collect();
    let skill_lenses: BTreeMap<&str, &[String]> = gate
        .candidate_skills
        .iter()
        .map(|sk| (sk.name.as_str(), sk.lenses.as_slice()))
        .collect();

    let mut skip_reasons: BTreeMap<&'static str, String> = BTreeMap::new();
    for entry in &raw.skipped {
        let key = non_empty_or(&entry.lens, &entry.node_key);
        if let Some(spec) = lookup_specialist_lens(key) {
            let reason = entry.reason.trim();
            if !reason.is_empty() {
                skip_reasons.insert(spec.lens, reason.to_string());
            }
        }
    }

    let mut selected_set: BTreeSet<&'static str> = BTreeSet::new();
    let mut selected = Vec::with_capacity(raw.selected.len().min(MAX_ACTIVE_SPECIALIST_LENSES));

    for item in &raw.selected {
        let key = non_empty_or(&item.lens, &item.node_key);
        let Some(spec) = lookup_specialist_lens(key) else {
            continue;
        };
        if selected_set.contains(spec.lens) {
            continue;
        }
        if gate.docs_only
            && (spec.lens == LENS_TESTS_VERIFICATION || spec.lens == LENS_PERFORMANCE_SYSTEMS)
        {
            skip_reasons.insert(spec.lens, "skipped on docs/config-only diff".to_string());
            continue;
        }
        if selected.len() >= MAX_ACTIVE_SPECIALIST_LENSES {
            skip_reasons.insert(
                spec.lens,
                "capped at 4 active specialist lenses".to_string(),
            );
            continue;
        }

        let focus_bullets = clean_strings_limit(&item.focus_bullets, MAX_FOCUS_BULLETS_PER_LENS);
        let target_bundles = filter_valid_bundles(&item.target_bundles, &valid_bundles);
        let assigned_skills =
            filter_valid_lens_skills(&item.assigned_skills, spec.lens, &skill_lenses);

        selected_set.insert(spec.lens);
        selected.push(AuditPlanSelected {
            lens: spec.lens.to_string(),
            node_key: spec.node_key.to_string(),
            model: spec.default_model.to_string(),
            reasoning_effort: spec.default_effort.to_string(),
            focus_bullets,
            target_bundles,
            assigned_skills,
        });
    }

    if selected.is_empty() {
        return Err("audit plan selected zero valid specialist lenses".to_string());
    }

    let skipped = SPECIALIST_LENS_CATALOG
        .iter()
        .filter(|spec| !selected_set.contains(spec.lens))
        .map(|spec| AuditPlanSkipped {
            lens: spec.lens.to_string(),
            node_key: spec.node_key.to_string(),
            reason: skip_reasons
                .get(spec.lens)
                .cloned()
                .unwrap_or_else(|| "not selected by planner".to_string()),
        })
        .collect();

    Ok(AuditPlan {
        tiny_diff: false,
        planner_used_fallback: false,
        summary: raw.summary.trim().to_string(),
        selected,
        skipped,
    })
}

/// Derives a deterministic rule-based specialist plan from Stage 0 gate metadata.
pub fn build_deterministic_fallback_plan(gate: &AuditGateResult, reason: &str) -> AuditPlan {
    let trimmed_reason = reason.trim();
    if gate.tiny_diff {
        return AuditPlan {
            tiny_diff: true,
            planner_used_fallback: false,
            summary: if trimmed_reason.is_empty() {
                "Tiny-diff fast path".to_string()
            } else {
                trimmed_reason.to_string()
            },
            selected: Vec::new(),
            skipped: Vec::new(),
        };
    }

    let bundles: Vec<String> = gate.bundles.iter().map(|b| b.id.clone()).collect();
    let has_infra = gate.touched_paths.iter().any(|p| is_infra_path(p));
    let has_perf = gate.touched_paths.iter().any(|p| is_perf_systems_path(p))
        || gate.languages.iter().any(|lang| {
            matches!(
                lang.trim().to_ascii_lowercase().as_str(),
                "c" | "cpp" | "rust" | "sql"
            )
        });

    let mut want = Vec::with_capacity(MAX_ACTIVE_SPECIALIST_LENSES);
    if gate.docs_only {
        want.push(LENS_STANDARDS_SIMPLIFICATION);
        if has_infra {
            want.push(LENS_INFRA_OPS);
        }
    } else {
        want.push(LENS_CORRECTNESS_SECURITY);
        want.push(LENS_STANDARDS_SIMPLIFICATION);
        if has_infra {
            want.push(LENS_INFRA_OPS);
        }
        if has_perf && want.len() < MAX_ACTIVE_SPECIALIST_LENSES {
            want.push(LENS_PERFORMANCE_SYSTEMS);
        }
        if want.len() < MAX_ACTIVE_SPECIALIST_LENSES {
            want.push(LENS_TESTS_VERIFICATION);
        }
    }

    let want_set: BTreeSet<&str> = want.iter().copied().collect();
    let mut selected = Vec::with_capacity(want.len());
    for lens in want {
        if let Some(spec) = lookup_specialist_lens(lens) {
            selected.push(AuditPlanSelected {
                lens: spec.lens.to_string(),
                node_key: spec.node_key.to_string(),
                model: spec.default_model.to_string(),
                reasoning_effort: spec.default_effort.to_string(),
                focus_bullets: Vec::new(),
                target_bundles: bundles.clone(),
                assigned_skills: default_skills_for_lens(&gate.candidate_skills, spec.lens),
            });
        }
    }

    let skipped = SPECIALIST_LENS_CATALOG
        .iter()
        .filter(|spec| !want_set.contains(spec.lens))
        .map(|spec| AuditPlanSkipped {
            lens: spec.lens.to_string(),
            node_key: spec.node_key.to_string(),
            reason: fallback_skip_reason(spec.lens, gate.docs_only, has_infra, has_perf)
                .to_string(),
        })
        .collect();

    let summary = if trimmed_reason.is_empty() {
        "Deterministic fallback plan".to_string()
    } else {
        format!("Deterministic fallback plan: {trimmed_reason}")
    };

    AuditPlan {
        tiny_diff: false,
        planner_used_fallback: true,
        summary,
        selected,
        skipped,
    }
}

fn fallback_skip_reason(
    lens: &str,
    docs_only: bool,
    has_infra: bool,
    has_perf: bool,
) -> &'static str {
    match lens {
        LENS_TESTS_VERIFICATION => {
            if docs_only {
                "skipped on docs/config-only diff"
            } else {
                "capped at 4 active specialist lenses"
            }
        }
        LENS_PERFORMANCE_SYSTEMS => {
            if docs_only {
                "skipped on docs/config-only diff"
            } else if !has_perf {
                "no C/Rust/SQL or store files changed"
            } else {
                "capped at 4 active specialist lenses"
            }
        }
        LENS_INFRA_OPS => {
            if !has_infra {
                "no infra, CI, or Dockerfile files changed"
            } else {
                "capped at 4 active specialist lenses"
            }
        }
        LENS_CORRECTNESS_SECURITY if docs_only => "docs/config-only diff",
        _ => "not selected",
    }
}

/// Builds deterministic directed edges for tiny-diff or standard Review Graph runs.
pub fn build_graph_edges(
    tiny_diff: bool,
    include_codex: bool,
    include_agy: bool,
    selected: &[AuditPlanSelected],
    skipped: &[AuditPlanSkipped],
) -> Vec<ReviewAuditGraphEdge> {
    let mut edges = Vec::new();
    if tiny_diff {
        if include_codex {
            edges.push(edge(NODE_KEY_GATE, NODE_KEY_CODEX_FULL, "full", ""));
            if include_agy {
                edges.push(edge(NODE_KEY_CODEX_FULL, NODE_KEY_SYNTHESIZER, "raw", ""));
            }
        }
        if include_agy {
            edges.push(edge(NODE_KEY_GATE, NODE_KEY_AGY_GENERAL, "tiny diff", ""));
            edges.push(edge(NODE_KEY_AGY_GENERAL, NODE_KEY_SYNTHESIZER, "raw", ""));
        }
        return edges;
    }

    if include_agy {
        edges.push(edge(NODE_KEY_GATE, NODE_KEY_PLANNER, "plan", ""));
    }
    if include_codex {
        edges.push(edge(NODE_KEY_GATE, NODE_KEY_CODEX_FULL, "full", ""));
    }
    if include_agy {
        for item in selected {
            edges.push(edge(NODE_KEY_PLANNER, &item.node_key, "lens", ""));
            edges.push(edge(&item.node_key, NODE_KEY_SYNTHESIZER, "raw", ""));
        }
        for item in skipped {
            edges.push(edge(NODE_KEY_PLANNER, &item.node_key, "skipped", "dashed"));
        }
        if include_codex {
            edges.push(edge(NODE_KEY_CODEX_FULL, NODE_KEY_SYNTHESIZER, "raw", ""));
        }
    }
    edges
}

fn edge(from: &str, to: &str, label: &str, style: &str) -> ReviewAuditGraphEdge {
    ReviewAuditGraphEdge {
        from_node: from.to_string(),
        to_node: to.to_string(),
        label: label.to_string(),
        style: style.to_string(),
    }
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

/// Formats planner focus bullets as a Markdown bullet list.
pub fn format_focus_md(bullets: &[String]) -> String {
    let cleaned = clean_strings_limit(bullets, MAX_FOCUS_BULLETS_PER_LENS);
    cleaned
        .iter()
        .map(|item| format!("- {item}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn non_empty_or<'a>(primary: &'a str, fallback: &'a str) -> &'a str {
    if primary.trim().is_empty() {
        fallback
    } else {
        primary
    }
}

fn clean_strings_limit(input: &[String], limit: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(input.len().min(limit));
    for raw in input {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push(trimmed.to_string());
        if limit > 0 && out.len() >= limit {
            break;
        }
    }
    out
}

fn filter_valid_bundles(requested: &[String], valid: &BTreeSet<&str>) -> Vec<String> {
    if requested.is_empty() || valid.is_empty() {
        return Vec::new();
    }
    let mut seen = BTreeSet::new();
    for raw in requested {
        let id = raw.trim().to_ascii_uppercase();
        if valid.contains(id.as_str()) {
            seen.insert(id);
        }
    }
    seen.into_iter().collect()
}

fn filter_valid_lens_skills(
    requested: &[String],
    lens: &str,
    skill_lenses: &BTreeMap<&str, &[String]>,
) -> Vec<String> {
    if requested.is_empty() || skill_lenses.is_empty() {
        return Vec::new();
    }
    let mut seen = BTreeSet::new();
    for raw in requested {
        let name = raw.trim();
        let Some(allowed) = skill_lenses.get(name) else {
            continue;
        };
        if allowed.is_empty() || allowed.iter().any(|item| item == lens) {
            seen.insert(name.to_string());
        }
    }
    seen.into_iter().collect()
}

fn default_skills_for_lens(candidates: &[AuditSkillCandidate], lens: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    for candidate in candidates {
        if candidate.lenses.is_empty() || candidate.lenses.iter().any(|item| item == lens) {
            seen.insert(candidate.name.clone());
        }
    }
    seen.into_iter().collect()
}

pub(crate) fn clean_posix_path(raw: &str) -> String {
    let normalized = raw.trim().replace('\\', "/");
    if normalized.is_empty() {
        return ".".to_string();
    }
    let rooted = normalized.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(&last) = stack.last()
                && last != ".."
            {
                stack.pop();
                continue;
            }
            if !rooted {
                stack.push("..");
            }
            continue;
        }
        stack.push(seg);
    }
    if stack.is_empty() {
        return if rooted {
            "/".to_string()
        } else {
            ".".to_string()
        };
    }
    let joined = stack.join("/");
    if rooted { format!("/{joined}") } else { joined }
}

pub(crate) fn is_doc_or_config_path(raw: &str) -> bool {
    let clean = clean_posix_path(raw).to_ascii_lowercase();
    let base = clean.rsplit_once('/').map_or(clean.as_str(), |(_, f)| f);
    if matches!(
        base,
        "license"
            | "license.md"
            | "notice"
            | "changelog"
            | "changelog.md"
            | ".gitignore"
            | ".editorconfig"
            | ".gitattributes"
    ) {
        return true;
    }
    let ext = base.rsplit_once('.').map_or("", |(_, e)| e);
    matches!(
        ext,
        "md" | "mdx" | "txt" | "rst" | "adoc" | "svg" | "png" | "jpg" | "jpeg" | "gif" | "webp"
    )
}

fn is_infra_path(raw: &str) -> bool {
    let p = clean_posix_path(raw).to_ascii_lowercase();
    let base = p.rsplit_once('/').map_or(p.as_str(), |(_, f)| f);
    if base == "dockerfile"
        || base.starts_with("dockerfile.")
        || base == "chart.yaml"
        || base == "kustomization.yaml"
        || base.starts_with("talconfig")
    {
        return true;
    }
    p.starts_with("k8s/")
        || p.starts_with("deploy/")
        || p.starts_with("helm/")
        || p.starts_with(".github/workflows/")
        || p.contains("/templates/")
        || p.contains("/talos/")
        || p.contains("prometheus")
        || p.contains("grafana")
}

fn is_perf_systems_path(raw: &str) -> bool {
    let p = clean_posix_path(raw).to_ascii_lowercase();
    let ext = p.rsplit_once('.').map_or("", |(_, e)| e);
    if matches!(ext, "c" | "h" | "cc" | "cpp" | "rs" | "sql") {
        return true;
    }
    p.starts_with("store/")
        || p.contains("/store/")
        || p.starts_with("migrations/")
        || p.contains("/migrations/")
}
