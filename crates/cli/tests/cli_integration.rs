mod common;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use common::{init_repo, run_cli, run_git};
use krakozhia::gitdiff::{ReviewOptions, collect_review_snapshot};
use krakozhia_artifacts::MAX_SNAPSHOT_FILE_BYTES;
use krakozhia_protocol::review::{FileChangeType, SnapshotOrigin};
use tempfile::TempDir;

fn init_test_repo() -> TempDir {
    let tmp = init_repo();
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
}

#[tokio::test]
async fn gitdiff_blocks_secret_in_changed_file_before_upload() {
    let repo = init_test_repo();
    run_git(repo.path(), &["checkout", "-b", "feat/secret"]);
    let fake_token = concat!("ghp_", "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890");
    fs::write(
        repo.path().join("config.txt"),
        format!("token = {fake_token}\n"),
    )
    .expect("write secret file");
    run_git(repo.path(), &["add", "config.txt"]);
    run_git(repo.path(), &["commit", "-m", "feat: add config"]);

    let err = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        base: Some("main".to_string()),
        ..Default::default()
    })
    .await
    .expect_err("secret must be blocked");
    let msg = err.to_string();
    assert!(msg.contains("github-token"), "unexpected error: {msg}");
    assert!(!msg.contains(fake_token), "error leaked secret: {msg}");

    // Removing a previously committed secret still blocks via before/ and diff.patch scanning.
    let base_with_secret = run_git(repo.path(), &["rev-parse", "HEAD"]);
    fs::write(repo.path().join("config.txt"), "token = redacted\n").expect("redact secret");
    run_git(repo.path(), &["add", "config.txt"]);
    run_git(repo.path(), &["commit", "-m", "chore: remove token"]);
    let head_redacted = run_git(repo.path(), &["rev-parse", "HEAD"]);
    let before_err = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        range: Some(format!("{base_with_secret}..{head_redacted}")),
        ..Default::default()
    })
    .await
    .expect_err("secret in before/ must be blocked");
    assert!(
        before_err.to_string().contains("(before)"),
        "expected before/ secret hit, got: {before_err}"
    );

    // A secret inside a file exceeding MAX_SNAPSHOT_FILE_BYTES (256 KiB) is omitted from
    // repo/ and before/, so diff.patch scanning must catch it without leaking the token (#125).
    let base_before_big = run_git(repo.path(), &["rev-parse", "HEAD"]);
    let mut big_content = "x\n".repeat(140_000);
    big_content.push_str(&format!("secret = {fake_token}\n"));
    fs::write(repo.path().join("huge.txt"), &big_content).expect("write oversized file");
    run_git(repo.path(), &["add", "huge.txt"]);
    run_git(repo.path(), &["commit", "-m", "feat: add oversized secret"]);
    let head_big = run_git(repo.path(), &["rev-parse", "HEAD"]);
    let diff_err = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        range: Some(format!("{base_before_big}..{head_big}")),
        ..Default::default()
    })
    .await
    .expect_err("oversized secret in diff.patch must be blocked");
    let diff_msg = diff_err.to_string();
    assert!(
        diff_msg.contains("diff.patch"),
        "expected diff.patch secret hit, got: {diff_msg}"
    );
    assert!(
        !diff_msg.contains(fake_token),
        "error leaked secret: {diff_msg}"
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
