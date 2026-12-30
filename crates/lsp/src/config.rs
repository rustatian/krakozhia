//! Environment configuration for `krakozhia-lsp`.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use crate::error::LspServiceError;

const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:8090";
const DEFAULT_CACHE_DIR: &str = "/cache";
const DEFAULT_MAX_JOBS: usize = 12;
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 1200;
const DEFAULT_WARM_TIMEOUT_SECS: u64 = 45;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
const DEFAULT_DIAGNOSTIC_TIMEOUT_SECS: u64 = 180;
const DEFAULT_LRU_HIGH_WATER_PCT: u64 = 80;
const DEFAULT_MAX_WORKSPACES: usize = 16;
const DEFAULT_PHP_CONFIG_BIN: &str = "/opt/php-zts/bin/php-config";
const DEFAULT_PHP_INCLUDE_DIR: &str = "/opt/php-zts/include";
const DEFAULT_AST_GREP_BIN: &str = "ast-grep";
const CACHE_SUBDIRS: &[&str] = &[
    "home",
    "xdg-cache",
    "xdg-config",
    "xdg-data",
    "npm",
    "golangci-lint",
    "ruff",
    "cargo",
    "gomod",
    "gobuild",
    "go",
    "pnpm",
    "kubeconform",
    "workspaces",
];

/// Binary paths or executable names for supported LSP servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspBinaries {
    pub rust_analyzer: String,
    pub gopls: String,
    pub typescript_server: String,
    pub clangd: String,
    pub sourcekit_lsp: String,
}

impl Default for LspBinaries {
    fn default() -> Self {
        Self {
            rust_analyzer: "rust-analyzer".to_string(),
            gopls: "gopls".to_string(),
            typescript_server: "tsc".to_string(),
            clangd: "clangd".to_string(),
            sourcekit_lsp: "sourcekit-lsp".to_string(),
        }
    }
}

/// Runtime configuration for `krakozhia-lsp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspConfig {
    pub listen_addr: String,
    pub cache_dir: PathBuf,
    pub max_jobs: usize,
    pub idle_timeout: Duration,
    pub warm_timeout: Duration,
    pub request_timeout: Duration,
    pub diagnostic_timeout: Duration,
    pub lru_high_water_pct: u64,
    pub max_workspaces: usize,
    pub php_config_bin: String,
    pub ast_grep_bin: String,
    pub allow_dependency_roots: Vec<PathBuf>,
    pub binaries: LspBinaries,
}

