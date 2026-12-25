//! Synthesis output sanitization and duplicate-chain flattening.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use krakozhia_protocol::audit::{SynthesizerCluster, SynthesizerDismissal, SynthesizerOutput};

/// Result of validating and flattening synthesizer clusters and dismissals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedSynthesis {
    /// Clean synthesizer output referencing only known finding IDs.
    pub output: SynthesizerOutput,
    /// Number of invalid, unknown, self-referential, or conflicting entries dropped.
    pub dropped_count: usize,
}

/// Drops unknown finding IDs, flattens chained duplicates, and preserves valid clusters.
pub fn sanitize_synthesis_output(
    raw: &SynthesizerOutput,
    valid_ids: &HashSet<i64>,
) -> SanitizedSynthesis {
    let mut dropped_count = 0usize;
    let mut valid_clusters = Vec::with_capacity(raw.clusters.len());
    let mut dup_to_canon: HashMap<i64, i64> = HashMap::new();

    for cluster in &raw.clusters {
        if !valid_ids.contains(&cluster.canonical_finding_id) {
            dropped_count += 1;
            continue;
        }
        let mut seen_dups = BTreeSet::new();
        let mut duplicate_ids = Vec::with_capacity(cluster.duplicate_ids.len());
        for &dup_id in &cluster.duplicate_ids {
            if dup_id == cluster.canonical_finding_id || !valid_ids.contains(&dup_id) {
                dropped_count += 1;
                continue;
            }
            if !seen_dups.insert(dup_id) || dup_to_canon.contains_key(&dup_id) {
                dropped_count += 1;
                continue;
            }
            dup_to_canon.insert(dup_id, cluster.canonical_finding_id);
            duplicate_ids.push(dup_id);
        }
        let found_by_nodes: Vec<String> = cluster
            .found_by_nodes
            .iter()
            .map(|n| n.trim())
            .filter(|n| !n.is_empty())
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        valid_clusters.push(SynthesizerCluster {
            canonical_finding_id: cluster.canonical_finding_id,
            duplicate_ids,
            found_by_nodes,
        });
    }

    let flattened = flatten_duplicate_edges(&valid_clusters);
    let canon_roots: HashSet<i64> = flattened.iter().map(|c| c.canonical_finding_id).collect();

    let mut seen_dismissals = HashSet::new();
    let mut dismissals = Vec::with_capacity(raw.dismissals.len());
    for dismissal in &raw.dismissals {
        if !valid_ids.contains(&dismissal.finding_id)
            || canon_roots.contains(&dismissal.finding_id)
            || !seen_dismissals.insert(dismissal.finding_id)
        {
            dropped_count += 1;
            continue;
        }
        dismissals.push(SynthesizerDismissal {
            finding_id: dismissal.finding_id,
            reason: dismissal.reason.trim().to_string(),
        });
    }

    SanitizedSynthesis {
        output: SynthesizerOutput {
            summary_md: raw.summary_md.trim().to_string(),
            clusters: flattened,
            dismissals,
            failed_message: raw.failed_message.trim().to_string(),
        },
        dropped_count,
    }
}

/// Flattens chained duplicate clusters (`A -> B -> C`) so every duplicate points to the root.
pub fn flatten_duplicate_edges(clusters: &[SynthesizerCluster]) -> Vec<SynthesizerCluster> {
    let mut parent: HashMap<i64, i64> = HashMap::new();
    let mut nodes_by_root: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();

    for cluster in clusters {
        nodes_by_root
            .entry(cluster.canonical_finding_id)
            .or_default()
            .extend(cluster.found_by_nodes.iter().cloned());
        for &dup_id in &cluster.duplicate_ids {
            if dup_id != cluster.canonical_finding_id {
                parent.entry(dup_id).or_insert(cluster.canonical_finding_id);
            }
        }
    }

    let resolve_root = |mut id: i64| -> i64 {
        let mut visited = HashSet::new();
        while let Some(&next) = parent.get(&id) {
            if !visited.insert(id) || next == id {
                break;
            }
            id = next;
        }
        id
    };

    let mut grouped: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for cluster in clusters {
        let root = resolve_root(cluster.canonical_finding_id);
        let nodes = nodes_by_root.entry(root).or_default();
        nodes.extend(cluster.found_by_nodes.iter().cloned());
        grouped.entry(root).or_default();
        for &dup_id in &cluster.duplicate_ids {
            let dup_root = resolve_root(dup_id);
            if dup_root == root && dup_id != root {
                grouped.entry(root).or_default().insert(dup_id);
            }
        }
        if cluster.canonical_finding_id != root {
            grouped
                .entry(root)
                .or_default()
                .insert(cluster.canonical_finding_id);
        }
    }

    grouped
        .into_iter()
        .map(|(canonical_finding_id, dups)| SynthesizerCluster {
            canonical_finding_id,
            duplicate_ids: dups.into_iter().collect(),
            found_by_nodes: nodes_by_root
                .remove(&canonical_finding_id)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_synthesis_drops_unknown_ids_and_flattens_chains() {
        let valid: HashSet<i64> = [1, 2, 3].into_iter().collect();
        let raw = SynthesizerOutput {
            summary_md: "Merged".to_string(),
            clusters: vec![
                SynthesizerCluster {
                    canonical_finding_id: 1,
                    duplicate_ids: vec![2, 999],
                    found_by_nodes: vec!["codex:full".to_string()],
                },
                SynthesizerCluster {
                    canonical_finding_id: 2,
                    duplicate_ids: vec![3],
                    found_by_nodes: vec!["agy:correctness-security".to_string()],
                },
            ],
            dismissals: vec![
                SynthesizerDismissal {
                    finding_id: 1,
                    reason: "should drop canonical".to_string(),
                },
                SynthesizerDismissal {
                    finding_id: 888,
                    reason: "unknown".to_string(),
                },
            ],
            failed_message: String::new(),
        };
        let sanitized = sanitize_synthesis_output(&raw, &valid);
        assert_eq!(sanitized.dropped_count, 3);
        assert_eq!(sanitized.output.clusters.len(), 1);
        assert_eq!(sanitized.output.clusters[0].canonical_finding_id, 1);
        assert_eq!(sanitized.output.clusters[0].duplicate_ids, vec![2, 3]);
        assert!(sanitized.output.dismissals.is_empty());
    }
}
