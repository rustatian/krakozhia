use gpui::SharedString;
use gpui_component::diff::DiffFile;
use similar::TextDiff;

use crate::api::{CompareFileResult, ReviewFile};
use crate::pb;

struct PatchSource<'a> {
    path: &'a str,
    old_path: &'a str,
    change_type: pb::FileChangeType,
    language: &'a str,
    before_content: &'a str,
    after_content: &'a str,
    unified_diff: &'a str,
    omitted_reason: &'a str,
    force_unchanged: bool,
}

struct DiffHeaders {
    old: String,
    new: String,
}

/// Built diff entry and precomputed hunk count produced in a single pass over file text.
pub struct BuiltDiff {
    pub file: Option<DiffFile>,
    pub hunk_count: usize,
}

fn previous_path<'a>(src: &'a PatchSource<'a>) -> &'a str {
    if src.old_path.is_empty() {
        src.path
    } else {
        src.old_path
    }
}

fn is_renamed_file(src: &PatchSource<'_>) -> bool {
    src.change_type == pb::FileChangeType::Renamed
        || (!src.old_path.is_empty() && src.old_path != src.path)
}

fn diff_headers(src: &PatchSource<'_>) -> DiffHeaders {
    let prev = previous_path(src);
    match src.change_type {
        pb::FileChangeType::Added => DiffHeaders {
            old: "/dev/null".to_string(),
            new: format!("b/{}", src.path),
        },
        pb::FileChangeType::Deleted => DiffHeaders {
            old: format!("a/{prev}"),
            new: "/dev/null".to_string(),
        },
        _ => DiffHeaders {
            old: format!("a/{prev}"),
            new: format!("b/{}", src.path),
        },
    }
}

fn unchanged_context_hunk(content: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    let raw_lines: Vec<&str> = content.split_inclusive('\n').collect();
    let count = raw_lines.len();
    let mut out = format!("@@ -1,{count} +1,{count} @@\n");
    for line in raw_lines {
        let stripped = line.strip_suffix('\n').unwrap_or(line);
        out.push(' ');
        out.push_str(stripped);
        out.push('\n');
    }
    if !content.ends_with('\n') {
        out.push_str("\\ No newline at end of file\n");
    }
    out
}

fn synthesize_status_only_patch(src: &PatchSource<'_>) -> Option<String> {
    let prev = previous_path(src);
    if is_renamed_file(src) {
        let mut patch = format!(
            "diff --git a/{prev} b/{p}\nrename from {prev}\nrename to {p}\n--- a/{prev}\n+++ b/{p}\n",
            p = src.path
        );
        patch.push_str(&unchanged_context_hunk(src.after_content));
        return Some(patch);
    }
    match src.change_type {
        pb::FileChangeType::Added => Some(format!(
            "diff --git a/{p} b/{p}\nnew file mode 100644\n--- /dev/null\n+++ b/{p}\n",
            p = src.path
        )),
        pb::FileChangeType::Deleted => Some(format!(
            "diff --git a/{prev} b/{prev}\ndeleted file mode 100644\n--- a/{prev}\n+++ /dev/null\n"
        )),
        _ => None,
    }
}

fn apply_language(mut files: Vec<DiffFile>, language: &str) -> Option<DiffFile> {
    let file = files.pop()?;
    if language.is_empty() {
        Some(file)
    } else {
        Some(file.with_language(SharedString::from(language.to_string())))
    }
}

