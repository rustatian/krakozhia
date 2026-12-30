//! Safe `tar.zst` packing and extraction for full-repo snapshots and the single skills bundle.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use krakozhia_protocol::review::RevisionSnapshotMeta;
use krakozhia_protocol::skill::{
    GLOBAL_RULES_FILE, MAX_GLOBAL_RULES_BYTES, MAX_SKILL_FILE_BYTES, MAX_SKILL_FILES,
    ReviewSkillFilePayload, SKILL_MAIN_FILE, SkillsBundleEntry, SkillsBundleManifest,
    is_review_lockfile, is_untrusted_agent_config_path, validate_global_rules, validate_skill_name,
};
use tar::{Archive, Builder, EntryType, Header};

use crate::error::ArtifactError;
use crate::fs::{
    FastExtractor, absolutize, create_dir_all_private, validate_relative_path, write_file_unsynced,
};

/// Maximum byte size for a repository or `before/` file inside a snapshot (256 KiB).
pub const MAX_SNAPSHOT_FILE_BYTES: usize = 256 * 1024;
const MAX_SNAPSHOT_LOCKFILE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum byte size for `diff.patch` or `meta.json` inside a snapshot (16 MiB).
pub const MAX_SNAPSHOT_METADATA_BYTES: usize = 16 * 1024 * 1024;
/// Maximum uncompressed total byte size for one repository snapshot (96 MiB).
pub const MAX_SNAPSHOT_TOTAL_BYTES: usize = 96 * 1024 * 1024;
/// Maximum entry count inside one repository snapshot.
pub const MAX_SNAPSHOT_ENTRIES: usize = 30_000;

/// Returns the maximum snapshot byte limit allowed for `repo/<rel_path>`.
pub fn snapshot_file_size_limit(rel_path: &str) -> usize {
    if is_review_lockfile(rel_path) {
        MAX_SNAPSHOT_LOCKFILE_BYTES
    } else {
        MAX_SNAPSHOT_FILE_BYTES
    }
}

const MAX_BUNDLE_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_BUNDLE_ENTRIES: usize = 10_000;

const ZSTD_LEVEL: i32 = 3;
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
    /// Unified branch diff written to `diff.patch`.
    pub diff_patch: String,
    /// Optional unified delta diff (`prior_head_sha..head_sha`) written to `delta.patch`.
    pub delta_patch: Option<String>,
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

fn validate_snapshot_file_entry(
    tar_path: &str,
    rel_path: &str,
    allow_lockfile_cap: bool,
    byte_len: usize,
    max_file_bytes: usize,
    max_lockfile_bytes: usize,
) -> Result<(), ArtifactError> {
    if is_untrusted_agent_config_path(rel_path) {
        return Err(ArtifactError::InvalidPath(format!(
            "untrusted agent config path {tar_path:?} is forbidden in snapshots"
        )));
    }
    let limit = if allow_lockfile_cap && is_review_lockfile(rel_path) {
        max_lockfile_bytes
    } else {
        max_file_bytes
    };
    if byte_len > limit {
        return Err(ArtifactError::ArchiveLimit(format!(
            "snapshot file {tar_path:?} exceeds {limit} bytes"
        )));
    }
    Ok(())
}

/// Packs a full-repo snapshot (`meta.json`, `diff.patch`, optional `delta.patch`, `repo/`, `before/`) into `.tar.zst`.
pub fn pack_repo_snapshot_tar_zst(input: &RepoSnapshotInput) -> Result<Bytes, ArtifactError> {
    pack_repo_snapshot_tar_zst_with_limits(
        input,
        MAX_SNAPSHOT_FILE_BYTES,
        MAX_SNAPSHOT_LOCKFILE_BYTES,
    )
}

fn pack_repo_snapshot_tar_zst_with_limits(
    input: &RepoSnapshotInput,
    max_file_bytes: usize,
    max_lockfile_bytes: usize,
) -> Result<Bytes, ArtifactError> {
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

    let mut header_entries: usize = 2;
    if let Some(delta_patch) = input.delta_patch.as_deref()
        && !delta_patch.is_empty()
    {
        let delta_bytes = delta_patch.as_bytes();
        if delta_bytes.len() > MAX_SNAPSHOT_METADATA_BYTES {
            return Err(ArtifactError::ArchiveLimit(
                "delta.patch exceeds limit".to_string(),
            ));
        }
        total_bytes = add_bounded(total_bytes, delta_bytes.len(), MAX_SNAPSHOT_TOTAL_BYTES)?;
        append_tar_bytes(&mut builder, "delta.patch", delta_bytes, 0o400)?;
        header_entries += 1;
    }

    for (prefix, entries) in [("repo", &input.repo_files), ("before", &input.before_files)] {
        for entry in entries {
            let clean = validate_relative_path(&entry.rel_path)?;
            let tar_path = format!("{prefix}/{clean}");
            validate_snapshot_file_entry(
                &tar_path,
                &clean,
                prefix == "repo",
                entry.content.len(),
                max_file_bytes,
                max_lockfile_bytes,
            )?;
            if seen.contains(&tar_path) {
                continue;
            }
            if seen.len() + 1 + header_entries > MAX_SNAPSHOT_ENTRIES {
                return Err(ArtifactError::ArchiveLimit(format!(
                    "snapshot exceeds {MAX_SNAPSHOT_ENTRIES} entries"
                )));
            }
            total_bytes = add_bounded(total_bytes, entry.content.len(), MAX_SNAPSHOT_TOTAL_BYTES)?;
            append_tar_bytes(&mut builder, &tar_path, &entry.content, 0o400)?;
            seen.insert(tar_path);
        }
    }

    let encoder = builder.into_inner()?;
    Ok(Bytes::from(encoder.finish()?))
}

/// Packs a repository snapshot on a blocking worker thread.
pub async fn pack_repo_snapshot_tar_zst_async(
    input: RepoSnapshotInput,
) -> Result<Bytes, ArtifactError> {
    tokio::task::spawn_blocking(move || pack_repo_snapshot_tar_zst(&input)).await?
}

