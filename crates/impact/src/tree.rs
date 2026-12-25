//! Source tree loader, skip filters, test file classifier, and diff hunk line parser.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use std::process::Stdio;

use ignore::WalkBuilder;
use krakozhia_protocol::review::{FileChangeType, SnapshotOrigin};
use krakozhia_protocol::skill::is_review_lockfile;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::ImpactError;

/// Maximum untouched source file size indexed by the impact analyzer (512 KiB).
pub const MAX_UNTOUCHED_FILE_BYTES: usize = 512 * 1024;
const MAX_METADATA_FILE_BYTES: usize = 64 * 1024;

const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "vendor",
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    "coverage",
    "generated",
    "gen",
    "third_party",
    "Pods",
    ".build",
    "DerivedData",
];

const SKIPPED_EXTENSIONS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico", ".svg", ".woff", ".woff2", ".ttf", ".otf",
    ".pdf", ".zip", ".tar", ".gz", ".zst", ".wasm", ".binpb", ".sqlite", ".db", ".mp3", ".mp4",
    ".mov", ".exe", ".dll", ".so", ".dylib", ".a", ".o",
];

const TEST_DIR_SEGMENTS: &[&str] = &[
    "e2e",
    "test",
    "tests",
    "__tests__",
    "spec",
    "specs",
    "integration_tests",
    "uitests",
];

/// Untouched repository file loaded from either a Git commit tree or working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntouchedFile {
    /// Repository-relative POSIX path.
    pub path: String,
    /// Full UTF-8 file contents.
    pub content: String,
    /// True when the path matches test directory or filename conventions.
    pub is_test: bool,
}

/// 1-based line numbers touched on the before and after sides of a diff.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangedLines {
    /// Deleted or replaced 1-based line numbers from `before_content`.
    pub before: BTreeSet<usize>,
    /// Added or replaced 1-based line numbers from `after_content`.
    pub after: BTreeSet<usize>,
}

/// Repository metadata used to resolve Go module and Rust workspace imports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoMeta {
    /// Module path declared in root `go.mod`, if present.
    pub go_module: Option<String>,
    /// Maps normalized Rust crate name (`-` replaced with `_`) to crate root directory.
    pub rust_crates: BTreeMap<String, String>,
}

/// Result of loading untouched source files and import-resolution metadata.
#[derive(Debug, Clone, Default)]
pub struct LoadedTree {
    /// Sorted untouched files eligible for impact analysis.
    pub files: Vec<UntouchedFile>,
    /// Parsed `go.mod` and `Cargo.toml` metadata.
    pub repo_meta: RepoMeta,
}

struct LsTreeEntry {
    oid: String,
    path: String,
    is_meta: bool,
    is_untouched: bool,
}

struct HunkHeader {
    old_start: usize,
    new_start: usize,
}

/// Normalizes path separators to POSIX `/` and removes leading `/` or `./` prefixes.
pub(crate) fn normalize_rel_path(raw: &str) -> String {
    let normalized = raw.replace('\\', "/");
    let mut trimmed = normalized.trim();
    loop {
        if let Some(rest) = trimmed.strip_prefix("./") {
            trimmed = rest;
        } else if let Some(rest) = trimmed.strip_prefix('/') {
            trimmed = rest;
        } else {
            break;
        }
    }
    trimmed.to_string()
}

