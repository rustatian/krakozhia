//! Strict inline JSON schemas generated via `schemars` for reviewer CLIs.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use krakozhia_protocol::audit::{
    AuditPlan, DeduplicatorOutput, SynthesizerOutput, VerifierBatchOutput,
};
use krakozhia_protocol::finding::RawFindingInput;
use schemars::{JsonSchema, schema_for};
use serde::Deserialize;
use serde_json::{Map, Value};

/// Structured output emitted by general and specialist reviewer steps.
#[derive(Deserialize, JsonSchema)]
pub struct RawReviewOutput {
    #[serde(default)]
    #[expect(dead_code, reason = "included in generated reviewer JSON schema")]
    pub summary_md: String,
    #[serde(default)]
    pub findings: Vec<RawFindingInput>,
}

static REVIEW_SCHEMA_JSON: LazyLock<String> =
    LazyLock::new(|| build_strict_schema_json(schema_for!(RawReviewOutput).to_value()));
static PLANNER_SCHEMA_JSON: LazyLock<String> =
    LazyLock::new(|| build_strict_schema_json(schema_for!(AuditPlan).to_value()));
static DEDUPLICATOR_SCHEMA_JSON: LazyLock<String> =
    LazyLock::new(|| build_strict_schema_json(schema_for!(DeduplicatorOutput).to_value()));
static VERIFIER_SCHEMA_JSON: LazyLock<String> =
    LazyLock::new(|| build_strict_schema_json(schema_for!(VerifierBatchOutput).to_value()));
static SYNTHESIZER_SCHEMA_JSON: LazyLock<String> =
    LazyLock::new(|| build_strict_schema_json(schema_for!(SynthesizerOutput).to_value()));

/// Returns the strict inline JSON Schema string for Pass 1 and specialist outputs.
pub fn review_audit_output_schema_json() -> &'static str {
    REVIEW_SCHEMA_JSON.as_str()
}

/// Returns the strict inline JSON Schema string for Stage 1 Planner output.
pub fn planner_output_schema_json() -> &'static str {
    PLANNER_SCHEMA_JSON.as_str()
}

/// Returns the strict inline JSON Schema string for Stage 2 Deduplicator output.
pub fn deduplicator_output_schema_json() -> &'static str {
    DEDUPLICATOR_SCHEMA_JSON.as_str()
}

/// Returns the strict inline JSON Schema string for Stage 3 Verifier batch output.
pub fn verifier_batch_output_schema_json() -> &'static str {
    VERIFIER_SCHEMA_JSON.as_str()
}

/// Returns the strict inline JSON Schema string for Stage 2 Synthesizer output.
pub fn synthesizer_output_schema_json() -> &'static str {
    SYNTHESIZER_SCHEMA_JSON.as_str()
}

fn build_strict_schema_json(mut root: Value) -> String {
    let defs = root
        .as_object_mut()
        .and_then(|map| map.remove("$defs").or_else(|| map.remove("definitions")))
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut visiting = BTreeSet::new();
    let normalized = normalize_node(root, &defs, &mut visiting);
    serde_json::to_string_pretty(&normalized).unwrap_or_else(|_| "{}".to_string())
}

fn collapse_const_one_of(map: &Map<String, Value>) -> Option<Value> {
    let items = map.get("oneOf")?.as_array()?;
    if items.is_empty() {
        return None;
    }
    let mut variants = Vec::with_capacity(items.len());
    for item in items {
        let const_val = item.as_object()?.get("const")?.as_str()?;
        variants.push(Value::String(const_val.to_string()));
    }
    let mut out = Map::new();
    out.insert("type".to_string(), Value::String("string".to_string()));
    out.insert("enum".to_string(), Value::Array(variants));
    Some(Value::Object(out))
}

