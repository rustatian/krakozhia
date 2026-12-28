//! Full-repo tracked file collection, `before/` snapshots, and bounded diffs.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use krakozhia_artifacts::{
    MAX_SNAPSHOT_FILE_BYTES, MAX_SNAPSHOT_METADATA_BYTES, SnapshotFileEntry,
};
use krakozhia_protocol::review::FileChangeType;
use krakozhia_protocol::skill::is_review_lockfile;

use super::cat_file::{CatFileTarget, run_cat_file_batch, run_git_bytes_bounded};
use super::parse::{GitDiffEntry, GitNumstatEntry, parse_git_null_list};
use super::refs::run_git_bytes;

pub(super) struct UntrackedDiffPatch {
    pub(super) path: String,
    pub(super) patch: String,
}

pub(super) struct RepoFilesCollection {
    pub(super) files: Vec<SnapshotFileEntry>,
    pub(super) skipped_count: usize,
    pub(super) omitted_by_path: HashMap<String, String>,
    pub(super) untracked_meta: Vec<UntrackedFileMeta>,
    pub(super) untracked_patches: Vec<UntrackedDiffPatch>,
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

pub(super) struct UntrackedFileMeta {
    pub(super) path: String,
    pub(super) added_lines: i32,
    pub(super) omitted_reason: String,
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
        if is_review_lockfile(path) {
            skipped += 1;
            omitted_by_path.insert(path.to_string(), "lockfile".to_string());
            continue;
        }
        if let Ok(size) = size_raw.parse::<usize>()
            && size > MAX_SNAPSHOT_FILE_BYTES
        {
            skipped += 1;
            omitted_by_path.insert(path.to_string(), "too_large".to_string());
            continue;
        }
        targets.push(CatFileTarget {
            rel_path: path.to_string(),
            alias_path: None,
            object_spec: sha.to_string(),
        });
    }

    let batch = run_cat_file_batch(repo_root, targets, budget).await?;
    omitted_by_path.extend(batch.omitted_by_path);
    Ok(RepoFilesCollection {
        files: batch.files,
        skipped_count: skipped + batch.skipped_count,
        omitted_by_path,
        untracked_meta: Vec::new(),
        untracked_patches: Vec::new(),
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
        if is_review_lockfile(&entry.path) {
            omitted_by_path.insert(entry.path.clone(), "lockfile".to_string());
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
        });
    }

    let batch = run_cat_file_batch(repo_root, targets, budget).await?;
    omitted_by_path.extend(batch.omitted_by_path);
    Ok(BeforeCollection {
        files: batch.files,
        omitted_by_path,
    })
}

/// Runs a bounded `git diff` and appends synthesized unified diffs for untracked files not already in the diff.
pub(super) async fn collect_diff_patch(
    repo_root: &Path,
    base_sha: &str,
    head_sha: Option<&str>,
    untracked_patches: &[UntrackedDiffPatch],
    seen_changed: &HashSet<String>,
) -> Result<String> {
    let mut diff_args = vec![
        "-c",
        "core.quotePath=false",
        "-c",
        "diff.mnemonicPrefix=false",
        "-c",
        "diff.noprefix=false",
        "diff",
        "--no-ext-diff",
        "--histogram",
        "--find-renames",
        "--no-color",
        base_sha,
    ];
    if let Some(head_sha) = head_sha {
        diff_args.push(head_sha);
    }
    let raw_patch = run_git_bytes_bounded(repo_root, &diff_args, MAX_SNAPSHOT_METADATA_BYTES)
        .await
        .context("git diff")?;
    let mut diff_patch = String::from_utf8_lossy(&raw_patch).into_owned();
    for entry in untracked_patches {
        if seen_changed.contains(&entry.path) || entry.patch.is_empty() {
            continue;
        }
        let needs_newline = !diff_patch.is_empty() && !diff_patch.ends_with('\n');
        let sep = usize::from(needs_newline);
        if diff_patch
            .len()
            .saturating_add(sep)
            .saturating_add(entry.patch.len())
            > MAX_SNAPSHOT_METADATA_BYTES
        {
            bail!("diff.patch exceeds {MAX_SNAPSHOT_METADATA_BYTES} bytes limit");
        }
        if needs_newline {
            diff_patch.push('\n');
        }
        diff_patch.push_str(&entry.patch);
    }
    Ok(diff_patch)
}

pub(super) fn is_binary_review_data(data: &[u8]) -> bool {
    !data.is_empty() && (data.contains(&0) || std::str::from_utf8(data).is_err())
}
