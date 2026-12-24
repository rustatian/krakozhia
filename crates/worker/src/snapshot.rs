//! Snapshot materialization, path validation, deterministic bundling, and KB context files.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use krakozhia_api::skills::is_review_lockfile;
use krakozhia_api::types::{
    AuditPlanBundle, FileChangeType, Review, ReviewAuditDetailResponse, ReviewDetail, ReviewFile,
    ReviewFinding, ReviewFindingTriageStatus, ReviewRevision,
};
use serde::Serialize;
use thiserror::Error;
use uuid::Uuid;

/// Maximum per-file byte size materialized into worker workspaces (2 MiB).
pub const MAX_MATERIALIZED_FILE_SIZE: usize = 2 << 20;
/// Maximum number of changed files placed into one review bundle.
pub const MAX_FILES_PER_BUNDLE: usize = 10;

/// Error returned during path validation or snapshot materialization.
#[derive(Debug, Error)]
pub enum SnapshotError {
    /// Invalid or escaping relative path.
    #[error("{0}")]
    InvalidPath(String),
    /// Filesystem failure.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// JSON serialization error.
    #[error("{0}")]
    Json(#[from] serde_json::Error),
}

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
            id: format!("B{}", self.index),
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

/// Keeps only ASCII `[A-Za-z0-9-_]` bytes and falls back to `"review"` when empty.
pub(crate) fn sanitize_path_token(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .collect();
    if cleaned.is_empty() {
        "review".to_string()
    } else {
        cleaned
    }
}

/// Validates and normalizes a repository- or skill-relative POSIX path.
pub fn validate_relative_path(raw: &str) -> Result<String, SnapshotError> {
    if raw.contains('\0') {
        return Err(SnapshotError::InvalidPath(
            "relative path must not contain NUL bytes".to_string(),
        ));
    }
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(SnapshotError::InvalidPath(
            "relative path is required".to_string(),
        ));
    }
    if trimmed.starts_with('/') {
        return Err(SnapshotError::InvalidPath(format!(
            "absolute path {raw:?} is not allowed"
        )));
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(SnapshotError::InvalidPath(format!(
            "drive-prefixed path {raw:?} is not allowed"
        )));
    }

    let mut segments = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(SnapshotError::InvalidPath(format!(
                "invalid path segment in {raw:?}"
            )));
        }
        segments.push(seg);
    }
    Ok(segments.join("/"))
}

/// Resolves `rel_path` inside `root` and rejects traversal or symlink escapes.
pub(crate) fn contained_target(root: &Path, rel_path: &str) -> Result<PathBuf, SnapshotError> {
    let clean = validate_relative_path(rel_path)?;
    let abs_root = absolutize(root)?;
    let mut current = abs_root.clone();
    for seg in clean.split('/') {
        current.push(seg);
        if let Ok(meta) = fs::symlink_metadata(&current)
            && meta.file_type().is_symlink()
        {
            return Err(SnapshotError::InvalidPath(format!(
                "path {rel_path:?} traverses a symlink"
            )));
        }
    }
    if !current.starts_with(&abs_root) || current == abs_root {
        return Err(SnapshotError::InvalidPath(format!(
            "path {rel_path:?} escapes workspace root"
        )));
    }
    Ok(current)
}

fn absolutize(path: &Path) -> io::Result<PathBuf> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    Ok(normalized)
}

