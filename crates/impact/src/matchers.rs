//! Aho-Corasick token matching, boundary checks, IDF ranking, and window merging.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use aho_corasick::AhoCorasick;

use crate::contracts::{ContractKind, ContractToken};
use crate::lang::detect_lang;
use crate::symbols::SymbolToken;
use crate::tree::UntouchedFile;
use crate::ui::{ContainerGroupId, UiLiteral};

/// One raw line hit inside an untouched file before context-window merging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawHit {
    /// Index of the untouched file.
    pub file_idx: usize,
    /// 1-based line number of the match.
    pub line: usize,
    /// Human-readable reason explaining why this line matched.
    pub reason: String,
}

/// Merged line window inside an untouched file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedWindow {
    /// Repository-relative untouched file path.
    pub path: String,
    /// Inclusive 1-based start line of the context window.
    pub start_line: usize,
    /// Inclusive 1-based end line of the context window.
    pub end_line: usize,
    /// Quantized ranking score (0 for unranked code/caller windows).
    pub score_millis: u64,
    /// Sorted unique match reasons in this window.
    pub reasons: Vec<String>,
}

/// Byte offsets marking the start of each 1-based line in a file.
pub struct LineIndex {
    starts: Vec<usize>,
    line_count: usize,
}

impl LineIndex {
    /// Builds a line offset table for `content`.
    pub fn new(content: &str) -> Self {
        let mut starts = vec![0usize];
        for (idx, b) in content.bytes().enumerate() {
            if b == b'\n' && idx + 1 < content.len() {
                starts.push(idx + 1);
            }
        }
        let line_count = if content.is_empty() { 0 } else { starts.len() };
        Self { starts, line_count }
    }

    /// Converts a byte offset into a 1-based line number.
    pub fn line_for_offset(&self, offset: usize) -> usize {
        match self.starts.binary_search(&offset) {
            Ok(idx) => idx + 1,
            Err(idx) => idx.max(1),
        }
    }

    /// Total number of lines in the indexed file.
    pub fn line_count(&self) -> usize {
        self.line_count
    }
}

struct LiteralMeta {
    group: ContainerGroupId,
    is_direct_or_attr: bool,
}

struct UiHitRecord {
    line: usize,
    pat_idx: usize,
    group: ContainerGroupId,
    is_direct_or_attr: bool,
}

struct PendingRange {
    start_line: usize,
    end_line: usize,
    reasons: BTreeSet<String>,
    ui_hits: Vec<UiHitRecord>,
}

fn push_range_hit(
    ranges: &mut Vec<PendingRange>,
    line: usize,
    max_line: usize,
    context_radius: usize,
    reason: String,
    ui_hit: Option<UiHitRecord>,
) {
    let win_start = line.saturating_sub(context_radius).max(1);
    let win_end = (line + context_radius).min(max_line);
    if let Some(last) = ranges.last_mut()
        && win_start <= last.end_line + 1
    {
        last.end_line = last.end_line.max(win_end);
        last.reasons.insert(reason);
        if let Some(hit) = ui_hit {
            last.ui_hits.push(hit);
        }
    } else {
        let mut reasons = BTreeSet::new();
        reasons.insert(reason);
        ranges.push(PendingRange {
            start_line: win_start,
            end_line: win_end,
            reasons,
            ui_hits: ui_hit.into_iter().collect(),
        });
    }
}

/// Scans untouched files for matching changed symbols respecting language buckets and word boundaries.
pub fn match_symbols(
    untouched: &[UntouchedFile],
    line_indexes: &[LineIndex],
    symbols: &[SymbolToken],
) -> Vec<RawHit> {
    if symbols.is_empty() || untouched.is_empty() {
        return Vec::new();
    }
    let patterns: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
    let Ok(ac) = AhoCorasick::new(&patterns) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for (file_idx, file) in untouched.iter().enumerate() {
        let file_lang = detect_lang(&file.path);
        let content = file.content.as_str();
        for mat in ac.find_overlapping_iter(content) {
            let sym = &symbols[mat.pattern().as_usize()];
            if !sym.group.matches_lang(file_lang) {
                continue;
            }
            if !has_ident_boundaries(content, mat.start(), mat.end()) {
                continue;
            }
            let line = line_indexes[file_idx].line_for_offset(mat.start());
            hits.push(RawHit {
                file_idx,
                line,
                reason: format!("symbol `{}`", sym.name),
            });
        }
    }
    hits
}

