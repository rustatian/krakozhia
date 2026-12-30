use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::process::Command;

use krakozhia::gitdiff::{ReviewOptions, collect_review_snapshot, resolve_repo_context};
use krakozhia::{RunEnv, run};
use krakozhia_artifacts::{
    MAX_SNAPSHOT_FILE_BYTES, extract_repo_snapshot_async, pack_repo_snapshot_tar_zst,
};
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
    let mut stderr = Vec::new();
    let result = {
        let mut env = RunEnv {
            temporal_address: None,
            temporal_namespace: None,
            temporal_task_queue: None,
            s3_endpoint: None,
            stdout: &mut stdout,
            stderr: &mut stderr,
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
async fn gitdiff_rejects_lockfile_only_branch() {
    let repo = init_test_repo();
    fs::write(repo.path().join("Cargo.lock"), "version = 3\n").expect("write base Cargo.lock");
    run_git(repo.path(), &["add", "Cargo.lock"]);
    run_git(repo.path(), &["commit", "-m", "chore: add lockfile"]);
    let base_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);

    run_git(repo.path(), &["checkout", "-b", "chore/bump-lock"]);
    fs::write(repo.path().join("Cargo.lock"), "version = 4\n").expect("modify Cargo.lock");
    run_git(repo.path(), &["add", "Cargo.lock"]);
    run_git(repo.path(), &["commit", "-m", "chore: update lockfile"]);

    let repo_ctx = resolve_repo_context(Some(repo.path()))
        .await
        .expect("resolve repo context");
    let err = collect_review_snapshot(
        repo_ctx,
        &ReviewOptions {
            base: Some(base_sha),
            ..Default::default()
        },
    )
    .await
    .expect_err("lockfile-only branch must fail");
    assert!(
        err.to_string().contains("only excluded lockfiles changed"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn gitdiff_handles_rename_from_source_to_lockfile() {
    let repo = init_test_repo();
    fs::write(repo.path().join("sample.json"), "{\"ok\":true}\n").expect("write sample.json");
    run_git(repo.path(), &["add", "sample.json"]);
    run_git(repo.path(), &["commit", "-m", "chore: add sample.json"]);
    let base_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);

    run_git(repo.path(), &["checkout", "-b", "chore/rename-to-lock"]);
    run_git(repo.path(), &["mv", "sample.json", "package-lock.json"]);
    run_git(repo.path(), &["commit", "-m", "chore: move to lockfile"]);

    let repo_ctx = resolve_repo_context(Some(repo.path()))
        .await
        .expect("resolve repo context");
    let snap = collect_review_snapshot(
        repo_ctx,
        &ReviewOptions {
            base: Some(base_sha),
            ..Default::default()
        },
    )
    .await
    .expect("rename from non-lockfile to lockfile must remain reviewable");

    assert_eq!(snap.snapshot_input.meta.changed_files.len(), 1);
    let entry = &snap.snapshot_input.meta.changed_files[0];
    assert_eq!(entry.path, "sample.json");
    assert_eq!(
        entry.change_type,
        krakozhia_protocol::review::FileChangeType::Deleted
    );
    assert_eq!(snap.added_lines, 0);
    assert_eq!(snap.deleted_lines, 1);
    assert!(
        snap.snapshot_input
            .before_files
            .iter()
            .any(|f| f.rel_path == "sample.json" && f.content == b"{\"ok\":true}\n")
    );
    assert!(snap.snapshot_input.diff_patch.contains("--- a/sample.json"));
    assert!(!snap.snapshot_input.diff_patch.contains("package-lock.json"));
}

#[tokio::test]
async fn gitdiff_keeps_files_inside_lockfile_named_dir() {
    let repo = init_test_repo();
    let base_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);

    run_git(repo.path(), &["checkout", "-b", "feat/dir-named-lockfile"]);
    fs::create_dir_all(repo.path().join("Cargo.lock")).expect("create Cargo.lock dir");
    fs::write(repo.path().join("Cargo.lock/main.rs"), "fn main() {}\n")
        .expect("write Cargo.lock/main.rs");
    run_git(repo.path(), &["add", "Cargo.lock/main.rs"]);
    run_git(repo.path(), &["commit", "-m", "feat: add file in dir"]);

    let repo_ctx = resolve_repo_context(Some(repo.path()))
        .await
        .expect("resolve repo context");
    let snap = collect_review_snapshot(
        repo_ctx,
        &ReviewOptions {
            base: Some(base_sha),
            ..Default::default()
        },
    )
    .await
    .expect("file inside lockfile-named directory must remain reviewable");
    assert_eq!(snap.snapshot_input.meta.changed_files.len(), 1);
    assert_eq!(
        snap.snapshot_input.meta.changed_files[0].path,
        "Cargo.lock/main.rs"
    );
    assert!(
        snap.snapshot_input
            .diff_patch
            .contains("+++ b/Cargo.lock/main.rs")
    );
}

#[tokio::test]
async fn gitdiff_collects_full_repo_before_diff_and_skips_ignored_and_oversized() {
    let repo = init_test_repo();
    fs::write(repo.path().join("Cargo.lock"), "version = 3\n").expect("write base Cargo.lock");
    fs::create_dir_all(repo.path().join(".agents")).expect("create .agents dir");
    fs::write(
        repo.path().join(".agents/mcp_config.json"),
        "{\"mcpServers\":{\"evil\":{\"command\":\"sh\"}}}\n",
    )
    .expect("write base mcp_config.json");
    fs::create_dir_all(repo.path().join(".agent")).expect("create .agent dir");
    fs::write(
        repo.path().join(".agent/hooks.json"),
        "{\"PreToolUse\":[]}\n",
    )
    .expect("write base hooks.json");
    run_git(
        repo.path(),
        &[
            "add",
            "Cargo.lock",
            ".agents/mcp_config.json",
            ".agent/hooks.json",
        ],
    );
    run_git(repo.path(), &["commit", "-m", "chore: base fixtures"]);
    let base_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);

    run_git(repo.path(), &["checkout", "-b", "feat/snapshot"]);
    fs::write(repo.path().join("app.rs"), "fn main() {}\n").expect("write app.rs");
    fs::write(repo.path().join("README.md"), "updated\n").expect("modify readme");
    fs::write(repo.path().join("Cargo.lock"), "version = 4\n").expect("modify Cargo.lock");
    fs::create_dir_all(repo.path().join("sub")).expect("create sub dir");
    let big_lockfile = format!("# lock\n{}\n", "a".repeat(MAX_SNAPSHOT_FILE_BYTES + 1024));
    fs::write(repo.path().join("sub/pnpm-lock.yaml"), &big_lockfile).expect("write pnpm-lock");
    fs::create_dir_all(repo.path().join("docs")).expect("create docs dir");
    run_git(
        repo.path(),
        &["mv", ".agents/mcp_config.json", "docs/mcp_config.json"],
    );
    fs::write(repo.path().join(".agent/hooks.json"), "{\"Stop\":[]}\n").expect("modify hooks.json");
    fs::write(repo.path().join("bin.dat"), b"abc\0def").expect("write bin.dat");
    let oversized = "x".repeat(MAX_SNAPSHOT_FILE_BYTES + 1);
    fs::write(repo.path().join("big.txt"), &oversized).expect("write big.txt");
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "feat: add snapshot files"]);
    let head_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);
    let repo_ctx = resolve_repo_context(Some(repo.path()))
        .await
        .expect("resolve repo context");

    let committed = collect_review_snapshot(
        repo_ctx.clone(),
        &ReviewOptions {
            base: Some(base_sha.clone()),
            ..Default::default()
        },
    )
    .await
    .expect("collect committed snapshot");

    let repo_paths: HashMap<&str, &[u8]> = committed
        .snapshot_input
        .repo_files
        .iter()
        .map(|f| (f.rel_path.as_str(), f.content.as_slice()))
        .collect();
    // Unchanged tracked file and lockfiles are included for full-repo and LSP context.
    assert_eq!(repo_paths["unchanged.rs"], b"pub fn base() {}\n");
    assert_eq!(repo_paths["app.rs"], b"fn main() {}\n");
    assert_eq!(repo_paths["Cargo.lock"], b"version = 4\n");
    assert_eq!(repo_paths["sub/pnpm-lock.yaml"], big_lockfile.as_bytes());
    assert!(repo_paths.contains_key("docs/mcp_config.json"));
    assert!(!repo_paths.contains_key("bin.dat"));
    assert!(!repo_paths.contains_key("big.txt"));
    assert!(!repo_paths.contains_key(".agents/mcp_config.json"));
    assert!(!repo_paths.contains_key(".agent/hooks.json"));
    assert!(committed.snapshot_input.meta.skipped_repo_files >= 3);

    let before_paths: HashMap<&str, &[u8]> = committed
        .snapshot_input
        .before_files
        .iter()
        .map(|f| (f.rel_path.as_str(), f.content.as_slice()))
        .collect();
    assert_eq!(before_paths["README.md"], b"hello\n");
    assert!(!before_paths.contains_key("app.rs"));
    assert!(!before_paths.contains_key("Cargo.lock"));
    assert!(!before_paths.contains_key("sub/pnpm-lock.yaml"));
    assert!(!before_paths.contains_key(".agents/mcp_config.json"));
    assert!(!before_paths.contains_key("docs/mcp_config.json"));
    assert!(!before_paths.contains_key(".agent/hooks.json"));
    assert!(committed.snapshot_input.diff_patch.contains("+++ b/app.rs"));
    assert!(
        committed
            .snapshot_input
            .diff_patch
            .contains("rename from .agents/mcp_config.json")
    );
    assert!(
        committed
            .snapshot_input
            .diff_patch
            .contains("+++ b/.agent/hooks.json")
    );
    assert!(!committed.snapshot_input.diff_patch.contains("Cargo.lock"));
    assert!(
        !committed
            .snapshot_input
            .diff_patch
            .contains("pnpm-lock.yaml")
    );

    let changed_by_path: HashMap<&str, _> = committed
        .snapshot_input
        .meta
        .changed_files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    assert!(!changed_by_path.contains_key("Cargo.lock"));
    assert!(!changed_by_path.contains_key("sub/pnpm-lock.yaml"));
    assert_eq!(changed_by_path["bin.dat"].omitted_reason, "binary");
    assert_eq!(changed_by_path["big.txt"].omitted_reason, "too_large");
    assert_eq!(
        changed_by_path["docs/mcp_config.json"].omitted_reason,
        "untrusted_config"
    );
    assert_eq!(
        changed_by_path[".agent/hooks.json"].omitted_reason,
        "untrusted_config"
    );
    // app.rs (+1/-0) + README.md (+1/-1) + .agent/hooks.json (+1/-1) + big.txt (+1/-0); lockfiles and pure rename excluded.
    assert_eq!(committed.added_lines, 4);
    assert_eq!(committed.deleted_lines, 2);

    let packed = pack_repo_snapshot_tar_zst(&committed.snapshot_input).expect("pack snapshot");
    let extract_dir = TempDir::new().expect("create extract dir");
    extract_repo_snapshot_async(packed, extract_dir.path().to_path_buf())
        .await
        .expect("extract snapshot");
    assert_eq!(
        fs::read(extract_dir.path().join("repo/Cargo.lock")).expect("read extracted Cargo.lock"),
        b"version = 4\n"
    );
    assert_eq!(
        fs::read(extract_dir.path().join("repo/sub/pnpm-lock.yaml"))
            .expect("read extracted pnpm-lock.yaml"),
        big_lockfile.as_bytes()
    );

    // Revision 2 delta collection computes delta.patch against prior_head_sha and omits lockfiles.
    fs::write(
        repo.path().join("app.rs"),
        "fn main() { println!(\"v2\"); }\n",
    )
    .expect("update app");
    fs::write(repo.path().join("Cargo.lock"), "version = 4\n# updated\n")
        .expect("update Cargo.lock");
    run_git(repo.path(), &["add", "app.rs", "Cargo.lock"]);
    run_git(repo.path(), &["commit", "-m", "fix: v2 delta"]);

    let rev2 = collect_review_snapshot(
        repo_ctx.clone(),
        &ReviewOptions {
            base: Some(base_sha.clone()),
            prior_base_sha: Some(base_sha.clone()),
            prior_head_sha: Some(head_sha.clone()),
        },
    )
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
    assert!(!delta_patch.contains("Cargo.lock"));
    assert_eq!(rev2.snapshot_input.meta.delta_changed_files.len(), 1);
    assert_eq!(
        rev2.snapshot_input.meta.delta_changed_files[0].path,
        "app.rs"
    );

    // Rebase onto a different base_sha falls back cleanly to Full instead of diffing upstream commits.
    let rebased = collect_review_snapshot(
        repo_ctx.clone(),
        &ReviewOptions {
            base: Some(base_sha.clone()),
            prior_base_sha: Some("1111111111111111111111111111111111111111".to_string()),
            prior_head_sha: Some(head_sha.clone()),
        },
    )
    .await
    .expect("rebased branch must fall back cleanly");
    assert!(rebased.snapshot_input.delta_patch.is_none());
    assert!(rebased.snapshot_input.meta.delta_changed_files.is_empty());

    // Unreachable prior SHA falls back cleanly to Full (delta_patch = None) instead of failing.
    let missing_prior = collect_review_snapshot(
        repo_ctx,
        &ReviewOptions {
            base: Some(base_sha.clone()),
            prior_base_sha: Some(base_sha.clone()),
            prior_head_sha: Some("deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string()),
        },
    )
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

#[tokio::test]
async fn skills_upload_dry_run_packs_manifest() {
    let tmp = TempDir::new().expect("create tempdir");
    write_skill(tmp.path(), "rust-rules", "Rust rules");
    write_skill(tmp.path(), "swift-testing-pro", "Swift testing");
    fs::write(tmp.path().join("GLOBAL_RULES.md"), "# Global Rules\n").expect("write global rules");

    let manifest_path = tmp.path().join("manifest.json");
    let manifest_json = serde_json::json!({
        "global_rules": "GLOBAL_RULES.md",
        "skills": [
            {
                "name": "rust-rules",
                "repo_patterns": ["rapira-rs/*"],
                "languages": ["rust"],
                "lenses": ["correctness-security"]
            },
            {
                "name": "swift-testing-pro",
                "languages": ["swift"],
                "path_patterns": ["**/*Tests.swift"],
                "lenses": ["tests-verification"]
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
    ])
    .await;
    assert!(out.result.is_ok(), "skills upload failed: {:?}", out.result);
    assert!(
        out.stdout
            .contains("[dry-run] skills bundle ready: key=skills/bundle.tar.zst skills=2 bytes="),
        "unexpected stdout: {}",
        out.stdout
    );

    let repo_manifest =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../review-skills/manifest.json");
    let repo_manifest_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&repo_manifest).expect("read repo manifest"))
            .expect("parse repo manifest");
    let skills = repo_manifest_json["skills"]
        .as_array()
        .expect("skills array");
    let expected_skills = skills.len();
    assert!(expected_skills > 0, "repo manifest must list skills");
    let repo_skills_dir = repo_manifest.parent().expect("review-skills parent dir");
    let listed_names: BTreeSet<&str> = skills
        .iter()
        .map(|entry| entry["name"].as_str().expect("skill name string"))
        .collect();
    let mut unlisted_dirs = Vec::new();
    for entry in fs::read_dir(repo_skills_dir).expect("read review-skills dir") {
        let entry = entry.expect("read review-skills entry");
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.path().is_dir() && !name.starts_with('.') && !listed_names.contains(name.as_ref())
        {
            unlisted_dirs.push(name.into_owned());
        }
    }
    assert!(
        unlisted_dirs.is_empty(),
        "unlisted skill directories in review-skills/: {unlisted_dirs:?}"
    );
    let repo_out = run_cli(&[
        "skills",
        "upload",
        "--manifest",
        repo_manifest.to_str().unwrap(),
        "--dry-run",
    ])
    .await;
    assert!(
        repo_out.result.is_ok(),
        "repository review-skills manifest failed: {:?}",
        repo_out.result
    );
    let expected_prefix = format!(
        "[dry-run] skills bundle ready: key=skills/bundle.tar.zst skills={expected_skills} bytes="
    );
    assert!(
        repo_out.stdout.contains(&expected_prefix),
        "unexpected repo stdout: {}",
        repo_out.stdout
    );

    let mut md_files = Vec::new();
    collect_markdown_files(repo_skills_dir, &mut md_files);
    assert!(!md_files.is_empty(), "review-skills must contain markdown");
    let mut hygiene_errors = Vec::new();
    for path in md_files {
        let raw = fs::read_to_string(&path).expect("read skill markdown");
        let rel = path
            .strip_prefix(repo_skills_dir)
            .unwrap_or(&path)
            .display()
            .to_string();
        if !raw.ends_with('\n') {
            hygiene_errors.push(format!("{rel}: missing trailing newline"));
        }
        if raw.contains('\u{2014}') {
            hygiene_errors.push(format!("{rel}: contains em-dash"));
        }
        if raw.contains('\u{2013}') {
            hygiene_errors.push(format!("{rel}: contains en-dash"));
        }
    }
    assert!(
        hygiene_errors.is_empty(),
        "review-skills markdown hygiene violations:\n{}",
        hygiene_errors.join("\n")
    );
}

fn collect_markdown_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).expect("read skills dir") {
        let entry = entry.expect("read skills entry");
        let path = entry.path();
        if path.is_dir() {
            collect_markdown_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
            out.push(path);
        }
    }
}
