//! Database-backed Review Graph orchestration callbacks invoked by server activities.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use krakozhia_api::bundles::{build_review_file_bundles, bundle_id, clean_posix_path};
use krakozhia_api::skills::is_review_lockfile;
use krakozhia_api::types::{
    AuditPlanBundle, FileChangeType, FinalizeAuditRequest, ReviewAuditMode, ReviewAuditNodeKind,
    ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus, ReviewFile, SynthesizerCluster,
    SynthesizerDismissal, SynthesizerOutput, UpdateAuditRunStatusRequest,
};

use super::activities::{
    AnchorValidationResult, ApplyAuditPlanInput, ApplyAuditSynthesisInput, FinalizeAuditInput,
    FinalizeAuditOutput, PlanAuditGateInput, SkipSynthesizerInput, ValidateAnchorsInput,
};
use super::graph::{
    AuditGateResult, AuditSkillCandidate, EFFORT_HIGH, MODEL_GEMINI_NEON_HIGH,
    NODE_KEY_AGY_GENERAL, NODE_KEY_CODEX_FULL, NODE_KEY_GATE, NODE_KEY_PLANNER,
    NODE_KEY_SYNTHESIZER, REVIEWER_AGY, REVIEWER_CODEX, agy_general_node_spec, build_graph_edges,
    classify_diff, is_doc_or_config_path, lookup_specialist_lens, myers_edit_distance_capped,
    specialist_node_spec,
};
use crate::events::{AuditEventPublisher, AuditPublisher as _, audit_event, audit_status_label};
use crate::store::anchors::verify_finding_anchor;
use crate::store::audits::AuditRunSeed;
use crate::store::skills::SkillFilter;
use crate::store::{Store, StoreError, infer_review_language, normalize_language};

/// Service executing deterministic Review Graph state transitions against PostgreSQL.
#[derive(Clone)]
pub struct ReviewGraphService {
    store: Store,
    publisher: AuditEventPublisher,
}

impl ReviewGraphService {
    /// Creates a new Review Graph service backed by `store` and `publisher`.
    pub fn new(store: Store, publisher: AuditEventPublisher) -> Self {
        Self { store, publisher }
    }

