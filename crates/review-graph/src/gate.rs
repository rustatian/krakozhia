//! Stage 0 deterministic diff gating and bounded Myers line distance.

use std::collections::{BTreeSet, HashMap, HashSet};

use krakozhia_protocol::audit::AuditPlanBundle;
use krakozhia_protocol::lang::{infer_review_language, normalize_language};
use krakozhia_protocol::review::{FileChangeType, ReviewFile};
use krakozhia_protocol::skill::{ReviewSkillSummary, is_review_lockfile};
use serde::{Deserialize, Serialize};

use crate::bundles::{build_review_file_bundles, bundle_id, clean_posix_path};

/// Maximum non-documentation changed files eligible for the tiny-diff fast path.
pub const TINY_DIFF_MAX_NON_DOC_FILES: usize = 2;
/// Maximum changed lines eligible for the tiny-diff fast path.
pub const TINY_DIFF_MAX_CHANGED_LINES: usize = 60;
/// Edit-distance search cap for Myers O(ND) diff line counting.
pub const MAX_MYERS_EDIT_DISTANCE: usize = 256;

/// Compact metadata for one eligible database-backed review skill.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditSkillCandidate {
    /// Skill slug name.
    pub name: String,
    /// Short skill description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Normalized language filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// Normalized path glob filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_patterns: Vec<String>,
    /// Allowed specialist lens slugs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lenses: Vec<String>,
}

/// Deterministic Stage 0 diff classification result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffClassification {
    /// True when changed files exist and none are code files.
    pub docs_only: bool,
    /// True when the diff fits within tiny-diff thresholds.
    pub tiny_diff: bool,
}

/// Stage 0 deterministic gate output stored in RustFS and passed to planning.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditGateResult {
    /// Count of non-documentation changed files.
    #[serde(default)]
    pub non_doc_files: i32,
    /// Total changed lines measured by Stage 0.
    #[serde(default)]
    pub changed_lines: i32,
    /// True when changed files exist and all are docs or config files.
    #[serde(default)]
    pub docs_only: bool,
    /// True when Stage 0 selected the tiny-diff fast path.
    #[serde(default)]
    pub tiny_diff: bool,
    /// Deterministic file review bundles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundles: Vec<AuditPlanBundle>,
    /// Eligible database-backed review skills.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_skills: Vec<AuditSkillCandidate>,
    /// Sorted unique touched repository-relative file paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_paths: Vec<String>,
    /// Sorted unique normalized languages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// True when the audited revision carries a non-empty `impact_md` report.
    #[serde(default)]
    pub impact_md_present: bool,
}

