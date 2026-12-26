//! Structured API error types and review ID validation.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Machine-readable error classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    InvalidArgument,
    Conflict,
    Internal,
}

/// Structured domain validation or store error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("{message}")]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
}

impl ApiError {
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::NotFound,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidArgument,
            message: message.into(),
        }
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Conflict,
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Internal,
            message: message.into(),
        }
    }
}

/// Validates a review identifier (`1..=128` ASCII `[A-Za-z0-9_-]`, first byte not `-`).
pub fn validate_review_id(id: &str) -> Result<(), ApiError> {
    if id.is_empty()
        || id.len() > 128
        || id.starts_with('-')
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ApiError::invalid_argument("invalid review id"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_review_id_checks_bounds_and_charset() {
        let max_len = "a".repeat(128);
        let too_long = "a".repeat(129);
        let cases = [
            ("typical", "rev_0123456789abcdef", true),
            ("max_128", max_len.as_str(), true),
            ("empty", "", false),
            ("too_long", too_long.as_str(), false),
            ("leading_dash", "-rev_1", false),
            ("slash", "rev/1", false),
            ("dot", "rev.1", false),
            ("unicode", "rev_ф", false),
        ];
        for (name, input, want_ok) in cases {
            let res = validate_review_id(input);
            assert_eq!(res.is_ok(), want_ok, "case {name}: {res:?}");
        }
    }
}
