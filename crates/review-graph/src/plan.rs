//! Plan validation and deterministic fallback planning for Review Graph execution.

use std::collections::{BTreeMap, BTreeSet};

use krakozhia_protocol::audit::{AuditPlan, AuditPlanSelected, AuditPlanSkipped};

use crate::bundles::clean_posix_path;
use crate::gate::{AuditGateResult, AuditSkillCandidate};
use crate::lenses::{
    LENS_CORRECTNESS_SECURITY, LENS_INFRA_OPS, LENS_PERFORMANCE_SYSTEMS,
    LENS_STANDARDS_SIMPLIFICATION, LENS_TESTS_VERIFICATION, MAX_ACTIVE_SPECIALIST_LENSES,
    SPECIALIST_LENS_CATALOG, lookup_specialist_lens,
};

/// Maximum planner focus bullets kept per specialist lens.
pub const MAX_FOCUS_BULLETS_PER_LENS: usize = 6;

/// Sanitizes a planner output against the fixed lens catalog, models, bundles, and skills.
pub fn validate_audit_plan(raw: &AuditPlan, gate: &AuditGateResult) -> Result<AuditPlan, String> {
    let valid_bundles: BTreeSet<&str> = gate.bundles.iter().map(|b| b.id.as_str()).collect();
    let skill_lenses: BTreeMap<&str, &[String]> = gate
        .candidate_skills
        .iter()
        .map(|sk| (sk.name.as_str(), sk.lenses.as_slice()))
        .collect();

    let mut skip_reasons: BTreeMap<&'static str, String> = BTreeMap::new();
    for entry in &raw.skipped {
        let key = non_empty_or(&entry.lens, &entry.node_key);
        if let Some(spec) = lookup_specialist_lens(key) {
            let reason = entry.reason.trim();
            if !reason.is_empty() {
                skip_reasons.insert(spec.lens, reason.to_string());
            }
        }
    }

    let mut selected_set: BTreeSet<&'static str> = BTreeSet::new();
    let mut selected = Vec::with_capacity(raw.selected.len().min(MAX_ACTIVE_SPECIALIST_LENSES));

    for item in &raw.selected {
        let key = non_empty_or(&item.lens, &item.node_key);
        let Some(spec) = lookup_specialist_lens(key) else {
            continue;
        };
        if selected_set.contains(spec.lens) {
            continue;
        }
        if gate.docs_only
            && (spec.lens == LENS_TESTS_VERIFICATION || spec.lens == LENS_PERFORMANCE_SYSTEMS)
        {
            skip_reasons.insert(spec.lens, "skipped on docs/config-only diff".to_string());
            continue;
        }
        if selected.len() >= MAX_ACTIVE_SPECIALIST_LENSES {
            skip_reasons.insert(
                spec.lens,
                "capped at 4 active specialist lenses".to_string(),
            );
            continue;
        }

        selected_set.insert(spec.lens);
        selected.push(AuditPlanSelected {
            lens: spec.lens.to_string(),
            node_key: spec.node_key.to_string(),
            model: spec.default_model.to_string(),
            reasoning_effort: spec.default_effort.to_string(),
            focus_bullets: clean_strings_limit(&item.focus_bullets, MAX_FOCUS_BULLETS_PER_LENS),
            target_bundles: filter_valid_bundles(&item.target_bundles, &valid_bundles),
            assigned_skills: filter_valid_lens_skills(
                &item.assigned_skills,
                spec.lens,
                &skill_lenses,
            ),
        });
    }

    if selected.is_empty() {
        return Err("audit plan selected zero valid specialist lenses".to_string());
    }

    let skipped = SPECIALIST_LENS_CATALOG
        .iter()
        .filter(|spec| !selected_set.contains(spec.lens))
        .map(|spec| AuditPlanSkipped {
            lens: spec.lens.to_string(),
            node_key: spec.node_key.to_string(),
            reason: skip_reasons
                .get(spec.lens)
                .cloned()
                .unwrap_or_else(|| "not selected by planner".to_string()),
        })
        .collect();

    Ok(AuditPlan {
        tiny_diff: false,
        planner_used_fallback: false,
        summary: raw.summary.trim().to_string(),
        selected,
        skipped,
    })
}