    /// Executes Stage 0 diff gating, records initial graph state, and returns bundles and skills.
    pub async fn plan_audit_gate(
        &self,
        input: PlanAuditGateInput,
    ) -> Result<AuditGateResult, StoreError> {
        let rev_detail = self
            .store
            .get_review(&input.review_id, Some(input.revision), true)
            .await?;
        let audit_detail = self
            .store
            .get_audit_detail(&input.review_id, &input.audit_id)
            .await?;

        let is_delta = input.mode == ReviewAuditMode::Delta
            && input.base_revision > 0
            && input.base_revision != input.revision;
        let base_detail = if is_delta {
            match self
                .store
                .get_review(&input.review_id, Some(input.base_revision), true)
                .await
            {
                Ok(detail) => Some(detail),
                Err(StoreError::NotFound(_)) => None,
                Err(err) => return Err(err),
            }
        } else {
            None
        };
        let base_map: Option<HashMap<String, &ReviewFile>> = base_detail.as_ref().map(|detail| {
            detail
                .files
                .iter()
                .map(|file| (clean_posix_path(&file.path), file))
                .collect()
        });

        let bundled = build_review_file_bundles(&rev_detail.files);
        let mut gate_bundles = Vec::with_capacity(bundled.bundles.len());
        let mut seen_current = HashSet::with_capacity(rev_detail.files.len());
        let mut touched_paths_set = BTreeSet::new();
        let mut delta_files = Vec::new();
        let mut non_doc_files = 0usize;
        let mut changed_lines = 0usize;

        for bundle in &bundled.bundles {
            let mut file_paths = Vec::with_capacity(bundle.files.len());
            for file in &bundle.files {
                let clean = clean_posix_path(&file.path);
                seen_current.insert(clean.clone());
                file_paths.push(file.path.clone());
                if is_skipped_for_gate(file, &clean) {
                    continue;
                }
                if let Some(base_files) = &base_map {
                    if let Some(base_file) = base_files.get(&clean) {
                        if !file_changed_from_base(file, base_file) {
                            continue;
                        }
                        changed_lines += myers_edit_distance_capped(
                            &base_file.after_content,
                            &file.after_content,
                        );
                    } else {
                        changed_lines += file_line_churn(file);
                    }
                    touched_paths_set.insert(file.path.clone());
                    delta_files.push(file);
                    if !is_doc_or_config_path(&file.path) {
                        non_doc_files += 1;
                    }
                    continue;
                }
                touched_paths_set.insert(file.path.clone());
                if !is_doc_or_config_path(&file.path) {
                    non_doc_files += 1;
                }
                changed_lines += file_line_churn(file);
            }
            gate_bundles.push(AuditPlanBundle {
                id: bundle_id(bundle.index),
                name: bundle.name.clone(),
                files: file_paths,
                added_lines: bundle.added_lines,
                deleted_lines: bundle.deleted_lines,
            });
        }

        if let Some(base_files) = &base_map {
            for (clean, base_file) in base_files {
                if seen_current.contains(clean) || is_skipped_for_gate(base_file, clean) {
                    continue;
                }
                touched_paths_set.insert(base_file.path.clone());
                delta_files.push(*base_file);
                if !is_doc_or_config_path(&base_file.path) {
                    non_doc_files += 1;
                }
                changed_lines += file_line_churn(base_file);
            }
        }

        let touched_paths: Vec<String> = touched_paths_set.into_iter().collect();
        let lang_files: Vec<&ReviewFile> = if base_map.is_some() {
            delta_files
        } else {
            rev_detail.files.iter().collect()
        };
        let languages = collect_languages(&lang_files);

        let skill_filter = SkillFilter {
            project: Some(rev_detail.review.project.clone()),
            include_general: true,
            include_language_agnostic: !touched_paths.is_empty() && !languages.is_empty(),
            language_agnostic_only: touched_paths.is_empty() || languages.is_empty(),
            languages: if touched_paths.is_empty() {
                Vec::new()
            } else {
                languages.clone()
            },
            file_paths: touched_paths.clone(),
            lens: None,
            include_disabled: false,
        };
        let skills = self.store.list_skills(&skill_filter).await?;
        let candidate_skills = skills
            .into_iter()
            .map(|sk| AuditSkillCandidate {
                name: sk.name,
                description: sk.description,
                languages: sk.languages,
                path_patterns: sk.path_patterns,
                lenses: sk.lenses,
            })
            .collect();

        let class = classify_diff(non_doc_files, changed_lines, touched_paths.len());
        let gate = AuditGateResult {
            non_doc_files: i32::try_from(non_doc_files).unwrap_or(i32::MAX),
            changed_lines: i32::try_from(changed_lines).unwrap_or(i32::MAX),
            docs_only: class.docs_only,
            tiny_diff: class.tiny_diff,
            bundles: gate_bundles,
            candidate_skills,
            touched_paths,
            languages,
            impact_md_present: !rev_detail.revision.impact_md.trim().is_empty(),
        };

        let included = audit_includes_reviewers(&audit_detail.runs);
        let mut seeds = vec![AuditRunSeed {
            node_key: NODE_KEY_GATE.to_string(),
            reviewer: REVIEWER_AGY.to_string(),
            node_kind: ReviewAuditNodeKind::Gate,
            label: "Gate".to_string(),
            status: ReviewAuditRunStatus::Completed,
            ..Default::default()
        }];
        if included.agy {
            if class.tiny_diff {
                let general = agy_general_node_spec();
                seeds.push(AuditRunSeed {
                    node_key: NODE_KEY_PLANNER.to_string(),
                    reviewer: REVIEWER_AGY.to_string(),
                    node_kind: ReviewAuditNodeKind::Planner,
                    label: "Planner".to_string(),
                    status: ReviewAuditRunStatus::Skipped,
                    model: MODEL_GEMINI_NEON_HIGH.to_string(),
                    reasoning_effort: EFFORT_HIGH.to_string(),
                    skip_reason: "tiny-diff fast path".to_string(),
                    ..Default::default()
                });
                seeds.push(AuditRunSeed {
                    node_key: general.node_key,
                    reviewer: REVIEWER_AGY.to_string(),
                    node_kind: ReviewAuditNodeKind::Reviewer,
                    label: general.label,
                    status: ReviewAuditRunStatus::Queued,
                    model: general.model,
                    reasoning_effort: general.reasoning_effort,
                    ..Default::default()
                });
            } else {
                seeds.push(AuditRunSeed {
                    node_key: NODE_KEY_PLANNER.to_string(),
                    reviewer: REVIEWER_AGY.to_string(),
                    node_kind: ReviewAuditNodeKind::Planner,
                    label: "Planner".to_string(),
                    status: ReviewAuditRunStatus::Running,
                    model: MODEL_GEMINI_NEON_HIGH.to_string(),
                    reasoning_effort: EFFORT_HIGH.to_string(),
                    ..Default::default()
                });
            }
        }

        let edges = build_graph_edges(class.tiny_diff, included.codex, included.agy, &[], &[]);
        let detail = self
            .store
            .upsert_audit_gate(&input.review_id, &input.audit_id, &seeds, &edges)
            .await?;
        if detail.audit.status != ReviewAuditStatus::Cancelled {
            self.publisher
                .publish_audit_detail_updated(detail, "")
                .await;
        }

        Ok(gate)
    }

