//! Containment validation, dependency allowlist checks, URI mapping, and UTF-16 helpers.

use std::ffi::OsStr;
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use krakozhia_artifacts::validate_relative_path;
use serde::Serialize;
use url::Url;

use crate::error::LspServiceError;

const MAX_DEP_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DEP_SLICE_LINES: u32 = 400;
const MAX_DEP_SLICE_BYTES: usize = 64 * 1024;

/// Validated file inside a review workspace.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedWorkspaceFile {
    pub abs_path: PathBuf,
    pub rel_path: String,
}

/// Normalized path derived from an LSP `file://` URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NormalizedPath {
    pub path: String,
    pub in_workspace: bool,
}

/// Bounded line slice read from an allowlisted dependency file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct DependencyFileSlice {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub total_lines: usize,
    pub truncated: bool,
    pub content: String,
}

/// Resolves a repository-relative path strictly inside `repo_root`.
pub(crate) fn resolve_workspace_file(
    repo_root: &Path,
    rel_path: &str,
) -> Result<ResolvedWorkspaceFile, LspServiceError> {
    let clean = validate_relative_path(rel_path)?;
    let canon_root = fs::canonicalize(repo_root).map_err(|_| {
        LspServiceError::NotFound("workspace repository directory is missing".to_string())
    })?;
    let canon_target = fs::canonicalize(canon_root.join(&clean))
        .map_err(|_| LspServiceError::NotFound(format!("file not found: {clean}")))?;
    if !canon_target.starts_with(&canon_root) || !canon_target.is_file() {
        return Err(LspServiceError::InvalidArgument(format!(
            "path {clean:?} escapes workspace or is not a file"
        )));
    }
    Ok(ResolvedWorkspaceFile {
        abs_path: canon_target,
        rel_path: clean,
    })
}

/// Resolves a dependency file path strictly inside `allow_roots` or workspace `node_modules`.
pub(crate) fn resolve_dependency_file(
    repo_root: &Path,
    allow_roots: &[PathBuf],
    raw_path: &str,
) -> Result<PathBuf, LspServiceError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(LspServiceError::InvalidArgument(
            "dependency path is required".to_string(),
        ));
    }

    let candidate = Path::new(trimmed);
    let target = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        let clean = validate_relative_path(trimmed)?;
        let rel = Path::new(&clean);
        if !contains_node_modules_component(rel) {
            return Err(LspServiceError::InvalidArgument(
                "relative dependency path must lie inside node_modules".to_string(),
            ));
        }
        repo_root.join(rel)
    };

    let canon_target = fs::canonicalize(&target)
        .map_err(|_| LspServiceError::NotFound("dependency file not found".to_string()))?;
    if !canon_target.is_file() {
        return Err(LspServiceError::InvalidArgument(
            "dependency path must reference a regular file".to_string(),
        ));
    }

    if is_allowed_dependency_path(&canon_target, repo_root, allow_roots) {
        return Ok(canon_target);
    }
    Err(LspServiceError::InvalidArgument(
        "dependency path is outside allowlisted roots".to_string(),
    ))
}

