//! Safe `tar.zst` packing and extraction for full-repo snapshots and the single skills bundle.

use std::collections::BTreeSet;
use std::io::{self, Read as _};
use std::path::Path;

use bytes::Bytes;
use krakozhia_protocol::review::RevisionSnapshotMeta;
use krakozhia_protocol::skill::{
    MAX_SKILL_FILE_BYTES, MAX_SKILL_FILES, ReviewSkillFilePayload, SKILL_MAIN_FILE,
    SkillsBundleEntry, SkillsBundleManifest, validate_skill_name,
};
use tar::{Archive, Builder, EntryType, Header};

use crate::error::ArtifactError;
use crate::fs::{FastExtractor, validate_relative_path};

/// Maximum per-file byte size packed for repository files and `before/` entries (256 KiB).
pub const MAX_SNAPSHOT_FILE_BYTES: usize = 256 * 1024;
/// Maximum `diff.patch` or `meta.json` byte size inside a snapshot archive (16 MiB).
pub const MAX_SNAPSHOT_METADATA_BYTES: usize = 16 * 1024 * 1024;
/// Maximum uncompressed total byte size for one repository snapshot (96 MiB).
pub const MAX_SNAPSHOT_TOTAL_BYTES: usize = 96 * 1024 * 1024;
/// Maximum entry count allowed inside one repository snapshot.
pub const MAX_SNAPSHOT_ENTRIES: usize = 30_000;
/// Maximum uncompressed total byte size for the single skills bundle (64 MiB).
pub const MAX_BUNDLE_TOTAL_BYTES: usize = 64 * 1024 * 1024;
/// Maximum entry count allowed inside the single skills bundle.
pub const MAX_BUNDLE_ENTRIES: usize = 10_000;

const ZSTD_LEVEL: i32 = 3;
const SKILL_OVERLAY_HEADING: &str = "\n\n## Krakozhia Review Overlay\n\n";
const TAR_BYTES_PER_ENTRY_SLACK: u64 = 2048;
const TAR_TRAILER_SLACK_BYTES: u64 = 64 * 1024;

/// Named file payload packed under `repo/` or `before/` in a revision snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotFileEntry {
    /// Repository-relative POSIX path.
    pub rel_path: String,
    /// Raw UTF-8 file bytes.
    pub content: Vec<u8>,
}

/// Complete input packed into `reviews/{review_id}/rev-{revision}-{attempt}.tar.zst`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoSnapshotInput {
    /// Snapshot metadata written to `meta.json`.
    pub meta: RevisionSnapshotMeta,
    /// Unified diff written to `diff.patch`.
    pub diff_patch: String,
    /// Optional inline `DESIGN_DOC.md` packed at archive root.
    pub design_doc_md: String,
    /// Full tracked repository files written to `repo/<path>`.
    pub repo_files: Vec<SnapshotFileEntry>,
    /// Pre-change contents of changed or deleted files written to `before/<path>`.
    pub before_files: Vec<SnapshotFileEntry>,
}

/// Single skill payload packed into `skills/bundle.tar.zst`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillBundleInput {
    /// Skill metadata entry stored in `manifest.json`.
    pub meta: SkillsBundleEntry,
    /// Raw files belonging to this skill.
    pub files: Vec<ReviewSkillFilePayload>,
}

struct ArchiveLimits {
    max_entry_bytes: usize,
    max_total_bytes: usize,
    max_entries: usize,
}

struct ExtractedEntry {
    rel_path: String,
    executable: bool,
    bytes: Vec<u8>,
}

