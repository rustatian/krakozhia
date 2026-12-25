//! Synthesis duplicate-chain flattening.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use krakozhia_protocol::audit::SynthesizerCluster;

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
    fn flatten_duplicate_edges_collapses_chains_to_root() {
        let clusters = vec![
            SynthesizerCluster {
                canonical_finding_id: 1,
                duplicate_ids: vec![2],
                found_by_nodes: vec!["codex:full".to_string()],
            },
            SynthesizerCluster {
                canonical_finding_id: 2,
                duplicate_ids: vec![3],
                found_by_nodes: vec!["agy:correctness-security".to_string()],
            },
        ];
        let flattened = flatten_duplicate_edges(&clusters);
        assert_eq!(flattened.len(), 1);
        assert_eq!(flattened[0].canonical_finding_id, 1);
        assert_eq!(flattened[0].duplicate_ids, vec![2, 3]);
        assert_eq!(
            flattened[0].found_by_nodes,
            vec!["agy:correctness-security", "codex:full"]
        );
    }
}