impl LspConfig {
    /// Loads configuration from process environment variables.
    pub fn from_env() -> Result<Self, LspServiceError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Loads configuration via a lookup callback for deterministic tests.
    pub fn from_lookup<F>(mut lookup: F) -> Result<Self, LspServiceError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let listen_addr = non_empty(lookup("KRAKOZHIA_LISTEN"))
            .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_string());
        let cache_dir = PathBuf::from(
            non_empty(lookup("KRAKOZHIA_LSP_CACHE_DIR"))
                .unwrap_or_else(|| DEFAULT_CACHE_DIR.to_string()),
        );
        let max_jobs = parse_bounded(
            &mut lookup,
            "KRAKOZHIA_LSP_MAX_JOBS",
            DEFAULT_MAX_JOBS,
            1,
            64,
        )?;
        let idle_timeout = Duration::from_secs(parse_bounded(
            &mut lookup,
            "KRAKOZHIA_LSP_IDLE_TIMEOUT_SECS",
            DEFAULT_IDLE_TIMEOUT_SECS,
            1,
            86_400,
        )?);
        let warm_timeout = Duration::from_secs(parse_bounded(
            &mut lookup,
            "KRAKOZHIA_LSP_WARM_TIMEOUT_SECS",
            DEFAULT_WARM_TIMEOUT_SECS,
            1,
            600,
        )?);
        let request_timeout = Duration::from_secs(parse_bounded(
            &mut lookup,
            "KRAKOZHIA_LSP_REQUEST_TIMEOUT_SECS",
            DEFAULT_REQUEST_TIMEOUT_SECS,
            1,
            300,
        )?);
        let diagnostic_timeout = Duration::from_secs(parse_bounded(
            &mut lookup,
            "KRAKOZHIA_LSP_DIAGNOSTIC_TIMEOUT_SECS",
            DEFAULT_DIAGNOSTIC_TIMEOUT_SECS,
            1,
            1800,
        )?);
        let lru_high_water_pct = parse_bounded(
            &mut lookup,
            "KRAKOZHIA_LSP_LRU_HIGH_WATER_PCT",
            DEFAULT_LRU_HIGH_WATER_PCT,
            1,
            99,
        )?;
        let max_workspaces = parse_bounded(
            &mut lookup,
            "KRAKOZHIA_LSP_MAX_WORKSPACES",
            DEFAULT_MAX_WORKSPACES,
            1,
            1024,
        )?;
        let php_config_bin = non_empty(lookup("KRAKOZHIA_LSP_PHP_CONFIG"))
            .unwrap_or_else(|| DEFAULT_PHP_CONFIG_BIN.to_string());
        let ast_grep_bin = non_empty(lookup("KRAKOZHIA_LSP_AST_GREP_BIN"))
            .unwrap_or_else(|| DEFAULT_AST_GREP_BIN.to_string());

        let mut allow_dependency_roots = vec![
            cache_dir.join("cargo/registry/src"),
            cache_dir.join("gomod"),
            PathBuf::from(DEFAULT_PHP_INCLUDE_DIR),
        ];
        if let Some(extra) = non_empty(lookup("KRAKOZHIA_LSP_ALLOW_ROOTS")) {
            for item in extra.split(':') {
                let trimmed = item.trim();
                if !trimmed.is_empty() {
                    let path = PathBuf::from(trimmed);
                    if !allow_dependency_roots.contains(&path) {
                        allow_dependency_roots.push(path);
                    }
                }
            }
        }

        let defaults = LspBinaries::default();
        let binaries = LspBinaries {
            rust_analyzer: non_empty(lookup("KRAKOZHIA_LSP_RUST_ANALYZER_BIN"))
                .unwrap_or(defaults.rust_analyzer),
            gopls: non_empty(lookup("KRAKOZHIA_LSP_GOPLS_BIN")).unwrap_or(defaults.gopls),
            typescript_server: non_empty(lookup("KRAKOZHIA_LSP_TS_SERVER_BIN"))
                .unwrap_or(defaults.typescript_server),
            clangd: non_empty(lookup("KRAKOZHIA_LSP_CLANGD_BIN")).unwrap_or(defaults.clangd),
            sourcekit_lsp: non_empty(lookup("KRAKOZHIA_LSP_SOURCEKIT_BIN"))
                .unwrap_or(defaults.sourcekit_lsp),
        };

        Ok(Self {
            listen_addr,
            cache_dir,
            max_jobs,
            idle_timeout,
            warm_timeout,
            request_timeout,
            diagnostic_timeout,
            lru_high_water_pct,
            max_workspaces,
            php_config_bin,
            ast_grep_bin,
            allow_dependency_roots,
            binaries,
        })
    }

    /// Returns the root directory storing active review workspaces.
    pub fn workspaces_dir(&self) -> PathBuf {
        self.cache_dir.join("workspaces")
    }

    /// Returns the kubeconform schema cache directory.
    pub fn kubeconform_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("kubeconform")
    }

    /// Creates the runtime cache subdirectories with private permissions.
    pub fn ensure_cache_dirs(&self) -> Result<(), LspServiceError> {
        krakozhia_artifacts::create_dir_all_private(&self.cache_dir)?;
        for rel in CACHE_SUBDIRS {
            krakozhia_artifacts::create_dir_all_private(&self.cache_dir.join(rel))?;
        }
        Ok(())
    }

    /// Returns shared Cargo cache and job-cap environment variables for `ws_dir`.
    pub(crate) fn cargo_env(&self, ws_dir: &Path) -> Vec<(String, String)> {
        vec![
            (
                "CARGO_HOME".to_string(),
                self.cache_dir.join("cargo").to_string_lossy().into_owned(),
            ),
            (
                "CARGO_TARGET_DIR".to_string(),
                ws_dir.join("target").to_string_lossy().into_owned(),
            ),
            ("CARGO_BUILD_JOBS".to_string(), self.max_jobs.to_string()),
        ]
    }

    /// Returns shared Go cache and concurrency-cap environment variables.
    pub(crate) fn go_env(&self) -> Vec<(String, String)> {
        vec![
            (
                "GOMODCACHE".to_string(),
                self.cache_dir.join("gomod").to_string_lossy().into_owned(),
            ),
            (
                "GOCACHE".to_string(),
                self.cache_dir
                    .join("gobuild")
                    .to_string_lossy()
                    .into_owned(),
            ),
            (
                "GOPATH".to_string(),
                self.cache_dir.join("go").to_string_lossy().into_owned(),
            ),
            ("GOMAXPROCS".to_string(), self.max_jobs.to_string()),
        ]
    }

    /// Returns shared pnpm store environment variables.
    pub(crate) fn pnpm_env(&self) -> Vec<(String, String)> {
        vec![(
            "PNPM_STORE_DIR".to_string(),
            self.cache_dir.join("pnpm").to_string_lossy().into_owned(),
        )]
    }
}