/// Packs a full-repo snapshot (`meta.json`, `diff.patch`, `repo/`, `before/`) into `.tar.zst`.
pub fn pack_repo_snapshot_tar_zst(input: &RepoSnapshotInput) -> Result<Bytes, ArtifactError> {
    let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
    let mut builder = Builder::new(encoder);
    let mut total_bytes = 0usize;
    let mut seen = BTreeSet::new();

    let meta_bytes = serde_json::to_vec(&input.meta)?;
    if meta_bytes.len() > MAX_SNAPSHOT_METADATA_BYTES {
        return Err(ArtifactError::ArchiveLimit(
            "meta.json exceeds limit".to_string(),
        ));
    }
    total_bytes = add_bounded(total_bytes, meta_bytes.len(), MAX_SNAPSHOT_TOTAL_BYTES)?;
    append_tar_bytes(&mut builder, "meta.json", &meta_bytes, 0o400)?;

    let diff_bytes = input.diff_patch.as_bytes();
    if diff_bytes.len() > MAX_SNAPSHOT_METADATA_BYTES {
        return Err(ArtifactError::ArchiveLimit(
            "diff.patch exceeds limit".to_string(),
        ));
    }
    total_bytes = add_bounded(total_bytes, diff_bytes.len(), MAX_SNAPSHOT_TOTAL_BYTES)?;
    append_tar_bytes(&mut builder, "diff.patch", diff_bytes, 0o400)?;

    let mut header_entries = 2usize;
    let design_doc = input.design_doc_md.trim();
    if !design_doc.is_empty() {
        let bytes = design_doc.as_bytes();
        if bytes.len() > MAX_SNAPSHOT_METADATA_BYTES {
            return Err(ArtifactError::ArchiveLimit(
                "DESIGN_DOC.md exceeds limit".to_string(),
            ));
        }
        total_bytes = add_bounded(total_bytes, bytes.len(), MAX_SNAPSHOT_TOTAL_BYTES)?;
        append_tar_bytes(&mut builder, "DESIGN_DOC.md", bytes, 0o400)?;
        header_entries += 1;
    }

    for (prefix, entries) in [("repo", &input.repo_files), ("before", &input.before_files)] {
        for entry in entries {
            let clean = validate_relative_path(&entry.rel_path)?;
            if entry.content.len() > MAX_SNAPSHOT_FILE_BYTES {
                return Err(ArtifactError::ArchiveLimit(format!(
                    "{prefix}/{clean} exceeds {MAX_SNAPSHOT_FILE_BYTES} bytes"
                )));
            }
            let tar_path = format!("{prefix}/{clean}");
            if !seen.insert(tar_path.clone()) {
                continue;
            }
            if seen.len() + header_entries > MAX_SNAPSHOT_ENTRIES {
                return Err(ArtifactError::ArchiveLimit(format!(
                    "snapshot exceeds {MAX_SNAPSHOT_ENTRIES} entries"
                )));
            }
            total_bytes = add_bounded(total_bytes, entry.content.len(), MAX_SNAPSHOT_TOTAL_BYTES)?;
            append_tar_bytes(&mut builder, &tar_path, &entry.content, 0o400)?;
        }
    }

    let encoder = builder.into_inner()?;
    Ok(Bytes::from(encoder.finish()?))
}

/// Async wrapper for [`pack_repo_snapshot_tar_zst`].
pub async fn pack_repo_snapshot_tar_zst_async(
    input: RepoSnapshotInput,
) -> Result<Bytes, ArtifactError> {
    tokio::task::spawn_blocking(move || pack_repo_snapshot_tar_zst(&input)).await?
}

/// Extracts a full-repo `.tar.zst` archive into `dest_dir`, returning decoded `meta.json`.
pub fn extract_repo_snapshot(
    archive: &[u8],
    dest_dir: &Path,
) -> Result<RevisionSnapshotMeta, ArtifactError> {
    extract_repo_snapshot_with_limits(
        archive,
        dest_dir,
        &ArchiveLimits {
            max_entry_bytes: MAX_SNAPSHOT_METADATA_BYTES,
            max_total_bytes: MAX_SNAPSHOT_TOTAL_BYTES,
            max_entries: MAX_SNAPSHOT_ENTRIES,
        },
        MAX_SNAPSHOT_FILE_BYTES,
    )
}

