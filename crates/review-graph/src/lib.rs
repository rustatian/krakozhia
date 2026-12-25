//! Deterministic Review Graph bundling, gating, anchors, prompts, and strict JSON schemas.

pub mod anchors;
pub mod bundles;
pub mod gate;
pub mod lenses;
pub mod plan;
pub mod prompts;
pub mod schemas;
pub mod synthesis;

pub use anchors::{
    normalize_code_references, normalize_review_path, verify_and_normalize_finding_on_disk,
};
pub use bundles::{
    MAX_FILES_PER_BUNDLE, ReviewBundles, ReviewFileBundle, SkippedReviewFile,
    build_review_file_bundles, bundle_id, clean_posix_path, render_review_bundles_md,
};
pub use gate::{
    DiffClassification, MAX_MYERS_EDIT_DISTANCE, TINY_DIFF_MAX_CHANGED_LINES,
    TINY_DIFF_MAX_NON_DOC_FILES, classify_diff, evaluate_gate, evaluate_gate_with_bundles,
    is_doc_or_config_path, myers_edit_distance_capped,
};
pub use lenses::{
    AUDIT_REVIEW_RULES, MAX_ACTIVE_SPECIALIST_LENSES, PLANNER_RULES, SPECIALIST_LENS_CATALOG,
    SPECIALIST_REVIEW_RULES, SYNTHESIZER_RULES, SpecialistLensSpec, spec_for_lens,
};
pub use plan::{
    MAX_FOCUS_BULLETS_PER_LENS, ValidatedPlan, build_deterministic_fallback_steps, format_focus_md,
    validate_plan_to_steps,
};
pub use prompts::{
    AuditPromptInput, build_audit_prompt, build_planner_prompt, build_specialist_audit_prompt,
    build_synthesizer_prompt, render_prior_triage_md,
};
pub use schemas::{
    planner_output_schema_json, review_audit_output_schema_json, synthesizer_output_schema_json,
};
pub use synthesis::{SanitizedSynthesis, flatten_duplicate_edges, sanitize_synthesis_output};
