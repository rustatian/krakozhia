//! Shared domain DTOs, wire enums, validation, and text utilities.

macro_rules! impl_str_enum {
    (
        $name:ident,
        $label:literal,
        { $($variant:ident => $str:literal),+ $(,)? }
    ) => {
        impl $name {
            /// Returns the canonical lowercase snake_case wire label for this value.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $str,)+
                }
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = crate::error::ApiError;

            fn from_str(raw: &str) -> Result<Self, Self::Err> {
                match raw.trim().to_ascii_lowercase().as_str() {
                    $($str => Ok(Self::$variant),)+
                    other => Err(crate::error::ApiError::invalid_argument(format!(
                        "unknown {} \"{other}\"",
                        $label
                    ))),
                }
            }
        }
    };
}

pub mod audit;
pub mod error;
pub mod finding;
pub mod kb;
pub mod lang;
pub mod lsp;
pub mod review;
pub mod skill;
pub mod temporal;
#[cfg(feature = "temporal-client")]
pub mod temporal_client;

pub(crate) fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

/// Returns the longest valid UTF-8 prefix of `raw` with byte length at most `max_bytes`.
pub fn truncate_utf8(raw: &str, max_bytes: usize) -> &str {
    &raw[..raw.floor_char_boundary(max_bytes)]
}

/// Normalizes untrusted inline text into a single line with safe quotes and an optional byte limit.
pub fn sanitize_inline(raw: &str, max_bytes: Option<usize>) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            pending_space = !collapsed.is_empty();
            continue;
        }
        if pending_space {
            collapsed.push(' ');
            pending_space = false;
        }
        collapsed.push(match ch {
            '`' | '"' => '\'',
            other => other,
        });
    }

    let Some(limit) = max_bytes else {
        return collapsed;
    };
    if collapsed.len() <= limit {
        return collapsed;
    }
    if limit <= 3 {
        collapsed.truncate(collapsed.floor_char_boundary(limit));
        return collapsed;
    }
    collapsed.truncate(collapsed.floor_char_boundary(limit - 3));
    collapsed.push_str("...");
    collapsed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_utf8_and_sanitize_inline_respect_char_boundaries() {
        assert_eq!(truncate_utf8("héllo", 2), "h");
        assert_eq!(truncate_utf8("héllo", 3), "hé");
        assert_eq!(
            sanitize_inline("  line1\n`code` \"q\"\x07\tline2  ", None),
            "line1 'code' 'q' line2"
        );
        assert_eq!(sanitize_inline("abcdef", Some(5)), "ab...");
        assert_eq!(sanitize_inline("abcdef", Some(3)), "abc");
    }
}
