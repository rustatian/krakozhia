//! Deterministic finding anchor verification, snippet extraction, and reference normalization.

use std::fs;
use std::path::Path;

use krakozhia_protocol::error::ApiError;
use krakozhia_protocol::finding::{RawFindingInput, ReviewFindingReference, ReviewFindingSide};
use krakozhia_protocol::temporal::VerifiedFinding;

const MAX_CODE_REFERENCES: usize = 12;
const MAX_REFERENCE_SNIPPET_BYTES: usize = 8 * 1024;
const MAX_SNIPPET_LINES: usize = 30;
const MAX_SNIPPET_BYTES: usize = 4096;

/// Validates and normalizes a repository-relative POSIX path without traversal.
pub fn normalize_review_path(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::invalid_argument("file path is required"));
    }
    if trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(ApiError::invalid_argument(format!(
            "invalid file path \"{raw}\""
        )));
    }
    if trimmed.starts_with('/') {
        return Err(ApiError::invalid_argument(format!(
            "file path \"{raw}\" must be repository-relative"
        )));
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ApiError::invalid_argument(format!(
            "file path \"{raw}\" must be repository-relative"
        )));
    }
    let mut stack = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.pop().is_none() {
                return Err(ApiError::invalid_argument(format!(
                    "invalid relative file path \"{raw}\""
                )));
            }
            continue;
        }
        stack.push(seg);
    }
    if stack.is_empty() {
        return Err(ApiError::invalid_argument(format!(
            "invalid relative file path \"{raw}\""
        )));
    }
    Ok(stack.join("/"))
}

/// Validates and bounds cross-file code references attached to a finding.
pub fn normalize_code_references(
    refs: &[ReviewFindingReference],
) -> Result<Vec<ReviewFindingReference>, ApiError> {
    let mut out = Vec::with_capacity(refs.len().min(MAX_CODE_REFERENCES));
    for item in refs.iter().take(MAX_CODE_REFERENCES) {
        let file_path = item.file_path.trim();
        if file_path.is_empty() {
            continue;
        }
        let clean_path = normalize_review_path(file_path)?;
        let snippet = truncate_utf8(&item.snippet, MAX_REFERENCE_SNIPPET_BYTES);
        let start_line = item.start_line.max(0);
        let end_line = if item.end_line > 0 {
            item.end_line.max(start_line)
        } else {
            start_line
        };
        out.push(ReviewFindingReference {
            file_path: clean_path,
            symbol: item.symbol.trim().to_string(),
            start_line,
            end_line,
            snippet,
        });
    }
    Ok(out)
}

/// Verifies a finding anchor directly against materialized snapshot files on disk.
pub fn verify_and_normalize_finding_on_disk(
    raw: &RawFindingInput,
    snapshot_dir: &Path,
) -> Result<VerifiedFinding, ApiError> {
    let references = normalize_code_references(&raw.references)?;
    let trimmed = raw.file_path.trim();
    if raw.side == ReviewFindingSide::General || trimmed.is_empty() {
        return Ok(build_general_finding(raw, String::new(), true, references));
    }
    let Ok(clean_path) = normalize_review_path(trimmed) else {
        return Ok(build_general_finding(raw, String::new(), false, references));
    };

    let primary = read_snapshot_side(snapshot_dir, &clean_path, raw.side);
    let anchor_verified = primary
        .as_deref()
        .is_some_and(|content| lines_in_range(content, raw.start_line, raw.end_line));

    let (mut side, mut content) = match primary {
        Some(text) if !split_lines(&text).is_empty() => (raw.side, text),
        _ => {
            let fallback_side = match raw.side {
                ReviewFindingSide::After => ReviewFindingSide::Before,
                ReviewFindingSide::Before => ReviewFindingSide::After,
                ReviewFindingSide::General => ReviewFindingSide::General,
            };
            match read_snapshot_side(snapshot_dir, &clean_path, fallback_side) {
                Some(text) if !split_lines(&text).is_empty() => (fallback_side, text),
                _ => {
                    return Ok(build_general_finding(
                        raw,
                        clean_path,
                        anchor_verified,
                        references,
                    ));
                }
            }
        }
    };

    if raw.start_line <= 0 {
        return Ok(build_general_finding(
            raw,
            clean_path,
            anchor_verified,
            references,
        ));
    }
    let max_lines = split_lines(&content).len();
    let max_i32 = i32::try_from(max_lines).unwrap_or(i32::MAX);
    let start_line = raw.start_line.min(max_i32);
    let end_line = raw.end_line.max(start_line).min(max_i32);
    let code_snippet = extract_line_snippet(&content, start_line, end_line);
    if code_snippet.is_empty() {
        side = ReviewFindingSide::General;
    }
    content.clear();

    Ok(VerifiedFinding {
        title: raw.title.trim().to_string(),
        severity: raw.severity,
        likelihood: raw.likelihood,
        category: raw.category,
        file_path: clean_path,
        side,
        start_line,
        end_line,
        code_snippet,
        anchor_verified,
        body_md: raw.body_md.trim().to_string(),
        trigger_md: raw.trigger_md.trim().to_string(),
        suggested_fix_md: raw.suggested_fix_md.trim().to_string(),
        references,
    })
}

