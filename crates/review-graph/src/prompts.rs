//! Single canonical prompt builders for reviewer, specialist, planner, and synthesizer steps.

use std::fmt::Write as _;
use std::path::Path;

use krakozhia_protocol::audit::{ReviewAuditDetailResponse, SpecialistLens};
use krakozhia_protocol::finding::{ReviewFinding, ReviewFindingTriageStatus};
use krakozhia_protocol::temporal::{AuditManifestGate, AuditManifestSkill};

use crate::bundles::MAX_FILES_PER_BUNDLE;
use crate::lenses::{
    AUDIT_REVIEW_RULES, MAX_ACTIVE_SPECIALIST_LENSES, PLANNER_RULES, SPECIALIST_LENS_CATALOG,
    SPECIALIST_REVIEW_RULES, SYNTHESIZER_RULES, spec_for_lens,
};

/// Shared metadata rendered into reviewer, specialist, planner, and synthesizer prompts.
#[derive(Debug, Clone, Default)]
pub struct AuditPromptInput {
    /// Review identifier.
    pub review_id: String,
    /// Review title.
    pub title: String,
    /// Project slug.
    pub project: String,
    /// Optional `owner/repo` slug.
    pub repo_full_name: String,
    /// Branch name.
    pub branch: String,
    /// Base ref name.
    pub base_ref: String,
    /// Base commit SHA.
    pub base_sha: String,
    /// Revision number.
    pub revision: i32,
    /// Base revision number for delta reviews.
    pub base_revision: i32,
    /// Materialized read-only snapshot directory path.
    pub snapshot_dir: String,
    /// Fresh `review.json` materialized inside the job directory.
    pub review_json_path: String,
    /// Optional base revision snapshot directory path.
    pub base_snapshot_dir: String,
    /// Optional bundle count label.
    pub bundle_count_label: String,
    /// Optional `BUNDLES.md` path.
    pub bundles_md_path: String,
    /// Optional `DESIGN_DOC.md` path.
    pub design_doc_path: String,
    /// Optional `IMPACT.md` path.
    pub impact_md_path: String,
    /// Optional `PRIOR_TRIAGE.md` path.
    pub prior_triage_path: String,
    /// Path to `KRAKOZHIA_SKILL.md`.
    pub krakozhia_skill_path: String,
    /// Skill count label.
    pub host_skill_count_label: String,
    /// Path to `HOST_SKILLS.md`.
    pub host_skills_path: String,
    /// Read-only cached skill directories.
    pub skill_dirs: Vec<String>,
}

/// Renders a Pass 1 full or delta audit prompt.
pub fn build_audit_prompt(input: &AuditPromptInput) -> String {
    let mut out = String::new();
    if input.base_revision > 0 {
        let _ = writeln!(
            out,
            "Perform a read-only delta code review of krakozhia review {:?} ({}), verifying changes from Revision {} to Revision {}.\n",
            input.review_id, input.title, input.base_revision, input.revision
        );
    } else {
        let _ = writeln!(
            out,
            "Perform an independent, thorough, read-only code review of krakozhia review {:?} ({}), Revision {}.\n",
            input.review_id, input.title, input.revision
        );
    }
    write_audit_metadata(&mut out, input, &[]);
    if !input.impact_md_path.trim().is_empty() {
        out.push_str("\nRead IMPACT.md to inspect untouched callers, route consumers, SQL readers/writers, and unit or E2E tests affected by this diff.\n");
    }
    out.push('\n');
    out.push_str(AUDIT_REVIEW_RULES);
    out
}

/// Renders a focused specialist lens audit prompt.
pub fn build_specialist_audit_prompt(
    input: &AuditPromptInput,
    lens: SpecialistLens,
    focus_md: &str,
    target_bundles: &[String],
    assigned_skills: &[String],
) -> String {
    let spec = spec_for_lens(lens);
    let label = lens.to_step().label();
    let has_impact = !input.impact_md_path.trim().is_empty();
    let mut out = String::new();
    if input.base_revision > 0 {
        let _ = writeln!(
            out,
            "Perform a focused read-only delta code review using specialist lens {:?} ({label}) on krakozhia review {:?} ({}), Revision {} to Revision {}.\n",
            lens.as_str(),
            input.review_id,
            input.title,
            input.base_revision,
            input.revision
        );
    } else {
        let _ = writeln!(
            out,
            "Perform a focused read-only code review using specialist lens {:?} ({label}) on krakozhia review {:?} ({}), Revision {}.\n",
            lens.as_str(),
            input.review_id,
            input.title,
            input.revision
        );
    }
    write_audit_metadata(&mut out, input, &[]);
    let rules = if has_impact {
        spec.focus_rules_with_impact_md
    } else {
        spec.focus_rules_default
    };
    let _ = write!(out, "\n## Specialist Lens Scope ({label})\n\n{rules}\n");
    if has_impact {
        out.push_str(
            "\nInspect IMPACT.md entries relevant to this lens before emitting final findings.\n",
        );
    }
    if !target_bundles.is_empty() {
        let _ = writeln!(out, "\nTarget Bundles: {}", target_bundles.join(", "));
    }
    if !assigned_skills.is_empty() {
        let _ = writeln!(out, "Assigned Skills: {}", assigned_skills.join(", "));
    }
    let clean_focus = focus_md.trim();
    if !clean_focus.is_empty() {
        let _ = writeln!(out, "\n## Planner Risk Focus\n\n{clean_focus}");
    }
    out.push('\n');
    out.push_str(SPECIALIST_REVIEW_RULES);
    out
}

