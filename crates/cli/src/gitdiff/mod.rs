//! Full-repository git snapshot collection and Stage 0 diff gate evaluation.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use krakozhia_artifacts::{MAX_SNAPSHOT_ENTRIES, MAX_SNAPSHOT_TOTAL_BYTES, RepoSnapshotInput};
use krakozhia_protocol::lang::infer_review_language;
use krakozhia_protocol::review::{
    FileChangeType, RevisionChangedFile, RevisionSnapshotMeta, SnapshotOrigin,
};
use krakozhia_protocol::skill::is_review_lockfile;
use krakozhia_protocol::temporal::{
    AuditManifestGate, MAX_GATE_TOUCHED_PATHS, is_infra_path, is_perf_systems_path,
};

use crate::non_empty;

const TINY_DIFF_MAX_NON_DOC_FILES: usize = 2;
const TINY_DIFF_MAX_CHANGED_LINES: usize = 60;

mod cat_file;
mod files;
mod parse;
mod refs;
mod working_tree;

use self::files::{
    BatchBudget, UntrackedDiffPatch, UntrackedFileMeta, collect_before_files,
    collect_commit_repo_files, collect_diff_patch,
};
use self::parse::{
    GitDiffEntry, GitNumstatEntry, parse_git_null_list, parse_git_numstat, parse_git_raw,
};
use self::refs::{resolve_git_review_refs, resolve_workspace, run_git_bytes, run_git_trimmed};
use self::working_tree::collect_working_tree_repo_files;

/// Options for local git snapshot collection.
#[derive(Debug, Clone, Default)]
pub struct ReviewOptions {
    pub work_dir: Option<PathBuf>,
    pub project: Option<String>,
    pub base: Option<String>,
    pub range: Option<String>,
    pub working_tree: bool,
    pub title: Option<String>,
    pub prior_base_sha: Option<String>,
    pub prior_head_sha: Option<String>,
}

#[derive(Default)]
struct DeltaCollection {
    prior_head_sha: String,
    changed_files: Vec<RevisionChangedFile>,
    patch: Option<String>,
}

struct ChangedFilesSummary {
    changed_files: Vec<RevisionChangedFile>,
    seen_changed: HashSet<String>,
    added_lines: i32,
    deleted_lines: i32,
}

struct GitRawAndNumstat {
    entries: Vec<GitDiffEntry>,
    numstats: HashMap<String, GitNumstatEntry>,
}

struct DeltaInputs<'a> {
    repo_root: &'a Path,
    prior_base_sha: Option<&'a str>,
    current_base_sha: &'a str,
    prior_head_sha: &'a str,
    head_sha: Option<&'a str>,
    repo_omitted: &'a HashMap<String, String>,
    untracked_meta: &'a [UntrackedFileMeta],
    untracked_patches: &'a [UntrackedDiffPatch],
}

/// Full-repository snapshot, diff metadata, and Stage 0 inputs ready to upload.
#[derive(Debug, Clone)]
pub struct ReviewSnapshot {
    pub project: String,
    pub repo_full_name: String,
    pub title: String,
    pub branch: String,
    pub base_ref: String,
    pub base_sha: String,
    pub head_sha: String,
    pub snapshot_origin: SnapshotOrigin,
    pub snapshot_input: RepoSnapshotInput,
    pub file_count: i32,
    pub added_lines: i32,
    pub deleted_lines: i32,
}