/// Creates `dir` and missing parents with mode `0700` on Unix.
pub(crate) fn create_dir_all_private(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        set_mode(dir, 0o700)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

#[cfg(unix)]
pub(crate) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
pub(crate) fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// Writes `data` atomically to `target` with `mode`.
pub(crate) fn write_file_atomic(
    target: &Path,
    data: &[u8],
    mode: u32,
    replace_read_only: bool,
) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "target path has no parent dir")
    })?;
    let tmp_path = parent.join(format!(".krakozhia-tmp-{}", Uuid::new_v4().simple()));
    let write_res = (|| -> io::Result<()> {
        let mut file = create_new_private_file(&tmp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        set_mode(&tmp_path, mode)?;
        if let Err(err) = fs::rename(&tmp_path, target) {
            if !replace_read_only {
                return Err(err);
            }
            let _ = set_mode(target, 0o600);
            let _ = fs::remove_file(target);
            fs::rename(&tmp_path, target)?;
        }
        Ok(())
    })();
    if write_res.is_err() {
        let _ = set_mode(&tmp_path, 0o600);
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn create_new_private_file(path: &Path) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Writes `data` atomically to `rel_path` strictly inside `root` with `mode`.
pub(crate) fn write_under_root(
    root: &Path,
    rel_path: &str,
    data: &[u8],
    mode: u32,
) -> Result<(), SnapshotError> {
    let target = contained_target(root, rel_path)?;
    if let Some(parent) = target.parent() {
        create_dir_all_private(parent)?;
    }
    write_file_atomic(&target, data, mode, true)?;
    Ok(())
}

/// Restores write permission on `path` before deleting it; ignores missing files.
pub(crate) fn remove_read_only_file(path: &Path) {
    let _ = set_mode(path, 0o600);
    let _ = fs::remove_file(path);
}

/// Restores owner write permissions inside `dir` (without following symlinks) and removes it.
pub(crate) fn remove_read_only_tree(dir: &Path) {
    if let Ok(meta) = fs::symlink_metadata(dir)
        && meta.file_type().is_dir()
    {
        let _ = set_mode(dir, 0o700);
        chmod_tree_writable(dir);
    }
    let _ = fs::remove_dir_all(dir);
}

fn chmod_tree_writable(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            let _ = set_mode(&path, 0o700);
            chmod_tree_writable(&path);
        } else {
            let _ = set_mode(&path, 0o600);
        }
    }
}

#[derive(Serialize)]
struct ReviewFileSummaryJson {
    path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    old_path: String,
    change_type: FileChangeType,
    #[serde(skip_serializing_if = "String::is_empty")]
    language: String,
    added_lines: i32,
    deleted_lines: i32,
    #[serde(skip_serializing_if = "String::is_empty")]
    omitted_reason: String,
}

#[derive(Serialize)]
struct ReviewMetaJson<'a> {
    review: &'a Review,
    revision: &'a ReviewRevision,
    files: Vec<ReviewFileSummaryJson>,
}

/// Materializes `files/`, `before/`, `diffs/`, `review.json`, and `manifest.md` under `root`.
pub fn write_review_snapshot_dir(
    root: &Path,
    detail: &ReviewDetail,
    mode: u32,
) -> Result<(), SnapshotError> {
    create_dir_all_private(root)?;

    let mut file_summaries = Vec::with_capacity(detail.files.len());
    let mut manifest = String::new();
    let _ = write!(
        manifest,
        "# Review: {} ({})\n\n- Project: `{}`\n- Branch: `{}` -> `{}`\n- Revision: {}\n- Status: `{}`\n\n## Files\n\n",
        detail.review.title,
        detail.review.id,
        detail.review.project,
        detail.review.branch,
        detail.review.base_ref,
        detail.revision.revision,
        review_status_label(detail.review.status),
    );

    for file in &detail.files {
        let clean_path = validate_relative_path(&file.path)?;
        file_summaries.push(ReviewFileSummaryJson {
            path: clean_path.clone(),
            old_path: file.old_path.clone(),
            change_type: file.change_type,
            language: file.language.clone(),
            added_lines: file.added_lines,
            deleted_lines: file.deleted_lines,
            omitted_reason: file.omitted_reason.clone(),
        });
        let _ = writeln!(
            manifest,
            "- `{clean_path}` ({}, +{} -{})",
            change_type_label(file.change_type),
            file.added_lines,
            file.deleted_lines,
        );

        if file.change_type != FileChangeType::Deleted
            && !file.after_content.is_empty()
            && file.after_content.len() <= MAX_MATERIALIZED_FILE_SIZE
        {
            write_under_root(
                root,
                &format!("files/{clean_path}"),
                file.after_content.as_bytes(),
                mode,
            )?;
        }
        if !file.before_content.is_empty()
            && file.before_content.len() <= MAX_MATERIALIZED_FILE_SIZE
        {
            write_under_root(
                root,
                &format!("before/{clean_path}"),
                file.before_content.as_bytes(),
                mode,
            )?;
        }
        if !file.unified_diff.is_empty() && file.unified_diff.len() <= MAX_MATERIALIZED_FILE_SIZE {
            write_under_root(
                root,
                &format!("diffs/{clean_path}.patch"),
                file.unified_diff.as_bytes(),
                mode,
            )?;
        }
    }

    let meta_bytes = serde_json::to_vec(&ReviewMetaJson {
        review: &detail.review,
        revision: &detail.revision,
        files: file_summaries,
    })?;
    write_under_root(root, "review.json", &meta_bytes, mode)?;
    write_under_root(root, "manifest.md", manifest.as_bytes(), mode)?;
    Ok(())
}

