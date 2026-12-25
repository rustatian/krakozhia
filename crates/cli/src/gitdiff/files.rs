//! Full-repo tracked file collection, `before/` snapshots, diffs, and secret scanning.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use krakozhia_artifacts::{MAX_SNAPSHOT_FILE_BYTES, SnapshotFileEntry};
use krakozhia_protocol::review::FileChangeType;
use krakozhia_protocol::secrets::scan_secrets;
use krakozhia_protocol::skill::is_review_lockfile;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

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

pub(super) struct UntrackedFileMeta {
    pub(super) path: String,
    pub(super) added_lines: i32,
    pub(super) omitted_reason: String,
}

pub(super) struct DiffCollection {
    pub(super) diff_patch: String,
    pub(super) untracked_meta: Vec<UntrackedFileMeta>,
}

/// Reads all eligible tracked blobs at `tree_ref` using one `git cat-file --batch` subprocess.
pub(super) async fn collect_commit_repo_files(
    repo_root: &Path,
    tree_ref: &str,
) -> Result<RepoFilesCollection> {
    let raw_tree = run_git_bytes(repo_root, &["ls-tree", "-r", "-z", tree_ref])
        .await
        .with_context(|| format!("git ls-tree {tree_ref}"))?;
    let mut targets: Vec<(String, String)> = Vec::new();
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
        targets.push((path.to_string(), sha.to_string()));
    }

    if targets.is_empty() {
        return Ok(RepoFilesCollection {
            files: Vec::new(),
            skipped_count: skipped,
            omitted_by_path,
        });
    }

    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn git cat-file --batch")?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing git cat-file stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing git cat-file stdout"))?;
    let shas: Vec<String> = targets.iter().map(|(_, sha)| sha.clone()).collect();
    let writer = tokio::spawn(async move {
        for sha in shas {
            if stdin.write_all(sha.as_bytes()).await.is_err()
                || stdin.write_all(b"\n").await.is_err()
            {
                break;
            }
        }
        let _ = stdin.shutdown().await;
    });

    let mut reader = BufReader::new(stdout);
    let mut header = String::new();
    let mut repo_files = Vec::with_capacity(targets.len());

    for (path, sha) in targets {
        header.clear();
        let n = reader
            .read_line(&mut header)
            .await
            .context("read git cat-file header")?;
        if n == 0 {
            bail!("unexpected EOF from git cat-file --batch while reading {path} ({sha})");
        }
        let line = header.trim_end_matches(['\r', '\n']);
        let parts: Vec<&str> = line.split(' ').collect();
        if parts.len() < 3 || parts[1] != "blob" {
            skipped += 1;
            continue;
        }
        let size: usize = parts[2]
            .parse()
            .with_context(|| format!("invalid blob size for {path}: {line}"))?;
        if size > MAX_SNAPSHOT_FILE_BYTES {
            discard_bytes(&mut reader, size + 1).await?;
            skipped += 1;
            omitted_by_path.insert(path, "too_large".to_string());
            continue;
        }
        let mut content = vec![0u8; size];
        reader
            .read_exact(&mut content)
            .await
            .with_context(|| format!("read blob bytes for {path}"))?;
        let mut nl = [0u8; 1];
        let _ = reader.read_exact(&mut nl).await;
        if is_binary_review_data(&content) {
            skipped += 1;
            omitted_by_path.insert(path, "binary".to_string());
            continue;
        }
        repo_files.push(SnapshotFileEntry {
            rel_path: path,
            content,
        });
    }

    drop(reader);
    let _ = writer.await;
    let output = child
        .wait_with_output()
        .await
        .context("wait git cat-file --batch")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!("git cat-file --batch failed ({}): {stderr}", output.status);
    }

    Ok(RepoFilesCollection {
        files: repo_files,
        skipped_count: skipped,
        omitted_by_path,
    })
}