fn build_diff_from_parts(src: PatchSource<'_>) -> BuiltDiff {
    if !src.omitted_reason.is_empty() {
        return BuiltDiff {
            file: None,
            hunk_count: 0,
        };
    }

    if src.change_type == pb::FileChangeType::Context {
        let content = if !src.after_content.is_empty() {
            src.after_content
        } else {
            src.before_content
        };
        let mut file = DiffFile::unchanged(src.path.to_string(), content);
        if !src.language.is_empty() {
            file = file.with_language(src.language.to_string());
        }
        return BuiltDiff {
            file: Some(file),
            hunk_count: 0,
        };
    }

    let equal_contents = src.before_content == src.after_content;
    if src.force_unchanged
        || (equal_contents && (!src.after_content.is_empty() || src.unified_diff.is_empty()))
    {
        if !src.force_unchanged
            && let Some(patch) = synthesize_status_only_patch(&src)
            && let Ok(parsed) = DiffFile::parse(&patch)
            && let Some(file) = apply_language(parsed, src.language)
        {
            return BuiltDiff {
                file: Some(file),
                hunk_count: 0,
            };
        }
        let mut file = DiffFile::unchanged(src.path.to_string(), src.after_content);
        if !src.language.is_empty() {
            file = file.with_language(src.language.to_string());
        }
        return BuiltDiff {
            file: Some(file),
            hunk_count: 0,
        };
    }

    if !src.before_content.is_empty() || !src.after_content.is_empty() {
        let headers = diff_headers(&src);
        let max_lines = src
            .before_content
            .lines()
            .count()
            .max(src.after_content.lines().count())
            .max(1);
        let text_diff = TextDiff::from_lines(src.before_content, src.after_content);
        let hunk_count = text_diff.grouped_ops(3).len();
        let body = text_diff
            .unified_diff()
            .context_radius(max_lines)
            .header(&headers.old, &headers.new)
            .to_string();
        if !body.trim().is_empty() {
            let patch = if is_renamed_file(&src) {
                let prev = previous_path(&src);
                format!(
                    "diff --git a/{prev} b/{p}\nrename from {prev}\nrename to {p}\n{body}",
                    p = src.path
                )
            } else {
                body
            };
            if let Ok(parsed) = DiffFile::parse(&patch)
                && let Some(file) = apply_language(parsed, src.language)
            {
                return BuiltDiff {
                    file: Some(file),
                    hunk_count,
                };
            }
        }
    }

    if !src.unified_diff.is_empty()
        && let Ok(parsed) = DiffFile::parse(src.unified_diff)
        && let Some(file) = apply_language(parsed, src.language)
    {
        let hunk_count = src
            .unified_diff
            .lines()
            .filter(|line| line.starts_with("@@ "))
            .count();
        return BuiltDiff {
            file: Some(file),
            hunk_count,
        };
    }

    BuiltDiff {
        file: None,
        hunk_count: 0,
    }
}

/// Converts a loaded `ReviewFile` snapshot into a full-context `DiffFile` and hunk count.
pub fn build_diff_from_review(file: &ReviewFile) -> BuiltDiff {
    build_diff_from_parts(PatchSource {
        path: &file.path,
        old_path: &file.old_path,
        change_type: file.change_type,
        language: &file.language,
        before_content: &file.before_content,
        after_content: &file.after_content,
        unified_diff: &file.unified_diff,
        omitted_reason: &file.omitted_reason,
        force_unchanged: false,
    })
}

/// Converts an inter-revision `CompareFileResult` into a full-context `DiffFile` and hunk count.
pub fn build_diff_from_compare(cmp: &CompareFileResult) -> BuiltDiff {
    build_diff_from_parts(PatchSource {
        path: &cmp.path,
        old_path: &cmp.old_path,
        change_type: cmp.change_type,
        language: &cmp.language,
        before_content: &cmp.before_content,
        after_content: &cmp.after_content,
        unified_diff: "",
        omitted_reason: &cmp.omitted_reason,
        force_unchanged: cmp.unchanged,
    })
}

#[cfg(test)]
mod tests {
    use gpui_component::diff::DiffFileStatus;

    use super::*;

