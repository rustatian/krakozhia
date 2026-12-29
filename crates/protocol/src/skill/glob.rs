//! `**`-aware repository-relative glob pattern validation and matching for skills.

use std::collections::BTreeSet;

use crate::error::ApiError;

/// Validates, normalizes, and deduplicates repository-relative skill glob patterns.
pub fn normalize_path_patterns(raw: &[String]) -> Result<Vec<String>, ApiError> {
    let mut set = BTreeSet::new();
    for entry in raw {
        set.insert(parse_skill_pattern(entry)?.normalized);
    }
    Ok(set.into_iter().collect())
}

/// Validates, lowercases, and deduplicates `owner/repo` repository glob patterns.
pub fn normalize_repo_patterns(raw: &[String]) -> Result<Vec<String>, ApiError> {
    let mut set = BTreeSet::new();
    for entry in raw {
        set.insert(parse_repo_pattern(entry)?.normalized);
    }
    Ok(set.into_iter().collect())
}

/// Reports whether any valid `owner/repo` pattern matches `repo_full_name`.
pub fn skill_matches_repo(patterns: &[String], repo_full_name: &str) -> bool {
    let normalized_repo = repo_full_name.trim().to_ascii_lowercase();
    if normalized_repo.is_empty() {
        return false;
    }
    let compiled_patterns: Vec<Vec<CompiledSegment>> = patterns
        .iter()
        .filter_map(|raw| parse_repo_pattern(raw).ok().map(|p| p.segments))
        .collect();
    matches_compiled_patterns(&compiled_patterns, std::slice::from_ref(&normalized_repo))
}

/// Reports whether any valid pattern matches any path in `file_paths`.
pub fn skill_matches_any_path(patterns: &[String], file_paths: &[String]) -> bool {
    let compiled_patterns: Vec<Vec<CompiledSegment>> = patterns
        .iter()
        .filter_map(|raw| parse_skill_pattern(raw).ok().map(|p| p.segments))
        .collect();
    matches_compiled_patterns(&compiled_patterns, file_paths)
}

fn parse_repo_pattern(raw: &str) -> Result<ParsedPattern, ApiError> {
    let lowered = raw.trim().to_ascii_lowercase();
    let parsed = parse_skill_pattern(&lowered)?;
    let mut parts = parsed.normalized.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(ApiError::invalid_argument(format!(
            "repo pattern \"{}\" must have exactly one '/' (owner/repo)",
            parsed.normalized
        )));
    };
    if owner == "**" || repo == "**" {
        return Err(ApiError::invalid_argument(format!(
            "repo pattern \"{}\" cannot use '**'",
            parsed.normalized
        )));
    }
    Ok(parsed)
}

fn matches_compiled_patterns(
    compiled_patterns: &[Vec<CompiledSegment>],
    file_paths: &[String],
) -> bool {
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
        match (tokens.get(ti), star_ti) {
            (Some(SegmentToken::AnySeq), _) => {
                star_ti = Some(ti);
                star_ci = ci;
                ti += 1;
            }
            (Some(token), _) if token_matches(token, text[ci]) => {
                ti += 1;
                ci += 1;
            }
            (_, Some(saved_ti)) => {
                ti = saved_ti + 1;
                star_ci += 1;
                ci = star_ci;
            }
            (_, None) => return false,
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

struct ParsedPattern {
    normalized: String,
    segments: Vec<CompiledSegment>,
}

fn parse_skill_pattern(raw: &str) -> Result<ParsedPattern, ApiError> {
    let clean = raw.replace('\\', "/");
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return Err(ApiError::invalid_argument("empty skill path pattern"));
    }
    if trimmed.starts_with('/') {
        return Err(ApiError::invalid_argument(format!(
            "skill path pattern \"{raw}\" must be relative"
        )));
    }
    let mut segments = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(ApiError::invalid_argument(format!(
                "invalid segment \"{seg}\" in skill path pattern \"{raw}\""
            )));
        }
        if seg == "**" {
            segments.push(CompiledSegment::DoubleStar);
        } else {
            let Some(tokens) = parse_segment_tokens(seg) else {
                return Err(ApiError::invalid_argument(format!(
                    "invalid skill path pattern \"{raw}\""
                )));
            };
            segments.push(CompiledSegment::Pattern(tokens));
        }
    }
    Ok(ParsedPattern {
        normalized: trimmed.to_string(),
        segments,
    })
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

        let repo_pats = normalize_repo_patterns(&[
            "Rapira-RS/*".to_string(),
            "temporalio/roadrunner-temporal".to_string(),
        ])
        .expect("valid repo patterns");
        assert_eq!(
            repo_pats,
            vec![
                "rapira-rs/*".to_string(),
                "temporalio/roadrunner-temporal".to_string()
            ]
        );
        let match_cases = [
            ("rapira-rs/rapira", true),
            ("rapira-rs/rapira-windows", true),
            ("TEMPORALIO/RoadRunner-Temporal", true),
            ("roadrunner-server/roadrunner", false),
            ("", false),
        ];
        for (repo, want) in match_cases {
            assert_eq!(
                skill_matches_repo(&repo_pats, repo),
                want,
                "repo match {repo:?}"
            );
        }
        assert!(skill_matches_repo(
            &["Rapira-RS/*".to_string()],
            "Rapira-RS/rapira"
        ));
        assert!(skill_matches_repo(
            &["Rapira-RS/*".to_string()],
            "rapira-rs/rapira"
        ));
        assert!(!skill_matches_repo(&["owner/**".to_string()], "owner/repo"));
        let invalid_repo_patterns = [
            "noslash",
            "a/b/c",
            "../evil",
            "/owner/repo",
            "owner/**",
            "**/repo",
        ];
        for bad in invalid_repo_patterns {
            assert!(
                normalize_repo_patterns(&[bad.to_string()]).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }
}
