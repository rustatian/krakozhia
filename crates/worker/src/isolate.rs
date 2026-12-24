//! Isolated synthetic HOME setup and auth file sync-back for reviewer CLIs.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use thiserror::Error;
use uuid::Uuid;

use crate::config::ReviewerKind;
use crate::snapshot::{create_dir_all_private, write_file_atomic};

const ISOLATED_HOME_DIR_NAME: &str = "_isolated_home";

static ISOLATED_HOME_MU: Mutex<()> = Mutex::new(());

/// Error returned while preparing isolated homes or syncing back auth files.
#[derive(Debug, Error)]
pub enum IsolateError {
    /// I/O failure.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// Invalid input or refused empty auth overwrite.
    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug)]
struct IsolatedAuthLink {
    isolated_path: PathBuf,
    host_path: PathBuf,
}

/// Prepared isolated HOME environment and symlinked auth file mapping.
#[derive(Debug)]
pub struct IsolatedReviewerHome {
    /// Environment overrides (`HOME`, `XDG_CONFIG_HOME` or `CODEX_HOME`).
    pub env: Vec<(String, String)>,
    codex_home: Option<PathBuf>,
    auth_links: Vec<IsolatedAuthLink>,
}

impl IsolatedReviewerHome {
    /// Returns the isolated `CODEX_HOME` directory when running `codex`.
    pub fn codex_profile_dir(&self) -> Option<&Path> {
        self.codex_home.as_deref()
    }

    /// Syncs back refreshed non-empty auth files that replaced symlinks and restores symlinks.
    pub fn sync_back_auth(&self) -> Result<(), IsolateError> {
        if self.auth_links.is_empty() {
            return Ok(());
        }
        let _guard = ISOLATED_HOME_MU
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut errors = Vec::new();

        for link in &self.auth_links {
            match fs::symlink_metadata(&link.isolated_path) {
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    if let Ok(host_meta) = fs::metadata(&link.host_path)
                        && !host_meta.is_dir()
                        && let Err(link_err) =
                            replace_with_symlink_locked(&link.host_path, &link.isolated_path)
                    {
                        errors.push(link_err.to_string());
                    }
                }
                Err(err) => {
                    errors.push(format!(
                        "lstat isolated auth file {}: {err}",
                        link.isolated_path.display()
                    ));
                }
                Ok(meta) if meta.file_type().is_file() => {
                    if let Err(sync_err) = sync_back_auth_file_locked(link) {
                        errors.push(sync_err.to_string());
                    }
                }
                Ok(_) => {}
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(IsolateError::Invalid(errors.join("; ")))
        }
    }
}

/// Prepares `<work_root>/_isolated_home/{agy,codex}` and symlinks only required auth files.
pub fn prepare_isolated_reviewer_env(
    work_root: &Path,
    host_home: Option<&Path>,
    reviewer: ReviewerKind,
) -> Result<IsolatedReviewerHome, IsolateError> {
    if work_root.as_os_str().is_empty() {
        return Err(IsolateError::Invalid(
            "work root is required for isolated reviewer home".to_string(),
        ));
    }
    let abs_work_root = if work_root.is_absolute() {
        work_root.to_path_buf()
    } else {
        std::env::current_dir()?.join(work_root)
    };
    let resolved_host_home = match host_home {
        Some(path) if !path.as_os_str().is_empty() => path.to_path_buf(),
        _ => std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
            IsolateError::Invalid("HOME is not set for isolated reviewer home".to_string())
        })?,
    };
    let abs_host_home = if resolved_host_home.is_absolute() {
        resolved_host_home
    } else {
        std::env::current_dir()?.join(resolved_host_home)
    };

    let (home_dir, codex_home, dirs, auth_rels, env) = match reviewer {
        ReviewerKind::Agy => {
            let home_dir = abs_work_root.join(ISOLATED_HOME_DIR_NAME).join("agy");
            let xdg_config_home = home_dir.join(".config");
            let dirs = vec![
                home_dir.clone(),
                xdg_config_home.clone(),
                home_dir.join(".gemini/config"),
            ];
            let auth_rels = vec![".gemini/antigravity-cli/antigravity-oauth-token"];
            let env = vec![
                ("HOME".to_string(), home_dir.to_string_lossy().into_owned()),
                (
                    "XDG_CONFIG_HOME".to_string(),
                    xdg_config_home.to_string_lossy().into_owned(),
                ),
            ];
            (home_dir, None, dirs, auth_rels, env)
        }
        ReviewerKind::Codex => {
            let home_dir = abs_work_root.join(ISOLATED_HOME_DIR_NAME).join("codex");
            let codex_dir = home_dir.join(".codex");
            let dirs = vec![
                home_dir.clone(),
                codex_dir.clone(),
                codex_dir.join("sessions"),
            ];
            let auth_rels = vec![".codex/auth.json", ".codex/auth.json.lock"];
            let env = vec![
                ("HOME".to_string(), home_dir.to_string_lossy().into_owned()),
                (
                    "CODEX_HOME".to_string(),
                    codex_dir.to_string_lossy().into_owned(),
                ),
            ];
            (home_dir, Some(codex_dir), dirs, auth_rels, env)
        }
    };

    let _guard = ISOLATED_HOME_MU
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    for dir in dirs {
        create_dir_all_private(&dir)?;
    }

    let mut auth_links = Vec::with_capacity(auth_rels.len());
    for rel in auth_rels {
        let host_path = abs_host_home.join(rel);
        let host_meta = match fs::metadata(&host_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if host_meta.is_dir() {
            continue;
        }
        let iso_path = home_dir.join(rel);
        ensure_auth_symlink_locked(&host_path, &iso_path)?;
        auth_links.push(IsolatedAuthLink {
            isolated_path: iso_path,
            host_path,
        });
    }

    Ok(IsolatedReviewerHome {
        env,
        codex_home,
        auth_links,
    })
}