/// Derives a deterministic rule-based specialist plan from Stage 0 gate metadata.
pub fn build_deterministic_fallback_plan(gate: &AuditGateResult, reason: &str) -> AuditPlan {
    let trimmed_reason = reason.trim();
    if gate.tiny_diff {
        return AuditPlan {
            tiny_diff: true,
            planner_used_fallback: false,
            summary: if trimmed_reason.is_empty() {
                "Tiny-diff fast path".to_string()
            } else {
                trimmed_reason.to_string()
            },
            selected: Vec::new(),
            skipped: Vec::new(),
        };
    }

    let bundles: Vec<String> = gate.bundles.iter().map(|b| b.id.clone()).collect();
    let has_infra = gate.touched_paths.iter().any(|p| is_infra_path(p));
    let has_perf = gate.touched_paths.iter().any(|p| is_perf_systems_path(p))
        || gate.languages.iter().any(|lang| {
            matches!(
                lang.trim().to_ascii_lowercase().as_str(),
                "c" | "cpp" | "rust" | "sql"
            )
        });

    let mut want = Vec::with_capacity(MAX_ACTIVE_SPECIALIST_LENSES);
    if gate.docs_only {
        want.push(LENS_STANDARDS_SIMPLIFICATION);
        if has_infra {
            want.push(LENS_INFRA_OPS);
        }
    } else {
        want.push(LENS_CORRECTNESS_SECURITY);
        want.push(LENS_STANDARDS_SIMPLIFICATION);
        if has_infra {
            want.push(LENS_INFRA_OPS);
        }
        if has_perf && want.len() < MAX_ACTIVE_SPECIALIST_LENSES {
            want.push(LENS_PERFORMANCE_SYSTEMS);
        }
        if want.len() < MAX_ACTIVE_SPECIALIST_LENSES {
            want.push(LENS_TESTS_VERIFICATION);
        }
    }

    let want_set: BTreeSet<&str> = want.iter().copied().collect();
    let mut selected = Vec::with_capacity(want.len());
    for lens in want {
        if let Some(spec) = lookup_specialist_lens(lens) {
            selected.push(AuditPlanSelected {
                lens: spec.lens.to_string(),
                node_key: spec.node_key.to_string(),
                model: spec.default_model.to_string(),
                reasoning_effort: spec.default_effort.to_string(),
                focus_bullets: Vec::new(),
                target_bundles: bundles.clone(),
                assigned_skills: default_skills_for_lens(&gate.candidate_skills, spec.lens),
            });
        }
    }

    let skipped = SPECIALIST_LENS_CATALOG
        .iter()
        .filter(|spec| !want_set.contains(spec.lens))
        .map(|spec| AuditPlanSkipped {
            lens: spec.lens.to_string(),
            node_key: spec.node_key.to_string(),
            reason: fallback_skip_reason(spec.lens, gate.docs_only, has_infra, has_perf)
                .to_string(),
        })
        .collect();

    let summary = if trimmed_reason.is_empty() {
        "Deterministic fallback plan".to_string()
    } else {
        format!("Deterministic fallback plan: {trimmed_reason}")
    };

    AuditPlan {
        tiny_diff: false,
        planner_used_fallback: true,
        summary,
        selected,
        skipped,
    }
}

