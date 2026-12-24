use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use krakozhia::gitdiff::{ReviewOptions, collect_review_snapshot};
use krakozhia::impact::tree::{RepoMeta, UntouchedFile, load_untouched_files};
use krakozhia::impact::{ImpactConfig, analyze_files, analyze_snapshot};
use krakozhia::{RunEnv, run};
use krakozhia_api::secrets::scan_secrets;
use krakozhia_api::types::{FileChangeType, ReviewFileInput, SnapshotOrigin};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct CwdGuard(PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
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

fn init_repo() -> TempDir {
    let tmp = TempDir::new().expect("tempdir");
    run_git(tmp.path(), &["init", "-b", "main"]);
    run_git(tmp.path(), &["config", "user.name", "Test User"]);
    run_git(tmp.path(), &["config", "user.email", "test@example.com"]);
    tmp
}

fn write_file(root: &Path, rel: &str, body: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(full, body).expect("write file");
}

async fn run_cli(args: &[&str]) -> (anyhow::Result<()>, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let res = {
        let mut env = RunEnv {
            env_url: None,
            config_path: None,
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        run(&owned, &mut env).await
    };
    (
        res,
        String::from_utf8_lossy(&stdout).to_string(),
        String::from_utf8_lossy(&stderr).to_string(),
    )
}

#[derive(Clone, Default)]
struct RecordedReq {
    method: String,
    target: String,
    body: String,
}

async fn spawn_mock_server() -> (String, Arc<Mutex<Vec<RecordedReq>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("mock addr");
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_bg = Arc::clone(&recorded);

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let recorded_conn = Arc::clone(&recorded_bg);
            tokio::spawn(async move {
                let _ = handle_conn(stream, recorded_conn).await;
            });
        }
    });

    (format!("http://{addr}"), recorded)
}

async fn handle_conn(
    mut stream: TcpStream,
    recorded: Arc<Mutex<Vec<RecordedReq>>>,
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap_or_default();
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body_bytes = buf[header_end..].to_vec();
    while body_bytes.len() < content_len {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&tmp[..n]);
    }
    body_bytes.truncate(content_len);
    let body = String::from_utf8_lossy(&body_bytes).to_string();
    recorded.lock().expect("lock").push(RecordedReq {
        method,
        target,
        body,
    });

    let resp_body = serde_json::json!({
        "review_id": "rev_impact",
        "project": "demo",
        "revision": 1,
        "status": "draft",
        "url": "https://kb.lab.rustatian.me/reviews/rev_impact",
        "files": []
    })
    .to_string();
    let resp = format!(
        "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        resp_body.len(),
        resp_body
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

#[tokio::test]
async fn redlamp_pr464_ranks_tutor_spec_first_with_merged_context_and_ignores_css() {
    let repo = init_repo();
    write_file(
        repo.path(),
        "web/App.tsx",
        "\
export function App() {
  const navigation = ['Дневник', 'Тетрадь', 'Словарь', 'Олимпиады', 'Настройки'];
  return (
    <nav className=\"flex items-center gap-2\">
      {navigation.map((item) => <a key={item}>{item}</a>)}
    </nav>
  );
}
",
    );
    let tutor_prefix: String = (1..=294).map(|i| format!("// filler {i}\n")).collect();
    write_file(
        repo.path(),
        "e2e/tutor.spec.ts",
        &format!(
            "{tutor_prefix}test('shows no tutor entry in the menu of the parent', async ({{ page }}) => {{\n  const items = await page.locator('nav a').allTextContents();\n  expect(items).toEqual(['Дневник', 'Тетрадь', 'Словарь', 'Олимпиады', 'Настройки']);\n}});\n"
        ),
    );
    for i in 0..12 {
        write_file(
            repo.path(),
            &format!("e2e/settings_noise_{i:02}.spec.ts"),
            "test('settings smoke', () => {\n  const label = 'Настройки';\n  expect(label).toBeTruthy();\n});\n",
        );
    }
    write_file(
        repo.path(),
        "e2e/css_only.spec.ts",
        "test('style check', () => {\n  expect('flex items-center gap-2').toBeTruthy();\n});\n",
    );
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "initial"]);

    run_git(repo.path(), &["checkout", "-b", "feat/poleno"]);
    write_file(
        repo.path(),
        "web/App.tsx",
        "\
export function App() {
  const navigation = ['Дневник', 'Тетрадь', 'Словарь', 'Олимпиады', 'Полено', 'Настройки'];
  return (
    <nav className=\"flex items-center gap-4\">
      {navigation.map((item) => <a key={item}>{item}</a>)}
    </nav>
  );
}
",
    );
    run_git(repo.path(), &["add", "web/App.tsx"]);
    run_git(
        repo.path(),
        &["commit", "-m", "feat: add Poleno to navigation"],
    );

    let snap = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        base: Some("main".to_string()),
        ..Default::default()
    })
    .await
    .expect("collect snapshot");

    let analysis = analyze_snapshot(&snap).await.expect("analyze snapshot");
    assert!(
        analysis
            .affected_tests
            .contains(&"e2e/tutor.spec.ts".to_string())
    );
    assert!(
        !analysis
            .affected_tests
            .contains(&"e2e/css_only.spec.ts".to_string())
    );

    let (_, contract_section) = analysis
        .impact_md
        .split_once("### Untouched Tests (Contract/UI)")
        .expect("missing Contract/UI section");
    let first_entry_line = contract_section
        .lines()
        .find(|line| line.starts_with("- `"))
        .expect("expected ranked entry");
    assert!(
        first_entry_line.contains("e2e/tutor.spec.ts"),
        "expected tutor.spec.ts ranked first, got: {first_entry_line}"
    );
    assert!(contract_section.contains("shows no tutor entry in the menu of the parent"));
    assert!(contract_section.contains("expect(items).toEqual"));
    assert!(!contract_section.contains("e2e/css_only.spec.ts"));
}