    /// Persists the validated or fallback planner output and graph edges.
    pub async fn apply_audit_plan(&self, input: ApplyAuditPlanInput) -> Result<(), StoreError> {
        let audit_detail = self
            .store
            .get_audit_detail(&input.review_id, &input.audit_id)
            .await?;
        let included = audit_includes_reviewers(&audit_detail.runs);

        let mut seeds = Vec::new();
        if included.agy {
            if input.gate.tiny_diff {
                let general = agy_general_node_spec();
                seeds.push(AuditRunSeed {
                    node_key: general.node_key,
                    reviewer: REVIEWER_AGY.to_string(),
                    node_kind: ReviewAuditNodeKind::Reviewer,
                    label: general.label,
                    status: ReviewAuditRunStatus::Queued,
                    model: general.model,
                    reasoning_effort: general.reasoning_effort,
                    ..Default::default()
                });
            } else {
                seeds.push(AuditRunSeed {
                    node_key: NODE_KEY_PLANNER.to_string(),
                    reviewer: REVIEWER_AGY.to_string(),
                    node_kind: ReviewAuditNodeKind::Planner,
                    label: "Planner".to_string(),
                    status: ReviewAuditRunStatus::Completed,
                    model: MODEL_GEMINI_NEON_HIGH.to_string(),
                    reasoning_effort: EFFORT_HIGH.to_string(),
                    ..Default::default()
                });
                for sel in &input.plan.selected {
                    let spec = specialist_node_spec(sel);
                    seeds.push(AuditRunSeed {
                        node_key: spec.node_key,
                        reviewer: REVIEWER_AGY.to_string(),
                        node_kind: ReviewAuditNodeKind::Specialist,
                        label: spec.label,
                        status: ReviewAuditRunStatus::Queued,
                        model: spec.model,
                        reasoning_effort: spec.reasoning_effort,
                        focus_md: spec.focus_md,
                        target_bundles: spec.target_bundles,
                        assigned_skills: spec.assigned_skills,
                        ..Default::default()
                    });
                }
                for sk in &input.plan.skipped {
                    let spec = lookup_specialist_lens(&sk.lens);
                    let node_key = if !sk.node_key.is_empty() {
                        sk.node_key.clone()
                    } else if let Some(s) = spec {
                        s.node_key.to_string()
                    } else {
                        format!("agy:{}", sk.lens)
                    };
                    let label = spec.map_or(sk.lens.as_str(), |s| s.label).to_string();
                    let reason = sk.reason.trim();
                    seeds.push(AuditRunSeed {
                        node_key,
                        reviewer: REVIEWER_AGY.to_string(),
                        node_kind: ReviewAuditNodeKind::Specialist,
                        label,
                        status: ReviewAuditRunStatus::Skipped,
                        skip_reason: if reason.is_empty() {
                            "not selected by planner".to_string()
                        } else {
                            reason.to_string()
                        },
                        ..Default::default()
                    });
                }
            }
        }

        let edges = build_graph_edges(
            input.gate.tiny_diff,
            included.codex,
            included.agy,
            &input.plan.selected,
            &input.plan.skipped,
        );
        let mut detail = self
            .store
            .apply_audit_plan(
                &input.review_id,
                &input.audit_id,
                &seeds,
                &edges,
                Some(&input.plan),
            )
            .await?;

        if detail.audit.status == ReviewAuditStatus::Cancelled {
            return Ok(());
        }
        if !input.gate.tiny_diff && included.agy {
            let stage_message = if input.planner_error.is_empty() {
                "Planned"
            } else {
                "Fallback plan applied"
            };
            let planner_run = self
                .store
                .update_audit_run_status(
                    &input.review_id,
                    &input.audit_id,
                    NODE_KEY_PLANNER,
                    &UpdateAuditRunStatusRequest {
                        status: Some(ReviewAuditRunStatus::Completed),
                        stage_message: stage_message.to_string(),
                        session_id: input.planner_session_id,
                        error_message: input.planner_error,
                        ..Default::default()
                    },
                )
                .await?;
            if let Some(existing) = detail
                .runs
                .iter_mut()
                .find(|r| r.node_key == NODE_KEY_PLANNER)
            {
                *existing = planner_run;
            } else {
                detail.runs.push(planner_run);
            }
        }
        self.publisher
            .publish_audit_detail_updated(detail, "")
            .await;

        Ok(())
    }

