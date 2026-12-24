//! Finding anchor verification and line-snippet normalization.

use krakozhia_api::types::{RawFindingInput, ReviewFile, ReviewFindingSide};

use super::{count_lines, extract_line_snippet, normalize_review_path, split_lines};

/// Normalized anchor coordinates, snippet, and raw verification verdict for one finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedFinding {
    /// Normalized repository-relative file path.
    pub file_path: String,
    /// Resolved diff side anchor.
    pub side: ReviewFindingSide,
    /// Clamped 1-based start line (`0` for general findings).
    pub start_line: i32,
    /// Clamped 1-based end line (`0` for general findings).
    pub end_line: i32,
    /// Bounded excerpt from the anchored file content.
    pub code_snippet: String,
    /// Result of deterministic anchor verification before line clamping or side fallback.
    pub anchor_verified: bool,
}

/// Verifies a finding anchor against the stored review files for one revision.
pub fn verify_finding_anchor(
    file_path: &str,
    side: ReviewFindingSide,
    start_line: i32,
    end_line: i32,
    code_snippet: &str,
    files: &[ReviewFile],
) -> bool {
    let trimmed = file_path.trim();
    if trimmed.is_empty() {
        return side == ReviewFindingSide::General;
    }
    let Ok(clean_path) = normalize_review_path(trimmed) else {
        return false;
    };
    let Some(file) = find_file_by_path(files, &clean_path) else {
        return false;
    };
    if !file.omitted_reason.is_empty() {
        return false;
    }
    if side == ReviewFindingSide::General {
        return true;
    }

    let content = match side {
        ReviewFindingSide::Before => file.before_content.as_str(),
        ReviewFindingSide::After => file.after_content.as_str(),
        ReviewFindingSide::General => unreachable!("returned above"),
    };
    let lines = split_lines(content);
    if lines.is_empty() {
        return false;
    }

    let effective_end = if end_line == 0 { start_line } else { end_line };
    if start_line < 1 || effective_end < start_line || (effective_end as usize) > lines.len() {
        return false;
    }

    let snippet = normalize_ws(code_snippet);
    if snippet.is_empty() {
        return true;
    }

    // Matches Go verifyFindingAnchor: start_line - 3 (0-indexed) through end_line + 2 (exclusive).
    let win_start = (start_line as usize).saturating_sub(3);
    let win_end = (effective_end as usize).saturating_add(2).min(lines.len());
    let window = normalize_ws(&lines[win_start..win_end].join("\n"));
    window.contains(&snippet)
}

/// Verifies the raw finding anchor and computes normalized coordinates and excerpt snippet.
pub fn anchor_and_normalize_finding(
    raw: &RawFindingInput,
    files: &[ReviewFile],
) -> NormalizedFinding {
    let anchor_verified = verify_finding_anchor(
        &raw.file_path,
        raw.side,
        raw.start_line,
        raw.end_line,
        "",
        files,
    );

    let trimmed = raw.file_path.trim();
    if raw.side == ReviewFindingSide::General || trimmed.is_empty() {
        return NormalizedFinding {
            file_path: String::new(),
            side: ReviewFindingSide::General,
            start_line: 0,
            end_line: 0,
            code_snippet: String::new(),
            anchor_verified,
        };
    }

    let Ok(clean_path) = normalize_review_path(trimmed) else {
        return NormalizedFinding {
            file_path: String::new(),
            side: ReviewFindingSide::General,
            start_line: 0,
            end_line: 0,
            code_snippet: String::new(),
            anchor_verified,
        };
    };

    let Some(file) = find_file_by_path(files, &clean_path) else {
        return NormalizedFinding {
            file_path: clean_path,
            side: ReviewFindingSide::General,
            start_line: 0,
            end_line: 0,
            code_snippet: String::new(),
            anchor_verified,
        };
    };
    if !file.omitted_reason.is_empty() {
        return NormalizedFinding {
            file_path: clean_path,
            side: ReviewFindingSide::General,
            start_line: 0,
            end_line: 0,
            code_snippet: String::new(),
            anchor_verified,
        };
    }

    let mut side = raw.side;
    let mut content = side_content(file, side);
    let mut max_lines = count_lines(content);
    if max_lines == 0 {
        let fallback_side = match side {
            ReviewFindingSide::After => ReviewFindingSide::Before,
            ReviewFindingSide::Before => ReviewFindingSide::After,
            ReviewFindingSide::General => ReviewFindingSide::General,
        };
        let fallback_content = side_content(file, fallback_side);
        let fallback_len = count_lines(fallback_content);
        if fallback_len == 0 {
            return NormalizedFinding {
                file_path: clean_path,
                side: ReviewFindingSide::General,
                start_line: 0,
                end_line: 0,
                code_snippet: String::new(),
                anchor_verified,
            };
        }
        side = fallback_side;
        content = fallback_content;
        max_lines = fallback_len;
    }

    if raw.start_line <= 0 {
        return NormalizedFinding {
            file_path: clean_path,
            side: ReviewFindingSide::General,
            start_line: 0,
            end_line: 0,
            code_snippet: String::new(),
            anchor_verified,
        };
    }

    let max_i32 = i32::try_from(max_lines).unwrap_or(i32::MAX);
    let start_line = raw.start_line.min(max_i32);
    let end_line = raw.end_line.max(start_line).min(max_i32);
    let code_snippet = extract_line_snippet(content, start_line, end_line);

    NormalizedFinding {
        file_path: clean_path,
        side,
        start_line,
        end_line,
        code_snippet,
        anchor_verified,
    }
}

fn find_file_by_path<'a>(files: &'a [ReviewFile], clean_path: &str) -> Option<&'a ReviewFile> {
    files.iter().find(|file| {
        file.path == clean_path
            || normalize_review_path(&file.path).is_ok_and(|normalized| normalized == clean_path)
    })
}

fn side_content(file: &ReviewFile, side: ReviewFindingSide) -> &str {
    match side {
        ReviewFindingSide::Before => file.before_content.as_str(),
        ReviewFindingSide::After => file.after_content.as_str(),
        ReviewFindingSide::General => "",
    }
}

fn normalize_ws(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