/// Scans untouched files for route, SQL table, CLI flag, and env var contract tokens.
pub fn match_contracts(
    untouched: &[UntouchedFile],
    line_indexes: &[LineIndex],
    tokens: &[ContractToken],
) -> Vec<RawHit> {
    if tokens.is_empty() || untouched.is_empty() {
        return Vec::new();
    }
    let patterns: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
    let Ok(ac) = AhoCorasick::new(&patterns) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for (file_idx, file) in untouched.iter().enumerate() {
        let content = file.content.as_str();
        for mat in ac.find_overlapping_iter(content) {
            let token = &tokens[mat.pattern().as_usize()];
            let ok = match token.kind {
                ContractKind::SqlTable | ContractKind::EnvVar => {
                    has_ident_boundaries(content, mat.start(), mat.end())
                }
                ContractKind::CliFlag => has_flag_boundaries(content, mat.start(), mat.end()),
                ContractKind::RoutePath => {
                    has_route_boundaries(content, mat.start(), mat.end(), &token.text)
                }
            };
            if !ok {
                continue;
            }
            let line = line_indexes[file_idx].line_for_offset(mat.start());
            hits.push(RawHit {
                file_idx,
                line,
                reason: format!("{} `{}`", token.kind.label(), token.text),
            });
        }
    }
    hits
}

/// Scans untouched test files for UI contract literals and ranks merged windows by co-occurrence and IDF.
pub fn match_and_rank_ui_literals(
    untouched: &[UntouchedFile],
    line_indexes: &[LineIndex],
    literals: &[UiLiteral],
    context_radius: usize,
) -> Vec<MergedWindow> {
    if literals.is_empty() || untouched.is_empty() {
        return Vec::new();
    }
    let test_indices: Vec<usize> = untouched
        .iter()
        .enumerate()
        .filter_map(|(idx, f)| f.is_test.then_some(idx))
        .collect();
    if test_indices.is_empty() {
        return Vec::new();
    }

    let mut unique_texts: Vec<String> = Vec::new();
    let mut text_to_pat: HashMap<&str, usize> = HashMap::new();
    let mut meta_by_pat: Vec<Vec<LiteralMeta>> = Vec::new();
    for lit in literals {
        let pat_idx = if let Some(&existing) = text_to_pat.get(lit.text.as_str()) {
            existing
        } else {
            let idx = unique_texts.len();
            unique_texts.push(lit.text.clone());
            text_to_pat.insert(lit.text.as_str(), idx);
            meta_by_pat.push(Vec::new());
            idx
        };
        meta_by_pat[pat_idx].push(LiteralMeta {
            group: lit.group,
            is_direct_or_attr: lit.is_direct_or_attr,
        });
    }

    let Ok(ac) = AhoCorasick::new(&unique_texts) else {
        return Vec::new();
    };

    let mut df_by_pat = vec![0usize; unique_texts.len()];
    let mut hits_by_file: BTreeMap<usize, Vec<UiHitRecord>> = BTreeMap::new();
    for &file_idx in &test_indices {
        let content = untouched[file_idx].content.as_str();
        let mut seen_in_file: HashSet<usize> = HashSet::new();
        for mat in ac.find_overlapping_iter(content) {
            let pat_idx = mat.pattern().as_usize();
            let text = unique_texts[pat_idx].as_str();
            if !has_unicode_literal_boundaries(content, mat.start(), mat.end(), text) {
                continue;
            }
            seen_in_file.insert(pat_idx);
            let line = line_indexes[file_idx].line_for_offset(mat.start());
            for meta in &meta_by_pat[pat_idx] {
                hits_by_file.entry(file_idx).or_default().push(UiHitRecord {
                    line,
                    pat_idx,
                    group: meta.group,
                    is_direct_or_attr: meta.is_direct_or_attr,
                });
            }
        }
        for pat_idx in seen_in_file {
            df_by_pat[pat_idx] += 1;
        }
    }

    let n_tests = test_indices.len();
    let idf_by_pat: Vec<f64> = df_by_pat
        .iter()
        .map(|&df| ((n_tests as f64 + 1.0) / (df as f64 + 1.0)).ln() + 1.0)
        .collect();

    let mut ranked = Vec::new();
    for (file_idx, mut file_hits) in hits_by_file {
        file_hits.sort_by_key(|h| (h.line, h.pat_idx));
        let max_line = line_indexes[file_idx].line_count().max(1);
        let mut ranges: Vec<PendingRange> = Vec::new();

        for hit in file_hits {
            let reason = format!("ui literal `{}`", unique_texts[hit.pat_idx]);
            push_range_hit(
                &mut ranges,
                hit.line,
                max_line,
                context_radius,
                reason,
                Some(hit),
            );
        }

        for range in ranges {
            let score_millis = score_ui_window(&range.ui_hits, &idf_by_pat, &df_by_pat, n_tests);
            if score_millis == 0 {
                continue;
            }
            ranked.push(MergedWindow {
                path: untouched[file_idx].path.clone(),
                start_line: range.start_line,
                end_line: range.end_line,
                score_millis,
                reasons: range.reasons.into_iter().collect(),
            });
        }
    }

    ranked.sort_by(|a, b| {
        b.score_millis
            .cmp(&a.score_millis)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.start_line.cmp(&b.start_line))
    });
    ranked
}

