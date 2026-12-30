//! Review skill DTOs, limits, frontmatter parsing, validation, and content hashing.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::ApiError;

mod glob;
pub use self::glob::{
    normalize_path_patterns, normalize_repo_patterns, skill_matches_any_path, skill_matches_repo,
};

/// Maximum number of files stored in one review skill bundle.
pub const MAX_SKILL_FILES: usize = 512;
/// Maximum byte size allowed for one file in a review skill bundle (4 MiB).
pub const MAX_SKILL_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum total byte size allowed for all files in a review skill bundle (16 MiB).
pub const MAX_SKILL_TOTAL_BYTES: usize = 16 * 1024 * 1024;
/// Canonical entrypoint file inside every review skill bundle.
pub const SKILL_MAIN_FILE: &str = "SKILL.md";
/// Optional global review rules file stored at the root of `skills/bundle.tar.zst`.
pub const GLOBAL_RULES_FILE: &str = "GLOBAL_RULES.md";
/// Maximum byte size for `GLOBAL_RULES.md`, matching the Antigravity per-file rule cap.
pub const MAX_GLOBAL_RULES_BYTES: usize = 24_000;

const MAX_SKILL_NAME_LEN: usize = 128;
const MAX_SKILL_LENS_LEN: usize = 64;
const MAX_SKILL_FRONTMATTER_BYTES: usize = 64 * 1024;

pub const REVIEW_LOCKFILES: &[&str] = &[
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

/// Raw file payload for packaging a review skill into `skills/bundle.tar.zst`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewSkillFilePayload {
    pub rel_path: String,
    pub content: Vec<u8>,
    pub executable: bool,
    pub sha256: String,
}

/// Parsed `name` and `description` fields from `SKILL.md` YAML frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
}

/// File metadata entry included in a deterministic review skill content hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSkillFileDigest {
    pub rel_path: String,
    pub executable: bool,
    pub sha256: String,
}

/// Source manifest JSON (`review-skills/manifest.json`) read by `krakozhia skills upload` and tests.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleManifestFile {
    #[serde(default)]
    pub global_rules: Option<String>,
    pub skills: Vec<ManifestSkillEntry>,
}

/// One skill entry inside `BundleManifestFile`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestSkillEntry {
    pub name: String,
    #[serde(default)]
    pub repo_patterns: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub path_patterns: Vec<String>,
    #[serde(default)]
    pub lenses: Vec<String>,
}

impl ManifestSkillEntry {
    /// Validates and normalizes this source manifest entry into a bundle manifest entry.
    pub fn to_bundle_entry(
        &self,
        description: String,
        content_hash: String,
    ) -> Result<SkillsBundleEntry, ApiError> {
        Ok(SkillsBundleEntry {
            name: validate_skill_name(&self.name)?,
            description,
            repo_patterns: normalize_repo_patterns(&self.repo_patterns)?,
            languages: crate::lang::normalize_languages(&self.languages)?,
            path_patterns: normalize_path_patterns(&self.path_patterns)?,
            lenses: normalize_skill_lenses(&self.lenses)?,
            content_hash,
        })
    }
}

/// Metadata for one skill packaged inside `skills/bundle.tar.zst`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsBundleEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Optional `owner/repo` glob patterns (empty means all repositories).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repo_patterns: Vec<String>,
    /// Normalized language filters (empty means language-agnostic).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lenses: Vec<String>,
    /// Deterministic `review-skill-v1` SHA-256 hex digest.
    pub content_hash: String,
}

/// Manifest stored as `manifest.json` inside `skills/bundle.tar.zst`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsBundleManifest {
    #[serde(default)]
    pub skills: Vec<SkillsBundleEntry>,
}

/// Reports whether `path` is a generated dependency lockfile omitted from diffs.
pub fn is_review_lockfile(path: &str) -> bool {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    REVIEW_LOCKFILES.contains(&base)
}

/// Reports whether `path` is an Antigravity harness configuration file forbidden in untrusted snapshots.
pub fn is_untrusted_agent_config_path(path: &str) -> bool {
    let mut segments = path.trim().split(['/', '\\']).filter(|seg| !seg.is_empty());
    let Some(last) = segments.next_back() else {
        return false;
    };
    let is_config_file = last.eq_ignore_ascii_case("mcp_config.json")
        || last.eq_ignore_ascii_case("hooks.json")
        || last.eq_ignore_ascii_case("plugins.json")
        || last.eq_ignore_ascii_case("plugin.json")
        || last.eq_ignore_ascii_case("skills.json")
        || last.eq_ignore_ascii_case("rules.json");
    if !is_config_file {
        return false;
    }
    segments.any(|seg| {
        seg.eq_ignore_ascii_case(".agents")
            || seg.eq_ignore_ascii_case(".agent")
            || seg.eq_ignore_ascii_case("_agents")
            || seg.eq_ignore_ascii_case("_agent")
    })
}