fn normalize_node(
    mut value: Value,
    defs: &Map<String, Value>,
    visiting: &mut BTreeSet<String>,
) -> Value {
    let Some(map) = value.as_object_mut() else {
        return value;
    };

    if let Some(name) = map.get("$ref").and_then(Value::as_str).and_then(|r| {
        r.strip_prefix("#/$defs/")
            .or_else(|| r.strip_prefix("#/definitions/"))
    }) && let Some(target) = defs.get(name)
        && visiting.insert(name.to_string())
    {
        let resolved = normalize_node(target.clone(), defs, visiting);
        visiting.remove(name);
        return resolved;
    }

    if let Some(collapsed) = collapse_const_one_of(map) {
        return collapsed;
    }

    for forbidden in [
        "$schema",
        "$defs",
        "definitions",
        "title",
        "description",
        "format",
        "minimum",
        "maximum",
        "default",
    ] {
        map.remove(forbidden);
    }

    if let Some(items) = map.remove("items") {
        map.insert("items".to_string(), normalize_node(items, defs, visiting));
    }

    if let Some(Value::Object(props_map)) = map.remove("properties") {
        let mut clean_props = Map::new();
        let mut required = Vec::with_capacity(props_map.len());
        for (key, prop_schema) in props_map {
            required.push(Value::String(key.clone()));
            clean_props.insert(key, normalize_node(prop_schema, defs, visiting));
        }
        required.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        map.insert("properties".to_string(), Value::Object(clean_props));
        map.insert("required".to_string(), Value::Array(required));
        map.insert("additionalProperties".to_string(), Value::Bool(false));
    }

    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_strict_inline_object(node: &Value) {
        let Some(map) = node.as_object() else {
            return;
        };
        for forbidden in [
            "$ref",
            "$defs",
            "definitions",
            "$schema",
            "title",
            "description",
            "format",
            "minimum",
            "maximum",
            "oneOf",
            "anyOf",
            "allOf",
        ] {
            assert!(
                !map.contains_key(forbidden),
                "unexpected key {forbidden} in {node}"
            );
        }
        if map.get("type").and_then(Value::as_str) == Some("object") {
            assert_eq!(map.get("additionalProperties"), Some(&Value::Bool(false)));
            let props = map.get("properties").and_then(Value::as_object).unwrap();
            let req = map.get("required").and_then(Value::as_array).unwrap();
            assert_eq!(req.len(), props.len(), "all properties must be required");
            for prop in props.values() {
                assert_strict_inline_object(prop);
            }
        }
        if let Some(items) = map.get("items") {
            assert_strict_inline_object(items);
        }
    }

    fn enum_values(node: &Value) -> Vec<&str> {
        node["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect()
    }

    #[test]
    fn generated_schemas_are_strict_and_fully_inlined() {
        for raw in [
            review_audit_output_schema_json(),
            planner_output_schema_json(),
            deduplicator_output_schema_json(),
            verifier_batch_output_schema_json(),
            synthesizer_output_schema_json(),
        ] {
            let parsed: Value = serde_json::from_str(raw).unwrap();
            assert_strict_inline_object(&parsed);
        }
        let verifier: Value = serde_json::from_str(verifier_batch_output_schema_json()).unwrap();
        let verdict_props = &verifier["properties"]["verdicts"]["items"]["properties"];
        assert_eq!(
            enum_values(&verdict_props["verdict"]),
            vec!["verified", "dismissed"]
        );
        assert_eq!(enum_values(&verdict_props["calibrated_severity"]).len(), 4);
        assert_eq!(
            enum_values(&verdict_props["calibrated_likelihood"]).len(),
            3
        );
        let review: Value = serde_json::from_str(review_audit_output_schema_json()).unwrap();
        let finding_props = &review["properties"]["findings"]["items"]["properties"];
        assert_eq!(enum_values(&finding_props["severity"]).len(), 4);
        assert_eq!(enum_values(&finding_props["likelihood"]).len(), 3);
        assert_eq!(enum_values(&finding_props["category"]).len(), 11);
        assert_eq!(enum_values(&finding_props["side"]).len(), 3);

        let planner: Value = serde_json::from_str(planner_output_schema_json()).unwrap();
        assert_eq!(
            enum_values(&planner["properties"]["selected"]["items"]["properties"]["lens"]),
            vec![
                "correctness-security",
                "standards-simplification",
                "tests-verification",
                "performance-systems",
                "infra-ops",
            ]
        );
    }
}
