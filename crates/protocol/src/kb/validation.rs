//! Knowledge base validation and benchmark metric delta computation.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::types::KbMetricDelta;
use crate::error::ApiError;

const KB_MAX_TAGS: usize = 32;
const KB_MAX_TAG_BYTES: usize = 64;
pub const KB_MAX_SLUG_BYTES: usize = 64;

/// Validates and normalizes a knowledge base project slug.
pub fn validate_kb_project_slug(raw: &str) -> Result<String, ApiError> {
    let slug = raw.trim().to_ascii_lowercase();
    if slug.is_empty() || slug.len() > KB_MAX_SLUG_BYTES {
        return Err(ApiError::invalid_argument(format!(
            "project slug must be 1 to {KB_MAX_SLUG_BYTES} bytes"
        )));
    }
    let bytes = slug.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(ApiError::invalid_argument(
            "project slug must start with an ASCII letter or digit",
        ));
    }
    if slug.contains("..") {
        return Err(ApiError::invalid_argument(
            "project slug must not contain consecutive dots",
        ));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ApiError::invalid_argument(
            "project slug may contain only ASCII letters, digits, '.', '_', and '-'",
        ));
    }
    Ok(slug)
}

/// Sanitizes an arbitrary project name into a valid knowledge base project slug.
pub fn sanitize_kb_project_slug(raw: &str) -> Option<String> {
    if let Ok(valid) = validate_kb_project_slug(raw) {
        return Some(valid);
    }
    let mut cleaned = String::new();
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        let mapped = match lower {
            'a'..='z' | '0'..='9' => lower,
            '_' | '-' if !cleaned.is_empty() => lower,
            '.' if !cleaned.is_empty() && !cleaned.ends_with('.') => '.',
            '_' | '-' | '.' => continue,
            _ if !cleaned.is_empty() && !cleaned.ends_with('-') => '-',
            _ => continue,
        };
        cleaned.push(mapped);
        if cleaned.len() >= KB_MAX_SLUG_BYTES {
            break;
        }
    }
    let trimmed = cleaned.trim_end_matches(['.', '-']);
    validate_kb_project_slug(trimmed).ok()
}

/// Derives the canonical project slug from an `owner/repo` string.
pub fn repo_slug_from_full_name(raw_repo_full_name: &str) -> Option<String> {
    let normalized = crate::review::normalize_repo_full_name(raw_repo_full_name);
    let (_, repo) = normalized.split_once('/')?;
    sanitize_kb_project_slug(repo)
}

/// Normalizes, validates, deduplicates, and sorts knowledge base tags.
pub fn normalize_kb_tags(tags: &[String]) -> Result<Vec<String>, ApiError> {
    let mut unique = BTreeSet::new();
    for tag in tags {
        let normalized = tag.trim().to_lowercase();
        if normalized.is_empty() {
            continue;
        }
        if normalized.chars().any(char::is_control) {
            return Err(ApiError::invalid_argument(
                "tags must not contain control characters",
            ));
        }
        if normalized.contains(',') {
            return Err(ApiError::invalid_argument("tag cannot contain ','"));
        }
        if normalized.len() > KB_MAX_TAG_BYTES {
            return Err(ApiError::invalid_argument(format!(
                "tag must not exceed {KB_MAX_TAG_BYTES} bytes"
            )));
        }
        unique.insert(normalized);
    }
    if unique.len() > KB_MAX_TAGS {
        return Err(ApiError::invalid_argument(format!(
            "at most {KB_MAX_TAGS} unique tags are allowed"
        )));
    }
    Ok(unique.into_iter().collect())
}

/// Validates that `value` is a JSON object and optionally checks that it is not empty.
pub fn validate_json_object(
    value: &Value,
    field: &str,
    require_non_empty: bool,
) -> Result<(), ApiError> {
    let Some(map) = value.as_object() else {
        return Err(ApiError::invalid_argument(format!(
            "{field} must be a JSON object"
        )));
    };
    if require_non_empty && map.is_empty() {
        return Err(ApiError::invalid_argument(format!(
            "{field} must not be empty"
        )));
    }
    Ok(())
}

/// Validates an optional positive query limit and clamps it to `max_limit`.
pub fn clamp_limit(raw: Option<i64>, default_limit: i64, max_limit: i64) -> Result<i64, ApiError> {
    let Some(limit) = raw else {
        return Ok(default_limit);
    };
    if limit <= 0 {
        return Err(ApiError::invalid_argument(
            "limit must be greater than zero",
        ));
    }
    Ok(limit.min(max_limit))
}

