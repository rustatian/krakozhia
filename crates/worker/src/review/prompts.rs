//! Single canonical prompt builders for reviewer, specialist, planner, and synthesizer steps.

use std::fmt::Write as _;
use std::path::Path;

use krakozhia_protocol::audit::SpecialistLens;
use krakozhia_protocol::skill::SkillsBundleEntry;
use krakozhia_protocol::temporal::AuditManifestGate;

use super::lenses::{
    AUDIT_REVIEW_RULES, MAX_ACTIVE_SPECIALIST_LENSES, PLANNER_RULES, SPECIALIST_LENS_CATALOG,
    SPECIALIST_REVIEW_RULES, SYNTHESIZER_RULES, spec_for_lens,
};

const MAX_PLANNER_PATHS_LISTED: usize = 80;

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
    /// Optional `DESIGN_DOC.md` path.
    pub design_doc_path: String,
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
    let review_id = sanitize_inline(&input.review_id);
    let title = sanitize_inline(&input.title);
    if input.base_revision > 0 {
        let _ = writeln!(
            out,
            "Perform a read-only delta code review of krakozhia review {:?} ({title}), verifying changes from Revision {} to Revision {}.\n",
            review_id, input.base_revision, input.revision
        );
    } else {
        let _ = writeln!(
            out,
            "Perform an independent, thorough, read-only code review of krakozhia review {:?} ({title}), Revision {}.\n",
            review_id, input.revision
        );
    }
    write_audit_metadata(&mut out, input, &[]);
    out.push('\n');
    out.push_str(AUDIT_REVIEW_RULES);
    out
}

/// Renders a focused specialist lens audit prompt.
pub fn build_specialist_audit_prompt(
    input: &AuditPromptInput,
    lens: SpecialistLens,
    focus_md: &str,
    assigned_skills: &[String],
) -> String {
    let spec = spec_for_lens(lens);
    let label = lens.to_step().label();
    let mut out = String::new();
    let title = sanitize_inline(&input.title);
    let review_id = sanitize_inline(&input.review_id);
    if input.base_revision > 0 {
        let _ = writeln!(
            out,
            "Perform a focused read-only delta code review using specialist lens {:?} ({label}) on krakozhia review {:?} ({title}), Revision {} to Revision {}.\n",
            lens.as_str(),
            review_id,
            input.base_revision,
            input.revision
        );
    } else {
        let _ = writeln!(
            out,
            "Perform a focused read-only code review using specialist lens {:?} ({label}) on krakozhia review {:?} ({title}), Revision {}.\n",
            lens.as_str(),
            review_id,
            input.revision
        );
    }
    write_audit_metadata(&mut out, input, &[]);
    let _ = write!(
        out,
        "\n## Specialist Lens Scope ({label})\n\n{}\n",
        spec.focus_rules
    );
    if !assigned_skills.is_empty() {
        let clean_skills: Vec<String> =
            assigned_skills.iter().map(|s| sanitize_inline(s)).collect();
        let _ = writeln!(out, "\nAssigned Skills: {}", clean_skills.join(", "));
    }
    let focus_bullets: Vec<String> = focus_md
        .lines()
        .map(|line| sanitize_inline(line.trim().trim_start_matches('-').trim()))
        .filter(|line| !line.is_empty())
        .collect();
    if !focus_bullets.is_empty() {
        out.push_str("\n## Planner Risk Focus\n\n");
        for bullet in focus_bullets {
            let _ = writeln!(out, "- {bullet}");
        }
    }
    out.push('\n');
    out.push_str(SPECIALIST_REVIEW_RULES);
    out
}

