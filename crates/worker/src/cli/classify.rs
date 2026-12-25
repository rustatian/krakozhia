//! CLI failure classification based strictly on error text and stderr (never `final_text`).

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

static RETRY_AFTER_SECONDS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:retry[- ]after[:=\s]+|try again in\s+)(\d+)\s*(?:s|sec|seconds)?")
        .expect("static retry-after regex must compile")
});

/// Failure classification hints driving Temporal retry and fresh-session fallback policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CliFailureHints {
    /// Credentials expired or missing (`AuthExpired`, non-retryable).
    pub auth_expired: bool,
    /// Deterministic CLI flag, schema, model, or policy error (`InvalidInput`, non-retryable).
    pub invalid_input: bool,
    /// Retry-after delay when rate-limited (clamped to `5s..=300s`).
    pub rate_limit_delay: Option<Duration>,
}

impl CliFailureHints {
    /// Returns true when a failed resume attempt may safely retry with a fresh session.
    pub const fn can_fallback_to_fresh_session(self) -> bool {
        !self.auth_expired && !self.invalid_input && self.rate_limit_delay.is_none()
    }
}

/// Classifies failure text from exit status, stream error events, and stderr ONLY.
///
/// Reviewer `final_text` is intentionally excluded so reviewed diffs or findings mentioning
/// `"401 unauthorized"` or `"rate limit"` never trigger false classification.
pub fn classify_cli_failure_hints(err_text: &str, stderr: &str) -> CliFailureHints {
    let combined = format!("{err_text} {stderr}").to_ascii_lowercase();
    const AUTH_MARKERS: &[&str] = &[
        "401 unauthorized",
        "authentication failed",
        "reauthenticationrequired",
        "token expired",
        "please run codex login",
        "not logged in",
        "login required",
        "invalid api key",
    ];
    if AUTH_MARKERS.iter().any(|m| combined.contains(m)) {
        return CliFailureHints {
            auth_expired: true,
            ..Default::default()
        };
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
        return CliFailureHints {
            invalid_input: true,
            ..Default::default()
        };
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
        return CliFailureHints {
            rate_limit_delay: Some(delay),
            ..Default::default()
        };
    }

    CliFailureHints::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_auth_invalid_and_rate_limit_without_touching_final_text() {
        assert!(classify_cli_failure_hints("HTTP 401 unauthorized", "").auth_expired);
        assert!(classify_cli_failure_hints("", "unknown flag --bad").invalid_input);
        assert_eq!(
            classify_cli_failure_hints("429 too many requests; retry-after: 12s", "")
                .rate_limit_delay,
            Some(Duration::from_secs(12))
        );
        // Transient error may fall back to a fresh session even if final_text mentions 401.
        let benign = classify_cli_failure_hints("exit status 1", "session not found");
        assert!(benign.can_fallback_to_fresh_session());
    }
}
