//! Secret-scanned git diff snapshot collection for pre-push code reviews.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use krakozhia_api::secrets::scan_secrets;
use krakozhia_api::skills::is_review_lockfile;
use krakozhia_api::types::{
    FileChangeType, MAX_REVIEW_FILE_BYTES, ReviewFileInput, SnapshotOrigin,
};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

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

struct GitDiffEntry {
    path: String,
    old_path: String,
    change_type: FileChangeType,
    before_sha: String,
    after_sha: String,
}

#[derive(Default, Clone, Copy)]
struct GitNumstatEntry {
    added: i32,
    deleted: i32,
    binary: bool,
}

struct GitReviewRefs {
    base_ref: String,
    base_sha: String,
    head_sha: String,
    head_content_ref: String,
}

struct WorkspaceIdentity {
    project: String,
    repo_full_name: String,
}

enum WorkingTreeRead {
    Bytes(Vec<u8>),
    Omitted(&'static str),
}

struct ChangedFileContext<'a> {
    repo_root: &'a Path,
    base_sha: &'a str,
    head_content_ref: &'a str,
    working_tree: bool,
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
        if !seen_paths.insert(rel_path.clone()) {
            continue;
        }
        files.push(build_untracked_review_file(&repo_root, &rel_path).await?);
    }

    let context_files = collect_context_review_files(&repo_root, &opts.context, &mut seen_paths)?;
    files.extend(context_files);

    check_local_snapshot_secrets(&files)?;

    let snapshot_origin = if opts.working_tree {
        SnapshotOrigin::WorkingTree
    } else {
        SnapshotOrigin::Commit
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
        files,
    })
}

async fn resolve_git_review_refs(repo_root: &Path, opts: &ReviewOptions) -> Result<GitReviewRefs> {
    if let Some(range) = opts
        .range
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let Some((left_raw, right_raw)) = range.split_once("..") else {
            bail!("invalid --range {range:?}: expected <base>..<head>");
        };
        let left = left_raw.trim();
        let right = right_raw.trim();
        if left.is_empty()
            || right.is_empty()
            || right.starts_with('.')
            || left.starts_with('-')
            || right.starts_with('-')
        {
            bail!("invalid --range {range:?}: expected <base>..<head>");
        }
        let base_sha = run_git_trimmed(repo_root, &["rev-parse", "--verify", left])
            .await
            .with_context(|| format!("resolve range base {left:?}"))?;
        let head_sha = run_git_trimmed(repo_root, &["rev-parse", "--verify", right])
            .await
            .with_context(|| format!("resolve range head {right:?}"))?;
        return Ok(GitReviewRefs {
            base_ref: left.to_string(),
            base_sha,
            head_sha: head_sha.clone(),
            head_content_ref: head_sha,
        });
    }

    let base_ref = resolve_base_branch(repo_root, opts.base.as_deref()).await?;
    let head_sha = run_git_trimmed(repo_root, &["rev-parse", "--verify", "HEAD"])
        .await
        .context("resolve HEAD")?;
    let base_sha = run_git_trimmed(repo_root, &["merge-base", &base_ref, "HEAD"])
        .await
        .with_context(|| format!("compute merge-base with {base_ref}"))?;
    let head_content_ref = if opts.working_tree {
        String::new()
    } else {
        head_sha.clone()
    };
    Ok(GitReviewRefs {
        base_ref,
        base_sha,
        head_sha,
        head_content_ref,
    })
}

