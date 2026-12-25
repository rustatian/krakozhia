//! Parsing of Go-style non-negative CLI timeout durations.

use std::time::Duration;

use anyhow::{Context, Result, bail};

/// Parses a non-negative Go-style duration string (`0`, `5s`, `30m`, `1h30m`, `500ms`).
/// Returns `Ok(None)` when the duration is zero (wait indefinitely).
pub fn parse_duration(raw: &str) -> Result<Option<Duration>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--timeout cannot be empty");
    }
    if trimmed.starts_with('-') {
        bail!("--timeout must be non-negative");
    }
    if trimmed == "0" {
        return Ok(None);
    }

    let mut total_nanos: u128 = 0;
    let mut rest = trimmed;
    while !rest.is_empty() {
        let num_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if num_end == 0 {
            bail!("invalid --timeout duration {raw:?}");
        }
        let value: u128 = rest[..num_end]
            .parse()
            .with_context(|| format!("invalid --timeout duration {raw:?}"))?;
        rest = &rest[num_end..];
        let unit_end = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let unit = &rest[..unit_end];
        let factor: u128 = match unit {
            "ns" => 1,
            "us" | "\u{00b5}s" | "\u{03bc}s" => 1_000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60 * 1_000_000_000,
            "h" => 3600 * 1_000_000_000,
            _ => bail!("invalid --timeout duration {raw:?}"),
        };
        total_nanos = total_nanos
            .checked_add(
                value
                    .checked_mul(factor)
                    .ok_or_else(|| anyhow::anyhow!("--timeout duration overflow"))?,
            )
            .ok_or_else(|| anyhow::anyhow!("--timeout duration overflow"))?;
        rest = &rest[unit_end..];
    }

    if total_nanos == 0 {
        return Ok(None);
    }
    let secs = u64::try_from(total_nanos / 1_000_000_000)
        .map_err(|_| anyhow::anyhow!("--timeout duration overflow"))?;
    let nanos = (total_nanos % 1_000_000_000) as u32;
    Ok(Some(Duration::new(secs, nanos)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_handles_go_units_and_rejects_invalid_values() {
        let cases = [
            ("zero", "0", Some(None)),
            ("zero_seconds", "0s", Some(None)),
            ("seconds", "5s", Some(Some(Duration::from_secs(5)))),
            ("minutes", "30m", Some(Some(Duration::from_secs(1800)))),
            (
                "compound",
                "1h2m3s4ms",
                Some(Some(Duration::new(3723, 4_000_000))),
            ),
            ("negative", "-5s", None),
            ("missing_unit", "10", None),
            ("unknown_unit", "10d", None),
            ("empty", "", None),
        ];

        for (name, input, expected) in cases {
            let actual = parse_duration(input);
            match expected {
                Some(want) => assert_eq!(actual.unwrap(), want, "case {name}"),
                None => assert!(actual.is_err(), "case {name} expected err"),
            }
        }
    }
}
