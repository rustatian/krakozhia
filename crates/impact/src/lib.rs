//! Deterministic tree-sitter `IMPACT.md` analyzer for code reviews.

pub mod contracts;
pub mod imports;
pub mod lang;
pub mod matchers;
pub mod render;
pub mod resolve;
pub mod symbols;
pub mod tree;
pub mod ui;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use krakozhia_protocol::review::{FileChangeType, ReviewFileInput, SnapshotOrigin};
use serde::Serialize;
use thiserror::Error;

/// Error returned while scanning repository files or invoking `git` for impact analysis.
#[derive(Debug, Error)]
pub enum ImpactError {
    /// Filesystem or subprocess I/O failure.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// A `git` subprocess failed or returned malformed output.
    #[error("git {command} failed: {message}")]
    Git {
        /// Git subcommand description.
        command: String,
        /// Redacted error detail.
        message: String,
    },
    /// Invalid or overflowed input data.
    #[error("{0}")]
    InvalidInput(String),
}

use crate::contracts::extract_contract_tokens;
use crate::imports::{FileImports, extract_imports};
use crate::lang::detect_lang;
use crate::matchers::{
    LineIndex, RawHit, match_and_rank_ui_literals, match_contracts, match_symbols, merge_raw_hits,
};
use crate::render::{FileImpactSection, render_impact_markdown};
use crate::resolve::build_reverse_import_index;
use crate::symbols::extract_changed_symbols;
use crate::tree::{
    RepoMeta, UntouchedFile, load_untouched_files, normalize_rel_path, parse_changed_lines,
};
use crate::ui::extract_ui_literals;

/// Default per-file cap for each `IMPACT.md` subsection.
pub const DEFAULT_MAX_PER_SECTION: usize = 10;
/// Default hard byte budget for rendered `IMPACT.md`.
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 65_536;
/// Default line radius above and below each match hit.
pub const DEFAULT_CONTEXT_RADIUS: usize = 3;

/// Limits controlling per-file caps, context windows, and total Markdown size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImpactConfig {
    /// Maximum untouched caller windows rendered per changed file.
    pub max_callers_per_file: usize,
    /// Maximum untouched code test windows rendered per changed file.
    pub max_code_tests_per_file: usize,
    /// Maximum untouched UI/contract test windows rendered per changed file.
    pub max_contract_tests_per_file: usize,
    /// Maximum UTF-8 byte length of the final rendered `IMPACT.md`.
    pub max_total_bytes: usize,
    /// Lines of surrounding context included before and after each hit.
    pub context_radius: usize,
}

impl Default for ImpactConfig {
    fn default() -> Self {
        Self {
            max_callers_per_file: DEFAULT_MAX_PER_SECTION,
            max_code_tests_per_file: DEFAULT_MAX_PER_SECTION,
            max_contract_tests_per_file: DEFAULT_MAX_PER_SECTION,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            context_radius: DEFAULT_CONTEXT_RADIUS,
        }
    }
}

/// Output of running the deterministic impact analyzer over a review snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImpactAnalysis {
    /// Rendered `IMPACT.md` document (empty when no untouched files are impacted).
    pub impact_md: String,
    /// Sorted, deduplicated list of affected untouched test file paths.
    pub affected_tests: Vec<String>,
    /// True when any subsection cap or the total byte budget truncated entries.
    pub truncated: bool,
    /// Exact UTF-8 byte length of `impact_md`.
    pub total_bytes: usize,
}

/// Collects untouched files matching `repo_root`/`head_sha` and computes `IMPACT.md`.
pub async fn analyze_repo(
    repo_root: &Path,
    head_sha: &str,
    snapshot_origin: SnapshotOrigin,
    files: &[ReviewFileInput],
) -> Result<ImpactAnalysis, ImpactError> {
    let changed_paths: HashSet<String> = files
        .iter()
        .filter(|f| f.change_type != FileChangeType::Context)
        .map(|f| normalize_rel_path(&f.path))
        .collect();
    let loaded = load_untouched_files(repo_root, head_sha, snapshot_origin, &changed_paths).await?;
    Ok(analyze_files(
        files,
        &loaded.files,
        &loaded.repo_meta,
        &ImpactConfig::default(),
    ))
}