async fn resolve_base_branch(repo_root: &Path, explicit: Option<&str>) -> Result<String> {
    if let Some(branch) = explicit.map(str::trim).filter(|v| !v.is_empty()) {
        if branch.starts_with('-') {
            bail!("invalid base branch {branch:?}");
        }
        run_git_trimmed(repo_root, &["rev-parse", "--verify", branch])
            .await
            .with_context(|| format!("resolve base branch {branch:?}"))?;
        return Ok(branch.to_string());
    }

    let mut candidates = Vec::new();
    if let Ok(origin_head) = run_git_trimmed(
        repo_root,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .await
        && !origin_head.is_empty()
    {
        if let Some(stripped) = origin_head.strip_prefix("origin/")
            && !stripped.is_empty()
        {
            candidates.push(stripped.to_string());
        }
        candidates.push(origin_head);
    }
    candidates.push("main".to_string());
    candidates.push("master".to_string());

    for cand in candidates {
        if run_git_trimmed(repo_root, &["rev-parse", "--verify", &cand])
            .await
            .is_ok()
        {
            return Ok(cand);
        }
    }
    bail!("cannot detect base branch (tried origin/HEAD, main, master); pass --base <ref>")
}

async fn build_changed_review_file(
    ctx: &ChangedFileContext<'_>,
    entry: GitDiffEntry,
    stat: GitNumstatEntry,
) -> Result<ReviewFileInput> {
    let mut rf = ReviewFileInput {
        path: entry.path.clone(),
        old_path: entry.old_path.clone(),
        change_type: entry.change_type,
        language: infer_review_language(&entry.path).to_string(),
        added_lines: stat.added,
        deleted_lines: stat.deleted,
        before_sha: entry.before_sha,
        after_sha: entry.after_sha,
        ..Default::default()
    };

    if ctx.working_tree && entry.change_type != FileChangeType::Deleted && rf.after_sha.is_empty() {
        rf.after_sha = hash_working_tree_entry(ctx.repo_root, &entry.path).await;
    }

    if is_review_lockfile(&entry.path) {
        rf.omitted_reason = "lockfile".to_string();
        return Ok(rf);
    }
    if stat.binary {
        rf.omitted_reason = "binary".to_string();
        return Ok(rf);
    }

    let before_bytes = if entry.change_type != FileChangeType::Added {
        let old_ref_path = if entry.old_path.is_empty() {
            &entry.path
        } else {
            &entry.old_path
        };
        let spec = format!("{}:{old_ref_path}", ctx.base_sha);
        run_git_bytes(ctx.repo_root, &["show", &spec])
            .await
            .with_context(|| format!("read {old_ref_path} at {}", ctx.base_sha))?
    } else {
        Vec::new()
    };

    let after_bytes = if entry.change_type != FileChangeType::Deleted {
        if ctx.working_tree {
            match read_working_tree_entry(ctx.repo_root, &entry.path)? {
                WorkingTreeRead::Omitted(reason) => {
                    rf.omitted_reason = reason.to_string();
                    return Ok(rf);
                }
                WorkingTreeRead::Bytes(bytes) => bytes,
            }
        } else {
            let spec = format!("{}:{}", ctx.head_content_ref, entry.path);
            run_git_bytes(ctx.repo_root, &["show", &spec])
                .await
                .with_context(|| format!("read {} at {}", entry.path, ctx.head_content_ref))?
        }
    } else {
        Vec::new()
    };

    if is_binary_review_data(&before_bytes) || is_binary_review_data(&after_bytes) {
        rf.omitted_reason = "binary".to_string();
        return Ok(rf);
    }
    if before_bytes.len() > MAX_REVIEW_FILE_BYTES || after_bytes.len() > MAX_REVIEW_FILE_BYTES {
        rf.omitted_reason = "too_large".to_string();
        return Ok(rf);
    }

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
        ctx.base_sha,
    ];
    if !ctx.working_tree {
        diff_args.push(ctx.head_content_ref);
    }
    diff_args.push("--");
    if entry.change_type == FileChangeType::Renamed
        && !entry.old_path.is_empty()
        && entry.old_path != entry.path
    {
        diff_args.push(&entry.old_path);
        diff_args.push(&entry.path);
    } else {
        diff_args.push(&entry.path);
    }
    let diff_raw = run_git_bytes(ctx.repo_root, &diff_args)
        .await
        .with_context(|| format!("git diff for {}", entry.path))?;
    if is_binary_review_data(&diff_raw) {
        rf.omitted_reason = "binary".to_string();
        return Ok(rf);
    }

    rf.before_content = String::from_utf8(before_bytes).unwrap_or_default();
    rf.after_content = String::from_utf8(after_bytes).unwrap_or_default();
    rf.unified_diff = String::from_utf8(diff_raw).unwrap_or_default();
    Ok(rf)
}

