//! Secret-scanned full-repository git snapshot collection for pre-push code reviews.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use krakozhia_artifacts::{
    MAX_SNAPSHOT_ENTRIES, MAX_SNAPSHOT_TOTAL_BYTES, RepoSnapshotInput, SnapshotFileEntry,
};
use krakozhia_protocol::lang::{infer_review_language, normalize_language};
use krakozhia_protocol::review::{
    FileChangeType, RevisionChangedFile, RevisionSnapshotMeta, SnapshotOrigin,
    normalize_repo_full_name,
};
use krakozhia_protocol::skill::is_review_lockfile;
use krakozhia_protocol::temporal::AuditManifestGate;

const TINY_DIFF_MAX_NON_DOC_FILES: usize = 2;
const TINY_DIFF_MAX_CHANGED_LINES: usize = 60;

mod cat_file;
mod files;
mod parse;
mod refs;
mod working_tree;

use self::files::{
    BatchBudget, check_snapshot_secrets, collect_before_files, collect_commit_repo_files,
    collect_diff_patch,
};
use self::parse::{parse_git_null_list, parse_git_numstat, parse_git_raw};
use self::refs::{resolve_git_review_refs, resolve_workspace, run_git_bytes, run_git_trimmed};
use self::working_tree::collect_working_tree_repo_files;

/// Options controlling local git snapshot collection.
#[derive(Debug, Clone, Default)]
pub struct ReviewOptions {
    /// Working directory inside the target git repository.
    pub work_dir: Option<PathBuf>,
    /// Explicit project slug override.
    pub project: Option<String>,
    /// Explicit base branch or ref.
    pub base: Option<String>,
    /// Explicit `<base>..<head>` commit range.
    pub range: Option<String>,
    /// Include staged, unstaged, and untracked working tree changes.
    pub working_tree: bool,
    /// Explicit review title override.
    pub title: Option<String>,
}

/// Collected full-repository snapshot, diff metadata, and Stage 0 inputs ready to upload.
#[derive(Debug, Clone)]
pub struct ReviewSnapshot {
    /// Absolute path to the repository root.
    pub repo_root: PathBuf,
    /// Project slug.
    pub project: String,
    /// Optional `owner/repo` slug.
    pub repo_full_name: String,
    /// Review title.
    pub title: String,
    /// Current branch name.
    pub branch: String,
    /// Base ref name.
    pub base_ref: String,
    /// Base commit SHA.
    pub base_sha: String,
    /// Head commit SHA.
    pub head_sha: String,
    /// Snapshot origin (`commit` or `working_tree`).
    pub snapshot_origin: SnapshotOrigin,
    /// Archive payload packed into `reviews/{review_id}/rev-{revision}-{attempt}.tar.zst`.
    pub snapshot_input: RepoSnapshotInput,
    /// Count of changed files (including untracked non-ignored files in working-tree mode).
    pub file_count: i32,
    /// Total added lines across changed files.
    pub added_lines: i32,
    /// Total deleted lines across changed files.
    pub deleted_lines: i32,
}