fn non_empty(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn parse_bounded<T, F>(
    lookup: &mut F,
    name: &str,
    default: T,
    min: T,
    max: T,
) -> Result<T, LspServiceError>
where
    T: FromStr + Ord,
    F: FnMut(&str) -> Option<String>,
{
    let Some(raw) = non_empty(lookup(name)) else {
        return Ok(default);
    };
    let parsed = raw
        .parse::<T>()
        .map_err(|_| LspServiceError::InvalidArgument(format!("{name} must be an integer")))?;
    Ok(parsed.clamp(min, max))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn config_uses_defaults_clamps_bounds_and_applies_overrides() {
        let default_cfg = LspConfig::from_lookup(|_| None).unwrap();
        assert_eq!(default_cfg.listen_addr, "127.0.0.1:8090");
        assert_eq!(default_cfg.cache_dir, PathBuf::from("/cache"));
        assert_eq!(default_cfg.max_jobs, 12);
        assert_eq!(default_cfg.idle_timeout, Duration::from_secs(1200));
        assert_eq!(default_cfg.lru_high_water_pct, 80);
        assert_eq!(default_cfg.max_workspaces, 16);
        assert_eq!(default_cfg.ast_grep_bin, "ast-grep");
        assert_eq!(default_cfg.binaries.rust_analyzer, "rust-analyzer");
        assert_eq!(default_cfg.binaries.typescript_server, "tsc");
        assert_eq!(default_cfg.allow_dependency_roots.len(), 3);

        let overrides = HashMap::from([
            ("KRAKOZHIA_LISTEN", "0.0.0.0:9090"),
            ("KRAKOZHIA_LSP_CACHE_DIR", "/tmp/lsp-cache"),
            ("KRAKOZHIA_LSP_MAX_JOBS", "999"),
            ("KRAKOZHIA_LSP_LRU_HIGH_WATER_PCT", "0"),
            ("KRAKOZHIA_LSP_MAX_WORKSPACES", "0"),
            ("KRAKOZHIA_LSP_ALLOW_ROOTS", "/opt/a:/opt/b:"),
            ("KRAKOZHIA_LSP_AST_GREP_BIN", "/usr/local/bin/ast-grep"),
            ("KRAKOZHIA_LSP_RUST_ANALYZER_BIN", "/custom/ra"),
        ]);
        let cfg = LspConfig::from_lookup(|k| overrides.get(k).map(|v| (*v).to_string())).unwrap();
        assert_eq!(cfg.listen_addr, "0.0.0.0:9090");
        assert_eq!(cfg.max_jobs, 64);
        assert_eq!(cfg.lru_high_water_pct, 1);
        assert_eq!(cfg.max_workspaces, 1);
        assert_eq!(cfg.ast_grep_bin, "/usr/local/bin/ast-grep");
        assert_eq!(cfg.binaries.rust_analyzer, "/custom/ra");
        assert!(
            cfg.allow_dependency_roots
                .contains(&PathBuf::from("/tmp/lsp-cache/cargo/registry/src"))
        );
        assert!(
            cfg.allow_dependency_roots
                .contains(&PathBuf::from("/opt/a"))
        );
        assert!(
            cfg.allow_dependency_roots
                .contains(&PathBuf::from("/opt/b"))
        );

        let invalid = HashMap::from([("KRAKOZHIA_LSP_MAX_JOBS", "many")]);
        assert!(matches!(
            LspConfig::from_lookup(|k| invalid.get(k).map(|v| (*v).to_string())),
            Err(LspServiceError::InvalidArgument(_))
        ));
    }

    #[test]
    fn ensure_cache_dirs_creates_private_runtime_subdirs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cache_dir = tmp.path().join("cache");
        let overrides = HashMap::from([("KRAKOZHIA_LSP_CACHE_DIR", cache_dir.to_str().unwrap())]);
        let cfg = LspConfig::from_lookup(|k| overrides.get(k).map(|v| (*v).to_string())).unwrap();

        cfg.ensure_cache_dirs().unwrap();

        let expected = [
            "home",
            "xdg-cache",
            "xdg-config",
            "xdg-data",
            "npm",
            "golangci-lint",
            "ruff",
            "cargo",
            "gomod",
            "gobuild",
            "go",
            "pnpm",
            "kubeconform",
            "workspaces",
        ];
        for rel in expected {
            let dir = cache_dir.join(rel);
            assert!(dir.is_dir(), "expected dir {}", dir.display());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o700, "expected 0700 on {}", dir.display());
            }
        }
    }
}
