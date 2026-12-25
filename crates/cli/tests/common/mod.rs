#![allow(dead_code)] // Shared across CLI integration test binaries.

use std::path::{Path, PathBuf};
use std::process::Command;

use krakozhia::{RunEnv, run};
use tempfile::TempDir;

pub struct CliRunOutput {
    pub result: anyhow::Result<()>,
    pub stdout: String,
    pub stderr: String,
}

pub struct CwdGuard(pub PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

pub fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn init_repo() -> TempDir {
    let tmp = TempDir::new().expect("create temp repo");
    run_git(tmp.path(), &["init", "-b", "main"]);
    run_git(tmp.path(), &["config", "user.name", "Test User"]);
    run_git(tmp.path(), &["config", "user.email", "test@example.com"]);
    tmp
}

pub async fn run_cli(args: &[&str]) -> CliRunOutput {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let result = {
        let mut env = RunEnv {
            temporal_address: None,
            temporal_namespace: None,
            s3_endpoint: None,
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        run(&owned, &mut env).await
    };
    CliRunOutput {
        result,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    }
}