/// Reads tracked files plus untracked non-ignored files directly from the working tree.
pub(super) async fn collect_working_tree_repo_files(
    repo_root: &Path,
    untracked: &[String],
) -> Result<RepoFilesCollection> {
    let raw_tracked = run_git_bytes(repo_root, &["ls-files", "-z"])
        .await
        .context("git ls-files")?;
    let mut paths = parse_git_null_list(&raw_tracked);
    let mut seen = HashSet::with_capacity(paths.len() + untracked.len());
    let mut all_paths = Vec::with_capacity(paths.len() + untracked.len());
    for p in paths.drain(..).chain(untracked.iter().cloned()) {
        if seen.insert(p.clone()) {
            all_paths.push(p);
        }
    }

    let root = repo_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut repo_files = Vec::with_capacity(all_paths.len());
        let mut skipped = 0usize;
        let mut omitted_by_path = HashMap::new();
        for rel_path in all_paths {
            if is_review_lockfile(&rel_path) {
                skipped += 1;
                omitted_by_path.insert(rel_path, "lockfile".to_string());
                continue;
            }
            let Ok(full_path) = join_safe_relative(&root, &rel_path) else {
                skipped += 1;
                omitted_by_path.insert(rel_path, "submodule".to_string());
                continue;
            };
            let meta = match fs::symlink_metadata(&full_path) {
                Ok(m) => m,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(err).with_context(|| format!("lstat {rel_path}"));
                }
            };
            if meta.is_dir() || meta.file_type().is_symlink() || !meta.file_type().is_file() {
                skipped += 1;
                omitted_by_path.insert(rel_path, "submodule".to_string());
                continue;
            }
            if meta.len() > MAX_SNAPSHOT_FILE_BYTES as u64 {
                skipped += 1;
                omitted_by_path.insert(rel_path, "too_large".to_string());
                continue;
            }
            let content = fs::read(&full_path).with_context(|| format!("read {rel_path}"))?;
            if is_binary_review_data(&content) {
                skipped += 1;
                omitted_by_path.insert(rel_path, "binary".to_string());
                continue;
            }
            repo_files.push(SnapshotFileEntry { rel_path, content });
        }
        Ok(RepoFilesCollection {
            files: repo_files,
            skipped_count: skipped,
            omitted_by_path,
        })
    })
    .await?
}