fn is_lock_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".lock"))
}

fn sync_back_auth_file_locked(link: &IsolatedAuthLink) -> Result<(), IsolateError> {
    let iso_meta = fs::symlink_metadata(&link.isolated_path)?;
    if !iso_meta.file_type().is_file() {
        return Ok(());
    }
    if is_lock_file(&link.isolated_path) {
        return replace_with_symlink_locked(&link.host_path, &link.isolated_path);
    }
    if let (Ok(iso_mtime), Ok(host_meta)) = (iso_meta.modified(), fs::metadata(&link.host_path))
        && let Ok(host_mtime) = host_meta.modified()
        && iso_mtime < host_mtime
    {
        return replace_with_symlink_locked(&link.host_path, &link.isolated_path);
    }
    let data = fs::read(&link.isolated_path)?;
    if data.is_empty() {
        return Err(IsolateError::Invalid(format!(
            "refusing to overwrite {} with empty refreshed auth file",
            link.host_path.display()
        )));
    }
    write_file_atomic(&link.host_path, &data, 0o600, false)?;
    replace_with_symlink_locked(&link.host_path, &link.isolated_path)
}

fn ensure_auth_symlink_locked(host_path: &Path, iso_path: &Path) -> Result<(), IsolateError> {
    let meta = match fs::symlink_metadata(iso_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return replace_with_symlink_locked(host_path, iso_path);
        }
        Err(err) => return Err(err.into()),
    };
    if meta.file_type().is_symlink() {
        if let Ok(target) = fs::read_link(iso_path)
            && target == host_path
        {
            return Ok(());
        }
        return replace_with_symlink_locked(host_path, iso_path);
    }
    if meta.file_type().is_file() {
        if meta.len() == 0 || is_lock_file(iso_path) {
            return replace_with_symlink_locked(host_path, iso_path);
        }
        return sync_back_auth_file_locked(&IsolatedAuthLink {
            isolated_path: iso_path.to_path_buf(),
            host_path: host_path.to_path_buf(),
        });
    }
    replace_with_symlink_locked(host_path, iso_path)
}

#[cfg(unix)]
fn replace_with_symlink_locked(target: &Path, link_path: &Path) -> Result<(), IsolateError> {
    let dir = link_path.parent().ok_or_else(|| {
        IsolateError::Invalid(format!(
            "auth link path {} has no parent directory",
            link_path.display()
        ))
    })?;
    create_dir_all_private(dir)?;
    let tmp_link = dir.join(format!(".link-{}", Uuid::new_v4().simple()));
    std::os::unix::fs::symlink(target, &tmp_link)?;
    if let Err(err) = fs::rename(&tmp_link, link_path) {
        let _ = fs::remove_file(&tmp_link);
        return Err(err.into());
    }
    Ok(())
}

#[cfg(not(unix))]
fn replace_with_symlink_locked(_target: &Path, _link_path: &Path) -> Result<(), IsolateError> {
    Err(IsolateError::Io(std::io::Error::from(
        ErrorKind::Unsupported,
    )))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn isolate_sync_back_auth_copies_newer_nonempty_regular_file_and_restores_symlink() {
        let tmp = TempDir::new().expect("tempdir");
        let work_root = tmp.path().join("work");
        let host_home = tmp.path().join("host");
        let host_auth = host_home.join(".codex/auth.json");
        let host_lock = host_home.join(".codex/auth.json.lock");
        fs::create_dir_all(host_auth.parent().unwrap()).expect("create host codex dir");
        fs::write(&host_auth, br#"{"token":"old"}"#).expect("write old auth");
        fs::write(&host_lock, b"lock").expect("write lock");

        let iso = prepare_isolated_reviewer_env(&work_root, Some(&host_home), ReviewerKind::Codex)
            .expect("prepare iso");
        let iso_auth = work_root.join("_isolated_home/codex/.codex/auth.json");
        let iso_lock = work_root.join("_isolated_home/codex/.codex/auth.json.lock");
        assert!(
            fs::symlink_metadata(&iso_auth)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(&iso_lock)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // Simulate CLI atomic rename replacing symlinks with regular files.
        fs::remove_file(&iso_auth).expect("remove iso auth link");
        fs::write(&iso_auth, br#"{"token":"refreshed"}"#).expect("write refreshed auth");
        let future = SystemTime::now() + Duration::from_secs(10);
        fs::File::options()
            .write(true)
            .open(&iso_auth)
            .unwrap()
            .set_modified(future)
            .expect("set mtime");

        fs::remove_file(&iso_lock).expect("remove iso lock link");
        fs::write(&iso_lock, b"new-lock").expect("write regular lock");

        iso.sync_back_auth().expect("sync back");
        assert_eq!(
            fs::read_to_string(&host_auth).unwrap(),
            r#"{"token":"refreshed"}"#
        );
        let mode = fs::metadata(&host_auth).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(
            fs::symlink_metadata(&iso_auth)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            fs::symlink_metadata(&iso_lock)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&host_lock).unwrap(), "lock");

        // Refuse empty regular file overwrite.
        fs::remove_file(&iso_auth).unwrap();
        fs::write(&iso_auth, b"").unwrap();
        fs::File::options()
            .write(true)
            .open(&iso_auth)
            .unwrap()
            .set_modified(future + Duration::from_secs(10))
            .unwrap();
        assert!(iso.sync_back_auth().is_err());
        assert_eq!(
            fs::read_to_string(&host_auth).unwrap(),
            r#"{"token":"refreshed"}"#
        );
    }
}
