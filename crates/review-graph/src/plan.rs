//! Plan validation and deterministic fallback planning using typed `SpecialistLens` steps.

use std::collections::{BTreeMap, BTreeSet};

use krakozhia_protocol::audit::{AuditPlan, SpecialistLens};
use krakozhia_protocol::skill::SkillsBundleEntry;
use krakozhia_protocol::temporal::{AuditManifestGate, PlannedSpecialist, SkippedSpecialist};

use crate::bundles::clean_posix_path;
use crate::lenses::MAX_ACTIVE_SPECIALIST_LENSES;

/// Maximum planner focus bullets kept per specialist lens.
pub const MAX_FOCUS_BULLETS_PER_LENS: usize = 6;

/// Validated typed specialist plan returned by `plan_review`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidatedPlan {
    /// Concise plan summary.
    pub summary: String,
    /// True when deterministic rules replaced the planner output.
    pub used_fallback: bool,
    /// Selected specialist steps.
    pub steps: Vec<PlannedSpecialist>,
    /// Omitted specialist lenses with reasons.
    pub skipped: Vec<SkippedSpecialist>,
}

/// Validates raw LLM planner output against fixed lenses, valid bundles, and eligible skills.
pub fn validate_plan_to_steps(
    raw: &AuditPlan,
    gate: &AuditManifestGate,
    candidate_skills: &[SkillsBundleEntry],
) -> Result<ValidatedPlan, String> {
    let valid_bundles: BTreeSet<&str> = gate.bundles.iter().map(|b| b.id.as_str()).collect();
    let skill_lenses: BTreeMap<&str, &[String]> = candidate_skills
        .iter()
        .map(|sk| (sk.name.as_str(), sk.lenses.as_slice()))
        .collect();

    let mut skip_reasons: BTreeMap<SpecialistLens, String> = BTreeMap::new();
    for entry in &raw.skipped {
        let key = non_empty_or(&entry.lens, &entry.node_key);
        if let Some(lens) = SpecialistLens::parse_key(key) {
            let reason = entry.reason.trim();
            if !reason.is_empty() {
                skip_reasons.insert(lens, reason.to_string());
            }
        }
    }

    let mut selected_set: BTreeSet<SpecialistLens> = BTreeSet::new();
    let mut steps = Vec::with_capacity(raw.selected.len().min(MAX_ACTIVE_SPECIALIST_LENSES));

    for item in &raw.selected {
        let key = non_empty_or(&item.lens, &item.node_key);
        let Some(lens) = SpecialistLens::parse_key(key) else {
            continue;
        };
        if selected_set.contains(&lens) {
            continue;
        }
        if gate.docs_only
            && matches!(
                lens,
                SpecialistLens::TestsVerification | SpecialistLens::PerformanceSystems
            )
        {
            skip_reasons.insert(lens, "skipped on docs/config-only diff".to_string());
            continue;
        }
        if steps.len() >= MAX_ACTIVE_SPECIALIST_LENSES {
            skip_reasons.insert(lens, "capped at 4 active specialist lenses".to_string());
            continue;
        }

        selected_set.insert(lens);
        steps.push(PlannedSpecialist {
            lens,
            focus_bullets: clean_strings_limit(&item.focus_bullets, MAX_FOCUS_BULLETS_PER_LENS),
            target_bundles: filter_valid_bundles(&item.target_bundles, &valid_bundles),
            assigned_skills: filter_valid_lens_skills(
                &item.assigned_skills,
                lens.as_str(),
                &skill_lenses,
            ),
        });
    }

    if steps.is_empty() {
        return Err("audit plan selected zero valid specialist lenses".to_string());
    }

    let skipped = SpecialistLens::ALL
        .into_iter()
        .filter(|lens| !selected_set.contains(lens))
        .map(|lens| SkippedSpecialist {
            lens,
            reason: skip_reasons
                .remove(&lens)
                .unwrap_or_else(|| "not selected by planner".to_string()),
        })
        .collect();

    Ok(ValidatedPlan {
        summary: raw.summary.trim().to_string(),
        used_fallback: false,
        steps,
        skipped,
    })
}