fn extract_repo_snapshot_with_limits(
    archive: &[u8],
    dest_dir: &Path,
    limits: &ArchiveLimits,
    max_file_bytes: usize,
) -> Result<RevisionSnapshotMeta, ArtifactError> {
    let mut extractor = FastExtractor::new(dest_dir)?;
    let mut meta: Option<RevisionSnapshotMeta> = None;
    let mut seen = BTreeSet::new();
    visit_archive_entries(archive, limits, |entry| {
        if !seen.insert(entry.rel_path.clone()) {
            return Err(ArtifactError::InvalidPath(format!(
                "duplicate archive entry {:?}",
                entry.rel_path
            )));
        }
        if entry.rel_path == "meta.json" {
            let parsed: RevisionSnapshotMeta = serde_json::from_slice(&entry.bytes)?;
            meta = Some(parsed);
            extractor.write_new_validated(&entry.rel_path, &entry.bytes, 0o400)?;
            return Ok(());
        }
        if matches!(entry.rel_path.as_str(), "diff.patch" | "DESIGN_DOC.md") {
            extractor.write_new_validated(&entry.rel_path, &entry.bytes, 0o400)?;
            return Ok(());
        }
        if entry.rel_path.starts_with("repo/") || entry.rel_path.starts_with("before/") {
            if entry.bytes.len() > max_file_bytes {
                return Err(ArtifactError::ArchiveLimit(format!(
                    "snapshot file {:?} exceeds {max_file_bytes} bytes",
                    entry.rel_path
                )));
            }
            extractor.write_new_validated(&entry.rel_path, &entry.bytes, 0o400)?;
            return Ok(());
        }
        Err(ArtifactError::InvalidPath(format!(
            "unexpected snapshot entry {:?}",
            entry.rel_path
        )))
    })?;
    meta.ok_or_else(|| ArtifactError::InvalidPath("snapshot is missing meta.json".to_string()))
}

/// Async wrapper for [`extract_repo_snapshot`].
pub async fn extract_repo_snapshot_async(
    archive: Bytes,
    dest_dir: std::path::PathBuf,
) -> Result<RevisionSnapshotMeta, ArtifactError> {
    tokio::task::spawn_blocking(move || extract_repo_snapshot(&archive, &dest_dir)).await?
}