fn extract_repo_snapshot(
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
        MAX_SNAPSHOT_LOCKFILE_BYTES,
    )
}

fn extract_repo_snapshot_with_limits(
    archive: &[u8],
    dest_dir: &Path,
    limits: &ArchiveLimits,
    max_file_bytes: usize,
    max_lockfile_bytes: usize,
) -> Result<RevisionSnapshotMeta, ArtifactError> {
    let mut extractor = FastExtractor::new(dest_dir)?;
    let mut meta: Option<RevisionSnapshotMeta> = None;
    let mut seen = BTreeSet::new();
    visit_archive_entries(archive, limits, |entry| {
        if seen.contains(&entry.rel_path) {
            return Err(ArtifactError::InvalidPath(format!(
                "duplicate archive entry {:?}",
                entry.rel_path
            )));
        }
        match entry.rel_path.as_str() {
            "meta.json" => {
                let parsed: RevisionSnapshotMeta = serde_json::from_slice(&entry.bytes)?;
                meta = Some(parsed);
            }
            "diff.patch" | "delta.patch" => {}
            path if path.starts_with("repo/") || path.starts_with("before/") => {
                let (inner, allow_lockfile_cap) = if let Some(inner) = path.strip_prefix("repo/") {
                    (inner, true)
                } else {
                    (path.strip_prefix("before/").unwrap_or(path), false)
                };
                validate_snapshot_file_entry(
                    path,
                    inner,
                    allow_lockfile_cap,
                    entry.bytes.len(),
                    max_file_bytes,
                    max_lockfile_bytes,
                )?;
            }
            _ => {
                return Err(ArtifactError::InvalidPath(format!(
                    "unexpected snapshot entry {:?}",
                    entry.rel_path
                )));
            }
        }
        extractor.write_new_validated(&entry.rel_path, &entry.bytes, 0o400)?;
        seen.insert(entry.rel_path);
        Ok(())
    })?;
    meta.ok_or_else(|| ArtifactError::InvalidPath("snapshot is missing meta.json".to_string()))
}

/// Result of incrementally syncing a snapshot's `repo/` tree into a writable directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncedRepoSnapshot {
    /// Snapshot metadata loaded from `meta.json`.
    pub meta: RevisionSnapshotMeta,
    /// Full set of repository-relative files managed by the synced snapshot.
    pub managed_files: BTreeSet<String>,
    /// Files newly created during this sync.
    pub created_paths: Vec<String>,
    /// Existing files whose contents changed and were rewritten during this sync.
    pub modified_paths: Vec<String>,
    /// Previously managed files deleted because they are absent from the new snapshot.
    pub deleted_paths: Vec<String>,
}

/// Extracts a repository `.tar.zst` archive into `dest_dir` on a blocking worker thread.
pub async fn extract_repo_snapshot_async(
    archive: Bytes,
    dest_dir: std::path::PathBuf,
) -> Result<RevisionSnapshotMeta, ArtifactError> {
    tokio::task::spawn_blocking(move || extract_repo_snapshot(&archive, &dest_dir)).await?
}

/// Incrementally syncs only the `repo/` entries of a validated snapshot into writable `repo_dir`.
///
/// The full archive is validated before any filesystem mutation so corrupt snapshots leave `repo_dir` intact.
pub async fn sync_repo_snapshot_async(
    archive: Bytes,
    repo_dir: std::path::PathBuf,
    previous_managed_files: BTreeSet<String>,
) -> Result<SyncedRepoSnapshot, ArtifactError> {
    let limits = ArchiveLimits {
        max_entry_bytes: MAX_SNAPSHOT_METADATA_BYTES,
        max_total_bytes: MAX_SNAPSHOT_TOTAL_BYTES,
        max_entries: MAX_SNAPSHOT_ENTRIES,
    };
    tokio::task::spawn_blocking(move || {
        sync_repo_snapshot_with_limits(
            &archive,
            &repo_dir,
            &previous_managed_files,
            &limits,
            MAX_SNAPSHOT_FILE_BYTES,
            MAX_SNAPSHOT_LOCKFILE_BYTES,
        )
    })
    .await?
}