/// Collects pre-change contents of modified, deleted, and renamed files from `base_sha`.
pub(super) async fn collect_before_files(
    repo_root: &Path,
    base_sha: &str,
    entries: &[GitDiffEntry],
    numstats: &HashMap<String, GitNumstatEntry>,
) -> Result<BeforeCollection> {
    let mut files = Vec::new();
    let mut omitted_by_path = HashMap::new();
    let mut seen_before = HashSet::new();

    for entry in entries {
        if is_review_lockfile(&entry.path) {
            omitted_by_path.insert(entry.path.clone(), "lockfile".to_string());
            continue;
        }
        let stat = numstats.get(&entry.path).copied().unwrap_or_default();
        if stat.binary {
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
        let spec = format!("{base_sha}:{old_ref_path}");
        let bytes = run_git_bytes(repo_root, &["show", &spec])
            .await
            .with_context(|| format!("read {old_ref_path} at {base_sha}"))?;
        if is_binary_review_data(&bytes) {
            omitted_by_path.insert(entry.path.clone(), "binary".to_string());
            continue;
        }
        if bytes.len() > MAX_SNAPSHOT_FILE_BYTES {
            omitted_by_path.insert(entry.path.clone(), "too_large".to_string());
            continue;
        }
        if seen_before.insert(old_ref_path.clone()) {
            files.push(SnapshotFileEntry {
                rel_path: old_ref_path.clone(),
                content: bytes.clone(),
            });
        }
        if !entry.old_path.is_empty()
            && entry.old_path != entry.path
            && seen_before.insert(entry.path.clone())
        {
            files.push(SnapshotFileEntry {
                rel_path: entry.path.clone(),
                content: bytes,
            });
        }
    }

    Ok(BeforeCollection {
        files,
        omitted_by_path,
    })
}

/// Runs a single `git diff` and appends synthesized unified diffs for untracked files.
pub(super) async fn collect_diff_and_untracked(
    repo_root: &Path,
    base_sha: &str,
    head_content_ref: &str,
    working_tree: bool,
    untracked: &[String],
) -> Result<DiffCollection> {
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
    if !working_tree {
        diff_args.push(head_content_ref);
    }
    let raw_patch = run_git_bytes(repo_root, &diff_args)
        .await
        .context("git diff")?;
    let mut diff_patch = String::from_utf8_lossy(&raw_patch).into_owned();
    let mut untracked_meta = Vec::with_capacity(untracked.len());

    if working_tree {
        for rel_path in untracked {
            if is_review_lockfile(rel_path) {
                untracked_meta.push(UntrackedFileMeta {
                    path: rel_path.clone(),
                    added_lines: 0,
                    omitted_reason: "lockfile".to_string(),
                });
                continue;
            }
            let full_path = join_safe_relative(repo_root, rel_path)?;
            let meta = fs::symlink_metadata(&full_path)
                .with_context(|| format!("lstat untracked {rel_path}"))?;
            if meta.is_dir() || meta.file_type().is_symlink() || !meta.file_type().is_file() {
                untracked_meta.push(UntrackedFileMeta {
                    path: rel_path.clone(),
                    added_lines: 0,
                    omitted_reason: "submodule".to_string(),
                });
                continue;
            }
            if meta.len() > MAX_SNAPSHOT_FILE_BYTES as u64 {
                untracked_meta.push(UntrackedFileMeta {
                    path: rel_path.clone(),
                    added_lines: 0,
                    omitted_reason: "too_large".to_string(),
                });
                continue;
            }
            let raw = fs::read(&full_path).with_context(|| format!("read untracked {rel_path}"))?;
            if is_binary_review_data(&raw) {
                untracked_meta.push(UntrackedFileMeta {
                    path: rel_path.clone(),
                    added_lines: 0,
                    omitted_reason: "binary".to_string(),
                });
                continue;
            }
            let content = String::from_utf8(raw).unwrap_or_default();
            let line_count = count_lines(&content);
            if !diff_patch.is_empty() && !diff_patch.ends_with('\n') {
                diff_patch.push('\n');
            }
            diff_patch.push_str(&synthesize_added_unified_diff(
                rel_path, &content, line_count,
            ));
            untracked_meta.push(UntrackedFileMeta {
                path: rel_path.clone(),
                added_lines: i32::try_from(line_count).unwrap_or(i32::MAX),
                omitted_reason: String::new(),
            });
        }
    }

    Ok(DiffCollection {
        diff_patch,
        untracked_meta,
    })
}

/// Scans changed `after` files, `before` files, and `diff_patch` for secrets before upload.
pub(super) fn check_snapshot_secrets(
    changed_after: &[&SnapshotFileEntry],
    before_files: &[SnapshotFileEntry],
    diff_patch: &str,
) -> Result<()> {
    for entry in changed_after {
        if let Ok(text) = std::str::from_utf8(&entry.content)
            && !text.is_empty()
            && let Some(hit) = scan_secrets(text)
        {
            bail!(
                "secret detected in {} (after) (line {}: {})",
                entry.rel_path,
                hit.line,
                hit.rule
            );
        }
    }
    for entry in before_files {
        if let Ok(text) = std::str::from_utf8(&entry.content)
            && !text.is_empty()
            && let Some(hit) = scan_secrets(text)
        {
            bail!(
                "secret detected in {} (before) (line {}: {})",
                entry.rel_path,
                hit.line,
                hit.rule
            );
        }
    }
    if !diff_patch.is_empty()
        && let Some(hit) = scan_secrets(diff_patch)
    {
        bail!(
            "secret detected in diff.patch (line {}: {})",
            hit.line,
            hit.rule
        );
    }
    Ok(())
}

async fn discard_bytes<R: AsyncReadExt + Unpin>(
    reader: &mut R,
    mut remaining: usize,
) -> Result<()> {
    let mut buf = [0u8; 8192];
    while remaining > 0 {
        let want = remaining.min(buf.len());
        let n = reader.read(&mut buf[..want]).await?;
        if n == 0 {
            bail!("unexpected EOF while skipping oversized git blob");
        }
        remaining -= n;
    }
    Ok(())
}

fn synthesize_added_unified_diff(rel_path: &str, content: &str, line_count: usize) -> String {
    if line_count == 0 {
        return String::new();
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{line_count} @@"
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

fn is_binary_review_data(data: &[u8]) -> bool {
    !data.is_empty() && (data.contains(&0) || std::str::from_utf8(data).is_err())
}

fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.strip_suffix('\n').unwrap_or(text).split('\n').count()
}
