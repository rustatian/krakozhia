//! Environment-driven configuration for `krakozhia-kb`.

use std::fmt;

use anyhow::{Context, Result};

/// Validated runtime configuration for `krakozhia-kb`.
#[derive(Clone)]
pub struct KbConfig {
    /// PostgreSQL DSN for the 4 knowledge base tables.
    pub db_dsn: String,
    /// TCP bind address.
    pub listen_addr: String,
}

impl fmt::Debug for KbConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KbConfig")
            .field("db_dsn", &"<redacted>")
            .field("listen_addr", &self.listen_addr)
            .finish()
    }
}

impl KbConfig {
    /// Loads KB server configuration from process environment variables.
    pub fn from_env() -> Result<Self> {
        let db_dsn = std::env::var("KRAKOZHIA_DB_DSN")
            .context("KRAKOZHIA_DB_DSN environment variable is required")?;
        if db_dsn.trim().is_empty() {
            anyhow::bail!("KRAKOZHIA_DB_DSN must not be empty");
        }
        let listen_addr = std::env::var("KRAKOZHIA_LISTEN")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "127.0.0.1:8080".to_string());
        Ok(Self {
            db_dsn,
            listen_addr,
        })
    }
}
