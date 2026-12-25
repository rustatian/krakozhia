//! Typed, validated RustFS object keys.

use std::fmt;

use object_store::path::Path as ObjectPath;
use serde::{Deserialize, Serialize};

use crate::error::ArtifactError;

/// Validated POSIX object key in the Krakozhia RustFS bucket.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ArtifactKey(String);

impl ArtifactKey {
    /// Builds `revisions/{review_id}/{revision}/snapshot.tar.zst`.
    pub fn revision_snapshot(review_id: &str, revision: i32) -> Result<Self, ArtifactError> {
        let rev_id = validate_token("review_id", review_id)?;
        if revision < 1 {
            return Err(ArtifactError::InvalidKey(
                "revision must be at least 1".to_string(),
            ));
        }
        Ok(Self(format!(
            "revisions/{rev_id}/{revision}/snapshot.tar.zst"
        )))
    }

    /// Builds `skills/{name}/{content_hash}.tar.zst`.
    pub fn skill_bundle(name: &str, content_hash: &str) -> Result<Self, ArtifactError> {
        let skill = validate_token("skill name", name)?;
        let hash = validate_sha256_hex(content_hash)?;
        Ok(Self(format!("skills/{skill}/{hash}.tar.zst")))
    }

    /// Builds `audits/{audit_id}/manifest.json`.
    pub fn audit_manifest(audit_id: &str) -> Result<Self, ArtifactError> {
        let audit = validate_token("audit_id", audit_id)?;
        Ok(Self(format!("audits/{audit}/manifest.json")))
    }

    /// Builds `audits/{audit_id}/synthesis/{token}.json`.
    pub fn audit_synthesis(audit_id: &str, token: &str) -> Result<Self, ArtifactError> {
        let audit = validate_token("audit_id", audit_id)?;
        let tok = validate_token("token", token)?;
        Ok(Self(format!("audits/{audit}/synthesis/{tok}.json")))
    }

    /// Builds `audits/{audit_id}/existing-findings-{token}.json` for single-step retries.
    pub fn audit_existing_findings(audit_id: &str, token: &str) -> Result<Self, ArtifactError> {
        let audit = validate_token("audit_id", audit_id)?;
        let tok = validate_token("token", token)?;
        Ok(Self(format!("audits/{audit}/existing-findings-{tok}.json")))
    }

    /// Builds `audits/{audit_id}/steps/{step_slug}/attempt-{attempt}-{token}.json`.
    pub fn step_output(
        audit_id: &str,
        step_slug: &str,
        attempt: u32,
        token: &str,
    ) -> Result<Self, ArtifactError> {
        let audit = validate_token("audit_id", audit_id)?;
        let step = sanitize_step_slug(step_slug)?;
        let tok = validate_token("attempt token", token)?;
        if attempt == 0 {
            return Err(ArtifactError::InvalidKey(
                "attempt must be at least 1".to_string(),
            ));
        }
        Ok(Self(format!(
            "audits/{audit}/steps/{step}/attempt-{attempt}-{tok}.json"
        )))
    }

    /// Builds `audits/{audit_id}/prompts/{step_slug}/attempt-{attempt}-{token}.json.zst`.
    pub fn prompt_archive(
        audit_id: &str,
        step_slug: &str,
        attempt: u32,
        token: &str,
    ) -> Result<Self, ArtifactError> {
        let audit = validate_token("audit_id", audit_id)?;
        let step = sanitize_step_slug(step_slug)?;
        let tok = validate_token("attempt token", token)?;
        if attempt == 0 {
            return Err(ArtifactError::InvalidKey(
                "attempt must be at least 1".to_string(),
            ));
        }
        Ok(Self(format!(
            "audits/{audit}/prompts/{step}/attempt-{attempt}-{tok}.json.zst"
        )))
    }

    /// Parses and validates an object key received over Temporal or from PostgreSQL.
    pub fn parse(raw: &str) -> Result<Self, ArtifactError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ArtifactError::InvalidKey(
                "key must not be empty".to_string(),
            ));
        }
        if trimmed.starts_with('/') || trimmed.contains('\\') || trimmed.contains('\0') {
            return Err(ArtifactError::InvalidKey(format!(
                "key {raw:?} contains disallowed prefix or character"
            )));
        }
        let mut segments = Vec::new();
        for seg in trimmed.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(ArtifactError::InvalidKey(format!(
                    "key {raw:?} contains invalid segment {seg:?}"
                )));
            }
            if !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return Err(ArtifactError::InvalidKey(format!(
                    "key {raw:?} contains disallowed character in segment {seg:?}"
                )));
            }
            segments.push(seg);
        }
        Ok(Self(segments.join("/")))
    }

    /// Returns the canonical key string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Converts this validated key into an `object_store` path.
    pub fn to_object_path(&self) -> ObjectPath {
        ObjectPath::from(self.0.as_str())
    }
}

impl fmt::Display for ArtifactKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn validate_token(label: &str, raw: &str) -> Result<String, ArtifactError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ArtifactError::InvalidKey(format!("{label} is required")));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(ArtifactError::InvalidKey(format!(
            "{label} {raw:?} must not be a traversal segment"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ArtifactError::InvalidKey(format!(
            "{label} {raw:?} contains disallowed characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn sanitize_step_slug(raw: &str) -> Result<String, ArtifactError> {
    let replaced = raw.trim().replace(':', "-");
    validate_token("step", &replaced)
}

fn validate_sha256_hex(raw: &str) -> Result<String, ArtifactError> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ArtifactError::InvalidKey(format!(
            "content_hash {raw:?} must be 64 hexadecimal characters"
        )));
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_constructors_and_parser_validate_segments() {
        let hash = "a".repeat(64);
        assert_eq!(
            ArtifactKey::revision_snapshot("rev-1", 2).unwrap().as_str(),
            "revisions/rev-1/2/snapshot.tar.zst"
        );
        assert_eq!(
            ArtifactKey::skill_bundle("rust-rules", &hash)
                .unwrap()
                .as_str(),
            format!("skills/rust-rules/{hash}.tar.zst")
        );
        assert_eq!(
            ArtifactKey::step_output("aud-1", "agy:correctness-security", 2, "tok9")
                .unwrap()
                .as_str(),
            "audits/aud-1/steps/agy-correctness-security/attempt-2-tok9.json"
        );
        assert_eq!(
            ArtifactKey::prompt_archive("aud-1", "codex:full", 1, "abc123")
                .unwrap()
                .as_str(),
            "audits/aud-1/prompts/codex-full/attempt-1-abc123.json.zst"
        );
        assert_eq!(
            ArtifactKey::audit_synthesis("aud-1", "tok")
                .unwrap()
                .as_str(),
            "audits/aud-1/synthesis/tok.json"
        );
        assert_eq!(
            ArtifactKey::audit_existing_findings("aud-1", "tok")
                .unwrap()
                .as_str(),
            "audits/aud-1/existing-findings-tok.json"
        );
        assert!(ArtifactKey::parse("../secret").is_err());
        assert!(ArtifactKey::parse("/abs/key").is_err());
        assert!(ArtifactKey::parse("audits/a//b").is_err());
        assert!(ArtifactKey::skill_bundle("rust", "short").is_err());
        assert!(ArtifactKey::step_output("aud-1", "codex:full", 0, "tok").is_err());
    }
}