/// Writes or removes `DESIGN_DOC.md`, `BUNDLES.md`, `PRIOR_TRIAGE.md`, and `IMPACT.md`.
pub fn materialize_audit_kb_context(
    review_snapshot_dir: &Path,
    design_doc_md: &str,
    bundles_md: &str,
    impact_md: &str,
    prior_audit: Option<&ReviewAuditDetailResponse>,
) -> Result<(), SnapshotError> {
    let prior_md = prior_audit.map(render_prior_triage_md).unwrap_or_default();
    for (name, content) in [
        ("DESIGN_DOC.md", design_doc_md),
        ("BUNDLES.md", bundles_md),
        ("PRIOR_TRIAGE.md", prior_md.as_str()),
        ("IMPACT.md", impact_md),
    ] {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            remove_read_only_file(&review_snapshot_dir.join(name));
        } else {
            let body = format!("{trimmed}\n");
            write_under_root(review_snapshot_dir, name, body.as_bytes(), 0o400)?;
        }
    }
    Ok(())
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
pub fn render_review_bundles_md(result: &ReviewBundles) -> String {
    if result.bundles.is_empty() && result.skipped.is_empty() {
        return String::new();
    }
    let total_files: usize = result.bundles.iter().map(|b| b.files.len()).sum();

    let mut out = String::from("# File Review Bundles\n\n");
    if result.bundles.is_empty() {
        let _ = writeln!(
            out,
            "All {} file(s) in this review are non-diff, omitted, or lockfiles.",
            result.skipped.len()
        );
    } else {
        let _ = writeln!(
            out,
            "Review all {total_files} changed file(s) across {} logical bundle(s) (maximum {MAX_FILES_PER_BUNDLE} files per bundle). Do not skip any bundle.",
            result.bundles.len()
        );
    }

    for bundle in &result.bundles {
        let _ = writeln!(
            out,
            "\n## Bundle {} (B{}): {} ({} file(s), +{} -{})",
            bundle.index,
            bundle.index,
            bundle.name,
            bundle.files.len(),
            bundle.added_lines,
            bundle.deleted_lines
        );
        out.push('\n');
        for file in &bundle.files {
            let ct = change_type_label(file.change_type);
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

    if !result.skipped.is_empty() {
        out.push_str("\n## Skipped Files (Non-Diff, Omitted, or Lockfiles)\n\n");
        for entry in &result.skipped {
            let _ = writeln!(out, "- `{}` ({})", entry.path, entry.reason);
        }
    }

    out
}

/// Renders prior revision triage decisions as `PRIOR_TRIAGE.md` for delta audits.
pub fn render_prior_triage_md(prior: &ReviewAuditDetailResponse) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Prior Revision {} Audit Triage ({})\n",
        prior.audit.revision, prior.audit.id
    );
    let _ = writeln!(
        out,
        "- Audit status: `{}`",
        audit_status_label(prior.audit.status)
    );
    let summary = prior.audit.triage_summary_md.trim();
    if !summary.is_empty() {
        let _ = writeln!(out, "- Triage summary: {summary}");
    }

    let mut confirmed = Vec::new();
    let mut dismissed = Vec::new();
    let mut other = Vec::new();
    for finding in &prior.findings {
        match finding.triage_status {
            ReviewFindingTriageStatus::Confirmed => confirmed.push(finding),
            ReviewFindingTriageStatus::Dismissed => dismissed.push(finding),
            ReviewFindingTriageStatus::Pending => other.push(finding),
        }
    }

    write_triage_section(
        &mut out,
        "Confirmed Prior Findings",
        "Verify whether these findings were fixed completely in the new revision without regressions.",
        &confirmed,
    );
    write_triage_section(
        &mut out,
        "Dismissed Prior Findings",
        "Do not re-raise these dismissed verdicts or policy decisions unless new code in this delta directly contradicts the dismissal.",
        &dismissed,
    );
    write_triage_section(
        &mut out,
        "Other Prior Findings",
        "Context from prior revision findings that were pending.",
        &other,
    );

    out
}

