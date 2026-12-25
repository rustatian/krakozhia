//! Safe `tar.zst` packing and extraction for review skills and revision snapshots.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use krakozhia_protocol::review::{FileChangeType, Review, ReviewDetail, ReviewRevision};
use krakozhia_protocol::skill::{
    MAX_SKILL_FILE_BYTES, MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES, ReviewSkillFileDigest,
    ReviewSkillFilePayload, SKILL_MAIN_FILE, compute_skill_content_hash,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tar::{Archive, Builder, EntryType, Header};

use crate::error::ArtifactError;
use crate::fs::{create_dir_all_private, validate_relative_path, write_under_root};

/// Maximum per-file byte size packed for snapshot `files/`, `before/`, and `diffs/` entries (2 MiB).
pub const MAX_SNAPSHOT_SOURCE_BYTES: usize = 2 * 1024 * 1024;

const ZSTD_LEVEL: i32 = 3;
const MAX_SNAPSHOT_METADATA_BYTES: usize = 16 * 1024 * 1024;
const MAX_SNAPSHOT_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_SNAPSHOT_ENTRIES: usize = 20_000;
const SKILL_OVERLAY_HEADING: &str = "\n\n## Krakozhia Review Overlay\n\n";
const TAR_STREAM_SLACK_BYTES: u64 = 16 * 1024 * 1024;

/// Size and entry limits enforced when packing or extracting `tar.zst` archives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    /// Maximum allowed uncompressed bytes for one archive entry.
    pub max_entry_bytes: usize,
    /// Maximum allowed uncompressed bytes across all extracted entries.
    pub max_total_bytes: usize,
    /// Maximum allowed entry count.
    pub max_entries: usize,
}

impl ArchiveLimits {
    /// Limits applied to review skill tarballs (4 MiB per file, 16 MiB total, 512 files).
    pub const SKILL: Self = Self {
        max_entry_bytes: MAX_SKILL_FILE_BYTES,
        max_total_bytes: MAX_SKILL_TOTAL_BYTES,
        max_entries: MAX_SKILL_FILES,
    };

    /// Limits applied to review revision snapshots (16 MiB metadata cap, 64 MiB total).
    pub const SNAPSHOT: Self = Self {
        max_entry_bytes: MAX_SNAPSHOT_METADATA_BYTES,
        max_total_bytes: MAX_SNAPSHOT_TOTAL_BYTES,
        max_entries: MAX_SNAPSHOT_ENTRIES,
    };
}

struct SkillEntryRef<'a> {
    rel_path: String,
    executable: bool,
    content: &'a [u8],
}

/// Packs validated raw skill files into a deterministic `.tar.zst` archive.
pub fn pack_skill_tar_zst(files: &[ReviewSkillFilePayload]) -> Result<Bytes, ArtifactError> {
    if files.is_empty() {
        return Err(ArtifactError::InvalidPath(
            "skill bundle must contain at least one file".to_string(),
        ));
    }
    if files.len() > ArchiveLimits::SKILL.max_entries {
        return Err(ArtifactError::ArchiveLimit(format!(
            "skill bundle exceeds {} files",
            ArchiveLimits::SKILL.max_entries
        )));
    }

    let mut normalized = Vec::with_capacity(files.len());
    let mut seen = BTreeSet::new();
    let mut total_bytes = 0usize;
    let mut has_main = false;

    for file in files {
        let rel_path = validate_relative_path(&file.rel_path)?;
        if !seen.insert(rel_path.clone()) {
            return Err(ArtifactError::InvalidPath(format!(
                "duplicate skill file path {rel_path:?}"
            )));
        }
        if file.content.len() > ArchiveLimits::SKILL.max_entry_bytes {
            return Err(ArtifactError::ArchiveLimit(format!(
                "skill file {rel_path:?} exceeds {} bytes",
                ArchiveLimits::SKILL.max_entry_bytes
            )));
        }
        total_bytes = total_bytes.saturating_add(file.content.len());
        if total_bytes > ArchiveLimits::SKILL.max_total_bytes {
            return Err(ArtifactError::ArchiveLimit(format!(
                "skill bundle exceeds {} total bytes",
                ArchiveLimits::SKILL.max_total_bytes
            )));
        }
        if !file.sha256.trim().is_empty() {
            let got = hex::encode(Sha256::digest(&file.content));
            if got != file.sha256.trim().to_ascii_lowercase() {
                return Err(ArtifactError::Integrity(format!(
                    "skill file {rel_path:?} sha256 mismatch"
                )));
            }
        }
        if rel_path == SKILL_MAIN_FILE {
            has_main = true;
        }
        normalized.push(SkillEntryRef {
            rel_path,
            executable: file.executable,
            content: file.content.as_slice(),
        });
    }
    if !has_main {
        return Err(ArtifactError::InvalidPath(
            "skill bundle is missing SKILL.md".to_string(),
        ));
    }
    normalized.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
    let mut builder = Builder::new(encoder);
    for entry in normalized {
        let mode = if entry.executable { 0o500 } else { 0o400 };
        append_tar_bytes(&mut builder, &entry.rel_path, entry.content, mode)?;
    }
    let encoder = builder.into_inner()?;
    Ok(Bytes::from(encoder.finish()?))
}

