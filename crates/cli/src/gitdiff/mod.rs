//! Secret-scanned git diff snapshot collection for pre-push code reviews.

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use krakozhia_protocol::review::{ReviewFileInput, SnapshotOrigin};

mod files;
mod parse;
mod refs;

use self::files::{
    ChangedFileContext, build_changed_review_file, build_untracked_review_file,
    check_local_snapshot_secrets, collect_context_review_files,
};
use self::parse::{parse_git_null_list, parse_git_numstat, parse_git_raw};
use self::refs::{
    normalize_repo_full_name, resolve_git_review_refs, resolve_workspace, run_git_bytes,
    run_git_trimmed,
};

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
    /// Unchanged repository-relative files to attach as context.
    pub context: Vec<String>,
}

/// Collected diffs, full file contents, and metadata ready to upload.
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
    /// Collected file entries.
    pub files: Vec<ReviewFileInput>,
}

/// Collects a secret-checked review snapshot from the local git repository.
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
    let workspace = resolve_workspace(&repo_root, home_dir.as_deref());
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
        .context("git ls-files")?;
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

    let mut seen_paths =
        HashSet::with_capacity(entries.len() + untracked.len() + opts.context.len());
    let mut files = Vec::with_capacity(entries.len() + untracked.len() + opts.context.len());
    let changed_ctx = ChangedFileContext {
        repo_root: &repo_root,
        base_sha: &refs.base_sha,
        head_content_ref: &refs.head_content_ref,
        working_tree: opts.working_tree,
    };

    for entry in entries {
        seen_paths.insert(entry.path.clone());
        let stat = numstats.get(&entry.path).copied().unwrap_or_default();
        files.push(build_changed_review_file(&changed_ctx, entry, stat).await?);
    }
    for rel_path in untracked {
        if seen_paths.insert(rel_path.clone()) {
            files.push(build_untracked_review_file(&repo_root, &rel_path).await?);
        }
    }
    files.extend(collect_context_review_files(
        &repo_root,
        &opts.context,
        &mut seen_paths,
    )?);
    check_local_snapshot_secrets(&files)?;

    Ok(ReviewSnapshot {
        repo_root,
        project,
        repo_full_name: normalize_repo_full_name(&workspace.repo_full_name),
        title,
        branch,
        base_ref: refs.base_ref,
        base_sha: refs.base_sha,
        head_sha: refs.head_sha,
        snapshot_origin: if opts.working_tree {
            SnapshotOrigin::WorkingTree
        } else {
            SnapshotOrigin::Commit
        },
        files,
    })
}