/// Evaluates Stage 0 bundles, line churn, touched paths, and languages.
pub fn evaluate_gate(
    current_files: &[ReviewFile],
    base_files: Option<&[ReviewFile]>,
    candidate_skills: &[ReviewSkillSummary],
    impact_md_present: bool,
) -> AuditGateResult {
    let base_map: Option<HashMap<String, &ReviewFile>> = base_files.map(|files| {
        files
            .iter()
            .map(|file| (clean_posix_path(&file.path), file))
            .collect()
    });
    let bundled = build_review_file_bundles(current_files);
    let mut gate_bundles = Vec::with_capacity(bundled.bundles.len());
    let mut seen_current = HashSet::with_capacity(current_files.len());
    let mut touched_paths_set = BTreeSet::new();
    let mut delta_files = Vec::new();
    let mut non_doc_files = 0usize;
    let mut changed_lines = 0usize;

    for bundle in &bundled.bundles {
        let mut file_paths = Vec::with_capacity(bundle.files.len());
        for file in &bundle.files {
            let clean = clean_posix_path(&file.path);
            seen_current.insert(clean.clone());
            file_paths.push(file.path.clone());
            if is_skipped_for_gate(file, &clean) {
                continue;
            }
            if let Some(base) = &base_map {
                if let Some(base_file) = base.get(&clean) {
                    if !file_changed_from_base(file, base_file) {
                        continue;
                    }
                    changed_lines +=
                        myers_edit_distance_capped(&base_file.after_content, &file.after_content);
                } else {
                    changed_lines += file_line_churn(file);
                }
                touched_paths_set.insert(file.path.clone());
                delta_files.push(file);
                if !is_doc_or_config_path(&file.path) {
                    non_doc_files += 1;
                }
                continue;
            }
            touched_paths_set.insert(file.path.clone());
            if !is_doc_or_config_path(&file.path) {
                non_doc_files += 1;
            }
            changed_lines += file_line_churn(file);
        }
        gate_bundles.push(AuditPlanBundle {
            id: bundle_id(bundle.index),
            name: bundle.name.clone(),
            files: file_paths,
            added_lines: bundle.added_lines,
            deleted_lines: bundle.deleted_lines,
        });
    }

    if let Some(base) = &base_map {
        for (clean, base_file) in base {
            if seen_current.contains(clean) || is_skipped_for_gate(base_file, clean) {
                continue;
            }
            touched_paths_set.insert(base_file.path.clone());
            delta_files.push(*base_file);
            if !is_doc_or_config_path(&base_file.path) {
                non_doc_files += 1;
            }
            changed_lines += file_line_churn(base_file);
        }
    }

    let touched_paths: Vec<String> = touched_paths_set.into_iter().collect();
    let lang_files: Vec<&ReviewFile> = if base_map.is_some() {
        delta_files
    } else {
        current_files.iter().collect()
    };
    let languages = collect_languages(&lang_files);
    let class = classify_diff(non_doc_files, changed_lines, touched_paths.len());

    AuditGateResult {
        non_doc_files: i32::try_from(non_doc_files).unwrap_or(i32::MAX),
        changed_lines: i32::try_from(changed_lines).unwrap_or(i32::MAX),
        docs_only: class.docs_only,
        tiny_diff: class.tiny_diff,
        bundles: gate_bundles,
        candidate_skills: candidate_skills
            .iter()
            .map(|sk| AuditSkillCandidate {
                name: sk.name.clone(),
                description: sk.description.clone(),
                languages: sk.languages.clone(),
                path_patterns: sk.path_patterns.clone(),
                lenses: sk.lenses.clone(),
            })
            .collect(),
        touched_paths,
        languages,
        impact_md_present,
    }
}

/// Classifies a diff as docs-only and/or tiny based on Stage 0 counts.
pub fn classify_diff(
    non_doc_files: usize,
    changed_lines: usize,
    touched_file_count: usize,
) -> DiffClassification {
    DiffClassification {
        docs_only: touched_file_count > 0 && non_doc_files == 0,
        tiny_diff: non_doc_files <= TINY_DIFF_MAX_NON_DOC_FILES
            && changed_lines <= TINY_DIFF_MAX_CHANGED_LINES,
    }
}