    /// Validates raw finding anchors using `store::anchors::verify_finding_anchor`.
    pub async fn validate_audit_anchors(
        &self,
        input: ValidateAnchorsInput,
    ) -> Result<AnchorValidationResult, StoreError> {
        let audit_detail = self
            .store
            .get_audit_detail(&input.review_id, &input.audit_id)
            .await?;
        if audit_detail.findings.is_empty() {
            return Ok(AnchorValidationResult::default());
        }
        let revision = if input.revision > 0 {
            input.revision
        } else {
            audit_detail.audit.revision
        };
        let rev_detail = self
            .store
            .get_review(&input.review_id, Some(revision), true)
            .await?;

        let mut verdicts = Vec::new();
        let mut verified_count = 0i32;
        let mut unverified_count = 0i32;

        for finding in &audit_detail.findings {
            let verified = match finding.anchor_verified {
                Some(existing) => existing,
                None => {
                    let ok = verify_finding_anchor(
                        &finding.file_path,
                        finding.side,
                        finding.start_line,
                        finding.end_line,
                        &finding.code_snippet,
                        &rev_detail.files,
                    );
                    verdicts.push((finding.id, ok));
                    ok
                }
            };
            if verified {
                verified_count += 1;
            } else {
                unverified_count += 1;
            }
        }

        if !verdicts.is_empty()
            && let Some(status) = self
                .store
                .set_finding_anchor_verifications(&input.review_id, &input.audit_id, &verdicts)
                .await?
        {
            self.publisher
                .publish_audit_event(
                    audit_event(
                        "audit.updated",
                        &input.review_id,
                        revision,
                        &input.audit_id,
                        audit_status_label(status),
                        0,
                    ),
                    None,
                    true,
                    "",
                )
                .await;
        }

        Ok(AnchorValidationResult {
            total_findings: i32::try_from(audit_detail.findings.len()).unwrap_or(i32::MAX),
            verified_count,
            unverified_count,
        })
    }

