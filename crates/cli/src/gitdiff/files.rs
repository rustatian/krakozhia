//! Changed, untracked, and context file collection with local secret scanning.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use krakozhia_protocol::lang::infer_review_language;
use krakozhia_protocol::review::{FileChangeType, MAX_REVIEW_FILE_BYTES, ReviewFileInput};
use krakozhia_protocol::secrets::scan_secrets;
use krakozhia_protocol::skill::is_review_lockfile;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use super::parse::{GitDiffEntry, GitNumstatEntry, normalize_git_blob_sha};
use super::refs::{path_to_slash, run_git_bytes, run_git_trimmed};

pub(super) struct ChangedFileContext<'a> {
    pub(super) repo_root: &'a Path,
    pub(super) base_sha: &'a str,
    pub(super) head_content_ref: &'a str,
    pub(super) working_tree: bool,
}

enum WorkingTreeRead {
    Bytes(Vec<u8>),
    Omitted(&'static str),
}

pub(super) async fn build_changed_review_file(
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

pub(super) async fn build_untracked_review_file(
    repo_root: &Path,
    rel_path: &str,
) -> Result<ReviewFileInput> {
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

pub(super) fn collect_context_review_files(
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

pub(super) fn check_local_snapshot_secrets(files: &[ReviewFileInput]) -> Result<()> {
    for file in files {
        if !file.omitted_reason.is_empty() {
            continue;
        }
        for (label, text) in [
            ("after", file.after_content.as_str()),
            ("before", file.before_content.as_str()),
        ] {
            if !text.is_empty()
                && let Some(hit) = scan_secrets(text)
            {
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
    Ok(WorkingTreeRead::Bytes(
        fs::read(&full_path).with_context(|| format!("read {rel_path}"))?,
    ))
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

fn join_safe_relative(root: &Path, raw: &str) -> Result<PathBuf> {
    if raw.contains('\\') || raw.contains('\0') || Path::new(raw).is_absolute() {
        bail!("{raw:?} must be a relative path inside the repository");
    }
    let mut joined = root.to_path_buf();
    let mut has_normal = false;
    for component in Path::new(raw).components() {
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
            let _ = stdin.write_all(target.to_string_lossy().as_bytes()).await;
        }
        let Ok(output) = child.wait_with_output().await else {
            return String::new();
        };
        return if output.status.success() {
            normalize_git_blob_sha(&String::from_utf8_lossy(&output.stdout))
        } else {
            String::new()
        };
    }
    run_git_trimmed(repo_root, &["hash-object", "--", rel_path])
        .await
        .map(|s| normalize_git_blob_sha(&s))
        .unwrap_or_default()
}

fn is_binary_review_data(data: &[u8]) -> bool {
    !data.is_empty() && (data.contains(&0) || std::str::from_utf8(data).is_err())
}

fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.strip_suffix('\n').unwrap_or(text).split('\n').count()
}
