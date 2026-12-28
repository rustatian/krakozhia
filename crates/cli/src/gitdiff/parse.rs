//! Parsing of `git diff --raw -z`, `--numstat -z`, and NUL-delimited file lists.

use std::collections::HashMap;

use anyhow::{Result, bail};
use krakozhia_protocol::review::FileChangeType;

pub(super) struct GitDiffEntry {
    pub(super) path: String,
    pub(super) old_path: String,
    pub(super) old_mode: String,
    pub(super) new_mode: String,
    pub(super) change_type: FileChangeType,
    pub(super) before_sha: String,
}

#[derive(Default, Clone, Copy)]
pub(super) struct GitNumstatEntry {
    pub(super) added: i32,
    pub(super) deleted: i32,
    pub(super) binary: bool,
}

fn normalize_git_blob_sha(raw: &str) -> String {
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
    let mut iter = tokens.into_iter();

    while let Some(meta) = iter.next() {
        if meta.is_empty() {
            continue;
        }
        let Some(trimmed) = meta.strip_prefix(':') else {
            bail!("unexpected git diff --raw metadata token {meta:?}");
        };
        let mut fields = trimmed.split_whitespace();
        let (
            Some(old_mode),
            Some(new_mode),
            Some(before_sha),
            Some(_after_sha),
            Some(status),
            None,
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            bail!("invalid git diff --raw metadata token {meta:?}");
        };

        let mut entry = GitDiffEntry {
            path: String::new(),
            old_path: String::new(),
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            change_type: FileChangeType::Modified,
            before_sha: normalize_git_blob_sha(before_sha),
        };
        match status.as_bytes()[0] {
            b'R' | b'C' => {
                let (Some(old_path), Some(new_path)) = (iter.next(), iter.next()) else {
                    bail!("unexpected end of git diff --raw output at {status:?}");
                };
                entry.old_path = old_path;
                entry.path = new_path;
                entry.change_type = if status.starts_with('C') {
                    FileChangeType::Added
                } else {
                    FileChangeType::Renamed
                };
            }
            code => {
                let Some(path) = iter.next() else {
                    bail!("unexpected end of git diff --raw output after {status:?}");
                };
                entry.path = path;
                entry.change_type = match code {
                    b'A' => FileChangeType::Added,
                    b'D' => FileChangeType::Deleted,
                    _ => FileChangeType::Modified,
                };
            }
        }
        entries.push(entry);
    }
    Ok(entries)
}

pub(super) fn parse_git_numstat(raw: &[u8]) -> HashMap<String, GitNumstatEntry> {
    let tokens = parse_git_null_list(raw);
    let mut out = HashMap::with_capacity(tokens.len());
    let mut iter = tokens.into_iter();

    while let Some(tok) = iter.next() {
        let Some((added_raw, rest)) = tok.split_once('\t') else {
            continue;
        };
        let Some((deleted_raw, path_raw)) = rest.split_once('\t') else {
            continue;
        };
        let file_path = if path_raw.is_empty() {
            // Renamed entries emit `<added>\t<deleted>\t\0<old>\0<new>\0`.
            let _old = iter.next();
            let Some(new_path) = iter.next() else {
                break;
            };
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
    let trimmed = raw.strip_suffix(&[0]).unwrap_or(raw);
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed
        .split(|b| *b == 0)
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}