/// Collects a full-repository snapshot from the local git repository.
pub async fn collect_review_snapshot(opts: &ReviewOptions) -> Result<ReviewSnapshot> {
    if let Some(range) = &opts.range {
        if range.trim().is_empty() {
            bail!("--range must not be empty");
        }
        if opts.base.is_some() || opts.working_tree {
            bail!("--range cannot be combined with --base or --working-tree");
        }
    }

    let work_dir = match &opts.work_dir {
        Some(dir) => dir.clone(),
        None => std::env::current_dir().context("get working directory")?,
    };
    let repo_root = PathBuf::from(
        run_git_trimmed(&work_dir, &["rev-parse", "--show-toplevel"])
            .await
            .context("locate git repository")?,
    );
    let branch = run_git_trimmed(&repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .unwrap_or_else(|_| "HEAD".to_string());

    let workspace = resolve_workspace(&repo_root).await;
    let project = non_empty(opts.project.as_deref()).map_or(workspace.project, str::to_string);

    let refs = resolve_git_review_refs(&repo_root, opts).await?;
    let head_arg = (!opts.working_tree).then_some(refs.head_sha.as_str());
    let GitRawAndNumstat { entries, numstats } =
        run_git_raw_and_numstat(&repo_root, &refs.base_sha, head_arg).await?;

    let untracked = if opts.working_tree {
        let raw_untracked = run_git_bytes(
            &repo_root,
            &["ls-files", "--others", "--exclude-standard", "-z"],
        )
        .await
        .context("git ls-files --others")?;
        parse_git_null_list(&raw_untracked)
    } else {
        Vec::new()
    };

    if entries.is_empty() && untracked.is_empty() {
        if !opts.working_tree && opts.range.is_none() {
            let dirty = run_git_trimmed(&repo_root, &["status", "--porcelain"])
                .await
                .unwrap_or_default();
            if !dirty.is_empty() {
                bail!(
                    "no committed changes ahead of {}; commit changes or pass --working-tree",
                    refs.base_ref
                );
            }
        }
        bail!("no changes found against {}", refs.base_ref);
    }

    let title = match non_empty(opts.title.as_deref()) {
        Some(explicit) => explicit.to_string(),
        None => {
            match run_git_trimmed(&repo_root, &["log", "-1", "--format=%s", &refs.head_sha]).await {
                Ok(subject) if !subject.is_empty() => subject,
                _ if !branch.is_empty() => branch.clone(),
                _ => "Code review".to_string(),
            }
        }
    };

    // Collect `before/` first so large repositories do not exhaust budget before pre-change files.
    let before_result = collect_before_files(
        &repo_root,
        &refs.base_sha,
        &entries,
        &numstats,
        BatchBudget {
            max_entries: MAX_SNAPSHOT_ENTRIES,
            max_total_bytes: MAX_SNAPSHOT_TOTAL_BYTES,
        },
    )
    .await?;

    let before_bytes: usize = before_result.files.iter().map(|f| f.content.len()).sum();
    let repo_budget = BatchBudget {
        max_entries: MAX_SNAPSHOT_ENTRIES.saturating_sub(before_result.files.len()),
        max_total_bytes: MAX_SNAPSHOT_TOTAL_BYTES.saturating_sub(before_bytes),
    };
    let repo_collection = if opts.working_tree {
        collect_working_tree_repo_files(&repo_root, &untracked, repo_budget).await?
    } else {
        collect_commit_repo_files(&repo_root, &refs.head_sha, repo_budget).await?
    };

    let summary = assemble_changed_files(
        entries,
        &numstats,
        &before_result.omitted_by_path,
        &repo_collection.omitted_by_path,
        &repo_collection.untracked_meta,
    );

    let diff_patch = collect_diff_patch(
        &repo_root,
        &refs.base_sha,
        head_arg,
        &repo_collection.untracked_patches,
        &summary.seen_changed,
    )
    .await?;

    let delta = match non_empty(opts.prior_head_sha.as_deref()) {
        Some(prior) => {
            collect_delta_changes(&DeltaInputs {
                repo_root: &repo_root,
                prior_base_sha: non_empty(opts.prior_base_sha.as_deref()),
                current_base_sha: &refs.base_sha,
                prior_head_sha: prior,
                head_sha: head_arg,
                repo_omitted: &repo_collection.omitted_by_path,
                untracked_meta: &repo_collection.untracked_meta,
                untracked_patches: &repo_collection.untracked_patches,
            })
            .await
        }
        None => DeltaCollection::default(),
    };

    let snapshot_origin = if opts.working_tree {
        SnapshotOrigin::WorkingTree
    } else {
        SnapshotOrigin::Commit
    };
    let tracked_file_count = repo_collection.files.len();
    let skipped_repo_files = repo_collection.skipped_count;

    let file_count = i32::try_from(summary.changed_files.len()).unwrap_or(i32::MAX);
    let snapshot_input = RepoSnapshotInput {
        meta: RevisionSnapshotMeta {
            base_sha: refs.base_sha.clone(),
            head_sha: refs.head_sha.clone(),
            prior_head_sha: delta.prior_head_sha,
            snapshot_origin,
            changed_files: summary.changed_files,
            delta_changed_files: delta.changed_files,
            tracked_file_count,
            skipped_repo_files,
        },
        diff_patch,
        delta_patch: delta.patch,
        repo_files: repo_collection.files,
        before_files: before_result.files,
    };

    Ok(ReviewSnapshot {
        project,
        repo_full_name: workspace.repo_full_name,
        title,
        branch,
        base_ref: refs.base_ref,
        base_sha: refs.base_sha,
        head_sha: refs.head_sha,
        snapshot_origin,
        snapshot_input,
        file_count,
        added_lines: summary.added_lines,
        deleted_lines: summary.deleted_lines,
    })
}

async fn run_git_raw_and_numstat(
    repo_root: &Path,
    base_sha: &str,
    head_sha: Option<&str>,
) -> Result<GitRawAndNumstat> {
    let mut raw_args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-ext-diff",
        "--find-renames",
        "-z",
        "--raw",
        "--no-abbrev",
        base_sha,
    ];
    let mut numstat_args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-ext-diff",
        "--find-renames",
        "-z",
        "--numstat",
        base_sha,
    ];
    if let Some(head) = head_sha {
        raw_args.push(head);
        numstat_args.push(head);
    }
    let raw_diff = run_git_bytes(repo_root, &raw_args)
        .await
        .context("git diff --raw")?;
    let numstat_raw = run_git_bytes(repo_root, &numstat_args)
        .await
        .context("git diff --numstat")?;
    Ok(GitRawAndNumstat {
        entries: parse_git_raw(&raw_diff)?,
        numstats: parse_git_numstat(&numstat_raw),
    })
}