/// Validates that `GLOBAL_RULES.md` is valid UTF-8 and within `MAX_GLOBAL_RULES_BYTES`.
pub fn validate_global_rules(raw: &[u8]) -> Result<&str, ApiError> {
    if raw.len() > MAX_GLOBAL_RULES_BYTES {
        return Err(ApiError::invalid_argument(format!(
            "{GLOBAL_RULES_FILE} exceeds {MAX_GLOBAL_RULES_BYTES} bytes"
        )));
    }
    std::str::from_utf8(raw)
        .map_err(|_| ApiError::invalid_argument(format!("{GLOBAL_RULES_FILE} must be valid UTF-8")))
}

/// Validates and lowercases a review skill name.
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
    let bytes = normalized.as_bytes();
    let valid_start = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
    let valid_rest = bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'));
    if !valid_start || !valid_rest {
        return Err(ApiError::invalid_argument("invalid skill name"));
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
    let bytes = normalized.as_bytes();
    let valid_start = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
    let valid_rest = bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    if !valid_start || !valid_rest {
        return Err(ApiError::invalid_argument("invalid skill lens name"));
    }
    Ok(normalized)
}

/// Validates, lowercases, deduplicates, and sorts specialist lens identifiers.
pub fn normalize_skill_lenses(raw: &[String]) -> Result<Vec<String>, ApiError> {
    let set = raw
        .iter()
        .map(|entry| validate_skill_lens(entry))
        .collect::<Result<BTreeSet<_>, _>>()?;
    Ok(set.into_iter().collect())
}

/// Computes the deterministic `review-skill-v1` SHA-256 hex digest for a skill.
pub fn compute_skill_content_hash(files: &[ReviewSkillFileDigest]) -> String {
    let mut sorted: Vec<&ReviewSkillFileDigest> = files.iter().collect();
    sorted.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let mut hasher = Sha256::new();
    hasher.update(b"review-skill-v1\n");
    for entry in sorted {
        hasher.update(entry.rel_path.as_bytes());
        let exec_marker: &[u8] = if entry.executable {
            b"\0true\0"
        } else {
            b"\0false\0"
        };
        hasher.update(exec_marker);
        hasher.update(entry.sha256.as_bytes());
        hasher.update(b"\n");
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
    let bounded = crate::truncate_utf8(rest, MAX_SKILL_FRONTMATTER_BYTES);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_frontmatter_and_hash_are_deterministic() {
        let raw = b"---\nname: rust-rules\ndescription: >\n  Rule one.\n  Rule two.\n---\n# Body\n";
        let fm = parse_skill_frontmatter(raw).expect("parse frontmatter");
        assert_eq!(fm.name, "rust-rules");
        assert_eq!(fm.description, "Rule one. Rule two.");
        assert!(validate_skill_name("krakozhia").is_err());
        assert_eq!(
            validate_skill_name("Rust-Rules"),
            Ok("rust-rules".to_string())
        );
        assert!(is_review_lockfile("crates/api/Cargo.lock"));
        assert!(!is_review_lockfile("src/main.rs"));

        let a = vec![
            ReviewSkillFileDigest {
                rel_path: "b.md".to_string(),
                executable: false,
                sha256: "2".to_string(),
            },
            ReviewSkillFileDigest {
                rel_path: "a.md".to_string(),
                executable: true,
                sha256: "1".to_string(),
            },
        ];
        let mut b = a.clone();
        b.reverse();
        assert_eq!(
            compute_skill_content_hash(&a),
            compute_skill_content_hash(&b)
        );

        let exact_rules = vec![b'r'; MAX_GLOBAL_RULES_BYTES];
        assert!(validate_global_rules(&exact_rules).is_ok());
        let oversized_rules = vec![b'r'; MAX_GLOBAL_RULES_BYTES + 1];
        assert!(validate_global_rules(&oversized_rules).is_err());
        assert!(validate_global_rules(&[0xff, 0xfe]).is_err());
    }

    #[test]
    fn untrusted_agent_config_paths_match_only_harness_configs() {
        let cases = [
            (".agents/mcp_config.json", true),
            (".agent/hooks.json", true),
            ("_agents/plugins.json", true),
            ("_agent/plugins/foo/plugin.json", true),
            (".agents/skills.json", true),
            (".agent/rules.json", true),
            ("nested/_agents/skills.json", true),
            ("nested/dir/.agents/plugins/foo/mcp_config.json", true),
            ("UPPER/.AGENTS/MCP_CONFIG.JSON", true),
            (".agents\\hooks.json", true),
            ("AGENTS.md", false),
            (".agents/skills/demo/SKILL.md", false),
            (".agents/rules/style.md", false),
            ("hooks.json", false),
            ("skills.json", false),
            ("config/rules.json", false),
            ("src/mcp_config.json", false),
            ("config/plugin.json", false),
            (".agents", false),
        ];
        for (path, want) in cases {
            assert_eq!(
                is_untrusted_agent_config_path(path),
                want,
                "unexpected result for path {path:?}"
            );
        }
    }
}
