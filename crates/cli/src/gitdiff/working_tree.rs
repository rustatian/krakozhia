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
    BatchBudget, RepoFilesCollection, UntrackedDiffPatch, UntrackedFileMeta, is_binary_review_data,
};
use super::parse::parse_git_null_list;
use super::refs::run_git_bytes;

enum WorkingTreeFileRead {
    Missing,
    Skipped(&'static str),
    Content(Vec<u8>),
}

struct WorkingTreeTarget {
    rel_path: String,
    is_untracked: bool,
}

/// Reads tracked and untracked non-ignored files once from the working tree without following symlinks.
pub(super) async fn collect_working_tree_repo_files(
    repo_root: &Path,
    untracked: &[String],
    budget: BatchBudget,
) -> Result<RepoFilesCollection> {
    let raw_tracked = run_git_bytes(repo_root, &["ls-files", "-z"])
        .await
        .context("git ls-files")?;
    let tracked = parse_git_null_list(&raw_tracked);
    let total_candidates = tracked.len() + untracked.len();
    let mut seen = HashSet::with_capacity(total_candidates);
    let mut targets = Vec::with_capacity(total_candidates);
    for rel_path in tracked {
        if seen.insert(rel_path.clone()) {
            targets.push(WorkingTreeTarget {
                rel_path,
                is_untracked: false,
            });
        }
    }
    for rel_path in untracked {
        if seen.insert(rel_path.clone()) {
            targets.push(WorkingTreeTarget {
                rel_path: rel_path.clone(),
                is_untracked: true,
            });
        }
    }

    let untracked_cap = untracked.len();
    let root = repo_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut repo_files = Vec::with_capacity(targets.len().min(budget.max_entries));
        let mut verified_dirs: HashSet<PathBuf> = HashSet::new();
        let mut total_bytes = 0usize;
        let mut skipped = 0usize;
        let mut omitted_by_path = HashMap::new();
        let mut untracked_meta = Vec::with_capacity(untracked_cap);
        let mut untracked_patches = Vec::with_capacity(untracked_cap);
        let mut untracked_patch_bytes = 0usize;

        for target in targets {
            let skip_reason = if is_review_lockfile(&target.rel_path) {
                "lockfile"
            } else {
                match read_contained_working_tree_file(&root, &target.rel_path, &mut verified_dirs)?
                {
                    WorkingTreeFileRead::Missing => continue,
                    WorkingTreeFileRead::Skipped(reason) => reason,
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
                        if target.is_untracked {
                            let text = std::str::from_utf8(&content).unwrap_or("");
                            let line_count = count_lines(text);
                            let mut patch = String::new();
                            append_added_unified_diff(&mut patch, &target.rel_path, text, line_count);
                            untracked_patch_bytes = untracked_patch_bytes.saturating_add(patch.len());
                            if untracked_patch_bytes > MAX_SNAPSHOT_METADATA_BYTES {
                                bail!(
                                    "synthesized untracked diff exceeds {MAX_SNAPSHOT_METADATA_BYTES} bytes limit"
                                );
                            }
                            if !patch.is_empty() {
                                untracked_patches.push(UntrackedDiffPatch {
                                    path: target.rel_path.clone(),
                                    patch,
                                });
                            }
                            untracked_meta.push(UntrackedFileMeta {
                                path: target.rel_path.clone(),
                                added_lines: i32::try_from(line_count).unwrap_or(i32::MAX),
                                omitted_reason: String::new(),
                            });
                        }
                        repo_files.push(SnapshotFileEntry {
                            rel_path: target.rel_path,
                            content,
                        });
                        continue;
                    }
                }
            };

            skipped += 1;
            if target.is_untracked {
                untracked_meta.push(UntrackedFileMeta {
                    path: target.rel_path.clone(),
                    added_lines: 0,
                    omitted_reason: skip_reason.to_string(),
                });
            }
            omitted_by_path.insert(target.rel_path, skip_reason.to_string());
        }

        Ok(RepoFilesCollection {
            files: repo_files,
            skipped_count: skipped,
            omitted_by_path,
            untracked_meta,
            untracked_patches,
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
    let mut components = Path::new(rel_path).components().peekable();
    if components.peek().is_none() {
        return Ok(WorkingTreeFileRead::Skipped("submodule"));
    }

    let mut cur = root.to_path_buf();
    while let Some(comp) = components.next() {
        let Component::Normal(seg) = comp else {
            return Ok(WorkingTreeFileRead::Skipped("submodule"));
        };
        cur.push(seg);
        let is_parent = components.peek().is_some();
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

fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.strip_suffix('\n').unwrap_or(text).split('\n').count()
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