/// Async wrapper for `pack_skill_tar_zst` running on Tokio's blocking pool.
pub async fn pack_skill_tar_zst_async(
    files: Vec<ReviewSkillFilePayload>,
) -> Result<Bytes, ArtifactError> {
    tokio::task::spawn_blocking(move || pack_skill_tar_zst(&files)).await?
}

/// Unpacks a skill `.tar.zst` archive into raw payloads while preserving raw SHA-256 digests.
pub fn unpack_skill_files(archive: &[u8]) -> Result<Vec<ReviewSkillFilePayload>, ArtifactError> {
    let mut files = Vec::new();
    let mut seen = BTreeSet::new();
    visit_archive_entries(archive, ArchiveLimits::SKILL, |entry| {
        if !seen.insert(entry.rel_path.clone()) {
            return Err(ArtifactError::InvalidPath(format!(
                "duplicate archive entry {:?}",
                entry.rel_path
            )));
        }
        let sha256 = hex::encode(Sha256::digest(&entry.data));
        let executable = (entry.mode & 0o111) != 0;
        files.push(ReviewSkillFilePayload {
            rel_path: entry.rel_path,
            content: entry.data,
            executable,
            sha256,
        });
        Ok(())
    })?;
    if !seen.contains(SKILL_MAIN_FILE) {
        return Err(ArtifactError::InvalidPath(
            "skill archive is missing SKILL.md".to_string(),
        ));
    }
    Ok(files)
}

/// Verifies and extracts a skill `.tar.zst` archive into `dest`, appending `overlay_md` to `SKILL.md`.
pub fn extract_skill_tar_zst(
    archive: &[u8],
    dest: &Path,
    overlay_md: &str,
    expected_hash: Option<&str>,
) -> Result<(), ArtifactError> {
    let files = unpack_skill_files(archive)?;
    if let Some(expected) = expected_hash {
        let digests: Vec<ReviewSkillFileDigest> = files
            .iter()
            .map(|f| ReviewSkillFileDigest {
                rel_path: f.rel_path.clone(),
                executable: f.executable,
                sha256: f.sha256.clone(),
            })
            .collect();
        let got = compute_skill_content_hash(overlay_md, &digests);
        if got != expected.trim().to_ascii_lowercase() {
            return Err(ArtifactError::Integrity(format!(
                "skill content hash mismatch: got {got} want {}",
                expected.trim()
            )));
        }
    }

    create_dir_all_private(dest)?;
    let overlay = overlay_md.trim();
    for file in files {
        let mut content = file.content;
        if !overlay.is_empty() && file.rel_path == SKILL_MAIN_FILE {
            content.extend_from_slice(SKILL_OVERLAY_HEADING.as_bytes());
            content.extend_from_slice(overlay.as_bytes());
            content.push(b'\n');
        }
        let mode = if file.executable { 0o500 } else { 0o400 };
        write_under_root(dest, &file.rel_path, &content, mode)?;
    }
    Ok(())
}

