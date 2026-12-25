//! Deterministic Stage 2 `synthesize_findings` activity implementation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use krakozhia_protocol::audit::{ReviewStep, SynthesizerCluster, SynthesizerOutput};
use krakozhia_protocol::temporal::{SynthesisOutcome, SynthesizeInput};
use temporalio_sdk::activities::ActivityError;

use super::WorkerState;
use crate::cli::decode_structured_json;
use crate::progress::ActivityRuntime;
use crate::review::{build_synthesizer_prompt, synthesizer_output_schema_json};
use crate::runner::{
    ExtraJobFile, FailureAction, JobSetup, ResolvedJobCli, classify_output_failure,
    failure_to_activity_error, prepare_cli_job, resolve_job_cli, run_reviewer_cli_job,
};

const DEFAULT_SYNTH_MAX_ATTEMPTS: u32 = 2;

/// Runs the synthesizer over workflow-supplied findings, flattens duplicate edges, and returns inline output.
pub async fn run_synthesize_findings<R: ActivityRuntime>(
    state: &WorkerState,
    rt: R,
    input: SynthesizeInput,
) -> Result<SynthesisOutcome, ActivityError> {
    if input.findings.is_empty() {
        return Ok(SynthesisOutcome::Skipped {
            reason: "no findings to synthesize".to_string(),
        });
    }

    let valid_ids: HashSet<i64> = input.findings.iter().map(|f| f.id).collect();
    let finding_count = input.findings.len();
    let raw_json = serde_json::to_vec_pretty(&input.findings)
        .map_err(|err| ActivityError::from(std::io::Error::other(err.to_string())))?;

    let job = prepare_cli_job(
        state,
        rt,
        JobSetup {
            ctx: &input.ctx,
            step: ReviewStep::Synthesizer,
            prior_session_id: "",
            initial_stage: "Synthesizing findings",
            schema_filename: "synthesizer_schema.json",
            schema_json: synthesizer_output_schema_json(),
            extra_file: Some(ExtraJobFile {
                filename: "RAW_FINDINGS.json".to_string(),
                bytes: raw_json,
            }),
            default_max_attempts: DEFAULT_SYNTH_MAX_ATTEMPTS,
            skill_filter: None,
        },
    )
    .await?;

    let raw_path = job.ws.job_dir.join("RAW_FINDINGS.json");
    let prompt = build_synthesizer_prompt(&job.prompt_input(), &raw_path, finding_count);
    let exec = run_reviewer_cli_job(state, &job, prompt).await;

    let (job, cli_res, meta) =
        match resolve_job_cli(job, exec, |_job, error, meta| SynthesisOutcome::Failed {
            error,
            session_id: meta.session_id,
            started_at: Some(meta.started_at),
            finished_at: Some(meta.finished_at),
        })
        .await?
        {
            ResolvedJobCli::Succeeded { job, cli_res, meta } => (job, cli_res, meta),
            ResolvedJobCli::Terminal(outcome) => return Ok(outcome),
        };

    let mut output: SynthesizerOutput =
        match decode_structured_json::<SynthesizerOutput>(&cli_res.final_text)
            .map_err(|e| format!("{e}: {}", cli_res.final_text))
            .and_then(|out| {
                validate_ids(&out, &valid_ids)?;
                Ok(out)
            }) {
            Ok(out) => out,
            Err(err) => {
                let action = classify_output_failure(job.attempt, job.max_attempts, &err);
                job.cleanup().await;
                return match action {
                    FailureAction::Terminal(error) => Ok(SynthesisOutcome::Failed {
                        error,
                        session_id: meta.session_id,
                        started_at: Some(meta.started_at),
                        finished_at: Some(meta.finished_at),
                    }),
                    other => Err(failure_to_activity_error(other)),
                };
            }
        };
    output.clusters = flatten_duplicate_edges(&output.clusters);

    job.reporter.push_now("Returning synthesis").await;
    job.cleanup().await;
    Ok(SynthesisOutcome::Succeeded {
        output,
        session_id: meta.session_id,
        started_at: Some(meta.started_at),
        finished_at: Some(meta.finished_at),
    })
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

/// Flattens chained and cyclic duplicate clusters (`A -> B -> C`, `A <-> B`) to a single canonical root.
fn flatten_duplicate_edges(clusters: &[SynthesizerCluster]) -> Vec<SynthesizerCluster> {
    let mut parent: HashMap<i64, i64> = HashMap::new();
    let mut nodes_by_root: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();

    for cluster in clusters {
        for &dup_id in &cluster.duplicate_ids {
            if dup_id != cluster.canonical_finding_id {
                parent.entry(dup_id).or_insert(cluster.canonical_finding_id);
            }
        }
    }

    let resolve_root = |mut id: i64| -> i64 {
        let mut path: Vec<i64> = Vec::new();
        while let Some(&next) = parent.get(&id) {
            if let Some(cycle_start) = path.iter().position(|&seen| seen == id) {
                return path[cycle_start..].iter().copied().min().unwrap_or(id);
            }
            path.push(id);
            id = next;
        }
        id
    };

    let mut dups_by_root: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for cluster in clusters {
        let root = resolve_root(cluster.canonical_finding_id);
        let root_nodes = nodes_by_root.entry(root).or_default();
        for node in &cluster.found_by_nodes {
            let trimmed = node.trim();
            if !trimmed.is_empty() {
                root_nodes.insert(trimmed.to_string());
            }
        }
        if cluster.canonical_finding_id != root {
            dups_by_root
                .entry(root)
                .or_default()
                .insert(cluster.canonical_finding_id);
        }
        for &dup_id in &cluster.duplicate_ids {
            if dup_id != root {
                dups_by_root.entry(root).or_default().insert(dup_id);
            }
        }
    }

    dups_by_root
        .into_iter()
        .map(|(root, dups)| SynthesizerCluster {
            canonical_finding_id: root,
            duplicate_ids: dups.into_iter().collect(),
            found_by_nodes: nodes_by_root
                .remove(&root)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_duplicate_edges_collapses_chains_cycles_and_self_loops() {
        let clusters = vec![
            // Chain: 1 -> 2 -> 3
            SynthesizerCluster {
                canonical_finding_id: 1,
                duplicate_ids: vec![2],
                found_by_nodes: vec!["general".to_string()],
            },
            SynthesizerCluster {
                canonical_finding_id: 2,
                duplicate_ids: vec![3],
                found_by_nodes: vec!["correctness-security".to_string()],
            },
            // 2-node cycle: 10 <-> 11 collapses to canonical min ID 10
            SynthesizerCluster {
                canonical_finding_id: 10,
                duplicate_ids: vec![11],
                found_by_nodes: vec!["tests-verification".to_string()],
            },
            SynthesizerCluster {
                canonical_finding_id: 11,
                duplicate_ids: vec![10],
                found_by_nodes: vec!["standards-simplification".to_string()],
            },
            // Self-loop: 20 -> 20 produces no empty cluster
            SynthesizerCluster {
                canonical_finding_id: 20,
                duplicate_ids: vec![20],
                found_by_nodes: vec!["general".to_string()],
            },
        ];
        let flat = flatten_duplicate_edges(&clusters);
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[0].canonical_finding_id, 1);
        assert_eq!(flat[0].duplicate_ids, vec![2, 3]);
        assert_eq!(
            flat[0].found_by_nodes,
            vec!["correctness-security", "general"]
        );
        assert_eq!(flat[1].canonical_finding_id, 10);
        assert_eq!(flat[1].duplicate_ids, vec![11]);
        assert_eq!(
            flat[1].found_by_nodes,
            vec!["standards-simplification", "tests-verification"]
        );
    }
}
