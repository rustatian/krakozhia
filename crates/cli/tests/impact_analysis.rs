mod common;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use common::{CwdGuard, MockResponse, init_repo, run_cli, run_git, spawn_mock_server};
use krakozhia::gitdiff::{ReviewOptions, collect_review_snapshot};
use krakozhia_impact::tree::load_untouched_files;
use krakozhia_impact::{ImpactConfig, analyze_files, analyze_repo};
use krakozhia_protocol::review::SnapshotOrigin;
use krakozhia_protocol::secrets::scan_secrets;

fn write_file(root: &Path, rel: &str, body: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(full, body).expect("write file");
}

#[tokio::test]
async fn commit_mode_ignores_uncommitted_edits_while_working_tree_includes_them_and_respects_gitignore()
 {
    let repo = init_repo();
    write_file(repo.path(), ".gitignore", "ignored.rs\n");
    write_file(
        repo.path(),
        "src/core.rs",
        "pub fn billing_total() -> i32 { 1 }\n",
    );
    write_file(repo.path(), "src/caller.rs", "pub fn old_caller() {}\n");
    write_file(
        repo.path(),
        "src/clean_caller.rs",
        "pub fn clean() { billing_total(); }\n",
    );
    write_file(
        repo.path(),
        "node_modules/pkg/index.js",
        "billing_total();\n",
    );
    run_git(
        repo.path(),
        &[
            "add",
            ".gitignore",
            "src/core.rs",
            "src/caller.rs",
            "src/clean_caller.rs",
        ],
    );
    run_git(repo.path(), &["commit", "-m", "initial"]);

    run_git(repo.path(), &["checkout", "-b", "feat/mode"]);
    write_file(
        repo.path(),
        "src/core.rs",
        "pub fn billing_total() -> i32 { 2 }\n",
    );
    run_git(repo.path(), &["add", "src/core.rs"]);
    run_git(repo.path(), &["commit", "-m", "update billing_total"]);

    // Uncommitted edit in untouched file + gitignored file.
    write_file(
        repo.path(),
        "src/caller.rs",
        "pub fn dirty() { billing_total(); }\n",
    );
    write_file(
        repo.path(),
        "ignored.rs",
        "pub fn ign() { billing_total(); }\n",
    );

    let committed_snap = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        base: Some("main".to_string()),
        ..Default::default()
    })
    .await
    .expect("committed snapshot");
    let committed_impact = analyze_repo(
        &committed_snap.repo_root,
        &committed_snap.head_sha,
        committed_snap.snapshot_origin,
        &committed_snap.files,
    )
    .await
    .expect("committed impact");
    assert!(!committed_impact.impact_md.contains("src/caller.rs"));
    assert!(committed_impact.impact_md.contains("src/clean_caller.rs"));
    assert!(!committed_impact.impact_md.contains("ignored.rs"));
    assert!(
        !committed_impact
            .impact_md
            .contains("node_modules/pkg/index.js")
    );

    // Verify working-tree loader reads on-disk edits while honoring .gitignore and skip dirs.
    let changed_set = HashSet::from(["src/core.rs".to_string()]);
    let loaded_wt =
        load_untouched_files(repo.path(), "", SnapshotOrigin::WorkingTree, &changed_set)
            .await
            .expect("load working tree");
    let wt_paths: Vec<&str> = loaded_wt.files.iter().map(|f| f.path.as_str()).collect();
    assert!(wt_paths.contains(&"src/caller.rs"));
    assert!(wt_paths.contains(&"src/clean_caller.rs"));
    assert!(!wt_paths.contains(&"ignored.rs"));
    assert!(!wt_paths.contains(&"node_modules/pkg/index.js"));
    let wt_impact = analyze_files(
        &committed_snap.files,
        &loaded_wt.files,
        &loaded_wt.repo_meta,
        &ImpactConfig::default(),
    );
    assert!(wt_impact.impact_md.contains("src/caller.rs"));
    assert!(wt_impact.impact_md.contains("src/clean_caller.rs"));
    assert!(!wt_impact.impact_md.contains("ignored.rs"));
    assert!(!wt_impact.impact_md.contains("node_modules/pkg/index.js"));
}

