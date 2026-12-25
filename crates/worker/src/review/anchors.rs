//! Deterministic finding anchor verification, snippet extraction, and reference normalization.

use std::fs;
use std::path::Path;

use krakozhia_protocol::error::ApiError;
use krakozhia_protocol::finding::{
    RawFindingInput, ReviewFindingReference, ReviewFindingSide, normalize_code_references,
    normalize_review_path,
};
use krakozhia_protocol::temporal::VerifiedFinding;

const MAX_SNIPPET_LINES: usize = 30;
const MAX_SNIPPET_BYTES: usize = 4096;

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
    let mut side = raw.side;
    let (content, from_primary) = match primary {
        Some(text) if !text.is_empty() => (text, true),
        _ => match read_fallback_side(snapshot_dir, &clean_path, raw.side) {
            Some(fb) => {
                side = fb.side;
                (fb.content, false)
            }
            None => {
                return Ok(build_general_finding(raw, clean_path, false, references));
            }
        },
    };

    let lines = split_lines(&content);
    let anchor_verified = from_primary && lines_in_range(&lines, raw.start_line, raw.end_line);
    if raw.start_line <= 0 {
        return Ok(build_general_finding(
            raw,
            clean_path,
            anchor_verified,
            references,
        ));
    }
    let max_i32 = i32::try_from(lines.len()).unwrap_or(i32::MAX);
    let start_line = raw.start_line.min(max_i32);
    let end_line = raw.end_line.max(start_line).min(max_i32);
    let code_snippet = extract_line_snippet(&lines, start_line, end_line);
    if code_snippet.is_empty() {
        side = ReviewFindingSide::General;
    }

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

struct SnapshotFallback {
    side: ReviewFindingSide,
    content: String,
}

fn read_fallback_side(
    snapshot_dir: &Path,
    clean_path: &str,
    primary_side: ReviewFindingSide,
) -> Option<SnapshotFallback> {
    let fallback_side = match primary_side {
        ReviewFindingSide::After => ReviewFindingSide::Before,
        ReviewFindingSide::Before => ReviewFindingSide::After,
        ReviewFindingSide::General => return None,
    };
    let text = read_snapshot_side(snapshot_dir, clean_path, fallback_side)?;
    if text.is_empty() {
        return None;
    }
    Some(SnapshotFallback {
        side: fallback_side,
        content: text,
    })
}

fn read_snapshot_side(
    snapshot_dir: &Path,
    clean_path: &str,
    side: ReviewFindingSide,
) -> Option<String> {
    let subdir = match side {
        ReviewFindingSide::After => "repo",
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

fn lines_in_range(lines: &[&str], start_line: i32, end_line: i32) -> bool {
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

fn extract_line_snippet(lines: &[&str], start_line: i32, end_line: i32) -> String {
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
        fs::create_dir_all(tmp.path().join("repo/src")).unwrap();
        fs::create_dir_all(tmp.path().join("before/src")).unwrap();
        fs::write(tmp.path().join("repo/src/lib.rs"), "fn a() {}\nfn b() {}\n").unwrap();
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
