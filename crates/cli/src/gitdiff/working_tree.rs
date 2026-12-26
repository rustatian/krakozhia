//! Symlink-safe working-tree file collection and synthesized diffs for untracked files.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use krakozhia_artifacts::{
    MAX_SNAPSHOT_FILE_BYTES, MAX_SNAPSHOT_METADATA_BYTES, SnapshotFileEntry, validate_relative_path,
};
use krakozhia_protocol::skill::is_review_lockfile;

use super::files::{
    BatchBudget, RepoFilesCollection, UntrackedFileMeta, count_lines, is_binary_review_data,
};
use super::parse::parse_git_null_list;
use super::refs::run_git_bytes;

enum WorkingTreeFileRead {
    Missing,
    Skipped(&'static str),
    Content(Vec<u8>),
}

/// Reads tracked files plus untracked non-ignored files once from the working tree without following symlinks.
pub(super) async fn collect_working_tree_repo_files(
    repo_root: &Path,
    untracked: &[String],
    budget: BatchBudget,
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
        let mut repo_files = Vec::with_capacity(all_paths.len().min(budget.max_entries));
        let mut verified_dirs: HashSet<PathBuf> = HashSet::new();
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
            match read_contained_working_tree_file(&root, &rel_path, &mut verified_dirs)? {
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
                    if repo_files.len() >= budget.max_entries {
                        bail!(
                            "repository exceeds maximum of {} remaining snapshot entries",
                            budget.max_entries
                        );
                    }
                    total_bytes = total_bytes.saturating_add(content.len());
                    if total_bytes > budget.max_total_bytes {
                        bail!(
                            "repository snapshot exceeds {} remaining bytes total limit",
                            budget.max_total_bytes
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

fn read_contained_working_tree_file(
    root: &Path,
    rel_path: &str,
    verified_dirs: &mut HashSet<PathBuf>,
) -> Result<WorkingTreeFileRead> {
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
        let is_parent = idx + 1 < components.len();
        if is_parent && verified_dirs.contains(&cur) {
            continue;
        }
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
        if is_parent {
            if !meta.is_dir() {
                return Ok(WorkingTreeFileRead::Skipped("submodule"));
            }
            verified_dirs.insert(cur.clone());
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
