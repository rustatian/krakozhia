//! Content-addressed DB skill cache, lease files, catalog rendering, and symlink syncing.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use futures::future::BoxFuture;
use krakozhia_api::skills::{
    ReviewSkillFileDigest, compute_skill_content_hash, validate_skill_name,
};
use krakozhia_api::types::{ReviewSkillDetail, ReviewSkillSummary};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::snapshot::{
    create_dir_all_private, remove_read_only_tree, validate_relative_path, write_under_root,
};

/// Embedded bundled `krakozhia` skill written into every reviewer workspace.
pub const KRAKOZHIA_SKILL_MD: &str = include_str!("../../../skills/krakozhia/SKILL.md");

/// Default maximum lease age before a crashed worker lease can be swept (35 minutes).
pub const DEFAULT_LEASE_MAX_AGE: Duration = Duration::from_secs(35 * 60);

const SKILL_MAIN_FILE: &str = "SKILL.md";
const SKILL_CACHE_DIR_NAME: &str = "_skills_cache";
const SKILL_CACHE_COMPLETE_MARKER: &str = ".complete";
const SKILL_CACHE_LEASE_PREFIX: &str = ".inuse-";
const SKILL_CACHE_TMP_PREFIX: &str = ".tmp-";
const SKILL_CACHE_TRASH_PREFIX: &str = ".trash-";
const SKILL_CACHE_ORPHAN_AGE: Duration = Duration::from_secs(5 * 60);
const MAX_SKILL_DESCRIPTION_CHARS: usize = 240;
const SKILL_OVERLAY_HEADING: &str = "\n\n## Krakozhia Review Overlay\n\n";
const DEFAULT_REVIEW_CATALOG_INTRO: &str = "Consult any skill below whose domain, language, or framework matches the reviewed diff. Read its `SKILL.md` and relevant files under its `references/` directory before reporting findings in that domain.";

