//! Full-repo tracked file collection, `before/` snapshots, diffs, and secret scanning.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Component, Path};
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use krakozhia_artifacts::{
    MAX_SNAPSHOT_ENTRIES, MAX_SNAPSHOT_FILE_BYTES, MAX_SNAPSHOT_METADATA_BYTES,
    MAX_SNAPSHOT_TOTAL_BYTES, SnapshotFileEntry, validate_relative_path,
};
use krakozhia_protocol::review::FileChangeType;
use krakozhia_protocol::secrets::scan_secrets;
use krakozhia_protocol::skill::is_review_lockfile;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use super::parse::{GitDiffEntry, GitNumstatEntry, parse_git_null_list};
use super::refs::run_git_bytes;

const MAX_GIT_STDERR_BYTES: usize = 64 << 10;

pub(super) struct RepoFilesCollection {
    pub(super) files: Vec<SnapshotFileEntry>,
    pub(super) skipped_count: usize,
    pub(super) omitted_by_path: HashMap<String, String>,
    pub(super) untracked_meta: Vec<UntrackedFileMeta>,
    pub(super) untracked_diff_patch: String,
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

struct CatFileTarget {
    rel_path: String,
    alias_path: Option<String>,
    object_spec: String,
}

struct CatFileBatchResult {
    files: Vec<SnapshotFileEntry>,
    skipped_count: usize,
    omitted_by_path: HashMap<String, String>,
}

enum WorkingTreeFileRead {
    Missing,
    Skipped(&'static str),
    Content(Vec<u8>),
}

/// Reads all eligible tracked blobs at `tree_ref` using one `git cat-file --batch` subprocess.
pub(super) async fn collect_commit_repo_files(
    repo_root: &Path,
    tree_ref: &str,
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

    let batch = run_cat_file_batch(
        repo_root,
        targets,
        BatchBudget {
            max_entries: MAX_SNAPSHOT_ENTRIES,
            max_total_bytes: MAX_SNAPSHOT_TOTAL_BYTES,
        },
    )
    .await?;
    omitted_by_path.extend(batch.omitted_by_path);
    Ok(RepoFilesCollection {
        files: batch.files,
        skipped_count: skipped + batch.skipped_count,
        omitted_by_path,
        untracked_meta: Vec::new(),
        untracked_diff_patch: String::new(),
    })
}

/// Reads tracked files plus untracked non-ignored files once from the working tree without following symlinks.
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
    let untracked_set: HashSet<String> = untracked.iter().cloned().collect();
    let untracked_order: Vec<String> = untracked.to_vec();

    let root = repo_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut repo_files = Vec::with_capacity(all_paths.len().min(MAX_SNAPSHOT_ENTRIES));
        let mut total_bytes = 0usize;
        let mut untracked_raw_bytes = 0usize;
        let mut skipped = 0usize;
        let mut omitted_by_path = HashMap::new();
        let mut untracked_entries: HashMap<String, Result<usize, &'static str>> =
            HashMap::with_capacity(untracked_set.len());

        for rel_path in all_paths {
            let is_untracked = untracked_set.contains(&rel_path);
            if is_review_lockfile(&rel_path) {
                skipped += 1;
                omitted_by_path.insert(rel_path.clone(), "lockfile".to_string());
                if is_untracked {
                    untracked_entries.insert(rel_path, Err("lockfile"));
                }
                continue;
            }
            match read_contained_working_tree_file(&root, &rel_path)? {
                WorkingTreeFileRead::Missing => continue,
                WorkingTreeFileRead::Skipped(reason) => {
                    skipped += 1;
                    omitted_by_path.insert(rel_path.clone(), reason.to_string());
                    if is_untracked {
                        untracked_entries.insert(rel_path, Err(reason));
                    }
                    continue;
                }
                WorkingTreeFileRead::Content(content) => {
                    if repo_files.len() >= MAX_SNAPSHOT_ENTRIES {
                        bail!(
                            "repository exceeds maximum of {MAX_SNAPSHOT_ENTRIES} snapshot entries"
                        );
                    }
                    total_bytes = total_bytes.saturating_add(content.len());
                    if total_bytes > MAX_SNAPSHOT_TOTAL_BYTES {
                        bail!(
                            "repository snapshot exceeds {MAX_SNAPSHOT_TOTAL_BYTES} bytes total limit"
                        );
                    }
                    let idx = repo_files.len();
                    if is_untracked {
                        untracked_raw_bytes = untracked_raw_bytes.saturating_add(content.len());
                        if untracked_raw_bytes > MAX_SNAPSHOT_METADATA_BYTES {
                            bail!(
                                "synthesized untracked diff exceeds {MAX_SNAPSHOT_METADATA_BYTES} bytes limit"
                            );
                        }
                        untracked_entries.insert(rel_path.clone(), Ok(idx));
                    }
                    repo_files.push(SnapshotFileEntry { rel_path, content });
                }
            }
        }

