//! Process spawn specifications and concurrency caps for supported LSP servers.

use std::path::Path;

use serde_json::{Value, json};

use super::targets::LspLanguage;
use crate::config::LspConfig;
use crate::error::LspServiceError;

pub(super) struct SpawnSpec {
    pub program: String,
    pub args: Vec<String>,
    pub envs: Vec<(String, String)>,
    pub init_options: Value,
}

pub(super) fn spawn_spec(
    language: LspLanguage,
    cfg: &LspConfig,
    ws_dir: &Path,
    compile_db_dir: Option<&Path>,
) -> Result<SpawnSpec, LspServiceError> {
    match language {
        LspLanguage::Rust => Ok(SpawnSpec {
            program: cfg.binaries.rust_analyzer.clone(),
            args: Vec::new(),
            envs: cfg.cargo_env(ws_dir),
            init_options: json!({
                "numThreads": cfg.max_jobs,
                "checkOnSave": false,
                "cargo": {
                    "buildScripts": { "enable": true },
                    "targetDir": true
                },
                "procMacro": { "enable": true },
                "files": { "watcher": "client" }
            }),
        }),
        LspLanguage::Go => Ok(SpawnSpec {
            program: cfg.binaries.gopls.clone(),
            args: vec!["serve".to_string()],
            envs: cfg.go_env(),
            init_options: json!({}),
        }),
        LspLanguage::TypeScript => Ok(SpawnSpec {
            program: cfg.binaries.typescript_server.clone(),
            args: vec!["--lsp".to_string(), "--stdio".to_string()],
            envs: cfg.pnpm_env(),
            init_options: json!({}),
        }),
        LspLanguage::C => {
            let db_dir = compile_db_dir.ok_or_else(|| {
                LspServiceError::Unavailable("compile_commands.json unavailable".to_string())
            })?;
            Ok(SpawnSpec {
                program: cfg.binaries.clangd.clone(),
                args: vec![
                    "--background-index".to_string(),
                    "--clang-tidy=false".to_string(),
                    format!("-j={}", cfg.max_jobs),
                    format!("--compile-commands-dir={}", db_dir.display()),
                ],
                envs: Vec::new(),
                init_options: json!({}),
            })
        }
        LspLanguage::Swift => Ok(SpawnSpec {
            program: cfg.binaries.sourcekit_lsp.clone(),
            args: Vec::new(),
            envs: Vec::new(),
            init_options: json!({}),
        }),
    }
}