    /// Sanitizes and persists Stage 2 duplicate clusters and auto-dismissals.
    pub async fn apply_audit_synthesis(
        &self,
        input: ApplyAuditSynthesisInput,
    ) -> Result<(), StoreError> {
        let audit_detail = self
            .store
            .get_audit_detail(&input.review_id, &input.audit_id)
            .await?;
        let valid_ids: HashSet<i64> = audit_detail.findings.iter().map(|f| f.id).collect();
        let sanitized = sanitize_synthesis_output(&input.output, &valid_ids);

        if sanitized.dropped_count > 0 && input.output.failed_message.trim().is_empty() {
            tracing::warn!(
                review_id = %input.review_id,
                audit_id = %input.audit_id,
                dropped_count = sanitized.dropped_count,
                "dropped invalid finding IDs from synthesis output"
            );
        }

        let (result, synthesizer_failed) = match self
            .store
            .apply_audit_synthesis(
                &input.review_id,
                &input.audit_id,
                NODE_KEY_SYNTHESIZER,
                &sanitized.output,
            )
            .await
        {
            Ok(result) => (result, !input.output.failed_message.trim().is_empty()),
            Err(StoreError::InvalidArgument(err))
                if input.output.failed_message.trim().is_empty() =>
            {
                tracing::warn!(
                    review_id = %input.review_id,
                    audit_id = %input.audit_id,
                    error = %err,
                    "synthesis output rejected; marking synthesizer failed and preserving raw findings"
                );
                let fallback = SynthesizerOutput {
                    session_id: input.output.session_id,
                    failed_message: err,
                    ..Default::default()
                };
                let result = self
                    .store
                    .apply_audit_synthesis(
                        &input.review_id,
                        &input.audit_id,
                        NODE_KEY_SYNTHESIZER,
                        &fallback,
                    )
                    .await?;
                (result, true)
            }
            Err(err) => return Err(err),
        };
        if result.changed && result.detail.audit.status != ReviewAuditStatus::Cancelled {
            let activity_text = if synthesizer_failed {
                format!(
                    "audit rev {} - synthesizer failed",
                    result.detail.audit.revision
                )
            } else {
                String::new()
            };
            self.publisher
                .publish_audit_detail_updated(result.detail, &activity_text)
                .await;
        }
        Ok(())
    }

    /// Marks the synthesizer node skipped with a reason.
    pub async fn skip_audit_synthesizer(
        &self,
        input: SkipSynthesizerInput,
    ) -> Result<(), StoreError> {
        let reason = if input.reason.trim().is_empty() {
            "no raw findings"
        } else {
            input.reason.trim()
        };
        let res = self
            .store
            .skip_audit_synthesizer(
                &input.review_id,
                &input.audit_id,
                NODE_KEY_SYNTHESIZER,
                reason,
            )
            .await?;
        if res.changed && res.detail.audit.status != ReviewAuditStatus::Cancelled {
            self.publisher
                .publish_audit_detail_updated(res.detail, "")
                .await;
        }
        Ok(())
    }

    /// Reconciles failed reviewers and finalizes the audit status.
    pub async fn finalize_audit(
        &self,
        input: FinalizeAuditInput,
    ) -> Result<FinalizeAuditOutput, StoreError> {
        let res = self
            .store
            .finalize_audit(
                &input.review_id,
                &input.audit_id,
                &FinalizeAuditRequest {
                    failed_reviewers: input.failed_reviewers,
                },
            )
            .await?;
        let detail = if res.changed {
            self.publisher.publish_finalized_audit(res.detail).await
        } else {
            res.detail
        };

        let completed_node_sessions: BTreeMap<String, String> = detail
            .runs
            .into_iter()
            .filter(|run| {
                matches!(
                    run.node_kind,
                    ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
                ) && run.status == ReviewAuditRunStatus::Completed
                    && !run.session_id.is_empty()
            })
            .map(|run| (run.node_key, run.session_id))
            .collect();

        Ok(FinalizeAuditOutput {
            status: detail.audit.status,
            completed_node_sessions,
        })
    }
}

struct IncludedAuditReviewers {
    codex: bool,
    agy: bool,
}