        let mut untracked_meta = Vec::with_capacity(untracked_order.len());
        let mut untracked_diff_patch = String::new();
        for rel_path in untracked_order {
            match untracked_entries.remove(&rel_path) {
                Some(Ok(idx)) => {
                    let text = std::str::from_utf8(&repo_files[idx].content).unwrap_or("");
                    let line_count = count_lines(text);
                    if !untracked_diff_patch.is_empty() && !untracked_diff_patch.ends_with('\n') {
                        untracked_diff_patch.push('\n');
                    }
                    append_added_unified_diff(&mut untracked_diff_patch, &rel_path, text, line_count);
                    if untracked_diff_patch.len() > MAX_SNAPSHOT_METADATA_BYTES {
                        bail!(
                            "synthesized untracked diff exceeds {MAX_SNAPSHOT_METADATA_BYTES} bytes limit"
                        );
                    }
                    untracked_meta.push(UntrackedFileMeta {
                        path: rel_path,
                        added_lines: i32::try_from(line_count).unwrap_or(i32::MAX),
                        omitted_reason: String::new(),
                    });
                }
                Some(Err(reason)) => {
                    untracked_meta.push(UntrackedFileMeta {
                        path: rel_path,
                        added_lines: 0,
                        omitted_reason: reason.to_string(),
                    });
                }
                None => {}
            }
        }

        Ok(RepoFilesCollection {
            files: repo_files,
            skipped_count: skipped,
            omitted_by_path,
            untracked_meta,
            untracked_diff_patch,
        })
    })
    .await?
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

