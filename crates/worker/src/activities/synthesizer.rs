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

/// Flattens chained, overlapping, and cyclic duplicate clusters to a single canonical root via Union-Find.
fn flatten_duplicate_edges(clusters: &[SynthesizerCluster]) -> Vec<SynthesizerCluster> {
    let mut uf: HashMap<i64, i64> = HashMap::new();
    let mut nodes_by_id: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();

    let find_root = |uf: &mut HashMap<i64, i64>, mut id: i64| -> i64 {
        let mut path = Vec::new();
        while let Some(&parent) = uf.get(&id) {
            if parent == id {
                break;
            }
            path.push(id);
            id = parent;
        }
        for node in path {
            uf.insert(node, id);
        }
        id
    };

    for cluster in clusters {
        let canon = cluster.canonical_finding_id;
        let entry_nodes = nodes_by_id.entry(canon).or_default();
        for node in &cluster.found_by_nodes {
            let trimmed = node.trim();
            if !trimmed.is_empty() {
                entry_nodes.insert(trimmed.to_string());
            }
        }
        for &dup_id in &cluster.duplicate_ids {
            if dup_id == canon {
                continue;
            }
            uf.entry(canon).or_insert(canon);
            uf.entry(dup_id).or_insert(dup_id);
            let r_canon = find_root(&mut uf, canon);
            let r_dup = find_root(&mut uf, dup_id);
            if r_canon != r_dup {
                let (root, child) = if r_canon < r_dup {
                    (r_canon, r_dup)
                } else {
                    (r_dup, r_canon)
                };
                uf.insert(child, root);
            }
        }
    }

    let members: Vec<i64> = uf.keys().copied().collect();
    let mut components: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for id in members {
        let root = find_root(&mut uf, id);
        components.entry(root).or_default().insert(id);
    }

    components
        .into_iter()
        .filter_map(|(root, group)| {
            let dups: Vec<i64> = group.iter().copied().filter(|&id| id != root).collect();
            if dups.is_empty() {
                return None;
            }
            let mut found_by_nodes = BTreeSet::new();
            for &id in &group {
                if let Some(nodes) = nodes_by_id.get(&id) {
                    found_by_nodes.extend(nodes.iter().cloned());
                }
            }
            Some(SynthesizerCluster {
                canonical_finding_id: root,
                duplicate_ids: dups,
                found_by_nodes: found_by_nodes.into_iter().collect(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_duplicate_edges_collapses_chains_cycles_overlaps_and_self_loops() {
        let clusters = vec![
            // Chain + overlapping multi-cluster cycle: (1->2), (2->1), (3->1), (2->4) -> one flat cluster (1 -> [2, 3, 4])
            SynthesizerCluster {
                canonical_finding_id: 1,
                duplicate_ids: vec![2],
                found_by_nodes: vec!["general".to_string()],
            },
            SynthesizerCluster {
                canonical_finding_id: 2,
                duplicate_ids: vec![1, 4],
                found_by_nodes: vec!["correctness-security".to_string()],
            },
            SynthesizerCluster {
                canonical_finding_id: 3,
                duplicate_ids: vec![1],
                found_by_nodes: vec!["performance-systems".to_string()],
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
        assert_eq!(flat[0].duplicate_ids, vec![2, 3, 4]);
        assert_eq!(
            flat[0].found_by_nodes,
            vec!["correctness-security", "general", "performance-systems"]
        );
        assert_eq!(flat[1].canonical_finding_id, 10);
        assert_eq!(flat[1].duplicate_ids, vec![11]);
        assert_eq!(
            flat[1].found_by_nodes,
            vec!["standards-simplification", "tests-verification"]
        );
    }
}