fn is_non_file_mode(mode: &str) -> bool {
    matches!(mode, "160000" | "120000")
}

fn assemble_changed_files(
    entries: Vec<GitDiffEntry>,
    numstats: &HashMap<String, GitNumstatEntry>,
    before_omitted: &HashMap<String, String>,
    repo_omitted: &HashMap<String, String>,
    untracked_meta: &[UntrackedFileMeta],
) -> ChangedFilesSummary {
    let mut changed_files = Vec::with_capacity(entries.len() + untracked_meta.len());
    let mut seen_changed = HashSet::with_capacity(entries.len());
    let mut added_lines = 0i32;
    let mut deleted_lines = 0i32;

    for entry in entries {
        seen_changed.insert(entry.path.clone());
        let stat = numstats.get(&entry.path).copied().unwrap_or_default();
        let omitted_reason =
            if is_non_file_mode(&entry.old_mode) || is_non_file_mode(&entry.new_mode) {
                "submodule".to_string()
            } else if is_review_lockfile(&entry.path) {
                "lockfile".to_string()
            } else if stat.binary {
                "binary".to_string()
            } else {
                before_omitted
                    .get(&entry.path)
                    .or_else(|| repo_omitted.get(&entry.path))
                    .cloned()
                    .unwrap_or_default()
            };
        added_lines = added_lines.saturating_add(stat.added);
        deleted_lines = deleted_lines.saturating_add(stat.deleted);
        changed_files.push(RevisionChangedFile {
            path: entry.path,
            old_path: entry.old_path,
            change_type: entry.change_type,
            added_lines: stat.added,
            deleted_lines: stat.deleted,
            omitted_reason,
        });
    }

    for untracked_info in untracked_meta {
        if seen_changed.contains(&untracked_info.path) {
            continue;
        }
        added_lines = added_lines.saturating_add(untracked_info.added_lines);
        changed_files.push(RevisionChangedFile {
            path: untracked_info.path.clone(),
            old_path: String::new(),
            change_type: FileChangeType::Added,
            added_lines: untracked_info.added_lines,
            deleted_lines: 0,
            omitted_reason: untracked_info.omitted_reason.clone(),
        });
    }

    ChangedFilesSummary {
        changed_files,
        seen_changed,
        added_lines,
        deleted_lines,
    }
}