/// Packs all review skills and `manifest.json` into a single deterministic `.tar.zst` bundle.
pub fn pack_skills_bundle_tar_zst(skills: &[SkillBundleInput]) -> Result<Bytes, ArtifactError> {
    let mut manifest = SkillsBundleManifest {
        generated_at: None,
        skills: skills.iter().map(|s| s.meta.clone()).collect(),
    };
    manifest.skills.sort_by(|a, b| a.name.cmp(&b.name));

    let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
    let mut builder = Builder::new(encoder);
    let mut total_bytes = 0usize;
    let mut entry_count = 0usize;
    let mut seen_skills = BTreeSet::new();

    let manifest_bytes = serde_json::to_vec(&manifest)?;
    total_bytes = add_bounded(total_bytes, manifest_bytes.len(), MAX_BUNDLE_TOTAL_BYTES)?;
    entry_count += 1;
    append_tar_bytes(&mut builder, "manifest.json", &manifest_bytes, 0o400)?;

    for skill in skills {
        let name = validate_skill_name(&skill.meta.name)
            .map_err(|err| ArtifactError::InvalidPath(err.to_string()))?;
        if !seen_skills.insert(name.clone()) {
            return Err(ArtifactError::InvalidPath(format!(
                "duplicate skill {name:?} in bundle"
            )));
        }
        if skill.files.is_empty() || skill.files.len() > MAX_SKILL_FILES {
            return Err(ArtifactError::ArchiveLimit(format!(
                "skill {name:?} file count {} out of range",
                skill.files.len()
            )));
        }
        let mut seen_files = BTreeSet::new();
        let mut has_skill_md = false;
        let overlay = skill.meta.overlay_md.trim();
        for file in &skill.files {
            let rel = validate_relative_path(&file.rel_path)?;
            if !seen_files.insert(rel.clone()) {
                return Err(ArtifactError::InvalidPath(format!(
                    "duplicate file {name}/{rel} in bundle"
                )));
            }
            let data = if rel == SKILL_MAIN_FILE {
                has_skill_md = true;
                if !overlay.is_empty() {
                    let mut merged = file.content.clone();
                    merged.extend_from_slice(SKILL_OVERLAY_HEADING.as_bytes());
                    merged.extend_from_slice(overlay.as_bytes());
                    merged.push(b'\n');
                    merged
                } else {
                    file.content.clone()
                }
            } else {
                file.content.clone()
            };
            if data.len() > MAX_SKILL_FILE_BYTES {
                return Err(ArtifactError::ArchiveLimit(format!(
                    "skill file {name}/{rel} exceeds {MAX_SKILL_FILE_BYTES} bytes"
                )));
            }
            entry_count += 1;
            if entry_count > MAX_BUNDLE_ENTRIES {
                return Err(ArtifactError::ArchiveLimit(format!(
                    "skills bundle exceeds {MAX_BUNDLE_ENTRIES} entries"
                )));
            }
            total_bytes = add_bounded(total_bytes, data.len(), MAX_BUNDLE_TOTAL_BYTES)?;
            let mode = if file.executable { 0o500 } else { 0o400 };
            append_tar_bytes(&mut builder, &format!("{name}/{rel}"), &data, mode)?;
        }
        if !has_skill_md {
            return Err(ArtifactError::InvalidPath(format!(
                "skill {name:?} is missing SKILL.md"
            )));
        }
    }

    let encoder = builder.into_inner()?;
    Ok(Bytes::from(encoder.finish()?))
}

/// Async wrapper for [`pack_skills_bundle_tar_zst`].
pub async fn pack_skills_bundle_tar_zst_async(
    skills: Vec<SkillBundleInput>,
) -> Result<Bytes, ArtifactError> {
    tokio::task::spawn_blocking(move || pack_skills_bundle_tar_zst(&skills)).await?
}

/// Extracts `skills/bundle.tar.zst` into `dest_dir`, returning its [`SkillsBundleManifest`].
pub fn extract_skills_bundle(
    archive: &[u8],
    dest_dir: &Path,
) -> Result<SkillsBundleManifest, ArtifactError> {
    let mut extractor = FastExtractor::new(dest_dir)?;
    let limits = ArchiveLimits {
        max_entry_bytes: MAX_SKILL_FILE_BYTES,
        max_total_bytes: MAX_BUNDLE_TOTAL_BYTES,
        max_entries: MAX_BUNDLE_ENTRIES,
    };
    let mut manifest: Option<SkillsBundleManifest> = None;
    let mut seen = BTreeSet::new();
    visit_archive_entries(archive, &limits, |entry| {
        if !seen.insert(entry.rel_path.clone()) {
            return Err(ArtifactError::InvalidPath(format!(
                "duplicate archive entry {:?}",
                entry.rel_path
            )));
        }
        if entry.rel_path == "manifest.json" {
            let parsed: SkillsBundleManifest = serde_json::from_slice(&entry.bytes)?;
            for skill in &parsed.skills {
                validate_skill_name(&skill.name)
                    .map_err(|err| ArtifactError::InvalidPath(err.to_string()))?;
            }
            manifest = Some(parsed);
            extractor.write_new_validated(&entry.rel_path, &entry.bytes, 0o400)?;
            return Ok(());
        }
        let Some((skill_dir, _rest)) = entry.rel_path.split_once('/') else {
            return Err(ArtifactError::InvalidPath(format!(
                "unexpected root file {:?} in skills bundle",
                entry.rel_path
            )));
        };
        validate_skill_name(skill_dir)
            .map_err(|err| ArtifactError::InvalidPath(err.to_string()))?;
        let mode = if entry.executable { 0o500 } else { 0o400 };
        extractor.write_new_validated(&entry.rel_path, &entry.bytes, mode)?;
        Ok(())
    })?;
    manifest.ok_or_else(|| {
        ArtifactError::InvalidPath("skills bundle is missing manifest.json".to_string())
    })
}

