//! Structured API error types, HTTP status mapping, and review ID validation.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Machine-readable API error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Requested resource was not found.
    NotFound,
    /// Caller supplied invalid input.
    InvalidArgument,
    /// Request conflicts with current resource state.
    Conflict,
    /// Unexpected internal failure.
    Internal,
}

impl ErrorCode {
    /// Returns the HTTP status code for this error code.
    pub const fn http_status(self) -> u16 {
        match self {
            Self::NotFound => 404,
            Self::InvalidArgument => 400,
            Self::Conflict => 409,
            Self::Internal => 500,
        }
    }
}

/// Structured error payload returned by the HTTP API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("{message}")]
pub struct ApiError {
    /// Stable error classification.
    pub code: ErrorCode,
    /// Human-readable error message.
    pub message: String,
}

impl ApiError {
    /// Builds a `not_found` error.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::NotFound,
            message: message.into(),
        }
    }

    /// Builds an `invalid_argument` error.
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::InvalidArgument,
            message: message.into(),
        }
    }

    /// Builds a `conflict` error.
    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Conflict,
            message: message.into(),
        }
    }

    /// Builds an `internal` error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            code: ErrorCode::Internal,
            message: message.into(),
        }
    }
}

/// JSON wrapper object for API error responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorEnvelope {
    /// Inner error details.
    pub error: ApiError,
}

/// Validates a review identifier (`1..=128` ASCII `[A-Za-z0-9_-]`, first byte not `-`).
pub fn validate_review_id(id: &str) -> Result<(), ApiError> {
    if id.is_empty() || id.len() > 128 || id.starts_with('-') {
        return Err(ApiError::invalid_argument("invalid review id"));
    }
    if !id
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
    fn error_code_roundtrips_json_and_http_status() {
        let cases = [
            (ErrorCode::NotFound, 404, "\"not_found\""),
            (ErrorCode::InvalidArgument, 400, "\"invalid_argument\""),
            (ErrorCode::Conflict, 409, "\"conflict\""),
            (ErrorCode::Internal, 500, "\"internal\""),
        ];
        for (code, want_status, want_json) in cases {
            assert_eq!(code.http_status(), want_status);
            let json = serde_json::to_string(&code).expect("serialize error code");
            assert_eq!(json, want_json);
            let back: ErrorCode = serde_json::from_str(&json).expect("deserialize error code");
            assert_eq!(back, code);
        }
    }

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
