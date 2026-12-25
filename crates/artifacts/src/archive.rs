//! Safe `tar.zst` packing and extraction for review skills and immutable revision snapshots.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use krakozhia_protocol::review::{FileChangeType, ReviewFile, ReviewFileInput, ReviewFileMeta};
use krakozhia_protocol::skill::{
    MAX_SKILL_FILE_BYTES, MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES, ReviewSkillFileDigest,
    ReviewSkillFilePayload, SKILL_MAIN_FILE, compute_skill_content_hash,
};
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
const TAR_BYTES_PER_ENTRY_SLACK: u64 = 2048;
const TAR_TRAILER_SLACK_BYTES: u64 = 64 * 1024;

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

/// Validated, single-pass packed skill bundle with digests and raw `SKILL.md` bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackedSkillBundle {
    /// Deterministic `.tar.zst` archive bytes.
    pub tarball: Bytes,
    /// Sorted normalized file digests computed in the single pass.
    pub digests: Vec<ReviewSkillFileDigest>,
    /// Raw bytes of `SKILL.md` for frontmatter validation.
    pub skill_md_bytes: Vec<u8>,
    /// Entry count inside the bundle.
    pub file_count: i32,
    /// Total uncompressed bytes across all files in the bundle.
    pub total_bytes: i64,
}

struct SkillEntryRef<'a> {
    rel_path: String,
    executable: bool,
    content: &'a [u8],
}

/// Validates, hashes once, and packs raw skill files into a deterministic `.tar.zst` archive.
pub fn pack_skill_bundle_tar_zst(
    files: &[ReviewSkillFilePayload],
) -> Result<PackedSkillBundle, ArtifactError> {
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
    let mut digests = Vec::with_capacity(files.len());
    let mut seen = BTreeSet::new();
    let mut total_bytes = 0usize;
    let mut skill_md_bytes: Option<&[u8]> = None;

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
        let sha256 = hex::encode(Sha256::digest(&file.content));
        if !file.sha256.trim().is_empty() && sha256 != file.sha256.trim().to_ascii_lowercase() {
            return Err(ArtifactError::Integrity(format!(
                "skill file {rel_path:?} sha256 mismatch"
            )));
        }
        if rel_path == SKILL_MAIN_FILE {
            skill_md_bytes = Some(file.content.as_slice());
        }
        digests.push(ReviewSkillFileDigest {
            rel_path: rel_path.clone(),
            executable: file.executable,
            sha256,
        });
        normalized.push(SkillEntryRef {
            rel_path,
            executable: file.executable,
            content: file.content.as_slice(),
        });
    }
    let Some(main_bytes) = skill_md_bytes else {
        return Err(ArtifactError::InvalidPath(
            "skill bundle is missing SKILL.md".to_string(),
        ));
    };
    normalized.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    digests.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
    let mut builder = Builder::new(encoder);
    for entry in normalized {
        let mode = if entry.executable { 0o500 } else { 0o400 };
        append_tar_bytes(&mut builder, &entry.rel_path, entry.content, mode)?;
    }
    let encoder = builder.into_inner()?;
    Ok(PackedSkillBundle {
        tarball: Bytes::from(encoder.finish()?),
        file_count: i32::try_from(digests.len()).unwrap_or(i32::MAX),
        total_bytes: i64::try_from(total_bytes).unwrap_or(i64::MAX),
        digests,
        skill_md_bytes: main_bytes.to_vec(),
    })
}

/// Async wrapper for `pack_skill_bundle_tar_zst` running on Tokio's blocking pool.
pub async fn pack_skill_bundle_tar_zst_async(
    files: Vec<ReviewSkillFilePayload>,
) -> Result<PackedSkillBundle, ArtifactError> {
    tokio::task::spawn_blocking(move || pack_skill_bundle_tar_zst(&files)).await?
}

/// Packs validated raw skill files into a deterministic `.tar.zst` archive.
pub fn pack_skill_tar_zst(files: &[ReviewSkillFilePayload]) -> Result<Bytes, ArtifactError> {
    Ok(pack_skill_bundle_tar_zst(files)?.tarball)
}

