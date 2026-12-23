use super::model::{
    DiffBuildParts, DiffDocument, DiffFileStatus, DiffLine, DiffLineKind, DiffSegment,
    apply_inline_word_diffs, normalize_language,
};

struct ParsedRange {
    start: usize,
    count: usize,
}

struct ParsedHunkHeader {
    old: ParsedRange,
    new: ParsedRange,
}

fn parse_range(token: &str, prefix: char) -> Option<ParsedRange> {
    let rest = token.strip_prefix(prefix)?;
    match rest.split_once(',') {
        Some((start_str, count_str)) => Some(ParsedRange {
            start: start_str.parse::<usize>().ok()?,
            count: count_str.parse::<usize>().ok()?,
        }),
        None => Some(ParsedRange {
            start: rest.parse::<usize>().ok()?,
            count: 1,
        }),
    }
}

fn parse_hunk_header(line: &str) -> Option<ParsedHunkHeader> {
    let inner = line.strip_prefix("@@ ")?;
    let end_idx = inner.find(" @@")?;
    let ranges = inner[..end_idx].trim();
    let mut parts = ranges.split_whitespace();
    let old = parse_range(parts.next()?, '-')?;
    let new = parse_range(parts.next()?, '+')?;
    Some(ParsedHunkHeader { old, new })
}