static SKILL_CACHE_MU: LazyLock<Mutex<HashMap<PathBuf, PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Error returned while fetching, validating, or caching review skills.
#[derive(Debug, Error)]
pub enum SkillCacheError {
    /// Skill changed, was removed, or was disabled after context fetch.
    #[error("review skill changed since context fetch: {0}")]
    Changed(String),
    /// Invalid skill name, hash, digest, or relative path.
    #[error("{0}")]
    Invalid(String),
    /// Fetch failure.
    #[error("{0}")]
    Fetch(String),
    /// Filesystem failure.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Abstract fetcher for full database-backed review skill payloads.
pub trait SkillFetcher: Send + Sync {
    /// Fetches a full skill detail record by name.
    fn get_skill<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<ReviewSkillDetail, SkillCacheError>>;
}

/// Active lease protecting one cached DB skill directory from eviction.
#[derive(Debug, Clone)]
pub struct PinnedSkillDir {
    /// Cached skill directory path.
    pub dir: PathBuf,
    /// Lease marker file path.
    pub lease_file: PathBuf,
}

/// Entry rendered into `HOST_SKILLS.md` and `.agents/skills`.
#[derive(Debug, Clone)]
pub struct MaterializedSkillEntry {
    /// Skill slug name.
    pub name: String,
    /// Truncated description.
    pub description: String,
    /// Path to `SKILL.md`.
    pub skill_file: PathBuf,
    /// Cached directory path.
    pub skill_dir: PathBuf,
    /// Directory name for symlink syncing.
    pub dir_name: String,
    /// SHA-256 content hash.
    pub content_hash: String,
    /// Optional overlay Markdown.
    pub overlay_md: String,
    /// Normalized path patterns.
    pub path_patterns: Vec<String>,
    /// Normalized lenses.
    pub lenses: Vec<String>,
}

/// Downloads and caches DB-backed review skills under `<base_root>/_skills_cache`.
pub async fn materialize_db_skills(
    fetcher: &dyn SkillFetcher,
    base_root: &Path,
    db_skills: &[ReviewSkillSummary],
    lease_max_age: Duration,
) -> Result<(Vec<PinnedSkillDir>, Vec<MaterializedSkillEntry>), SkillCacheError> {
    if db_skills.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let effective_lease_age = if lease_max_age.is_zero() {
        DEFAULT_LEASE_MAX_AGE
    } else {
        lease_max_age
    };
    let cache_root = base_root.join(SKILL_CACHE_DIR_NAME);
    create_dir_all_private(&cache_root)?;

    let mut pins = Vec::with_capacity(db_skills.len());
    let mut entries = Vec::with_capacity(db_skills.len());
    for skill in db_skills {
        let name = validate_skill_name(&skill.name)
            .map_err(|err| SkillCacheError::Invalid(err.message))?;
        let hash = skill.content_hash.trim();
        if !is_valid_content_hash(hash) {
            return Err(SkillCacheError::Invalid(format!(
                "invalid content hash {:?} for review skill {name:?}",
                skill.content_hash
            )));
        }
        let (pin, desc) = match ensure_cached_db_skill(
            fetcher,
            &cache_root,
            &name,
            hash,
            &skill.description,
            effective_lease_age,
        )
        .await
        {
            Ok(result) => result,
            Err(err) => {
                release_db_skill_pins(&pins, effective_lease_age);
                return Err(err);
            }
        };
        entries.push(MaterializedSkillEntry {
            name: name.clone(),
            description: truncate_description(&desc),
            skill_file: pin.dir.join(SKILL_MAIN_FILE),
            skill_dir: pin.dir.clone(),
            dir_name: name,
            content_hash: hash.to_string(),
            overlay_md: skill.overlay_md.clone(),
            path_patterns: skill.path_patterns.clone(),
            lenses: skill.lenses.clone(),
        });
        pins.push(pin);
    }

    Ok((pins, entries))
}

/// Releases active skill lease files and sweeps unreferenced stale versions.
pub fn release_db_skill_pins(pins: &[PinnedSkillDir], lease_max_age: Duration) {
    if pins.is_empty() {
        return;
    }
    let effective_lease_age = if lease_max_age.is_zero() {
        DEFAULT_LEASE_MAX_AGE
    } else {
        lease_max_age
    };
    let mut parents: HashMap<PathBuf, PathBuf> = HashMap::with_capacity(pins.len());
    for pin in pins {
        if !pin.lease_file.as_os_str().is_empty() {
            let _ = fs::remove_file(&pin.lease_file);
        }
        if let Some(parent) = pin.dir.parent() {
            parents.insert(parent.to_path_buf(), pin.dir.clone());
        }
    }

    let mut trash_dirs = Vec::new();
    {
        let latest_map = SKILL_CACHE_MU
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (parent, dir) in parents {
            if let Some(latest) = latest_map.get(&parent)
                && latest != &dir
                && let Some(active_name) = latest.file_name().and_then(|n| n.to_str())
            {
                trash_dirs.extend(stage_stale_skill_trash_locked(
                    &parent,
                    active_name,
                    effective_lease_age,
                ));
            }
        }
    }
    for trash in trash_dirs {
        remove_read_only_tree(&trash);
    }
}

/// Materializes `KRAKOZHIA_SKILL.md`, `.agents/skills/krakozhia/SKILL.md`, `HOST_SKILLS.md`, and skill symlinks.
pub fn materialize_instructions_and_skills(
    stable_review_dir: &Path,
    review_snapshot_dir: &Path,
    skill_dirs: &[PathBuf],
    entries: &[MaterializedSkillEntry],
) -> Result<String, SkillCacheError> {
    let krakozhia_skill = format!("{}\n", KRAKOZHIA_SKILL_MD.trim());
    write_under_root(
        stable_review_dir,
        ".agents/skills/krakozhia/SKILL.md",
        krakozhia_skill.as_bytes(),
        0o400,
    )
    .map_err(|err| SkillCacheError::Invalid(err.to_string()))?;
    write_under_root(
        review_snapshot_dir,
        "KRAKOZHIA_SKILL.md",
        krakozhia_skill.as_bytes(),
        0o400,
    )
    .map_err(|err| SkillCacheError::Invalid(err.to_string()))?;

    let catalog = render_host_skills_catalog(
        &review_snapshot_dir.join("KRAKOZHIA_SKILL.md"),
        skill_dirs,
        entries,
    );
    write_under_root(
        stable_review_dir,
        "HOST_SKILLS.md",
        catalog.as_bytes(),
        0o400,
    )
    .map_err(|err| SkillCacheError::Invalid(err.to_string()))?;

    sync_codex_skill_symlinks(stable_review_dir, entries);
    Ok(catalog.trim().to_string())
}

fn render_host_skills_catalog(
    krakozhia_skill_path: &Path,
    skill_dirs: &[PathBuf],
    entries: &[MaterializedSkillEntry],
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Available Host Skills\n\n{DEFAULT_REVIEW_CATALOG_INTRO}\n"
    );
    if !skill_dirs.is_empty() {
        out.push_str("Host skill roots: ");
        for (idx, dir) in skill_dirs.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "`{}`", dir.display());
        }
        out.push_str("\n\n");
    }
    let _ = writeln!(
        out,
        "- `krakozhia` (`{}`): Publish interactive pre-push code reviews, triage multi-agent audit findings, and manage review skills via MCP tools or CLI.",
        krakozhia_skill_path.display()
    );
    for entry in entries {
        if entry.description.is_empty() {
            let _ = writeln!(out, "- `{}` (`{}`)", entry.name, entry.skill_file.display());
        } else {
            let _ = writeln!(
                out,
                "- `{}` (`{}`): {}",
                entry.name,
                entry.skill_file.display(),
                entry.description
            );
        }
    }
    out
}