fn flatten_numeric_metrics(value: &Value, prefix: &str, out: &mut BTreeMap<String, f64>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let next_key = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_numeric_metrics(child, &next_key, out);
            }
        }
        Value::Number(num) => {
            if !prefix.is_empty()
                && let Some(val) = num.as_f64()
                && val.is_finite()
            {
                out.insert(prefix.to_string(), val);
            }
        }
        Value::Null | Value::Bool(_) | Value::String(_) | Value::Array(_) => {}
    }
}

/// Computes sorted numeric metric deltas for finite leaf numbers shared by two JSON values.
pub fn compute_metric_deltas(baseline: &Value, current: &Value) -> Vec<KbMetricDelta> {
    let mut base_map = BTreeMap::new();
    let mut curr_map = BTreeMap::new();
    flatten_numeric_metrics(baseline, "", &mut base_map);
    flatten_numeric_metrics(current, "", &mut curr_map);

    let mut deltas = Vec::new();
    for (metric, baseline_val) in base_map {
        let Some(&current_val) = curr_map.get(&metric) else {
            continue;
        };
        let delta = current_val - baseline_val;
        if !delta.is_finite() {
            continue;
        }
        let delta_pct = if baseline_val == 0.0 {
            None
        } else {
            let pct = (delta / baseline_val) * 100.0;
            pct.is_finite().then_some(pct)
        };
        deltas.push(KbMetricDelta {
            metric,
            baseline: baseline_val,
            current: current_val,
            delta,
            delta_pct,
        });
    }
    deltas
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn kb_validation_and_metric_deltas_cover_edge_cases() {
        assert_eq!(
            validate_kb_project_slug(" My_Proj.1 "),
            Ok("my_proj.1".to_string())
        );
        assert!(validate_kb_project_slug("a..b").is_err());
        assert!(validate_kb_project_slug("-bad").is_err());
        assert_eq!(
            normalize_kb_tags(&[
                "Rust".to_string(),
                " ".to_string(),
                "rust".to_string(),
                "s3".to_string()
            ]),
            Ok(vec!["rust".to_string(), "s3".to_string()])
        );
        assert!(normalize_kb_tags(&["a,b".to_string()]).is_err());
        assert!(validate_json_object(&json!({}), "metrics", true).is_err());
        assert_eq!(clamp_limit(Some(999), 10, 50), Ok(50));
        assert!(clamp_limit(Some(0), 10, 50).is_err());

        let deltas = compute_metric_deltas(
            &json!({"latency": {"p50": 100.0}, "zero": 0.0, "label": "old"}),
            &json!({"latency": {"p50": 125.0}, "zero": 5.0, "label": "new"}),
        );
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas[0].metric, "latency.p50");
        assert_eq!(deltas[0].delta, 25.0);
        assert_eq!(deltas[0].delta_pct, Some(25.0));
        assert_eq!(deltas[1].metric, "zero");
        assert_eq!(deltas[1].delta_pct, None);
    }

    #[test]
    fn sanitize_kb_project_slug_normalizes_unusual_names() {
        let cases = [
            ("krakozhia", Some("krakozhia")),
            ("redlamp.me", Some("redlamp.me")),
            ("reflection_read", Some("reflection_read")),
            ("My Repo / Name", Some("my-repo-name")),
            ("a..b", Some("a.b")),
            ("---", None),
            ("", None),
            (".github", Some("github")),
            ("a-.", Some("a-.")),
            ("a..b-.", Some("a.b")),
        ];
        for (input, expected) in cases {
            assert_eq!(
                sanitize_kb_project_slug(input).as_deref(),
                expected,
                "input={input}"
            );
        }
    }

    #[test]
    fn repo_slug_from_full_name_derives_canonical_repo_slug() {
        let cases = [
            ("rapira-rs/benchmarks", Some("benchmarks")),
            ("rustatian/redlamp.me", Some("redlamp.me")),
            ("rustatian/reflection_read", Some("reflection_read")),
            ("rapira-rs/rapira-rs.github.io", Some("rapira-rs.github.io")),
            ("roadrunner-server/aws-lambda", Some("aws-lambda")),
            ("Rustatian/Redlamp.Me.git", Some("redlamp.me")),
            ("owner/.github", Some("github")),
            ("owner/a..b", Some("a.b")),
            ("", None),
            ("not-a-repo", None),
            ("owner/---", None),
        ];
        for (input, expected) in cases {
            assert_eq!(
                repo_slug_from_full_name(input).as_deref(),
                expected,
                "input={input}"
            );
        }
    }
}
