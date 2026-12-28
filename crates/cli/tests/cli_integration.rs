use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use krakozhia::gitdiff::{ReviewOptions, collect_review_snapshot};
use krakozhia::{RunEnv, run};
use krakozhia_artifacts::MAX_SNAPSHOT_FILE_BYTES;
use krakozhia_protocol::review::{FileChangeType, SnapshotOrigin};
use tempfile::TempDir;

struct CliRunOutput {
    result: anyhow::Result<()>,
    stdout: String,
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_test_repo() -> TempDir {
    let tmp = TempDir::new().expect("create temp repo");
    run_git(tmp.path(), &["init", "-b", "main"]);
    run_git(tmp.path(), &["config", "user.name", "Test User"]);
    run_git(tmp.path(), &["config", "user.email", "test@example.com"]);
    fs::write(tmp.path().join("README.md"), "hello\n").expect("write readme");
    fs::write(tmp.path().join("unchanged.rs"), "pub fn base() {}\n").expect("write unchanged");
    fs::write(tmp.path().join(".gitignore"), "ignored.log\n").expect("write gitignore");
    run_git(
        tmp.path(),
        &["add", "README.md", "unchanged.rs", ".gitignore"],
    );
    run_git(tmp.path(), &["commit", "-m", "initial commit"]);
    tmp
}

async fn run_cli(args: &[&str]) -> CliRunOutput {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdout = Vec::new();
    let result = {
        let mut env = RunEnv {
            temporal_address: None,
            temporal_namespace: None,
            temporal_task_queue: None,
            s3_endpoint: None,
            stdout: &mut stdout,
        };
        run(&owned, &mut env).await
    };
    CliRunOutput {
        result,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
    }
}

fn write_skill(root: &Path, name: &str, description: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("create skill dir");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n"),
    )
    .expect("write SKILL.md");
}

