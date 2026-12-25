//! Secret pattern detection and error text redaction.

use std::sync::LazyLock;

use regex::Regex;

const REDACTED_ERROR_TEXT: &str = "[error redacted: matched secret rule]";

struct SecretRule {
    name: &'static str,
    pattern: Regex,
}

static SECRET_RULES: LazyLock<Vec<SecretRule>> = LazyLock::new(|| {
    // Use (?-u) and [ \t\n\f\r] to match Go RE2 ASCII \b and \s semantics on UTF-8 text.
    let defs: &[(&'static str, &str)] = &[
        ("private-key", r"-{5}BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-{5}"),
        ("aws-access-key", r"(?-u)\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
        (
            "github-token",
            r"(?-u)\b(?:gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{20,})\b",
        ),
        (
            "api-key",
            r"(?-u)\b(?:sk-ant-[A-Za-z0-9_-]{16,}|sk-proj-[A-Za-z0-9_-]{16,}|sk-[A-Za-z0-9_-]{20,})\b",
        ),
        ("slack-token", r"(?-u)\bxox[baprs]-[A-Za-z0-9-]{10,}\b"),
        (
            "bearer-token",
            r"(?i-u)\bBearer[ \t\n\f\r]+[A-Za-z0-9._~+/-]{24,}=*",
        ),
        ("google-api-key", r"(?-u)\bAIza[0-9A-Za-z_-]{35}\b"),
    ];
    defs.iter()
        .map(|(name, expr)| SecretRule {
            name,
            pattern: Regex::new(expr).expect("static secret rule regex must compile"),
        })
        .collect()
});

/// Location and rule name of a detected secret pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretMatch {
    /// Name of the matched secret rule.
    pub rule: &'static str,
    /// 1-based line number containing the match.
    pub line: usize,
}

/// Scans text line by line and returns the first matched secret rule, if any.
pub fn scan_secrets(text: &str) -> Option<SecretMatch> {
    for (idx, line) in text.split('\n').enumerate() {
        for rule in SECRET_RULES.iter() {
            if rule.pattern.is_match(line) {
                return Some(SecretMatch {
                    rule: rule.name,
                    line: idx + 1,
                });
            }
        }
    }
    None
}

/// Replaces text matching any secret rule with a redaction notice and truncates to `max_chars`.
pub fn redact_error(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let clean = if scan_secrets(text).is_some() {
        REDACTED_ERROR_TEXT
    } else {
        text
    };
    clean.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_secrets_detects_all_rules_and_ignores_clean_text() {
        let cases = [
            (
                "clean_markdown",
                "# Spec\nSHA256: e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\nAuthorization: Bearer <token>\n",
                None,
            ),
            (
                "private_key",
                concat!("line 1\n-----BEGIN", " OPENSSH PRIVATE KEY-----\nbody\n"),
                Some(SecretMatch {
                    rule: "private-key",
                    line: 2,
                }),
            ),
            (
                "aws_access_key",
                concat!("region=eu-central-1\nkey=AKIA", "IOSFODNN7EXAMPLE\n"),
                Some(SecretMatch {
                    rule: "aws-access-key",
                    line: 2,
                }),
            ),
            (
                "github_token",
                concat!("token: ghp_", "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\n"),
                Some(SecretMatch {
                    rule: "github-token",
                    line: 1,
                }),
            ),
            (
                "github_pat",
                concat!(
                    "pat=github_pat_",
                    "11ABCDEFG0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\n"
                ),
                Some(SecretMatch {
                    rule: "github-token",
                    line: 1,
                }),
            ),
            (
                "api_key_anthropic",
                concat!("a=sk-ant-", "api03-abcdefghijklmnopqrstuvwxyz123456\n"),
                Some(SecretMatch {
                    rule: "api-key",
                    line: 1,
                }),
            ),
            (
                "api_key_generic",
                concat!("k=sk-live_", "1234567890-abcdefghij\n"),
                Some(SecretMatch {
                    rule: "api-key",
                    line: 1,
                }),
            ),
            (
                "slack_token",
                concat!(
                    "slack=xox",
                    "b-123456789012-123456789012-abcdefghijklmnopqrstuvwx\n"
                ),
                Some(SecretMatch {
                    rule: "slack-token",
                    line: 1,
                }),
            ),
            (
                "bearer_token",
                concat!(
                    "Authorization: Bearer ",
                    "abcdefghijklmnopqrstuvwxyz0123==\n"
                ),
                Some(SecretMatch {
                    rule: "bearer-token",
                    line: 1,
                }),
            ),
            (
                "google_api_key",
                concat!(
                    "key=AIza",
                    "0123456789",
                    "abcdefghij",
                    "ABCDEFGHIJ",
                    "kl_-0\n"
                ),
                Some(SecretMatch {
                    rule: "google-api-key",
                    line: 1,
                }),
            ),
        ];

        for (name, input, expected) in cases {
            assert_eq!(scan_secrets(input), expected, "case {name}");
        }
    }

    #[test]
    fn scan_secrets_uses_ascii_boundaries_and_whitespace() {
        let cases = [
            (
                "cyrillic_adjacent_aws_key",
                concat!("токенAKIA", "IOSFODNN7EXAMPLE"),
                Some(SecretMatch {
                    rule: "aws-access-key",
                    line: 1,
                }),
            ),
            (
                "cyrillic_adjacent_github_token",
                concat!("ключghp_", "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890"),
                Some(SecretMatch {
                    rule: "github-token",
                    line: 1,
                }),
            ),
            (
                "cyrillic_adjacent_api_key",
                concat!("ключsk-live_", "1234567890-abcdefghij"),
                Some(SecretMatch {
                    rule: "api-key",
                    line: 1,
                }),
            ),
            (
                "cyrillic_adjacent_slack_token",
                concat!(
                    "токенxox",
                    "b-123456789012-123456789012-abcdefghijklmnopqrstuvwx"
                ),
                Some(SecretMatch {
                    rule: "slack-token",
                    line: 1,
                }),
            ),
            (
                "cyrillic_adjacent_bearer_token",
                concat!("заголовокBearer ", "abcdefghijklmnopqrstuvwxyz0123=="),
                Some(SecretMatch {
                    rule: "bearer-token",
                    line: 1,
                }),
            ),
            (
                "cyrillic_adjacent_google_api_key",
                concat!(
                    "ключAIza",
                    "0123456789",
                    "abcdefghij",
                    "ABCDEFGHIJ",
                    "kl_-0"
                ),
                Some(SecretMatch {
                    rule: "google-api-key",
                    line: 1,
                }),
            ),
            (
                "bearer_with_ascii_tab",
                "Authorization: Bearer\tabcdefghijklmnopqrstuvwxyz0123==",
                Some(SecretMatch {
                    rule: "bearer-token",
                    line: 1,
                }),
            ),
            (
                "bearer_with_nbsp_ignored",
                "Authorization: Bearer\u{00A0}abcdefghijklmnopqrstuvwxyz0123==",
                None,
            ),
            (
                "bearer_with_vertical_tab_ignored",
                "Authorization: Bearer\u{000B}abcdefghijklmnopqrstuvwxyz0123==",
                None,
            ),
        ];

        for (name, input, expected) in cases {
            assert_eq!(scan_secrets(input), expected, "case {name}");
        }
    }

    #[test]
    fn redact_error_replaces_secrets_and_truncates_unicode_chars() {
        let leaked = concat!("failed with ghp_", "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890");
        assert_eq!(
            redact_error(leaked, 100),
            "[error redacted: matched secret rule]"
        );
        assert_eq!(redact_error(leaked, 15), "[error redacted");
        assert_eq!(redact_error("ошибка123", 6), "ошибка");
        assert_eq!(redact_error("clean error", 0), "");
    }
}