#[cfg(unix)]
fn sync_codex_skill_symlinks(stable_review_dir: &Path, entries: &[MaterializedSkillEntry]) {
    let skills_base = stable_review_dir.join(".agents/skills");
    if create_dir_all_private(&skills_base).is_err() {
        return;
    }
    let mut desired = HashSet::with_capacity(entries.len());
    for entry in entries {
        if entry.dir_name.is_empty()
            || entry.dir_name == "krakozhia"
            || !is_valid_dir_name(&entry.dir_name)
        {
            continue;
        }
        desired.insert(entry.dir_name.clone());
        let target = fs::canonicalize(&entry.skill_dir).unwrap_or_else(|_| entry.skill_dir.clone());
        let link_path = skills_base.join(&entry.dir_name);
        if let Ok(existing) = fs::read_link(&link_path)
            && existing == target
        {
            continue;
        }
        let _ = fs::remove_file(&link_path);
        let _ = std::os::unix::fs::symlink(&target, &link_path);
    }

    let Ok(items) = fs::read_dir(&skills_base) else {
        return;
    };
    for item in items.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name == "krakozhia" || desired.contains(&name) {
            continue;
        }
        let path = item.path();
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.file_type().is_symlink()
        {
            let _ = fs::remove_file(&path);
        }
    }
}

#[cfg(not(unix))]
fn sync_codex_skill_symlinks(_stable_review_dir: &Path, _entries: &[MaterializedSkillEntry]) {}

fn is_valid_dir_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

