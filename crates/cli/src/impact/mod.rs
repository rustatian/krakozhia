//! Deterministic tree-sitter `IMPACT.md` analyzer executed locally in `crates/cli`.

pub mod ast;
pub mod matchers;
pub mod tree;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use anyhow::Result;
use krakozhia_api::secrets::scan_secrets;
use krakozhia_api::types::{FileChangeType, ReviewFileInput};
use serde::Serialize;

use crate::gitdiff::ReviewSnapshot;
use ast::{
    FileImports, build_reverse_import_index, detect_lang, extract_changed_symbols,
    extract_contract_tokens, extract_imports, extract_ui_literals,
};
use matchers::{
    LineIndex, MergedWindow, RawHit, match_and_rank_ui_literals, match_contracts, match_symbols,
    merge_raw_hits,
};
use tree::{
    RepoMeta, UntouchedFile, load_untouched_files, normalize_rel_path, parse_changed_lines,
};

/// Default per-file cap for each `IMPACT.md` subsection.
pub const DEFAULT_MAX_PER_SECTION: usize = 10;
/// Default hard byte budget for rendered `IMPACT.md`.
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 65_536;
/// Default line radius above and below each match hit.
pub const DEFAULT_CONTEXT_RADIUS: usize = 3;

const REDACTED_WINDOW_BODY: &str = "[omitted: secret pattern matched]";
const BUDGET_FOOTER_RESERVE: usize = 128;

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

struct FileImpactSection {
    changed_path: String,
    callers: Vec<MergedWindow>,
    code_tests: Vec<MergedWindow>,
    contract_tests: Vec<MergedWindow>,
}

struct SubsectionRender<'a> {
    heading: &'static str,
    windows: &'a [MergedWindow],
    cap: usize,
    is_test_section: bool,
    content_by_path: &'a HashMap<&'a str, &'a str>,
}

struct RenderResult {
    markdown: String,
    affected_tests: Vec<String>,
    truncated: bool,
}