fn read_working_tree_entry(repo_root: &Path, rel_path: &str) -> Result<WorkingTreeRead> {
    let full_path = join_safe_relative(repo_root, rel_path)?;
    let meta = fs::symlink_metadata(&full_path).with_context(|| format!("stat {rel_path}"))?;
    if meta.is_dir() {
        return Ok(WorkingTreeRead::Omitted("submodule"));
    }
    if meta.file_type().is_symlink() {
        let target = fs::read_link(&full_path).with_context(|| format!("readlink {rel_path}"))?;
        return Ok(WorkingTreeRead::Bytes(
            target.to_string_lossy().into_owned().into_bytes(),
        ));
    }
    if meta.len() > MAX_REVIEW_FILE_BYTES as u64 {
        return Ok(WorkingTreeRead::Omitted("too_large"));
    }
    let data = fs::read(&full_path).with_context(|| format!("read {rel_path}"))?;
    Ok(WorkingTreeRead::Bytes(data))
}

async fn build_untracked_review_file(repo_root: &Path, rel_path: &str) -> Result<ReviewFileInput> {
    let mut rf = ReviewFileInput {
        path: rel_path.to_string(),
        change_type: FileChangeType::Added,
        language: infer_review_language(rel_path).to_string(),
        after_sha: hash_working_tree_entry(repo_root, rel_path).await,
        ..Default::default()
    };
    if is_review_lockfile(rel_path) {
        rf.omitted_reason = "lockfile".to_string();
        return Ok(rf);
    }

    let raw = match read_working_tree_entry(repo_root, rel_path)? {
        WorkingTreeRead::Omitted(reason) => {
            rf.omitted_reason = reason.to_string();
            return Ok(rf);
        }
        WorkingTreeRead::Bytes(bytes) => bytes,
    };
    if is_binary_review_data(&raw) {
        rf.omitted_reason = "binary".to_string();
        return Ok(rf);
    }
    if raw.len() > MAX_REVIEW_FILE_BYTES {
        rf.omitted_reason = "too_large".to_string();
        return Ok(rf);
    }

    let content = String::from_utf8(raw).unwrap_or_default();
    let line_count = count_lines(&content);
    rf.added_lines = i32::try_from(line_count).unwrap_or(i32::MAX);
    rf.unified_diff = synthesize_added_unified_diff(rel_path, &content, line_count);
    rf.after_content = content;
    Ok(rf)
}