/// Returns true for generated, vendored, lockfile, or binary paths skipped during indexing.
pub fn should_skip_untouched_path(rel_path: &str) -> bool {
    let clean = normalize_rel_path(rel_path);
    if clean.is_empty() {
        return true;
    }
    for segment in clean.split('/') {
        if SKIPPED_DIRS.contains(&segment) {
            return true;
        }
    }
    if is_review_lockfile(&clean) {
        return true;
    }
    let lower = clean.to_ascii_lowercase();
    if lower.ends_with(".pb.go")
        || lower.ends_with(".pb.rs")
        || lower.ends_with(".min.js")
        || lower.ends_with(".min.css")
        || lower.ends_with(".map")
    {
        return true;
    }
    SKIPPED_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

/// Returns true when `rel_path` matches common unit, integration, or E2E test conventions.
pub fn is_test_file(rel_path: &str) -> bool {
    let clean = normalize_rel_path(rel_path);
    let mut parts = clean.split('/').peekable();
    let mut file_name = "";
    while let Some(seg) = parts.next() {
        if parts.peek().is_none() {
            file_name = seg;
        } else if TEST_DIR_SEGMENTS.contains(&seg.to_ascii_lowercase().as_str()) {
            return true;
        }
    }
    let lower = file_name.to_ascii_lowercase();
    if lower.contains("_test.")
        || lower.starts_with("test_")
        || lower.contains(".test.")
        || lower.contains(".spec.")
    {
        return true;
    }
    file_name.ends_with("Tests.swift")
        || file_name.ends_with("Test.swift")
        || file_name.ends_with("UITests.swift")
}

/// Extracts 1-based modified line numbers from a unified diff (with full-file fallback).
pub fn parse_changed_lines(
    unified_diff: &str,
    change_type: FileChangeType,
    before_content: &str,
    after_content: &str,
) -> ChangedLines {
    let mut out = ChangedLines::default();
    let mut in_hunk = false;
    let mut old_line = 0usize;
    let mut new_line = 0usize;

    for line in unified_diff.lines() {
        if let Some(header) = parse_hunk_header(line) {
            in_hunk = true;
            old_line = header.old_start;
            new_line = header.new_start;
            continue;
        }
        if !in_hunk || line.starts_with('\\') {
            continue;
        }
        if let Some(first) = line.bytes().next() {
            match first {
                b' ' => {
                    old_line += 1;
                    new_line += 1;
                }
                b'-' => {
                    out.before.insert(old_line);
                    old_line += 1;
                }
                b'+' => {
                    out.after.insert(new_line);
                    new_line += 1;
                }
                _ => {
                    in_hunk = false;
                }
            }
        }
    }

    if out.before.is_empty() && out.after.is_empty() && unified_diff.trim().is_empty() {
        match change_type {
            FileChangeType::Added => {
                for line_no in 1..=count_text_lines(after_content) {
                    out.after.insert(line_no);
                }
            }
            FileChangeType::Deleted => {
                for line_no in 1..=count_text_lines(before_content) {
                    out.before.insert(line_no);
                }
            }
            _ => {}
        }
    }

    out
}

fn parse_hunk_header(line: &str) -> Option<HunkHeader> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old_range, new_range) = ranges.split_once(" +")?;
    let old_start = old_range
        .split_once(',')
        .map_or(old_range, |(s, _)| s)
        .parse::<usize>()
        .ok()?;
    let new_start = new_range
        .split_once(',')
        .map_or(new_range, |(s, _)| s)
        .parse::<usize>()
        .ok()?;
    Some(HunkHeader {
        old_start,
        new_start,
    })
}

fn count_text_lines(content: &str) -> usize {
    if content.is_empty() {
        return 0;
    }
    let trimmed = content.strip_suffix('\n').unwrap_or(content);
    trimmed.split('\n').count()
}

fn is_repo_meta_file(clean_path: &str) -> bool {
    clean_path == "go.mod" || clean_path == "Cargo.toml" || clean_path.ends_with("/Cargo.toml")
}

fn parse_go_module(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("module ") {
            let module = rest.split_whitespace().next()?.trim_matches('"');
            if !module.is_empty() {
                return Some(module.to_string());
            }
        }
    }
    None
}

fn parse_cargo_package_name(content: &str) -> Option<String> {
    let mut in_package = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_package = trimmed == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "name" {
            continue;
        }
        let raw_val = value.split('#').next().unwrap_or("").trim();
        let pkg = raw_val.trim_matches('"').trim_matches('\'');
        if !pkg.is_empty() {
            return Some(pkg.replace('-', "_"));
        }
    }
    None
}