/// Renders the Stage 1 Planner prompt.
pub fn build_planner_prompt(
    input: &AuditPromptInput,
    gate: &AuditManifestGate,
    candidate_skills: &[AuditManifestSkill],
) -> String {
    let has_impact = !input.impact_md_path.trim().is_empty();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Plan the specialist Review Graph for krakozhia review {:?} ({}), Revision {}.\n",
        input.review_id, input.title, input.revision
    );
    write_audit_metadata(&mut out, input, &[]);
    let _ = writeln!(
        out,
        "\n## Stage 0 Gate Summary\n\n- Non-doc changed files: {}\n- Changed lines: {}\n- Docs/config-only: {}\n- Max active lenses: {MAX_ACTIVE_SPECIALIST_LENSES}",
        gate.non_doc_files, gate.changed_lines, gate.docs_only
    );
    if !gate.bundles.is_empty() {
        out.push_str("\n## Deterministic Bundles\n\n");
        for bundle in &gate.bundles {
            let _ = writeln!(
                out,
                "- {} ({}): {} file(s), +{} -{} ({})",
                bundle.id,
                bundle.name,
                bundle.files.len(),
                bundle.added_lines,
                bundle.deleted_lines,
                bundle.files.join(", ")
            );
        }
    }
    out.push_str("\n## Fixed Specialist Lens Catalog\n\n");
    for spec in SPECIALIST_LENS_CATALOG {
        let rules = if has_impact {
            spec.focus_rules_with_impact_md
        } else {
            spec.focus_rules_default
        };
        let _ = writeln!(
            out,
            "- `{}` ({}): {rules} Trigger: {}",
            spec.lens.as_str(),
            spec.lens.to_step().label(),
            spec.default_trigger
        );
    }
    if !candidate_skills.is_empty() {
        out.push_str("\n## Candidate Review Skills\n\n");
        for skill in candidate_skills {
            let lenses_label = if skill.lenses.is_empty() {
                "any".to_string()
            } else {
                skill.lenses.join(", ")
            };
            let _ = writeln!(
                out,
                "- `{}` (lenses: {lenses_label}): {}",
                skill.name,
                skill.description.trim()
            );
        }
    }
    out.push('\n');
    out.push_str(PLANNER_RULES);
    out
}

/// Renders the Stage 2 Synthesizer prompt.
pub fn build_synthesizer_prompt(
    input: &AuditPromptInput,
    raw_findings_path: &Path,
    raw_finding_count: usize,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Synthesize {raw_finding_count} raw review finding(s) for krakozhia review {:?} ({}), Revision {}.\n",
        input.review_id, input.title, input.revision
    );
    let extra = vec![format!(
        "- Raw findings JSON (read-only): {}",
        raw_findings_path.display()
    )];
    write_audit_metadata(&mut out, input, &extra);
    out.push('\n');
    out.push_str(SYNTHESIZER_RULES);
    out
}

/// Renders prior revision triage decisions as `PRIOR_TRIAGE.md` for delta audits.
pub fn render_prior_triage_md(prior: &ReviewAuditDetailResponse) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Prior Revision {} Audit Triage ({})\n",
        prior.audit.revision, prior.audit.id
    );
    let _ = writeln!(out, "- Audit status: `{}`", prior.audit.status.as_str());
    let summary = prior.audit.triage_summary_md.trim();
    if !summary.is_empty() {
        let _ = writeln!(out, "- Triage summary: {summary}");
    }

    let mut confirmed = Vec::new();
    let mut dismissed = Vec::new();
    let mut other = Vec::new();
    for finding in &prior.findings {
        match finding.triage_status {
            ReviewFindingTriageStatus::Confirmed => confirmed.push(finding),
            ReviewFindingTriageStatus::Dismissed => dismissed.push(finding),
            ReviewFindingTriageStatus::Pending => other.push(finding),
        }
    }

    write_triage_section(
        &mut out,
        "Confirmed Prior Findings",
        "Verify whether these findings were fixed completely in the new revision without regressions.",
        &confirmed,
    );
    write_triage_section(
        &mut out,
        "Dismissed Prior Findings",
        "Do not re-raise these dismissed verdicts or policy decisions unless new code in this delta directly contradicts the dismissal.",
        &dismissed,
    );
    write_triage_section(
        &mut out,
        "Other Prior Findings",
        "Context from prior revision findings that were pending.",
        &other,
    );

    out
}