/// Builds a deterministic rule-based specialist plan from Stage 0 gate metadata.
pub fn build_deterministic_fallback_steps(
    gate: &AuditManifestGate,
    candidate_skills: &[SkillsBundleEntry],
    reason: &str,
) -> ValidatedPlan {
    let trimmed_reason = reason.trim();
    if gate.tiny_diff {
        return ValidatedPlan {
            summary: if trimmed_reason.is_empty() {
                "Tiny-diff fast path".to_string()
            } else {
                trimmed_reason.to_string()
            },
            used_fallback: false,
            steps: Vec::new(),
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
        want.push(SpecialistLens::StandardsSimplification);
        if has_infra {
            want.push(SpecialistLens::InfraOps);
        }
    } else {
        want.push(SpecialistLens::CorrectnessSecurity);
        want.push(SpecialistLens::StandardsSimplification);
        if has_infra {
            want.push(SpecialistLens::InfraOps);
        }
        if has_perf && want.len() < MAX_ACTIVE_SPECIALIST_LENSES {
            want.push(SpecialistLens::PerformanceSystems);
        }
        if want.len() < MAX_ACTIVE_SPECIALIST_LENSES {
            want.push(SpecialistLens::TestsVerification);
        }
    }

    let want_set: BTreeSet<SpecialistLens> = want.iter().copied().collect();
    let steps = want
        .into_iter()
        .map(|lens| PlannedSpecialist {
            lens,
            focus_bullets: Vec::new(),
            target_bundles: bundles.clone(),
            assigned_skills: default_skills_for_lens(candidate_skills, lens.as_str()),
        })
        .collect();

    let skipped = SpecialistLens::ALL
        .into_iter()
        .filter(|lens| !want_set.contains(lens))
        .map(|lens| SkippedSpecialist {
            lens,
            reason: fallback_skip_reason(lens, gate.docs_only, has_infra, has_perf).to_string(),
        })
        .collect();

    let summary = if trimmed_reason.is_empty() {
        "Deterministic fallback plan".to_string()
    } else {
        format!("Deterministic fallback plan: {trimmed_reason}")
    };

    ValidatedPlan {
        summary,
        used_fallback: true,
        steps,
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
    lens: SpecialistLens,
    docs_only: bool,
    has_infra: bool,
    has_perf: bool,
) -> &'static str {
    match lens {
        SpecialistLens::TestsVerification => {
            if docs_only {
                "skipped on docs/config-only diff"
            } else {
                "capped at 4 active specialist lenses"
            }
        }
        SpecialistLens::PerformanceSystems => {
            if docs_only {
                "skipped on docs/config-only diff"
            } else if !has_perf {
                "no C/Rust/SQL or store files changed"
            } else {
                "capped at 4 active specialist lenses"
            }
        }
        SpecialistLens::InfraOps => {
            if !has_infra {
                "no infra, CI, or Dockerfile files changed"
            } else {
                "capped at 4 active specialist lenses"
            }
        }
        SpecialistLens::CorrectnessSecurity if docs_only => "docs/config-only diff",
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

fn default_skills_for_lens(candidates: &[SkillsBundleEntry], lens: &str) -> Vec<String> {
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
    use krakozhia_protocol::audit::AuditPlanSelected;

    use super::*;

    #[test]
    fn validate_plan_enforces_docs_only_and_fallback_selects_rust_perf() {
        let docs_gate = AuditManifestGate {
            docs_only: true,
            ..Default::default()
        };
        let raw = AuditPlan {
            selected: vec![
                AuditPlanSelected {
                    lens: "tests-verification".to_string(),
                    node_key: "agy:tests-verification".to_string(),
                    model: String::new(),
                    reasoning_effort: String::new(),
                    focus_bullets: vec![],
                    target_bundles: vec![],
                    assigned_skills: vec![],
                },
                AuditPlanSelected {
                    lens: "standards-simplification".to_string(),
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
        let clean = validate_plan_to_steps(&raw, &docs_gate, &[]).unwrap();
        assert_eq!(clean.steps.len(), 1);
        assert_eq!(clean.steps[0].lens, SpecialistLens::StandardsSimplification);
        assert!(clean.steps[0].target_bundles.is_empty());

        let rust_gate = AuditManifestGate {
            touched_paths: vec!["crates/store/src/lib.rs".to_string()],
            languages: vec!["rust".to_string()],
            ..Default::default()
        };
        let fallback = build_deterministic_fallback_steps(&rust_gate, &[], "planner timeout");
        assert!(fallback.used_fallback);
        assert!(
            fallback
                .steps
                .iter()
                .any(|s| s.lens == SpecialistLens::PerformanceSystems)
        );
    }
}