fn synthesize_added_unified_diff(rel_path: &str, content: &str, line_count: usize) -> String {
    if line_count == 0 {
        return String::new();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{line_count} @@"
    );
    let trimmed = content.strip_suffix('\n').unwrap_or(content);
    for line in trimmed.split('\n') {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if !content.ends_with('\n') {
        out.push_str("\\ No newline at end of file\n");
    }
    out
}

fn collect_context_review_files(
    repo_root: &Path,
    raw_paths: &[String],
    seen: &mut HashSet<String>,
) -> Result<Vec<ReviewFileInput>> {
    if raw_paths.is_empty() {
        return Ok(Vec::new());
    }
    let clean_repo = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let mut out = Vec::new();

    for raw in raw_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let joined = join_safe_relative(&clean_repo, trimmed)
            .with_context(|| format!("context file {raw:?}"))?;
        let rel = joined
            .strip_prefix(&clean_repo)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| anyhow::anyhow!("context file {raw:?} escapes repository root"))?;
        let resolved =
            fs::canonicalize(&joined).with_context(|| format!("context file {raw:?}"))?;
        if !resolved.starts_with(&clean_repo) || resolved == clean_repo {
            bail!("context file {raw:?} resolves outside repository root");
        }
        let meta = fs::metadata(&resolved).with_context(|| format!("context file {raw:?}"))?;
        if meta.is_dir() {
            bail!("context path {raw:?} is a directory");
        }

        let repo_rel = path_to_slash(rel);
        if !seen.insert(repo_rel.clone()) {
            continue;
        }

        let mut rf = ReviewFileInput {
            path: repo_rel.clone(),
            change_type: FileChangeType::Context,
            language: infer_review_language(&repo_rel).to_string(),
            ..Default::default()
        };
        if meta.len() > MAX_REVIEW_FILE_BYTES as u64 {
            rf.omitted_reason = "too_large".to_string();
            out.push(rf);
            continue;
        }
        let raw_bytes =
            fs::read(&resolved).with_context(|| format!("read context file {raw:?}"))?;
        if is_binary_review_data(&raw_bytes) {
            rf.omitted_reason = "binary".to_string();
            out.push(rf);
            continue;
        }
        rf.after_content = String::from_utf8(raw_bytes).unwrap_or_default();
        out.push(rf);
    }

    Ok(out)
}

fn join_safe_relative(root: &Path, raw: &str) -> Result<PathBuf> {
    if raw.contains('\\') || raw.contains('\0') {
        bail!("{raw:?} must be a relative path inside the repository");
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        bail!("{raw:?} must be a relative path inside the repository");
    }
    let mut joined = root.to_path_buf();
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(seg) => {
                joined.push(seg);
                has_normal = true;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("{raw:?} escapes repository root");
            }
        }
    }
    if !has_normal {
        bail!("{raw:?} must name a file inside the repository");
    }
    Ok(joined)
}

fn check_local_snapshot_secrets(files: &[ReviewFileInput]) -> Result<()> {
    for file in files {
        if !file.omitted_reason.is_empty() {
            continue;
        }
        let parts = [
            ("after", file.after_content.as_str()),
            ("before", file.before_content.as_str()),
        ];
        for (label, text) in parts {
            if text.is_empty() {
                continue;
            }
            if let Some(hit) = scan_secrets(text) {
                bail!(
                    "secret detected in {} ({label}) (line {}: {})",
                    file.path,
                    hit.line,
                    hit.rule
                );
            }
        }
    }
    Ok(())
}

fn normalize_git_blob_sha(raw: &str) -> String {
    let clean = raw.trim();
    if clean.is_empty() || clean.bytes().all(|b| b == b'0') {
        String::new()
    } else {
        clean.to_string()
    }
}

