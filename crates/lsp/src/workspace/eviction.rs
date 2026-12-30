//! Disk usage checks, trash naming, startup workspace discovery, and LRU selection.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use krakozhia_artifacts::remove_read_only_tree;
use krakozhia_protocol::error::validate_review_id;

const TRASH_PREFIX: &str = ".trash-";
static TRASH_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EvictionCandidate {
    pub review_id: String,
    pub last_used_epoch_secs: i64,
}

/// Returns a unique sibling trash directory path inside `workspaces_dir`.
pub(super) fn next_trash_path(workspaces_dir: &Path, review_id: &str) -> PathBuf {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let seq = TRASH_SEQ.fetch_add(1, Ordering::Relaxed);
    workspaces_dir.join(format!(
        "{TRASH_PREFIX}{review_id}-{}-{millis}-{seq}",
        std::process::id()
    ))
}

/// Removes leftover `.trash-*` directories and discovers existing valid workspaces on disk.
pub(super) fn scan_existing_workspaces(workspaces_dir: &Path) -> Vec<EvictionCandidate> {
    let Ok(entries) = fs::read_dir(workspaces_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(TRASH_PREFIX) {
            remove_read_only_tree(&path);
            continue;
        }
        if validate_review_id(name_str).is_err() {
            continue;
        }
        if !path.join("repo").is_dir() || !path.join("managed_files.json").is_file() {
            continue;
        }
        let mtime_secs = fs::metadata(path.join("managed_files.json"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        found.push(EvictionCandidate {
            review_id: name_str.to_string(),
            last_used_epoch_secs: mtime_secs,
        });
    }
    found
}

pub(super) fn select_next_eviction_target(
    candidates: &[EvictionCandidate],
    protected_id: &str,
    projected_total_workspaces: usize,
    disk_pct: Option<u64>,
    high_water_pct: u64,
    max_workspaces: usize,
) -> Option<String> {
    let over_disk = disk_pct.is_some_and(|pct| pct >= high_water_pct);
    let over_count = projected_total_workspaces > max_workspaces;
    if !over_disk && !over_count {
        return None;
    }
    candidates
        .iter()
        .filter(|c| c.review_id != protected_id)
        .min_by_key(|c| (c.last_used_epoch_secs, &c.review_id))
        .map(|c| c.review_id.clone())
}

#[cfg(unix)]
pub(super) fn disk_usage_pct(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // Safety: c_path is NUL-terminated and stat is a valid writable statvfs struct.
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let total = u128::from(stat.f_blocks);
    let avail = u128::from(stat.f_bavail);
    if total == 0 {
        return None;
    }
    let used = total.saturating_sub(avail);
    u64::try_from((used * 100) / total).ok()
}

#[cfg(not(unix))]
pub(super) fn disk_usage_pct(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_next_eviction_target_picks_oldest_unprotected_only_when_over_threshold() {
        let candidates = vec![
            EvictionCandidate {
                review_id: "rev_active".to_string(),
                last_used_epoch_secs: 1,
            },
            EvictionCandidate {
                review_id: "rev_oldest".to_string(),
                last_used_epoch_secs: 10,
            },
            EvictionCandidate {
                review_id: "rev_newer".to_string(),
                last_used_epoch_secs: 20,
            },
        ];

        assert_eq!(
            select_next_eviction_target(&candidates, "rev_active", 3, Some(50), 80, 5),
            None
        );
        assert_eq!(
            select_next_eviction_target(&candidates, "rev_active", 3, Some(80), 80, 5).as_deref(),
            Some("rev_oldest")
        );
        assert_eq!(
            select_next_eviction_target(&candidates, "rev_active", 3, Some(20), 80, 2).as_deref(),
            Some("rev_oldest")
        );
        assert_eq!(
            select_next_eviction_target(&candidates[..1], "rev_active", 1, Some(95), 80, 1),
            None
        );
    }
}
