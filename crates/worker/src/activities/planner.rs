//! Thin Stage 1 planner adapter invoking `execute_cli_activity`.

use krakozhia_artifacts::ArtifactKey;
use krakozhia_protocol::audit::{AuditPlan, AuditPlanSelected, AuditPlanSkipped};
use krakozhia_protocol::temporal::{AuditManifest, PlannerActivityInput, WorkerActivityOutcome};
use krakozhia_review_graph::{
    AuditGateResult, MODEL_GEMINI_NEON_HIGH, NODE_KEY_PLANNER, build_planner_prompt,
    planner_output_schema_json,
};
use serde::Deserialize;
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use super::executor::{CliActivitySpec, EncodedNodeOutput, execute_cli_activity};
use crate::cli::decode_structured_json;
use crate::config::ReviewerKind;
use crate::progress::ActivityRuntime;

const DEFAULT_PLANNER_MAX_ATTEMPTS: u32 = 2;

#[derive(Deserialize)]
struct RawPlannerSelected {
    lens: String,
    node_key: String,
    #[serde(default)]
    focus_bullets: Vec<String>,
    #[serde(default)]
    target_bundles: Vec<String>,
    #[serde(default)]
    assigned_skills: Vec<String>,
}

#[derive(Deserialize)]
struct RawPlannerOutput {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    selected: Vec<RawPlannerSelected>,
    #[serde(default)]
    skipped: Vec<AuditPlanSkipped>,
}

impl From<RawPlannerOutput> for AuditPlan {
    fn from(raw: RawPlannerOutput) -> Self {
        Self {
            tiny_diff: false,
            planner_used_fallback: false,
            summary: raw.summary,
            selected: raw
                .selected
                .into_iter()
                .map(|item| AuditPlanSelected {
                    lens: item.lens,
                    node_key: item.node_key,
                    model: String::new(),
                    reasoning_effort: String::new(),
                    focus_bullets: item.focus_bullets,
                    target_bundles: item.target_bundles,
                    assigned_skills: item.assigned_skills,
                })
                .collect(),
            skipped: raw.skipped,
        }
    }
}

/// Runs the Stage 1 planner activity on `agy`.
pub async fn run_planner<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: PlannerActivityInput,
) -> Result<WorkerActivityOutcome, ActivityError> {
    let gate_key = ArtifactKey::parse(&input.gate_key)
        .map_err(|err| ActivityError::from(std::io::Error::other(err.to_string())))?;
    let gate: AuditGateResult = state
        .artifacts
        .get_json(&gate_key)
        .await
        .map_err(|err| ActivityError::from(std::io::Error::other(err.to_string())))?;
    let skills = match ArtifactKey::parse(&input.manifest_key) {
        Ok(key) => state
            .artifacts
            .get_json::<AuditManifest>(&key)
            .await
            .map(|m| m.skills)
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let model = if input.model.trim().is_empty() {
        MODEL_GEMINI_NEON_HIGH
    } else {
        input.model.trim()
    };

    let spec = CliActivitySpec {
        audit_id: &input.audit_id,
        node_key: NODE_KEY_PLANNER,
        kind: ReviewerKind::Agy,
        manifest_key: &input.manifest_key,
        model,
        reasoning_effort: "",
        codex_profile: "",
        enable_subagents: false,
        prior_session_id: "",
        schema_json: planner_output_schema_json(),
        schema_filename: "planner_schema.json",
        initial_stage: "Planning specialist graph",
        default_max_attempts: DEFAULT_PLANNER_MAX_ATTEMPTS,
        mode: input.mode,
        base_revision: input.base_revision,
        extra_file: None,
        skills,
        host_home_override: None,
    };

    execute_cli_activity(
        state,
        rt,
        spec,
        move |manifest, prompt_input, _ws| {
            build_planner_prompt(
                prompt_input,
                &gate.bundles,
                &manifest.skills,
                gate.docs_only,
                gate.non_doc_files,
                gate.changed_lines,
            )
        },
        |raw_text| {
            let parsed: RawPlannerOutput =
                decode_structured_json(raw_text).map_err(|e| format!("{e}: {raw_text}"))?;
            let plan: AuditPlan = parsed.into();
            serde_json::to_vec(&plan)
                .map(|json_bytes| EncodedNodeOutput { json_bytes })
                .map_err(|e| e.to_string())
        },
    )
    .await
}
