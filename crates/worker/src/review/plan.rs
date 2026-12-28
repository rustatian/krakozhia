//! Plan validation and deterministic fallback planning using typed `SpecialistLens` steps.

use std::collections::{BTreeMap, BTreeSet};

use krakozhia_protocol::audit::{
    AuditPlan, PlannedSpecialist, ReviewAuditMode, ReviewDepth, SkippedSpecialist, SpecialistLens,
};
use krakozhia_protocol::skill::SkillsBundleEntry;
use krakozhia_protocol::temporal::{AuditManifestGate, is_infra_path, is_perf_systems_path};

use super::lenses::max_active_lenses;

/// Maximum planner focus bullets kept per specialist lens.
pub(super) const MAX_FOCUS_BULLETS_PER_LENS: usize = 6;

/// Validated typed specialist plan returned by `plan_review`.
#[derive(Debug, Default)]
pub struct ValidatedPlan {
    pub summary: String,
    pub used_fallback: bool,
    pub steps: Vec<PlannedSpecialist>,
    pub skipped: Vec<SkippedSpecialist>,
}

/// Returns true when the audit pass should skip planning and run `review_general` directly.
pub fn should_use_general_fast_path(gate: &AuditManifestGate, depth: ReviewDepth) -> bool {
    match depth {
        ReviewDepth::Quick => true,
        ReviewDepth::Standard => gate.tiny_diff,
        ReviewDepth::Deep => false,
    }
}