fn write_audit_metadata(out: &mut String, input: &AuditPromptInput, extra: &[String]) {
    let _ = writeln!(out, "Metadata:\n- Project: {}", input.project);
    if !input.repo_full_name.is_empty() {
        let _ = writeln!(out, "- Repository: {}", input.repo_full_name);
    }
    let _ = writeln!(out, "- Branch: {} -> {}", input.branch, input.base_ref);
    if !input.base_sha.is_empty() {
        let _ = writeln!(out, "- Base SHA: {}", input.base_sha);
    }
    let _ = writeln!(out, "- Revision: {}", input.revision);
    let _ = writeln!(
        out,
        "- Materialized snapshot (read-only): {}",
        input.snapshot_dir
    );
    if !input.review_json_path.is_empty() {
        let _ = writeln!(out, "- Review metadata JSON: {}", input.review_json_path);
    }
    if !input.bundle_count_label.is_empty() {
        let bundles_path = if input.bundles_md_path.is_empty() {
            format!("{}/BUNDLES.md", input.snapshot_dir.trim_end_matches('/'))
        } else {
            input.bundles_md_path.clone()
        };
        let _ = writeln!(
            out,
            "- File review bundles ({} bundle(s), max {MAX_FILES_PER_BUNDLE} files each): {bundles_path}",
            input.bundle_count_label
        );
    }
    if !input.design_doc_path.is_empty() {
        let _ = writeln!(out, "- Design document: {}", input.design_doc_path);
    }
    if !input.impact_md_path.trim().is_empty() {
        let _ = writeln!(
            out,
            "- Impact report (untouched callers, consumers, and tests): {}",
            input.impact_md_path.trim()
        );
    }
    if !input.prior_triage_path.is_empty() {
        let _ = writeln!(
            out,
            "- Prior revision triage decisions: {}",
            input.prior_triage_path
        );
    }
    let _ = writeln!(out, "- Krakozhia skill: {}", input.krakozhia_skill_path);
    let _ = writeln!(
        out,
        "- Available host skills catalog ({} skills): {}",
        input.host_skill_count_label, input.host_skills_path
    );
    if !input.skill_dirs.is_empty() {
        let _ = writeln!(
            out,
            "- Host skill directories (read-only): {}",
            input.skill_dirs.join(", ")
        );
    }
    if input.base_revision > 0 && !input.base_snapshot_dir.is_empty() {
        let _ = writeln!(
            out,
            "- Previous revision {} snapshot (read-only): {}",
            input.base_revision, input.base_snapshot_dir
        );
    }
    for line in extra {
        if !line.is_empty() {
            let _ = writeln!(out, "{line}");
        }
    }
}

fn write_triage_section(out: &mut String, heading: &str, guidance: &str, items: &[&ReviewFinding]) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n## {heading}\n\n{guidance}\n");
    for f in items {
        let loc = if f.file_path.is_empty() {
            "general".to_string()
        } else {
            format!("{}:{}-{}", f.file_path, f.start_line, f.end_line)
        };
        let _ = write!(
            out,
            "- #{} [{}/{}/{}, {}] `{loc}` {}",
            f.id,
            f.severity.as_str(),
            f.likelihood.as_str(),
            f.category.as_str(),
            f.reviewer,
            f.title
        );
        if f.fixed_in_revision > 0 {
            let _ = write!(out, " [fixed in rev {}]", f.fixed_in_revision);
        }
        if let Some(dup_id) = f.duplicate_of_id {
            let _ = write!(out, " [duplicate of #{dup_id}]");
        }
        let note = f.main_agent_note.trim();
        if !note.is_empty() {
            let _ = write!(out, " - Triage note: {note}");
        }
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_builders_include_impact_and_delta_metadata() {
        let input = AuditPromptInput {
            review_id: "rev-1".to_string(),
            title: "Test Review".to_string(),
            project: "krakozhia".to_string(),
            revision: 2,
            base_revision: 1,
            snapshot_dir: "/work/snap".to_string(),
            impact_md_path: "/work/snap/IMPACT.md".to_string(),
            krakozhia_skill_path: "/work/job/KRAKOZHIA_SKILL.md".to_string(),
            host_skills_path: "/work/HOST_SKILLS.md".to_string(),
            host_skill_count_label: "2".to_string(),
            ..Default::default()
        };
        let audit = build_audit_prompt(&input);
        assert!(audit.contains("delta code review"));
        assert!(audit.contains("IMPACT.md"));
        let specialist = build_specialist_audit_prompt(
            &input,
            SpecialistLens::CorrectnessSecurity,
            "- Check locks",
            &["B1".to_string()],
            &["rust-rules".to_string()],
        );
        assert!(specialist.contains("Target Bundles: B1"));
        assert!(specialist.contains("Assigned Skills: rust-rules"));
        assert!(specialist.contains("Check locks"));
    }
}