#[test]
fn reverse_imports_cover_go_ts_rust_python_and_swift() {
    let changed = vec![
        ReviewFileInput {
            path: "pkg/billing/calc.go".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "package billing\nfunc Total() int { return 1 }\n".to_string(),
            after_content: "package billing\nfunc Total() int { return 2 }\n".to_string(),
            unified_diff: "@@ -2 +2 @@\n-func Total() int { return 1 }\n+func Total() int { return 2 }\n".to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "web/utils/index.ts".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "export const formatPrice = () => '1';\n".to_string(),
            after_content: "export const formatPrice = () => '2';\n".to_string(),
            unified_diff: "@@ -1 +1 @@\n-export const formatPrice = () => '1';\n+export const formatPrice = () => '2';\n".to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "crates/api/src/types.rs".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "pub struct Invoice;\n".to_string(),
            after_content: "pub struct Invoice { pub total: i64 }\n".to_string(),
            unified_diff: "@@ -1 +1 @@\n-pub struct Invoice;\n+pub struct Invoice { pub total: i64 }\n".to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "pypkg/math_ops.py".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "def compute_tax(x):\n    return x\n".to_string(),
            after_content: "def compute_tax(x):\n    return x * 2\n".to_string(),
            unified_diff: "@@ -2 +2 @@\n-    return x\n+    return x * 2\n".to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "Sources/AppCore/Ledger.swift".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "public struct Ledger {}\n".to_string(),
            after_content: "public struct Ledger { public var total = 0 }\n".to_string(),
            unified_diff: "@@ -1 +1 @@\n-public struct Ledger {}\n+public struct Ledger { public var total = 0 }\n".to_string(),
            ..Default::default()
        },
    ];

    let untouched = vec![
        UntouchedFile {
            path: "pkg/service/handler.go".to_string(),
            content: "package service\nimport \"github.com/acme/app/pkg/billing\"\n".to_string(),
            is_test: false,
        },
        UntouchedFile {
            path: "pkg/api/server_test.go".to_string(),
            content: "package api\nimport \"github.com/acme/app/pkg/service\"\n".to_string(),
            is_test: true,
        },
        UntouchedFile {
            path: "web/page.ts".to_string(),
            content: "import { formatPrice } from './utils';\n".to_string(),
            is_test: false,
        },
        UntouchedFile {
            path: "web/page.spec.ts".to_string(),
            content: "import './page.js';\n".to_string(),
            is_test: true,
        },
        UntouchedFile {
            path: "crates/api/src/lib.rs".to_string(),
            content: "pub mod types;\n".to_string(),
            is_test: false,
        },
        UntouchedFile {
            path: "crates/server/src/handler.rs".to_string(),
            content: "use krakozhia_api::types::Invoice;\n".to_string(),
            is_test: false,
        },
        UntouchedFile {
            path: "crates/server/tests/invoice_test.rs".to_string(),
            content: "use krakozhia_api::types::Invoice;\n".to_string(),
            is_test: true,
        },
        UntouchedFile {
            path: "pypkg/service.py".to_string(),
            content: "from .math_ops import compute_tax\n".to_string(),
            is_test: false,
        },
        UntouchedFile {
            path: "tests/test_service.py".to_string(),
            content: "import pypkg.service\n".to_string(),
            is_test: true,
        },
        UntouchedFile {
            path: "Tests/AppCoreTests/LedgerTests.swift".to_string(),
            content: "import AppCore\n".to_string(),
            is_test: true,
        },
    ];

    let mut rust_crates = std::collections::BTreeMap::new();
    rust_crates.insert("krakozhia_api".to_string(), "crates/api".to_string());
    rust_crates.insert("krakozhia_server".to_string(), "crates/server".to_string());
    let meta = RepoMeta {
        go_module: Some("github.com/acme/app".to_string()),
        rust_crates,
    };

    let analysis = analyze_files(&changed, &untouched, &meta, &ImpactConfig::default());
    assert!(analysis.impact_md.contains("pkg/service/handler.go"));
    assert!(analysis.impact_md.contains("pkg/api/server_test.go"));
    assert!(
        analysis
            .impact_md
            .contains("imports `pkg/service/handler.go` (which imports `pkg/billing/calc.go`)")
    );
    assert!(analysis.impact_md.contains("web/page.ts"));
    assert!(analysis.impact_md.contains("web/page.spec.ts"));
    assert!(analysis.impact_md.contains("crates/api/src/lib.rs"));
    assert!(analysis.impact_md.contains("crates/server/src/handler.rs"));
    assert!(
        analysis
            .impact_md
            .contains("crates/server/tests/invoice_test.rs")
    );
    assert!(analysis.impact_md.contains("pypkg/service.py"));
    assert!(analysis.impact_md.contains("tests/test_service.py"));
    assert!(
        analysis
            .impact_md
            .contains("Tests/AppCoreTests/LedgerTests.swift")
    );
}

