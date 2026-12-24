//! Review skill validation, content hashing, path matching, and lockfile detection.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::ApiError;

const MAX_SKILL_NAME_LEN: usize = 128;
const MAX_SKILL_LENS_LEN: usize = 64;
const MAX_SKILL_FRONTMATTER_BYTES: usize = 64 * 1024;

/// Parsed `name` and `description` fields from `SKILL.md` YAML frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFrontmatter {
    /// Skill name declared in frontmatter.
    pub name: String,
    /// Normalized single-line skill description.
    pub description: String,
}

const REVIEW_LOCKFILES: &[&str] = &[
    "Cargo.lock",
    "go.sum",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "composer.lock",
    "poetry.lock",
    "uv.lock",
    "Package.resolved",
];

/// File metadata entry included in a deterministic review skill content hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSkillFileDigest {
    /// Skill-relative POSIX file path.
    pub rel_path: String,
    /// True when the file has the executable bit set.
    pub executable: bool,
    /// Lowercase hexadecimal SHA-256 digest of the file bytes.
    pub sha256: String,
}

/// Reports whether `path` is a generated dependency lockfile omitted from diffs.
pub fn is_review_lockfile(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim().trim_end_matches('/');
    let base = trimmed.rsplit_once('/').map_or(trimmed, |(_, file)| file);
    REVIEW_LOCKFILES.contains(&base)
}

/// Validates and lowercases a database-backed review skill name.
pub fn validate_skill_name(name: &str) -> Result<String, ApiError> {
    let normalized = name.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(ApiError::invalid_argument("skill name is required"));
    }
    if normalized == "krakozhia" {
        return Err(ApiError::invalid_argument(
            "skill name \"krakozhia\" is reserved for the bundled skill",
        ));
    }
    if normalized.len() > MAX_SKILL_NAME_LEN {
        return Err(ApiError::invalid_argument(format!(
            "skill name exceeds {MAX_SKILL_NAME_LEN} bytes"
        )));
    }
    for (idx, byte) in normalized.bytes().enumerate() {
        let is_alnum = byte.is_ascii_lowercase() || byte.is_ascii_digit();
        if idx == 0 && !is_alnum {
            return Err(ApiError::invalid_argument("invalid skill name"));
        }
        if !is_alnum && byte != b'.' && byte != b'_' && byte != b'-' {
            return Err(ApiError::invalid_argument("invalid skill name"));
        }
    }
    Ok(normalized)
}

/// Validates and lowercases a specialist lens identifier.
pub fn validate_skill_lens(lens: &str) -> Result<String, ApiError> {
    let normalized = lens.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(ApiError::invalid_argument("skill lens name is required"));
    }
    if normalized.len() > MAX_SKILL_LENS_LEN {
        return Err(ApiError::invalid_argument(format!(
            "skill lens exceeds {MAX_SKILL_LENS_LEN} bytes"
        )));
    }
    for (idx, byte) in normalized.bytes().enumerate() {
        let is_alnum = byte.is_ascii_lowercase() || byte.is_ascii_digit();
        if idx == 0 && !is_alnum {
            return Err(ApiError::invalid_argument("invalid skill lens name"));
        }
        if !is_alnum && byte != b'-' {
            return Err(ApiError::invalid_argument("invalid skill lens name"));
        }
    }
    Ok(normalized)
}

/// Computes the deterministic `review-skill-v1` SHA-256 hex digest for a skill.
pub fn compute_skill_content_hash(overlay_md: &str, files: &[ReviewSkillFileDigest]) -> String {
    let mut sorted: Vec<&ReviewSkillFileDigest> = files.iter().collect();
    sorted.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let overlay_sum = hex::encode(Sha256::digest(overlay_md.trim().as_bytes()));
    let mut hasher = Sha256::new();
    hasher.update(b"review-skill-v1\n");
    hasher.update(format!("overlay:{overlay_sum}\n").as_bytes());
    for entry in sorted {
        hasher.update(
            format!(
                "{}\0{}\0{}\n",
                entry.rel_path, entry.executable, entry.sha256
            )
            .as_bytes(),
        );
    }
    hex::encode(hasher.finalize())
}

