//! `**`-aware repository-relative glob pattern validation and matching for skills.

use std::collections::BTreeSet;

use crate::error::ApiError;

/// Validates, normalizes, and deduplicates repository-relative skill glob patterns.
pub fn normalize_path_patterns(raw: &[String]) -> Result<Vec<String>, ApiError> {
    let mut set = BTreeSet::new();
    for entry in raw {
        let clean = entry.replace('\\', "/");
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            return Err(ApiError::invalid_argument("empty skill path pattern"));
        }
        if trimmed.starts_with('/') {
            return Err(ApiError::invalid_argument(format!(
                "skill path pattern \"{entry}\" must be relative"
            )));
        }
        for seg in trimmed.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(ApiError::invalid_argument(format!(
                    "invalid segment \"{seg}\" in skill path pattern \"{entry}\""
                )));
            }
            if seg != "**" && parse_segment_tokens(seg).is_none() {
                return Err(ApiError::invalid_argument(format!(
                    "invalid skill path pattern \"{entry}\""
                )));
            }
        }
        set.insert(trimmed.to_string());
    }
    Ok(set.into_iter().collect())
}

/// Reports whether any valid pattern matches any path in `file_paths`.
pub fn skill_matches_any_path(patterns: &[String], file_paths: &[String]) -> bool {
    let compiled_patterns: Vec<Vec<CompiledSegment>> = patterns
        .iter()
        .filter_map(|raw| compile_skill_pattern(raw))
        .collect();
    if compiled_patterns.is_empty() {
        return false;
    }
    for raw_path in file_paths {
        let normalized = raw_path.replace('\\', "/");
        let trimmed = normalized.trim();
        let clean = trimmed.strip_prefix("./").unwrap_or(trimmed);
        if clean.is_empty() {
            continue;
        }
        let path_segs: Vec<Vec<char>> = clean.split('/').map(|seg| seg.chars().collect()).collect();
        if compiled_patterns
            .iter()
            .any(|pattern| match_path_segments(pattern, &path_segs))
        {
            return true;
        }
    }
    false
}

enum SegmentToken {
    AnySeq,
    AnyChar,
    Literal(char),
    Class {
        negated: bool,
        ranges: Vec<CharRange>,
    },
}

struct CharRange {
    start: char,
    end: char,
}

fn parse_segment_tokens(pattern: &str) -> Option<Vec<SegmentToken>> {
    let mut chars = pattern.chars().peekable();
    let mut tokens = Vec::new();
    while let Some(ch) = chars.next() {
        match ch {
            '*' => tokens.push(SegmentToken::AnySeq),
            '?' => tokens.push(SegmentToken::AnyChar),
            '[' => {
                let negated = chars.next_if_eq(&'^').is_some();
                let mut ranges = Vec::new();
                let mut first = true;
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == ']' && !first {
                        closed = true;
                        break;
                    }
                    first = false;
                    let lo = c;
                    let hi = if chars.next_if_eq(&'-').is_some() {
                        let hi = chars.next()?;
                        if hi < lo {
                            return None;
                        }
                        hi
                    } else {
                        lo
                    };
                    ranges.push(CharRange { start: lo, end: hi });
                }
                if !closed {
                    return None;
                }
                tokens.push(SegmentToken::Class { negated, ranges });
            }
            other => tokens.push(SegmentToken::Literal(other)),
        }
    }
    Some(tokens)
}

fn token_matches(token: &SegmentToken, ch: char) -> bool {
    match token {
        SegmentToken::AnySeq => unreachable!("handled in loop"),
        SegmentToken::AnyChar => true,
        SegmentToken::Literal(expected) => *expected == ch,
        SegmentToken::Class { negated, ranges } => {
            let in_range = ranges
                .iter()
                .any(|range| ch >= range.start && ch <= range.end);
            if *negated { !in_range } else { in_range }
        }
    }
}

fn match_tokens(tokens: &[SegmentToken], text: &[char]) -> bool {
    let mut ti = 0;
    let mut ci = 0;
    let mut star_ti: Option<usize> = None;
    let mut star_ci = 0;
    while ci < text.len() {
        if ti < tokens.len() && matches!(tokens[ti], SegmentToken::AnySeq) {
            star_ti = Some(ti);
            star_ci = ci;
            ti += 1;
        } else if ti < tokens.len() && token_matches(&tokens[ti], text[ci]) {
            ti += 1;
            ci += 1;
        } else if let Some(saved_ti) = star_ti {
            ti = saved_ti + 1;
            star_ci += 1;
            ci = star_ci;
        } else {
            return false;
        }
    }
    while ti < tokens.len() && matches!(tokens[ti], SegmentToken::AnySeq) {
        ti += 1;
    }
    ti == tokens.len()
}

enum CompiledSegment {
    DoubleStar,
    Pattern(Vec<SegmentToken>),
}

fn compile_skill_pattern(raw: &str) -> Option<Vec<CompiledSegment>> {
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return None;
    }
    let mut compiled = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return None;
        }
        if seg == "**" {
            compiled.push(CompiledSegment::DoubleStar);
        } else {
            compiled.push(CompiledSegment::Pattern(parse_segment_tokens(seg)?));
        }
    }
    Some(compiled)
}

fn match_path_segments(pattern: &[CompiledSegment], path_segs: &[Vec<char>]) -> bool {
    let mut pi = 0;
    let mut fi = 0;
    let mut star_pi: Option<usize> = None;
    let mut star_fi = 0;
    while fi < path_segs.len() {
        match pattern.get(pi) {
            Some(CompiledSegment::DoubleStar) => {
                star_pi = Some(pi);
                star_fi = fi;
                pi += 1;
            }
            Some(CompiledSegment::Pattern(tokens)) if match_tokens(tokens, &path_segs[fi]) => {
                pi += 1;
                fi += 1;
            }
            _ => {
                let Some(saved_pi) = star_pi else {
                    return false;
                };
                pi = saved_pi + 1;
                star_fi += 1;
                fi = star_fi;
            }
        }
    }
    while matches!(pattern.get(pi), Some(CompiledSegment::DoubleStar)) {
        pi += 1;
    }
    pi == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_normalization_and_matching_handles_doublestar_and_rejects_traversal() {
        let pats = normalize_path_patterns(&["crates/**/*.rs".to_string(), "**/*.sql".to_string()])
            .expect("valid patterns");
        assert!(skill_matches_any_path(
            &pats,
            &["crates/a/b.rs".to_string()]
        ));
        assert!(skill_matches_any_path(
            &pats,
            &["migrations/001.sql".to_string()]
        ));
        assert!(!skill_matches_any_path(&pats, &["web/app.ts".to_string()]));
        assert!(normalize_path_patterns(&["../escape.rs".to_string()]).is_err());
        assert!(normalize_path_patterns(&["/abs.rs".to_string()]).is_err());
    }
}