/// Async wrapper for `pack_skill_tar_zst` running on Tokio's blocking pool.
pub async fn pack_skill_tar_zst_async(
    files: Vec<ReviewSkillFilePayload>,
) -> Result<Bytes, ArtifactError> {
    Ok(pack_skill_bundle_tar_zst_async(files).await?.tarball)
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

/// Packs immutable revision file payloads, `manifest.md`, `BUNDLES.md`, and `IMPACT.md`.
///
/// Mutable review notes and `DESIGN_DOC.md` stay inside `AuditManifest` so revision tarballs stay immutable.
pub fn pack_revision_files_tar_zst(
    files: &[ReviewFileInput],
    bundles_md: &str,
    impact_md: &str,
) -> Result<Bytes, ArtifactError> {
    let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
    let mut builder = Builder::new(encoder);
    let mut state = SnapshotPackState {
        entries: 0,
        total_bytes: 0,
    };

    let mut manifest = String::from("# Revision Files\n\n");
    let mut sorted_files: Vec<_> = files.iter().collect();
    sorted_files.sort_by(|a, b| a.path.cmp(&b.path));

    for file in sorted_files {
        let clean_path = validate_relative_path(&file.path)?;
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

    state.append(&mut builder, "manifest.md", manifest.as_bytes(), 0o400)?;
    for (name, content) in [("BUNDLES.md", bundles_md), ("IMPACT.md", impact_md)] {
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            let body = format!("{trimmed}\n");
            state.append(&mut builder, name, body.as_bytes(), 0o400)?;
        }
    }

    let encoder = builder.into_inner()?;
    Ok(Bytes::from(encoder.finish()?))
}

/// Async wrapper for `pack_revision_files_tar_zst` running on Tokio's blocking pool.
pub async fn pack_revision_files_tar_zst_async(
    files: Vec<ReviewFileInput>,
    bundles_md: String,
    impact_md: String,
) -> Result<Bytes, ArtifactError> {
    tokio::task::spawn_blocking(move || {
        pack_revision_files_tar_zst(&files, &bundles_md, &impact_md)
    })
    .await?
}

/// Hydrates full `ReviewFile` payloads from an immutable revision snapshot tarball and metadata.
pub fn unpack_revision_files(
    archive: &[u8],
    files_meta: &[ReviewFileMeta],
) -> Result<Vec<ReviewFile>, ArtifactError> {
    let mut after_map: HashMap<String, String> = HashMap::new();
    let mut before_map: HashMap<String, String> = HashMap::new();
    let mut diff_map: HashMap<String, String> = HashMap::new();

    visit_archive_entries(archive, ArchiveLimits::SNAPSHOT, |entry| {
        if let Some(rel) = entry.rel_path.strip_prefix("files/") {
            if let Ok(text) = String::from_utf8(entry.data) {
                after_map.insert(rel.to_string(), text);
            }
        } else if let Some(rel) = entry.rel_path.strip_prefix("before/") {
            if let Ok(text) = String::from_utf8(entry.data) {
                before_map.insert(rel.to_string(), text);
            }
        } else if let Some(rel) = entry
            .rel_path
            .strip_prefix("diffs/")
            .and_then(|s| s.strip_suffix(".patch"))
            && let Ok(text) = String::from_utf8(entry.data)
        {
            diff_map.insert(rel.to_string(), text);
        }
        Ok(())
    })?;

    Ok(files_meta
        .iter()
        .map(|meta| ReviewFile {
            id: meta.id,
            review_id: meta.review_id.clone(),
            revision: meta.revision,
            path: meta.path.clone(),
            old_path: meta.old_path.clone(),
            change_type: meta.change_type,
            language: meta.language.clone(),
            added_lines: meta.added_lines,
            deleted_lines: meta.deleted_lines,
            before_content: before_map.remove(&meta.path).unwrap_or_default(),
            after_content: after_map.remove(&meta.path).unwrap_or_default(),
            before_sha: meta.before_sha.clone(),
            after_sha: meta.after_sha.clone(),
            unified_diff: diff_map.remove(&meta.path).unwrap_or_default(),
            omitted_reason: meta.omitted_reason.clone(),
        })
        .collect())
}

/// Async wrapper for `unpack_revision_files` running on Tokio's blocking pool.
pub async fn unpack_revision_files_async(
    archive: Bytes,
    files_meta: Vec<ReviewFileMeta>,
) -> Result<Vec<ReviewFile>, ArtifactError> {
    tokio::task::spawn_blocking(move || unpack_revision_files(&archive, &files_meta)).await?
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
    let entry_slack = (limits.max_entries as u64).saturating_mul(TAR_BYTES_PER_ENTRY_SLACK);
    let stream_limit = (limits.max_total_bytes as u64)
        .saturating_add(entry_slack)
        .saturating_add(TAR_TRAILER_SLACK_BYTES);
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
        let packed = pack_skill_bundle_tar_zst(&files).unwrap();
        assert_eq!(packed.file_count, 2);
        assert_eq!(packed.skill_md_bytes, skill_md);
        let unpacked = unpack_skill_files(&packed.tarball).unwrap();
        assert_eq!(unpacked.len(), 2);
        assert_eq!(unpacked[0].content, skill_md);
        assert!(unpacked[1].executable);

        let hash = compute_skill_content_hash("Extra rule", &packed.digests);
        let tmp = TempDir::new().unwrap();
        extract_skill_tar_zst(&packed.tarball, tmp.path(), "Extra rule", Some(&hash)).unwrap();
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
    fn revision_files_round_trip_and_skip_oversized_source_keeping_large_impact() {
        let big_source = "x".repeat(MAX_SNAPSHOT_SOURCE_BYTES + 1);
        let big_impact = "d".repeat(MAX_SNAPSHOT_SOURCE_BYTES + 1024);
        let inputs = vec![
            ReviewFileInput {
                path: "src/small.rs".to_string(),
                change_type: FileChangeType::Modified,
                before_content: "fn old() {}\n".to_string(),
                after_content: "fn main() {}\n".to_string(),
                unified_diff: "@@ -1 +1 @@\n-fn old() {}\n+fn main() {}\n".to_string(),
                ..Default::default()
            },
            ReviewFileInput {
                path: "src/big.rs".to_string(),
                change_type: FileChangeType::Modified,
                after_content: big_source,
                ..Default::default()
            },
        ];
        let packed = pack_revision_files_tar_zst(&inputs, "# Bundles\n", &big_impact).unwrap();
        let tmp = TempDir::new().unwrap();
        extract_snapshot_tar_zst(&packed, tmp.path(), 0o400).unwrap();
        assert!(tmp.path().join("files/src/small.rs").exists());
        assert!(!tmp.path().join("files/src/big.rs").exists());
        assert!(tmp.path().join("BUNDLES.md").exists());
        assert!(tmp.path().join("IMPACT.md").exists());
        assert!(!tmp.path().join("DESIGN_DOC.md").exists());

        let hydrated = unpack_revision_files(
            &packed,
            &[ReviewFileMeta {
                id: 1,
                review_id: "rev-1".to_string(),
                revision: 1,
                path: "src/small.rs".to_string(),
                old_path: String::new(),
                change_type: FileChangeType::Modified,
                language: "rust".to_string(),
                added_lines: 1,
                deleted_lines: 1,
                before_sha: String::new(),
                after_sha: String::new(),
                omitted_reason: String::new(),
            }],
        )
        .unwrap();
        assert_eq!(hydrated[0].after_content, "fn main() {}\n");
        assert_eq!(hydrated[0].before_content, "fn old() {}\n");
        assert!(hydrated[0].unified_diff.contains("+fn main()"));
    }

    #[test]
    fn archive_enforces_integrity_duplicates_utf8_limits_and_tar_slack() {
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
        assert!(matches!(
            extract_snapshot_tar_zst(&traversal_tar, tmp.path(), 0o400).unwrap_err(),
            ArtifactError::InvalidPath(_)
        ));

        let no_main = build_raw_traversal_tar_zst(b"README.md", b"hi");
        assert!(matches!(
            unpack_skill_files(&no_main).unwrap_err(),
            ArtifactError::InvalidPath(_)
        ));

        let mut bad_sha = skill_file("SKILL.md", b"body", false);
        bad_sha.sha256 = "0".repeat(64);
        assert!(matches!(
            pack_skill_bundle_tar_zst(&[bad_sha]).unwrap_err(),
            ArtifactError::Integrity(_)
        ));

        let dup_files = vec![
            skill_file("SKILL.md", b"a", false),
            skill_file("./SKILL.md", b"b", false),
        ];
        assert!(matches!(
            pack_skill_bundle_tar_zst(&dup_files).unwrap_err(),
            ArtifactError::InvalidPath(_)
        ));

        let good_pack = pack_skill_bundle_tar_zst(&[skill_file("SKILL.md", b"ok", false)]).unwrap();
        let err = extract_skill_tar_zst(&good_pack.tarball, tmp.path(), "", Some(&"f".repeat(64)))
            .unwrap_err();
        assert!(matches!(err, ArtifactError::Integrity(_)), "got {err:?}");

        let dup_tar = {
            let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL).unwrap();
            let mut builder = Builder::new(encoder);
            append_tar_bytes(&mut builder, "SKILL.md", b"a", 0o400).unwrap();
            append_tar_bytes(&mut builder, "SKILL.md", b"b", 0o400).unwrap();
            builder.into_inner().unwrap().finish().unwrap()
        };
        assert!(matches!(
            unpack_skill_files(&dup_tar).unwrap_err(),
            ArtifactError::InvalidPath(_)
        ));

        let bad_utf8 = build_raw_traversal_tar_zst(&[0xff, b'.', b'm', b'd'], b"x");
        assert!(matches!(
            extract_snapshot_tar_zst(&bad_utf8, tmp.path(), 0o400).unwrap_err(),
            ArtifactError::InvalidPath(_)
        ));

        let oversized = vec![0u8; MAX_SKILL_FILE_BYTES + 1];
        assert!(pack_skill_tar_zst(&[skill_file("SKILL.md", &oversized, false)]).is_err());

        let tight_limits = ArchiveLimits {
            max_entry_bytes: 16,
            max_total_bytes: 20,
            max_entries: 2,
        };
        let two_entries = {
            let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL).unwrap();
            let mut builder = Builder::new(encoder);
            append_tar_bytes(&mut builder, "a.txt", b"1234567890", 0o400).unwrap();
            append_tar_bytes(&mut builder, "b.txt", b"1234567890", 0o400).unwrap();
            builder.into_inner().unwrap().finish().unwrap()
        };
        let mut count = 0usize;
        visit_archive_entries(&two_entries, tight_limits, |_| {
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 2);

        let too_many = {
            let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL).unwrap();
            let mut builder = Builder::new(encoder);
            for i in 0..3 {
                append_tar_bytes(&mut builder, &format!("f{i}.txt"), b"x", 0o400).unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap()
        };
        assert!(matches!(
            visit_archive_entries(&too_many, tight_limits, |_| Ok(())).unwrap_err(),
            ArtifactError::ArchiveLimit(_)
        ));

        let over_total = {
            let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL).unwrap();
            let mut builder = Builder::new(encoder);
            append_tar_bytes(&mut builder, "a.txt", b"0123456789ab", 0o400).unwrap();
            append_tar_bytes(&mut builder, "b.txt", b"0123456789ab", 0o400).unwrap();
            builder.into_inner().unwrap().finish().unwrap()
        };
        assert!(matches!(
            visit_archive_entries(&over_total, tight_limits, |_| Ok(())).unwrap_err(),
            ArtifactError::ArchiveLimit(_)
        ));
    }
}
