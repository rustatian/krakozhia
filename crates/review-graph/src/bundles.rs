//! Deterministic file bundling for Review Graph planning and reviewer workspaces.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use krakozhia_protocol::audit::AuditPlanBundle;
use krakozhia_protocol::review::{FileChangeType, ReviewFile};
use krakozhia_protocol::skill::is_review_lockfile;

/// Maximum number of changed files placed into one review bundle.
pub const MAX_FILES_PER_BUNDLE: usize = 10;

/// Logical group of changed files sharing one deterministic bundle identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewFileBundle {
    /// 1-based bundle index.
    pub index: usize,
    /// Human-readable group name and optional chunk label.
    pub name: String,
    /// Sorted files assigned to this bundle.
    pub files: Vec<ReviewFile>,
    /// Sum of added lines across `files`.
    pub added_lines: i32,
    /// Sum of deleted lines across `files`.
    pub deleted_lines: i32,
}

impl ReviewFileBundle {
    /// Converts this bundle into the shared compact summary type.
    pub fn to_summary(&self) -> AuditPlanBundle {
        AuditPlanBundle {
            id: bundle_id(self.index),
            name: self.name.clone(),
            files: self.files.iter().map(|f| f.path.clone()).collect(),
            added_lines: self.added_lines,
            deleted_lines: self.deleted_lines,
        }
    }
}

/// File excluded from bundling together with its skip reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedReviewFile {
    /// Normalized repository-relative path.
    pub path: String,
    /// Exclusion reason (`context`, `lockfile`, or `omitted_reason`).
    pub reason: String,
}

/// Result of partitioning review files into deterministic bundles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewBundles {
    /// Ordered review bundles.
    pub bundles: Vec<ReviewFileBundle>,
    /// Sorted excluded files.
    pub skipped: Vec<SkippedReviewFile>,
}

/// Returns the short canonical bundle identifier (for example `B1`).
pub fn bundle_id(index: usize) -> String {
    format!("B{index}")
}

/// Normalizes a POSIX-style path by replacing backslashes and collapsing `.` and `..`.
pub fn clean_posix_path(raw: &str) -> String {
    let normalized = raw.trim().replace('\\', "/");
    if normalized.is_empty() {
        return ".".to_string();
    }
    let rooted = normalized.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(&last) = stack.last()
                && last != ".."
            {
                stack.pop();
                continue;
            }
            if !rooted {
                stack.push("..");
            }
            continue;
        }
        stack.push(seg);
    }
    if stack.is_empty() {
        return if rooted {
            "/".to_string()
        } else {
            ".".to_string()
        };
    }
    let joined = stack.join("/");
    if rooted { format!("/{joined}") } else { joined }
}

/// Partitions reviewable changed files into deterministic bundles of at most 10 files.
pub fn build_review_file_bundles(files: &[ReviewFile]) -> ReviewBundles {
    let mut grouped: BTreeMap<String, Vec<ReviewFile>> = BTreeMap::new();
    let mut skipped = Vec::new();

    for file in files {
        let clean = clean_posix_path(&file.path);
        let mut normalized = file.clone();
        normalized.path.clone_from(&clean);

        if let Some(reason) = skip_bundle_reason(&normalized) {
            skipped.push(SkippedReviewFile {
                path: clean,
                reason: reason.to_string(),
            });
            continue;
        }
        let key = bundle_group_key(&clean);
        grouped.entry(key).or_default().push(normalized);
    }

    skipped.sort_by(|a, b| a.path.cmp(&b.path));

    let mut bundles = Vec::new();
    for (key, mut group_files) in grouped {
        group_files.sort_by(|a, b| a.path.cmp(&b.path));
        let total_parts = group_files.len().div_ceil(MAX_FILES_PER_BUNDLE);
        for (part, chunk) in group_files.chunks(MAX_FILES_PER_BUNDLE).enumerate() {
            let name = if total_parts > 1 {
                format!("{key} (part {}/{total_parts})", part + 1)
            } else {
                key.clone()
            };
            let added_lines = chunk.iter().map(|f| f.added_lines).sum();
            let deleted_lines = chunk.iter().map(|f| f.deleted_lines).sum();
            bundles.push(ReviewFileBundle {
                index: bundles.len() + 1,
                name,
                files: chunk.to_vec(),
                added_lines,
                deleted_lines,
            });
        }
    }

    ReviewBundles { bundles, skipped }
}

