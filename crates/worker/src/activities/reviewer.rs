//! Thin reviewer and specialist node adapter invoking `execute_cli_activity`.

use std::collections::HashSet;

use krakozhia_artifacts::ArtifactKey;
use krakozhia_protocol::finding::RawFindingInput;
use krakozhia_protocol::temporal::{
    AuditManifest, AuditManifestSkill, ReviewerActivityInput, ReviewerAuditPayload,
    WorkerActivityOutcome,
};
use krakozhia_review_graph::{
    build_audit_prompt, build_specialist_audit_prompt, review_audit_output_schema_json,
};
use serde::Deserialize;
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use super::executor::{CliActivitySpec, EncodedNodeOutput, execute_cli_activity};
use crate::cli::decode_structured_json;
use crate::config::ReviewerKind;
use crate::progress::ActivityRuntime;

const DEFAULT_REVIEWER_MAX_ATTEMPTS: u32 = 3;

#[derive(Deserialize)]
struct RawReviewerPayload {
    #[serde(default)]
    summary_md: String,
    #[serde(default)]
    findings: Option<Vec<RawFindingInput>>,
}

/// Runs one full, general, or specialist reviewer activity.
pub async fn run_reviewer<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: ReviewerActivityInput,
) -> Result<WorkerActivityOutcome, ActivityError> {
    let kind = if input.spec.reviewer.eq_ignore_ascii_case("codex") {
        ReviewerKind::Codex
    } else {
        ReviewerKind::Agy
    };
    let manifest_skills = match ArtifactKey::parse(&input.manifest_key) {
        Ok(key) => state
            .artifacts
            .get_json::<AuditManifest>(&key)
            .await
            .map(|m| filter_skills(&m.skills, &input.spec.lens, &input.spec.assigned_skills))
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let lens = input.spec.lens.clone();
    let focus_md = input.spec.focus_md.clone();
    let target_bundles = input.spec.target_bundles.clone();
    let assigned_skills = input.spec.assigned_skills.clone();

    let spec = CliActivitySpec {
        audit_id: &input.audit_id,
        node_key: &input.spec.node_key,
        kind,
        manifest_key: &input.manifest_key,
        model: &input.spec.model,
        reasoning_effort: &input.spec.reasoning_effort,
        codex_profile: &input.spec.codex_profile,
        enable_subagents: input.spec.enable_subagents,
        prior_session_id: &input.prior_session_id,
        schema_json: review_audit_output_schema_json(),
        schema_filename: "review_schema.json",
        initial_stage: "Starting code review",
        default_max_attempts: DEFAULT_REVIEWER_MAX_ATTEMPTS,
        mode: input.mode,
        base_revision: input.base_revision,
        extra_file: None,
        skills: manifest_skills,
        host_home_override: None,
    };

    execute_cli_activity(
        state,
        rt,
        spec,
        move |_manifest, prompt_input, _ws| {
            if !lens.is_empty() && !lens.eq_ignore_ascii_case("codex") {
                build_specialist_audit_prompt(
                    prompt_input,
                    &lens,
                    &focus_md,
                    &target_bundles,
                    &assigned_skills,
                )
            } else {
                build_audit_prompt(prompt_input)
            }
        },
        |raw_text| {
            let parsed: RawReviewerPayload =
                decode_structured_json(raw_text).map_err(|e| format!("{e}: {raw_text}"))?;
            if parsed.summary_md.trim().is_empty() && parsed.findings.is_none() {
                return Err("reviewer returned incomplete audit payload".to_string());
            }
            let payload = ReviewerAuditPayload {
                summary_md: if parsed.summary_md.trim().is_empty() {
                    "Review completed.".to_string()
                } else {
                    parsed.summary_md.trim().to_string()
                },
                findings: parsed.findings.unwrap_or_default(),
            };
            serde_json::to_vec(&payload)
                .map(|json_bytes| EncodedNodeOutput { json_bytes })
                .map_err(|e| e.to_string())
        },
    )
    .await
}

fn filter_skills(
    skills: &[AuditManifestSkill],
    lens: &str,
    assigned_skills: &[String],
) -> Vec<AuditManifestSkill> {
    if !assigned_skills.is_empty() {
        let wanted: HashSet<String> = assigned_skills
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();
        return skills
            .iter()
            .filter(|sk| wanted.contains(&sk.name.trim().to_ascii_lowercase()))
            .cloned()
            .collect();
    }
    let clean_lens = lens.trim().to_ascii_lowercase();
    if clean_lens.is_empty() {
        return skills.to_vec();
    }
    skills
        .iter()
        .filter(|sk| {
            sk.lenses.is_empty()
                || sk
                    .lenses
                    .iter()
                    .any(|item| item.trim().eq_ignore_ascii_case(&clean_lens))
        })
        .cloned()
        .collect()
}