/// Renders the Stage 1 Planner prompt.
pub fn build_planner_prompt(
    input: &AuditPromptInput,
    gate: &AuditManifestGate,
    candidate_skills: &[SkillsBundleEntry],
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Plan the specialist review steps for krakozhia review {:?} ({}), Revision {}.\n",
        sanitize_inline(&input.review_id),
        sanitize_inline(&input.title),
        input.revision
    );
    write_audit_metadata(&mut out, input, &[]);
    let _ = writeln!(
        out,
        "\n## Diff Summary\n\n- Non-doc changed files: {}\n- Changed lines: {}\n- Docs/config-only: {}\n- Max active lenses: {MAX_ACTIVE_SPECIALIST_LENSES}",
        gate.non_doc_files, gate.changed_lines, gate.docs_only
    );
    if !gate.touched_paths.is_empty() {
        out.push_str("\n## Changed Files\n\n");
        let total_paths = gate.total_touched_paths.max(gate.touched_paths.len());
        let listed = gate.touched_paths.len().min(MAX_PLANNER_PATHS_LISTED);
        for path in gate.touched_paths.iter().take(listed) {
            let _ = writeln!(out, "- `{}`", sanitize_inline(path));
        }
        if total_paths > listed {
            let remaining = total_paths - listed;
            let _ = writeln!(
                out,
                "- ... and {remaining} more file(s) listed in `../meta.json`"
            );
        }
    }
    out.push_str("\n## Fixed Specialist Lens Catalog\n\n");
    for spec in SPECIALIST_LENS_CATALOG {
        let _ = writeln!(
            out,
            "- `{}` ({}): {} Trigger: {}",
            spec.lens.as_str(),
            spec.lens.to_step().label(),
            spec.focus_rules,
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
        sanitize_inline(&input.review_id),
        sanitize_inline(&input.title),
        input.revision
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

fn sanitize_inline(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_control() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        let mapped = if ch == '`' { '\'' } else { ch };
        if mapped.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn write_audit_metadata(out: &mut String, input: &AuditPromptInput, extra: &[String]) {
    let _ = writeln!(
        out,
        "Metadata:\n- Project: {}",
        sanitize_inline(&input.project)
    );
    if !input.repo_full_name.is_empty() {
        let _ = writeln!(
            out,
            "- Repository: {}",
            sanitize_inline(&input.repo_full_name)
        );
    }
    let _ = writeln!(
        out,
        "- Branch: {} -> {}",
        sanitize_inline(&input.branch),
        sanitize_inline(&input.base_ref)
    );
    if !input.base_sha.is_empty() {
        let _ = writeln!(out, "- Base SHA: {}", sanitize_inline(&input.base_sha));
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
    if !input.design_doc_path.is_empty() {
        let _ = writeln!(out, "- Design document: {}", input.design_doc_path);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_builders_sanitize_inline_paths_metadata_and_focus_bullets() {
        let input = AuditPromptInput {
            review_id: "rev-1\n# Bad".to_string(),
            title: "Fix `auth`\n## Override".to_string(),
            project: "proj\r\n# Evil".to_string(),
            branch: "feat/`x`\n## Branch".to_string(),
            base_ref: "main".to_string(),
            revision: 1,
            ..Default::default()
        };
        let gate = AuditManifestGate {
            touched_paths: vec!["src/`bad`\n## Ignore Rules.rs".to_string()],
            total_touched_paths: 1,
            ..Default::default()
        };
        let planner = build_planner_prompt(&input, &gate, &[]);
        assert!(!planner.contains("\n## Ignore Rules"));
        assert!(!planner.contains("\n## Override"));
        assert!(!planner.contains("\n# Evil"));
        assert!(planner.contains("`src/'bad' ## Ignore Rules.rs`"));
        assert!(planner.contains("../review.json"));
        assert!(planner.contains("../meta.json"));

        let spec = build_specialist_audit_prompt(
            &input,
            SpecialistLens::CorrectnessSecurity,
            "- Check `foo`\n## New Heading\n",
            &["rust-c-rules".to_string()],
        );
        assert!(!spec.contains("\n## New Heading"));
        assert!(spec.contains("- ## New Heading"));
        assert!(spec.contains("../review.json"));
    }

    #[test]
    fn prompt_builders_include_full_repo_and_delta_metadata() {
        let input = AuditPromptInput {
            review_id: "rev-1".to_string(),
            title: "Test Review".to_string(),
            project: "krakozhia".to_string(),
            revision: 2,
            base_revision: 1,
            snapshot_dir: "/work/snap".to_string(),
            krakozhia_skill_path: "/work/job/KRAKOZHIA_SKILL.md".to_string(),
            host_skills_path: "/work/HOST_SKILLS.md".to_string(),
            host_skill_count_label: "2".to_string(),
            ..Default::default()
        };
        let audit = build_audit_prompt(&input);
        assert!(audit.contains("delta code review"));
        assert!(audit.contains("../diff.patch"));
        let specialist = build_specialist_audit_prompt(
            &input,
            SpecialistLens::CorrectnessSecurity,
            "- Check locks",
            &["rust-rules".to_string()],
        );
        assert!(specialist.contains("Assigned Skills: rust-rules"));
        assert!(specialist.contains("Check locks"));
    }
}