fn sync_repo_snapshot_with_limits(
    archive: &[u8],
    repo_dir: &Path,
    previous_managed_files: &BTreeSet<String>,
    limits: &ArchiveLimits,
    max_file_bytes: usize,
    max_lockfile_bytes: usize,
) -> Result<SyncedRepoSnapshot, ArtifactError> {
    // Pass 1: validate the entire archive while storing only repo/ paths (O(paths) RAM).
    let mut meta: Option<RevisionSnapshotMeta> = None;
    let mut seen = BTreeSet::new();
    let mut repo_paths = BTreeSet::new();

    visit_archive_entries(archive, limits, |entry| {
        if seen.contains(&entry.rel_path) {
            return Err(ArtifactError::InvalidPath(format!(
                "duplicate archive entry {:?}",
                entry.rel_path
            )));
        }
        match entry.rel_path.as_str() {
            "meta.json" => {
                let parsed: RevisionSnapshotMeta = serde_json::from_slice(&entry.bytes)?;
                meta = Some(parsed);
            }
            "diff.patch" | "delta.patch" => {}
            path if path.starts_with("repo/") => {
                let inner = path.strip_prefix("repo/").unwrap_or(path);
                validate_snapshot_file_entry(
                    path,
                    inner,
                    true,
                    entry.bytes.len(),
                    max_file_bytes,
                    max_lockfile_bytes,
                )?;
                repo_paths.insert(inner.to_string());
            }
            path if path.starts_with("before/") => {
                let inner = path.strip_prefix("before/").unwrap_or(path);
                validate_snapshot_file_entry(
                    path,
                    inner,
                    false,
                    entry.bytes.len(),
                    max_file_bytes,
                    max_lockfile_bytes,
                )?;
            }
            _ => {
                return Err(ArtifactError::InvalidPath(format!(
                    "unexpected snapshot entry {:?}",
                    entry.rel_path
                )));
            }
        }
        seen.insert(entry.rel_path);
        Ok(())
    })?;

    let meta = meta
        .ok_or_else(|| ArtifactError::InvalidPath("snapshot is missing meta.json".to_string()))?;

    create_dir_all_private(repo_dir)?;
    let abs_root = absolutize(repo_dir)?;
    let mut delete_set = BTreeSet::new();
    for old_rel in previous_managed_files {
        let clean = validate_relative_path(old_rel)?;
        if !repo_paths.contains(&clean) {
            delete_set.insert(clean);
        }
    }

    // Pre-validate all delete and write targets against cached non-symlink parent dirs.
    let mut verified_dirs = HashSet::new();
    verified_dirs.insert(abs_root.clone());
    let mut replaceable_dirs = Vec::new();
    let mut delete_targets = Vec::with_capacity(delete_set.len());
    for old_rel in &delete_set {
        let target = verify_sync_path(
            &abs_root,
            old_rel,
            &delete_set,
            &mut verified_dirs,
            &mut replaceable_dirs,
            true,
        )?;
        delete_targets.push((old_rel.clone(), target));
    }
    for rel_path in &repo_paths {
        let _ = verify_sync_path(
            &abs_root,
            rel_path,
            &delete_set,
            &mut verified_dirs,
            &mut replaceable_dirs,
            false,
        )?;
    }

    let mut deleted_paths = Vec::new();
    for (old_rel, target) in delete_targets {
        match fs::remove_file(&target) {
            Ok(()) => {
                deleted_paths.push(old_rel);
                prune_empty_parents(&target, &abs_root);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    for dir in replaceable_dirs {
        match fs::remove_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }

    // Pass 2: stream validated repo/ entries one file at a time (O(single file) RAM).
    let mut created_dirs = HashSet::new();
    created_dirs.insert(abs_root.clone());
    let mut created_paths = Vec::new();
    let mut modified_paths = Vec::new();
    visit_archive_entries(archive, limits, |entry| {
        let Some(inner) = entry.rel_path.strip_prefix("repo/") else {
            return Ok(());
        };
        let target = abs_root.join(inner);
        let is_new = match fs::symlink_metadata(&target) {
            Ok(metadata) => {
                if !metadata.file_type().is_file() {
                    return Err(ArtifactError::InvalidPath(format!(
                        "snapshot target {inner:?} is not a regular file"
                    )));
                }
                if metadata.len() == entry.bytes.len() as u64
                    && fs::read(&target).is_ok_and(|existing| existing == entry.bytes)
                {
                    return Ok(());
                }
                false
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => true,
            Err(err) => return Err(err.into()),
        };
        if let Some(parent) = target.parent()
            && !created_dirs.contains(parent)
        {
            ensure_sync_parent_dirs(&abs_root, parent, &mut created_dirs)?;
        }
        write_file_unsynced(&target, &entry.bytes, 0o600, is_new)?;
        if is_new {
            created_paths.push(inner.to_string());
        } else {
            modified_paths.push(inner.to_string());
        }
        Ok(())
    })?;

    created_paths.sort();
    modified_paths.sort();
    Ok(SyncedRepoSnapshot {
        meta,
        managed_files: repo_paths,
        created_paths,
        modified_paths,
        deleted_paths,
    })
}

fn verify_sync_path(
    abs_root: &Path,
    rel_path: &str,
    delete_set: &BTreeSet<String>,
    verified_dirs: &mut HashSet<PathBuf>,
    replaceable_dirs: &mut Vec<PathBuf>,
    for_delete: bool,
) -> Result<PathBuf, ArtifactError> {
    let mut current = abs_root.to_path_buf();
    let mut ancestor_rel = String::new();
    let mut segments = rel_path.split('/').peekable();

    while let Some(seg) = segments.next() {
        let is_last = segments.peek().is_none();
        current.push(seg);
        if !ancestor_rel.is_empty() {
            ancestor_rel.push('/');
        }
        ancestor_rel.push_str(seg);

        if !is_last && verified_dirs.contains(&current) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                let ft = meta.file_type();
                if ft.is_symlink() {
                    return Err(ArtifactError::InvalidPath(format!(
                        "path {rel_path:?} traverses a symlink"
                    )));
                }
                if is_last {
                    if ft.is_dir() {
                        if for_delete {
                            return Err(ArtifactError::InvalidPath(format!(
                                "delete target {rel_path:?} is a directory"
                            )));
                        }
                        verify_replaceable_dir(
                            &current,
                            &ancestor_rel,
                            delete_set,
                            replaceable_dirs,
                        )?;
                    } else if !ft.is_file() {
                        return Err(ArtifactError::InvalidPath(format!(
                            "snapshot target {rel_path:?} is not a regular file"
                        )));
                    }
                } else if ft.is_dir() {
                    verified_dirs.insert(current.clone());
                } else if !for_delete && ft.is_file() && delete_set.contains(&ancestor_rel) {
                    // Valid file-to-directory replacement scheduled in delete_set.
                    return Ok(abs_root.join(rel_path));
                } else {
                    return Err(ArtifactError::InvalidPath(format!(
                        "path {rel_path:?} traverses a non-directory"
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(abs_root.join(rel_path));
            }
            Err(err) if !for_delete && err.kind() == io::ErrorKind::NotADirectory => {
                return Err(ArtifactError::InvalidPath(format!(
                    "path {rel_path:?} traverses a non-directory"
                )));
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(current)
}

fn verify_replaceable_dir(
    dir: &Path,
    rel_prefix: &str,
    delete_set: &BTreeSet<String>,
    replaceable_dirs: &mut Vec<PathBuf>,
) -> Result<(), ArtifactError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err(ArtifactError::InvalidPath(format!(
                "non-UTF-8 entry under {rel_prefix:?}"
            )));
        };
        let child_rel = format!("{rel_prefix}/{name_str}");
        let child_path = entry.path();
        let ft = fs::symlink_metadata(&child_path)?.file_type();
        if ft.is_symlink() {
            return Err(ArtifactError::InvalidPath(format!(
                "directory {rel_prefix:?} contains symlink {child_rel:?}"
            )));
        }
        if ft.is_dir() {
            verify_replaceable_dir(&child_path, &child_rel, delete_set, replaceable_dirs)?;
        } else if !ft.is_file() || !delete_set.contains(&child_rel) {
            return Err(ArtifactError::InvalidPath(format!(
                "snapshot target {rel_prefix:?} collides with existing entry {child_rel:?}"
            )));
        }
    }
    replaceable_dirs.push(dir.to_path_buf());
    Ok(())
}

fn ensure_sync_parent_dirs(
    abs_root: &Path,
    parent: &Path,
    created_dirs: &mut HashSet<PathBuf>,
) -> Result<(), ArtifactError> {
    let rel_parent = parent
        .strip_prefix(abs_root)
        .map_err(|_| ArtifactError::InvalidPath("snapshot path escapes repo_dir".to_string()))?;
    let mut current = abs_root.to_path_buf();
    for comp in rel_parent.components() {
        current.push(comp);
        if created_dirs.contains(&current) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if !meta.file_type().is_dir() {
                    return Err(ArtifactError::InvalidPath(
                        "snapshot parent is not a directory".to_string(),
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                create_dir_all_private(&current)?;
            }
            Err(err) => return Err(err.into()),
        }
        created_dirs.insert(current.clone());
    }
    Ok(())
}

fn prune_empty_parents(file_path: &Path, stop_root: &Path) {
    let mut current = file_path.parent();
    while let Some(dir) = current {
        if dir == stop_root {
            break;
        }
        match fs::remove_dir(dir) {
            Ok(()) => current = dir.parent(),
            Err(_) => break,
        }
    }
}

/// Packs all review skills, `manifest.json`, and optional `GLOBAL_RULES.md` into a `.tar.zst` bundle.
pub fn pack_skills_bundle_tar_zst(
    skills: &[SkillBundleInput],
    global_rules: Option<&[u8]>,
) -> Result<Bytes, ArtifactError> {
    let mut manifest = SkillsBundleManifest {
        skills: skills.iter().map(|s| s.meta.clone()).collect(),
    };
    manifest.skills.sort_by(|a, b| a.name.cmp(&b.name));

    let encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
    let mut builder = Builder::new(encoder);
    let mut total_bytes = 0usize;
    let mut entry_count = 0usize;
    let mut seen_skills = BTreeSet::new();

    let manifest_bytes = serde_json::to_vec(&manifest)?;
    if manifest_bytes.len() > MAX_SKILL_FILE_BYTES {
        return Err(ArtifactError::ArchiveLimit(format!(
            "skills bundle manifest.json exceeds {} bytes",
            MAX_SKILL_FILE_BYTES
        )));
    }
    total_bytes = add_bounded(total_bytes, manifest_bytes.len(), MAX_BUNDLE_TOTAL_BYTES)?;
    entry_count += 1;
    append_tar_bytes(&mut builder, "manifest.json", &manifest_bytes, 0o400)?;

    if let Some(rules_bytes) = global_rules {
        validate_global_rules_entry(rules_bytes)?;
        total_bytes = add_bounded(total_bytes, rules_bytes.len(), MAX_BUNDLE_TOTAL_BYTES)?;
        entry_count += 1;
        append_tar_bytes(&mut builder, GLOBAL_RULES_FILE, rules_bytes, 0o400)?;
    }

    for skill in skills {
        let name = validate_skill_name(&skill.meta.name)
            .map_err(|err| ArtifactError::InvalidPath(err.to_string()))?;
        if seen_skills.contains(&name) {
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
        for file in &skill.files {
            let rel = validate_relative_path(&file.rel_path)?;
            if seen_files.contains(&rel) {
                return Err(ArtifactError::InvalidPath(format!(
                    "duplicate file {name}/{rel} in bundle"
                )));
            }
            if rel == SKILL_MAIN_FILE {
                has_skill_md = true;
            }
            let data: &[u8] = &file.content;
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
            append_tar_bytes(&mut builder, &format!("{name}/{rel}"), data, mode)?;
            seen_files.insert(rel);
        }
        if !has_skill_md {
            return Err(ArtifactError::InvalidPath(format!(
                "skill {name:?} is missing SKILL.md"
            )));
        }
        seen_skills.insert(name);
    }

    let encoder = builder.into_inner()?;
    Ok(Bytes::from(encoder.finish()?))
}

/// Extracts `skills/bundle.tar.zst` into `dest_dir` and returns its manifest.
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
        if seen.contains(&entry.rel_path) {
            return Err(ArtifactError::InvalidPath(format!(
                "duplicate archive entry {:?}",
                entry.rel_path
            )));
        }
        let mode = match entry.rel_path.as_str() {
            "manifest.json" => {
                let parsed: SkillsBundleManifest = serde_json::from_slice(&entry.bytes)?;
                for skill in &parsed.skills {
                    validate_skill_name(&skill.name)
                        .map_err(|err| ArtifactError::InvalidPath(err.to_string()))?;
                }
                manifest = Some(parsed);
                0o400
            }
            GLOBAL_RULES_FILE => {
                validate_global_rules_entry(&entry.bytes)?;
                0o400
            }
            rel_path => {
                let Some((skill_dir, _rest)) = rel_path.split_once('/') else {
                    return Err(ArtifactError::InvalidPath(format!(
                        "unexpected root file {:?} in skills bundle",
                        rel_path
                    )));
                };
                validate_skill_name(skill_dir)
                    .map_err(|err| ArtifactError::InvalidPath(err.to_string()))?;
                if entry.executable { 0o500 } else { 0o400 }
            }
        };
        extractor.write_new_validated(&entry.rel_path, &entry.bytes, mode)?;
        seen.insert(entry.rel_path);
        Ok(())
    })?;
    manifest.ok_or_else(|| {
        ArtifactError::InvalidPath("skills bundle is missing manifest.json".to_string())
    })
}

fn validate_global_rules_entry(raw: &[u8]) -> Result<(), ArtifactError> {
    if raw.len() > MAX_GLOBAL_RULES_BYTES {
        return Err(ArtifactError::ArchiveLimit(format!(
            "{GLOBAL_RULES_FILE} exceeds {MAX_GLOBAL_RULES_BYTES} bytes"
        )));
    }
    validate_global_rules(raw).map_err(|err| ArtifactError::InvalidPath(err.to_string()))?;
    Ok(())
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
        let rel_path = {
            let path = entry.path()?;
            let raw = path.to_str().ok_or_else(|| {
                ArtifactError::InvalidPath("archive entry is not UTF-8".to_string())
            })?;
            validate_relative_path(raw)?
        };
        let declared_size = header.size()?;
        if declared_size > limits.max_entry_bytes as u64 {
            return Err(ArtifactError::ArchiveLimit(format!(
                "archive entry {rel_path:?} exceeds {} bytes",
                limits.max_entry_bytes
            )));
        }
        let executable = (header.mode().unwrap_or(0) & 0o111) != 0;
        let reserve =
            usize::try_from(declared_size).map_or(0, |size| size.min(limits.max_entry_bytes));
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
            delta_patch: Some("--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n".to_string()),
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
        assert!(
            fs::read_to_string(tmp.path().join("delta.patch"))
                .unwrap()
                .contains("@@ -1 +1 @@")
        );

        let no_delta = RepoSnapshotInput {
            delta_patch: None,
            ..input.clone()
        };
        let packed_no_delta = pack_repo_snapshot_tar_zst(&no_delta).unwrap();
        let tmp_no_delta = TempDir::new().unwrap();
        extract_repo_snapshot(&packed_no_delta, tmp_no_delta.path()).unwrap();
        assert!(!tmp_no_delta.path().join("delta.patch").exists());

        let mut bad = input;
        bad.repo_files.push(SnapshotFileEntry {
            rel_path: "../escape.rs".to_string(),
            content: b"bad".to_vec(),
        });
        assert!(pack_repo_snapshot_tar_zst(&bad).is_err());
    }

    #[test]
    fn skills_bundle_round_trips_and_enforces_limits() {
        let input = vec![SkillBundleInput {
            meta: SkillsBundleEntry {
                name: "rust-rules".to_string(),
                description: "Rust rules".to_string(),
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
        let packed = pack_skills_bundle_tar_zst(&input, Some(b"# Global Rules\n")).unwrap();
        let tmp = TempDir::new().unwrap();
        let manifest = extract_skills_bundle(&packed, tmp.path()).unwrap();
        assert_eq!(manifest.skills.len(), 1);
        let skill_md = fs::read_to_string(tmp.path().join("rust-rules/SKILL.md")).unwrap();
        assert!(skill_md.contains("# Base"));
        assert_eq!(
            fs::read_to_string(tmp.path().join(GLOBAL_RULES_FILE)).unwrap(),
            "# Global Rules\n"
        );

        let oversized_rules = vec![b'r'; MAX_GLOBAL_RULES_BYTES + 1];
        assert!(matches!(
            pack_skills_bundle_tar_zst(&input, Some(&oversized_rules)),
            Err(ArtifactError::ArchiveLimit(_))
        ));
        assert!(matches!(
            pack_skills_bundle_tar_zst(&input, Some(&[0xff, 0xfe])),
            Err(ArtifactError::InvalidPath(_))
        ));

        let oversized_skill = vec![SkillBundleInput {
            meta: SkillsBundleEntry {
                name: "rust-rules".to_string(),
                content_hash: "b".repeat(64),
                ..Default::default()
            },
            files: vec![ReviewSkillFilePayload {
                rel_path: "SKILL.md".to_string(),
                content: vec![b'a'; MAX_SKILL_FILE_BYTES + 1],
                executable: false,
                sha256: String::new(),
            }],
        }];
        assert!(matches!(
            pack_skills_bundle_tar_zst(&oversized_skill, None),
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

        let other_root = build_raw_tar_zst(&[
            RawTarEntry {
                path: "manifest.json",
                kind: EntryType::Regular,
                data: &valid_manifest,
            },
            RawTarEntry {
                path: "OTHER.md",
                kind: EntryType::Regular,
                data: b"# nope",
            },
        ]);
        let tmp_other = TempDir::new().unwrap();
        assert!(matches!(
            extract_skills_bundle(&other_root, tmp_other.path()),
            Err(ArtifactError::InvalidPath(_))
        ));

        let oversized_extracted_rules = vec![b'x'; MAX_GLOBAL_RULES_BYTES + 1];
        let big_rules_bundle = build_raw_tar_zst(&[
            RawTarEntry {
                path: "manifest.json",
                kind: EntryType::Regular,
                data: &valid_manifest,
            },
            RawTarEntry {
                path: GLOBAL_RULES_FILE,
                kind: EntryType::Regular,
                data: &oversized_extracted_rules,
            },
        ]);
        let tmp_big_rules = TempDir::new().unwrap();
        assert!(matches!(
            extract_skills_bundle(&big_rules_bundle, tmp_big_rules.path()),
            Err(ArtifactError::ArchiveLimit(_))
        ));

        let bad_utf8_rules_bundle = build_raw_tar_zst(&[
            RawTarEntry {
                path: "manifest.json",
                kind: EntryType::Regular,
                data: &valid_manifest,
            },
            RawTarEntry {
                path: GLOBAL_RULES_FILE,
                kind: EntryType::Regular,
                data: &[0xff, 0xfe],
            },
        ]);
        let tmp_utf8_rules = TempDir::new().unwrap();
        assert!(matches!(
            extract_skills_bundle(&bad_utf8_rules_bundle, tmp_utf8_rules.path()),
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
            extract_repo_snapshot_with_limits(&big_entry, tmp2.path(), &tight, 4, 4),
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
            extract_repo_snapshot_with_limits(
                &big_diff,
                tmp_entry_cap.path(),
                &entry_cap,
                1024,
                1024
            ),
            Err(ArtifactError::ArchiveLimit(_))
        ));

        let big_delta = build_raw_tar_zst(&[
            RawTarEntry {
                path: "meta.json",
                kind: EntryType::Regular,
                data: &valid_meta,
            },
            RawTarEntry {
                path: "delta.patch",
                kind: EntryType::Regular,
                data: &[b'y'; 200],
            },
        ]);
        let tmp_delta_cap = TempDir::new().unwrap();
        assert!(matches!(
            extract_repo_snapshot_with_limits(
                &big_delta,
                tmp_delta_cap.path(),
                &entry_cap,
                1024,
                1024
            ),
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
                256,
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
            extract_repo_snapshot_with_limits(&big_entry, tmp3.path(), &too_many, 64, 64),
            Err(ArtifactError::ArchiveLimit(_))
        ));
    }

    #[test]
    fn snapshot_enforces_lockfile_cap_and_rejects_untrusted_agent_configs() {
        assert_eq!(
            snapshot_file_size_limit("Cargo.lock"),
            MAX_SNAPSHOT_LOCKFILE_BYTES
        );
        assert_eq!(
            snapshot_file_size_limit("src/lib.rs"),
            MAX_SNAPSHOT_FILE_BYTES
        );

        let lockfile_bytes = vec![b'l'; 100];
        let allowed_input = RepoSnapshotInput {
            repo_files: vec![
                SnapshotFileEntry {
                    rel_path: "Cargo.lock".to_string(),
                    content: lockfile_bytes.clone(),
                },
                SnapshotFileEntry {
                    rel_path: ".agents/skills/demo/SKILL.md".to_string(),
                    content: b"# ok\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "AGENTS.md".to_string(),
                    content: b"# rules\n".to_vec(),
                },
            ],
            ..Default::default()
        };
        let packed = pack_repo_snapshot_tar_zst_with_limits(&allowed_input, 50, 120)
            .expect("pack lockfile within lockfile limit");
        let extracted = TempDir::new().unwrap();
        let limits = ArchiveLimits {
            max_entry_bytes: 1024,
            max_total_bytes: 1024,
            max_entries: 10,
        };
        extract_repo_snapshot_with_limits(&packed, extracted.path(), &limits, 50, 120)
            .expect("extract lockfile within lockfile limit");
        assert_eq!(
            std::fs::read(extracted.path().join("repo/Cargo.lock")).unwrap(),
            lockfile_bytes
        );

        let before_large_lock = RepoSnapshotInput {
            before_files: vec![SnapshotFileEntry {
                rel_path: "Cargo.lock".to_string(),
                content: lockfile_bytes.clone(),
            }],
            ..Default::default()
        };
        assert!(matches!(
            pack_repo_snapshot_tar_zst_with_limits(&before_large_lock, 50, 120),
            Err(ArtifactError::ArchiveLimit(_))
        ));

        let repo_huge_lock = RepoSnapshotInput {
            repo_files: vec![SnapshotFileEntry {
                rel_path: "Cargo.lock".to_string(),
                content: lockfile_bytes.clone(),
            }],
            ..Default::default()
        };
        assert!(matches!(
            pack_repo_snapshot_tar_zst_with_limits(&repo_huge_lock, 50, 99),
            Err(ArtifactError::ArchiveLimit(_))
        ));

        let valid_meta = serde_json::to_vec(&RevisionSnapshotMeta::default()).unwrap();
        let lock_tar = build_raw_tar_zst(&[
            RawTarEntry {
                path: "meta.json",
                kind: EntryType::Regular,
                data: &valid_meta,
            },
            RawTarEntry {
                path: "repo/Cargo.lock",
                kind: EntryType::Regular,
                data: &lockfile_bytes,
            },
        ]);
        let tmp_lock_ok = TempDir::new().unwrap();
        assert!(
            extract_repo_snapshot_with_limits(&lock_tar, tmp_lock_ok.path(), &limits, 50, 120)
                .is_ok()
        );
        let tmp_lock_err = TempDir::new().unwrap();
        assert!(matches!(
            extract_repo_snapshot_with_limits(&lock_tar, tmp_lock_err.path(), &limits, 50, 99),
            Err(ArtifactError::ArchiveLimit(_))
        ));

        let forbidden_paths = [
            ("repo", ".agents/mcp_config.json"),
            ("repo", ".agent/hooks.json"),
            ("repo", "_agents/plugins/evil/plugin.json"),
            ("repo", ".agents/skills.json"),
            ("repo", ".agent/rules.json"),
            ("before", ".agents/mcp_config.json"),
        ];
        for (prefix, rel) in forbidden_paths {
            let entry = SnapshotFileEntry {
                rel_path: rel.to_string(),
                content: b"{}".to_vec(),
            };
            let input = if prefix == "repo" {
                RepoSnapshotInput {
                    repo_files: vec![entry],
                    ..Default::default()
                }
            } else {
                RepoSnapshotInput {
                    before_files: vec![entry],
                    ..Default::default()
                }
            };
            assert!(
                matches!(
                    pack_repo_snapshot_tar_zst(&input),
                    Err(ArtifactError::InvalidPath(_))
                ),
                "pack should reject {prefix}/{rel}"
            );
            let tar_path = format!("{prefix}/{rel}");
            let raw = build_raw_tar_zst(&[
                RawTarEntry {
                    path: "meta.json",
                    kind: EntryType::Regular,
                    data: &valid_meta,
                },
                RawTarEntry {
                    path: &tar_path,
                    kind: EntryType::Regular,
                    data: b"{}",
                },
            ]);
            let tmp_bad = TempDir::new().unwrap();
            assert!(
                matches!(
                    extract_repo_snapshot(&raw, tmp_bad.path()),
                    Err(ArtifactError::InvalidPath(_))
                ),
                "extract should reject {tar_path}"
            );
        }
    }

    #[tokio::test]
    async fn sync_repo_snapshot_applies_incremental_diff_and_preserves_untracked() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let limits = ArchiveLimits {
            max_entry_bytes: 1024,
            max_total_bytes: 4096,
            max_entries: 20,
        };
        let rev1 = RepoSnapshotInput {
            meta: RevisionSnapshotMeta {
                head_sha: "aaa".to_string(),
                ..Default::default()
            },
            repo_files: vec![
                SnapshotFileEntry {
                    rel_path: "src/keep.rs".to_string(),
                    content: b"pub fn keep() {}\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "src/mod.rs".to_string(),
                    content: b"pub fn v1() {}\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "old/gone.rs".to_string(),
                    content: b"pub fn gone() {}\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "Cargo.lock".to_string(),
                    content: vec![b'l'; 80],
                },
            ],
            ..Default::default()
        };
        let rev1_bytes = pack_repo_snapshot_tar_zst_with_limits(&rev1, 64, 100).unwrap();
        let tmp = TempDir::new().unwrap();
        let repo_dir = tmp.path().join("repo");

        let synced1 = sync_repo_snapshot_with_limits(
            &rev1_bytes,
            &repo_dir,
            &BTreeSet::new(),
            &limits,
            64,
            100,
        )
        .unwrap();
        assert_eq!(synced1.meta.head_sha, "aaa");
        assert_eq!(
            synced1.created_paths,
            vec!["Cargo.lock", "old/gone.rs", "src/keep.rs", "src/mod.rs"]
        );
        assert!(synced1.modified_paths.is_empty());
        assert!(synced1.deleted_paths.is_empty());
        assert_eq!(
            fs::metadata(repo_dir.join("src/keep.rs"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let keep_ino_before = fs::metadata(repo_dir.join("src/keep.rs")).unwrap().ino();
        let untracked = repo_dir.join("node_modules/pkg/index.js");
        fs::create_dir_all(untracked.parent().unwrap()).unwrap();
        fs::write(&untracked, b"module.exports = 1;\n").unwrap();

        let rev2 = RepoSnapshotInput {
            meta: RevisionSnapshotMeta {
                head_sha: "bbb".to_string(),
                ..Default::default()
            },
            repo_files: vec![
                SnapshotFileEntry {
                    rel_path: "src/keep.rs".to_string(),
                    content: b"pub fn keep() {}\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "src/mod.rs".to_string(),
                    content: b"pub fn v2() {}\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "src/new.rs".to_string(),
                    content: b"pub fn added() {}\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "Cargo.lock".to_string(),
                    content: vec![b'l'; 80],
                },
            ],
            ..Default::default()
        };
        let rev2_bytes = pack_repo_snapshot_tar_zst_with_limits(&rev2, 64, 100).unwrap();
        let synced2 = sync_repo_snapshot_async(rev2_bytes, repo_dir.clone(), synced1.managed_files)
            .await
            .unwrap();
        assert_eq!(synced2.created_paths, vec!["src/new.rs"]);
        assert_eq!(synced2.modified_paths, vec!["src/mod.rs"]);
        assert_eq!(synced2.deleted_paths, vec!["old/gone.rs"]);
        assert!(!repo_dir.join("old").exists());
        assert_eq!(
            fs::read_to_string(repo_dir.join("src/mod.rs")).unwrap(),
            "pub fn v2() {}\n"
        );
        assert_eq!(
            fs::metadata(repo_dir.join("src/keep.rs")).unwrap().ino(),
            keep_ino_before
        );
        assert_eq!(
            fs::read_to_string(&untracked).unwrap(),
            "module.exports = 1;\n"
        );

        let valid_meta = serde_json::to_vec(&RevisionSnapshotMeta::default()).unwrap();
        let bad_invalid_path_cases = [
            (
                "untrusted_mcp_config",
                build_raw_tar_zst(&[
                    RawTarEntry {
                        path: "meta.json",
                        kind: EntryType::Regular,
                        data: &valid_meta,
                    },
                    RawTarEntry {
                        path: "repo/.agents/mcp_config.json",
                        kind: EntryType::Regular,
                        data: b"{}",
                    },
                ]),
            ),
            (
                "symlink",
                build_raw_tar_zst(&[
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
                ]),
            ),
            (
                "hardlink",
                build_raw_tar_zst(&[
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
                ]),
            ),
            (
                "duplicate",
                build_raw_tar_zst(&[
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
                ]),
            ),
        ];
        for (name, bad_bytes) in bad_invalid_path_cases {
            let res = sync_repo_snapshot_with_limits(
                &bad_bytes,
                &repo_dir,
                &synced2.managed_files,
                &limits,
                64,
                100,
            );
            assert!(
                matches!(res, Err(ArtifactError::InvalidPath(_))),
                "expected InvalidPath for {name}, got {res:?}"
            );
            assert!(!repo_dir.join("a.rs").exists(), "{name} created a.rs");
            assert_eq!(
                fs::read_to_string(repo_dir.join("src/mod.rs")).unwrap(),
                "pub fn v2() {}\n",
                "bad snapshot {name} must not mutate repo_dir"
            );
        }

        let oversized_bytes = build_raw_tar_zst(&[
            RawTarEntry {
                path: "meta.json",
                kind: EntryType::Regular,
                data: &valid_meta,
            },
            RawTarEntry {
                path: "repo/big.rs",
                kind: EntryType::Regular,
                data: &[b'x'; 80],
            },
        ]);
        assert!(matches!(
            sync_repo_snapshot_with_limits(
                &oversized_bytes,
                &repo_dir,
                &synced2.managed_files,
                &limits,
                64,
                100,
            ),
            Err(ArtifactError::ArchiveLimit(_))
        ));
        assert!(matches!(
            sync_repo_snapshot_with_limits(
                b"not-valid-zstd",
                &repo_dir,
                &synced2.managed_files,
                &limits,
                64,
                100,
            ),
            Err(ArtifactError::Io(_))
        ));
        let tiny_total = ArchiveLimits {
            max_entry_bytes: 256,
            max_total_bytes: valid_meta.len() + 4,
            max_entries: 10,
        };
        assert!(matches!(
            sync_repo_snapshot_with_limits(
                &oversized_bytes,
                &repo_dir,
                &synced2.managed_files,
                &tiny_total,
                128,
                128,
            ),
            Err(ArtifactError::ArchiveLimit(_))
        ));

        // Untracked file/directory collision must fail before deleting prior managed files.
        let collision_dir = repo_dir.join("src/new.rs");
        fs::remove_file(&collision_dir).unwrap();
        fs::create_dir_all(collision_dir.join("child")).unwrap();
        fs::write(collision_dir.join("child/untracked.rs"), b"keep\n").unwrap();
        let rev3 = RepoSnapshotInput {
            repo_files: vec![
                SnapshotFileEntry {
                    rel_path: "src/keep.rs".to_string(),
                    content: b"pub fn keep() {}\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "src/new.rs".to_string(),
                    content: b"pub fn file() {}\n".to_vec(),
                },
            ],
            ..Default::default()
        };
        let rev3_bytes = pack_repo_snapshot_tar_zst_with_limits(&rev3, 64, 100).unwrap();
        assert!(matches!(
            sync_repo_snapshot_with_limits(
                &rev3_bytes,
                &repo_dir,
                &synced2.managed_files,
                &limits,
                64,
                100,
            ),
            Err(ArtifactError::InvalidPath(_))
        ));
        assert!(
            repo_dir.join("src/mod.rs").is_file(),
            "collision must not delete prior managed files"
        );

        // Valid tracked file-to-dir and dir-to-file replacements succeed cleanly.
        let swap_dir = tmp.path().join("swap-repo");
        let swap1 = RepoSnapshotInput {
            repo_files: vec![
                SnapshotFileEntry {
                    rel_path: "a/b".to_string(),
                    content: b"file-v1\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "c/d/e.rs".to_string(),
                    content: b"nested-v1\n".to_vec(),
                },
            ],
            ..Default::default()
        };
        let swap1_bytes = pack_repo_snapshot_tar_zst_with_limits(&swap1, 64, 100).unwrap();
        let s1 = sync_repo_snapshot_with_limits(
            &swap1_bytes,
            &swap_dir,
            &BTreeSet::new(),
            &limits,
            64,
            100,
        )
        .unwrap();
        // Add an empty directory and a nested empty subtree inside c/d before dir-to-file swap.
        fs::create_dir_all(swap_dir.join("empty_dir")).unwrap();
        fs::create_dir_all(swap_dir.join("c/d/empty/sub")).unwrap();
        let swap2 = RepoSnapshotInput {
            repo_files: vec![
                SnapshotFileEntry {
                    rel_path: "a/b/child.rs".to_string(),
                    content: b"dir-v2\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "c/d".to_string(),
                    content: b"file-v2\n".to_vec(),
                },
                SnapshotFileEntry {
                    rel_path: "empty_dir".to_string(),
                    content: b"replaced-empty\n".to_vec(),
                },
            ],
            ..Default::default()
        };
        let swap2_bytes = pack_repo_snapshot_tar_zst_with_limits(&swap2, 64, 100).unwrap();
        let s2 = sync_repo_snapshot_with_limits(
            &swap2_bytes,
            &swap_dir,
            &s1.managed_files,
            &limits,
            64,
            100,
        )
        .unwrap();
        assert_eq!(s2.deleted_paths, vec!["a/b", "c/d/e.rs"]);
        assert_eq!(
            fs::read_to_string(swap_dir.join("a/b/child.rs")).unwrap(),
            "dir-v2\n"
        );
        assert_eq!(
            fs::read_to_string(swap_dir.join("c/d")).unwrap(),
            "file-v2\n"
        );
        assert_eq!(
            fs::read_to_string(swap_dir.join("empty_dir")).unwrap(),
            "replaced-empty\n"
        );

        // Relative repo_dir sync normalizes stop_root before pruning empty parent directories.
        let abs_repo = tmp.path().join("rel-root");
        let cwd = std::env::current_dir().unwrap();
        let cwd_parts: Vec<_> = cwd.components().collect();
        let target_parts: Vec<_> = abs_repo.components().collect();
        let common = cwd_parts
            .iter()
            .zip(target_parts.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let mut rel_repo = PathBuf::new();
        for _ in common..cwd_parts.len() {
            rel_repo.push("..");
        }
        for part in &target_parts[common..] {
            rel_repo.push(part);
        }
        assert!(!rel_repo.is_absolute());

        let rel_snap1 = RepoSnapshotInput {
            repo_files: vec![SnapshotFileEntry {
                rel_path: "sub/only.rs".to_string(),
                content: b"fn x() {}\n".to_vec(),
            }],
            ..Default::default()
        };
        let rel_bytes1 = pack_repo_snapshot_tar_zst_with_limits(&rel_snap1, 64, 100).unwrap();
        let rel_s1 = sync_repo_snapshot_with_limits(
            &rel_bytes1,
            &rel_repo,
            &BTreeSet::new(),
            &limits,
            64,
            100,
        )
        .unwrap();
        let rel_snap2 = RepoSnapshotInput::default();
        let rel_bytes2 = pack_repo_snapshot_tar_zst_with_limits(&rel_snap2, 64, 100).unwrap();
        let rel_s2 = sync_repo_snapshot_with_limits(
            &rel_bytes2,
            &rel_repo,
            &rel_s1.managed_files,
            &limits,
            64,
            100,
        )
        .unwrap();
        assert_eq!(rel_s2.deleted_paths, vec!["sub/only.rs"]);
        assert!(!abs_repo.join("sub").exists());
        assert!(abs_repo.is_dir());
    }
}