async fn hash_working_tree_entry(repo_root: &Path, rel_path: &str) -> String {
    let Ok(full_path) = join_safe_relative(repo_root, rel_path) else {
        return String::new();
    };
    let Ok(meta) = fs::symlink_metadata(&full_path) else {
        return String::new();
    };
    if meta.is_dir() {
        return String::new();
    }
    if meta.file_type().is_symlink() {
        let Ok(target) = fs::read_link(&full_path) else {
            return String::new();
        };
        let target_text = target.to_string_lossy();
        let Ok(mut child) = Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args(["hash-object", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return String::new();
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(target_text.as_bytes()).await;
        }
        let Ok(output) = child.wait_with_output().await else {
            return String::new();
        };
        if !output.status.success() {
            return String::new();
        }
        return normalize_git_blob_sha(&String::from_utf8_lossy(&output.stdout));
    }
    run_git_trimmed(repo_root, &["hash-object", "--", rel_path])
        .await
        .map(|s| normalize_git_blob_sha(&s))
        .unwrap_or_default()
}

fn parse_git_raw(raw: &[u8]) -> Result<Vec<GitDiffEntry>> {
    let tokens = parse_git_null_list(raw);
    let mut entries = Vec::with_capacity(tokens.len() / 2);
    let mut idx = 0usize;

    while idx < tokens.len() {
        let meta = &tokens[idx];
        idx += 1;
        if meta.is_empty() {
            continue;
        }
        let Some(trimmed) = meta.strip_prefix(':') else {
            bail!("unexpected git diff --raw metadata token {meta:?}");
        };
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() != 5 || fields[4].is_empty() {
            bail!("invalid git diff --raw metadata token {meta:?}");
        }
        let before_sha = normalize_git_blob_sha(fields[2]);
        let after_sha = normalize_git_blob_sha(fields[3]);
        let status = fields[4];

        match status.as_bytes()[0] {
            b'R' | b'C' => {
                if idx + 1 >= tokens.len() {
                    bail!("unexpected end of git diff --raw output at {status:?}");
                }
                let old_path = tokens[idx].clone();
                let new_path = tokens[idx + 1].clone();
                idx += 2;
                let change_type = if status.starts_with('C') {
                    FileChangeType::Added
                } else {
                    FileChangeType::Renamed
                };
                entries.push(GitDiffEntry {
                    path: new_path,
                    old_path,
                    change_type,
                    before_sha,
                    after_sha,
                });
            }
            b'A' => {
                if idx >= tokens.len() {
                    bail!("unexpected end of git diff --raw output after A");
                }
                entries.push(GitDiffEntry {
                    path: tokens[idx].clone(),
                    old_path: String::new(),
                    change_type: FileChangeType::Added,
                    before_sha,
                    after_sha,
                });
                idx += 1;
            }
            b'D' => {
                if idx >= tokens.len() {
                    bail!("unexpected end of git diff --raw output after D");
                }
                entries.push(GitDiffEntry {
                    path: tokens[idx].clone(),
                    old_path: String::new(),
                    change_type: FileChangeType::Deleted,
                    before_sha,
                    after_sha,
                });
                idx += 1;
            }
            _ => {
                if idx >= tokens.len() {
                    bail!("unexpected end of git diff --raw output after {status:?}");
                }
                entries.push(GitDiffEntry {
                    path: tokens[idx].clone(),
                    old_path: String::new(),
                    change_type: FileChangeType::Modified,
                    before_sha,
                    after_sha,
                });
                idx += 1;
            }
        }
    }

    Ok(entries)
}

fn parse_git_numstat(raw: &[u8]) -> HashMap<String, GitNumstatEntry> {
    let tokens = parse_git_null_list(raw);
    let mut out = HashMap::with_capacity(tokens.len());
    let mut idx = 0usize;

    while idx < tokens.len() {
        let tok = &tokens[idx];
        idx += 1;
        let Some((added_raw, rest)) = tok.split_once('\t') else {
            continue;
        };
        let Some((deleted_raw, path_raw)) = rest.split_once('\t') else {
            continue;
        };
        let file_path = if path_raw.is_empty() {
            // In git diff --numstat -z, renames emit "<add>\t<del>\t\0<old>\0<new>\0".
            if idx + 1 >= tokens.len() {
                break;
            }
            let new_path = tokens[idx + 1].clone();
            idx += 2;
            new_path
        } else {
            path_raw.to_string()
        };

        let entry = if added_raw == "-" || deleted_raw == "-" {
            GitNumstatEntry {
                added: 0,
                deleted: 0,
                binary: true,
            }
        } else {
            GitNumstatEntry {
                added: added_raw.parse().unwrap_or(0),
                deleted: deleted_raw.parse().unwrap_or(0),
                binary: false,
            }
        };
        out.insert(file_path, entry);
    }

    out
}

fn parse_git_null_list(raw: &[u8]) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    let trimmed = raw.strip_suffix(&[0]).unwrap_or(raw);
    let parts: Vec<&[u8]> = trimmed.split(|b| *b == 0).collect();
    if parts.len() == 1 && parts[0].is_empty() {
        return Vec::new();
    }
    parts
        .into_iter()
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

async fn run_git_trimmed(dir: &Path, args: &[&str]) -> Result<String> {
    let out = run_git_bytes(dir, args).await?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

async fn run_git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await
        .with_context(|| format!("execute git {:?}", args.first().copied().unwrap_or("")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            bail!("git exited with status {}", output.status);
        }
        bail!("git exited with status {}: {stderr}", output.status);
    }
    Ok(output.stdout)
}

fn is_binary_review_data(data: &[u8]) -> bool {
    if data.is_empty() {
        return false;
    }
    data.contains(&0) || std::str::from_utf8(data).is_err()
}

fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.strip_suffix('\n').unwrap_or(text).split('\n').count()
}