/// Async wrapper for [`extract_skills_bundle`].
pub async fn extract_skills_bundle_async(
    archive: Bytes,
    dest_dir: std::path::PathBuf,
) -> Result<SkillsBundleManifest, ArtifactError> {
    tokio::task::spawn_blocking(move || extract_skills_bundle(&archive, &dest_dir)).await?
}

fn add_bounded(current: usize, add: usize, max_total: usize) -> Result<usize, ArtifactError> {
    let next = current.saturating_add(add);
    if next > max_total {
        return Err(ArtifactError::ArchiveLimit(format!(
            "archive exceeded {max_total} uncompressed bytes"
        )));
    }
    Ok(next)
}

fn append_tar_bytes<W: io::Write>(
    builder: &mut Builder<W>,
    path: &str,
    data: &[u8],
    mode: u32,
) -> Result<(), ArtifactError> {
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::Regular);
    header.set_size(data.len() as u64);
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_cksum();
    builder.append_data(&mut header, path, data)?;
    Ok(())
}

fn visit_archive_entries<F>(
    archive: &[u8],
    limits: &ArchiveLimits,
    mut on_entry: F,
) -> Result<(), ArtifactError>
where
    F: FnMut(ExtractedEntry) -> Result<(), ArtifactError>,
{
    let decoder = zstd::stream::Decoder::new(archive)?;
    let max_tar_bytes = (limits.max_total_bytes as u64)
        .saturating_add((limits.max_entries as u64).saturating_mul(TAR_BYTES_PER_ENTRY_SLACK))
        .saturating_add(TAR_TRAILER_SLACK_BYTES);
    let mut limited_tar = decoder.take(max_tar_bytes);
    let mut tar_reader = Archive::new(&mut limited_tar);

    let mut total_bytes = 0usize;
    let mut entry_count = 0usize;
    for entry_res in tar_reader.entries()? {
        let entry = entry_res?;
        let header = entry.header();
        let entry_type = header.entry_type();
        if entry_type == EntryType::Directory {
            continue;
        }
        if entry_type != EntryType::Regular {
            return Err(ArtifactError::InvalidPath(
                "archive contains disallowed non-regular entry".to_string(),
            ));
        }
        entry_count += 1;
        if entry_count > limits.max_entries {
            return Err(ArtifactError::ArchiveLimit(format!(
                "archive exceeds {} entries",
                limits.max_entries
            )));
        }
        let raw_path = entry
            .path()?
            .to_str()
            .ok_or_else(|| ArtifactError::InvalidPath("archive entry is not UTF-8".to_string()))?
            .to_string();
        let rel_path = validate_relative_path(&raw_path)?;
        let declared_size = header.size()?;
        if declared_size > limits.max_entry_bytes as u64 {
            return Err(ArtifactError::ArchiveLimit(format!(
                "archive entry {rel_path:?} exceeds {} bytes",
                limits.max_entry_bytes
            )));
        }
        let executable = (header.mode().unwrap_or(0) & 0o111) != 0;
        let reserve = usize::try_from(declared_size)
            .ok()
            .map(|size| size.min(limits.max_entry_bytes))
            .unwrap_or(0);
        let mut buf = Vec::with_capacity(reserve);
        entry
            .take(limits.max_entry_bytes as u64 + 1)
            .read_to_end(&mut buf)?;
        if buf.len() > limits.max_entry_bytes {
            return Err(ArtifactError::ArchiveLimit(format!(
                "archive entry {rel_path:?} exceeds {} bytes",
                limits.max_entry_bytes
            )));
        }
        total_bytes = add_bounded(total_bytes, buf.len(), limits.max_total_bytes)?;
        on_entry(ExtractedEntry {
            rel_path,
            executable,
            bytes: buf,
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn repo_snapshot_round_trips_and_rejects_unexpected_entries() {
        let input = RepoSnapshotInput {
            meta: RevisionSnapshotMeta {
                base_sha: "abc".to_string(),
                head_sha: "def".to_string(),
                tracked_file_count: 1,
                ..Default::default()
            },
            diff_patch: "--- a/src/lib.rs\n+++ b/src/lib.rs\n".to_string(),
            design_doc_md: "# Design\n".to_string(),
            repo_files: vec![SnapshotFileEntry {
                rel_path: "src/lib.rs".to_string(),
                content: b"pub fn ok() {}\n".to_vec(),
            }],
            before_files: vec![SnapshotFileEntry {
                rel_path: "src/lib.rs".to_string(),
                content: b"pub fn old() {}\n".to_vec(),
            }],
        };
        let packed = pack_repo_snapshot_tar_zst(&input).unwrap();
        let tmp = TempDir::new().unwrap();
        let meta = extract_repo_snapshot(&packed, tmp.path()).unwrap();
        assert_eq!(meta, input.meta);
        assert_eq!(
            fs::read_to_string(tmp.path().join("repo/src/lib.rs")).unwrap(),
            "pub fn ok() {}\n"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("before/src/lib.rs")).unwrap(),
            "pub fn old() {}\n"
        );
        assert!(
            fs::read_to_string(tmp.path().join("diff.patch"))
                .unwrap()
                .contains("+++ b/src/lib.rs")
        );

        let mut bad = input;
        bad.repo_files.push(SnapshotFileEntry {
            rel_path: "../escape.rs".to_string(),
            content: b"bad".to_vec(),
        });
        assert!(pack_repo_snapshot_tar_zst(&bad).is_err());
    }

    #[test]
    fn skills_bundle_round_trips_with_overlay() {
        let input = vec![SkillBundleInput {
            meta: SkillsBundleEntry {
                name: "rust-rules".to_string(),
                description: "Rust rules".to_string(),
                overlay_md: "Extra rule".to_string(),
                content_hash: "a".repeat(64),
                ..Default::default()
            },
            files: vec![ReviewSkillFilePayload {
                rel_path: "SKILL.md".to_string(),
                content: b"---\nname: rust-rules\ndescription: Rust rules\n---\n# Base".to_vec(),
                executable: false,
                sha256: String::new(),
            }],
        }];
        let packed = pack_skills_bundle_tar_zst(&input).unwrap();
        let tmp = TempDir::new().unwrap();
        let manifest = extract_skills_bundle(&packed, tmp.path()).unwrap();
        assert_eq!(manifest.skills.len(), 1);
        let skill_md = fs::read_to_string(tmp.path().join("rust-rules/SKILL.md")).unwrap();
        assert!(skill_md.contains("# Base"));
        assert!(skill_md.contains("Extra rule"));

        let oversized_overlay = vec![SkillBundleInput {
            meta: SkillsBundleEntry {
                name: "rust-rules".to_string(),
                overlay_md: "x".repeat(64),
                content_hash: "b".repeat(64),
                ..Default::default()
            },
            files: vec![ReviewSkillFilePayload {
                rel_path: "SKILL.md".to_string(),
                content: vec![b'a'; MAX_SKILL_FILE_BYTES],
                executable: false,
                sha256: String::new(),
            }],
        }];
        assert!(matches!(
            pack_skills_bundle_tar_zst(&oversized_overlay),
            Err(ArtifactError::ArchiveLimit(_))
        ));
    }

    struct RawTarEntry<'a> {
        path: &'a str,
        kind: EntryType,
        data: &'a [u8],
    }

    struct RawTarCase<'a> {
        name: &'a str,
        entries: Vec<RawTarEntry<'a>>,
    }

    fn build_raw_tar_zst(entries: &[RawTarEntry<'_>]) -> Vec<u8> {
        let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL).unwrap();
        let mut builder = Builder::new(encoder);
        for entry in entries {
            let mut header = Header::new_gnu();
            header.set_entry_type(entry.kind);
            header.set_mode(0o400);
            if matches!(entry.kind, EntryType::Symlink | EntryType::Link) {
                header.set_size(0);
                builder
                    .append_link(&mut header, entry.path, "/etc/passwd")
                    .unwrap();
            } else {
                header.set_size(entry.data.len() as u64);
                header.set_cksum();
                builder
                    .append_data(&mut header, entry.path, entry.data)
                    .unwrap();
            }
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extract_rejects_symlinks_hardlinks_duplicates_unexpected_paths_and_limits() {
        let valid_meta = serde_json::to_vec(&RevisionSnapshotMeta::default()).unwrap();
        let cases = [
            RawTarCase {
                name: "symlink",
                entries: vec![
                    RawTarEntry {
                        path: "meta.json",
                        kind: EntryType::Regular,
                        data: &valid_meta,
                    },
                    RawTarEntry {
                        path: "repo/link",
                        kind: EntryType::Symlink,
                        data: b"",
                    },
                ],
            },
            RawTarCase {
                name: "hardlink",
                entries: vec![
                    RawTarEntry {
                        path: "meta.json",
                        kind: EntryType::Regular,
                        data: &valid_meta,
                    },
                    RawTarEntry {
                        path: "repo/hard",
                        kind: EntryType::Link,
                        data: b"",
                    },
                ],
            },
            RawTarCase {
                name: "duplicate",
                entries: vec![
                    RawTarEntry {
                        path: "meta.json",
                        kind: EntryType::Regular,
                        data: &valid_meta,
                    },
                    RawTarEntry {
                        path: "repo/a.rs",
                        kind: EntryType::Regular,
                        data: b"1",
                    },
                    RawTarEntry {
                        path: "repo/a.rs",
                        kind: EntryType::Regular,
                        data: b"2",
                    },
                ],
            },
            RawTarCase {
                name: "unexpected_root_file",
                entries: vec![
                    RawTarEntry {
                        path: "meta.json",
                        kind: EntryType::Regular,
                        data: &valid_meta,
                    },
                    RawTarEntry {
                        path: "evil.txt",
                        kind: EntryType::Regular,
                        data: b"bad",
                    },
                ],
            },
            RawTarCase {
                name: "missing_meta",
                entries: vec![RawTarEntry {
                    path: "repo/a.rs",
                    kind: EntryType::Regular,
                    data: b"ok",
                }],
            },
        ];
        for case in &cases {
            let raw = build_raw_tar_zst(&case.entries);
            let tmp = TempDir::new().unwrap();
            let res = extract_repo_snapshot(&raw, tmp.path());
            assert!(
                matches!(res, Err(ArtifactError::InvalidPath(_))),
                "case {} expected InvalidPath, got {res:?}",
                case.name
            );
        }

        let no_manifest = build_raw_tar_zst(&[RawTarEntry {
            path: "s/SKILL.md",
            kind: EntryType::Regular,
            data: b"# x",
        }]);
        let tmp = TempDir::new().unwrap();
        assert!(matches!(
            extract_skills_bundle(&no_manifest, tmp.path()),
            Err(ArtifactError::InvalidPath(_))
        ));

        let valid_manifest = serde_json::to_vec(&SkillsBundleManifest {
            generated_at: None,
            skills: vec![SkillsBundleEntry {
                name: "rust-rules".to_string(),
                description: "d".to_string(),
                ..Default::default()
            }],
        })
        .unwrap();
        let dup_bundle = build_raw_tar_zst(&[
            RawTarEntry {
                path: "manifest.json",
                kind: EntryType::Regular,
                data: &valid_manifest,
            },
            RawTarEntry {
                path: "rust-rules/SKILL.md",
                kind: EntryType::Regular,
                data: b"# a",
            },
            RawTarEntry {
                path: "rust-rules/SKILL.md",
                kind: EntryType::Regular,
                data: b"# b",
            },
        ]);
        let tmp_dup = TempDir::new().unwrap();
        assert!(matches!(
            extract_skills_bundle(&dup_bundle, tmp_dup.path()),
            Err(ArtifactError::InvalidPath(_))
        ));

        let bad_manifest = serde_json::to_vec(&SkillsBundleManifest {
            generated_at: None,
            skills: vec![SkillsBundleEntry {
                name: "../../etc".to_string(),
                description: "d".to_string(),
                ..Default::default()
            }],
        })
        .unwrap();
        let bad_manifest_skill = build_raw_tar_zst(&[RawTarEntry {
            path: "manifest.json",
            kind: EntryType::Regular,
            data: &bad_manifest,
        }]);
        let tmp_bad_skill = TempDir::new().unwrap();
        assert!(matches!(
            extract_skills_bundle(&bad_manifest_skill, tmp_bad_skill.path()),
            Err(ArtifactError::InvalidPath(_))
        ));

        let big_entry = build_raw_tar_zst(&[
            RawTarEntry {
                path: "meta.json",
                kind: EntryType::Regular,
                data: &valid_meta,
            },
            RawTarEntry {
                path: "repo/a.rs",
                kind: EntryType::Regular,
                data: b"0123456789",
            },
        ]);
        let tight = ArchiveLimits {
            max_entry_bytes: 256,
            max_total_bytes: 256,
            max_entries: 10,
        };
        let tmp2 = TempDir::new().unwrap();
        assert!(matches!(
            extract_repo_snapshot_with_limits(&big_entry, tmp2.path(), &tight, 4),
            Err(ArtifactError::ArchiveLimit(_))
        ));

        // Trigger ArchiveLimits.max_entry_bytes directly (max_file_bytes kept larger).
        let big_diff = build_raw_tar_zst(&[
            RawTarEntry {
                path: "meta.json",
                kind: EntryType::Regular,
                data: &valid_meta,
            },
            RawTarEntry {
                path: "diff.patch",
                kind: EntryType::Regular,
                data: &[b'x'; 200],
            },
        ]);
        let entry_cap = ArchiveLimits {
            max_entry_bytes: 180,
            max_total_bytes: 1024,
            max_entries: 10,
        };
        let tmp_entry_cap = TempDir::new().unwrap();
        assert!(matches!(
            extract_repo_snapshot_with_limits(&big_diff, tmp_entry_cap.path(), &entry_cap, 1024),
            Err(ArtifactError::ArchiveLimit(_))
        ));

        // Trigger ArchiveLimits.max_total_bytes across multiple small entries.
        let multi_entries = build_raw_tar_zst(&[
            RawTarEntry {
                path: "meta.json",
                kind: EntryType::Regular,
                data: &valid_meta,
            },
            RawTarEntry {
                path: "repo/a.rs",
                kind: EntryType::Regular,
                data: &[b'a'; 120],
            },
            RawTarEntry {
                path: "repo/b.rs",
                kind: EntryType::Regular,
                data: &[b'b'; 120],
            },
        ]);
        let total_cap = ArchiveLimits {
            max_entry_bytes: 256,
            max_total_bytes: valid_meta.len() + 180,
            max_entries: 10,
        };
        let tmp_total_cap = TempDir::new().unwrap();
        assert!(matches!(
            extract_repo_snapshot_with_limits(
                &multi_entries,
                tmp_total_cap.path(),
                &total_cap,
                256
            ),
            Err(ArtifactError::ArchiveLimit(_))
        ));

        let too_many = ArchiveLimits {
            max_entry_bytes: 256,
            max_total_bytes: 256,
            max_entries: 1,
        };
        let tmp3 = TempDir::new().unwrap();
        assert!(matches!(
            extract_repo_snapshot_with_limits(&big_entry, tmp3.path(), &too_many, 64),
            Err(ArtifactError::ArchiveLimit(_))
        ));
    }
}