/// Async wrapper for `extract_skill_tar_zst` running on Tokio's blocking pool.
pub async fn extract_skill_tar_zst_async(
    archive: Bytes,
    dest: PathBuf,
    overlay_md: String,
    expected_hash: Option<String>,
) -> Result<(), ArtifactError> {
    tokio::task::spawn_blocking(move || {
        extract_skill_tar_zst(&archive, &dest, &overlay_md, expected_hash.as_deref())
    })
    .await?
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

struct SnapshotPackState {
    entries: usize,
    total_bytes: usize,
}

impl SnapshotPackState {
    fn append(
        &mut self,
        builder: &mut Builder<zstd::stream::Encoder<'static, Vec<u8>>>,
        rel_path: &str,
        data: &[u8],
        mode: u32,
    ) -> Result<(), ArtifactError> {
        let clean = validate_relative_path(rel_path)?;
        self.entries += 1;
        if self.entries > ArchiveLimits::SNAPSHOT.max_entries {
            return Err(ArtifactError::ArchiveLimit(format!(
                "snapshot exceeds {} entries",
                ArchiveLimits::SNAPSHOT.max_entries
            )));
        }
        if data.len() > ArchiveLimits::SNAPSHOT.max_entry_bytes {
            return Err(ArtifactError::ArchiveLimit(format!(
                "snapshot entry {clean:?} exceeds {} bytes",
                ArchiveLimits::SNAPSHOT.max_entry_bytes
            )));
        }
        self.total_bytes = self.total_bytes.saturating_add(data.len());
        if self.total_bytes > ArchiveLimits::SNAPSHOT.max_total_bytes {
            return Err(ArtifactError::ArchiveLimit(format!(
                "snapshot exceeds {} total bytes",
                ArchiveLimits::SNAPSHOT.max_total_bytes
            )));
        }
        append_tar_bytes(builder, &clean, data, mode)
    }
}

/// Packs a review revision snapshot into a deterministic `.tar.zst` archive.
pub fn pack_review_snapshot_tar_zst(
    detail: &ReviewDetail,
    design_doc_md: &str,
    bundles_md: &str,
    impact_md: &str,
) -> Result<Bytes, ArtifactError> {
    let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
    let mut builder = Builder::new(encoder);
    let mut state = SnapshotPackState {
        entries: 0,
        total_bytes: 0,
    };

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
        detail.review.status.as_str(),
    );

    let mut sorted_files: Vec<_> = detail.files.iter().collect();
    sorted_files.sort_by(|a, b| a.path.cmp(&b.path));

    for file in sorted_files {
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
            file.change_type.as_str(),
            file.added_lines,
            file.deleted_lines,
        );

        if file.change_type != FileChangeType::Deleted
            && !file.after_content.is_empty()
            && file.after_content.len() <= MAX_SNAPSHOT_SOURCE_BYTES
        {
            state.append(
                &mut builder,
                &format!("files/{clean_path}"),
                file.after_content.as_bytes(),
                0o400,
            )?;
        }
        if !file.before_content.is_empty() && file.before_content.len() <= MAX_SNAPSHOT_SOURCE_BYTES
        {
            state.append(
                &mut builder,
                &format!("before/{clean_path}"),
                file.before_content.as_bytes(),
                0o400,
            )?;
        }
        if !file.unified_diff.is_empty() && file.unified_diff.len() <= MAX_SNAPSHOT_SOURCE_BYTES {
            state.append(
                &mut builder,
                &format!("diffs/{clean_path}.patch"),
                file.unified_diff.as_bytes(),
                0o400,
            )?;
        }
    }

    let meta_bytes = serde_json::to_vec(&ReviewMetaJson {
        review: &detail.review,
        revision: &detail.revision,
        files: file_summaries,
    })?;
    state.append(&mut builder, "review.json", &meta_bytes, 0o400)?;
    state.append(&mut builder, "manifest.md", manifest.as_bytes(), 0o400)?;

    for (name, content) in [
        ("DESIGN_DOC.md", design_doc_md),
        ("BUNDLES.md", bundles_md),
        ("IMPACT.md", impact_md),
    ] {
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            let body = format!("{trimmed}\n");
            state.append(&mut builder, name, body.as_bytes(), 0o400)?;
        }
    }

    let encoder = builder.into_inner()?;
    Ok(Bytes::from(encoder.finish()?))
}

/// Async wrapper for `pack_review_snapshot_tar_zst` running on Tokio's blocking pool.
pub async fn pack_review_snapshot_tar_zst_async(
    detail: ReviewDetail,
    design_doc_md: String,
    bundles_md: String,
    impact_md: String,
) -> Result<Bytes, ArtifactError> {
    tokio::task::spawn_blocking(move || {
        pack_review_snapshot_tar_zst(&detail, &design_doc_md, &bundles_md, &impact_md)
    })
    .await?
}

/// Safely extracts a revision snapshot `.tar.zst` archive into `dest` with `mode`.
pub fn extract_snapshot_tar_zst(
    archive: &[u8],
    dest: &Path,
    mode: u32,
) -> Result<(), ArtifactError> {
    create_dir_all_private(dest)?;
    let mut seen = BTreeSet::new();
    visit_archive_entries(archive, ArchiveLimits::SNAPSHOT, |entry| {
        if !seen.insert(entry.rel_path.clone()) {
            return Err(ArtifactError::InvalidPath(format!(
                "duplicate archive entry {:?}",
                entry.rel_path
            )));
        }
        write_under_root(dest, &entry.rel_path, &entry.data, mode)
    })
}