fn infer_review_language(repo_path: &str) -> &'static str {
    let normalized = repo_path.replace('\\', "/");
    let trimmed = normalized.trim();
    let base = trimmed
        .rsplit_once('/')
        .map_or(trimmed, |(_, file)| file)
        .to_ascii_lowercase();
    if base == "dockerfile" || base.starts_with("dockerfile.") {
        return "docker";
    }
    let ext = base.rsplit_once('.').map_or("", |(_, extension)| extension);
    match ext {
        "go" => "go",
        "rs" => "rust",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => "cpp",
        "php" => "php",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "sql" => "sql",
        "yaml" | "yml" => "yaml",
        "json" => "json",
        "md" | "mdx" => "markdown",
        "sh" | "bash" | "zsh" | "fish" => "shell",
        "toml" => "toml",
        "html" | "htm" => "html",
        "css" => "css",
        "swift" => "swift",
        "py" => "python",
        "tf" | "hcl" => "terraform",
        "rb" => "ruby",
        "kt" => "kotlin",
        "cs" => "csharp",
        "proto" => "protobuf",
        _ => "",
    }
}

fn normalize_repo_full_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let clean = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let Some((owner, repo)) = clean.split_once('/') else {
        return String::new();
    };
    if is_safe_repo_segment(owner) && is_safe_repo_segment(repo) {
        format!("{owner}/{repo}")
    } else {
        String::new()
    }
}

fn is_safe_repo_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." {
        return false;
    }
    seg.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn resolve_workspace(workspace_path: &Path, home_dir: Option<&Path>) -> WorkspaceIdentity {
    let cleaned = strip_worktree_path(workspace_path);
    if cleaned.as_os_str().is_empty() || cleaned.parent().is_none() {
        return WorkspaceIdentity {
            project: "general".to_string(),
            repo_full_name: String::new(),
        };
    }
    if let Some(home) = home_dir
        && cleaned == home
    {
        return WorkspaceIdentity {
            project: "home".to_string(),
            repo_full_name: String::new(),
        };
    }

    let mut cur = cleaned.as_path();
    loop {
        if let Some(home) = home_dir
            && cur == home
        {
            break;
        }
        let git_path = cur.join(".git");
        if let Ok(meta) = fs::metadata(&git_path) {
            if !meta.is_dir() {
                if let Some(main_root) = resolve_git_worktree_root(cur, &git_path) {
                    let config_path = main_root.join(".git").join("config");
                    return WorkspaceIdentity {
                        project: sanitize_project_name(basename(&main_root)),
                        repo_full_name: parse_github_remote_url(&read_origin_url(&config_path)),
                    };
                }
                return WorkspaceIdentity {
                    project: sanitize_project_name(basename(cur)),
                    repo_full_name: String::new(),
                };
            }
            let config_path = git_path.join("config");
            return WorkspaceIdentity {
                project: sanitize_project_name(basename(cur)),
                repo_full_name: parse_github_remote_url(&read_origin_url(&config_path)),
            };
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => break,
        }
    }

    WorkspaceIdentity {
        project: sanitize_project_name(basename(&cleaned)),
        repo_full_name: String::new(),
    }
}