/// Parses a standard unified diff string into a structured `DiffDocument`.
pub fn parse_unified_diff(
    path: &str,
    old_path: &str,
    change_type_status: DiffFileStatus,
    explicit_language: &str,
    patch: &str,
) -> Option<DiffDocument> {
    if patch.trim().is_empty() {
        return None;
    }

    let mut parsed_old_path =
        (!old_path.is_empty() && old_path != path).then(|| old_path.to_string());
    let mut status = change_type_status;
    let mut saw_status_header = false;
    let mut saw_file_boundary = false;
    let mut segments: Vec<DiffSegment> = Vec::new();
    let mut current_header: Option<String> = None;
    let mut current_lines: Vec<DiffLine> = Vec::new();
    let mut old_cursor = 0usize;
    let mut new_cursor = 0usize;
    let mut old_remaining = 0usize;
    let mut new_remaining = 0usize;
    let mut in_hunk = false;
    let mut additions = 0usize;
    let mut deletions = 0usize;

    for line in patch.lines() {
        if let Some(hdr) = parse_hunk_header(line) {
            if in_hunk {
                apply_inline_word_diffs(&mut current_lines);
                segments.push(DiffSegment {
                    header: current_header.take(),
                    lines: std::mem::take(&mut current_lines),
                });
            }
            in_hunk = true;
            old_cursor = hdr.old.start;
            new_cursor = hdr.new.start;
            old_remaining = hdr.old.count;
            new_remaining = hdr.new.count;
            current_header = Some(line.to_string());
            if old_remaining == 0 && new_remaining == 0 {
                segments.push(DiffSegment {
                    header: current_header.take(),
                    lines: std::mem::take(&mut current_lines),
                });
                in_hunk = false;
            }
            continue;
        }

        if !in_hunk {
            if line.starts_with("diff --git ") {
                if saw_file_boundary || saw_status_header || !segments.is_empty() {
                    break;
                }
                saw_file_boundary = true;
                continue;
            }
            if !segments.is_empty() && (line.starts_with("--- ") || line.starts_with("+++ ")) {
                break;
            }
            if let Some(from) = line.strip_prefix("rename from ") {
                parsed_old_path = Some(from.trim().to_string());
                status = DiffFileStatus::Renamed;
                saw_status_header = true;
            } else if line.starts_with("new file mode ") || line == "--- /dev/null" {
                status = DiffFileStatus::Added;
                saw_status_header = true;
            } else if line.starts_with("deleted file mode ") || line == "+++ /dev/null" {
                status = DiffFileStatus::Deleted;
                saw_status_header = true;
            }
            continue;
        }

        if line.starts_with('\\') {
            continue;
        }

        if let Some(content) = line.strip_prefix('+')
            && new_remaining > 0
        {
            additions += 1;
            let line_no = new_cursor.max(1);
            new_cursor = line_no + 1;
            new_remaining -= 1;
            current_lines.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(line_no),
                text: content.to_string(),
                emphasis_ranges: Vec::new(),
            });
        } else if let Some(content) = line.strip_prefix('-')
            && old_remaining > 0
        {
            deletions += 1;
            let line_no = old_cursor.max(1);
            old_cursor = line_no + 1;
            old_remaining -= 1;
            current_lines.push(DiffLine {
                kind: DiffLineKind::Deleted,
                old_line: Some(line_no),
                new_line: None,
                text: content.to_string(),
                emphasis_ranges: Vec::new(),
            });
        } else if let Some(content) = line.strip_prefix(' ')
            && old_remaining > 0
            && new_remaining > 0
        {
            let old_no = old_cursor.max(1);
            let new_no = new_cursor.max(1);
            old_cursor = old_no + 1;
            new_cursor = new_no + 1;
            old_remaining -= 1;
            new_remaining -= 1;
            current_lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(old_no),
                new_line: Some(new_no),
                text: content.to_string(),
                emphasis_ranges: Vec::new(),
            });
        } else if line.is_empty() && old_remaining > 0 && new_remaining > 0 {
            let old_no = old_cursor.max(1);
            let new_no = new_cursor.max(1);
            old_cursor = old_no + 1;
            new_cursor = new_no + 1;
            old_remaining -= 1;
            new_remaining -= 1;
            current_lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(old_no),
                new_line: Some(new_no),
                text: String::new(),
                emphasis_ranges: Vec::new(),
            });
        } else {
            apply_inline_word_diffs(&mut current_lines);
            segments.push(DiffSegment {
                header: current_header.take(),
                lines: std::mem::take(&mut current_lines),
            });
            in_hunk = false;
            if line.starts_with("diff --git ") || line.starts_with("--- ") {
                break;
            }
            continue;
        }

        if old_remaining == 0 && new_remaining == 0 {
            apply_inline_word_diffs(&mut current_lines);
            segments.push(DiffSegment {
                header: current_header.take(),
                lines: std::mem::take(&mut current_lines),
            });
            in_hunk = false;
        }
    }

    if in_hunk {
        apply_inline_word_diffs(&mut current_lines);
        segments.push(DiffSegment {
            header: current_header.take(),
            lines: current_lines,
        });
    }

    if segments.is_empty() && !saw_status_header {
        return None;
    }

    let language = normalize_language(explicit_language, path);
    Some(DiffDocument::finish(DiffBuildParts {
        path: path.to_string(),
        old_path: parsed_old_path,
        status,
        language,
        segments,
        additions,
        deletions,
        foldable: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_unified_diff_handles_eof_blank_multifile_no_newline_and_zero_hunk() {
        let trailing_blank =
            "--- a/a.rs\n+++ b/a.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n\\ No newline at end of file\n\n";
        let doc = parse_unified_diff("a.rs", "", DiffFileStatus::Modified, "rust", trailing_blank)
            .expect("parse trailing blank");
        assert_eq!(doc.segments.len(), 1);
        assert_eq!(doc.segments[0].lines.len(), 2);

        let multi_plain = "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-x\n+y\n";
        let doc_multi =
            parse_unified_diff("a.rs", "", DiffFileStatus::Modified, "rust", multi_plain)
                .expect("parse multi plain");
        assert_eq!(doc_multi.segments.len(), 1);
        assert_eq!(doc_multi.additions, 1);
        assert_eq!(doc_multi.deletions, 1);

        let zero_hunk = "--- a/empty.rs\n+++ b/empty.rs\n@@ -0,0 +0,0 @@\n";
        let doc_zero =
            parse_unified_diff("empty.rs", "", DiffFileStatus::Modified, "rust", zero_hunk)
                .expect("parse zero hunk");
        assert_eq!(doc_zero.segments.len(), 1);
        assert!(doc_zero.segments[0].lines.is_empty());

        let rename = "diff --git a/old.rs b/new.rs\nrename from old.rs\nrename to new.rs\ndiff --git a/other.rs b/other.rs\n@@ -1 +1 @@\n-x\n+y\n";
        let doc_ren =
            parse_unified_diff("new.rs", "old.rs", DiffFileStatus::Renamed, "rust", rename)
                .expect("parse empty rename");
        assert_eq!(doc_ren.status, DiffFileStatus::Renamed);
        assert!(doc_ren.segments.is_empty());
    }
}
