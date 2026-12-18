use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::theme::ThemePreference;

/// Default gRPC endpoint presented on initial launch.
pub const DEFAULT_GRPC_URL: &str = "grpcs://kb-grpc.lab.rustatian.me:9090";

/// Errors returned while loading, saving, or importing desktop settings.
#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("home directory environment variable is not set")]
    MissingHomeDir,
    #[error("settings i/o error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid JSON in {path}: {source}")]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("no CLI config.json found in checked locations")]
    CliConfigNotFound,
    #[error("CLI config at {0} has an empty api token")]
    MissingCliToken(PathBuf),
    #[error("CLI config at {0} has no grpc_url or url")]
    MissingCliUrl(PathBuf),
}

/// Non-secret desktop preferences persisted under Application Support.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopSettings {
    pub grpc_url: String,
    pub theme: ThemePreference,
    pub rail_collapsed: bool,
    pub repo_map: BTreeMap<String, String>,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            grpc_url: DEFAULT_GRPC_URL.to_string(),
            theme: ThemePreference::Dark,
            rail_collapsed: false,
            repo_map: BTreeMap::new(),
        }
    }
}

impl DesktopSettings {
    /// Returns the standard macOS settings file path.
    pub fn default_path() -> Result<PathBuf, SettingsError> {
        default_settings_path()
    }

    /// Loads settings from `path`, returning defaults when the file does not exist yet.
    pub fn load_from(path: &Path) -> Result<Self, SettingsError> {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str::<Self>(&raw).map_err(|source| SettingsError::Json {
                path: path.to_path_buf(),
                source,
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(SettingsError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Atomically persists settings to `path` with mode `0600`, excluding any secret tokens.
    pub fn save_to(&self, path: &Path) -> Result<(), SettingsError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| SettingsError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let mut encoded =
            serde_json::to_string_pretty(self).map_err(|source| SettingsError::Json {
                path: path.to_path_buf(),
                source,
            })?;
        encoded.push('\n');

        let file_name = path
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or("settings.json");
        let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
        fs::write(&tmp_path, encoded.as_bytes()).map_err(|source| SettingsError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)).map_err(|source| {
            SettingsError::Io {
                path: tmp_path.clone(),
                source,
            }
        })?;
        fs::rename(&tmp_path, path).map_err(|source| SettingsError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }
}

/// Returns `~/Library/Application Support/krakozhia/settings.json`.
pub fn default_settings_path() -> Result<PathBuf, SettingsError> {
    let home = std::env::var_os("HOME").ok_or(SettingsError::MissingHomeDir)?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("krakozhia")
        .join("settings.json"))
}

/// Connection endpoint and Bearer token imported from a local CLI `config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedCliConfig {
    pub grpc_url: String,
    pub token: String,
    pub source_path: PathBuf,
}

#[derive(Debug, Deserialize)]
struct CliConfigFile {
    #[serde(default)]
    url: String,
    #[serde(default)]
    grpc_url: String,
    #[serde(default)]
    token: String,
}

/// Builds candidate CLI config paths following Go `os.UserConfigDir()` and XDG order.
pub fn cli_config_candidates_with(
    env_override: Option<&OsStr>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(override_path) = env_override
        && !override_path.is_empty()
    {
        paths.push(PathBuf::from(override_path));
    }
    if let Some(home_dir) = home {
        paths.push(
            home_dir
                .join("Library")
                .join("Application Support")
                .join("krakozhia")
                .join("config.json"),
        );
        paths.push(
            home_dir
                .join(".config")
                .join("krakozhia")
                .join("config.json"),
        );
    }
    paths
}

/// Imports `grpc_url` (or fallback `url`) and `token` from the user's CLI configuration file.
pub fn import_cli_config() -> Result<ImportedCliConfig, SettingsError> {
    let env_override = std::env::var_os("KRAKOZHIA_CONFIG");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let candidates = cli_config_candidates_with(env_override.as_deref(), home.as_deref());
    import_cli_config_from_paths(&candidates)
}

/// Reads and validates the first existing CLI config file from `candidates`.
pub fn import_cli_config_from_paths(
    candidates: &[PathBuf],
) -> Result<ImportedCliConfig, SettingsError> {
    for path in candidates {
        match fs::read_to_string(path) {
            Ok(raw) => {
                let parsed: CliConfigFile =
                    serde_json::from_str(&raw).map_err(|source| SettingsError::Json {
                        path: path.clone(),
                        source,
                    })?;
                let grpc_url = if !parsed.grpc_url.trim().is_empty() {
                    parsed.grpc_url.trim().to_string()
                } else {
                    parsed.url.trim().to_string()
                };
                if grpc_url.is_empty() {
                    return Err(SettingsError::MissingCliUrl(path.clone()));
                }
                let token = parsed.token.trim().to_string();
                if token.is_empty() {
                    return Err(SettingsError::MissingCliToken(path.clone()));
                }
                return Ok(ImportedCliConfig {
                    grpc_url,
                    token,
                    source_path: path.clone(),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(SettingsError::Io {
                    path: path.clone(),
                    source,
                });
            }
        }
    }
    Err(SettingsError::CliConfigNotFound)
}