/// Async wrapper for `extract_snapshot_tar_zst` running on Tokio's blocking pool.
pub async fn extract_snapshot_tar_zst_async(
    archive: Bytes,
    dest: PathBuf,
    mode: u32,
) -> Result<(), ArtifactError> {
    tokio::task::spawn_blocking(move || extract_snapshot_tar_zst(&archive, &dest, mode)).await?
}

struct ArchiveEntryData {
    rel_path: String,
    mode: u32,
    data: Vec<u8>,
}

fn append_tar_bytes<W: io::Write>(
    builder: &mut Builder<W>,
    rel_path: &str,
    data: &[u8],
    mode: u32,
) -> Result<(), ArtifactError> {
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Regular);
    header.set_mode(mode);
    header.set_size(data.len() as u64);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_cksum();
    builder.append_data(&mut header, rel_path, data)?;
    Ok(())
}

fn visit_archive_entries<F>(
    compressed: &[u8],
    limits: ArchiveLimits,
    mut on_entry: F,
) -> Result<(), ArtifactError>
where
    F: FnMut(ArchiveEntryData) -> Result<(), ArtifactError>,
{
    let stream_limit = limits.max_total_bytes as u64 + TAR_STREAM_SLACK_BYTES;
    let decoder = zstd::stream::Decoder::new(compressed)?;
    let mut archive = Archive::new(decoder.take(stream_limit));
    let mut count = 0usize;
    let mut total = 0usize;

    for raw_entry in archive.entries()? {
        let mut entry = raw_entry?;
        let entry_type = entry.header().entry_type();
        if !entry_type.is_file() {
            return Err(ArtifactError::InvalidPath(format!(
                "archive contains disallowed entry type: {entry_type:?}"
            )));
        }
        let path = entry.path()?;
        let path_str = path.to_str().ok_or_else(|| {
            ArtifactError::InvalidPath("archive entry path is not valid UTF-8".to_string())
        })?;
        let rel_path = validate_relative_path(path_str)?;

        count += 1;
        if count > limits.max_entries {
            return Err(ArtifactError::ArchiveLimit(format!(
                "archive exceeds {} entries",
                limits.max_entries
            )));
        }
        let declared_size = entry.size();
        if declared_size > limits.max_entry_bytes as u64 {
            return Err(ArtifactError::ArchiveLimit(format!(
                "archive entry {rel_path:?} exceeds {} bytes",
                limits.max_entry_bytes
            )));
        }
        let mode = entry.header().mode().unwrap_or(0o400);
        let mut data = Vec::new();
        entry
            .by_ref()
            .take(limits.max_entry_bytes as u64 + 1)
            .read_to_end(&mut data)?;
        if data.len() > limits.max_entry_bytes {
            return Err(ArtifactError::ArchiveLimit(format!(
                "archive entry {rel_path:?} exceeds {} bytes",
                limits.max_entry_bytes
            )));
        }
        total = total.saturating_add(data.len());
        if total > limits.max_total_bytes {
            return Err(ArtifactError::ArchiveLimit(format!(
                "archive exceeds {} total bytes",
                limits.max_total_bytes
            )));
        }
        on_entry(ArchiveEntryData {
            rel_path,
            mode,
            data,
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use krakozhia_protocol::review::ReviewFile;
    use tempfile::TempDir;

    use super::*;

    fn skill_file(rel_path: &str, bytes: &[u8], executable: bool) -> ReviewSkillFilePayload {
        ReviewSkillFilePayload {
            rel_path: rel_path.to_string(),
            content: bytes.to_vec(),
            executable,
            sha256: hex::encode(Sha256::digest(bytes)),
        }
    }

    fn build_raw_traversal_tar_zst(path: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Regular);
        header.set_mode(0o644);
        header.set_size(payload.len() as u64);
        header.as_mut_bytes()[..path.len()].copy_from_slice(path);
        header.set_cksum();

        let mut tar_bytes = Vec::with_capacity(2048);
        tar_bytes.extend_from_slice(header.as_bytes());
        let mut block = [0u8; 512];
        block[..payload.len()].copy_from_slice(payload);
        tar_bytes.extend_from_slice(&block);
        tar_bytes.extend_from_slice(&[0u8; 1024]);
        zstd::stream::encode_all(tar_bytes.as_slice(), ZSTD_LEVEL).unwrap()
    }

    #[test]
    fn skill_archive_round_trips_raw_digests_and_appends_overlay_on_extract() {
        let skill_md = b"---\nname: rust-rules\ndescription: Rules\n---\nBody\n";
        let script = b"#!/bin/sh\necho ok\n";
        let files = vec![
            skill_file("SKILL.md", skill_md, false),
            skill_file("bin/check.sh", script, true),
        ];
        let packed = pack_skill_tar_zst(&files).unwrap();
        let unpacked = unpack_skill_files(&packed).unwrap();
        assert_eq!(unpacked.len(), 2);
        assert_eq!(unpacked[0].content, skill_md);
        assert!(unpacked[1].executable);

        let digests: Vec<_> = files
            .iter()
            .map(|f| ReviewSkillFileDigest {
                rel_path: f.rel_path.clone(),
                executable: f.executable,
                sha256: f.sha256.clone(),
            })
            .collect();
        let hash = compute_skill_content_hash("Extra rule", &digests);
        let tmp = TempDir::new().unwrap();
        extract_skill_tar_zst(&packed, tmp.path(), "Extra rule", Some(&hash)).unwrap();
        let rendered = fs::read_to_string(tmp.path().join("SKILL.md")).unwrap();
        assert!(rendered.contains("Krakozhia Review Overlay"));
        assert!(rendered.contains("Extra rule"));
        let mode = fs::metadata(tmp.path().join("bin/check.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o500);
    }

    #[test]
    fn archive_rejects_traversal_symlinks_missing_skill_md_and_oversized_entry() {
        let tmp = TempDir::new().unwrap();

        let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL).unwrap();
        let mut builder = Builder::new(encoder);
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        header.set_cksum();
        builder
            .append_link(&mut header, "evil", "/etc/passwd")
            .unwrap();
        let symlink_tar = builder.into_inner().unwrap().finish().unwrap();
        assert!(extract_snapshot_tar_zst(&symlink_tar, tmp.path(), 0o400).is_err());

        let traversal_tar = build_raw_traversal_tar_zst(b"../escape.txt", b"no");
        let err = extract_snapshot_tar_zst(&traversal_tar, tmp.path(), 0o400).unwrap_err();
        assert!(matches!(err, ArtifactError::InvalidPath(_)), "got {err:?}");

        let no_main = build_raw_traversal_tar_zst(b"README.md", b"hi");
        assert!(matches!(
            unpack_skill_files(&no_main).unwrap_err(),
            ArtifactError::InvalidPath(_)
        ));

        let oversized = vec![0u8; MAX_SKILL_FILE_BYTES + 1];
        let skill_files = vec![skill_file("SKILL.md", &oversized, false)];
        assert!(pack_skill_tar_zst(&skill_files).is_err());
    }

    #[test]
    fn snapshot_skips_oversized_source_but_keeps_large_metadata() {
        let big_source = "x".repeat(MAX_SNAPSHOT_SOURCE_BYTES + 1);
        let big_design = "d".repeat(MAX_SNAPSHOT_SOURCE_BYTES + 1024);
        let detail = ReviewDetail {
            url: String::new(),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online: false,
            review: Review {
                id: "rev-1".to_string(),
                title: "Test".to_string(),
                project: "krakozhia".to_string(),
                ..Review::default()
            },
            revisions: Vec::new(),
            revision: ReviewRevision {
                revision: 1,
                ..ReviewRevision::default()
            },
            files: vec![
                ReviewFile {
                    path: "src/small.rs".to_string(),
                    change_type: FileChangeType::Modified,
                    after_content: "fn main() {}\n".to_string(),
                    ..ReviewFile::default()
                },
                ReviewFile {
                    path: "src/big.rs".to_string(),
                    change_type: FileChangeType::Modified,
                    after_content: big_source,
                    ..ReviewFile::default()
                },
            ],
            files_meta: Vec::new(),
            latest_audit: None,
        };
        let packed = pack_review_snapshot_tar_zst(&detail, &big_design, "", "").unwrap();
        let tmp = TempDir::new().unwrap();
        extract_snapshot_tar_zst(&packed, tmp.path(), 0o400).unwrap();
        assert!(tmp.path().join("files/src/small.rs").exists());
        assert!(!tmp.path().join("files/src/big.rs").exists());
        assert!(tmp.path().join("DESIGN_DOC.md").exists());
        assert!(tmp.path().join("review.json").exists());
    }
}