/// Computes bounded Myers O(ND) line edit distance capped at 256, falling back to `n + m`.
pub fn myers_edit_distance_capped(before: &str, after: &str) -> usize {
    let before_lines = split_lines(before);
    let after_lines = split_lines(after);

    let mut prefix = 0;
    while prefix < before_lines.len()
        && prefix < after_lines.len()
        && before_lines[prefix] == after_lines[prefix]
    {
        prefix += 1;
    }

    let before_rem = before_lines.len() - prefix;
    let after_rem = after_lines.len() - prefix;
    let mut suffix = 0;
    while suffix < before_rem
        && suffix < after_rem
        && before_lines[before_lines.len() - 1 - suffix]
            == after_lines[after_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a = &before_lines[prefix..before_lines.len() - suffix];
    let b = &after_lines[prefix..after_lines.len() - suffix];
    let n = a.len();
    let m = b.len();
    if n == 0 || m == 0 {
        return n + m;
    }

    let max_d = MAX_MYERS_EDIT_DISTANCE.min(n + m);
    let offset = max_d as isize;
    let mut v = vec![0usize; 2 * max_d + 1];

    for d in 0..=max_d {
        let d_isize = d as isize;
        let mut k = -d_isize;
        while k <= d_isize {
            let idx = (k + offset) as usize;
            let mut x = if k == -d_isize || (k != d_isize && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                return d;
            }
            k += 2;
        }
    }

    n + m
}

/// Reports whether `raw` is a documentation or image asset path.
pub fn is_doc_or_config_path(raw: &str) -> bool {
    let clean = clean_posix_path(raw).to_ascii_lowercase();
    let base = clean.rsplit_once('/').map_or(clean.as_str(), |(_, f)| f);
    if matches!(
        base,
        "license"
            | "license.md"
            | "notice"
            | "changelog"
            | "changelog.md"
            | ".gitignore"
            | ".editorconfig"
            | ".gitattributes"
    ) {
        return true;
    }
    let ext = base.rsplit_once('.').map_or("", |(_, e)| e);
    matches!(
        ext,
        "md" | "mdx" | "txt" | "rst" | "adoc" | "svg" | "png" | "jpg" | "jpeg" | "gif" | "webp"
    )
}

fn split_lines(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let stripped = content.strip_suffix('\n').unwrap_or(content);
    stripped.split('\n').collect()
}

fn is_skipped_for_gate(file: &ReviewFile, clean_path: &str) -> bool {
    file.change_type == FileChangeType::Context
        || !file.omitted_reason.trim().is_empty()
        || is_review_lockfile(clean_path)
}

fn file_changed_from_base(current: &ReviewFile, base: &ReviewFile) -> bool {
    if !current.after_sha.is_empty() || !base.after_sha.is_empty() {
        return current.after_sha != base.after_sha;
    }
    current.after_content != base.after_content || current.unified_diff != base.unified_diff
}

fn file_line_churn(file: &ReviewFile) -> usize {
    let added = usize::try_from(file.added_lines.max(0)).unwrap_or(0);
    let deleted = usize::try_from(file.deleted_lines.max(0)).unwrap_or(0);
    added.saturating_add(deleted)
}

fn collect_languages(files: &[&ReviewFile]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for file in files {
        let clean = clean_posix_path(&file.path);
        if is_skipped_for_gate(file, &clean) {
            continue;
        }
        let raw = if file.language.trim().is_empty() {
            infer_review_language(&file.path)
        } else {
            file.language.trim()
        };
        if raw.is_empty() {
            continue;
        }
        if let Ok(lang) = normalize_language(raw) {
            set.insert(lang);
        }
    }
    set.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn myers_distance_and_classification_cover_bounds() {
        assert_eq!(myers_edit_distance_capped("a\nb\nc\n", "a\nx\nc\n"), 2);
        assert_eq!(myers_edit_distance_capped("same\n", "same\n"), 0);
        let big_a: String = (0..200).map(|i| format!("a{i}\n")).collect();
        let big_b: String = (0..200).map(|i| format!("b{i}\n")).collect();
        assert_eq!(myers_edit_distance_capped(&big_a, &big_b), 400);

        let docs = classify_diff(0, 120, 3);
        assert!(docs.docs_only && !docs.tiny_diff);
        let tiny = classify_diff(2, 60, 2);
        assert!(!tiny.docs_only && tiny.tiny_diff);
        let full = classify_diff(3, 40, 3);
        assert!(!full.docs_only && !full.tiny_diff);
    }

    #[test]
    fn evaluate_gate_handles_delta_mode() {
        let base = vec![ReviewFile {
            path: "src/lib.rs".to_string(),
            after_sha: "old".to_string(),
            after_content: "a\nb\nc\n".to_string(),
            ..ReviewFile::default()
        }];
        let current = vec![ReviewFile {
            path: "src/lib.rs".to_string(),
            after_sha: "new".to_string(),
            after_content: "a\nx\nc\n".to_string(),
            added_lines: 50,
            deleted_lines: 50,
            ..ReviewFile::default()
        }];
        let gate = evaluate_gate(&current, Some(&base), &[], true);
        assert_eq!(gate.changed_lines, 2);
        assert_eq!(gate.non_doc_files, 1);
        assert!(gate.tiny_diff);
        assert!(gate.impact_md_present);
        assert_eq!(gate.languages, vec!["rust".to_string()]);
    }
}