/// Collects untouched files matching `snap` and computes `IMPACT.md` plus `affected_tests`.
pub async fn analyze_snapshot(snap: &ReviewSnapshot) -> Result<ImpactAnalysis> {
    let changed_paths: HashSet<String> = snap
        .files
        .iter()
        .filter(|f| f.change_type != FileChangeType::Context)
        .map(|f| normalize_rel_path(&f.path))
        .collect();
    let loaded = load_untouched_files(
        &snap.repo_root,
        &snap.head_sha,
        snap.snapshot_origin,
        &changed_paths,
    )
    .await?;
    Ok(analyze_files(
        &snap.files,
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

        // Extractor 1: Reverse imports (1 hop for callers/tests, 2 hops for tests via hop-1 callers).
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

        // Extractor 2: Changed symbol references.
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

        // Extractor 3: Route, API, SQL table, CLI flag, and env var edges.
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

        // Extractor 4: UI and contract literal edges (untouched test files only).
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

fn render_impact_markdown(
    sections: &[FileImpactSection],
    content_by_path: &HashMap<&str, &str>,
    config: &ImpactConfig,
) -> RenderResult {
    let header = "# Deterministic Impact Graph\n\nUntouched callers and tests linked to changed files by imports, symbols, contracts, and UI literals.\n";
    let mut out = String::from(header);
    let mut truncated = false;
    let mut omitted_entries = 0usize;
    let mut omitted_files: HashSet<&str> = HashSet::new();
    let mut affected_tests = BTreeSet::new();
    let soft_limit = config.max_total_bytes.saturating_sub(BUDGET_FOOTER_RESERVE);

    for section in sections {
        let mut section_buf = String::new();
        let display_changed = if scan_secrets(&section.changed_path).is_some() {
            "[redacted-path]"
        } else {
            section.changed_path.as_str()
        };
        let _ = writeln!(section_buf, "\n## `{display_changed}`");
        let mut section_has_content = false;
        let mut section_omitted = 0usize;

        let subsections = [
            SubsectionRender {
                heading: "Untouched Callers",
                windows: &section.callers,
                cap: config.max_callers_per_file,
                is_test_section: false,
                content_by_path,
            },
            SubsectionRender {
                heading: "Untouched Tests (Code)",
                windows: &section.code_tests,
                cap: config.max_code_tests_per_file,
                is_test_section: true,
                content_by_path,
            },
            SubsectionRender {
                heading: "Untouched Tests (Contract/UI)",
                windows: &section.contract_tests,
                cap: config.max_contract_tests_per_file,
                is_test_section: true,
                content_by_path,
            },
        ];

        for sub in subsections {
            if sub.windows.is_empty() {
                continue;
            }
            let eligible_count = sub.windows.len().min(sub.cap);
            let capped_extra = sub.windows.len().saturating_sub(sub.cap);
            if eligible_count == 0 {
                section_omitted += sub.windows.len();
                truncated = true;
                continue;
            }

            let mut sub_buf = format!("\n### {}\n", sub.heading);
            let mut written_in_sub = 0usize;
            for win in sub.windows.iter().take(eligible_count) {
                if scan_secrets(&win.path).is_some() {
                    section_omitted += 1;
                    truncated = true;
                    continue;
                }
                if out.len() + section_buf.len() + sub_buf.len() >= soft_limit {
                    section_omitted += (eligible_count - written_in_sub) + capped_extra;
                    truncated = true;
                    break;
                }
                let entry_text = render_window(win, sub.content_by_path);
                if out.len() + section_buf.len() + sub_buf.len() + entry_text.len() > soft_limit {
                    section_omitted += (eligible_count - written_in_sub) + capped_extra;
                    truncated = true;
                    break;
                }
                sub_buf.push_str(&entry_text);
                if sub.is_test_section {
                    affected_tests.insert(win.path.clone());
                }
                written_in_sub += 1;
            }
            if written_in_sub > 0 {
                if written_in_sub == eligible_count && capped_extra > 0 {
                    let note = format!(
                        "\n... truncated {capped_extra} additional entries (cap: {})\n",
                        sub.cap
                    );
                    if out.len() + section_buf.len() + sub_buf.len() + note.len() <= soft_limit {
                        sub_buf.push_str(&note);
                    } else {
                        section_omitted += capped_extra;
                    }
                    truncated = true;
                }
                section_buf.push_str(&sub_buf);
                section_has_content = true;
            }
        }

        if section_has_content {
            out.push_str(&section_buf);
        }
        if section_omitted > 0 {
            omitted_entries += section_omitted;
            omitted_files.insert(section.changed_path.as_str());
        }
    }

    if omitted_entries > 0 {
        let footer = format!(
            "\n> Truncated: omitted {omitted_entries} entries across {} files to stay within {} byte budget.\n",
            omitted_files.len(),
            config.max_total_bytes
        );
        if out.len() + footer.len() <= config.max_total_bytes {
            out.push_str(&footer);
        }
    }

    if out.len() > config.max_total_bytes {
        truncate_utf8_boundary(&mut out, config.max_total_bytes);
        truncated = true;
    }

    RenderResult {
        markdown: out,
        affected_tests: affected_tests.into_iter().collect(),
        truncated,
    }
}

fn render_window(win: &MergedWindow, content_by_path: &HashMap<&str, &str>) -> String {
    let reasons = win
        .reasons
        .iter()
        .map(|r| sanitize_reason(r))
        .collect::<Vec<_>>()
        .join(", ");
    let mut text = String::new();
    let _ = writeln!(
        text,
        "\n- `{}:{}-{}` ({reasons})",
        win.path, win.start_line, win.end_line
    );

    let excerpt = if let Some(content) = content_by_path.get(win.path.as_str()) {
        build_numbered_excerpt(content, win.start_line, win.end_line)
    } else {
        String::new()
    };

    if excerpt.is_empty() {
        return text;
    }
    let body = if scan_secrets(&excerpt).is_some() {
        REDACTED_WINDOW_BODY.to_string()
    } else {
        excerpt
    };
    let fence = markdown_fence_for(&body);
    let _ = writeln!(text, "{fence}\n{body}\n{fence}");
    text
}

fn sanitize_reason(reason: &str) -> String {
    if scan_secrets(reason).is_some() {
        "matched [redacted]".to_string()
    } else {
        reason.to_string()
    }
}

fn build_numbered_excerpt(content: &str, start_line: usize, end_line: usize) -> String {
    let mut lines = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if line_no < start_line {
            continue;
        }
        if line_no > end_line {
            break;
        }
        lines.push(format!("{line_no:>4} | {line}"));
    }
    lines.join("\n")
}

fn markdown_fence_for(body: &str) -> String {
    let mut max_run = 2usize;
    let mut current = 0usize;
    for b in body.bytes() {
        if b == b'`' {
            current += 1;
            max_run = max_run.max(current);
        } else {
            current = 0;
        }
    }
    "`".repeat(max_run + 1)
}

fn truncate_utf8_boundary(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_window_redacts_only_matching_secret_window() {
        let secret = concat!(
            "xox",
            "b-123456789012-123456789012-abcdefghijklmnopqrstuvwx"
        );
        let secret_file = format!("const ok = 1;\nconst token = \"{secret}\";\nconst end = 2;\n");
        let clean_file = "const a = 1;\nconst b = 2;\n";
        let mut map = HashMap::new();
        map.insert("a.ts", secret_file.as_str());
        map.insert("b.ts", clean_file);

        let w1 = render_window(
            &MergedWindow {
                path: "a.ts".to_string(),
                start_line: 1,
                end_line: 3,
                score_millis: 0,
                reasons: vec!["symbol `foo`".to_string()],
            },
            &map,
        );
        assert!(w1.contains(REDACTED_WINDOW_BODY));
        assert!(scan_secrets(&w1).is_none());

        let w2 = render_window(
            &MergedWindow {
                path: "b.ts".to_string(),
                start_line: 1,
                end_line: 2,
                score_millis: 0,
                reasons: vec!["symbol `foo`".to_string()],
            },
            &map,
        );
        assert!(w2.contains("const a = 1;"));
    }

    #[test]
    fn render_helpers_escape_backticks_and_redact_secret_reasons() {
        assert_eq!(markdown_fence_for("plain"), "```");
        assert_eq!(markdown_fence_for("```md\nbody\n```"), "````");
        let secret = concat!(
            "xox",
            "b-123456789012-123456789012-abcdefghijklmnopqrstuvwx"
        );
        assert_eq!(
            sanitize_reason(&format!("ui literal `{secret}`")),
            "matched [redacted]"
        );
    }

    #[test]
    fn render_impact_markdown_counts_cap_zero_and_budget_omissions_and_filters_affected_tests() {
        let sections = vec![FileImpactSection {
            changed_path: "src/lib.rs".to_string(),
            callers: vec![MergedWindow {
                path: "src/caller.rs".to_string(),
                start_line: 1,
                end_line: 1,
                score_millis: 0,
                reasons: vec!["symbol `foo`".to_string()],
            }],
            code_tests: vec![
                MergedWindow {
                    path: "tests/t1.rs".to_string(),
                    start_line: 1,
                    end_line: 1,
                    score_millis: 0,
                    reasons: vec!["symbol `foo`".to_string()],
                },
                MergedWindow {
                    path: "tests/t2.rs".to_string(),
                    start_line: 1,
                    end_line: 1,
                    score_millis: 0,
                    reasons: vec!["symbol `foo`".to_string()],
                },
            ],
            contract_tests: vec![MergedWindow {
                path: "e2e/t3.spec.ts".to_string(),
                start_line: 1,
                end_line: 1,
                score_millis: 1000,
                reasons: vec!["ui literal `Menu`".to_string()],
            }],
        }];
        let mut map = HashMap::new();
        map.insert("src/caller.rs", "foo();\n");
        map.insert("tests/t1.rs", "foo();\n");
        map.insert("tests/t2.rs", "foo();\n");
        map.insert("e2e/t3.spec.ts", "Menu\n");

        let cap_zero = ImpactConfig {
            max_callers_per_file: 0,
            max_code_tests_per_file: 1,
            max_contract_tests_per_file: 0,
            max_total_bytes: 65_536,
            context_radius: 3,
        };
        let res = render_impact_markdown(&sections, &map, &cap_zero);
        assert!(res.truncated);
        assert_eq!(res.affected_tests, vec!["tests/t1.rs"]);
        assert!(res.markdown.contains("omitted 2 entries across 1 files"));
    }

    #[test]
    fn analyze_files_enforces_byte_budget_and_is_deterministic() {
        let changed = vec![ReviewFileInput {
            path: "src/lib.rs".to_string(),
            change_type: FileChangeType::Modified,
            before_content: "pub fn billing_sync() {}\n".to_string(),
            after_content: "pub fn billing_sync() { let _x = 1; }\n".to_string(),
            unified_diff:
                "@@ -1 +1 @@\n-pub fn billing_sync() {}\n+pub fn billing_sync() { let _x = 1; }\n"
                    .to_string(),
            ..Default::default()
        }];
        let mut untouched = Vec::new();
        for i in 0..25 {
            untouched.push(UntouchedFile {
                path: format!("src/caller_{i:02}.rs"),
                content: format!("pub fn f{i}() {{\n    billing_sync();\n}}\n"),
                is_test: false,
            });
        }
        let cfg = ImpactConfig {
            max_callers_per_file: 10,
            max_total_bytes: 1_024,
            ..Default::default()
        };
        let first = analyze_files(&changed, &untouched, &RepoMeta::default(), &cfg);
        let second = analyze_files(&changed, &untouched, &RepoMeta::default(), &cfg);
        assert_eq!(first, second);
        assert!(first.truncated);
        assert!(first.impact_md.len() <= 1_024);
        assert!(first.impact_md.contains("Truncated: omitted"));
    }
}
