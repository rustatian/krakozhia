//! Review skill DTOs, limits, frontmatter parsing, validation, and content hashing.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::error::ApiError;
use crate::is_false;

mod glob;
pub use self::glob::{normalize_path_patterns, skill_matches_any_path};

/// Maximum number of files stored in one review skill bundle.
pub const MAX_SKILL_FILES: usize = 512;
/// Maximum byte size allowed for one file in a review skill bundle (4 MiB).
pub const MAX_SKILL_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum total byte size allowed for all files in a review skill bundle (16 MiB).
pub const MAX_SKILL_TOTAL_BYTES: usize = 16 * 1024 * 1024;
/// Maximum byte size allowed for a skill overlay Markdown string (256 KiB).
pub const MAX_SKILL_OVERLAY_BYTES: usize = 256 * 1024;
/// Canonical entrypoint file inside every review skill bundle.
pub const SKILL_MAIN_FILE: &str = "SKILL.md";

const MAX_SKILL_NAME_LEN: usize = 128;
const MAX_SKILL_LENS_LEN: usize = 64;
const MAX_SKILL_FRONTMATTER_BYTES: usize = 64 * 1024;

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

/// Metadata summary for one database-backed review skill.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSkillSummary {
    /// Skill slug name.
    pub name: String,
    /// Description parsed from `SKILL.md` frontmatter.
    pub description: String,
    /// Optional project scope slug.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// Normalized language filters.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Normalized glob path patterns.
    #[serde(default)]
    pub path_patterns: Vec<String>,
    /// Normalized specialist lens filters.
    #[serde(default)]
    pub lenses: Vec<String>,
    /// Optional overlay Markdown text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub overlay_md: String,
    /// Deterministic `review-skill-v1` SHA-256 content hash.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_hash: String,
    /// True when the skill is enabled.
    #[serde(default)]
    pub enabled: bool,
    /// True when `overlay_md` is non-empty.
    #[serde(default)]
    pub has_overlay: bool,
    /// Total file count stored in the skill.
    #[serde(default)]
    pub file_count: i32,
    /// Total byte count across stored files.
    #[serde(default)]
    pub total_bytes: i64,
    /// Creation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    /// Last update timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

/// Base64-encoded file payload for a review skill.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSkillFilePayload {
    /// Skill-relative POSIX path.
    pub rel_path: String,
    /// Raw file bytes encoded as standard base64 in JSON.
    #[serde(with = "base64_bytes")]
    pub content: Vec<u8>,
    /// True when the file is executable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub executable: bool,
    /// Lowercase SHA-256 hex digest of `content`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
}

/// Full review skill metadata and file payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSkillDetail {
    /// Skill metadata summary.
    pub skill: ReviewSkillSummary,
    /// Stored skill files.
    #[serde(default)]
    pub files: Vec<ReviewSkillFilePayload>,
}

/// Request payload for `PUT /api/v1/skills/{name}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertReviewSkillRequest {
    /// Optional project scope update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Optional language filter list replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub languages: Option<Vec<String>>,
    /// Optional path pattern list replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_patterns: Option<Vec<String>>,
    /// Optional lens filter list replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lenses: Option<Vec<String>>,
    /// Optional overlay Markdown update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_md: Option<String>,
    /// Optional enabled flag update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Full set of files belonging to the skill.
    #[serde(default)]
    pub files: Vec<ReviewSkillFilePayload>,
}

/// Parsed `name` and `description` fields from `SKILL.md` YAML frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFrontmatter {
    /// Skill name declared in frontmatter.
    pub name: String,
    /// Normalized single-line skill description.
    pub description: String,
}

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

/// Metadata for one skill packaged inside `skills/bundle.tar.zst`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsBundleEntry {
    /// Normalized skill slug name.
    pub name: String,
    /// Description parsed from `SKILL.md` frontmatter.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Optional project scope slug (empty means general).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// Normalized language filters (empty means language-agnostic).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// Normalized glob path patterns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_patterns: Vec<String>,
    /// Normalized specialist lens filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lenses: Vec<String>,
    /// Optional overlay Markdown appended to `SKILL.md`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub overlay_md: String,
    /// Deterministic `review-skill-v1` SHA-256 hex digest.
    pub content_hash: String,
}

/// Manifest stored as `manifest.json` inside `skills/bundle.tar.zst`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsBundleManifest {
    /// Bundle creation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_at: Option<DateTime<Utc>>,
    /// Packaged skills sorted by name.
    #[serde(default)]
    pub skills: Vec<SkillsBundleEntry>,
}

/// Reports whether `path` is a generated dependency lockfile omitted from diffs.
pub fn is_review_lockfile(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim().trim_end_matches('/');
    let base = trimmed.rsplit_once('/').map_or(trimmed, |(_, file)| file);
    REVIEW_LOCKFILES.contains(&base)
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

mod base64_bytes {
    use super::*;

    pub(super) fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(encoded).map_err(serde::de::Error::custom)
    }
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
            compute_skill_content_hash("overlay", &a),
            compute_skill_content_hash("  overlay\n", &b)
        );
    }

    #[test]
    fn skill_file_payload_encodes_base64() {
        let payload = ReviewSkillFilePayload {
            rel_path: "SKILL.md".to_string(),
            content: b"hello".to_vec(),
            executable: false,
            sha256: "abc".to_string(),
        };
        let val = serde_json::to_value(&payload).expect("serialize");
        assert_eq!(val["content"], serde_json::json!("aGVsbG8="));
        let back: ReviewSkillFilePayload = serde_json::from_value(val).expect("deserialize");
        assert_eq!(back, payload);
    }
}
