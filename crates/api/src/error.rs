//! Error types, HTTP status mapping, and review ID validation.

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
    pub fn http_status(self) -> u16 {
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
    fn error_code_maps_to_expected_http_status() {
        let cases = [
            ("not_found", ErrorCode::NotFound, 404, "\"not_found\""),
            (
                "invalid_argument",
                ErrorCode::InvalidArgument,
                400,
                "\"invalid_argument\"",
            ),
            ("conflict", ErrorCode::Conflict, 409, "\"conflict\""),
            ("internal", ErrorCode::Internal, 500, "\"internal\""),
        ];

        for (name, code, want_status, want_json) in cases {
            assert_eq!(code.http_status(), want_status, "case {name}");
            let json = serde_json::to_string(&code).expect("serialize error code");
            assert_eq!(json, want_json, "case {name}");
            let roundtrip: ErrorCode = serde_json::from_str(&json).expect("deserialize error code");
            assert_eq!(roundtrip, code, "case {name}");
        }
    }

    #[test]
    fn error_envelope_roundtrips_expected_json_shape() {
        let envelope = ErrorEnvelope {
            error: ApiError::not_found("review skill \"demo\" not found"),
        };
        let value = serde_json::to_value(&envelope).expect("serialize envelope");
        assert_eq!(
            value,
            serde_json::json!({
                "error": {
                    "code": "not_found",
                    "message": "review skill \"demo\" not found"
                }
            })
        );
        let decoded: ErrorEnvelope = serde_json::from_value(value).expect("deserialize envelope");
        assert_eq!(decoded, envelope);
    }

    #[test]
    fn validate_review_id_handles_valid_and_invalid_inputs() {
        let max_len = "a".repeat(128);
        let too_long = "a".repeat(129);
        let cases = [
            ("typical_id", "rev_0123456789abcdef", true),
            ("alnum_dash_underscore", "A9_z-0", true),
            ("single_char", "a", true),
            ("max_len_128", max_len.as_str(), true),
            ("empty", "", false),
            ("too_long_129", too_long.as_str(), false),
            ("leading_dash", "-rev_1", false),
            ("contains_space", "rev 1", false),
            ("contains_slash", "rev/1", false),
            ("contains_dot", "rev.1", false),
            ("contains_unicode", "rev_ф", false),
        ];

        for (name, input, want_ok) in cases {
            let result = validate_review_id(input);
            assert_eq!(result.is_ok(), want_ok, "case {name}: {result:?}");
            if let Err(err) = result {
                assert_eq!(err.code, ErrorCode::InvalidArgument, "case {name}");
            }
        }
    }
}
