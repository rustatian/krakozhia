//! Git ref, worktree identity, origin remote parsing, and subprocess helpers.

use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use tokio::process::Command;

use super::ReviewOptions;

pub(super) struct GitReviewRefs {
    pub(super) base_ref: String,
    pub(super) base_sha: String,
    pub(super) head_sha: String,
    pub(super) head_content_ref: String,
}

pub(super) struct WorkspaceIdentity {
    pub(super) project: String,
    pub(super) repo_full_name: String,
}

pub(super) async fn resolve_git_review_refs(
    repo_root: &Path,
    opts: &ReviewOptions,
) -> Result<GitReviewRefs> {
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

pub(super) async fn run_git_trimmed(dir: &Path, args: &[&str]) -> Result<String> {
    let out = run_git_bytes(dir, args).await?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

pub(super) async fn run_git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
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

pub(super) fn normalize_repo_full_name(raw: &str) -> String {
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
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn resolve_workspace(
    workspace_path: &Path,
    home_dir: Option<&Path>,
) -> WorkspaceIdentity {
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
    (!before.is_empty()).then(|| PathBuf::from(before))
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
        if in_origin
            && let Some((key, val)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("url")
        {
            return val.trim().to_string();
        }
    }
    String::new()
}

fn parse_github_remote_url(raw_url: &str) -> String {
    let raw = raw_url.trim();
    let path = if let Some(after) = raw.strip_prefix("git@github.com:") {
        after
    } else if let Some((_, after_scheme)) = raw.split_once("://") {
        let Some((authority, rest)) = after_scheme.split_once('/') else {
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

pub(super) fn path_to_slash(path: &Path) -> String {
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
    }
}