/// Pure synchronous impact analysis entry point used by both CLI and unit tests.
pub fn analyze_files(
    changed_files: &[ReviewFileInput],
    untouched: &[UntouchedFile],
    repo_meta: &RepoMeta,
    config: &ImpactConfig,
) -> ImpactAnalysis {
    if untouched.is_empty() {
        return empty_analysis();
    }

    let mut active_changed: Vec<&ReviewFileInput> = changed_files
        .iter()
        .filter(|f| f.change_type != FileChangeType::Context && f.omitted_reason.is_empty())
        .collect();
    if active_changed.is_empty() {
        return empty_analysis();
    }
    active_changed.sort_by(|a, b| a.path.cmp(&b.path));

    let line_indexes: Vec<LineIndex> = untouched
        .iter()
        .map(|f| LineIndex::new(&f.content))
        .collect();
    let path_to_idx: HashMap<&str, usize> = untouched
        .iter()
        .enumerate()
        .map(|(idx, f)| (f.path.as_str(), idx))
        .collect();
    let content_by_path: HashMap<&str, &str> = untouched
        .iter()
        .map(|f| (f.path.as_str(), f.content.as_str()))
        .collect();

    let mut all_paths: Vec<String> = untouched.iter().map(|f| f.path.clone()).collect();
    let mut importers: Vec<FileImports> =
        Vec::with_capacity(untouched.len() + active_changed.len());
    for file in untouched {
        if let Some(lang) = detect_lang(&file.path) {
            let refs = extract_imports(lang, &file.content);
            if !refs.is_empty() {
                importers.push(FileImports {
                    path: file.path.clone(),
                    refs,
                });
            }
        }
    }
    for file in &active_changed {
        let clean = normalize_rel_path(&file.path);
        all_paths.push(clean.clone());
        if !file.old_path.is_empty() && file.old_path != file.path {
            all_paths.push(normalize_rel_path(&file.old_path));
        }
        if let Some(lang) = detect_lang(&clean) {
            let refs = extract_imports(lang, &file.after_content);
            if !refs.is_empty() {
                importers.push(FileImports { path: clean, refs });
            }
        }
    }
    let reverse_imports = build_reverse_import_index(&all_paths, &importers, repo_meta);

    let mut sections = Vec::new();
    for file in active_changed {
        let changed_path = normalize_rel_path(&file.path);
        let lang = detect_lang(&changed_path);
        let changed_lines = parse_changed_lines(
            &file.unified_diff,
            file.change_type,
            &file.before_content,
            &file.after_content,
        );

        let mut caller_hits = Vec::new();
        let mut code_test_hits = Vec::new();

        let mut hop1_callers = BTreeSet::new();
        let mut hop1_tests = HashSet::new();
        let mut candidate_targets = vec![changed_path.clone()];
        if !file.old_path.is_empty() && file.old_path != file.path {
            candidate_targets.push(normalize_rel_path(&file.old_path));
        }
        for target in &candidate_targets {
            for edge in reverse_imports.importers_of(target) {
                let Some(&file_idx) = path_to_idx.get(edge.path.as_str()) else {
                    continue;
                };
                let hit = RawHit {
                    file_idx,
                    line: edge.line,
                    reason: format!("imports `{}`", edge.spec),
                };
                if untouched[file_idx].is_test {
                    hop1_tests.insert(file_idx);
                    code_test_hits.push(hit);
                } else {
                    hop1_callers.insert(edge.path.clone());
                    caller_hits.push(hit);
                }
            }
        }
        for caller_path in &hop1_callers {
            for edge in reverse_imports.importers_of(caller_path) {
                let Some(&file_idx) = path_to_idx.get(edge.path.as_str()) else {
                    continue;
                };
                if !untouched[file_idx].is_test || hop1_tests.contains(&file_idx) {
                    continue;
                }
                code_test_hits.push(RawHit {
                    file_idx,
                    line: edge.line,
                    reason: format!("imports `{caller_path}` (which imports `{changed_path}`)"),
                });
            }
        }

        if let Some(source_lang) = lang {
            let symbols = extract_changed_symbols(
                source_lang,
                &file.before_content,
                &file.after_content,
                &changed_lines,
            );
            for hit in match_symbols(untouched, &line_indexes, &symbols) {
                if untouched[hit.file_idx].is_test {
                    code_test_hits.push(hit);
                } else {
                    caller_hits.push(hit);
                }
            }
        }

        let contracts = extract_contract_tokens(
            lang,
            &file.before_content,
            &file.after_content,
            &changed_lines,
        );
        for hit in match_contracts(untouched, &line_indexes, &contracts) {
            if untouched[hit.file_idx].is_test {
                code_test_hits.push(hit);
            } else {
                caller_hits.push(hit);
            }
        }

        let callers = merge_raw_hits(untouched, &line_indexes, caller_hits, config.context_radius);
        let code_tests = merge_raw_hits(
            untouched,
            &line_indexes,
            code_test_hits,
            config.context_radius,
        );

        let contract_tests = match lang {
            Some(source_lang) => {
                let ui_lits = extract_ui_literals(
                    source_lang,
                    &file.before_content,
                    &file.after_content,
                    &changed_lines,
                );
                match_and_rank_ui_literals(
                    untouched,
                    &line_indexes,
                    &ui_lits,
                    config.context_radius,
                )
            }
            None => Vec::new(),
        };

        if callers.is_empty() && code_tests.is_empty() && contract_tests.is_empty() {
            continue;
        }
        sections.push(FileImpactSection {
            changed_path,
            callers,
            code_tests,
            contract_tests,
        });
    }

    if sections.is_empty() {
        return empty_analysis();
    }

    let rendered = render_impact_markdown(&sections, &content_by_path, config);
    let total_bytes = rendered.markdown.len();
    ImpactAnalysis {
        impact_md: rendered.markdown,
        affected_tests: rendered.affected_tests,
        truncated: rendered.truncated,
        total_bytes,
    }
}

fn empty_analysis() -> ImpactAnalysis {
    ImpactAnalysis {
        impact_md: String::new(),
        affected_tests: Vec::new(),
        truncated: false,
        total_bytes: 0,
    }
}