async fn ensure_cached_db_skill(
    fetcher: &dyn SkillFetcher,
    cache_root: &Path,
    name: &str,
    hash: &str,
    fallback_desc: &str,
    lease_max_age: Duration,
) -> Result<(PinnedSkillDir, String), SkillCacheError> {
    let skill_parent = cache_root.join(name);
    create_dir_all_private(&skill_parent)?;

    if let Some(pin) = try_pin_cached_skill(&skill_parent, hash)? {
        return Ok((pin, fallback_desc.to_string()));
    }

    let detail = fetcher.get_skill(name).await?;
    let active_hash = detail.skill.content_hash.trim();
    if !is_valid_content_hash(active_hash) {
        return Err(SkillCacheError::Invalid(format!(
            "invalid content hash {:?} returned for review skill {name:?}",
            detail.skill.content_hash
        )));
    }
    if !detail.skill.enabled || active_hash != hash {
        return Err(SkillCacheError::Changed(format!(
            "review skill {name:?} enabled={} hash={active_hash} want={hash}",
            detail.skill.enabled
        )));
    }

    let tmp_dir = skill_parent.join(format!(
        "{SKILL_CACHE_TMP_PREFIX}{}",
        Uuid::new_v4().simple()
    ));
    create_dir_all_private(&tmp_dir)?;
    let write_res = write_skill_staging_dir(&tmp_dir, name, active_hash, &detail);
    if let Err(err) = write_res {
        remove_read_only_tree(&tmp_dir);
        return Err(err);
    }

    let lease_file = create_skill_lease(&skill_parent, active_hash)?;
    let target_dir = skill_parent.join(active_hash);
    let complete_marker = target_dir.join(SKILL_CACHE_COMPLETE_MARKER);

    let mut cleanup_tmp = true;
    let mut publish_err: Option<SkillCacheError> = None;
    let mut trash_dirs = Vec::new();
    {
        let mut latest_map = SKILL_CACHE_MU
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match fs::rename(&tmp_dir, &target_dir) {
            Ok(()) => cleanup_tmp = false,
            Err(_) => {
                if !complete_marker.exists() {
                    let stale_path = skill_parent.join(format!(
                        "{SKILL_CACHE_TRASH_PREFIX}{}",
                        Uuid::new_v4().simple()
                    ));
                    if fs::rename(&target_dir, &stale_path).is_ok() {
                        trash_dirs.push(stale_path);
                    }
                    match fs::rename(&tmp_dir, &target_dir) {
                        Ok(()) => cleanup_tmp = false,
                        Err(err) => {
                            publish_err = Some(SkillCacheError::Io(err));
                        }
                    }
                }
            }
        }
        if publish_err.is_none() {
            latest_map.insert(skill_parent.clone(), target_dir.clone());
            trash_dirs.extend(stage_stale_skill_trash_locked(
                &skill_parent,
                active_hash,
                lease_max_age,
            ));
        }
    }

    if cleanup_tmp {
        remove_read_only_tree(&tmp_dir);
    }
    for trash in trash_dirs {
        remove_read_only_tree(&trash);
    }
    if let Some(err) = publish_err {
        let _ = fs::remove_file(&lease_file);
        return Err(err);
    }

    let description = if detail.skill.description.trim().is_empty() {
        fallback_desc.to_string()
    } else {
        detail.skill.description
    };
    Ok((
        PinnedSkillDir {
            dir: target_dir,
            lease_file,
        },
        description,
    ))
}