/// Validates raw LLM planner output against fixed lenses, depth cap, and eligible skills.
pub fn validate_plan_to_steps(
    raw: &AuditPlan,
    gate: &AuditManifestGate,
    depth: ReviewDepth,
    candidate_skills: &[SkillsBundleEntry],
) -> Result<ValidatedPlan, String> {
    let max_lenses = max_active_lenses(depth);
    let skill_lenses: BTreeMap<&str, &[String]> = candidate_skills
        .iter()
        .map(|sk| (sk.name.as_str(), sk.lenses.as_slice()))
        .collect();

    let mut skip_reasons: BTreeMap<SpecialistLens, String> = BTreeMap::new();
    for entry in &raw.skipped {
        let reason = entry.reason.trim();
        if !reason.is_empty() {
            skip_reasons.insert(entry.lens, reason.to_string());
        }
    }

    let mut selected_set: BTreeSet<SpecialistLens> = BTreeSet::new();
    let mut steps = Vec::with_capacity(raw.selected.len().min(max_lenses));

    for item in &raw.selected {
        let lens = item.lens;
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
        if steps.len() >= max_lenses {
            skip_reasons.insert(
                lens,
                format!("capped at {max_lenses} active specialist lenses"),
            );
            continue;
        }

        selected_set.insert(lens);
        steps.push(PlannedSpecialist {
            lens,
            focus_bullets: clean_focus_bullets(&item.focus_bullets),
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

/// Builds a deterministic rule-based specialist plan from diff metadata, mode, and depth.
pub fn build_deterministic_fallback_steps(
    gate: &AuditManifestGate,
    mode: ReviewAuditMode,
    depth: ReviewDepth,
    candidate_skills: &[SkillsBundleEntry],
    reason: &str,
) -> ValidatedPlan {
    let trimmed_reason = reason.trim();
    if should_use_general_fast_path(gate, depth) {
        return ValidatedPlan {
            summary: if trimmed_reason.is_empty() {
                "General fast path".to_string()
            } else {
                trimmed_reason.to_string()
            },
            used_fallback: false,
            steps: Vec::new(),
            skipped: Vec::new(),
        };
    }

    let max_lenses = max_active_lenses(depth);
    let active_paths: &[String] =
        if mode == ReviewAuditMode::Delta && gate.has_delta && !gate.delta_touched_paths.is_empty()
        {
            &gate.delta_touched_paths
        } else {
            &gate.touched_paths
        };

    let has_infra = if mode == ReviewAuditMode::Delta && gate.has_delta {
        active_paths.iter().any(|p| is_infra_path(p))
    } else {
        gate.has_infra || active_paths.iter().any(|p| is_infra_path(p))
    };
    let has_perf = if mode == ReviewAuditMode::Delta && gate.has_delta {
        active_paths.iter().any(|p| is_perf_systems_path(p))
    } else {
        gate.has_perf
            || active_paths.iter().any(|p| is_perf_systems_path(p))
            || gate.languages.iter().any(|lang| {
                matches!(
                    lang.trim().to_ascii_lowercase().as_str(),
                    "c" | "cpp" | "rust" | "sql"
                )
            })
    };

    let mut want = Vec::with_capacity(max_lenses);
    if gate.docs_only {
        want.push(SpecialistLens::StandardsSimplification);
        if has_infra && want.len() < max_lenses {
            want.push(SpecialistLens::InfraOps);
        }
    } else {
        want.push(SpecialistLens::CorrectnessSecurity);
        if want.len() < max_lenses {
            want.push(SpecialistLens::StandardsSimplification);
        }
        if has_infra && want.len() < max_lenses {
            want.push(SpecialistLens::InfraOps);
        }
        if has_perf && want.len() < max_lenses {
            want.push(SpecialistLens::PerformanceSystems);
        }
        if want.len() < max_lenses {
            want.push(SpecialistLens::TestsVerification);
        }
    }

    let want_set: BTreeSet<SpecialistLens> = want.iter().copied().collect();
    let steps = want
        .into_iter()
        .map(|lens| PlannedSpecialist {
            lens,
            focus_bullets: Vec::new(),
            assigned_skills: default_skills_for_lens(candidate_skills, lens.as_str()),
        })
        .collect();

    let skipped = SpecialistLens::ALL
        .into_iter()
        .filter(|lens| !want_set.contains(lens))
        .map(|lens| SkippedSpecialist {
            lens,
            reason: fallback_skip_reason(lens, gate.docs_only, has_infra, has_perf, max_lenses),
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

fn fallback_skip_reason(
    lens: SpecialistLens,
    docs_only: bool,
    has_infra: bool,
    has_perf: bool,
    max_lenses: usize,
) -> String {
    match lens {
        SpecialistLens::TestsVerification | SpecialistLens::PerformanceSystems if docs_only => {
            "skipped on docs/config-only diff".to_string()
        }
        SpecialistLens::PerformanceSystems if !has_perf => {
            "no C/Rust/SQL or store files changed".to_string()
        }
        SpecialistLens::InfraOps if !has_infra => {
            "no infra, CI, or Dockerfile files changed".to_string()
        }
        SpecialistLens::TestsVerification
        | SpecialistLens::PerformanceSystems
        | SpecialistLens::InfraOps => {
            format!("capped at {max_lenses} active specialist lenses")
        }
        SpecialistLens::CorrectnessSecurity if docs_only => "docs/config-only diff".to_string(),
        _ => "not selected".to_string(),
    }
}

fn clean_focus_bullets(input: &[String]) -> Vec<String> {
    input
        .iter()
        .map(|raw| raw.trim())
        .filter(|trimmed| !trimmed.is_empty())
        .take(MAX_FOCUS_BULLETS_PER_LENS)
        .map(str::to_string)
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_plan_and_fallback_respect_depth_docs_only_and_delta_paths() {
        let docs_gate = AuditManifestGate {
            docs_only: true,
            ..Default::default()
        };
        let raw = AuditPlan {
            selected: vec![
                PlannedSpecialist {
                    lens: SpecialistLens::TestsVerification,
                    focus_bullets: vec![],
                    assigned_skills: vec![],
                },
                PlannedSpecialist {
                    lens: SpecialistLens::StandardsSimplification,
                    focus_bullets: vec!["Check wording".to_string()],
                    assigned_skills: vec![],
                },
            ],
            ..Default::default()
        };
        let clean = validate_plan_to_steps(&raw, &docs_gate, ReviewDepth::Standard, &[]).unwrap();
        assert_eq!(clean.steps.len(), 1);
        assert_eq!(clean.steps[0].lens, SpecialistLens::StandardsSimplification);

        // Deep depth lifts the 4-lens cap to all 5 lenses.
        let all_five = AuditPlan {
            selected: SpecialistLens::ALL
                .into_iter()
                .map(|lens| PlannedSpecialist {
                    lens,
                    focus_bullets: vec![],
                    assigned_skills: vec![],
                })
                .collect(),
            ..Default::default()
        };
        let code_gate = AuditManifestGate {
            has_infra: true,
            has_perf: true,
            touched_paths: vec![
                "crates/store/src/lib.rs".to_string(),
                "deploy/Dockerfile".to_string(),
            ],
            languages: vec!["rust".to_string()],
            ..Default::default()
        };
        let standard =
            validate_plan_to_steps(&all_five, &code_gate, ReviewDepth::Standard, &[]).unwrap();
        assert_eq!(standard.steps.len(), 4);
        let deep = validate_plan_to_steps(&all_five, &code_gate, ReviewDepth::Deep, &[]).unwrap();
        assert_eq!(deep.steps.len(), 5);

        // Delta mode fallback scopes infra/perf checks strictly to delta_touched_paths.
        let delta_gate = AuditManifestGate {
            has_infra: true,
            has_perf: true,
            touched_paths: vec![
                "crates/store/src/lib.rs".to_string(),
                "deploy/Dockerfile".to_string(),
            ],
            has_delta: true,
            delta_touched_paths: vec!["web/app.ts".to_string()],
            languages: vec!["rust".to_string(), "typescript".to_string()],
            ..Default::default()
        };
        let delta_fallback = build_deterministic_fallback_steps(
            &delta_gate,
            ReviewAuditMode::Delta,
            ReviewDepth::Standard,
            &[],
            "planner timeout",
        );
        assert!(delta_fallback.used_fallback);
        assert!(
            !delta_fallback
                .steps
                .iter()
                .any(|s| s.lens == SpecialistLens::InfraOps)
        );
        assert!(
            !delta_fallback
                .steps
                .iter()
                .any(|s| s.lens == SpecialistLens::PerformanceSystems)
        );

        // Quick depth always uses the general fast path; Deep never does.
        let tiny = AuditManifestGate {
            tiny_diff: true,
            ..Default::default()
        };
        assert!(should_use_general_fast_path(&code_gate, ReviewDepth::Quick));
        assert!(should_use_general_fast_path(&tiny, ReviewDepth::Standard));
        assert!(!should_use_general_fast_path(&tiny, ReviewDepth::Deep));
    }
}