/// Runs a bounded `git diff` and appends already-synthesized unified diffs for untracked files.
pub(super) async fn collect_diff_patch(
    repo_root: &Path,
    base_sha: &str,
    head_content_ref: &str,
    working_tree: bool,
    untracked_diff_patch: &str,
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
    if !working_tree {
        diff_args.push(head_content_ref);
    }
    let raw_patch = run_git_bytes_bounded(repo_root, &diff_args, MAX_SNAPSHOT_METADATA_BYTES)
        .await
        .context("git diff")?;
    let mut diff_patch = String::from_utf8_lossy(&raw_patch).into_owned();
    if !untracked_diff_patch.is_empty() {
        if !diff_patch.is_empty() && !diff_patch.ends_with('\n') {
            diff_patch.push('\n');
        }
        if diff_patch.len().saturating_add(untracked_diff_patch.len()) > MAX_SNAPSHOT_METADATA_BYTES
        {
            bail!("diff.patch exceeds {MAX_SNAPSHOT_METADATA_BYTES} bytes limit");
        }
        diff_patch.push_str(untracked_diff_patch);
    }
    Ok(diff_patch)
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

async fn run_cat_file_batch(
    repo_root: &Path,
    targets: Vec<CatFileTarget>,
    budget: BatchBudget,
) -> Result<CatFileBatchResult> {
    if targets.is_empty() {
        return Ok(CatFileBatchResult {
            files: Vec::new(),
            skipped_count: 0,
            omitted_by_path: HashMap::new(),
        });
    }

    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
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
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing git cat-file stderr"))?;

    let specs: Vec<String> = targets.iter().map(|t| t.object_spec.clone()).collect();
    let writer = tokio::spawn(async move {
        for spec in specs {
            if stdin.write_all(spec.as_bytes()).await.is_err()
                || stdin.write_all(b"\n").await.is_err()
            {
                break;
            }
        }
        let _ = stdin.shutdown().await;
    });
    let stderr_task = tokio::spawn(read_stderr_capped(stderr));

    let read_result: Result<CatFileBatchResult> = async {
        let mut reader = BufReader::new(stdout);
        let mut header = String::new();
        let mut files = Vec::with_capacity(targets.len().min(MAX_SNAPSHOT_ENTRIES));
        let mut seen_paths = HashSet::with_capacity(targets.len());
        let mut total_bytes = 0usize;
        let mut skipped_count = 0usize;
        let mut omitted_by_path = HashMap::new();

        for target in targets {
            header.clear();
            let n = reader
                .read_line(&mut header)
                .await
                .context("read git cat-file header")?;
            if n == 0 {
                bail!(
                    "unexpected EOF from git cat-file --batch while reading {} ({})",
                    target.rel_path,
                    target.object_spec
                );
            }
            let line = header.trim_end_matches(['\r', '\n']);
            let parts: Vec<&str> = line.split(' ').collect();
            if parts.len() < 3 || parts[1] != "blob" {
                skipped_count += 1;
                continue;
            }
            let size: usize = parts[2]
                .parse()
                .with_context(|| format!("invalid blob size for {}: {line}", target.rel_path))?;
            if size > MAX_SNAPSHOT_FILE_BYTES {
                discard_bytes(&mut reader, size + 1).await?;
                skipped_count += 1;
                let report_path = target.alias_path.unwrap_or(target.rel_path);
                omitted_by_path.insert(report_path, "too_large".to_string());
                continue;
            }
            let mut content = vec![0u8; size];
            reader
                .read_exact(&mut content)
                .await
                .with_context(|| format!("read blob bytes for {}", target.rel_path))?;
            let mut nl = [0u8; 1];
            let _ = reader.read_exact(&mut nl).await;
            if is_binary_review_data(&content) {
                skipped_count += 1;
                let report_path = target.alias_path.unwrap_or(target.rel_path);
                omitted_by_path.insert(report_path, "binary".to_string());
                continue;
            }
            let has_rel = seen_paths.contains(&target.rel_path);
            let has_alias = target
                .alias_path
                .as_deref()
                .is_some_and(|alias| seen_paths.contains(alias));
            let mut push_entry = |path: String, data: Vec<u8>| -> Result<()> {
                if !seen_paths.insert(path.clone()) {
                    return Ok(());
                }
                if files.len() >= budget.max_entries {
                    bail!("repository exceeds maximum of {MAX_SNAPSHOT_ENTRIES} snapshot entries");
                }
                total_bytes = total_bytes.saturating_add(data.len());
                if total_bytes > budget.max_total_bytes {
                    bail!(
                        "repository snapshot exceeds {MAX_SNAPSHOT_TOTAL_BYTES} bytes total limit"
                    );
                }
                files.push(SnapshotFileEntry {
                    rel_path: path,
                    content: data,
                });
                Ok(())
            };
            if let Some(alias) = target.alias_path {
                match (has_rel, has_alias) {
                    (true, true) => {}
                    (true, false) => push_entry(alias, content)?,
                    (false, true) => push_entry(target.rel_path, content)?,
                    (false, false) => {
                        push_entry(target.rel_path, content.clone())?;
                        push_entry(alias, content)?;
                    }
                }
            } else {
                push_entry(target.rel_path, content)?;
            }
        }
        Ok(CatFileBatchResult {
            files,
            skipped_count,
            omitted_by_path,
        })
    }
    .await;

    match read_result {
        Ok(batch) => {
            let _ = writer.await;
            let status = child.wait().await.context("wait git cat-file --batch")?;
            let stderr_text = stderr_task.await.unwrap_or_default();
            if !status.success() {
                bail!(
                    "git cat-file --batch failed ({status}): {}",
                    stderr_text.trim()
                );
            }
            Ok(batch)
        }
        Err(err) => {
            writer.abort();
            let _ = writer.await;
            let _ = child.kill().await;
            let _ = child.wait().await;
            stderr_task.abort();
            let _ = stderr_task.await;
            Err(err)
        }
    }
}

async fn run_git_bytes_bounded(dir: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("execute git {:?}", args.first().copied().unwrap_or("")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing git stdout pipe"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing git stderr pipe"))?;
    let stderr_task = tokio::spawn(read_stderr_capped(stderr));

    let mut out = Vec::new();
    let read_res = stdout.take((limit + 1) as u64).read_to_end(&mut out).await;

    if let Err(err) = read_res {
        let _ = child.kill().await;
        let _ = child.wait().await;
        stderr_task.abort();
        let _ = stderr_task.await;
        return Err(err).context("read git stdout");
    }
    if out.len() > limit {
        let _ = child.kill().await;
        let _ = child.wait().await;
        stderr_task.abort();
        let _ = stderr_task.await;
        bail!("git output exceeded {limit} bytes limit");
    }

    let status = child.wait().await.context("wait git command")?;
    let stderr_text = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let trimmed = stderr_text.trim();
        if trimmed.is_empty() {
            bail!("git exited with status {status}");
        }
        bail!("git exited with status {status}: {trimmed}");
    }
    Ok(out)
}