/// Reads a bounded UTF-8 line range from a validated dependency file.
pub(crate) fn read_dependency_lines(
    path: &Path,
    start_line: u32,
    end_line: u32,
) -> Result<DependencyFileSlice, LspServiceError> {
    if start_line < 1 || end_line < start_line {
        return Err(LspServiceError::InvalidArgument(
            "start_line must be >= 1 and end_line must be >= start_line".to_string(),
        ));
    }
    let metadata = fs::metadata(path)?;
    if metadata.len() > MAX_DEP_FILE_BYTES {
        return Err(LspServiceError::InvalidArgument(format!(
            "dependency file exceeds {MAX_DEP_FILE_BYTES} bytes"
        )));
    }
    let mut raw = Vec::new();
    fs::File::open(path)?
        .take(MAX_DEP_FILE_BYTES + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_DEP_FILE_BYTES {
        return Err(LspServiceError::InvalidArgument(format!(
            "dependency file exceeds {MAX_DEP_FILE_BYTES} bytes"
        )));
    }
    if raw.contains(&0) {
        return Err(LspServiceError::InvalidArgument(
            "dependency file is binary".to_string(),
        ));
    }
    let text = String::from_utf8(raw).map_err(|_| {
        LspServiceError::InvalidArgument("dependency file is not UTF-8".to_string())
    })?;

    let lines: Vec<&str> = text.lines().collect();
    let total_lines = lines.len();
    let start_idx = (start_line - 1) as usize;
    let max_end_line = start_line.saturating_add(MAX_DEP_SLICE_LINES - 1);
    let effective_end_line = end_line.min(max_end_line);
    let mut truncated = end_line > max_end_line;

    let mut content = String::new();
    let mut actual_end = 0u32;
    if start_idx < total_lines {
        let stop_idx = (effective_end_line as usize).min(total_lines);
        for (offset, line) in lines[start_idx..stop_idx].iter().enumerate() {
            let needed = line.len() + usize::from(!content.is_empty());
            if content.len() + needed > MAX_DEP_SLICE_BYTES {
                truncated = true;
                break;
            }
            if !content.is_empty() {
                content.push('\n');
            }
            content.push_str(line);
            actual_end = start_line + offset as u32;
        }
    }

    Ok(DependencyFileSlice {
        path: path.to_string_lossy().into_owned(),
        start_line,
        end_line: actual_end,
        total_lines,
        truncated,
        content,
    })
}

/// Converts an LSP `file://` URI into a repo-relative path or allowlisted dependency path.
///
/// Returns `None` for non-file URIs or paths outside both `repo_root` and `allow_roots`.
pub(crate) fn normalize_lsp_uri(
    uri: &str,
    repo_root: &Path,
    allow_roots: &[PathBuf],
) -> Option<NormalizedPath> {
    let parsed = Url::parse(uri).ok()?;
    if parsed.scheme() != "file" {
        return None;
    }
    let file_path = parsed.to_file_path().ok()?;
    let canon_file = fs::canonicalize(&file_path).ok()?;
    if !canon_file.is_file() {
        return None;
    }
    if let Ok(canon_root) = fs::canonicalize(repo_root)
        && let Ok(rel) = canon_file.strip_prefix(&canon_root)
        && !rel.as_os_str().is_empty()
    {
        return Some(NormalizedPath {
            path: path_to_posix(rel),
            in_workspace: true,
        });
    }
    if is_allowed_dependency_path(&canon_file, repo_root, allow_roots) {
        return Some(NormalizedPath {
            path: canon_file.to_string_lossy().into_owned(),
            in_workspace: false,
        });
    }
    None
}

/// Converts an absolute path under `repo_root` into a normalized POSIX relative path.
pub(crate) fn to_repo_relative_posix(repo_root: &Path, path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return validate_relative_path(&path.to_string_lossy()).ok();
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    if let Ok(canon_root) = fs::canonicalize(repo_root)
        && let Ok(canon_path) = fs::canonicalize(path)
    {
        let rel = canon_path.strip_prefix(&canon_root).ok()?;
        if rel.as_os_str().is_empty() {
            return None;
        }
        return Some(path_to_posix(rel));
    }
    let rel = path.strip_prefix(repo_root).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    Some(path_to_posix(rel))
}

/// Converts a `Path` to a slash-separated POSIX string.
pub(crate) fn path_to_posix(path: &Path) -> String {
    let mut parts = Vec::new();
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy());
        }
    }
    parts.join("/")
}

/// Converts a 1-based Unicode scalar character column into a 0-based LSP UTF-16 column.
pub(crate) fn utf8_col_to_utf16(line: &str, one_based_char: u32) -> u32 {
    let target_chars = one_based_char.saturating_sub(1) as usize;
    let mut utf16 = 0u32;
    for ch in line.chars().take(target_chars) {
        utf16 = utf16.saturating_add(ch.len_utf16() as u32);
    }
    utf16
}

/// Converts a 0-based LSP UTF-16 column into a 1-based Unicode scalar character column.
pub(crate) fn utf16_col_to_utf8(line: &str, zero_based_utf16: u32) -> u32 {
    let mut seen_utf16 = 0u32;
    let mut char_col = 1u32;
    for ch in line.chars() {
        if seen_utf16 >= zero_based_utf16 {
            break;
        }
        seen_utf16 = seen_utf16.saturating_add(ch.len_utf16() as u32);
        char_col = char_col.saturating_add(1);
    }
    char_col
}

fn is_allowed_dependency_path(
    canon_target: &Path,
    repo_root: &Path,
    allow_roots: &[PathBuf],
) -> bool {
    if let Ok(canon_root) = fs::canonicalize(repo_root)
        && let Ok(rel) = canon_target.strip_prefix(&canon_root)
        && contains_node_modules_component(rel)
    {
        return true;
    }
    for root in allow_roots {
        if let Ok(canon_allow) = fs::canonicalize(root)
            && canon_target.starts_with(&canon_allow)
        {
            return true;
        }
    }
    false
}