/// Collects a secret-checked full-repository snapshot from the local git repository.
pub async fn collect_review_snapshot(opts: &ReviewOptions) -> Result<ReviewSnapshot> {
    if opts.range.is_some() && (opts.base.is_some() || opts.working_tree) {
        bail!("--range cannot be combined with --base or --working-tree");
    }

    let work_dir = match &opts.work_dir {
        Some(dir) => dir.clone(),
        None => std::env::current_dir().context("get working directory")?,
    };
    let repo_root_str = run_git_trimmed(&work_dir, &["rev-parse", "--show-toplevel"])
        .await
        .context("locate git repository")?;
    let repo_root = PathBuf::from(&repo_root_str);
    let branch = run_git_trimmed(&repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .unwrap_or_else(|_| "HEAD".to_string());

    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    let ws_root = repo_root.clone();
    let workspace =
        tokio::task::spawn_blocking(move || resolve_workspace(&ws_root, home_dir.as_deref()))
            .await
            .context("resolve workspace identity")?;
    let project = opts
        .project
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map_or(workspace.project, str::to_string);

    let refs = resolve_git_review_refs(&repo_root, opts).await?;
    let mut raw_args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-ext-diff",
        "--find-renames",
        "-z",
        "--raw",
        "--no-abbrev",
        &refs.base_sha,
    ];
    let mut numstat_args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-ext-diff",
        "--find-renames",
        "-z",
        "--numstat",
        &refs.base_sha,
    ];
    if !opts.working_tree {
        raw_args.push(&refs.head_sha);
        numstat_args.push(&refs.head_sha);
    }

    let raw_diff = run_git_bytes(&repo_root, &raw_args)
        .await
        .context("git diff --raw")?;
    let numstat_raw = run_git_bytes(&repo_root, &numstat_args)
        .await
        .context("git diff --numstat")?;
    let entries = parse_git_raw(&raw_diff)?;
    let numstats = parse_git_numstat(&numstat_raw);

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

    let title = match opts
        .title
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(explicit) => explicit.to_string(),
        None => {
            let title_ref = if refs.head_content_ref.is_empty() {
                "HEAD"
            } else {
                refs.head_content_ref.as_str()
            };
            match run_git_trimmed(&repo_root, &["log", "-1", "--format=%s", title_ref]).await {
                Ok(subject) if !subject.is_empty() => subject,
                _ if !branch.is_empty() => branch.clone(),
                _ => "Code review".to_string(),
            }
        }
    };

    let repo_collection = if opts.working_tree {
        collect_working_tree_repo_files(&repo_root, &untracked).await?
    } else {
        collect_commit_repo_files(&repo_root, &refs.head_content_ref).await?
    };

    let repo_bytes: usize = repo_collection.files.iter().map(|f| f.content.len()).sum();
    let before_budget = BatchBudget {
        max_entries: MAX_SNAPSHOT_ENTRIES.saturating_sub(repo_collection.files.len()),
        max_total_bytes: MAX_SNAPSHOT_TOTAL_BYTES.saturating_sub(repo_bytes),
    };
    let before_result = collect_before_files(
        &repo_root,
        &refs.base_sha,
        &entries,
        &numstats,
        before_budget,
    )
    .await?;
    let diff_patch = collect_diff_patch(
        &repo_root,
        &refs.base_sha,
        &refs.head_content_ref,
        opts.working_tree,
        &repo_collection.untracked_diff_patch,
    )
    .await?;

    let mut changed_files = Vec::with_capacity(entries.len() + untracked.len());
    let mut seen_changed = HashSet::with_capacity(entries.len() + untracked.len());
    let mut total_added = 0i32;
    let mut total_deleted = 0i32;

    for entry in &entries {
        seen_changed.insert(entry.path.clone());
        let stat = numstats.get(&entry.path).copied().unwrap_or_default();
        let omitted_reason = before_result
            .omitted_by_path
            .get(&entry.path)
            .or_else(|| repo_collection.omitted_by_path.get(&entry.path))
            .cloned()
            .unwrap_or_default();
        total_added = total_added.saturating_add(stat.added);
        total_deleted = total_deleted.saturating_add(stat.deleted);
        changed_files.push(RevisionChangedFile {
            path: entry.path.clone(),
            old_path: entry.old_path.clone(),
            change_type: entry.change_type,
            added_lines: stat.added,
            deleted_lines: stat.deleted,
            omitted_reason,
        });
    }

    for untracked_info in &repo_collection.untracked_meta {
        if !seen_changed.insert(untracked_info.path.clone()) {
            continue;
        }
        total_added = total_added.saturating_add(untracked_info.added_lines);
        changed_files.push(RevisionChangedFile {
            path: untracked_info.path.clone(),
            old_path: String::new(),
            change_type: FileChangeType::Added,
            added_lines: untracked_info.added_lines,
            deleted_lines: 0,
            omitted_reason: untracked_info.omitted_reason.clone(),
        });
    }

    let snapshot_origin = if opts.working_tree {
        SnapshotOrigin::WorkingTree
    } else {
        SnapshotOrigin::Commit
    };
    let tracked_file_count = repo_collection.files.len();
    let skipped_repo_files = repo_collection.skipped_count;
    let changed_after_files: Vec<&SnapshotFileEntry> = repo_collection
        .files
        .iter()
        .filter(|entry| seen_changed.contains(&entry.rel_path))
        .collect();
    check_snapshot_secrets(&changed_after_files, &before_result.files, &diff_patch)?;

    let file_count = i32::try_from(changed_files.len()).unwrap_or(i32::MAX);
    let snapshot_input = RepoSnapshotInput {
        meta: RevisionSnapshotMeta {
            base_sha: refs.base_sha.clone(),
            head_sha: refs.head_sha.clone(),
            snapshot_origin,
            changed_files,
            tracked_file_count,
            skipped_repo_files,
        },
        diff_patch,
        design_doc_md: String::new(),
        repo_files: repo_collection.files,
        before_files: before_result.files,
    };

    Ok(ReviewSnapshot {
        repo_root,
        project,
        repo_full_name: normalize_repo_full_name(&workspace.repo_full_name),
        title,
        branch,
        base_ref: refs.base_ref,
        base_sha: refs.base_sha,
        head_sha: refs.head_sha,
        snapshot_origin,
        snapshot_input,
        file_count,
        added_lines: total_added,
        deleted_lines: total_deleted,
    })
}