/// Parses `name` and `description` from a `SKILL.md` YAML frontmatter block.
pub fn parse_skill_frontmatter(raw: &[u8]) -> Result<SkillFrontmatter, ApiError> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| ApiError::invalid_argument("SKILL.md must be valid UTF-8"))?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized = stripped.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return Err(ApiError::invalid_argument(
            "SKILL.md must start with YAML frontmatter delimiter ---",
        ));
    };
    let bounded = if rest.len() > MAX_SKILL_FRONTMATTER_BYTES {
        let mut cut = MAX_SKILL_FRONTMATTER_BYTES;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        &rest[..cut]
    } else {
        rest
    };

    let mut header_lines = Vec::new();
    let mut closed = false;
    for line in bounded.split('\n') {
        if line.trim_end_matches([' ', '\t']) == "---" {
            closed = true;
            break;
        }
        header_lines.push(line);
    }
    if !closed {
        return Err(ApiError::invalid_argument(
            "SKILL.md frontmatter is missing closing --- delimiter",
        ));
    }

    let mut name = String::new();
    let mut description = String::new();
    let mut idx = 0usize;
    while idx < header_lines.len() {
        let line = header_lines[idx];
        let trimmed = line.trim();
        idx += 1;
        if trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            return Err(ApiError::invalid_argument(
                "invalid SKILL.md YAML frontmatter line",
            ));
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if key != "name" && key != "description" {
            continue;
        }
        let parsed = if matches!(val, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
            let mut block = Vec::new();
            while idx < header_lines.len() {
                let next = header_lines[idx];
                if next.starts_with([' ', '\t']) || next.trim().is_empty() {
                    block.push(next.trim());
                    idx += 1;
                } else {
                    break;
                }
            }
            block.join(" ")
        } else {
            unquote_yaml_scalar(val)?
        };
        if key == "name" {
            name = parsed.trim().to_string();
        } else {
            description = parsed.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }

    Ok(SkillFrontmatter { name, description })
}

