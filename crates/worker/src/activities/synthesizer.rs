//! Thin Stage 2 synthesizer adapter invoking `execute_cli_activity`.

use std::collections::HashSet;

use krakozhia_artifacts::ArtifactKey;
use krakozhia_protocol::audit::SynthesizerOutput;
use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::temporal::{
    AuditManifest, SynthesizerActivityInput, WorkerActivityOutcome,
};
use krakozhia_review_graph::{
    MODEL_GEMINI_HELIUM_MEDIUM, NODE_KEY_SYNTHESIZER, build_synthesizer_prompt,
    synthesizer_output_schema_json,
};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use super::executor::{CliActivitySpec, EncodedNodeOutput, execute_cli_activity};
use crate::cli::decode_structured_json;
use crate::config::ReviewerKind;
use crate::progress::ActivityRuntime;

const DEFAULT_SYNTH_MAX_ATTEMPTS: u32 = 2;

/// Runs the Stage 2 synthesizer activity on `agy`.
pub async fn run_synthesizer<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: SynthesizerActivityInput,
) -> Result<WorkerActivityOutcome, ActivityError> {
    let raw_key = ArtifactKey::parse(&input.raw_findings_key)
        .map_err(|err| ActivityError::from(std::io::Error::other(err.to_string())))?;
    let findings: Vec<ReviewFinding> = state
        .artifacts
        .get_json(&raw_key)
        .await
        .map_err(|err| ActivityError::from(std::io::Error::other(err.to_string())))?;
    let valid_ids: HashSet<i64> = findings.iter().map(|f| f.id).collect();
    let finding_count = findings.len();
    let raw_json = serde_json::to_vec_pretty(&findings)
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
        MODEL_GEMINI_HELIUM_MEDIUM
    } else {
        input.model.trim()
    };

    let spec = CliActivitySpec {
        audit_id: &input.audit_id,
        node_key: NODE_KEY_SYNTHESIZER,
        kind: ReviewerKind::Agy,
        manifest_key: &input.manifest_key,
        model,
        reasoning_effort: "",
        codex_profile: "",
        enable_subagents: false,
        prior_session_id: "",
        schema_json: synthesizer_output_schema_json(),
        schema_filename: "synthesizer_schema.json",
        initial_stage: "Synthesizing raw findings",
        default_max_attempts: DEFAULT_SYNTH_MAX_ATTEMPTS,
        mode: input.mode,
        base_revision: input.base_revision,
        extra_file: Some(("RAW_FINDINGS.json".to_string(), raw_json)),
        skills,
        host_home_override: None,
    };

    execute_cli_activity(
        state,
        rt,
        spec,
        move |_manifest, prompt_input, ws| {
            let raw_path = ws.job_dir.join("RAW_FINDINGS.json");
            build_synthesizer_prompt(prompt_input, &raw_path, finding_count)
        },
        move |raw_text| {
            let mut output: SynthesizerOutput =
                decode_structured_json(raw_text).map_err(|e| format!("{e}: {raw_text}"))?;
            validate_ids(&output, &valid_ids)?;
            output.failed_message.clear();
            serde_json::to_vec(&output)
                .map(|json_bytes| EncodedNodeOutput { json_bytes })
                .map_err(|e| e.to_string())
        },
    )
    .await
}

fn validate_ids(synth: &SynthesizerOutput, valid_ids: &HashSet<i64>) -> Result<(), String> {
    for cluster in &synth.clusters {
        if !valid_ids.contains(&cluster.canonical_finding_id) {
            return Err(format!(
                "synthesizer returned unknown canonical_finding_id {}",
                cluster.canonical_finding_id
            ));
        }
        for dup_id in &cluster.duplicate_ids {
            if !valid_ids.contains(dup_id) {
                return Err(format!(
                    "synthesizer returned unknown duplicate_id {dup_id}"
                ));
            }
        }
    }
    for dismissal in &synth.dismissals {
        if !valid_ids.contains(&dismissal.finding_id) {
            return Err(format!(
                "synthesizer returned unknown dismissal finding_id {}",
                dismissal.finding_id
            ));
        }
    }
    Ok(())
}
