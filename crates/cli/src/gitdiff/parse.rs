//! Parsing of `git diff --raw -z`, `--numstat -z`, and NUL-delimited file lists.

use std::collections::HashMap;

use anyhow::{Result, bail};
use krakozhia_protocol::review::FileChangeType;

pub(super) struct GitDiffEntry {
    pub(super) path: String,
    pub(super) old_path: String,
    pub(super) change_type: FileChangeType,
    pub(super) before_sha: String,
    pub(super) after_sha: String,
}

#[derive(Default, Clone, Copy)]
pub(super) struct GitNumstatEntry {
    pub(super) added: i32,
    pub(super) deleted: i32,
    pub(super) binary: bool,
}

pub(super) fn normalize_git_blob_sha(raw: &str) -> String {
    let clean = raw.trim();
    if clean.is_empty() || clean.bytes().all(|b| b == b'0') {
        String::new()
    } else {
        clean.to_string()
    }
}

pub(super) fn parse_git_raw(raw: &[u8]) -> Result<Vec<GitDiffEntry>> {
    let tokens = parse_git_null_list(raw);
    let mut entries = Vec::with_capacity(tokens.len() / 2);
    let mut idx = 0usize;

    while idx < tokens.len() {
        let meta = &tokens[idx];
        idx += 1;
        if meta.is_empty() {
            continue;
        }
        let Some(trimmed) = meta.strip_prefix(':') else {
            bail!("unexpected git diff --raw metadata token {meta:?}");
        };
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() != 5 || fields[4].is_empty() {
            bail!("invalid git diff --raw metadata token {meta:?}");
        }
        let before_sha = normalize_git_blob_sha(fields[2]);
        let after_sha = normalize_git_blob_sha(fields[3]);
        let status = fields[4];

        match status.as_bytes()[0] {
            b'R' | b'C' => {
                if idx + 1 >= tokens.len() {
                    bail!("unexpected end of git diff --raw output at {status:?}");
                }
                let old_path = tokens[idx].clone();
                let new_path = tokens[idx + 1].clone();
                idx += 2;
                entries.push(GitDiffEntry {
                    path: new_path,
                    old_path,
                    change_type: if status.starts_with('C') {
                        FileChangeType::Added
                    } else {
                        FileChangeType::Renamed
                    },
                    before_sha,
                    after_sha,
                });
            }
            b'A' => {
                if idx >= tokens.len() {
                    bail!("unexpected end of git diff --raw output after A");
                }
                entries.push(GitDiffEntry {
                    path: tokens[idx].clone(),
                    old_path: String::new(),
                    change_type: FileChangeType::Added,
                    before_sha,
                    after_sha,
                });
                idx += 1;
            }
            b'D' => {
                if idx >= tokens.len() {
                    bail!("unexpected end of git diff --raw output after D");
                }
                entries.push(GitDiffEntry {
                    path: tokens[idx].clone(),
                    old_path: String::new(),
                    change_type: FileChangeType::Deleted,
                    before_sha,
                    after_sha,
                });
                idx += 1;
            }
            _ => {
                if idx >= tokens.len() {
                    bail!("unexpected end of git diff --raw output after {status:?}");
                }
                entries.push(GitDiffEntry {
                    path: tokens[idx].clone(),
                    old_path: String::new(),
                    change_type: FileChangeType::Modified,
                    before_sha,
                    after_sha,
                });
                idx += 1;
            }
        }
    }
    Ok(entries)
}

pub(super) fn parse_git_numstat(raw: &[u8]) -> HashMap<String, GitNumstatEntry> {
    let tokens = parse_git_null_list(raw);
    let mut out = HashMap::with_capacity(tokens.len());
    let mut idx = 0usize;

    while idx < tokens.len() {
        let tok = &tokens[idx];
        idx += 1;
        let Some((added_raw, rest)) = tok.split_once('\t') else {
            continue;
        };
        let Some((deleted_raw, path_raw)) = rest.split_once('\t') else {
            continue;
        };
        let file_path = if path_raw.is_empty() {
            if idx + 1 >= tokens.len() {
                break;
            }
            let new_path = tokens[idx + 1].clone();
            idx += 2;
            new_path
        } else {
            path_raw.to_string()
        };

        let entry = if added_raw == "-" || deleted_raw == "-" {
            GitNumstatEntry {
                added: 0,
                deleted: 0,
                binary: true,
            }
        } else {
            GitNumstatEntry {
                added: added_raw.parse().unwrap_or(0),
                deleted: deleted_raw.parse().unwrap_or(0),
                binary: false,
            }
        };
        out.insert(file_path, entry);
    }
    out
}

pub(super) fn parse_git_null_list(raw: &[u8]) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    let trimmed = raw.strip_suffix(&[0]).unwrap_or(raw);
    let parts: Vec<&[u8]> = trimmed.split(|b| *b == 0).collect();
    if parts.len() == 1 && parts[0].is_empty() {
        return Vec::new();
    }
    parts
        .into_iter()
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}
