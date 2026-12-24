//! Prompt builders for full/delta reviewers, specialists, planner, and synthesizer.

use std::fmt::Write as _;

pub use krakozhia_api::review::{
    AUDIT_REVIEW_RULES, PLANNER_RULES, SPECIALIST_REVIEW_RULES, SYNTHESIZER_RULES,
};
use krakozhia_api::types::AuditPlanBundle;

use super::graph::{
    AuditSkillCandidate, MAX_ACTIVE_SPECIALIST_LENSES, SPECIALIST_LENS_CATALOG,
    lookup_specialist_lens,
};

/// Metadata and materialized paths rendered into audit prompts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    /// Optional revision display label.
    pub revision_label: String,
    /// Base revision number for delta reviews.
    pub base_revision: i32,
    /// Optional base revision display label.
    pub base_revision_label: String,
    /// Read-only snapshot directory path.
    pub snapshot_dir: String,
    /// Optional prior revision snapshot directory path.
    pub base_snapshot_dir: String,
    /// Optional bundle count display label.
    pub bundle_count_label: String,
    /// Maximum files per bundle.
    pub max_files_per_bundle: usize,
    /// Optional `DESIGN_DOC.md` path.
    pub design_doc_path: String,
    /// Optional `IMPACT.md` path when the revision has a non-empty impact report.
    pub impact_md_path: String,
    /// Optional `PRIOR_TRIAGE.md` path.
    pub prior_triage_path: String,
    /// Path to `KRAKOZHIA_SKILL.md`.
    pub krakozhia_skill_path: String,
    /// Host skill count display label.
    pub host_skill_count_label: String,
    /// Path to `HOST_SKILLS.md`.
    pub host_skills_path: String,
    /// Read-only host skill directories.
    pub skill_dirs: Vec<String>,
}

/// Prompt inputs for one focused specialist lens node.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpecialistAuditPromptInput {
    /// Shared audit metadata.
    pub audit: AuditPromptInput,
    /// Specialist lens slug.
    pub lens: String,
    /// Specialist lens display label.
    pub lens_label: String,
    /// Specialist lens scope text.
    pub lens_focus_rules: String,
    /// Planner focus bullets Markdown.
    pub focus_md: String,
    /// Target bundle IDs.
    pub target_bundles: Vec<String>,
    /// Assigned review skill names.
    pub assigned_skills: Vec<String>,
}

/// Prompt inputs for the Stage 1 Planner node.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlannerPromptInput {
    /// Shared audit metadata.
    pub audit: AuditPromptInput,
    /// Candidate database-backed review skills.
    pub candidate_skills: Vec<AuditSkillCandidate>,
    /// Deterministic diff bundles.
    pub bundles: Vec<AuditPlanBundle>,
    /// True when Stage 0 classified the diff as docs-only.
    pub docs_only: bool,
    /// Count of non-doc changed files.
    pub non_doc_files: usize,
    /// Total changed lines.
    pub changed_lines: usize,
    /// Maximum lenses that may be selected.
    pub max_selected_lenses: usize,
}

/// Prompt inputs for the Stage 2 Synthesizer node.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SynthesizerPromptInput {
    /// Shared audit metadata.
    pub audit: AuditPromptInput,
    /// Path to `RAW_FINDINGS.json`.
    pub raw_findings_path: String,
    /// Count of raw findings to synthesize.
    pub raw_finding_count: usize,
}

fn revision_label(input: &AuditPromptInput) -> String {
    if input.revision_label.is_empty() {
        input.revision.to_string()
    } else {
        input.revision_label.clone()
    }
}

fn base_revision_label(input: &AuditPromptInput) -> String {
    if !input.base_revision_label.is_empty() {
        input.base_revision_label.clone()
    } else if input.base_revision > 0 {
        input.base_revision.to_string()
    } else {
        String::new()
    }
}

