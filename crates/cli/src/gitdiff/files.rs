//! Full-repo tracked file collection, `before/` snapshots, and bounded diffs.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use krakozhia_artifacts::{
    MAX_SNAPSHOT_FILE_BYTES, MAX_SNAPSHOT_METADATA_BYTES, SnapshotFileEntry,
    snapshot_file_size_limit,
};
use krakozhia_protocol::review::FileChangeType;
use krakozhia_protocol::skill::{REVIEW_LOCKFILES, is_untrusted_agent_config_path};

use super::cat_file::{CatFileTarget, run_cat_file_batch, run_git_bytes_bounded};
use super::parse::{GitDiffEntry, GitNumstatEntry, parse_git_null_list};
use super::refs::run_git_bytes;

pub(super) struct RepoFilesCollection {
    pub(super) files: Vec<SnapshotFileEntry>,
    pub(super) skipped_count: usize,
    pub(super) omitted_by_path: HashMap<String, String>,
}

pub(super) struct BeforeCollection {
    pub(super) files: Vec<SnapshotFileEntry>,
    pub(super) omitted_by_path: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct BatchBudget {
    pub(super) max_entries: usize,
    pub(super) max_total_bytes: usize,
}

/// Reads all eligible tracked blobs at `tree_ref` using one `git cat-file --batch` subprocess.
pub(super) async fn collect_commit_repo_files(
    repo_root: &Path,
    tree_ref: &str,
    budget: BatchBudget,
) -> Result<RepoFilesCollection> {
    let raw_tree = run_git_bytes(repo_root, &["ls-tree", "-r", "-l", "-z", tree_ref])
        .await
        .with_context(|| format!("git ls-tree {tree_ref}"))?;
    let mut targets = Vec::new();
    let mut skipped = 0usize;
    let mut omitted_by_path = HashMap::new();

    for record in parse_git_null_list(&raw_tree) {
        let Some((meta, path)) = record.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or("");
        let kind = fields.next().unwrap_or("");
        let sha = fields.next().unwrap_or("");
        let size_raw = fields.next().unwrap_or("-");
        if mode == "160000" || mode == "120000" || kind != "blob" || sha.is_empty() {
            skipped += 1;
            omitted_by_path.insert(path.to_string(), "submodule".to_string());
            continue;
        }
        if is_untrusted_agent_config_path(path) {
            skipped += 1;
            omitted_by_path.insert(path.to_string(), "untrusted_config".to_string());
            continue;
        }
        let max_bytes = snapshot_file_size_limit(path);
        if let Ok(size) = size_raw.parse::<usize>()
            && size > max_bytes
        {
            skipped += 1;
            omitted_by_path.insert(path.to_string(), "too_large".to_string());
            continue;
        }
        targets.push(CatFileTarget {
            rel_path: path.to_string(),
            alias_path: None,
            object_spec: sha.to_string(),
            max_bytes,
        });
    }

    let batch = run_cat_file_batch(repo_root, targets, budget).await?;
    omitted_by_path.extend(batch.omitted_by_path);
    Ok(RepoFilesCollection {
        files: batch.files,
        skipped_count: skipped + batch.skipped_count,
        omitted_by_path,
    })
}

/// Collects pre-change contents of modified, deleted, and renamed files using one `git cat-file --batch`.
pub(super) async fn collect_before_files(
    repo_root: &Path,
    base_sha: &str,
    entries: &[GitDiffEntry],
    numstats: &HashMap<String, GitNumstatEntry>,
    budget: BatchBudget,
) -> Result<BeforeCollection> {
    let mut omitted_by_path = HashMap::new();
    let mut targets = Vec::new();

    for entry in entries {
        if entry.old_mode == "160000" || entry.old_mode == "120000" {
            omitted_by_path.insert(entry.path.clone(), "submodule".to_string());
            continue;
        }
        if is_untrusted_agent_config_path(&entry.path)
            || (!entry.old_path.is_empty() && is_untrusted_agent_config_path(&entry.old_path))
        {
            omitted_by_path.insert(entry.path.clone(), "untrusted_config".to_string());
            continue;
        }
        if numstats.get(&entry.path).is_some_and(|stat| stat.binary) {
            omitted_by_path.insert(entry.path.clone(), "binary".to_string());
            continue;
        }
        if entry.change_type == FileChangeType::Added {
            continue;
        }
        let old_ref_path = if entry.old_path.is_empty() {
            &entry.path
        } else {
            &entry.old_path
        };
        let alias_path = (!entry.old_path.is_empty() && entry.old_path != entry.path)
            .then(|| entry.path.clone());
        let object_spec = if !entry.before_sha.is_empty() {
            entry.before_sha.clone()
        } else {
            format!("{base_sha}:{old_ref_path}")
        };
        targets.push(CatFileTarget {
            rel_path: old_ref_path.clone(),
            alias_path,
            object_spec,
            max_bytes: MAX_SNAPSHOT_FILE_BYTES,
        });
    }

    let batch = run_cat_file_batch(repo_root, targets, budget).await?;
    omitted_by_path.extend(batch.omitted_by_path);
    Ok(BeforeCollection {
        files: batch.files,
        omitted_by_path,
    })
}

/// Appends `-- .` and `:(exclude)` pathspecs so Git omits all `REVIEW_LOCKFILES` consistently.
pub(super) fn push_lockfile_exclude_pathspecs(args: &mut Vec<String>) {
    args.push("--".to_string());
    args.push(".".to_string());
    for name in REVIEW_LOCKFILES {
        args.push(format!(":(exclude){name}"));
        args.push(format!(":(exclude,glob)**/{name}"));
    }
}

/// Runs a bounded `git diff` between `base_sha` and `head_sha`, excluding lockfiles.
pub(super) async fn collect_diff_patch(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
) -> Result<String> {
    let mut owned_args = vec![
        "-c".to_string(),
        "core.quotePath=false".to_string(),
        "-c".to_string(),
        "diff.mnemonicPrefix=false".to_string(),
        "-c".to_string(),
        "diff.noprefix=false".to_string(),
        "diff".to_string(),
        "--no-ext-diff".to_string(),
        "--histogram".to_string(),
        "--find-renames".to_string(),
        "--no-color".to_string(),
        base_sha.to_string(),
        head_sha.to_string(),
    ];
    push_lockfile_exclude_pathspecs(&mut owned_args);
    let diff_args: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let raw_patch = run_git_bytes_bounded(repo_root, &diff_args, MAX_SNAPSHOT_METADATA_BYTES)
        .await
        .context("git diff")?;
    Ok(String::from_utf8_lossy(&raw_patch).into_owned())
}

pub(super) fn is_binary_review_data(data: &[u8]) -> bool {
    !data.is_empty() && (data.contains(&0) || std::str::from_utf8(data).is_err())
}