fn write_skill_staging_dir(
    tmp_dir: &Path,
    name: &str,
    active_hash: &str,
    detail: &ReviewSkillDetail,
) -> Result<(), SkillCacheError> {
    let overlay = detail.skill.overlay_md.trim();
    let mut digests = Vec::with_capacity(detail.files.len());

    for file in &detail.files {
        let rel_path = validate_relative_path(&file.rel_path)
            .map_err(|err| SkillCacheError::Invalid(err.to_string()))?;
        let got_sha = hex::encode(Sha256::digest(&file.content));
        if got_sha != file.sha256 {
            return Err(SkillCacheError::Invalid(format!(
                "review skill {name:?} file {rel_path:?} sha256 mismatch: got {got_sha} want {}",
                file.sha256
            )));
        }
        let mut content = file.content.clone();
        if !overlay.is_empty() && rel_path == SKILL_MAIN_FILE {
            content.extend_from_slice(SKILL_OVERLAY_HEADING.as_bytes());
            content.extend_from_slice(overlay.as_bytes());
            content.push(b'\n');
        }
        let mode = if file.executable { 0o500 } else { 0o400 };
        write_under_root(tmp_dir, &rel_path, &content, mode)
            .map_err(|err| SkillCacheError::Invalid(err.to_string()))?;
        digests.push(ReviewSkillFileDigest {
            rel_path,
            executable: file.executable,
            sha256: got_sha,
        });
    }

    let got_bundle_hash = compute_skill_content_hash(&detail.skill.overlay_md, &digests);
    if got_bundle_hash != active_hash {
        return Err(SkillCacheError::Invalid(format!(
            "review skill {name:?} content hash mismatch: got {got_bundle_hash} want {active_hash}"
        )));
    }
    let marker = format!("{active_hash}\n");
    write_under_root(
        tmp_dir,
        SKILL_CACHE_COMPLETE_MARKER,
        marker.as_bytes(),
        0o400,
    )
    .map_err(|err| SkillCacheError::Invalid(err.to_string()))?;
    Ok(())
}

fn try_pin_cached_skill(
    skill_parent: &Path,
    hash: &str,
) -> Result<Option<PinnedSkillDir>, SkillCacheError> {
    let target_dir = skill_parent.join(hash);
    let complete_marker = target_dir.join(SKILL_CACHE_COMPLETE_MARKER);
    if !complete_marker.exists() {
        return Ok(None);
    }
    let lease_file = create_skill_lease(skill_parent, hash)?;
    if !complete_marker.exists() {
        let _ = fs::remove_file(&lease_file);
        return Ok(None);
    }
    let mut latest_map = SKILL_CACHE_MU
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    latest_map
        .entry(skill_parent.to_path_buf())
        .or_insert_with(|| target_dir.clone());
    Ok(Some(PinnedSkillDir {
        dir: target_dir,
        lease_file,
    }))
}

fn create_skill_lease(skill_parent: &Path, hash: &str) -> Result<PathBuf, SkillCacheError> {
    let lease_path = skill_parent.join(format!(
        "{SKILL_CACHE_LEASE_PREFIX}{hash}-{}",
        Uuid::new_v4().simple()
    ));
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(&lease_path)?;
    Ok(lease_path)
}

fn stage_stale_skill_trash_locked(
    skill_parent: &Path,
    active_hash: &str,
    lease_max_age: Duration,
) -> Vec<PathBuf> {
    let Ok(items) = fs::read_dir(skill_parent) else {
        return Vec::new();
    };
    let entries: Vec<_> = items.flatten().collect();
    let now = SystemTime::now();
    let mut leased_hashes = HashSet::new();

    for entry in &entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(SKILL_CACHE_LEASE_PREFIX) else {
            continue;
        };
        let Some((hash, _)) = rest.split_once('-') else {
            continue;
        };
        if !is_valid_content_hash(hash) {
            continue;
        }
        let is_expired = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age > lease_max_age);
        if is_expired {
            let _ = fs::remove_file(entry.path());
            continue;
        }
        leased_hashes.insert(hash.to_string());
    }

    let mut to_remove = Vec::new();
    for entry in &entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == active_hash || name.starts_with(SKILL_CACHE_LEASE_PREFIX) {
            continue;
        }
        let entry_path = entry.path();
        if name.starts_with(SKILL_CACHE_TMP_PREFIX) || name.starts_with(SKILL_CACHE_TRASH_PREFIX) {
            let is_orphan = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|mtime| now.duration_since(mtime).ok())
                .is_some_and(|age| age > SKILL_CACHE_ORPHAN_AGE);
            if is_orphan {
                to_remove.push(entry_path);
            }
            continue;
        }
        if leased_hashes.contains(&name) {
            continue;
        }
        let trash_path = skill_parent.join(format!(
            "{SKILL_CACHE_TRASH_PREFIX}{}",
            Uuid::new_v4().simple()
        ));
        if fs::rename(&entry_path, &trash_path).is_ok() {
            to_remove.push(trash_path);
        }
    }
    to_remove
}

