//! Automatic `compile_commands.json` generator for C and C++ repositories.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use krakozhia_artifacts::{create_dir_all_private, write_file_atomic};
use serde::Serialize;
use walkdir::{DirEntry, WalkDir};

use crate::error::LspServiceError;
use crate::process::run_command_bounded;

const MAX_HEADER_INCLUDE_DIRS: usize = 64;
const MAX_PHP_CONFIG_OUTPUT_BYTES: usize = 16 * 1024;

#[derive(Serialize)]
struct CompileCommandEntry {
    directory: String,
    file: String,
    arguments: Vec<String>,
}

/// Ensures a `compile_commands.json` directory exists for C/C++ files inside `repo_dir`.
pub(crate) async fn ensure_compile_commands(
    repo_dir: &Path,
    out_dir: &Path,
    php_config_bin: &str,
) -> Result<Option<PathBuf>, LspServiceError> {
    if repo_dir.join("compile_commands.json").is_file() {
        return Ok(Some(repo_dir.to_path_buf()));
    }

    let mut c_sources = Vec::new();
    let mut cpp_sources = Vec::new();
    let mut include_dirs = BTreeSet::new();

    for entry in WalkDir::new(repo_dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(should_visit_entry)
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("c") => c_sources.push(path.to_path_buf()),
            Some("cc" | "cpp" | "cxx") => cpp_sources.push(path.to_path_buf()),
            Some("h" | "hh" | "hpp" | "hxx") => {
                if include_dirs.len() < MAX_HEADER_INCLUDE_DIRS
                    && let Some(parent) = path.parent()
                {
                    include_dirs.insert(parent.to_path_buf());
                }
            }
            _ => {}
        }
    }

    if c_sources.is_empty() && cpp_sources.is_empty() {
        return Ok(None);
    }

    c_sources.sort();
    cpp_sources.sort();
    let php_includes = probe_php_includes(php_config_bin, repo_dir).await;
    let dir_str = repo_dir.to_string_lossy().into_owned();

    let mut entries = Vec::with_capacity(c_sources.len() + cpp_sources.len());
    for file in c_sources {
        let file_str = file.to_string_lossy().into_owned();
        let mut args = vec![
            "clang".to_string(),
            "-std=gnu23".to_string(),
            format!("-I{dir_str}"),
        ];
        args.extend(php_includes.iter().cloned());
        for inc in &include_dirs {
            args.push(format!("-I{}", inc.display()));
        }
        args.push("-c".to_string());
        args.push(file_str.clone());
        entries.push(CompileCommandEntry {
            directory: dir_str.clone(),
            file: file_str,
            arguments: args,
        });
    }
    for file in cpp_sources {
        let file_str = file.to_string_lossy().into_owned();
        let mut args = vec![
            "clang++".to_string(),
            "-std=c++23".to_string(),
            format!("-I{dir_str}"),
        ];
        for inc in &include_dirs {
            args.push(format!("-I{}", inc.display()));
        }
        args.push("-c".to_string());
        args.push(file_str.clone());
        entries.push(CompileCommandEntry {
            directory: dir_str.clone(),
            file: file_str,
            arguments: args,
        });
    }

    create_dir_all_private(out_dir)?;
    let encoded = serde_json::to_vec_pretty(&entries).map_err(|err| {
        LspServiceError::Internal(format!("compile_commands encode failed: {err}"))
    })?;
    write_file_atomic(
        &out_dir.join("compile_commands.json"),
        &encoded,
        0o600,
        true,
    )?;
    Ok(Some(out_dir.to_path_buf()))
}

fn should_visit_entry(entry: &DirEntry) -> bool {
    if entry.depth() == 0 || !entry.file_type().is_dir() {
        return true;
    }
    let name = entry.file_name().to_str().unwrap_or("");
    !matches!(
        name,
        "target" | "node_modules" | ".git" | "vendor" | ".build"
    )
}

async fn probe_php_includes(php_config_bin: &str, cwd: &Path) -> Vec<String> {
    let args = vec!["--includes".to_string()];
    let Ok(output) = run_command_bounded(
        php_config_bin,
        &args,
        cwd,
        &[],
        MAX_PHP_CONFIG_OUTPUT_BYTES,
        MAX_PHP_CONFIG_OUTPUT_BYTES,
        Duration::from_secs(5),
    )
    .await
    else {
        return Vec::new();
    };
    if output.timed_out || output.exit_code != Some(0) {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .split_whitespace()
        .filter(|token| token.starts_with("-I") && token.len() > 2)
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn compile_db_reuses_existing_skips_non_c_and_generates_with_php_includes() {
        let tmp = TempDir::new().unwrap();
        let out_dir = tmp.path().join("meta");

        let rust_repo = tmp.path().join("rust-only");
        fs::create_dir_all(rust_repo.join("src")).unwrap();
        fs::write(rust_repo.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        assert_eq!(
            ensure_compile_commands(&rust_repo, &out_dir, "/nonexistent/php-config")
                .await
                .unwrap(),
            None
        );

        let existing_repo = tmp.path().join("with-db");
        fs::create_dir_all(&existing_repo).unwrap();
        fs::write(existing_repo.join("compile_commands.json"), "[]").unwrap();
        assert_eq!(
            ensure_compile_commands(&existing_repo, &out_dir, "/nonexistent/php-config")
                .await
                .unwrap(),
            Some(existing_repo)
        );

        let c_repo = tmp.path().join("rapira");
        fs::create_dir_all(c_repo.join("src/ext")).unwrap();
        fs::create_dir_all(c_repo.join("target/generated")).unwrap();
        fs::write(
            c_repo.join("src/ext/bridge.c"),
            "int main(void) { return 0; }\n",
        )
        .unwrap();
        fs::write(c_repo.join("src/ext/bridge.h"), "#pragma once\n").unwrap();
        fs::write(c_repo.join("src/ext/helper.cpp"), "int f() { return 1; }\n").unwrap();
        fs::write(
            c_repo.join("target/generated/skip.c"),
            "int skip(void) { return 0; }\n",
        )
        .unwrap();

        let mock_php = tmp.path().join("mock-php-config");
        fs::write(
            &mock_php,
            "#!/bin/sh\nprintf '%s\\n' '-I/opt/php-zts/include/php -I/opt/php-zts/include/php/Zend'\n",
        )
        .unwrap();
        fs::set_permissions(&mock_php, fs::Permissions::from_mode(0o755)).unwrap();

        let db_dir = ensure_compile_commands(&c_repo, &out_dir, &mock_php.to_string_lossy())
            .await
            .unwrap()
            .expect("compile_commands.json generated");
        assert_eq!(db_dir, out_dir);

        let raw = fs::read_to_string(db_dir.join("compile_commands.json")).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let entries = parsed.as_array().unwrap();
        assert_eq!(entries.len(), 2);

        let c_args = entries[0]["arguments"].as_array().unwrap();
        assert!(c_args.iter().any(|v| v == "-std=gnu23"));
        assert!(
            c_args
                .iter()
                .any(|v| v == "-I/opt/php-zts/include/php/Zend")
        );
        let cpp_args = entries[1]["arguments"].as_array().unwrap();
        assert!(cpp_args.iter().any(|v| v == "-std=c++23"));
    }
}