async fn collect_delta_changes(inputs: &DeltaInputs<'_>) -> DeltaCollection {
    if let Some(prior_base) = inputs.prior_base_sha
        && prior_base != inputs.current_base_sha
    {
        eprintln!(
            "warning: base commit changed from {prior_base} to {} (branch rebased); falling back to full audit",
            inputs.current_base_sha
        );
        return DeltaCollection::default();
    }

    let prior = inputs.prior_head_sha.trim();
    if prior.is_empty() || prior.starts_with('-') || !prior.chars().all(|c| c.is_ascii_hexdigit()) {
        eprintln!("warning: invalid prior revision commit {prior:?}; falling back to full audit");
        return DeltaCollection::default();
    }

    let commit_spec = format!("{prior}^{{commit}}");
    if run_git_trimmed(inputs.repo_root, &["cat-file", "-e", &commit_spec])
        .await
        .is_err()
    {
        eprintln!(
            "warning: prior revision commit {prior} is not available locally; falling back to full audit"
        );
        return DeltaCollection::default();
    }

    let Ok(GitRawAndNumstat { entries, numstats }) =
        run_git_raw_and_numstat(inputs.repo_root, prior, inputs.head_sha).await
    else {
        eprintln!("warning: failed to compute delta diff from {prior}; falling back to full audit");
        return DeltaCollection::default();
    };
    let empty_before = HashMap::new();
    let summary = assemble_changed_files(
        entries,
        &numstats,
        &empty_before,
        inputs.repo_omitted,
        inputs.untracked_meta,
    );

    let patch = match collect_diff_patch(
        inputs.repo_root,
        prior,
        inputs.head_sha,
        inputs.untracked_patches,
        &summary.seen_changed,
    )
    .await
    {
        Ok(patch) => patch,
        Err(err) => {
            eprintln!(
                "warning: failed to build delta.patch from {prior}: {err}; falling back to full audit"
            );
            return DeltaCollection::default();
        }
    };

    if summary.changed_files.is_empty() && patch.trim().is_empty() {
        eprintln!(
            "warning: no changes found since prior revision {prior}; falling back to full audit"
        );
        return DeltaCollection::default();
    }

    DeltaCollection {
        prior_head_sha: prior.to_string(),
        changed_files: summary.changed_files,
        patch: Some(patch),
    }
}

fn is_omitted_for_gate(file: &RevisionChangedFile) -> bool {
    matches!(
        file.omitted_reason.trim(),
        "lockfile" | "binary" | "submodule"
    ) || is_review_lockfile(&file.path)
}

/// Evaluates tiny-diff, docs-only, touched paths, delta scope, and languages from changed files.
///
/// Omits only `lockfile`, `binary`, and `submodule` entries so `too_large` source files still
/// count toward diff size thresholds, touched paths, and languages.
pub(crate) fn evaluate_diff_gate(
    changed_files: &[RevisionChangedFile],
    delta_changed_files: &[RevisionChangedFile],
) -> AuditManifestGate {
    let mut touched_paths_set = BTreeSet::new();
    let mut languages_set = BTreeSet::new();
    let mut non_doc_files = 0usize;
    let mut changed_lines = 0usize;

    for file in changed_files {
        if is_omitted_for_gate(file) {
            continue;
        }
        let clean_path = file.path.trim().replace('\\', "/");
        if clean_path.is_empty() {
            continue;
        }
        if !is_doc_or_config_path(&clean_path) {
            non_doc_files += 1;
        }
        let added = usize::try_from(file.added_lines.max(0)).unwrap_or(0);
        let deleted = usize::try_from(file.deleted_lines.max(0)).unwrap_or(0);
        changed_lines = changed_lines.saturating_add(added.saturating_add(deleted));

        let inferred = infer_review_language(&clean_path);
        if !inferred.is_empty() {
            languages_set.insert(inferred);
        }
        touched_paths_set.insert(clean_path);
    }

    let mut delta_touched_set = BTreeSet::new();
    let mut delta_changed_lines = 0usize;
    for file in delta_changed_files {
        if is_omitted_for_gate(file) {
            continue;
        }
        let clean_path = file.path.trim().replace('\\', "/");
        if clean_path.is_empty() {
            continue;
        }
        let added = usize::try_from(file.added_lines.max(0)).unwrap_or(0);
        let deleted = usize::try_from(file.deleted_lines.max(0)).unwrap_or(0);
        delta_changed_lines = delta_changed_lines.saturating_add(added.saturating_add(deleted));
        delta_touched_set.insert(clean_path);
    }

    let total_touched_paths = touched_paths_set.len();
    let has_infra = touched_paths_set.iter().any(|p| is_infra_path(p));
    let has_perf = touched_paths_set.iter().any(|p| is_perf_systems_path(p))
        || languages_set
            .iter()
            .any(|lang| matches!(*lang, "c" | "cpp" | "rust" | "sql"));
    let docs_only = !touched_paths_set.is_empty() && non_doc_files == 0;
    let tiny_diff = non_doc_files <= TINY_DIFF_MAX_NON_DOC_FILES
        && changed_lines <= TINY_DIFF_MAX_CHANGED_LINES;
    let touched_paths = touched_paths_set
        .into_iter()
        .take(MAX_GATE_TOUCHED_PATHS)
        .collect();
    let has_delta = !delta_touched_set.is_empty();
    let delta_total_touched_paths = delta_touched_set.len();
    let delta_touched_paths = delta_touched_set
        .into_iter()
        .take(MAX_GATE_TOUCHED_PATHS)
        .collect();

    AuditManifestGate {
        non_doc_files: i32::try_from(non_doc_files).unwrap_or(i32::MAX),
        changed_lines: i32::try_from(changed_lines).unwrap_or(i32::MAX),
        docs_only,
        tiny_diff,
        has_infra,
        has_perf,
        total_touched_paths,
        touched_paths,
        has_delta,
        delta_changed_lines: i32::try_from(delta_changed_lines).unwrap_or(i32::MAX),
        delta_total_touched_paths,
        delta_touched_paths,
        languages: languages_set.into_iter().map(str::to_string).collect(),
    }
}