/// Evaluates tiny-diff, docs-only, touched paths, and languages directly from changed files.
pub fn evaluate_diff_gate(changed_files: &[RevisionChangedFile]) -> AuditManifestGate {
    let mut touched_paths_set = BTreeSet::new();
    let mut languages_set = BTreeSet::new();
    let mut non_doc_files = 0usize;
    let mut changed_lines = 0usize;

    for file in changed_files {
        if file.change_type == FileChangeType::Context
            || !file.omitted_reason.trim().is_empty()
            || is_review_lockfile(&file.path)
        {
            continue;
        }
        let clean_path = file.path.trim().replace('\\', "/");
        if clean_path.is_empty() {
            continue;
        }
        touched_paths_set.insert(clean_path.clone());
        if !is_doc_or_config_path(&clean_path) {
            non_doc_files += 1;
        }
        let added = usize::try_from(file.added_lines.max(0)).unwrap_or(0);
        let deleted = usize::try_from(file.deleted_lines.max(0)).unwrap_or(0);
        changed_lines = changed_lines.saturating_add(added.saturating_add(deleted));

        let inferred = infer_review_language(&clean_path);
        if !inferred.is_empty()
            && let Ok(lang) = normalize_language(inferred)
        {
            languages_set.insert(lang);
        }
    }

    let all_touched_paths: Vec<String> = touched_paths_set.into_iter().collect();
    let total_touched_paths = all_touched_paths.len();
    let has_infra = all_touched_paths
        .iter()
        .any(|p| krakozhia_protocol::temporal::is_infra_path(p));
    let has_perf = all_touched_paths
        .iter()
        .any(|p| krakozhia_protocol::temporal::is_perf_systems_path(p))
        || languages_set
            .iter()
            .any(|lang| matches!(lang.as_str(), "c" | "cpp" | "rust" | "sql"));
    let docs_only = !all_touched_paths.is_empty() && non_doc_files == 0;
    let tiny_diff = non_doc_files <= TINY_DIFF_MAX_NON_DOC_FILES
        && changed_lines <= TINY_DIFF_MAX_CHANGED_LINES;
    let touched_paths = all_touched_paths
        .into_iter()
        .take(krakozhia_protocol::temporal::MAX_GATE_TOUCHED_PATHS)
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
        languages: languages_set.into_iter().collect(),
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
    fn evaluate_diff_gate_classifies_tiny_docs_and_skips_lockfiles() {
        let gate = evaluate_diff_gate(&[
            RevisionChangedFile {
                path: "Cargo.lock".to_string(),
                change_type: FileChangeType::Modified,
                added_lines: 500,
                deleted_lines: 0,
                ..Default::default()
            },
            RevisionChangedFile {
                path: "src/lib.rs".to_string(),
                change_type: FileChangeType::Modified,
                added_lines: 10,
                deleted_lines: 4,
                ..Default::default()
            },
        ]);
        assert_eq!(gate.non_doc_files, 1);
        assert_eq!(gate.changed_lines, 14);
        assert!(gate.tiny_diff);
        assert!(!gate.docs_only);
        assert!(!gate.has_infra);
        assert!(gate.has_perf);
        assert_eq!(gate.total_touched_paths, 1);
        assert_eq!(gate.touched_paths, vec!["src/lib.rs"]);
        assert_eq!(gate.languages, vec!["rust"]);

        let docs = evaluate_diff_gate(&[RevisionChangedFile {
            path: "README.md".to_string(),
            change_type: FileChangeType::Modified,
            added_lines: 120,
            deleted_lines: 0,
            ..Default::default()
        }]);
        assert!(docs.docs_only);
        assert!(!docs.tiny_diff);
        assert!(!docs.has_infra);
        assert!(!docs.has_perf);

        let mut wide: Vec<RevisionChangedFile> = (0..95)
            .map(|i| RevisionChangedFile {
                path: format!("src/mod_{i:03}.txt"),
                change_type: FileChangeType::Modified,
                added_lines: 1,
                deleted_lines: 0,
                ..Default::default()
            })
            .collect();
        wide.push(RevisionChangedFile {
            path: "k8s/zz-deploy.yaml".to_string(),
            change_type: FileChangeType::Modified,
            added_lines: 5,
            deleted_lines: 0,
            ..Default::default()
        });
        let wide_gate = evaluate_diff_gate(&wide);
        assert_eq!(wide_gate.total_touched_paths, 96);
        assert_eq!(
            wide_gate.touched_paths.len(),
            krakozhia_protocol::temporal::MAX_GATE_TOUCHED_PATHS
        );
        assert!(wide_gate.has_infra);
    }
}
