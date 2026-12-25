//! Deterministic Review Graph bundling, gating, anchors, prompts, and strict JSON schemas.

mod anchors;
mod bundles;
mod gate;
mod lenses;
mod plan;
mod prompts;
mod schemas;
mod synthesis;

pub use anchors::verify_and_normalize_finding_on_disk;
pub use bundles::{build_review_file_bundles, render_review_bundles_md};
pub use gate::evaluate_gate_with_bundles;
pub use plan::{build_deterministic_fallback_steps, format_focus_md, validate_plan_to_steps};
pub use prompts::{
    AuditPromptInput, build_audit_prompt, build_planner_prompt, build_specialist_audit_prompt,
    build_synthesizer_prompt, render_prior_triage_md,
};
pub use schemas::{
    planner_output_schema_json, review_audit_output_schema_json, synthesizer_output_schema_json,
};
pub use synthesis::flatten_duplicate_edges;
