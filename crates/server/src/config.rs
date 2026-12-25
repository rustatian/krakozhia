//! Environment-driven server configuration.

use std::fmt;

use anyhow::{Context, Result};
use krakozhia_artifacts::S3Config;
use krakozhia_protocol::temporal::WORKFLOW_QUEUE;
use krakozhia_protocol::url::{DEFAULT_SERVER_URL, normalize_server_url};

/// Validated runtime configuration for `krakozhia-server`.
#[derive(Clone)]
pub struct ServerConfig {
    /// PostgreSQL DSN.
    pub db_dsn: String,
    /// TCP bind address.
    pub listen_addr: String,
    /// Canonical normalized public base URL.
    pub public_url: String,
    /// Optional Temporal gRPC frontend address.
    pub temporal_address: String,
    /// Temporal namespace name.
    pub temporal_namespace: String,
    /// Temporal workflow task queue name.
    pub temporal_task_queue: String,
    /// Optional Temporal Web UI base URL.
    pub temporal_ui_url: String,
    /// RustFS S3-compatible bucket configuration.
    pub s3: S3Config,
}

impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerConfig")
            .field("db_dsn", &"<redacted>")
            .field("listen_addr", &self.listen_addr)
            .field("public_url", &self.public_url)
            .field("temporal_address", &self.temporal_address)
            .field("temporal_namespace", &self.temporal_namespace)
            .field("temporal_task_queue", &self.temporal_task_queue)
            .field("temporal_ui_url", &self.temporal_ui_url)
            .field("s3", &self.s3)
            .finish()
    }
}

impl ServerConfig {
    /// Loads server configuration from process environment variables.
    pub fn from_env() -> Result<Self> {
        let db_dsn = std::env::var("KRAKOZHIA_DB_DSN")
            .context("KRAKOZHIA_DB_DSN environment variable is required")?;
        if db_dsn.trim().is_empty() {
            anyhow::bail!("KRAKOZHIA_DB_DSN must not be empty");
        }
        let listen_addr = env_or_default("KRAKOZHIA_LISTEN", "127.0.0.1:8080");
        let raw_public_url = env_or_default("KRAKOZHIA_PUBLIC_URL", DEFAULT_SERVER_URL);
        let public_url =
            normalize_server_url(&raw_public_url).context("invalid KRAKOZHIA_PUBLIC_URL")?;
        let s3 = S3Config::from_env().context("invalid KRAKOZHIA_S3_* configuration")?;

        Ok(Self {
            db_dsn,
            listen_addr,
            public_url,
            temporal_address: env_trimmed("KRAKOZHIA_TEMPORAL_ADDRESS"),
            temporal_namespace: env_or_default("KRAKOZHIA_TEMPORAL_NAMESPACE", "default"),
            temporal_task_queue: env_or_default("KRAKOZHIA_TEMPORAL_TASK_QUEUE", WORKFLOW_QUEUE),
            temporal_ui_url: env_trimmed("KRAKOZHIA_TEMPORAL_UI_URL"),
            s3,
        })
    }
}

fn env_trimmed(key: &str) -> String {
    std::env::var(key)
        .map(|value| value.trim().to_string())
        .unwrap_or_default()
}

fn env_or_default(key: &str, default: &str) -> String {
    let value = env_trimmed(key);
    if value.is_empty() {
        default.to_string()
    } else {
        value
    }
}