fn write_audit_metadata(out: &mut String, input: &AuditPromptInput, extra: &[String]) {
    let rev_label = revision_label(input);
    let base_rev_label = base_revision_label(input);

    let _ = writeln!(out, "Metadata:\n- Project: {}", input.project);
    if !input.repo_full_name.is_empty() {
        let _ = writeln!(out, "- Repository: {}", input.repo_full_name);
    }
    let _ = writeln!(out, "- Branch: {} -> {}", input.branch, input.base_ref);
    if !input.base_sha.is_empty() {
        let _ = writeln!(out, "- Base SHA: {}", input.base_sha);
    }
    let _ = writeln!(out, "- Revision: {rev_label}");
    let _ = writeln!(
        out,
        "- Materialized snapshot (read-only): {}",
        input.snapshot_dir
    );
    if !input.bundle_count_label.is_empty() {
        let _ = writeln!(
            out,
            "- File review bundles ({} bundle(s), max {} files each): {}/BUNDLES.md",
            input.bundle_count_label,
            input.max_files_per_bundle,
            input.snapshot_dir.trim_end_matches('/')
        );
    }
    if !input.design_doc_path.is_empty() {
        let _ = writeln!(out, "- Design document: {}", input.design_doc_path);
    }
    let impact_path = input.impact_md_path.trim();
    if !impact_path.is_empty() {
        let _ = writeln!(
            out,
            "- Impact report (untouched callers, consumers, and tests): {impact_path}"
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
    if !base_rev_label.is_empty() && !input.base_snapshot_dir.is_empty() {
        let _ = writeln!(
            out,
            "- Previous revision {base_rev_label} snapshot (read-only): {}",
            input.base_snapshot_dir
        );
    }
    for line in extra {
        if !line.is_empty() {
            let _ = writeln!(out, "{line}");
        }
    }
}

/// Renders a Pass 1 full or delta audit prompt.
pub fn build_audit_prompt(input: &AuditPromptInput) -> String {
    let rev_label = revision_label(input);
    let base_rev_label = base_revision_label(input);
    let mut out = String::new();

    if !base_rev_label.is_empty() {
        let _ = writeln!(
            out,
            "Perform a read-only delta code review of krakozhia review {:?} ({}), verifying changes from Revision {base_rev_label} to Revision {rev_label}.\n",
            input.review_id, input.title
        );
    } else {
        let _ = writeln!(
            out,
            "Perform an independent, thorough, read-only code review of krakozhia review {:?} ({}), Revision {rev_label}.\n",
            input.review_id, input.title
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
pub fn build_specialist_audit_prompt(input: &SpecialistAuditPromptInput) -> String {
    let rev_label = revision_label(&input.audit);
    let base_rev_label = base_revision_label(&input.audit);
    let label = if input.lens_label.is_empty() {
        input.lens.as_str()
    } else {
        input.lens_label.as_str()
    };
    let has_impact = !input.audit.impact_md_path.trim().is_empty();

    let mut out = String::new();
    if !base_rev_label.is_empty() {
        let _ = writeln!(
            out,
            "Perform a focused read-only delta code review using specialist lens {:?} ({label}) on krakozhia review {:?} ({}), Revision {base_rev_label} to Revision {rev_label}.\n",
            input.lens, input.audit.review_id, input.audit.title
        );
    } else {
        let _ = writeln!(
            out,
            "Perform a focused read-only code review using specialist lens {:?} ({label}) on krakozhia review {:?} ({}), Revision {rev_label}.\n",
            input.lens, input.audit.review_id, input.audit.title
        );
    }

    write_audit_metadata(&mut out, &input.audit, &[]);

    let focus_rules = if !input.lens_focus_rules.trim().is_empty() {
        input.lens_focus_rules.trim()
    } else if let Some(spec) = lookup_specialist_lens(&input.lens) {
        if has_impact {
            spec.focus_rules_with_impact_md
        } else {
            spec.focus_rules_default
        }
    } else {
        ""
    };
    if !focus_rules.is_empty() {
        let _ = write!(
            out,
            "\n## Specialist Lens Scope ({label})\n\n{focus_rules}\n"
        );
    }
    if has_impact {
        out.push_str(
            "\nInspect IMPACT.md entries relevant to this lens before emitting final findings.\n",
        );
    }
    if !input.target_bundles.is_empty() {
        let _ = writeln!(out, "\nTarget Bundles: {}", input.target_bundles.join(", "));
    }
    if !input.assigned_skills.is_empty() {
        let _ = writeln!(out, "Assigned Skills: {}", input.assigned_skills.join(", "));
    }
    let focus_md = input.focus_md.trim();
    if !focus_md.is_empty() {
        let _ = writeln!(out, "\n## Planner Risk Focus\n\n{focus_md}");
    }
    out.push('\n');
    out.push_str(SPECIALIST_REVIEW_RULES);
    out
}

/// Renders the Stage 1 Planner prompt.
pub fn build_planner_prompt(input: &PlannerPromptInput) -> String {
    let rev_label = revision_label(&input.audit);
    let max_lenses = if input.max_selected_lenses == 0 {
        MAX_ACTIVE_SPECIALIST_LENSES
    } else {
        input.max_selected_lenses
    };
    let has_impact = !input.audit.impact_md_path.trim().is_empty();

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Plan the specialist Review Graph for krakozhia review {:?} ({}), Revision {rev_label}.\n",
        input.audit.review_id, input.audit.title
    );
    write_audit_metadata(&mut out, &input.audit, &[]);
    let _ = writeln!(
        out,
        "\n## Stage 0 Gate Summary\n\n- Non-doc changed files: {}\n- Changed lines: {}\n- Docs/config-only: {}\n- Max active lenses: {max_lenses}",
        input.non_doc_files, input.changed_lines, input.docs_only
    );
    if !input.bundles.is_empty() {
        out.push_str("\n## Deterministic Bundles\n\n");
        for bundle in &input.bundles {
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
            spec.lens, spec.label, spec.default_trigger
        );
    }
    if !input.candidate_skills.is_empty() {
        out.push_str("\n## Candidate Review Skills\n\n");
        for skill in &input.candidate_skills {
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
pub fn build_synthesizer_prompt(input: &SynthesizerPromptInput) -> String {
    let rev_label = revision_label(&input.audit);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Synthesize {} raw review finding(s) for krakozhia review {:?} ({}), Revision {rev_label}.\n",
        input.raw_finding_count, input.audit.review_id, input.audit.title
    );
    let extra = if input.raw_findings_path.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "- Raw findings JSON (read-only): {}",
            input.raw_findings_path
        )]
    };
    write_audit_metadata(&mut out, &input.audit, &extra);
    out.push('\n');
    out.push_str(SYNTHESIZER_RULES);
    out
}
