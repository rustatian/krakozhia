//! Isolated synthetic HOME setup and non-blocking auth file sync-back for reviewer CLIs.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use krakozhia_artifacts::ArtifactError;
use krakozhia_artifacts::fs::{create_dir_all_private, write_file_atomic};
use thiserror::Error;
use uuid::Uuid;

use crate::config::ReviewerKind;

const ISOLATED_HOME_DIR_NAME: &str = "_isolated_home";
static ISOLATED_HOME_MU: Mutex<()> = Mutex::new(());

/// Error returned while preparing isolated homes or syncing back auth files.
#[derive(Debug, Error)]
pub enum IsolateError {
    /// I/O failure.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// Shared artifact filesystem error.
    #[error("{0}")]
    Artifact(#[from] ArtifactError),
    /// Blocking task join failure.
    #[error("{0}")]
    Join(#[from] tokio::task::JoinError),
    /// Invalid input or refused empty auth overwrite.
    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug, Clone)]
struct IsolatedAuthLink {
    isolated_path: PathBuf,
    host_path: PathBuf,
}

/// Prepared isolated HOME environment and symlinked auth file mapping.
#[derive(Debug, Clone)]
pub struct IsolatedReviewerHome {
    /// Environment overrides (`HOME`, `XDG_CONFIG_HOME` or `CODEX_HOME`).
    pub env: Vec<(String, String)>,
    pub(crate) codex_home: Option<PathBuf>,
    auth_links: Vec<IsolatedAuthLink>,
}

impl IsolatedReviewerHome {
    /// Syncs back refreshed non-empty auth files on Tokio's blocking pool.
    pub async fn sync_back_auth_async(&self) -> Result<(), IsolateError> {
        if self.auth_links.is_empty() {
            return Ok(());
        }
        let links = self.auth_links.clone();
        tokio::task::spawn_blocking(move || sync_back_links(&links)).await?
    }
}

/// Async wrapper around isolated HOME preparation using `spawn_blocking`.
pub async fn prepare_isolated_reviewer_env_async(
    work_root: PathBuf,
    host_home: Option<PathBuf>,
    reviewer: ReviewerKind,
) -> Result<IsolatedReviewerHome, IsolateError> {
    tokio::task::spawn_blocking(move || {
        prepare_isolated_reviewer_env(&work_root, host_home.as_deref(), reviewer)
    })
    .await?
}

struct ReviewerHomeLayout {
    home_dir: PathBuf,
    codex_home: Option<PathBuf>,
    dirs: Vec<PathBuf>,
    auth_rels: &'static [&'static str],
    env: Vec<(String, String)>,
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

    let layout = match reviewer {
        ReviewerKind::Agy => {
            let home_dir = abs_work_root.join(ISOLATED_HOME_DIR_NAME).join("agy");
            let xdg_config_home = home_dir.join(".config");
            ReviewerHomeLayout {
                dirs: vec![
                    home_dir.clone(),
                    xdg_config_home.clone(),
                    home_dir.join(".gemini/config"),
                ],
                auth_rels: &[".gemini/antigravity-cli/antigravity-oauth-token"],
                env: vec![
                    ("HOME".to_string(), home_dir.to_string_lossy().into_owned()),
                    (
                        "XDG_CONFIG_HOME".to_string(),
                        xdg_config_home.to_string_lossy().into_owned(),
                    ),
                ],
                home_dir,
                codex_home: None,
            }
        }
        ReviewerKind::Codex => {
            let home_dir = abs_work_root.join(ISOLATED_HOME_DIR_NAME).join("codex");
            let codex_dir = home_dir.join(".codex");
            ReviewerHomeLayout {
                dirs: vec![
                    home_dir.clone(),
                    codex_dir.clone(),
                    codex_dir.join("sessions"),
                ],
                auth_rels: &[".codex/auth.json", ".codex/auth.json.lock"],
                env: vec![
                    ("HOME".to_string(), home_dir.to_string_lossy().into_owned()),
                    (
                        "CODEX_HOME".to_string(),
                        codex_dir.to_string_lossy().into_owned(),
                    ),
                ],
                home_dir,
                codex_home: Some(codex_dir),
            }
        }
    };

    let _guard = ISOLATED_HOME_MU
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    for dir in &layout.dirs {
        create_dir_all_private(dir)?;
    }

    let mut auth_links = Vec::with_capacity(layout.auth_rels.len());
    for rel in layout.auth_rels {
        let host_path = abs_host_home.join(rel);
        let host_meta = match fs::metadata(&host_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if host_meta.is_dir() {
            continue;
        }
        let iso_path = layout.home_dir.join(rel);
        ensure_auth_symlink_locked(&host_path, &iso_path)?;
        auth_links.push(IsolatedAuthLink {
            isolated_path: iso_path,
            host_path,
        });
    }

    Ok(IsolatedReviewerHome {
        env: layout.env,
        codex_home: layout.codex_home,
        auth_links,
    })
}

fn sync_back_links(links: &[IsolatedAuthLink]) -> Result<(), IsolateError> {
    let _guard = ISOLATED_HOME_MU
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut errors = Vec::new();
    for link in links {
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
            Err(err) => errors.push(format!(
                "lstat isolated auth file {}: {err}",
                link.isolated_path.display()
            )),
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

#[cfg(all(test, unix))]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn isolated_home_syncs_refreshed_auth_restores_symlink_and_rejects_empty() {
        let tmp = TempDir::new().unwrap();
        let host_home = tmp.path().join("host");
        let work_root = tmp.path().join("work");
        let host_auth = host_home.join(".codex/auth.json");
        fs::create_dir_all(host_auth.parent().unwrap()).unwrap();
        fs::write(&host_auth, b"{\"token\":\"old\"}").unwrap();

        let iso = prepare_isolated_reviewer_env(&work_root, Some(&host_home), ReviewerKind::Codex)
            .unwrap();
        let iso_auth = work_root.join("_isolated_home/codex/.codex/auth.json");
        assert!(
            fs::symlink_metadata(&iso_auth)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&iso_auth).unwrap(), host_auth);

        // Simulate atomic CLI replacement of the symlink with a refreshed regular file.
        fs::remove_file(&iso_auth).unwrap();
        fs::write(&iso_auth, b"{\"token\":\"new\"}").unwrap();
        iso.sync_back_auth_async().await.unwrap();
        assert_eq!(fs::read(&host_auth).unwrap(), b"{\"token\":\"new\"}");
        assert!(
            fs::symlink_metadata(&iso_auth)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // Simulate empty regular file replacement: refuse overwrite.
        fs::remove_file(&iso_auth).unwrap();
        fs::write(&iso_auth, b"").unwrap();
        let err = iso.sync_back_auth_async().await.unwrap_err();
        assert!(
            err.to_string().contains("refusing to overwrite"),
            "got {err}"
        );
        assert_eq!(fs::read(&host_auth).unwrap(), b"{\"token\":\"new\"}");

        // Simulate deleted isolated auth file: symlink is restored.
        fs::remove_file(&iso_auth).unwrap();
        iso.sync_back_auth_async().await.unwrap();
        assert!(
            fs::symlink_metadata(&iso_auth)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}