fn strip_worktree_path(clean: &Path) -> PathBuf {
    let slashed = path_to_slash(clean);
    let mut best = slashed.len();
    for marker in [
        "/.claude/worktrees/",
        "/.delta/worktrees/",
        "/.worktrees/",
        "/.git/worktrees/",
    ] {
        if let Some(idx) = slashed.find(marker)
            && idx > 0
            && idx < best
        {
            best = idx;
        }
    }
    if best < slashed.len() {
        PathBuf::from(&slashed[..best])
    } else {
        clean.to_path_buf()
    }
}

fn resolve_git_worktree_root(worktree_dir: &Path, git_file: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(git_file).ok()?;
    let first_line = raw.lines().next()?.trim();
    let git_dir_raw = first_line.strip_prefix("gitdir:")?.trim();
    if git_dir_raw.is_empty() {
        return None;
    }
    let git_dir = PathBuf::from(git_dir_raw);
    let abs_git_dir = if git_dir.is_absolute() {
        git_dir
    } else {
        worktree_dir.join(git_dir)
    };
    let clean_git_dir =
        fs::canonicalize(&abs_git_dir).unwrap_or_else(|_| normalize_path_lexical(&abs_git_dir));
    let slashed = path_to_slash(&clean_git_dir);
    let (before, _) = slashed.split_once("/.git/worktrees/")?;
    if before.is_empty() {
        return None;
    }
    Some(PathBuf::from(before))
}

fn normalize_path_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(component.as_os_str()),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn read_origin_url(config_path: &Path) -> String {
    let Ok(raw) = fs::read_to_string(config_path) else {
        return String::new();
    };
    let mut in_origin = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_origin = trimmed == "[remote \"origin\"]";
            continue;
        }
        if !in_origin {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("url")
        {
            return val.trim().to_string();
        }
    }
    String::new()
}

fn parse_github_remote_url(raw_url: &str) -> String {
    let raw = raw_url.trim();
    if raw.is_empty() {
        return String::new();
    }
    let path = if let Some(after) = raw.strip_prefix("git@github.com:") {
        after
    } else if let Some((_, after_scheme)) = raw.split_once("://") {
        let authority_and_path = after_scheme.split_once('/');
        let Some((authority, rest)) = authority_and_path else {
            return String::new();
        };
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = host_port.split_once(':').map_or(host_port, |(h, _)| h);
        if !host.eq_ignore_ascii_case("github.com") {
            return String::new();
        }
        rest
    } else {
        return String::new();
    };
    let clean = path
        .trim_start_matches('/')
        .trim_end_matches('/')
        .trim_end_matches(".git");
    let Some((owner, repo)) = clean.split_once('/') else {
        return String::new();
    };
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return String::new();
    }
    format!("{owner}/{repo}")
}

fn basename(path: &Path) -> &str {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("general")
}

fn sanitize_project_name(name: &str) -> String {
    let replaced = name.trim().replace(['/', ' '], "-");
    if replaced.is_empty() || replaced == "." || replaced == ".." {
        "general".to_string()
    } else {
        replaced
    }
}

fn path_to_slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn resolve_git_worktree_root_normalizes_relative_gitdir() {
        let tmp = TempDir::new().expect("create tempdir");
        let repo_root = tmp.path().join("repo");
        let wt_dir = repo_root.join(".worktrees").join("feat");
        fs::create_dir_all(&wt_dir).expect("create worktree dir");
        let git_file = wt_dir.join(".git");
        fs::write(&git_file, "gitdir: ../../.git/worktrees/feat\n").expect("write .git file");

        let resolved =
            resolve_git_worktree_root(&wt_dir, &git_file).expect("resolve worktree root");
        assert_eq!(resolved, repo_root);
        assert_eq!(basename(&resolved), "repo");
    }
}