fn is_valid_content_hash(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn truncate_description(desc: &str) -> String {
    let clean = desc.trim();
    if clean.chars().count() <= MAX_SKILL_DESCRIPTION_CHARS {
        return clean.to_string();
    }
    let truncated: String = clean.chars().take(MAX_SKILL_DESCRIPTION_CHARS).collect();
    format!("{}...", truncated.trim_end())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use krakozhia_api::skills::{ReviewSkillFileDigest, compute_skill_content_hash};
    use krakozhia_api::types::ReviewSkillFilePayload;
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;

    use super::*;

    struct FakeFetcher {
        detail: ReviewSkillDetail,
    }

    impl SkillFetcher for FakeFetcher {
        fn get_skill<'a>(
            &'a self,
            _name: &'a str,
        ) -> BoxFuture<'a, Result<ReviewSkillDetail, SkillCacheError>> {
            let detail = self.detail.clone();
            Box::pin(async move { Ok(detail) })
        }
    }

    #[tokio::test]
    async fn skills_cache_appends_overlay_to_skill_md_and_uses_lease_files() {
        let tmp = TempDir::new().expect("tempdir");
        let base_root = tmp.path().join("work");
        let skill_bytes = b"---\nname: demo-skill\ndescription: Demo\n---\n\n# Demo\n".to_vec();
        let file_sha = hex::encode(Sha256::digest(&skill_bytes));
        let overlay = "Check bounds carefully.";
        let content_hash = compute_skill_content_hash(
            overlay,
            &[ReviewSkillFileDigest {
                rel_path: "SKILL.md".to_string(),
                executable: false,
                sha256: file_sha.clone(),
            }],
        );
        let summary = ReviewSkillSummary {
            name: "demo-skill".to_string(),
            description: "Demo".to_string(),
            overlay_md: overlay.to_string(),
            content_hash: content_hash.clone(),
            enabled: true,
            has_overlay: true,
            file_count: 1,
            total_bytes: skill_bytes.len() as i64,
            ..Default::default()
        };
        let fetcher = FakeFetcher {
            detail: ReviewSkillDetail {
                skill: summary.clone(),
                files: vec![ReviewSkillFilePayload {
                    rel_path: "SKILL.md".to_string(),
                    content: skill_bytes,
                    executable: false,
                    sha256: file_sha,
                }],
            },
        };

        let (pins, entries) =
            materialize_db_skills(&fetcher, &base_root, &[summary], DEFAULT_LEASE_MAX_AGE)
                .await
                .expect("materialize db skills");
        assert_eq!(pins.len(), 1);
        assert!(pins[0].dir.join(".complete").exists());
        assert!(pins[0].lease_file.exists());
        let skill_md = fs::read_to_string(pins[0].dir.join("SKILL.md")).expect("read SKILL.md");
        assert!(
            skill_md.ends_with("\n\n## Krakozhia Review Overlay\n\nCheck bounds carefully.\n"),
            "unexpected SKILL.md: {skill_md:?}"
        );

        let stable = tmp.path().join("agent-codex");
        let snapshot = tmp.path().join("rev-1/review");
        materialize_instructions_and_skills(&stable, &snapshot, &[pins[0].dir.clone()], &entries)
            .expect("materialize instructions");
        assert!(stable.join("HOST_SKILLS.md").exists());
        assert!(stable.join(".agents/skills/krakozhia/SKILL.md").exists());
        assert!(
            fs::symlink_metadata(stable.join(".agents/skills/demo-skill"))
                .unwrap()
                .file_type()
                .is_symlink()
        );

        release_db_skill_pins(&pins, DEFAULT_LEASE_MAX_AGE);
        assert!(!pins[0].lease_file.exists());
    }
}
