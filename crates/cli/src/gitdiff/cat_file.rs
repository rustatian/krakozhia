//! Bounded `git cat-file --batch` and bounded git stdout readers with unified child teardown.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use krakozhia_artifacts::{
    MAX_SNAPSHOT_ENTRIES, MAX_SNAPSHOT_FILE_BYTES, MAX_SNAPSHOT_TOTAL_BYTES, SnapshotFileEntry,
};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use super::files::{BatchBudget, is_binary_review_data};

const MAX_GIT_STDERR_BYTES: usize = 64 << 10;

pub(super) struct CatFileTarget {
    pub(super) rel_path: String,
    pub(super) alias_path: Option<String>,
    pub(super) object_spec: String,
}

pub(super) struct CatFileBatchResult {
    pub(super) files: Vec<SnapshotFileEntry>,
    pub(super) skipped_count: usize,
    pub(super) omitted_by_path: HashMap<String, String>,
}

pub(super) async fn run_cat_file_batch(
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

    let stdin = child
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
        let mut buffered = BufWriter::new(stdin);
        for spec in specs {
            if buffered.write_all(spec.as_bytes()).await.is_err()
                || buffered.write_all(b"\n").await.is_err()
            {
                break;
            }
        }
        let _ = buffered.flush().await;
        let mut inner = buffered.into_inner();
        let _ = inner.shutdown().await;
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
            if parts.len() < 3 {
                // Missing or ambiguous objects have no payload bytes (`<spec> missing`).
                skipped_count += 1;
                continue;
            }
            let size: usize = parts[2]
                .parse()
                .with_context(|| format!("invalid object size for {}: {line}", target.rel_path))?;
            if parts[1] != "blob" {
                // Non-blob objects (commit, tree, tag) still emit `<size>` bytes plus trailing `\n`.
                discard_bytes(&mut reader, size + 1).await?;
                skipped_count += 1;
                continue;
            }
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
            abort_git_child(&mut child, stderr_task).await;
            Err(err)
        }
    }
}

pub(super) async fn run_git_bytes_bounded(
    dir: &Path,
    args: &[&str],
    limit: usize,
) -> Result<Vec<u8>> {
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
        abort_git_child(&mut child, stderr_task).await;
        return Err(err).context("read git stdout");
    }
    if out.len() > limit {
        abort_git_child(&mut child, stderr_task).await;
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

async fn abort_git_child(child: &mut Child, stderr_task: JoinHandle<String>) {
    let _ = child.kill().await;
    let _ = child.wait().await;
    stderr_task.abort();
    let _ = stderr_task.await;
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

async fn discard_bytes<R: AsyncReadExt + Unpin>(
    reader: &mut R,
    mut remaining: usize,
) -> Result<()> {
    let mut buf = [0u8; 8192];
    while remaining > 0 {
        let want = remaining.min(buf.len());
        let n = reader.read(&mut buf[..want]).await?;
        if n == 0 {
            bail!("unexpected EOF while skipping git object");
        }
        remaining -= n;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Command as StdCommand;

    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn run_cat_file_batch_skips_non_blob_payload_without_desync() {
        let tmp = TempDir::new().unwrap();
        let run = |args: &[&str]| {
            let out = StdCommand::new("git")
                .arg("-C")
                .arg(tmp.path())
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        run(&["init", "-b", "main"]);
        std::fs::write(tmp.path().join("hello.txt"), "hello world\n").unwrap();
        run(&["add", "hello.txt"]);
        run(&["commit", "-m", "init"]);
        let commit_sha = run(&["rev-parse", "HEAD"]);
        let blob_sha = run(&["rev-parse", "HEAD:hello.txt"]);

        let res = run_cat_file_batch(
            tmp.path(),
            vec![
                CatFileTarget {
                    rel_path: "submod".to_string(),
                    alias_path: None,
                    object_spec: commit_sha,
                },
                CatFileTarget {
                    rel_path: "hello.txt".to_string(),
                    alias_path: None,
                    object_spec: blob_sha,
                },
            ],
            BatchBudget {
                max_entries: 10,
                max_total_bytes: 1024 * 1024,
            },
        )
        .await
        .unwrap();

        assert_eq!(res.skipped_count, 1);
        assert_eq!(res.files.len(), 1);
        assert_eq!(res.files[0].rel_path, "hello.txt");
        assert_eq!(res.files[0].content, b"hello world\n");
    }
}