fn score_ui_window(
    hits: &[UiHitRecord],
    idf_by_pat: &[f64],
    df_by_pat: &[usize],
    n_tests: usize,
) -> u64 {
    let mut best_priority_by_pat: BTreeMap<usize, bool> = BTreeMap::new();
    let mut group_pats: HashMap<ContainerGroupId, HashSet<usize>> = HashMap::new();

    for hit in hits {
        let entry = best_priority_by_pat.entry(hit.pat_idx).or_insert(false);
        *entry = *entry || hit.is_direct_or_attr;
        group_pats.entry(hit.group).or_default().insert(hit.pat_idx);
    }

    let max_group_siblings = group_pats.values().map(HashSet::len).max().unwrap_or(0);

    if max_group_siblings < 2
        && n_tests >= 5
        && best_priority_by_pat.len() == 1
        && let Some((&only_pat, _)) = best_priority_by_pat.iter().next()
        && df_by_pat[only_pat] * 5 > n_tests * 3
    {
        return 0;
    }

    let mut base = 0.0f64;
    for (&pat_idx, &is_priority) in &best_priority_by_pat {
        let idf = idf_by_pat[pat_idx];
        let weight = if is_priority { 1.5 } else { 1.0 };
        base += idf * weight;
    }

    let cooccurrence_bonus = if max_group_siblings >= 2 {
        let k = max_group_siblings as f64;
        k * k * 2.5
    } else {
        0.0
    };
    ((base + cooccurrence_bonus) * 1000.0).round() as u64
}

/// Merges overlapping or adjacent `+-radius` line hits per untouched file in deterministic order.
pub fn merge_raw_hits(
    untouched: &[UntouchedFile],
    line_indexes: &[LineIndex],
    hits: Vec<RawHit>,
    context_radius: usize,
) -> Vec<MergedWindow> {
    if hits.is_empty() {
        return Vec::new();
    }
    let mut by_file: BTreeMap<usize, Vec<RawHit>> = BTreeMap::new();
    for hit in hits {
        by_file.entry(hit.file_idx).or_default().push(hit);
    }

    let mut out = Vec::new();
    for (file_idx, mut file_hits) in by_file {
        file_hits.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.reason.cmp(&b.reason)));
        let max_line = line_indexes[file_idx].line_count().max(1);
        let mut ranges: Vec<PendingRange> = Vec::new();

        for hit in file_hits {
            push_range_hit(
                &mut ranges,
                hit.line,
                max_line,
                context_radius,
                hit.reason,
                None,
            );
        }

        for range in ranges {
            out.push(MergedWindow {
                path: untouched[file_idx].path.clone(),
                start_line: range.start_line,
                end_line: range.end_line,
                score_millis: 0,
                reasons: range.reasons.into_iter().collect(),
            });
        }
    }

    out.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.start_line.cmp(&b.start_line))
    });
    out
}

