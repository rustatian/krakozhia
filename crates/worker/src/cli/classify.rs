//! CLI failure classification from error text and stderr only.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

static RETRY_AFTER_SECONDS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:retry[- ]after[:=\s]+|try again in\s+)(\d+)\s*(?:s|sec|seconds)?")
        .expect("static retry-after regex must compile")
});

/// Mutually exclusive failure category that drives Temporal retry behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliFailureKind {
    /// Credentials expired or are missing (`AuthExpired`, non-retryable).
    AuthExpired,
    /// Deterministic CLI flag, schema, model, or policy error (`InvalidInput`, non-retryable).
    InvalidInput,
    /// Rate-limited response with clamped retry delay (`5s..=300s`).
    RateLimited(Duration),
    /// Retryable transient error.
    Transient,
}

/// Classifies failure text from exit status, stream error events, and stderr only.
///
/// Reviewer `final_text` is excluded so reviewed diffs or findings mentioning
/// `"401 unauthorized"` or `"rate limit"` do not trigger false classification.
pub(crate) fn classify_cli_failure(err_text: &str, stderr: &str) -> CliFailureKind {
    let combined = format!("{err_text} {stderr}").to_ascii_lowercase();
    const AUTH_MARKERS: &[&str] = &[
        "401 unauthorized",
        "authentication failed",
        "reauthenticationrequired",
        "token expired",
        "not logged in",
        "login required",
        "invalid api key",
    ];
    if AUTH_MARKERS.iter().any(|m| combined.contains(m)) {
        return CliFailureKind::AuthExpired;
    }

    const DETERMINISTIC_MARKERS: &[&str] = &[
        "unknown flag",
        "unexpected argument",
        "unrecognized option",
        "invalid json schema",
        "invalid_json_schema",
        "model_not_found",
        "model not found",
        "content policy",
        "safety filter",
    ];
    if DETERMINISTIC_MARKERS.iter().any(|m| combined.contains(m)) {
        return CliFailureKind::InvalidInput;
    }

    const RATE_LIMIT_MARKERS: &[&str] = &[
        "429 too many requests",
        "status 429",
        "http 429",
        "rate limit",
        "rate_limit",
        "too many requests",
        "resource_exhausted",
        "quota exceeded",
    ];
    if RATE_LIMIT_MARKERS.iter().any(|m| combined.contains(m)) {
        let mut delay = Duration::from_secs(60);
        if let Some(caps) = RETRY_AFTER_SECONDS_RE.captures(&combined)
            && let Some(raw_secs) = caps.get(1)
            && let Ok(secs) = raw_secs.as_str().parse::<u64>()
            && secs > 0
        {
            delay = Duration::from_secs(secs.clamp(5, 300));
        }
        return CliFailureKind::RateLimited(delay);
    }

    CliFailureKind::Transient
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_auth_invalid_and_rate_limit_without_touching_final_text() {
        assert_eq!(
            classify_cli_failure("HTTP 401 unauthorized", ""),
            CliFailureKind::AuthExpired
        );
        assert_eq!(
            classify_cli_failure("", "unknown flag --bad"),
            CliFailureKind::InvalidInput
        );
        assert_eq!(
            classify_cli_failure("429 too many requests; retry-after: 12s", ""),
            CliFailureKind::RateLimited(Duration::from_secs(12))
        );
        assert_eq!(
            classify_cli_failure("exit status 1", "transient failure"),
            CliFailureKind::Transient
        );
    }
}