fn unquote_yaml_scalar(raw: &str) -> Result<String, ApiError> {
    if let Some(rest) = raw.strip_prefix('\'') {
        let Some(inner) = rest.strip_suffix('\'') else {
            return Err(ApiError::invalid_argument(
                "unterminated single-quoted YAML value in SKILL.md",
            ));
        };
        return Ok(inner.replace("''", "'"));
    }
    if let Some(rest) = raw.strip_prefix('"') {
        let Some(inner) = rest.strip_suffix('"') else {
            return Err(ApiError::invalid_argument(
                "unterminated double-quoted YAML value in SKILL.md",
            ));
        };
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => {
                        return Err(ApiError::invalid_argument(
                            "dangling escape in SKILL.md YAML frontmatter",
                        ));
                    }
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }
    Ok(raw.to_string())
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_review_lockfile_matches_exact_eleven_basenames() {
        let lockfiles = [
            "Cargo.lock",
            "crates/api/Cargo.lock",
            "go.sum",
            "package-lock.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "bun.lock",
            "bun.lockb",
            "composer.lock",
            "poetry.lock",
            "uv.lock",
            "Package.resolved",
            r"ios\Package.resolved",
        ];
        for path in lockfiles {
            assert!(is_review_lockfile(path), "expected lockfile: {path}");
        }

        let non_lockfiles = [
            "Cargo.toml",
            "go.mod",
            "package.json",
            "cargo.lock",
            "src/lock.rs",
            "",
        ];
        for path in non_lockfiles {
            assert!(!is_review_lockfile(path), "unexpected lockfile: {path}");
        }
    }

    #[test]
    fn validate_skill_name_enforces_rules_and_reserved_name() {
        let max_len = "a".repeat(128);
        let too_long = "a".repeat(129);
        let cases = [
            ("trimmed_lowercase", "  Rust-Review  ", Some("rust-review")),
            ("dot_and_underscore", "go_1.27-guide", Some("go_1.27-guide")),
            ("max_len", max_len.as_str(), Some(max_len.as_str())),
            ("empty", "  ", None),
            ("reserved", "krakozhia", None),
            ("reserved_upper", "KRAKOZHIA", None),
            ("leading_dash", "-skill", None),
            ("slash", "foo/bar", None),
            ("too_long", too_long.as_str(), None),
        ];

        for (name, input, expected) in cases {
            let actual = validate_skill_name(input);
            match expected {
                Some(want) => assert_eq!(actual.unwrap(), want, "case {name}"),
                None => assert!(actual.is_err(), "case {name} expected err, got {actual:?}"),
            }
        }
    }

    #[test]
    fn validate_skill_lens_enforces_length_and_charset() {
        let max_len = "a".repeat(64);
        let too_long = "a".repeat(65);
        let cases = [
            ("trimmed_lowercase", " Infra-Ops ", Some("infra-ops")),
            ("max_len", max_len.as_str(), Some(max_len.as_str())),
            ("empty", "", None),
            ("leading_dash", "-ops", None),
            ("underscore", "infra_ops", None),
            ("too_long", too_long.as_str(), None),
        ];

        for (name, input, expected) in cases {
            let actual = validate_skill_lens(input);
            match expected {
                Some(want) => assert_eq!(actual.unwrap(), want, "case {name}"),
                None => assert!(actual.is_err(), "case {name} expected err, got {actual:?}"),
            }
        }
    }

    #[test]
    fn compute_skill_content_hash_matches_go_format() {
        let files_a = [
            ReviewSkillFileDigest {
                rel_path: "scripts/run.sh".to_string(),
                executable: true,
                sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                    .to_string(),
            },
            ReviewSkillFileDigest {
                rel_path: "SKILL.md".to_string(),
                executable: false,
                sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                    .to_string(),
            },
        ];
        let files_b = [files_a[1].clone(), files_a[0].clone()];

        let hash_a = compute_skill_content_hash("  overlay body \n", &files_a);
        let hash_b = compute_skill_content_hash("overlay body", &files_b);

        // Expected digest computed independently with Python hashlib for:
        // "review-skill-v1\noverlay:" + sha256("overlay body") + "\n"
        // + "SKILL.md\0false\0<64 a>\n" + "scripts/run.sh\0true\0<64 b>\n"
        let expected = "ccd688499ae84aee68ecb9245b46d5926d7384a4f064b929b4d12533439a002f";
        assert_eq!(hash_a, expected);
        assert_eq!(hash_b, expected);
    }

    #[test]
    fn skill_matches_any_path_handles_globs_and_rejects_invalid_patterns() {
        let cases = [
            (
                "double_star_zero_dirs",
                vec!["**/*.rs"],
                vec!["lib.rs"],
                true,
            ),
            (
                "double_star_nested_dirs",
                vec!["**/*.rs"],
                vec!["crates/api/src/lib.rs"],
                true,
            ),
            (
                "backslash_normalized",
                vec![r"k8s\**"],
                vec![r"k8s\apps\deploy.yaml"],
                true,
            ),
            (
                "trailing_double_star_dir_exact",
                vec!["k8s/**"],
                vec!["k8s"],
                true,
            ),
            (
                "middle_double_star_zero",
                vec!["**/migrations/**"],
                vec!["migrations/001.sql"],
                true,
            ),
            (
                "single_segment_star",
                vec!["*Tests.swift"],
                vec!["AppTests.swift"],
                true,
            ),
            (
                "single_segment_star_does_not_cross_slash",
                vec!["*Tests.swift"],
                vec!["Tests/AppTests.swift"],
                false,
            ),
            (
                "rejects_empty_pattern",
                vec!["", "   "],
                vec!["main.go"],
                false,
            ),
            (
                "rejects_absolute_pattern",
                vec!["/etc/**"],
                vec!["etc/passwd"],
                false,
            ),
            (
                "rejects_dot_segment",
                vec!["./main.go"],
                vec!["main.go"],
                false,
            ),
            (
                "rejects_parent_segment",
                vec!["../secret.yaml"],
                vec!["secret.yaml"],
                false,
            ),
            (
                "rejects_double_slash",
                vec!["k8s//*.yaml"],
                vec!["k8s/a.yaml"],
                false,
            ),
            (
                "rejects_unclosed_bracket",
                vec!["k8s/[unclosed.yaml"],
                vec!["k8s/a.yaml"],
                false,
            ),
            (
                "second_pattern_matches",
                vec!["../bad", "**/*.sql"],
                vec!["db/043.sql"],
                true,
            ),
        ];

        for (name, patterns, files, want) in cases {
            let pat_vec: Vec<String> = patterns.into_iter().map(str::to_string).collect();
            let file_vec: Vec<String> = files.into_iter().map(str::to_string).collect();
            assert_eq!(
                skill_matches_any_path(&pat_vec, &file_vec),
                want,
                "case {name}"
            );
        }
    }

    #[test]
    fn parse_skill_frontmatter_and_normalize_path_patterns_validate_edge_cases() {
        let fm = parse_skill_frontmatter(
            b"\xef\xbb\xbf---\r\nname: \"rust-rules\"\r\ndescription: >-\r\n  First line\r\n  second line\r\n---\r\nbody\n",
        )
        .expect("parse valid frontmatter");
        assert_eq!(fm.name, "rust-rules");
        assert_eq!(fm.description, "First line second line");
        assert!(parse_skill_frontmatter(b"name: missing-delim").is_err());

        let normalized =
            normalize_path_patterns(&[r"crates\**\*.rs".to_string(), "crates/**/*.rs".to_string()])
                .expect("normalize patterns");
        assert_eq!(normalized, vec!["crates/**/*.rs"]);
        assert!(normalize_path_patterns(&["crates/[z-a].rs".to_string()]).is_err());
        assert!(normalize_path_patterns(&["crates/[unclosed.rs".to_string()]).is_err());
    }
}
