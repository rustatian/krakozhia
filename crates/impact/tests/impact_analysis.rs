use std::fs;
use std::path::Path;
use std::process::Command;

use krakozhia_impact::tree::{RepoMeta, UntouchedFile};
use krakozhia_impact::{ImpactConfig, analyze_files, analyze_repo};
use krakozhia_protocol::review::{FileChangeType, ReviewFileInput, SnapshotOrigin};
use tempfile::TempDir;

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo() -> TempDir {
    let tmp = TempDir::new().expect("tempdir");
    run_git(tmp.path(), &["init", "-b", "main"]);
    run_git(tmp.path(), &["config", "user.name", "Test"]);
    run_git(tmp.path(), &["config", "user.email", "test@example.com"]);
    tmp
}

fn write_file(root: &Path, rel: &str, body: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(full, body).expect("write file");
}

#[tokio::test]
async fn redlamp_pr464_ranks_tutor_spec_first_with_merged_context_and_ignores_css() {
    let repo = init_repo();
    let before = "\
export function App() {
  const navigation = ['Дневник', 'Тетрадь', 'Словарь', 'Олимпиады', 'Настройки'];
  return (
    <nav className=\"flex items-center gap-2\">
      {navigation.map((item) => <a key={item}>{item}</a>)}
    </nav>
  );
}
";
    write_file(repo.path(), "web/App.tsx", before);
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
    let after = "\
export function App() {
  const navigation = ['Дневник', 'Тетрадь', 'Словарь', 'Олимпиады', 'Полено', 'Настройки'];
  return (
    <nav className=\"flex items-center gap-4\">
      {navigation.map((item) => <a key={item}>{item}</a>)}
    </nav>
  );
}
";
    write_file(repo.path(), "web/App.tsx", after);
    run_git(repo.path(), &["add", "web/App.tsx"]);
    run_git(
        repo.path(),
        &["commit", "-m", "feat: add Poleno to navigation"],
    );
    let head_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);
    let diff = run_git(
        repo.path(),
        &["diff", "--no-ext-diff", "main...HEAD", "--", "web/App.tsx"],
    );

    let changed = vec![ReviewFileInput {
        path: "web/App.tsx".to_string(),
        change_type: FileChangeType::Modified,
        before_content: before.to_string(),
        after_content: after.to_string(),
        unified_diff: diff,
        ..Default::default()
    }];
    let analysis = analyze_repo(repo.path(), &head_sha, SnapshotOrigin::Commit, &changed)
        .await
        .expect("analyze repo");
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
    assert!(first_entry_line.contains("e2e/tutor.spec.ts"));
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
            unified_diff:
                "@@ -2 +2 @@\n-func Total() int { return 1 }\n+func Total() int { return 2 }\n"
                    .to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "web/utils/index.ts".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "export const formatPrice = () => '1';\n".to_string(),
            after_content: "export const formatPrice = () => '2';\n".to_string(),
            unified_diff:
                "@@ -1 +1 @@\n-export const formatPrice = () => '1';\n+export const formatPrice = () => '2';\n"
                    .to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "crates/api/src/types.rs".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "pub struct Invoice;\n".to_string(),
            after_content: "pub struct Invoice { pub total: i64 }\n".to_string(),
            unified_diff:
                "@@ -1 +1 @@\n-pub struct Invoice;\n+pub struct Invoice { pub total: i64 }\n"
                    .to_string(),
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
            unified_diff:
                "@@ -1 +1 @@\n-public struct Ledger {}\n+public struct Ledger { public var total = 0 }\n"
                    .to_string(),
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
    for needle in [
        "pkg/service/handler.go",
        "pkg/api/server_test.go",
        "imports `pkg/service/handler.go` (which imports `pkg/billing/calc.go`)",
        "web/page.ts",
        "web/page.spec.ts",
        "crates/api/src/lib.rs",
        "crates/server/src/handler.rs",
        "crates/server/tests/invoice_test.rs",
        "pypkg/service.py",
        "tests/test_service.py",
        "Tests/AppCoreTests/LedgerTests.swift",
    ] {
        assert!(analysis.impact_md.contains(needle), "missing {needle}");
    }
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
    assert!(analysis.impact_md.contains("sql table `billing_invoices`"));
    assert!(!analysis.impact_md.contains("symbol `calculate_discount`"));
    assert!(!analysis.impact_md.contains("src/caller.rs"));
    assert!(analysis.impact_md.contains("route `/api/v1/orders`"));
    assert!(analysis.impact_md.contains("flag `--dry-run-mode`"));
    assert!(analysis.impact_md.contains("env `BILLING_WEBHOOK_URL`"));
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
            unified_diff:
                "@@ -1 +1 @@\n-pub fn run_calc() {}\n+pub fn run_calc() { let _ = 1; }\n"
                    .to_string(),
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
            unified_diff:
                "@@ -1 +1 @@\n-public struct Ledger {}\n+public struct Ledger { public var x = 1 }\n"
                    .to_string(),
            ..Default::default()
        },
        ReviewFileInput {
            path: "web/Nav.tsx".to_string(),
            change_type: FileChangeType::Modified,
            before_content:
                "<nav\n  className=\"flex gap-2\"\n  aria-label=\"Main Menu\"\n/>\n".to_string(),
            after_content:
                "<nav\n  className=\"flex gap-4\"\n  aria-label=\"Main Menu\"\n/>\n".to_string(),
            unified_diff:
                "@@ -1,4 +1,4 @@\n <nav\n-  className=\"flex gap-2\"\n+  className=\"flex gap-4\"\n   aria-label=\"Main Menu\"\n />\n"
                    .to_string(),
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
    assert!(!analysis.impact_md.contains("e2e/menu.spec.ts"));
}