fn contains_node_modules_component(path: &Path) -> bool {
    path.components()
        .any(|comp| matches!(comp, Component::Normal(seg) if seg == OsStr::new("node_modules")))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn workspace_and_dependency_path_checks_block_traversal_and_symlinks() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("ws-a/repo");
        let sibling = tmp.path().join("ws-b/repo");
        let allow_root = tmp.path().join("cargo-src");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(&sibling).unwrap();
        fs::create_dir_all(allow_root.join("crate-1")).unwrap();

        let ws_file = repo.join("src/lib.rs");
        let nm_file = repo.join("node_modules/pkg/index.js");
        let sib_file = sibling.join("secret.rs");
        let dep_file = allow_root.join("crate-1/lib.rs");
        fs::write(&ws_file, "pub fn ok() {}\n").unwrap();
        fs::write(&nm_file, "export const x = 1;\n").unwrap();
        fs::write(&sib_file, "pub fn other() {}\n").unwrap();
        fs::write(&dep_file, "line1\nline2\nline3\n").unwrap();

        symlink(&sib_file, repo.join("src/escape.rs")).unwrap();
        symlink(&sib_file, allow_root.join("crate-1/escape.rs")).unwrap();

        assert!(resolve_workspace_file(&repo, "src/lib.rs").is_ok());
        assert!(resolve_workspace_file(&repo, "../secret.rs").is_err());
        assert!(resolve_workspace_file(&repo, "src/escape.rs").is_err());

        let allow = vec![allow_root.clone()];
        assert!(resolve_dependency_file(&repo, &allow, &dep_file.to_string_lossy()).is_ok());
        assert!(resolve_dependency_file(&repo, &allow, "node_modules/pkg/index.js").is_ok());
        assert!(resolve_dependency_file(&repo, &allow, &nm_file.to_string_lossy()).is_ok());
        assert!(resolve_dependency_file(&repo, &allow, "src/lib.rs").is_err());
        assert!(resolve_dependency_file(&repo, &allow, &sib_file.to_string_lossy()).is_err());
        assert!(
            resolve_dependency_file(
                &repo,
                &allow,
                &allow_root.join("crate-1/escape.rs").to_string_lossy()
            )
            .is_err()
        );

        let dep_uri = Url::from_file_path(&dep_file).unwrap().to_string();
        let ws_uri = Url::from_file_path(&ws_file).unwrap().to_string();
        let sib_uri = Url::from_file_path(&sib_file).unwrap().to_string();
        assert_eq!(
            normalize_lsp_uri(&ws_uri, &repo, &allow),
            Some(NormalizedPath {
                path: "src/lib.rs".to_string(),
                in_workspace: true,
            })
        );
        assert!(
            normalize_lsp_uri(&dep_uri, &repo, &allow)
                .is_some_and(|p| !p.in_workspace && p.path.ends_with("crate-1/lib.rs"))
        );
        assert_eq!(normalize_lsp_uri(&sib_uri, &repo, &allow), None);
        let root_uri = Url::from_file_path(&repo).unwrap().to_string();
        assert_eq!(normalize_lsp_uri(&root_uri, &repo, &allow), None);

        assert_eq!(
            to_repo_relative_posix(&repo, &repo.join("src/escape.rs")),
            None
        );
        assert_eq!(
            to_repo_relative_posix(
                &repo,
                Path::new(&format!("{}/src/../outside.rs", repo.display()))
            ),
            None
        );

        let huge_line = "x".repeat(MAX_DEP_SLICE_BYTES + 10);
        let huge_file = allow_root.join("crate-1/huge.rs");
        fs::write(&huge_file, format!("{huge_line}\nsecond\n")).unwrap();
        let huge_slice = read_dependency_lines(&huge_file, 1, 2).unwrap();
        assert!(huge_slice.truncated);
        assert!(huge_slice.content.is_empty());
        assert_eq!(huge_slice.end_line, 0);

        let slice = read_dependency_lines(&dep_file, 2, 3).unwrap();
        assert_eq!(slice.content, "line2\nline3");
        assert_eq!(slice.total_lines, 3);
        assert!(!slice.truncated);
        assert!(read_dependency_lines(&dep_file, 0, 1).is_err());
        assert!(read_dependency_lines(&dep_file, 3, 2).is_err());
    }

    #[test]
    fn utf16_column_conversions_handle_multibyte_chars() {
        let line = "let s = \"😀a\";";
        // '😀' is 1-based char 10 (2 UTF-16 code units), so 'a' (char 11) sits at UTF-16 offset 11.
        assert_eq!(utf8_col_to_utf16(line, 11), 11);
        assert_eq!(utf16_col_to_utf8(line, 11), 11);
        assert_eq!(utf8_col_to_utf16(line, 1), 0);
        assert_eq!(utf16_col_to_utf8(line, 0), 1);
    }
}