#[tokio::test]
async fn impact_command_runs_offline_and_push_sends_impact_md_and_affected_tests() {
    let repo = init_repo();
    write_file(
        repo.path(),
        "src/billing.rs",
        "pub fn compute_invoice() -> i32 { 1 }\n",
    );
    write_file(
        repo.path(),
        "tests/billing_test.rs",
        "#[test]\nfn checks_invoice() {\n    let _ = compute_invoice();\n}\n",
    );
    let secret = concat!(
        "xox",
        "b-123456789012-123456789012-abcdefghijklmnopqrstuvwx"
    );
    write_file(
        repo.path(),
        "src/secret_caller.rs",
        &format!("fn leak() {{ let t = \"{secret}\"; let _ = compute_invoice(); let _ = t; }}\n"),
    );
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "initial"]);

    run_git(repo.path(), &["checkout", "-b", "feat/impact-cli"]);
    write_file(
        repo.path(),
        "src/billing.rs",
        "pub fn compute_invoice() -> i32 { 2 }\n",
    );
    run_git(repo.path(), &["add", "src/billing.rs"]);
    run_git(repo.path(), &["commit", "-m", "update invoice"]);

    let (base_url, recorded) = spawn_mock_server(|_| {
        MockResponse::json(
            "201 Created",
            serde_json::json!({
                "review_id": "rev_impact",
                "project": "demo",
                "revision": 1,
                "status": "draft",
                "url": "https://kb.lab.rustatian.me/reviews/rev_impact",
                "files": []
            })
            .to_string(),
        )
    })
    .await;
    let prev = CwdGuard(std::env::current_dir().expect("cwd"));
    std::env::set_current_dir(repo.path()).expect("chdir");

    // Offline `krakozhia review impact --json` requires no URL or config.
    let imp = run_cli(&["review", "impact", "--json"], None).await;
    assert!(imp.result.is_ok(), "review impact failed: {:?}", imp.result);
    let imp_json: serde_json::Value = serde_json::from_str(&imp.stdout).expect("parse impact json");
    let impact_md = imp_json["impact_md"].as_str().expect("impact_md string");
    assert!(impact_md.contains("tests/billing_test.rs"));
    assert!(impact_md.contains("[omitted: secret pattern matched]"));
    assert!(scan_secrets(impact_md).is_none());
    assert_eq!(
        imp_json["affected_tests"],
        serde_json::json!(["tests/billing_test.rs"])
    );

    // Offline plain Markdown output.
    let md = run_cli(&["review", "impact"], None).await;
    assert!(
        md.result.is_ok(),
        "review impact md failed: {:?}",
        md.result
    );
    assert_eq!(md.stdout, impact_md);

    // Push uploads `impact_md` and returns `affected_tests` in JSON output.
    let push = run_cli(
        &[
            "--url",
            &base_url,
            "review",
            "push",
            "--project",
            "demo",
            "--json",
        ],
        None,
    )
    .await;

    assert!(push.result.is_ok(), "review push failed: {:?}", push.result);
    let push_json: serde_json::Value = serde_json::from_str(&push.stdout).expect("parse push json");
    assert_eq!(
        push_json["affected_tests"],
        serde_json::json!(["tests/billing_test.rs"])
    );
    let sent_impact = {
        let reqs = recorded.lock().expect("lock");
        let post_req = reqs
            .iter()
            .find(|r| r.method == "POST" && r.target == "/api/v1/reviews")
            .expect("POST /api/v1/reviews");
        let post_body: HashMap<String, serde_json::Value> =
            serde_json::from_str(&post_req.body).expect("parse body");
        post_body["impact_md"]
            .as_str()
            .expect("impact_md sent")
            .to_string()
    };
    assert!(sent_impact.contains("tests/billing_test.rs"));
    assert!(scan_secrets(&sent_impact).is_none());

    // Push --review <id> (AddRevisionRequest) sends impact_md and plain summary lists affected tests.
    let rev = run_cli(
        &[
            "--url",
            &base_url,
            "review",
            "push",
            "--review",
            "rev_impact",
        ],
        None,
    )
    .await;
    drop(prev);
    assert!(
        rev.result.is_ok(),
        "review push --review failed: {:?}",
        rev.result
    );
    assert!(rev.stdout.contains("Affected tests (1):"));
    assert!(rev.stdout.contains("- tests/billing_test.rs"));
    let reqs = recorded.lock().expect("lock");
    let rev_req = reqs
        .iter()
        .find(|r| r.method == "POST" && r.target == "/api/v1/reviews/rev_impact/revisions")
        .expect("POST /api/v1/reviews/rev_impact/revisions");
    let rev_body: HashMap<String, serde_json::Value> =
        serde_json::from_str(&rev_req.body).expect("parse rev body");
    let sent_rev_impact = rev_body["impact_md"].as_str().expect("rev impact_md");
    assert!(sent_rev_impact.contains("tests/billing_test.rs"));
    assert!(scan_secrets(sent_rev_impact).is_none());
}