fn record_meta_file(meta: &mut RepoMeta, clean_path: &str, content: &str) {
    if clean_path == "go.mod" {
        if let Some(module) = parse_go_module(content) {
            meta.go_module = Some(module);
        }
        return;
    }
    if (clean_path == "Cargo.toml" || clean_path.ends_with("/Cargo.toml"))
        && let Some(crate_name) = parse_cargo_package_name(content)
    {
        let dir = clean_path
            .rsplit_once('/')
            .map_or("", |(parent, _)| parent)
            .to_string();
        meta.rust_crates.insert(crate_name, dir);
    }
}

/// Loads untouched repository files from the exact Git commit tree or working tree.
pub async fn load_untouched_files(
    repo_root: &Path,
    head_sha: &str,
    origin: SnapshotOrigin,
    changed_paths: &HashSet<String>,
) -> Result<LoadedTree, ImpactError> {
    match origin {
        SnapshotOrigin::Commit => load_from_git_tree(repo_root, head_sha, changed_paths).await,
        SnapshotOrigin::WorkingTree => load_from_working_tree(repo_root, changed_paths),
    }
}

async fn load_from_git_tree(
    repo_root: &Path,
    head_sha: &str,
    changed_paths: &HashSet<String>,
) -> Result<LoadedTree, ImpactError> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args([
            "-c",
            "core.quotePath=false",
            "ls-tree",
            "-r",
            "-l",
            "-z",
            "--full-tree",
            head_sha,
        ])
        .output()
        .await?;
    if !out.status.success() {
        return Err(ImpactError::Git {
            command: format!("ls-tree {head_sha}"),
            message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }

    let entries = parse_ls_tree_entries(&out.stdout, changed_paths);
    if entries.is_empty() {
        return Ok(LoadedTree::default());
    }

    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ImpactError::InvalidInput("missing stdin for git cat-file".to_string()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ImpactError::InvalidInput("missing stdout for git cat-file".to_string()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ImpactError::InvalidInput("missing stderr for git cat-file".to_string()))?;

    let oids: Vec<String> = entries.iter().map(|entry| entry.oid.clone()).collect();
    let writer = async move {
        for oid in &oids {
            stdin.write_all(oid.as_bytes()).await?;
            stdin.write_all(b"\n").await?;
        }
        stdin.shutdown().await?;
        Ok::<(), ImpactError>(())
    };

    let reader = async move {
        let mut buf_reader = BufReader::new(stdout);
        let mut files = Vec::new();
        let mut repo_meta = RepoMeta::default();
        let mut header = String::new();

        for entry in &entries {
            header.clear();
            let read_len = buf_reader.read_line(&mut header).await?;
            if read_len == 0 {
                return Err(ImpactError::Git {
                    command: "cat-file --batch".to_string(),
                    message: format!("unexpected EOF reading header for {}", entry.path),
                });
            }
            let trimmed = header.trim_end_matches(['\r', '\n']);
            let mut parts = trimmed.split_whitespace();
            let _oid = parts.next();
            let Some(kind) = parts.next() else {
                return Err(ImpactError::Git {
                    command: "cat-file --batch".to_string(),
                    message: format!("malformed header: {trimmed:?}"),
                });
            };
            if kind == "missing" {
                continue;
            }
            let Some(size_str) = parts.next() else {
                return Err(ImpactError::Git {
                    command: "cat-file --batch".to_string(),
                    message: format!("missing size in header: {trimmed:?}"),
                });
            };
            let size: usize = size_str.parse().map_err(|err| {
                ImpactError::InvalidInput(format!(
                    "parse blob size {size_str:?} for {}: {err}",
                    entry.path
                ))
            })?;
            let max_allowed = if entry.is_untouched {
                MAX_UNTOUCHED_FILE_BYTES
            } else {
                MAX_METADATA_FILE_BYTES
            };
            if size > max_allowed || kind != "blob" {
                let to_skip = size.checked_add(1).ok_or_else(|| {
                    ImpactError::InvalidInput("blob size overflow reading git cat-file".to_string())
                })?;
                discard_bytes(&mut buf_reader, to_skip).await?;
                continue;
            }
            let mut data = vec![0u8; size];
            buf_reader.read_exact(&mut data).await?;
            let mut nl = [0u8; 1];
            buf_reader.read_exact(&mut nl).await?;
            if nl[0] != b'\n' {
                return Err(ImpactError::Git {
                    command: "cat-file --batch".to_string(),
                    message: format!("malformed framing after {}", entry.path),
                });
            }

            if data.contains(&0) {
                continue;
            }
            let Ok(content) = String::from_utf8(data) else {
                continue;
            };
            if entry.is_meta {
                record_meta_file(&mut repo_meta, &entry.path, &content);
            }
            if entry.is_untouched {
                files.push(UntouchedFile {
                    is_test: is_test_file(&entry.path),
                    path: entry.path.clone(),
                    content,
                });
            }
        }
        Ok::<LoadedTree, ImpactError>(LoadedTree { files, repo_meta })
    };

    let stderr_reader = async move {
        let mut buf = Vec::new();
        let mut err_reader = BufReader::new(stderr);
        err_reader.read_to_end(&mut buf).await?;
        Ok::<Vec<u8>, ImpactError>(buf)
    };

    let (_, mut tree, err_bytes) = tokio::try_join!(writer, reader, stderr_reader)?;
    let status = child.wait().await?;
    if !status.success() {
        return Err(ImpactError::Git {
            command: "cat-file --batch".to_string(),
            message: String::from_utf8_lossy(&err_bytes).trim().to_string(),
        });
    }
    tree.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(tree)
}

async fn discard_bytes<R: AsyncReadExt + Unpin>(
    reader: &mut R,
    mut remaining: usize,
) -> Result<(), ImpactError> {
    let mut scratch = [0u8; 4096];
    while remaining > 0 {
        let chunk = remaining.min(scratch.len());
        reader.read_exact(&mut scratch[..chunk]).await?;
        remaining -= chunk;
    }
    Ok(())
}

fn parse_ls_tree_entries(raw: &[u8], changed_paths: &HashSet<String>) -> Vec<LsTreeEntry> {
    let mut entries = Vec::new();
    for record in raw.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(record) else {
            continue;
        };
        let Some((meta, raw_path)) = text.split_once('\t') else {
            continue;
        };
        let mut cols = meta.split_whitespace();
        let (Some(mode), Some(obj_type), Some(oid), Some(size_str)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if obj_type != "blob" || !matches!(mode, "100644" | "100755") {
            continue;
        }
        let Ok(size) = size_str.parse::<usize>() else {
            continue;
        };
        if size == 0 {
            continue;
        }
        let path = normalize_rel_path(raw_path);
        if path.is_empty() {
            continue;
        }
        let is_meta = is_repo_meta_file(&path)
            && size <= MAX_METADATA_FILE_BYTES
            && !has_skipped_dir_segment(&path);
        let is_untouched = size <= MAX_UNTOUCHED_FILE_BYTES
            && !changed_paths.contains(&path)
            && !should_skip_untouched_path(&path);
        if is_meta || is_untouched {
            entries.push(LsTreeEntry {
                oid: oid.to_string(),
                path,
                is_meta,
                is_untouched,
            });
        }
    }
    entries
}

fn has_skipped_dir_segment(clean_path: &str) -> bool {
    let mut parts = clean_path.split('/').peekable();
    while let Some(seg) = parts.next() {
        if parts.peek().is_some() && SKIPPED_DIRS.contains(&seg) {
            return true;
        }
    }
    false
}

fn load_from_working_tree(
    repo_root: &Path,
    changed_paths: &HashSet<String>,
) -> Result<LoadedTree, ImpactError> {
    let mut files = Vec::new();
    let mut repo_meta = RepoMeta::default();

    let walker = WalkBuilder::new(repo_root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .follow_links(false)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                let name = entry.file_name().to_string_lossy();
                return !SKIPPED_DIRS.contains(&name.as_ref());
            }
            true
        })
        .build();

    for result in walker {
        let Ok(entry) = result else {
            continue;
        };
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(repo_root) else {
            continue;
        };
        let path = normalize_rel_path(&rel.to_string_lossy());
        if path.is_empty() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Ok(size) = usize::try_from(meta.len()) else {
            continue;
        };
        if size == 0 {
            continue;
        }
        let is_meta = is_repo_meta_file(&path)
            && size <= MAX_METADATA_FILE_BYTES
            && !has_skipped_dir_segment(&path);
        let is_untouched = size <= MAX_UNTOUCHED_FILE_BYTES
            && !changed_paths.contains(&path)
            && !should_skip_untouched_path(&path);
        if !is_meta && !is_untouched {
            continue;
        }
        let Ok(data) = fs::read(entry.path()) else {
            continue;
        };
        if data.contains(&0) {
            continue;
        }
        let Ok(content) = String::from_utf8(data) else {
            continue;
        };
        if is_meta {
            record_meta_file(&mut repo_meta, &path, &content);
        }
        if is_untouched {
            files.push(UntouchedFile {
                is_test: is_test_file(&path),
                path,
                content,
            });
        }
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(LoadedTree { files, repo_meta })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_skip_untouched_path_filters_vendor_generated_lockfiles_and_binaries() {
        let cases = [
            ("node_modules/react/index.js", true),
            ("target/debug/app.rs", true),
            ("vendor/github.com/foo/bar.go", true),
            ("dist/bundle.js", true),
            ("Cargo.lock", true),
            ("web/app.pb.go", true),
            ("web/app.min.js", true),
            ("assets/logo.png", true),
            ("src/app.rs", false),
            ("e2e/tutor.spec.ts", false),
            ("web/App.tsx", false),
        ];
        for (path, want) in cases {
            assert_eq!(should_skip_untouched_path(path), want, "path={path}");
        }
    }

    #[test]
    fn is_test_file_matches_directories_and_naming_conventions() {
        let cases = [
            ("e2e/tutor.spec.ts", true),
            ("pkg/foo/bar_test.go", true),
            ("tests/integration.rs", true),
            ("src/__tests__/app.tsx", true),
            ("python/test_billing.py", true),
            ("AppTests/LoginTests.swift", true),
            ("web/App.tsx", false),
            ("src/testing_helpers.rs", false),
        ];
        for (path, want) in cases {
            assert_eq!(is_test_file(path), want, "path={path}");
        }
    }

    #[test]
    fn parse_changed_lines_tracks_hunk_offsets_and_falls_back_when_empty() {
        let diff = "\
--- a/app.ts
+++ b/app.ts
@@ -10,4 +10,5 @@
 const a = 1;
-const b = 2;
+const b = 3;
+const c = 4;
 const d = 5;
";
        let parsed = parse_changed_lines(diff, FileChangeType::Modified, "", "");
        assert_eq!(parsed.before, BTreeSet::from([11]));
        assert_eq!(parsed.after, BTreeSet::from([11, 12]));

        let added = parse_changed_lines("", FileChangeType::Added, "", "line1\nline2\n");
        assert_eq!(added.after, BTreeSet::from([1, 2]));
        assert!(added.before.is_empty());

        let deleted = parse_changed_lines("", FileChangeType::Deleted, "old1\nold2", "");
        assert_eq!(deleted.before, BTreeSet::from([1, 2]));
        assert!(deleted.after.is_empty());
    }

    #[test]
    fn record_meta_file_parses_go_mod_and_cargo_toml() {
        let mut meta = RepoMeta::default();
        record_meta_file(
            &mut meta,
            "go.mod",
            "module github.com/acme/app\n\ngo 1.24\n",
        );
        record_meta_file(
            &mut meta,
            "crates/api/Cargo.toml",
            "[package]\nname = \"krakozhia-api\"\nversion = \"0.1.0\"\n",
        );
        assert_eq!(meta.go_module.as_deref(), Some("github.com/acme/app"));
        assert_eq!(
            meta.rust_crates.get("krakozhia_api").map(String::as_str),
            Some("crates/api")
        );
    }
}