async fn read_stderr_capped(mut stderr: impl AsyncRead + Unpin) -> String {
    let mut captured = Vec::with_capacity(MAX_GIT_STDERR_BYTES.min(4096));
    let mut chunk = [0u8; 4096];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remain = MAX_GIT_STDERR_BYTES.saturating_sub(captured.len());
                if remain > 0 {
                    captured.extend_from_slice(&chunk[..n.min(remain)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&captured).into_owned()
}

fn read_contained_working_tree_file(root: &Path, rel_path: &str) -> Result<WorkingTreeFileRead> {
    if rel_path.contains('\\') || validate_relative_path(rel_path).is_err() {
        return Ok(WorkingTreeFileRead::Skipped("submodule"));
    }
    let components: Vec<Component<'_>> = Path::new(rel_path).components().collect();
    if components.is_empty() {
        return Ok(WorkingTreeFileRead::Skipped("submodule"));
    }

    let mut cur = root.to_path_buf();
    for (idx, comp) in components.iter().enumerate() {
        let Component::Normal(seg) = comp else {
            return Ok(WorkingTreeFileRead::Skipped("submodule"));
        };
        cur.push(seg);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(WorkingTreeFileRead::Missing);
            }
            Err(err) => return Err(err).with_context(|| format!("lstat {rel_path}")),
        };
        if meta.file_type().is_symlink() {
            return Ok(WorkingTreeFileRead::Skipped("submodule"));
        }
        if idx + 1 < components.len() {
            if !meta.is_dir() {
                return Ok(WorkingTreeFileRead::Skipped("submodule"));
            }
        } else if meta.is_dir() || !meta.file_type().is_file() {
            return Ok(WorkingTreeFileRead::Skipped("submodule"));
        }
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW);
    let file = match opts.open(&cur) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorkingTreeFileRead::Missing);
        }
        #[cfg(unix)]
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            return Ok(WorkingTreeFileRead::Skipped("submodule"));
        }
        Err(err) => return Err(err).with_context(|| format!("open {rel_path}")),
    };
    let fd_meta = file
        .metadata()
        .with_context(|| format!("fstat {rel_path}"))?;
    if !fd_meta.is_file() {
        return Ok(WorkingTreeFileRead::Skipped("submodule"));
    }
    if fd_meta.len() > MAX_SNAPSHOT_FILE_BYTES as u64 {
        return Ok(WorkingTreeFileRead::Skipped("too_large"));
    }
    let mut content = Vec::with_capacity((fd_meta.len() as usize).min(MAX_SNAPSHOT_FILE_BYTES));
    file.take((MAX_SNAPSHOT_FILE_BYTES + 1) as u64)
        .read_to_end(&mut content)
        .with_context(|| format!("read {rel_path}"))?;
    if content.len() > MAX_SNAPSHOT_FILE_BYTES {
        return Ok(WorkingTreeFileRead::Skipped("too_large"));
    }
    if is_binary_review_data(&content) {
        return Ok(WorkingTreeFileRead::Skipped("binary"));
    }
    Ok(WorkingTreeFileRead::Content(content))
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

fn append_added_unified_diff(out: &mut String, rel_path: &str, content: &str, line_count: usize) {
    if line_count == 0 {
        return;
    }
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
