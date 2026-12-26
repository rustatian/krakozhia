//! Validated RustFS object keys for full-repo snapshots and the single skills bundle.

use std::fmt;

use object_store::path::Path as ObjectPath;

use crate::error::ArtifactError;

/// Validated POSIX object key in the Krakozhia RustFS bucket.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ArtifactKey(String);

impl ArtifactKey {
    /// Builds `reviews/{review_id}/rev-{revision}-{attempt}.tar.zst`.
    ///
    /// Unique attempt tokens let retries upload after an interrupted write.
    pub fn revision_snapshot_attempt(
        review_id: &str,
        revision: i32,
        attempt: &str,
    ) -> Result<Self, ArtifactError> {
        let rev_id = validate_token("review_id", review_id)?;
        if revision < 1 {
            return Err(ArtifactError::InvalidKey(
                "revision must be at least 1".to_string(),
            ));
        }
        let clean_attempt = validate_token("attempt", attempt)?;
        Ok(Self(format!(
            "reviews/{rev_id}/rev-{revision}-{clean_attempt}.tar.zst"
        )))
    }

    /// Returns the single skills bundle key `skills/bundle.tar.zst`.
    pub fn skills_bundle() -> Self {
        Self("skills/bundle.tar.zst".to_string())
    }

    /// Parses and validates an object key received over Temporal.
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
        for seg in trimmed.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(ArtifactError::InvalidKey(format!(
                    "key {raw:?} contains invalid segment {seg:?}"
                )));
            }
            if !seg.bytes().all(is_key_byte) {
                return Err(ArtifactError::InvalidKey(format!(
                    "key {raw:?} contains disallowed character in segment {seg:?}"
                )));
            }
        }
        Ok(Self(trimmed.to_string()))
    }

    pub(crate) fn to_object_path(&self) -> ObjectPath {
        ObjectPath::from(self.0.as_str())
    }
}

impl fmt::Display for ArtifactKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
}

fn validate_token<'a>(label: &str, raw: &'a str) -> Result<&'a str, ArtifactError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ArtifactError::InvalidKey(format!("{label} is required")));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(ArtifactError::InvalidKey(format!(
            "{label} {raw:?} must not be a traversal segment"
        )));
    }
    if !trimmed.bytes().all(is_key_byte) {
        return Err(ArtifactError::InvalidKey(format!(
            "{label} {raw:?} contains disallowed characters"
        )));
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_constructors_and_parser_validate_segments() {
        assert_eq!(
            ArtifactKey::revision_snapshot_attempt("rev-1", 2, "a1b2c3d4")
                .unwrap()
                .to_string(),
            "reviews/rev-1/rev-2-a1b2c3d4.tar.zst"
        );
        assert!(ArtifactKey::revision_snapshot_attempt("rev-1", 0, "a1b2c3d4").is_err());
        assert!(ArtifactKey::revision_snapshot_attempt("rev-1", 2, "../bad").is_err());
        assert_eq!(
            ArtifactKey::skills_bundle().to_string(),
            "skills/bundle.tar.zst"
        );
        assert_eq!(
            ArtifactKey::parse("  reviews/rev-1/rev-2-a1b2c3d4.tar.zst  ")
                .unwrap()
                .to_string(),
            "reviews/rev-1/rev-2-a1b2c3d4.tar.zst"
        );
        assert!(ArtifactKey::parse("../secret").is_err());
        assert!(ArtifactKey::parse("/abs/key").is_err());
        assert!(ArtifactKey::parse("reviews/a//b").is_err());
    }
}
