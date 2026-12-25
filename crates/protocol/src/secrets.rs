//! Secret pattern detection and error text redaction.

use std::sync::LazyLock;

use regex::Regex;

const REDACTED_ERROR_TEXT: &str = "[error redacted: matched secret rule]";

struct SecretRule {
    name: &'static str,
    pattern: Regex,
}

static SECRET_RULES: LazyLock<Vec<SecretRule>> = LazyLock::new(|| {
    // Use (?-u) and [ \t\n\f\r] to match ASCII word boundaries and whitespace on UTF-8 text.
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
    fn scan_secrets_detects_rules_and_redacts_errors() {
        let gh_token = format!("{}_{}", "ghp", "A1b2C3d4E5f6G7h8I9j0K1");
        let aws_key = format!("{}{}", "AKIA", "0123456789ABCDEF");
        let slack_tok = format!("{}-{}", "xoxb", "1234567890-abcdef");
        let bearer = format!("Bearer {}", "a".repeat(28));
        let google_key = format!("{}{}", "AIza", "B".repeat(35));
        let sk_key = format!("{}-{}", "sk", "C".repeat(24));
        let priv_key = format!("line1\n{} OPENSSH PRIVATE KEY{}\n", "-----BEGIN", "-----");

        let cases = [
            ("clean", "# Spec\nAuthorization: Bearer <token>\n", None),
            (
                "private_key",
                priv_key.as_str(),
                Some(SecretMatch {
                    rule: "private-key",
                    line: 2,
                }),
            ),
            (
                "aws",
                aws_key.as_str(),
                Some(SecretMatch {
                    rule: "aws-access-key",
                    line: 1,
                }),
            ),
            (
                "github",
                gh_token.as_str(),
                Some(SecretMatch {
                    rule: "github-token",
                    line: 1,
                }),
            ),
            (
                "api_key",
                sk_key.as_str(),
                Some(SecretMatch {
                    rule: "api-key",
                    line: 1,
                }),
            ),
            (
                "slack",
                slack_tok.as_str(),
                Some(SecretMatch {
                    rule: "slack-token",
                    line: 1,
                }),
            ),
            (
                "bearer",
                bearer.as_str(),
                Some(SecretMatch {
                    rule: "bearer-token",
                    line: 1,
                }),
            ),
            (
                "google",
                google_key.as_str(),
                Some(SecretMatch {
                    rule: "google-api-key",
                    line: 1,
                }),
            ),
        ];
        for (name, input, want) in cases {
            assert_eq!(scan_secrets(input), want, "case {name}");
        }
        assert_eq!(redact_error(&gh_token, 100), REDACTED_ERROR_TEXT);
        assert_eq!(redact_error("safe error", 4), "safe");
        assert_eq!(redact_error("safe error", 0), "");
    }
}