fn audit_includes_reviewers(runs: &[ReviewAuditRun]) -> IncludedAuditReviewers {
    let mut codex = false;
    let mut agy = false;
    for run in runs {
        if run.node_key == NODE_KEY_CODEX_FULL || run.node_key == REVIEWER_CODEX {
            codex = true;
        } else if run.node_key == NODE_KEY_PLANNER
            || run.node_key == NODE_KEY_AGY_GENERAL
            || run.node_key == REVIEWER_AGY
            || run.node_key.starts_with("agy:")
        {
            agy = true;
        }
    }
    if !codex && !agy {
        return IncludedAuditReviewers {
            codex: true,
            agy: true,
        };
    }
    IncludedAuditReviewers { codex, agy }
}

fn is_skipped_for_gate(file: &ReviewFile, clean_path: &str) -> bool {
    file.change_type == FileChangeType::Context
        || !file.omitted_reason.trim().is_empty()
        || is_review_lockfile(clean_path)
}

fn file_changed_from_base(current: &ReviewFile, base: &ReviewFile) -> bool {
    if !current.after_sha.is_empty() || !base.after_sha.is_empty() {
        return current.after_sha != base.after_sha;
    }
    current.after_content != base.after_content || current.unified_diff != base.unified_diff
}

fn file_line_churn(file: &ReviewFile) -> usize {
    let added = usize::try_from(file.added_lines.max(0)).unwrap_or(0);
    let deleted = usize::try_from(file.deleted_lines.max(0)).unwrap_or(0);
    added.saturating_add(deleted)
}

fn collect_languages(files: &[&ReviewFile]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for file in files {
        let clean = clean_posix_path(&file.path);
        if is_skipped_for_gate(file, &clean) {
            continue;
        }
        let raw = if file.language.trim().is_empty() {
            infer_review_language(&file.path)
        } else {
            file.language.trim()
        };
        if raw.is_empty() {
            continue;
        }
        if let Ok(lang) = normalize_language(raw) {
            set.insert(lang);
        }
    }
    set.into_iter().collect()
}

struct SanitizedSynthesis {
    output: SynthesizerOutput,
    dropped_count: usize,
}

fn sanitize_synthesis_output(
    raw: &SynthesizerOutput,
    valid_ids: &HashSet<i64>,
) -> SanitizedSynthesis {
    let mut dropped_count = 0usize;
    let mut canon_roots = HashSet::new();
    let mut clusters = Vec::with_capacity(raw.clusters.len());

    for cluster in &raw.clusters {
        if !valid_ids.contains(&cluster.canonical_finding_id) {
            dropped_count += 1;
            continue;
        }
        let mut duplicate_ids = Vec::with_capacity(cluster.duplicate_ids.len());
        for &dup_id in &cluster.duplicate_ids {
            if dup_id == cluster.canonical_finding_id || !valid_ids.contains(&dup_id) {
                dropped_count += 1;
                continue;
            }
            duplicate_ids.push(dup_id);
        }
        canon_roots.insert(cluster.canonical_finding_id);
        clusters.push(SynthesizerCluster {
            canonical_finding_id: cluster.canonical_finding_id,
            duplicate_ids,
            found_by_nodes: cluster.found_by_nodes.clone(),
        });
    }

    let mut dismissals = Vec::with_capacity(raw.dismissals.len());
    for dismissal in &raw.dismissals {
        if !valid_ids.contains(&dismissal.finding_id) || canon_roots.contains(&dismissal.finding_id)
        {
            dropped_count += 1;
            continue;
        }
        dismissals.push(SynthesizerDismissal {
            finding_id: dismissal.finding_id,
            reason: dismissal.reason.clone(),
        });
    }

    SanitizedSynthesis {
        output: SynthesizerOutput {
            session_id: raw.session_id.clone(),
            summary_md: raw.summary_md.clone(),
            clusters,
            dismissals,
            failed_message: raw.failed_message.clone(),
        },
        dropped_count,
    }
}
