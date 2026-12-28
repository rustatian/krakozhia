//! Git ref resolution, git-native worktree/remote identity, and bounded subprocess helpers.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use krakozhia_artifacts::MAX_SNAPSHOT_METADATA_BYTES;
use krakozhia_protocol::kb::repo_slug_from_full_name;
use krakozhia_protocol::review::normalize_repo_full_name;

use super::ReviewOptions;
use super::cat_file::run_git_bytes_bounded;
use crate::non_empty;

pub(super) struct GitReviewRefs {
    pub(super) base_ref: String,
    pub(super) base_sha: String,
    pub(super) head_sha: String,
}

pub(super) struct WorkspaceIdentity {
    pub(super) project: String,
    pub(super) repo_full_name: String,
}

pub(super) async fn resolve_git_review_refs(
    repo_root: &Path,
    opts: &ReviewOptions,
) -> Result<GitReviewRefs> {
    if let Some(range) = non_empty(opts.range.as_deref()) {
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
            head_sha,
        });
    }

    let base_ref = resolve_base_branch(repo_root, opts.base.as_deref()).await?;
    let head_sha = run_git_trimmed(repo_root, &["rev-parse", "--verify", "HEAD"])
        .await
        .context("resolve HEAD")?;
    let base_sha = run_git_trimmed(repo_root, &["merge-base", &base_ref, "HEAD"])
        .await
        .with_context(|| format!("compute merge-base with {base_ref}"))?;
    Ok(GitReviewRefs {
        base_ref,
        base_sha,
        head_sha,
    })
}

async fn resolve_base_branch(repo_root: &Path, explicit: Option<&str>) -> Result<String> {
    if let Some(branch) = non_empty(explicit) {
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
    run_git_bytes_bounded(dir, args, MAX_SNAPSHOT_METADATA_BYTES).await
}

/// Resolves canonical project name and GitHub `owner/repo` using native `git rev-parse` and `git config`.
pub(super) async fn resolve_workspace(repo_root: &Path) -> WorkspaceIdentity {
    let common_dir = run_git_trimmed(
        repo_root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    .ok()
    .filter(|raw| !raw.is_empty())
    .map(PathBuf::from);

    let main_root = common_dir
        .as_deref()
        .filter(|dir| dir.file_name().is_some_and(|name| name == ".git"))
        .and_then(Path::parent)
        .unwrap_or(repo_root);

    let origin_url = run_git_trimmed(repo_root, &["config", "--get", "remote.origin.url"])
        .await
        .unwrap_or_default();

    let repo_full_name = parse_github_remote_url(&origin_url);
    let dir_name = main_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("general");
    let project = repo_slug_from_full_name(&repo_full_name)
        .unwrap_or_else(|| sanitize_project_name(dir_name));
    WorkspaceIdentity {
        project,
        repo_full_name,
    }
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
    normalize_repo_full_name(path.trim_matches('/'))
}

fn sanitize_project_name(name: &str) -> String {
    let replaced = name.trim().replace(['/', ' '], "-");
    if replaced.is_empty() || replaced == "." || replaced == ".." {
        "general".to_string()
    } else {
        replaced
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn resolve_workspace_handles_linked_worktree_and_github_origin() {
        let tmp = TempDir::new().unwrap();
        let main_repo = tmp.path().join("my-project");
        std::fs::create_dir_all(&main_repo).unwrap();
        git(&main_repo, &["init", "-b", "main"]);
        git(&main_repo, &["config", "user.email", "t@example.com"]);
        git(&main_repo, &["config", "user.name", "Tester"]);
        git(
            &main_repo,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:rustatian/krakozhia.git",
            ],
        );
        std::fs::write(main_repo.join("README.md"), "hi\n").unwrap();
        git(&main_repo, &["add", "README.md"]);
        git(&main_repo, &["commit", "-m", "init"]);

        let wt_dir = tmp.path().join("wt-branch");
        git(
            &main_repo,
            &["worktree", "add", "-b", "feat", wt_dir.to_str().unwrap()],
        );

        let id = resolve_workspace(&wt_dir).await;
        assert_eq!(id.project, "krakozhia");
        assert_eq!(id.repo_full_name, "rustatian/krakozhia");
    }

    #[tokio::test]
    async fn resolve_workspace_derives_project_from_github_remote_or_dir_name() {
        let cases = [
            (
                "rapira-benchmarks",
                Some("git@github.com:rapira-rs/benchmarks.git"),
                "benchmarks",
                "rapira-rs/benchmarks",
            ),
            (
                "redlamp-me",
                Some("https://github.com/rustatian/redlamp.me.git"),
                "redlamp.me",
                "rustatian/redlamp.me",
            ),
            ("local-tool", None, "local-tool", ""),
            (
                "local-tool",
                Some("git@gitlab.com:org/tool.git"),
                "local-tool",
                "",
            ),
        ];

        for (dir_name, remote_url, expected_project, expected_repo) in cases {
            let tmp = TempDir::new().unwrap();
            let repo_dir = tmp.path().join(dir_name);
            std::fs::create_dir_all(&repo_dir).unwrap();
            git(&repo_dir, &["init", "-b", "main"]);
            if let Some(url) = remote_url {
                git(&repo_dir, &["remote", "add", "origin", url]);
            }

            let id = resolve_workspace(&repo_dir).await;
            assert_eq!(
                id.project, expected_project,
                "dir={dir_name}, remote={remote_url:?}"
            );
            assert_eq!(
                id.repo_full_name, expected_repo,
                "dir={dir_name}, remote={remote_url:?}"
            );
        }
    }
}