#[test]
fn html_contracts_symbols_sql_routes_flags_env_and_language_isolation() {
    let changed = vec![
        ReviewFileInput {
            path: "web/index.html".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "<nav aria-label=\"Main Menu\" class=\"nav-bar\"></nav>\n".to_string(),
            after_content: "<nav aria-label=\"Primary Menu\" data-testid=\"main-nav\" class=\"nav-bar flex\"></nav>\n".to_string(),
            unified_diff: "@@ -1 +1 @@\n-<nav aria-label=\"Main Menu\" class=\"nav-bar\"></nav>\n+<nav aria-label=\"Primary Menu\" data-testid=\"main-nav\" class=\"nav-bar flex\"></nav>\n".to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "migrations/010_billing.sql".to_string(),
            change_type: FileChangeType::Added,
            after_content: "CREATE TABLE billing_invoices (id BIGINT PRIMARY KEY);\n".to_string(),
            unified_diff: "@@ -0,0 +1 @@\n+CREATE TABLE billing_invoices (id BIGINT PRIMARY KEY);\n".to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "src/billing.rs".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "pub fn calculate_discount() {}\n".to_string(),
            after_content: "pub fn calculate_discount() {}\nconst URL: &str = \"/api/v1/orders\";\nconst FLAG: &str = \"--dry-run-mode\";\nconst ENV: &str = \"BILLING_WEBHOOK_URL\";\n".to_string(),
            unified_diff: "@@ -1 +1,4 @@\n pub fn calculate_discount() {}\n+const URL: &str = \"/api/v1/orders\";\n+const FLAG: &str = \"--dry-run-mode\";\n+const ENV: &str = \"BILLING_WEBHOOK_URL\";\n".to_string(),
            ..Default::default()
        },
    ];
    let untouched = vec![
        UntouchedFile {
            path: "e2e/nav.spec.ts".to_string(),
            content: "page.getByRole('navigation', { name: 'Main Menu' });\n".to_string(),
            is_test: true,
        },
        UntouchedFile {
            path: "src/queries.py".to_string(),
            content: "def calculate_discount():\n    return 'SELECT * FROM billing_invoices'\n".to_string(),
            is_test: false,
        },
        UntouchedFile {
            path: "src/caller.rs".to_string(),
            content: "fn call() { calculate_discount_extra(); }\n".to_string(),
            is_test: false,
        },
        UntouchedFile {
            path: "tests/api.rs".to_string(),
            content: "let u = \"/api/v1/orders\";\nlet f = \"--dry-run-mode\";\nlet e = \"BILLING_WEBHOOK_URL\";\n".to_string(),
            is_test: true,
        },
    ];

    let analysis = analyze_files(
        &changed,
        &untouched,
        &RepoMeta::default(),
        &ImpactConfig::default(),
    );
    assert!(analysis.impact_md.contains("e2e/nav.spec.ts"));
    // SQL table matches Python cross-language, but Rust symbol `calculate_discount` does not.
    assert!(analysis.impact_md.contains("sql table `billing_invoices`"));
    assert!(!analysis.impact_md.contains("symbol `calculate_discount`"));
    // Word boundary check prevents matching `calculate_discount_extra`.
    assert!(!analysis.impact_md.contains("src/caller.rs"));
    assert!(analysis.impact_md.contains("route `/api/v1/orders`"));
    assert!(analysis.impact_md.contains("flag `--dry-run-mode`"));
    assert!(analysis.impact_md.contains("env `BILLING_WEBHOOK_URL`"));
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
    let committed_impact = analyze_snapshot(&committed_snap)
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
    let changed_set = std::collections::HashSet::from(["src/core.rs".to_string()]);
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

    let (base_url, recorded) = spawn_mock_server().await;
    let prev = CwdGuard(std::env::current_dir().expect("cwd"));
    std::env::set_current_dir(repo.path()).expect("chdir");

    // Offline `krakozhia review impact --json` requires no URL or config.
    let (imp_res, imp_out, _) = run_cli(&["review", "impact", "--json"]).await;
    assert!(imp_res.is_ok(), "review impact failed: {imp_res:?}");
    let imp_json: serde_json::Value = serde_json::from_str(&imp_out).expect("parse impact json");
    let impact_md = imp_json["impact_md"].as_str().expect("impact_md string");
    assert!(impact_md.contains("tests/billing_test.rs"));
    assert!(impact_md.contains("[omitted: secret pattern matched]"));
    assert!(scan_secrets(impact_md).is_none());
    assert_eq!(
        imp_json["affected_tests"],
        serde_json::json!(["tests/billing_test.rs"])
    );

    // Offline plain Markdown output.
    let (md_res, md_out, _) = run_cli(&["review", "impact"]).await;
    assert!(md_res.is_ok(), "review impact md failed: {md_res:?}");
    assert_eq!(md_out, impact_md);

    // Push uploads `impact_md` and returns `affected_tests` in JSON output.
    let (push_res, push_out, _) = run_cli(&[
        "--url",
        &base_url,
        "review",
        "push",
        "--project",
        "demo",
        "--json",
    ])
    .await;

    assert!(push_res.is_ok(), "review push failed: {push_res:?}");
    let push_json: serde_json::Value = serde_json::from_str(&push_out).expect("parse push json");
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
    let (rev_res, rev_out, _) = run_cli(&[
        "--url",
        &base_url,
        "review",
        "push",
        "--review",
        "rev_impact",
    ])
    .await;
    drop(prev);
    assert!(rev_res.is_ok(), "review push --review failed: {rev_res:?}");
    assert!(rev_out.contains("Affected tests (1):"));
    assert!(rev_out.contains("- tests/billing_test.rs"));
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

#[test]
fn renamed_file_single_word_sql_and_nested_swift_module_and_css_attr_edit() {
    let changed = vec![
        ReviewFileInput {
            path: "src/new_billing.rs".to_string(),
            old_path: "src/old_billing.rs".to_string(),
            change_type: FileChangeType::Renamed,
            before_content: "pub fn run_calc() {}\n".to_string(),
            after_content: "pub fn run_calc() { let _ = 1; }\n".to_string(),
            unified_diff: "@@ -1 +1 @@\n-pub fn run_calc() {}\n+pub fn run_calc() { let _ = 1; }\n".to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "src/repo.rs".to_string(),
            change_type: FileChangeType::Modified,
            after_content: "let q = \"SELECT id FROM reviews WHERE id = $1\";\nlet r = \"/api/v1/html?format=full\";\n".to_string(),
            unified_diff: "@@ -0,0 +1,2 @@\n+let q = \"SELECT id FROM reviews WHERE id = $1\";\n+let r = \"/api/v1/html?format=full\";\n".to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "ios/Sources/AppCore/Ledger.swift".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "public struct Ledger {}\n".to_string(),
            after_content: "public struct Ledger { public var x = 1 }\n".to_string(),
            unified_diff: "@@ -1 +1 @@\n-public struct Ledger {}\n+public struct Ledger { public var x = 1 }\n".to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "web/Nav.tsx".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "<nav\n  className=\"flex gap-2\"\n  aria-label=\"Main Menu\"\n/>\n".to_string(),
            after_content: "<nav\n  className=\"flex gap-4\"\n  aria-label=\"Main Menu\"\n/>\n".to_string(),
            unified_diff: "@@ -1,4 +1,4 @@\n <nav\n-  className=\"flex gap-2\"\n+  className=\"flex gap-4\"\n   aria-label=\"Main Menu\"\n />\n".to_string(),
            ..Default::default()
        },
    ];
    let untouched = vec![
        UntouchedFile {
            path: "src/lib.rs".to_string(),
            content: "mod old_billing;\n".to_string(),
            is_test: false,
        },
        UntouchedFile {
            path: "src/query_test.rs".to_string(),
            content: "let tbl = \"reviews\";\nlet path = \"/api/v1/html\";\n".to_string(),
            is_test: true,
        },
        UntouchedFile {
            path: "ios/Tests/AppCoreTests/LedgerTests.swift".to_string(),
            content: "import AppCore\n".to_string(),
            is_test: true,
        },
        UntouchedFile {
            path: "e2e/menu.spec.ts".to_string(),
            content: "page.getByRole('navigation', { name: 'Main Menu' });\n".to_string(),
            is_test: true,
        },
    ];
    let analysis = analyze_files(
        &changed,
        &untouched,
        &RepoMeta::default(),
        &ImpactConfig::default(),
    );
    assert!(analysis.impact_md.contains("src/lib.rs"));
    assert!(analysis.impact_md.contains("sql table `reviews`"));
    assert!(analysis.impact_md.contains("route `/api/v1/html`"));
    assert!(
        analysis
            .impact_md
            .contains("ios/Tests/AppCoreTests/LedgerTests.swift")
    );
    // Pure className edit on multiline <nav> must not emit unchanged sibling aria-label.
    assert!(!analysis.impact_md.contains("e2e/menu.spec.ts"));
}