/// Formats planner focus bullets as a Markdown bullet list.
pub fn format_focus_md(bullets: &[String]) -> String {
    clean_strings_limit(bullets, MAX_FOCUS_BULLETS_PER_LENS)
        .iter()
        .map(|item| format!("- {item}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn fallback_skip_reason(
    lens: &str,
    docs_only: bool,
    has_infra: bool,
    has_perf: bool,
) -> &'static str {
    match lens {
        LENS_TESTS_VERIFICATION => {
            if docs_only {
                "skipped on docs/config-only diff"
            } else {
                "capped at 4 active specialist lenses"
            }
        }
        LENS_PERFORMANCE_SYSTEMS => {
            if docs_only {
                "skipped on docs/config-only diff"
            } else if !has_perf {
                "no C/Rust/SQL or store files changed"
            } else {
                "capped at 4 active specialist lenses"
            }
        }
        LENS_INFRA_OPS => {
            if !has_infra {
                "no infra, CI, or Dockerfile files changed"
            } else {
                "capped at 4 active specialist lenses"
            }
        }
        LENS_CORRECTNESS_SECURITY if docs_only => "docs/config-only diff",
        _ => "not selected",
    }
}

fn non_empty_or<'a>(primary: &'a str, fallback: &'a str) -> &'a str {
    if primary.trim().is_empty() {
        fallback
    } else {
        primary
    }
}

fn clean_strings_limit(input: &[String], limit: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(input.len().min(limit));
    for raw in input {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push(trimmed.to_string());
        if limit > 0 && out.len() >= limit {
            break;
        }
    }
    out
}

fn filter_valid_bundles(requested: &[String], valid: &BTreeSet<&str>) -> Vec<String> {
    if requested.is_empty() || valid.is_empty() {
        return Vec::new();
    }
    let mut seen = BTreeSet::new();
    for raw in requested {
        let id = raw.trim().to_ascii_uppercase();
        if valid.contains(id.as_str()) {
            seen.insert(id);
        }
    }
    seen.into_iter().collect()
}

fn filter_valid_lens_skills(
    requested: &[String],
    lens: &str,
    skill_lenses: &BTreeMap<&str, &[String]>,
) -> Vec<String> {
    if requested.is_empty() || skill_lenses.is_empty() {
        return Vec::new();
    }
    let mut seen = BTreeSet::new();
    for raw in requested {
        let name = raw.trim();
        let Some(allowed) = skill_lenses.get(name) else {
            continue;
        };
        if allowed.is_empty() || allowed.iter().any(|item| item == lens) {
            seen.insert(name.to_string());
        }
    }
    seen.into_iter().collect()
}

fn default_skills_for_lens(candidates: &[AuditSkillCandidate], lens: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    for candidate in candidates {
        if candidate.lenses.is_empty() || candidate.lenses.iter().any(|item| item == lens) {
            seen.insert(candidate.name.clone());
        }
    }
    seen.into_iter().collect()
}

fn is_infra_path(raw: &str) -> bool {
    let p = clean_posix_path(raw).to_ascii_lowercase();
    let base = p.rsplit_once('/').map_or(p.as_str(), |(_, f)| f);
    if base == "dockerfile"
        || base.starts_with("dockerfile.")
        || base == "chart.yaml"
        || base == "kustomization.yaml"
        || base.starts_with("talconfig")
    {
        return true;
    }
    p.starts_with("k8s/")
        || p.starts_with("deploy/")
        || p.starts_with("helm/")
        || p.starts_with(".github/workflows/")
        || p.contains("/templates/")
        || p.contains("/talos/")
        || p.contains("prometheus")
        || p.contains("grafana")
}

fn is_perf_systems_path(raw: &str) -> bool {
    let p = clean_posix_path(raw).to_ascii_lowercase();
    let ext = p.rsplit_once('.').map_or("", |(_, e)| e);
    if matches!(ext, "c" | "h" | "cc" | "cpp" | "rs" | "sql") {
        return true;
    }
    p.starts_with("store/")
        || p.contains("/store/")
        || p.starts_with("migrations/")
        || p.contains("/migrations/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_plan_enforces_docs_only_and_fallback_selects_rust_perf() {
        let docs_gate = AuditGateResult {
            docs_only: true,
            ..Default::default()
        };
        let raw = AuditPlan {
            selected: vec![
                AuditPlanSelected {
                    lens: LENS_TESTS_VERIFICATION.to_string(),
                    node_key: "agy:tests-verification".to_string(),
                    model: String::new(),
                    reasoning_effort: String::new(),
                    focus_bullets: vec![],
                    target_bundles: vec![],
                    assigned_skills: vec![],
                },
                AuditPlanSelected {
                    lens: LENS_STANDARDS_SIMPLIFICATION.to_string(),
                    node_key: "agy:standards-simplification".to_string(),
                    model: String::new(),
                    reasoning_effort: String::new(),
                    focus_bullets: vec!["Check wording".to_string()],
                    target_bundles: vec!["B99".to_string()],
                    assigned_skills: vec![],
                },
            ],
            ..Default::default()
        };
        let clean = validate_audit_plan(&raw, &docs_gate).unwrap();
        assert_eq!(clean.selected.len(), 1);
        assert_eq!(clean.selected[0].lens, LENS_STANDARDS_SIMPLIFICATION);
        assert!(clean.selected[0].target_bundles.is_empty());

        let rust_gate = AuditGateResult {
            touched_paths: vec!["crates/store/src/lib.rs".to_string()],
            languages: vec!["rust".to_string()],
            ..Default::default()
        };
        let fallback = build_deterministic_fallback_plan(&rust_gate, "planner timeout");
        assert!(fallback.planner_used_fallback);
        assert!(
            fallback
                .selected
                .iter()
                .any(|s| s.lens == LENS_PERFORMANCE_SYSTEMS)
        );
    }
}
