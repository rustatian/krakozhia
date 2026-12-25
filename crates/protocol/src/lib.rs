//! Shared domain DTOs, wire enums, validation helpers, URL resolution, and secret scanning.

/// Implements `as_str`, `Display`, and `FromStr` for snake_case wire enums.
#[macro_export]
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
            type Err = $crate::error::ApiError;

            fn from_str(raw: &str) -> Result<Self, Self::Err> {
                match raw.trim().to_ascii_lowercase().as_str() {
                    $($str => Ok(Self::$variant),)+
                    other => Err($crate::error::ApiError::invalid_argument(format!(
                        "unknown {} \"{other}\"",
                        $label
                    ))),
                }
            }
        }
    };
}

pub mod audit;
pub mod diff;
pub mod error;
pub mod events;
pub mod finding;
pub mod kb;
pub mod lang;
pub mod review;
pub mod secrets;
pub mod skill;
pub mod temporal;
pub mod url;

pub(crate) fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

pub(crate) fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}