fn write_triage_section(out: &mut String, heading: &str, guidance: &str, items: &[&ReviewFinding]) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n## {heading}\n\n{guidance}\n");
    for f in items {
        let loc = if f.file_path.is_empty() {
            "general".to_string()
        } else {
            format!("{}:{}-{}", f.file_path, f.start_line, f.end_line)
        };
        let _ = write!(
            out,
            "- #{} [{:?}/{:?}/{:?}, {}] `{loc}` {}",
            f.id, f.severity, f.likelihood, f.category, f.reviewer, f.title
        );
        if f.fixed_in_revision > 0 {
            let _ = write!(out, " [fixed in rev {}]", f.fixed_in_revision);
        }
        if let Some(dup_id) = f.duplicate_of_id {
            let _ = write!(out, " [duplicate of #{dup_id}]");
        }
        let note = f.main_agent_note.trim();
        if !note.is_empty() {
            let _ = write!(out, " - Triage note: {note}");
        }
        out.push('\n');
    }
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

fn clean_posix_path(raw: &str) -> String {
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

fn change_type_label(change_type: FileChangeType) -> &'static str {
    match change_type {
        FileChangeType::Added => "added",
        FileChangeType::Modified => "modified",
        FileChangeType::Deleted => "deleted",
        FileChangeType::Renamed => "renamed",
        FileChangeType::Context => "context",
    }
}

fn review_status_label(status: krakozhia_api::types::ReviewStatus) -> &'static str {
    match status {
        krakozhia_api::types::ReviewStatus::Draft => "draft",
        krakozhia_api::types::ReviewStatus::Open => "open",
        krakozhia_api::types::ReviewStatus::ChangesRequested => "changes_requested",
        krakozhia_api::types::ReviewStatus::Approved => "approved",
        krakozhia_api::types::ReviewStatus::Archived => "archived",
    }
}

fn audit_status_label(status: krakozhia_api::types::ReviewAuditStatus) -> &'static str {
    match status {
        krakozhia_api::types::ReviewAuditStatus::Queued => "queued",
        krakozhia_api::types::ReviewAuditStatus::Reviewing => "reviewing",
        krakozhia_api::types::ReviewAuditStatus::AwaitingTriage => "awaiting_triage",
        krakozhia_api::types::ReviewAuditStatus::AwaitingHuman => "awaiting_human",
        krakozhia_api::types::ReviewAuditStatus::FixesApproved => "fixes_approved",
        krakozhia_api::types::ReviewAuditStatus::Completed => "completed",
        krakozhia_api::types::ReviewAuditStatus::Failed => "failed",
        krakozhia_api::types::ReviewAuditStatus::Cancelled => "cancelled",
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn snapshot_writes_impact_md_when_present_and_removes_stale_when_empty() {
        let tmp = TempDir::new().expect("tempdir");
        let snapshot_dir = tmp.path().join("rev-1/review");

        materialize_audit_kb_context(
            &snapshot_dir,
            "Design body",
            "Bundles body",
            "# Impact\n- caller.rs",
            None,
        )
        .expect("write kb context");
        let impact_path = snapshot_dir.join("IMPACT.md");
        assert_eq!(
            fs::read_to_string(&impact_path).unwrap(),
            "# Impact\n- caller.rs\n"
        );
        let mode = fs::metadata(&impact_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o400);

        materialize_audit_kb_context(&snapshot_dir, "", "", "   ", None)
            .expect("clear stale kb context");
        assert!(!impact_path.exists());
        assert!(!snapshot_dir.join("DESIGN_DOC.md").exists());
        assert!(!snapshot_dir.join("BUNDLES.md").exists());
    }
}
