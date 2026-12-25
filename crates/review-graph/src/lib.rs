//! Deterministic Review Graph topology, bundling, gating, prompts, and strict JSON schemas.

pub mod bundles;
pub mod gate;
pub mod lenses;
pub mod plan;
pub mod prompts;
pub mod schemas;
pub mod synthesis;
pub mod topology;

pub use bundles::{
    MAX_FILES_PER_BUNDLE, ReviewBundles, ReviewFileBundle, SkippedReviewFile,
    build_review_file_bundles, bundle_id, clean_posix_path, render_review_bundles_md,
};
pub use gate::{
    AuditGateResult, AuditSkillCandidate, DiffClassification, MAX_MYERS_EDIT_DISTANCE,
    TINY_DIFF_MAX_CHANGED_LINES, TINY_DIFF_MAX_NON_DOC_FILES, classify_diff, evaluate_gate,
    is_doc_or_config_path, myers_edit_distance_capped,
};
pub use lenses::{
    AUDIT_REVIEW_RULES, CODEX_PROFILE_ULTRA, EFFORT_HIGH, EFFORT_MEDIUM, EFFORT_ULTRA,
    EFFORT_XHIGH, LENS_CORRECTNESS_SECURITY, LENS_INFRA_OPS, LENS_PERFORMANCE_SYSTEMS,
    LENS_STANDARDS_SIMPLIFICATION, LENS_TESTS_VERIFICATION, MAX_ACTIVE_SPECIALIST_LENSES,
    MODEL_CODEX_ASTRA, MODEL_GEMINI_HELIUM_MEDIUM, MODEL_GEMINI_HELIUM_XHIGH,
    MODEL_GEMINI_NEON_HIGH, PLANNER_RULES, SPECIALIST_LENS_CATALOG, SPECIALIST_REVIEW_RULES,
    SYNTHESIZER_RULES, SpecialistLensSpec, lookup_specialist_lens,
};
pub use plan::{
    MAX_FOCUS_BULLETS_PER_LENS, build_deterministic_fallback_plan, format_focus_md,
    validate_audit_plan,
};
pub use prompts::{
    AuditPromptInput, build_audit_prompt, build_planner_prompt, build_specialist_audit_prompt,
    build_synthesizer_prompt, render_prior_triage_md,
};
pub use schemas::{
    planner_output_schema_json, review_audit_output_schema_json, synthesizer_output_schema_json,
};
pub use synthesis::{SanitizedSynthesis, flatten_duplicate_edges, sanitize_synthesis_output};
pub use topology::{
    ExecutionBranch, GraphPatch, InitialGraph, NODE_KEY_AGY_GENERAL, NODE_KEY_CODEX_FULL,
    NODE_KEY_GATE, NODE_KEY_PLANNER, NODE_KEY_SYNTHESIZER, PlannerRunMeta, REVIEWER_AGY,
    REVIEWER_CODEX, RetryNodeTarget, agy_general_node_spec, branch_for, build_retry_node_spec,
    codex_full_node_spec, gate_patch, initial_graph, lens_slug_for_node_key, node_queue_name,
    node_queue_reviewer, plan_patch, specialist_node_spec,
};