    #[test]
    fn build_diff_file_table() {
        struct DiffCase {
            name: &'static str,
            file: ReviewFile,
            expected_status: Option<DiffFileStatus>,
            expected_hunk_count: usize,
            expected_additions: usize,
            expected_deletions: usize,
            min_source_lines: usize,
            expected_language: Option<&'static str>,
        }

        let cases = [
            DiffCase {
                name: "omitted file returns None",
                file: ReviewFile {
                    path: "large.bin".to_string(),
                    omitted_reason: "binary file".to_string(),
                    before_content: "a\n".to_string(),
                    after_content: "b\n".to_string(),
                    ..Default::default()
                },
                expected_status: None,
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 0,
                expected_language: None,
            },
            DiffCase {
                name: "multi-hunk modified file avoids overflow and keeps full context",
                file: ReviewFile {
                    path: "src/lib.rs".to_string(),
                    change_type: pb::FileChangeType::Modified,
                    language: "rust".to_string(),
                    before_content: "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nl11\nl12\n"
                        .to_string(),
                    after_content: "l1\nL2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\nL11\nl12\n"
                        .to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Modified),
                expected_hunk_count: 2,
                expected_additions: 2,
                expected_deletions: 2,
                min_source_lines: 14,
                expected_language: Some("rust"),
            },
            DiffCase {
                name: "single-line modified file without trailing newline",
                file: ReviewFile {
                    path: "no_nl.txt".to_string(),
                    change_type: pb::FileChangeType::Modified,
                    before_content: "old".to_string(),
                    after_content: "new".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Modified),
                expected_hunk_count: 1,
                expected_additions: 1,
                expected_deletions: 1,
                min_source_lines: 2,
                expected_language: None,
            },
            DiffCase {
                name: "pure added file",
                file: ReviewFile {
                    path: "new.go".to_string(),
                    change_type: pb::FileChangeType::Added,
                    after_content: "package main\n".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Added),
                expected_hunk_count: 1,
                expected_additions: 1,
                expected_deletions: 0,
                min_source_lines: 1,
                expected_language: None,
            },
            DiffCase {
                name: "pure deleted file",
                file: ReviewFile {
                    path: "old.go".to_string(),
                    change_type: pb::FileChangeType::Deleted,
                    before_content: "package old\n".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Deleted),
                expected_hunk_count: 1,
                expected_additions: 0,
                expected_deletions: 1,
                min_source_lines: 1,
                expected_language: None,
            },
            DiffCase {
                name: "empty added file preserves Added status",
                file: ReviewFile {
                    path: ".gitkeep".to_string(),
                    change_type: pb::FileChangeType::Added,
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Added),
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 0,
                expected_language: None,
            },
            DiffCase {
                name: "empty deleted file preserves Deleted status",
                file: ReviewFile {
                    path: ".obsolete".to_string(),
                    change_type: pb::FileChangeType::Deleted,
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Deleted),
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 0,
                expected_language: None,
            },
            DiffCase {
                name: "unchanged renamed file preserves Renamed status and full lines",
                file: ReviewFile {
                    path: "new_name.rs".to_string(),
                    old_path: "old_name.rs".to_string(),
                    change_type: pb::FileChangeType::Renamed,
                    language: "rust".to_string(),
                    before_content: "pub fn a() {}\npub fn b() {}\n".to_string(),
                    after_content: "pub fn a() {}\npub fn b() {}\n".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Renamed),
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 2,
                expected_language: Some("rust"),
            },
            DiffCase {
                name: "unified_diff fallback when full contents are absent",
                file: ReviewFile {
                    path: "patch.rs".to_string(),
                    change_type: pb::FileChangeType::Modified,
                    language: "rust".to_string(),
                    unified_diff: "--- a/patch.rs\n+++ b/patch.rs\n@@ -1,1 +1,1 @@\n-a\n+b\n"
                        .to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Modified),
                expected_hunk_count: 1,
                expected_additions: 1,
                expected_deletions: 1,
                min_source_lines: 2,
                expected_language: Some("rust"),
            },
            DiffCase {
                name: "context file renders unchanged even when before_content is empty",
                file: ReviewFile {
                    path: "src/ctx.rs".to_string(),
                    change_type: pb::FileChangeType::Context,
                    language: "rust".to_string(),
                    before_content: String::new(),
                    after_content: "pub fn shared() {}\n".to_string(),
                    ..Default::default()
                },
                expected_status: Some(DiffFileStatus::Unchanged),
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 1,
                expected_language: Some("rust"),
            },
            DiffCase {
                name: "invalid fallback patch returns None",
                file: ReviewFile {
                    path: "broken.rs".to_string(),
                    change_type: pb::FileChangeType::Modified,
                    unified_diff: "not a valid diff".to_string(),
                    ..Default::default()
                },
                expected_status: None,
                expected_hunk_count: 0,
                expected_additions: 0,
                expected_deletions: 0,
                min_source_lines: 0,
                expected_language: None,
            },
        ];

        for case in cases {
            let built = build_diff_from_review(&case.file);
            assert_eq!(
                built.hunk_count, case.expected_hunk_count,
                "case '{}' hunk_count",
                case.name
            );
            match case.expected_status {
                None => assert!(built.file.is_none(), "case '{}' expected None", case.name),
                Some(status) => {
                    let df = built
                        .file
                        .unwrap_or_else(|| panic!("case '{}' expected DiffFile", case.name));
                    assert_eq!(df.status(), status, "case '{}' status", case.name);
                    assert_eq!(
                        df.additions(),
                        case.expected_additions,
                        "case '{}' additions",
                        case.name
                    );
                    assert_eq!(
                        df.deletions(),
                        case.expected_deletions,
                        "case '{}' deletions",
                        case.name
                    );
                    assert!(
                        df.source_lines().count() >= case.min_source_lines,
                        "case '{}' source line count",
                        case.name
                    );
                    if let Some(lang) = case.expected_language {
                        assert_eq!(df.language(), lang, "case '{}' language", case.name);
                    }
                }
            }
        }

        let cmp_unchanged = CompareFileResult {
            path: "same.rs".to_string(),
            language: "rust".to_string(),
            after_content: "fn ok() {}\n".to_string(),
            before_content: "fn ok() {}\n".to_string(),
            unchanged: true,
            ..Default::default()
        };
        let cmp_built = build_diff_from_compare(&cmp_unchanged);
        assert_eq!(cmp_built.hunk_count, 0);
        let cmp_df = cmp_built.file.expect("compare unchanged");
        assert_eq!(cmp_df.status(), DiffFileStatus::Unchanged);
        assert_eq!(cmp_df.source_lines().count(), 1);
    }
}