/// Renders deterministic bundles and skipped files as `BUNDLES.md`.
pub fn render_review_bundles_md(
    bundles: &[ReviewFileBundle],
    skipped: &[SkippedReviewFile],
) -> String {
    if bundles.is_empty() && skipped.is_empty() {
        return String::new();
    }
    let total_files: usize = bundles.iter().map(|b| b.files.len()).sum();

    let mut out = String::from("# File Review Bundles\n\n");
    if bundles.is_empty() {
        let _ = writeln!(
            out,
            "All {} file(s) in this review are non-diff, omitted, or lockfiles.",
            skipped.len()
        );
    } else {
        let _ = writeln!(
            out,
            "Review all {total_files} changed file(s) across {} logical bundle(s) (maximum {MAX_FILES_PER_BUNDLE} files per bundle). Do not skip any bundle.",
            bundles.len()
        );
    }

    for bundle in bundles {
        let _ = writeln!(
            out,
            "\n## Bundle {} ({}): {} ({} file(s), +{} -{})",
            bundle.index,
            bundle_id(bundle.index),
            bundle.name,
            bundle.files.len(),
            bundle.added_lines,
            bundle.deleted_lines
        );
        out.push('\n');
        for file in &bundle.files {
            let ct = file.change_type.as_str();
            if !file.old_path.is_empty() && file.old_path != file.path {
                let _ = writeln!(
                    out,
                    "- `{}` ({ct} from `{}`, +{} -{})",
                    file.path, file.old_path, file.added_lines, file.deleted_lines
                );
            } else {
                let _ = writeln!(
                    out,
                    "- `{}` ({ct}, +{} -{})",
                    file.path, file.added_lines, file.deleted_lines
                );
            }
        }
    }

    if !skipped.is_empty() {
        out.push_str("\n## Skipped Files (Non-Diff, Omitted, or Lockfiles)\n\n");
        for entry in skipped {
            let _ = writeln!(out, "- `{}` ({})", entry.path, entry.reason);
        }
    }

    out
}

fn skip_bundle_reason(file: &ReviewFile) -> Option<&str> {
    if file.change_type == FileChangeType::Context {
        return Some("context");
    }
    let omitted = file.omitted_reason.trim();
    if !omitted.is_empty() {
        return Some(omitted);
    }
    if is_review_lockfile(&file.path) {
        return Some("lockfile");
    }
    None
}

fn bundle_group_key(clean_path: &str) -> String {
    let mut parts = clean_path.split('/');
    let first = parts.next().unwrap_or("");
    let Some(second) = parts.next() else {
        return "root".to_string();
    };
    if parts.next().is_some()
        && matches!(
            first,
            "internal"
                | "pkg"
                | "cmd"
                | "crates"
                | "packages"
                | "apps"
                | "services"
                | "libs"
                | "modules"
                | "web"
                | "deploy"
                | "docs"
        )
    {
        format!("{first}/{second}")
    } else {
        first.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, change_type: FileChangeType, added: i32) -> ReviewFile {
        ReviewFile {
            path: path.to_string(),
            change_type,
            added_lines: added,
            ..ReviewFile::default()
        }
    }

    #[test]
    fn bundles_group_split_at_ten_and_skip_lockfiles_and_context() {
        let mut files = vec![
            file("Cargo.lock", FileChangeType::Modified, 50),
            file("crates/server/old.rs", FileChangeType::Context, 0),
        ];
        for i in 0..12 {
            files.push(file(
                &format!("crates/server/src/f{i:02}.rs"),
                FileChangeType::Modified,
                1,
            ));
        }
        let result = build_review_file_bundles(&files);
        assert_eq!(result.skipped.len(), 2);
        assert_eq!(result.bundles.len(), 2);
        assert_eq!(result.bundles[0].name, "crates/server (part 1/2)");
        assert_eq!(result.bundles[0].files.len(), MAX_FILES_PER_BUNDLE);
        assert_eq!(result.bundles[1].files.len(), 2);
        let md = render_review_bundles_md(&result.bundles, &result.skipped);
        assert!(md.contains("Bundle 1 (B1)"));
        assert!(md.contains("Cargo.lock"));
    }
}
