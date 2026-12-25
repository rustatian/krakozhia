//! Environment-driven server configuration.

use std::fmt;

use anyhow::{Context, Result};
use krakozhia_protocol::temporal::{DEFAULT_TEMPORAL_NAMESPACE, WORKFLOW_QUEUE};

/// Validated runtime configuration for `krakozhia-server`.
#[derive(Clone)]
pub struct ServerConfig {
    /// PostgreSQL DSN for the 4 knowledge base tables.
    pub db_dsn: String,
    /// TCP bind address.
    pub listen_addr: String,
    /// Optional Temporal gRPC frontend address.
    pub temporal_address: String,
    /// Temporal namespace name.
    pub temporal_namespace: String,
    /// Temporal workflow task queue name.
    pub temporal_task_queue: String,
}

impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerConfig")
            .field("db_dsn", &"<redacted>")
            .field("listen_addr", &self.listen_addr)
            .field("temporal_address", &self.temporal_address)
            .field("temporal_namespace", &self.temporal_namespace)
            .field("temporal_task_queue", &self.temporal_task_queue)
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
        Ok(Self {
            db_dsn,
            listen_addr: env_or_default("KRAKOZHIA_LISTEN", "127.0.0.1:8080"),
            temporal_address: env_trimmed("KRAKOZHIA_TEMPORAL_ADDRESS"),
            temporal_namespace: env_or_default(
                "KRAKOZHIA_TEMPORAL_NAMESPACE",
                DEFAULT_TEMPORAL_NAMESPACE,
            ),
            temporal_task_queue: env_or_default("KRAKOZHIA_TEMPORAL_TASK_QUEUE", WORKFLOW_QUEUE),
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