#[tokio::test]
async fn gitdiff_collects_full_repo_before_diff_and_skips_ignored_and_oversized() {
    let repo = init_test_repo();
    let base_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);

    run_git(repo.path(), &["checkout", "-b", "feat/snapshot"]);
    fs::write(repo.path().join("app.rs"), "fn main() {}\n").expect("write app.rs");
    fs::write(repo.path().join("README.md"), "updated\n").expect("modify readme");
    fs::write(repo.path().join("Cargo.lock"), "version = 4\n").expect("write Cargo.lock");
    fs::write(repo.path().join("bin.dat"), b"abc\0def").expect("write bin.dat");
    let oversized = "x".repeat(MAX_SNAPSHOT_FILE_BYTES + 1);
    fs::write(repo.path().join("big.txt"), &oversized).expect("write big.txt");
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "feat: add snapshot files"]);
    let head_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);

    let committed = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        range: Some(format!("{base_sha}..{head_sha}")),
        ..Default::default()
    })
    .await
    .expect("collect committed snapshot");

    assert_eq!(committed.snapshot_origin, SnapshotOrigin::Commit);
    let repo_paths: HashMap<&str, &[u8]> = committed
        .snapshot_input
        .repo_files
        .iter()
        .map(|f| (f.rel_path.as_str(), f.content.as_slice()))
        .collect();
    // Unchanged tracked file is included for full-repo rg context.
    assert_eq!(repo_paths["unchanged.rs"], b"pub fn base() {}\n");
    assert_eq!(repo_paths["app.rs"], b"fn main() {}\n");
    assert!(!repo_paths.contains_key("Cargo.lock"));
    assert!(!repo_paths.contains_key("bin.dat"));
    assert!(!repo_paths.contains_key("big.txt"));
    assert!(committed.snapshot_input.meta.skipped_repo_files >= 3);

    let before_paths: HashMap<&str, &[u8]> = committed
        .snapshot_input
        .before_files
        .iter()
        .map(|f| (f.rel_path.as_str(), f.content.as_slice()))
        .collect();
    assert_eq!(before_paths["README.md"], b"hello\n");
    assert!(!before_paths.contains_key("app.rs"));
    assert!(committed.snapshot_input.diff_patch.contains("+++ b/app.rs"));

    let changed_by_path: HashMap<&str, _> = committed
        .snapshot_input
        .meta
        .changed_files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    assert_eq!(changed_by_path["Cargo.lock"].omitted_reason, "lockfile");
    assert_eq!(changed_by_path["bin.dat"].omitted_reason, "binary");
    assert_eq!(changed_by_path["big.txt"].omitted_reason, "too_large");

    // Working-tree mode includes untracked non-ignored files and excludes ignored files.
    fs::write(repo.path().join("untracked.rs"), "pub fn hi() {}\n").expect("write untracked");
    fs::write(repo.path().join("ignored.log"), "noise\n").expect("write ignored");
    let wt = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        working_tree: true,
        base: Some("main".to_string()),
        ..Default::default()
    })
    .await
    .expect("collect working-tree snapshot");

    assert_eq!(wt.snapshot_origin, SnapshotOrigin::WorkingTree);
    let wt_repo: HashMap<&str, &[u8]> = wt
        .snapshot_input
        .repo_files
        .iter()
        .map(|f| (f.rel_path.as_str(), f.content.as_slice()))
        .collect();
    assert_eq!(wt_repo["untracked.rs"], b"pub fn hi() {}\n");
    assert_eq!(wt_repo["unchanged.rs"], b"pub fn base() {}\n");
    assert!(!wt_repo.contains_key("ignored.log"));
    assert!(wt.snapshot_input.diff_patch.contains("+++ b/untracked.rs"));
    assert!(
        wt.snapshot_input
            .meta
            .changed_files
            .iter()
            .any(|f| f.path == "untracked.rs" && f.change_type == FileChangeType::Added)
    );

    // Revision 2 delta collection computes delta.patch against prior_head_sha and falls back cleanly on unknown SHAs.
    fs::remove_file(repo.path().join("untracked.rs")).expect("remove untracked");
    fs::write(
        repo.path().join("app.rs"),
        "fn main() { println!(\"v2\"); }\n",
    )
    .expect("update app");
    run_git(repo.path(), &["add", "app.rs"]);
    run_git(repo.path(), &["commit", "-m", "fix: v2 delta"]);
    let rev2_head = run_git(repo.path(), &["rev-parse", "HEAD"]);

    let rev2 = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        range: Some(format!("{base_sha}..{rev2_head}")),
        prior_base_sha: Some(base_sha.clone()),
        prior_head_sha: Some(head_sha.clone()),
        ..Default::default()
    })
    .await
    .expect("collect rev2 delta snapshot");
    assert_eq!(rev2.snapshot_input.meta.prior_head_sha, head_sha);
    let delta_patch = rev2
        .snapshot_input
        .delta_patch
        .as_deref()
        .expect("delta.patch must be populated");
    assert!(delta_patch.contains("println!(\"v2\")"));
    assert!(!delta_patch.contains("+++ b/README.md"));
    assert_eq!(rev2.snapshot_input.meta.delta_changed_files.len(), 1);
    assert_eq!(
        rev2.snapshot_input.meta.delta_changed_files[0].path,
        "app.rs"
    );

    // Rebase onto a different base_sha falls back cleanly to Full instead of diffing upstream commits.
    let rebased = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        range: Some(format!("{base_sha}..{rev2_head}")),
        prior_base_sha: Some("1111111111111111111111111111111111111111".to_string()),
        prior_head_sha: Some(head_sha.clone()),
        ..Default::default()
    })
    .await
    .expect("rebased branch must fall back cleanly");
    assert!(rebased.snapshot_input.delta_patch.is_none());
    assert!(rebased.snapshot_input.meta.delta_changed_files.is_empty());

    // Unreachable prior SHA falls back cleanly to Full (delta_patch = None) instead of failing.
    let missing_prior = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        range: Some(format!("{base_sha}..{rev2_head}")),
        prior_base_sha: Some(base_sha.clone()),
        prior_head_sha: Some("deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string()),
        ..Default::default()
    })
    .await
    .expect("missing prior commit must fall back cleanly");
    assert!(missing_prior.snapshot_input.delta_patch.is_none());
    assert!(missing_prior.snapshot_input.meta.prior_head_sha.is_empty());
    assert!(
        missing_prior
            .snapshot_input
            .meta
            .delta_changed_files
            .is_empty()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn working_tree_mode_does_not_follow_intermediate_directory_symlinks() {
    let repo = init_test_repo();
    let outside = TempDir::new().expect("create outside dir");
    fs::write(outside.path().join("secret.txt"), "outside-secret\n").expect("write outside");

    // Track a normal directory in git, then replace it on disk with a symlink outside repo_root.
    fs::create_dir_all(repo.path().join("linked")).expect("create linked dir");
    fs::write(repo.path().join("linked/secret.txt"), "inside\n").expect("write inside");
    run_git(repo.path(), &["add", "linked/secret.txt"]);
    run_git(repo.path(), &["commit", "-m", "add linked dir"]);

    fs::remove_dir_all(repo.path().join("linked")).expect("remove dir");
    std::os::unix::fs::symlink(outside.path(), repo.path().join("linked")).expect("symlink dir");
    fs::write(repo.path().join("README.md"), "touched\n").expect("touch readme");

    let wt = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        working_tree: true,
        base: Some("main".to_string()),
        ..Default::default()
    })
    .await
    .expect("collect working tree");
    assert!(
        !wt.snapshot_input
            .repo_files
            .iter()
            .any(|f| f.rel_path == "linked/secret.txt"),
        "must not read files through intermediate directory symlink"
    );
}

#[tokio::test]
async fn skills_upload_dry_run_packs_manifest_with_overlay() {
    let tmp = TempDir::new().expect("create tempdir");
    let skills_root = tmp.path().join("skills");
    write_skill(&skills_root, "rust-rules", "Rust rules");
    write_skill(&skills_root, "swift-testing-pro", "Swift testing");
    let overlay_path = tmp.path().join("swift-testing-pro.md");
    fs::write(&overlay_path, "Overlay guidance\n").expect("write overlay");

    let manifest_path = tmp.path().join("review-skills.json");
    let manifest_json = serde_json::json!({
        "skills": [
            {
                "name": "rust-rules",
                "source": skills_root.to_str().unwrap(),
                "languages": ["rust"],
                "lenses": ["correctness-security"]
            },
            {
                "name": "swift-testing-pro",
                "source": skills_root.to_str().unwrap(),
                "languages": ["swift"],
                "path_patterns": ["**/*Tests.swift"],
                "lenses": ["tests-verification"],
                "overlay": overlay_path.to_str().unwrap()
            }
        ]
    });
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest_json).unwrap(),
    )
    .expect("write manifest");

    let out = run_cli(&[
        "skills",
        "upload",
        "--manifest",
        manifest_path.to_str().unwrap(),
        "--dry-run",
        "--json",
    ])
    .await;
    assert!(out.result.is_ok(), "skills upload failed: {:?}", out.result);
    let parsed: serde_json::Value = serde_json::from_str(&out.stdout).expect("parse json");
    assert_eq!(parsed["dry_run"], true);
    assert_eq!(parsed["key"], "skills/bundle.tar.zst");
    assert_eq!(parsed["skill_count"], 2);
    assert!(parsed["archive_bytes"].as_u64().unwrap() > 0);
}
