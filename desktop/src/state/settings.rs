use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::theme::ThemePreference;

/// Default gRPC endpoint presented on initial launch.
pub const DEFAULT_GRPC_URL: &str = "grpcs://kb-grpc.lab.rustatian.me:9090";

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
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

        let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or("settings.json");
        let tmp_path =
            path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|source| SettingsError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        if let Err(source) = file
            .write_all(encoded.as_bytes())
            .and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return Err(SettingsError::Io {
                path: tmp_path,
                source,
            });
        }
        drop(file);
        if let Err(source) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(SettingsError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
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
#[derive(Clone, PartialEq, Eq)]
pub struct ImportedCliConfig {
    pub grpc_url: String,
    pub token: String,
    pub source_path: PathBuf,
}

impl std::fmt::Debug for ImportedCliConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportedCliConfig")
            .field("grpc_url", &self.grpc_url)
            .field("token", &"[REDACTED]")
            .field("source_path", &self.source_path)
            .finish()
    }
}

#[derive(Deserialize)]
struct CliConfigFile {
    #[serde(default)]
    url: String,
    #[serde(default)]
    grpc_url: String,
    #[serde(default)]
    token: String,
}

/// Builds candidate CLI config paths from `KRAKOZHIA_CONFIG`,
/// `~/Library/Application Support/krakozhia/config.json`, and `~/.config/krakozhia/config.json`.
fn cli_config_candidates_with(env_override: Option<&OsStr>, home: Option<&Path>) -> Vec<PathBuf> {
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

/// Returns candidate CLI config paths from `KRAKOZHIA_CONFIG` and `HOME`.
pub fn cli_config_candidates() -> Vec<PathBuf> {
    let env_override = std::env::var_os("KRAKOZHIA_CONFIG");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    cli_config_candidates_with(env_override.as_deref(), home.as_deref())
}

/// Reads and validates the first existing CLI config file from `candidates`.
pub(crate) fn import_cli_config_from_paths(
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn settings_defaults_roundtrip_permissions_and_corrupt_json() {
        let dir = tempfile::tempdir().expect("create tempdir");
        let path = dir.path().join("krakozhia").join("settings.json");

        let missing = DesktopSettings::load_from(&path).expect("load missing settings");
        assert_eq!(missing.grpc_url, DEFAULT_GRPC_URL);
        assert_eq!(missing.theme, ThemePreference::Dark);
        assert!(!missing.rail_collapsed);
        assert!(missing.repo_map.is_empty());

        let mut repo_map = BTreeMap::new();
        repo_map.insert(
            "rustatian/krakozhia".to_string(),
            "/Users/valery/projects/krakozhia".to_string(),
        );
        let updated = DesktopSettings {
            grpc_url: "grpcs://kb-grpc.lab.rustatian.me:9090".to_string(),
            theme: ThemePreference::Light,
            rail_collapsed: true,
            repo_map,
        };
        updated.save_to(&path).expect("save settings.json");

        let mode = fs::metadata(&path)
            .expect("stat settings.json")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "settings.json must keep 0600 permissions");

        let raw = fs::read_to_string(&path).expect("read saved settings.json");
        assert!(
            !raw.contains("token"),
            "settings.json must never store secrets"
        );

        let reloaded = DesktopSettings::load_from(&path).expect("reload settings.json");
        assert_eq!(reloaded, updated);

        fs::write(&path, "{not valid json").expect("write corrupt settings");
        let corrupt = DesktopSettings::load_from(&path);
        assert!(matches!(corrupt, Err(SettingsError::Json { .. })));
    }

    #[test]
    fn cli_config_candidates_follow_override_then_macos_then_xdg() {
        let override_path = Path::new("/tmp/custom-krakozhia.json");
        let home = Path::new("/Users/tester");

        let with_override = cli_config_candidates_with(Some(override_path.as_os_str()), Some(home));
        assert_eq!(
            with_override,
            vec![
                PathBuf::from("/tmp/custom-krakozhia.json"),
                PathBuf::from("/Users/tester/Library/Application Support/krakozhia/config.json"),
                PathBuf::from("/Users/tester/.config/krakozhia/config.json"),
            ]
        );

        let without_override = cli_config_candidates_with(None, Some(home));
        assert_eq!(
            without_override,
            vec![
                PathBuf::from("/Users/tester/Library/Application Support/krakozhia/config.json"),
                PathBuf::from("/Users/tester/.config/krakozhia/config.json"),
            ]
        );
    }

    #[test]
    fn import_cli_config_precedence_and_validation_table() {
        enum ExpectedImport {
            Url(&'static str),
            MissingToken,
            MissingUrl,
            NotFound,
            Json,
        }

        struct ImportCase {
            name: &'static str,
            first_json: Option<&'static str>,
            second_json: Option<&'static str>,
            expected: ExpectedImport,
        }

        let cases = [
            ImportCase {
                name: "prefers grpc_url over url",
                first_json: Some(
                    r#"{"url":"https://kb.lab.rustatian.me","grpc_url":"grpcs://kb-grpc.lab.rustatian.me:9090","token":"tok-1"}"#,
                ),
                second_json: Some(r#"{"url":"https://fallback.example","token":"tok-2"}"#),
                expected: ExpectedImport::Url("grpcs://kb-grpc.lab.rustatian.me:9090"),
            },
            ImportCase {
                name: "falls back to url when grpc_url empty",
                first_json: None,
                second_json: Some(
                    r#"{"url":"https://kb.lab.rustatian.me","grpc_url":"","token":"tok-2"}"#,
                ),
                expected: ExpectedImport::Url("https://kb.lab.rustatian.me"),
            },
            ImportCase {
                name: "rejects missing token",
                first_json: Some(
                    r#"{"grpc_url":"grpcs://kb-grpc.lab.rustatian.me:9090","token":""}"#,
                ),
                second_json: None,
                expected: ExpectedImport::MissingToken,
            },
            ImportCase {
                name: "rejects missing both urls",
                first_json: Some(r#"{"token":"tok-3"}"#),
                second_json: None,
                expected: ExpectedImport::MissingUrl,
            },
            ImportCase {
                name: "missing all files returns error",
                first_json: None,
                second_json: None,
                expected: ExpectedImport::NotFound,
            },
            ImportCase {
                name: "malformed json rejected",
                first_json: Some("{not json"),
                second_json: None,
                expected: ExpectedImport::Json,
            },
        ];

        for case in cases {
            let dir = tempfile::tempdir().expect("create tempdir");
            let first = dir.path().join("first.json");
            let second = dir.path().join("second.json");
            if let Some(body) = case.first_json {
                fs::write(&first, body).expect("write first.json");
            }
            if let Some(body) = case.second_json {
                fs::write(&second, body).expect("write second.json");
            }

            let actual = import_cli_config_from_paths(&[first, second]);
            match case.expected {
                ExpectedImport::Url(want_url) => {
                    let imported =
                        actual.unwrap_or_else(|err| panic!("case '{}' failed: {err}", case.name));
                    assert_eq!(imported.grpc_url, want_url, "case '{}'", case.name);
                }
                ExpectedImport::MissingToken => assert!(
                    matches!(actual, Err(SettingsError::MissingCliToken(_))),
                    "case '{}': expected MissingCliToken, got {actual:?}",
                    case.name
                ),
                ExpectedImport::MissingUrl => assert!(
                    matches!(actual, Err(SettingsError::MissingCliUrl(_))),
                    "case '{}': expected MissingCliUrl, got {actual:?}",
                    case.name
                ),
                ExpectedImport::NotFound => assert!(
                    matches!(actual, Err(SettingsError::CliConfigNotFound)),
                    "case '{}': expected CliConfigNotFound, got {actual:?}",
                    case.name
                ),
                ExpectedImport::Json => assert!(
                    matches!(actual, Err(SettingsError::Json { .. })),
                    "case '{}': expected Json, got {actual:?}",
                    case.name
                ),
            }
        }
    }

    #[test]
    fn imported_cli_config_debug_redacts_token() {
        let imported = ImportedCliConfig {
            grpc_url: "grpcs://kb-grpc.lab.rustatian.me:9090".to_string(),
            token: "super-secret-cli-token".to_string(),
            source_path: PathBuf::from("/tmp/config.json"),
        };
        let rendered = format!("{imported:?}");
        assert!(rendered.contains("[REDACTED]"));
        assert!(!rendered.contains("super-secret-cli-token"));
    }
}
