//! Strict inline JSON schemas generated via `schemars` for `agy` and `codex`.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use schemars::schema_for;
use serde_json::{Map, Value};

#[expect(
    dead_code,
    reason = "Wire schema structs exist solely for schemars schema_for! generation"
)]
mod wire_schemas {
    use krakozhia_protocol::finding::{
        ReviewFindingCategory, ReviewFindingLikelihood, ReviewFindingSeverity, ReviewFindingSide,
    };
    use schemars::JsonSchema;
    use serde::Serialize;

    #[derive(JsonSchema)]
    pub(super) struct ReferenceSchema {
        file_path: String,
        symbol: String,
        start_line: i32,
        end_line: i32,
        snippet: String,
    }

    #[derive(JsonSchema)]
    pub(super) struct FindingSchema {
        title: String,
        severity: ReviewFindingSeverity,
        likelihood: ReviewFindingLikelihood,
        category: ReviewFindingCategory,
        file_path: String,
        side: ReviewFindingSide,
        start_line: i32,
        end_line: i32,
        body_md: String,
        trigger_md: String,
        suggested_fix_md: String,
        references: Vec<ReferenceSchema>,
    }

    #[derive(JsonSchema)]
    pub(super) struct ReviewAuditOutputSchema {
        summary_md: String,
        findings: Vec<FindingSchema>,
    }

    #[derive(Serialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub(super) enum SpecialistLensEnum {
        CorrectnessSecurity,
        StandardsSimplification,
        TestsVerification,
        PerformanceSystems,
        InfraOps,
    }

    #[derive(JsonSchema)]
    pub(super) struct PlanSelectedSchema {
        lens: SpecialistLensEnum,
        node_key: String,
        focus_bullets: Vec<String>,
        target_bundles: Vec<String>,
        assigned_skills: Vec<String>,
    }

    #[derive(JsonSchema)]
    pub(super) struct PlanSkippedSchema {
        lens: SpecialistLensEnum,
        node_key: String,
        reason: String,
    }

    #[derive(JsonSchema)]
    pub(super) struct PlannerOutputSchema {
        summary: String,
        selected: Vec<PlanSelectedSchema>,
        skipped: Vec<PlanSkippedSchema>,
    }

    #[derive(JsonSchema)]
    pub(super) struct SynthesizerClusterSchema {
        canonical_finding_id: i64,
        duplicate_ids: Vec<i64>,
        found_by_nodes: Vec<String>,
    }

    #[derive(JsonSchema)]
    pub(super) struct SynthesizerDismissalSchema {
        finding_id: i64,
        reason: String,
    }

    #[derive(JsonSchema)]
    pub(super) struct SynthesizerOutputSchema {
        summary_md: String,
        clusters: Vec<SynthesizerClusterSchema>,
        dismissals: Vec<SynthesizerDismissalSchema>,
    }
}

static REVIEW_SCHEMA_JSON: LazyLock<String> = LazyLock::new(|| {
    build_strict_schema_json(schema_for!(wire_schemas::ReviewAuditOutputSchema).to_value())
});
static PLANNER_SCHEMA_JSON: LazyLock<String> = LazyLock::new(|| {
    build_strict_schema_json(schema_for!(wire_schemas::PlannerOutputSchema).to_value())
});
static SYNTHESIZER_SCHEMA_JSON: LazyLock<String> = LazyLock::new(|| {
    build_strict_schema_json(schema_for!(wire_schemas::SynthesizerOutputSchema).to_value())
});

/// Returns the strict inline JSON Schema string for Pass 1 and specialist outputs.
pub fn review_audit_output_schema_json() -> &'static str {
    REVIEW_SCHEMA_JSON.as_str()
}

/// Returns the strict inline JSON Schema string for Stage 1 Planner output.
pub fn planner_output_schema_json() -> &'static str {
    PLANNER_SCHEMA_JSON.as_str()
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

    if let Some(ref_str) = map
        .get("$ref")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        && let Some(name) = ref_str
            .strip_prefix("#/$defs/")
            .or_else(|| ref_str.strip_prefix("#/definitions/"))
        && let Some(target) = defs.get(name)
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

    if let Some(props_val) = map.remove("properties")
        && let Some(props_map) = props_val.as_object()
    {
        let mut clean_props = Map::new();
        let mut required = Vec::with_capacity(props_map.len());
        for (key, prop_schema) in props_map {
            required.push(Value::String(key.clone()));
            clean_props.insert(
                key.clone(),
                normalize_node(prop_schema.clone(), defs, visiting),
            );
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
            assert_eq!(
                req.len(),
                props.len(),
                "all properties must be required: {node}"
            );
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
            synthesizer_output_schema_json(),
        ] {
            let parsed: Value = serde_json::from_str(raw).unwrap();
            assert_strict_inline_object(&parsed);
        }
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
