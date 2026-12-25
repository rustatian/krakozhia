//! Unified diff hunk parsing helpers shared across server, CLI, and MCP.

use serde::{Deserialize, Serialize};

use crate::finding::ReviewFindingSide;

/// Contiguous changed line span parsed from a unified diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    /// Repository-relative file path.
    pub file: String,
    /// Diff side anchor.
    pub side: ReviewFindingSide,
    /// Old hunk start line.
    pub old_start: i32,
    /// Old hunk line count.
    pub old_lines: i32,
    /// New hunk start line.
    pub new_start: i32,
    /// New hunk line count.
    pub new_lines: i32,
    /// First changed line on `side`.
    pub start_line: i32,
    /// Last changed line on `side`.
    pub end_line: i32,
}

struct ParsedHunkHeader {
    old_start: i32,
    old_lines: i32,
    new_start: i32,
    new_lines: i32,
}

struct HunkRange {
    start: i32,
    lines: i32,
}

/// Extracts changed line spans from a unified diff string for `file_path`.
pub fn parse_unified_diff_hunks(file_path: &str, unified_diff: &str) -> Vec<DiffHunk> {
    if unified_diff.trim().is_empty() {
        return Vec::new();
    }
    let normalized = unified_diff.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut hunks = Vec::new();
    let mut idx = 0;

    while idx < lines.len() {
        let Some(header) = parse_hunk_header(lines[idx]) else {
            idx += 1;
            continue;
        };
        idx += 1;

        let mut old_line = header.old_start;
        let mut new_line = header.new_start;
        let mut old_rem = header.old_lines;
        let mut new_rem = header.new_lines;
        let mut first_added = 0;
        let mut last_added = 0;
        let mut first_deleted = 0;
        let mut last_deleted = 0;

        while idx < lines.len() && (old_rem > 0 || new_rem > 0) {
            let line = lines[idx];
            if parse_hunk_header(line).is_some() {
                break;
            }
            if line.starts_with('+') {
                if first_added == 0 {
                    first_added = new_line;
                }
                last_added = new_line;
                new_line += 1;
                new_rem -= 1;
            } else if line.starts_with('-') {
                if first_deleted == 0 {
                    first_deleted = old_line;
                }
                last_deleted = old_line;
                old_line += 1;
                old_rem -= 1;
            } else if line.starts_with('\\') {
                // No-newline markers do not consume hunk counts.
            } else if line.starts_with(' ') || line.is_empty() {
                old_line += 1;
                new_line += 1;
                old_rem -= 1;
                new_rem -= 1;
            } else {
                break;
            }
            idx += 1;
        }

        if idx < lines.len() && lines[idx].starts_with('\\') {
            idx += 1;
        }

        if first_added > 0 {
            hunks.push(DiffHunk {
                file: file_path.to_string(),
                side: ReviewFindingSide::After,
                old_start: header.old_start,
                old_lines: header.old_lines,
                new_start: header.new_start,
                new_lines: header.new_lines,
                start_line: first_added,
                end_line: last_added,
            });
        } else if first_deleted > 0 {
            hunks.push(DiffHunk {
                file: file_path.to_string(),
                side: ReviewFindingSide::Before,
                old_start: header.old_start,
                old_lines: header.old_lines,
                new_start: header.new_start,
                new_lines: header.new_lines,
                start_line: first_deleted,
                end_line: last_deleted,
            });
        }
    }

    hunks
}

fn parse_hunk_header(line: &str) -> Option<ParsedHunkHeader> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let old = parse_hunk_range(old_part)?;
    let new = parse_hunk_range(new_part)?;
    Some(ParsedHunkHeader {
        old_start: old.start,
        old_lines: old.lines,
        new_start: new.start,
        new_lines: new.lines,
    })
}

fn parse_hunk_range(raw: &str) -> Option<HunkRange> {
    match raw.split_once(',') {
        Some((start_s, count_s)) => Some(HunkRange {
            start: start_s.parse().ok()?,
            lines: count_s.parse().ok()?,
        }),
        None => Some(HunkRange {
            start: raw.parse().ok()?,
            lines: 1,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_unified_diff_hunks_handles_added_and_deleted_only_hunks() {
        let diff = "\
@@ -1,3 +1,4 @@
 fn a() {
-    old();
+    new1();
+    new2();
 }
@@ -10,2 +11,1 @@
-gone();
 keep();
";
        let hunks = parse_unified_diff_hunks("src/lib.rs", diff);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].side, ReviewFindingSide::After);
        assert_eq!((hunks[0].start_line, hunks[0].end_line), (2, 3));
        assert_eq!(hunks[1].side, ReviewFindingSide::Before);
        assert_eq!((hunks[1].start_line, hunks[1].end_line), (10, 10));
    }
}