fn prev_char(content: &str, start: usize) -> Option<char> {
    content.get(..start)?.chars().next_back()
}

fn next_char(content: &str, end: usize) -> Option<char> {
    content.get(end..)?.chars().next()
}

fn has_ident_boundaries(content: &str, start: usize, end: usize) -> bool {
    let prev_ok = prev_char(content, start).is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
    let next_ok = next_char(content, end).is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
    prev_ok && next_ok
}

fn has_flag_boundaries(content: &str, start: usize, end: usize) -> bool {
    let prev_ok = prev_char(content, start)
        .is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')));
    let next_ok = next_char(content, end).is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '-'));
    prev_ok && next_ok
}

fn has_route_boundaries(content: &str, start: usize, end: usize, pattern: &str) -> bool {
    let prev_ok =
        prev_char(content, start).is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
    let next_ok = pattern.ends_with('/')
        || next_char(content, end)
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')));
    prev_ok && next_ok
}

fn has_unicode_literal_boundaries(content: &str, start: usize, end: usize, pattern: &str) -> bool {
    let starts_alnum = pattern.chars().next().is_some_and(char::is_alphanumeric);
    let ends_alnum = pattern
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric);
    let prev_ok = !starts_alnum || prev_char(content, start).is_none_or(|c| !c.is_alphanumeric());
    let next_ok = !ends_alnum || next_char(content, end).is_none_or(|c| !c.is_alphanumeric());
    prev_ok && next_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::ContainerGroupId;

    #[test]
    fn match_and_rank_ui_literals_prefers_sibling_cooccurrence_over_single_common_hit() {
        let group = ContainerGroupId {
            side: 0,
            start_byte: 10,
            end_byte: 80,
        };
        let lits = vec![
            UiLiteral {
                text: "Дневник".to_string(),
                group,
                is_direct_or_attr: false,
            },
            UiLiteral {
                text: "Тетрадь".to_string(),
                group,
                is_direct_or_attr: false,
            },
            UiLiteral {
                text: "Полено".to_string(),
                group,
                is_direct_or_attr: true,
            },
            UiLiteral {
                text: "Настройки".to_string(),
                group,
                is_direct_or_attr: false,
            },
        ];
        let mut files = Vec::new();
        for i in 0..8 {
            files.push(UntouchedFile {
                path: format!("e2e/noise_{i}.spec.ts"),
                content: "test('settings', () => expect(page).toContainText('Настройки'));\n"
                    .to_string(),
                is_test: true,
            });
        }
        files.push(UntouchedFile {
            path: "e2e/tutor.spec.ts".to_string(),
            content: "test('menu', () => {\n  expect(nav).toEqual(['Дневник', 'Тетрадь', 'Настройки']);\n});\n".to_string(),
            is_test: true,
        });
        let indexes: Vec<LineIndex> = files.iter().map(|f| LineIndex::new(&f.content)).collect();
        let ranked = match_and_rank_ui_literals(&files, &indexes, &lits, 3);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].path, "e2e/tutor.spec.ts");
        assert!(ranked[0].score_millis > 0);
    }

    #[test]
    fn merge_raw_hits_merges_overlapping_windows_and_deduplicates_reasons() {
        let files = vec![UntouchedFile {
            path: "src/caller.rs".to_string(),
            content: (1..=20).map(|i| format!("line {i}\n")).collect(),
            is_test: false,
        }];
        let indexes = vec![LineIndex::new(&files[0].content)];
        let hits = vec![
            RawHit {
                file_idx: 0,
                line: 5,
                reason: "symbol `foo`".to_string(),
            },
            RawHit {
                file_idx: 0,
                line: 8,
                reason: "symbol `foo`".to_string(),
            },
            RawHit {
                file_idx: 0,
                line: 18,
                reason: "route `/api/v1/x`".to_string(),
            },
        ];
        let merged = merge_raw_hits(&files, &indexes, hits, 3);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].start_line, 2);
        assert_eq!(merged[0].end_line, 11);
        assert_eq!(merged[0].reasons, vec!["symbol `foo`"]);
        assert_eq!(merged[1].start_line, 15);
        assert_eq!(merged[1].end_line, 20);
    }
}