fn build_general_finding(
    raw: &RawFindingInput,
    file_path: String,
    anchor_verified: bool,
    references: Vec<ReviewFindingReference>,
) -> VerifiedFinding {
    VerifiedFinding {
        title: raw.title.trim().to_string(),
        severity: raw.severity,
        likelihood: raw.likelihood,
        category: raw.category,
        file_path,
        side: ReviewFindingSide::General,
        start_line: 0,
        end_line: 0,
        code_snippet: String::new(),
        anchor_verified,
        body_md: raw.body_md.trim().to_string(),
        trigger_md: raw.trigger_md.trim().to_string(),
        suggested_fix_md: raw.suggested_fix_md.trim().to_string(),
        references,
    }
}

fn read_snapshot_side(
    snapshot_dir: &Path,
    clean_path: &str,
    side: ReviewFindingSide,
) -> Option<String> {
    let subdir = match side {
        ReviewFindingSide::After => "files",
        ReviewFindingSide::Before => "before",
        ReviewFindingSide::General => return None,
    };
    let mut path = snapshot_dir.join(subdir);
    for seg in clean_path.split('/') {
        path.push(seg);
        let meta = fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    fs::read_to_string(path).ok()
}

fn lines_in_range(content: &str, start_line: i32, end_line: i32) -> bool {
    let lines = split_lines(content);
    if lines.is_empty() {
        return false;
    }
    let effective_end = if end_line == 0 { start_line } else { end_line };
    start_line >= 1 && effective_end >= start_line && (effective_end as usize) <= lines.len()
}

fn split_lines(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    content
        .strip_suffix('\n')
        .unwrap_or(content)
        .split('\n')
        .collect()
}

fn extract_line_snippet(content: &str, start_line: i32, end_line: i32) -> String {
    let lines = split_lines(content);
    if lines.is_empty() || start_line < 1 {
        return String::new();
    }
    let start_idx = (start_line as usize).saturating_sub(1).min(lines.len() - 1);
    let end_idx = (end_line.max(start_line) as usize)
        .min(lines.len())
        .min(start_idx + MAX_SNIPPET_LINES);
    truncate_utf8(&lines[start_idx..end_idx].join("\n"), MAX_SNIPPET_BYTES)
}

fn truncate_utf8(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut cut = max_bytes;
    while !raw.is_char_boundary(cut) {
        cut -= 1;
    }
    raw[..cut].to_string()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn verify_and_normalize_checks_snapshot_lines_fallback_and_rejects_traversal() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("files/src")).unwrap();
        fs::create_dir_all(tmp.path().join("before/src")).unwrap();
        fs::write(
            tmp.path().join("files/src/lib.rs"),
            "fn a() {}\nfn b() {}\n",
        )
        .unwrap();
        fs::write(tmp.path().join("before/src/old.rs"), "fn old() {}\n").unwrap();

        let ok = verify_and_normalize_finding_on_disk(
            &RawFindingInput {
                title: "Bug".to_string(),
                file_path: "src/lib.rs".to_string(),
                side: ReviewFindingSide::After,
                start_line: 1,
                end_line: 2,
                references: vec![ReviewFindingReference {
                    file_path: "src/old.rs".to_string(),
                    symbol: "old".to_string(),
                    start_line: 1,
                    end_line: 1,
                    snippet: "fn old() {}".to_string(),
                }],
                ..Default::default()
            },
            tmp.path(),
        )
        .unwrap();
        assert!(ok.anchor_verified);
        assert_eq!(ok.code_snippet, "fn a() {}\nfn b() {}");

        let bad_line = verify_and_normalize_finding_on_disk(
            &RawFindingInput {
                title: "OOB".to_string(),
                file_path: "src/lib.rs".to_string(),
                side: ReviewFindingSide::After,
                start_line: 9,
                end_line: 10,
                ..Default::default()
            },
            tmp.path(),
        )
        .unwrap();
        assert!(!bad_line.anchor_verified);
        assert_eq!(bad_line.start_line, 2);

        let fallback = verify_and_normalize_finding_on_disk(
            &RawFindingInput {
                title: "Deleted".to_string(),
                file_path: "src/old.rs".to_string(),
                side: ReviewFindingSide::After,
                start_line: 1,
                end_line: 1,
                ..Default::default()
            },
            tmp.path(),
        )
        .unwrap();
        assert!(!fallback.anchor_verified);
        assert_eq!(fallback.side, ReviewFindingSide::Before);

        let abs_ref = verify_and_normalize_finding_on_disk(
            &RawFindingInput {
                references: vec![ReviewFindingReference {
                    file_path: "/etc/passwd".to_string(),
                    symbol: String::new(),
                    start_line: 1,
                    end_line: 1,
                    snippet: String::new(),
                }],
                ..Default::default()
            },
            tmp.path(),
        );
        assert!(abs_ref.is_err());
    }
}