fn is_doc_or_config_path(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    let base = lower.rsplit_once('/').map_or(lower.as_str(), |(_, f)| f);
    if matches!(
        base,
        "license"
            | "license.md"
            | "notice"
            | "changelog"
            | "changelog.md"
            | ".gitignore"
            | ".editorconfig"
            | ".gitattributes"
    ) {
        return true;
    }
    let ext = base.rsplit_once('.').map_or("", |(_, e)| e);
    matches!(
        ext,
        "md" | "mdx" | "txt" | "rst" | "adoc" | "svg" | "png" | "jpg" | "jpeg" | "gif" | "webp"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluate_diff_gate_counts_too_large_skips_lockfiles_and_tracks_delta() {
        let gate = evaluate_diff_gate(
            &[
                RevisionChangedFile {
                    path: "Cargo.lock".to_string(),
                    change_type: FileChangeType::Modified,
                    added_lines: 500,
                    deleted_lines: 0,
                    omitted_reason: "lockfile".to_string(),
                    ..Default::default()
                },
                RevisionChangedFile {
                    path: "bin.dat".to_string(),
                    change_type: FileChangeType::Modified,
                    added_lines: 0,
                    deleted_lines: 0,
                    omitted_reason: "binary".to_string(),
                    ..Default::default()
                },
                RevisionChangedFile {
                    path: "src/huge.rs".to_string(),
                    change_type: FileChangeType::Modified,
                    added_lines: 300,
                    deleted_lines: 100,
                    omitted_reason: "too_large".to_string(),
                    ..Default::default()
                },
            ],
            &[RevisionChangedFile {
                path: "src/fix.rs".to_string(),
                change_type: FileChangeType::Modified,
                added_lines: 8,
                deleted_lines: 2,
                ..Default::default()
            }],
        );
        assert_eq!(gate.non_doc_files, 1);
        assert_eq!(gate.changed_lines, 400);
        assert!(!gate.tiny_diff);
        assert!(!gate.docs_only);
        assert!(gate.has_perf);
        assert_eq!(gate.touched_paths, vec!["src/huge.rs"]);
        assert_eq!(gate.languages, vec!["rust"]);
        assert!(gate.has_delta);
        assert_eq!(gate.delta_changed_lines, 10);
        assert_eq!(gate.delta_total_touched_paths, 1);
        assert_eq!(gate.delta_touched_paths, vec!["src/fix.rs"]);

        let docs = evaluate_diff_gate(
            &[RevisionChangedFile {
                path: "README.md".to_string(),
                change_type: FileChangeType::Modified,
                added_lines: 120,
                deleted_lines: 0,
                ..Default::default()
            }],
            &[RevisionChangedFile {
                path: "Cargo.lock".to_string(),
                change_type: FileChangeType::Modified,
                added_lines: 50,
                deleted_lines: 0,
                omitted_reason: "lockfile".to_string(),
                ..Default::default()
            }],
        );
        assert!(docs.docs_only);
        assert!(!docs.tiny_diff);
        assert!(!docs.has_delta);
    }
}
