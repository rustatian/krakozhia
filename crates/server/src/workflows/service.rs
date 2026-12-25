//! Server-side Review Graph service bridging PostgreSQL (`krakozhia-store`) and RustFS (`krakozhia-artifacts`).

use std::collections::{BTreeMap, HashSet};

use krakozhia_artifacts::{
    ArtifactError, ArtifactKey, ArtifactStore, pack_review_snapshot_tar_zst_async,
};
use krakozhia_protocol::audit::{
    AuditPlan, ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditPromptPhase, ReviewAuditRunStatus,
    ReviewAuditStatus, SynthesizerOutput,
};
use krakozhia_protocol::review::ReviewDetail;
use krakozhia_protocol::temporal::{
    AuditManifest, AuditManifestSkill, NodeSpec, ReviewerAuditPayload, WorkerActivityOutcome,
};
use krakozhia_review_graph::{
    AuditGateResult, NODE_KEY_PLANNER, NODE_KEY_SYNTHESIZER, PlannerRunMeta,
    build_deterministic_fallback_plan, build_review_file_bundles, evaluate_gate, gate_patch,
    plan_patch, render_prior_triage_md, render_review_bundles_md, sanitize_synthesis_output,
    specialist_node_spec, validate_audit_plan,
};
use krakozhia_store::{
    CommitNodeResultParams, RecordNodeFailureParams, SkillFilter, Store, StoreError,
    verify_finding_anchor,
};

use super::activities::{
    ApplyAuditPlanInput, ApplyAuditSynthesisInput, CommitNodeResultInput, FinalizeAuditInput,
    FinalizeAuditOutput, PrepareAuditInput, PrepareAuditOutput, RecordNodeFailureInput,
    SkipSynthesizerInput, StageSynthesisInput, StageSynthesisOutput,
};
use crate::events::{AuditEventPublisher, AuditPublisher as _, audit_event, audit_status_label};

/// Orchestrates artifact staging, graph patching, finding commits, and synthesis persistence.
#[derive(Clone)]
pub struct ReviewGraphService {
    store: Store,
    artifacts: ArtifactStore,
    publisher: AuditEventPublisher,
}

impl ReviewGraphService {
    /// Creates a new service backed by `store`, `artifacts`, and `publisher`.
    pub fn new(store: Store, artifacts: ArtifactStore, publisher: AuditEventPublisher) -> Self {
        Self {
            store,
            artifacts,
            publisher,
        }
    }

    /// Evaluates Stage 0, uploads immutable snapshot/gate/manifest artifacts, and optionally patches the graph.
    pub async fn prepare_audit_artifacts(
        &self,
        input: PrepareAuditInput,
    ) -> Result<PrepareAuditOutput, StoreError> {
        self.publisher
            .hub()
            .cache_audit_review_id(&input.audit_id, &input.review_id);
        let rev_detail = self
            .store
            .get_review(&input.review_id, Some(input.revision), true)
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
        let prior_triage_md = if is_delta {
            self.store
                .get_latest_audit(&input.review_id, Some(input.base_revision))
                .await?
                .map(|prior| render_prior_triage_md(&prior))
                .unwrap_or_default()
        } else {
            String::new()
        };

        let bundled = build_review_file_bundles(&rev_detail.files);
        let bundles_md = render_review_bundles_md(&bundled.bundles, &bundled.skipped);
        let mut gate = evaluate_gate(
            &rev_detail.files,
            base_detail.as_ref().map(|d| d.files.as_slice()),
            &[],
            !rev_detail.revision.impact_md.trim().is_empty(),
        );
        let skill_filter = SkillFilter {
            project: Some(rev_detail.review.project.clone()),
            include_general: true,
            include_language_agnostic: !gate.touched_paths.is_empty() && !gate.languages.is_empty(),
            language_agnostic_only: gate.touched_paths.is_empty() || gate.languages.is_empty(),
            languages: if gate.touched_paths.is_empty() {
                Vec::new()
            } else {
                gate.languages.clone()
            },
            file_paths: gate.touched_paths.clone(),
            lens: None,
            include_disabled: false,
        };
        let stored_skills = self.store.list_stored_skills(&skill_filter).await?;
        gate.candidate_skills = stored_skills
            .iter()
            .map(|entry| krakozhia_review_graph::AuditSkillCandidate {
                name: entry.summary.name.clone(),
                description: entry.summary.description.clone(),
                languages: entry.summary.languages.clone(),
                path_patterns: entry.summary.path_patterns.clone(),
                lenses: entry.summary.lenses.clone(),
            })
            .collect();

        let snapshot_key = self
            .ensure_revision_snapshot(&rev_detail, &bundles_md)
            .await?;
        let base_snapshot_key = match base_detail.as_ref() {
            Some(base) => {
                let base_bundles = build_review_file_bundles(&base.files);
                let base_bundles_md =
                    render_review_bundles_md(&base_bundles.bundles, &base_bundles.skipped);
                Some(
                    self.ensure_revision_snapshot(base, &base_bundles_md)
                        .await?,
                )
            }
            None => None,
        };

        let gate_key = ArtifactKey::audit_gate(&input.audit_id).map_err(artifact_err)?;
        self.artifacts
            .put_json(&gate_key, &gate)
            .await
            .map_err(artifact_err)?;

        let manifest_skills = stored_skills
            .into_iter()
            .map(|entry| AuditManifestSkill {
                name: entry.summary.name,
                description: entry.summary.description,
                content_hash: entry.summary.content_hash,
                artifact_key: entry.artifact_key,
                overlay_md: entry.summary.overlay_md,
                path_patterns: entry.summary.path_patterns,
                lenses: entry.summary.lenses,
            })
            .collect();
        let manifest = AuditManifest {
            review_id: rev_detail.review.id.clone(),
            audit_id: input.audit_id.clone(),
            title: rev_detail.review.title.clone(),
            project: rev_detail.review.project.clone(),
            repo_full_name: rev_detail.review.repo_full_name.clone(),
            branch: rev_detail.review.branch.clone(),
            base_ref: rev_detail.review.base_ref.clone(),
            base_sha: rev_detail.revision.base_sha.clone(),
            revision: rev_detail.revision.revision,
            mode: input.mode,
            base_revision: input.base_revision,
            snapshot_key,
            base_snapshot_key,
            has_design_doc: !rev_detail.review.design_doc_md.trim().is_empty(),
            has_impact_md: !rev_detail.revision.impact_md.trim().is_empty(),
            bundle_count: bundled.bundles.len(),
            prior_triage_md,
            bundles_md,
            skills: manifest_skills,
        };
        let manifest_key = ArtifactKey::audit_manifest(&input.audit_id).map_err(artifact_err)?;
        self.artifacts
            .put_json(&manifest_key, &manifest)
            .await
            .map_err(artifact_err)?;

        if input.apply_gate_patch {
            let patch = gate_patch(input.reviewer_scope, &gate);
            let res = self
                .store
                .apply_graph_patch(
                    &input.review_id,
                    &input.audit_id,
                    &patch.upsert_runs,
                    &patch.edges,
                    None,
                )
                .await?;
            if res.changed && res.detail.audit.status != ReviewAuditStatus::Cancelled {
                self.publisher
                    .publish_audit_detail_updated(res.detail, "")
                    .await;
            }
        }

        Ok(PrepareAuditOutput {
            manifest_key: manifest_key.to_string(),
            gate_key: gate_key.to_string(),
            tiny_diff: gate.tiny_diff,
        })
    }

    /// Loads planner output from RustFS (or falls back deterministically) and patches the graph.
    pub async fn apply_audit_plan(
        &self,
        input: ApplyAuditPlanInput,
    ) -> Result<Vec<NodeSpec>, StoreError> {
        let gate_key = ArtifactKey::parse(&input.gate_key).map_err(artifact_err)?;
        let gate: AuditGateResult = self
            .artifacts
            .get_json(&gate_key)
            .await
            .map_err(artifact_err)?;

        let (plan, meta, prompt_key) = match input.planner_outcome {
            WorkerActivityOutcome::Succeeded {
                output_key,
                prompt_key,
                session_id,
            } => {
                let out_key = ArtifactKey::parse(&output_key).map_err(artifact_err)?;
                let raw_plan: AuditPlan = self
                    .artifacts
                    .get_json(&out_key)
                    .await
                    .map_err(artifact_err)?;
                match validate_audit_plan(&raw_plan, &gate) {
                    Ok(valid) => (
                        valid,
                        PlannerRunMeta {
                            session_id,
                            stage_message: "Planned".to_string(),
                            error_message: String::new(),
                        },
                        prompt_key,
                    ),
                    Err(err) => (
                        build_deterministic_fallback_plan(&gate, &err),
                        PlannerRunMeta {
                            session_id,
                            stage_message: "Fallback plan applied".to_string(),
                            error_message: err,
                        },
                        prompt_key,
                    ),
                }
            }
            WorkerActivityOutcome::TerminalFailure {
                error,
                prompt_key,
                session_id,
            } => (
                build_deterministic_fallback_plan(&gate, &error),
                PlannerRunMeta {
                    session_id,
                    stage_message: "Fallback plan applied".to_string(),
                    error_message: error,
                },
                prompt_key,
            ),
        };

        let patch = plan_patch(input.reviewer_scope, &plan, &meta);
        let opt_prompt_key = (!prompt_key.trim().is_empty()).then_some(prompt_key.as_str());
        let res = self
            .store
            .apply_graph_patch(
                &input.review_id,
                &input.audit_id,
                &patch.upsert_runs,
                &patch.edges,
                opt_prompt_key,
            )
            .await?;
        self.publisher
            .hub()
            .clear_node_progress(&input.audit_id, NODE_KEY_PLANNER);
        if res.changed && res.detail.audit.status != ReviewAuditStatus::Cancelled {
            self.publisher
                .publish_audit_detail_updated(res.detail, "")
                .await;
        }
        Ok(plan.selected.iter().map(specialist_node_spec).collect())
    }

    /// Reads reviewer payload JSON from RustFS and commits findings and run state in one tx.
    pub async fn commit_node_result(&self, input: CommitNodeResultInput) -> Result<(), StoreError> {
        let out_key = ArtifactKey::parse(&input.output_key).map_err(artifact_err)?;
        let payload: ReviewerAuditPayload = self
            .artifacts
            .get_json(&out_key)
            .await
            .map_err(artifact_err)?;
        let res = self
            .store
            .commit_node_result(&CommitNodeResultParams {
                review_id: input.review_id,
                audit_id: input.audit_id.clone(),
                revision: input.revision,
                node_key: input.node_key.clone(),
                reviewer: input.reviewer,
                session_id: input.session_id,
                summary_md: payload.summary_md,
                findings: payload.findings,
                prompt_key: input.prompt_key,
            })
            .await?;
        self.publisher
            .hub()
            .clear_node_progress(&input.audit_id, &input.node_key);
        if res.changed && res.detail.audit.status != ReviewAuditStatus::Cancelled {
            self.publisher
                .publish_audit_detail_updated(res.detail, "")
                .await;
        }
        Ok(())
    }

    /// Records a terminal node failure while preserving session ID and prompt archive key.
    pub async fn record_node_failure(
        &self,
        input: RecordNodeFailureInput,
    ) -> Result<(), StoreError> {
        let phase = match input.node_key.as_str() {
            NODE_KEY_PLANNER => ReviewAuditPromptPhase::Planner,
            NODE_KEY_SYNTHESIZER => ReviewAuditPromptPhase::Synthesizer,
            _ => ReviewAuditPromptPhase::Pass1,
        };
        let res = self
            .store
            .record_node_failure(&RecordNodeFailureParams {
                review_id: input.review_id,
                audit_id: input.audit_id.clone(),
                node_key: input.node_key.clone(),
                reviewer: input.reviewer,
                phase,
                error: input.error,
                session_id: input.session_id,
                prompt_key: input.prompt_key,
            })
            .await?;
        self.publisher
            .hub()
            .clear_node_progress(&input.audit_id, &input.node_key);
        if res.changed && res.detail.audit.status != ReviewAuditStatus::Cancelled {
            let activity = format!(
                "audit rev {} - {} failed",
                res.detail.audit.revision, input.node_key
            );
            self.publisher
                .publish_audit_detail_updated(res.detail, &activity)
                .await;
        }
        Ok(())
    }

    /// Verifies unverified finding anchors via batched `UNNEST` and stages `raw_findings.json`.
    pub async fn validate_anchors_and_stage_synthesis(
        &self,
        input: StageSynthesisInput,
    ) -> Result<StageSynthesisOutput, StoreError> {
        let audit_detail = self
            .store
            .get_audit_detail(&input.review_id, &input.audit_id)
            .await?;
        if audit_detail.findings.is_empty() {
            return Ok(StageSynthesisOutput::default());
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
        for finding in &audit_detail.findings {
            if finding.anchor_verified.is_some() {
                continue;
            }
            let ok = verify_finding_anchor(
                &finding.file_path,
                finding.side,
                finding.start_line,
                finding.end_line,
                &finding.code_snippet,
                &rev_detail.files,
            );
            verdicts.push((finding.id, ok));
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

        let raw_findings_key =
            ArtifactKey::audit_raw_findings(&input.audit_id).map_err(artifact_err)?;
        let fresh = self
            .store
            .get_audit_detail(&input.review_id, &input.audit_id)
            .await?;
        let count = fresh.findings.len();
        self.artifacts
            .put_json(&raw_findings_key, &fresh.findings)
            .await
            .map_err(artifact_err)?;
        Ok(StageSynthesisOutput {
            raw_finding_count: count,
            raw_findings_key: raw_findings_key.to_string(),
        })
    }

    /// Sanitizes and applies Stage 2 synthesis output from RustFS.
    pub async fn apply_audit_synthesis(
        &self,
        input: ApplyAuditSynthesisInput,
    ) -> Result<(), StoreError> {
        let audit_detail = self
            .store
            .get_audit_detail(&input.review_id, &input.audit_id)
            .await?;
        let valid_ids: HashSet<i64> = audit_detail.findings.iter().map(|f| f.id).collect();
        let (output, session_id, prompt_key) = match input.synth_outcome {
            WorkerActivityOutcome::Succeeded {
                output_key,
                prompt_key,
                session_id,
            } => {
                let out_key = ArtifactKey::parse(&output_key).map_err(artifact_err)?;
                let raw: SynthesizerOutput = self
                    .artifacts
                    .get_json(&out_key)
                    .await
                    .map_err(artifact_err)?;
                let sanitized = sanitize_synthesis_output(&raw, &valid_ids);
                if sanitized.dropped_count > 0 && raw.failed_message.trim().is_empty() {
                    tracing::warn!(
                        audit_id = %input.audit_id,
                        dropped = sanitized.dropped_count,
                        "dropped invalid finding IDs from synthesis output"
                    );
                }
                (sanitized.output, session_id, prompt_key)
            }
            WorkerActivityOutcome::TerminalFailure {
                error,
                prompt_key,
                session_id,
            } => (
                SynthesizerOutput {
                    failed_message: error,
                    ..Default::default()
                },
                session_id,
                prompt_key,
            ),
        };
        let failed = !output.failed_message.trim().is_empty();
        let res = self
            .store
            .apply_audit_synthesis(
                &input.review_id,
                &input.audit_id,
                NODE_KEY_SYNTHESIZER,
                &output,
                &session_id,
                &prompt_key,
            )
            .await?;
        self.publisher
            .hub()
            .clear_node_progress(&input.audit_id, NODE_KEY_SYNTHESIZER);
        if res.changed && res.detail.audit.status != ReviewAuditStatus::Cancelled {
            let activity = if failed {
                format!(
                    "audit rev {} - synthesizer failed",
                    res.detail.audit.revision
                )
            } else {
                String::new()
            };
            self.publisher
                .publish_audit_detail_updated(res.detail, &activity)
                .await;
        }
        Ok(())
    }

    /// Marks the synthesizer node skipped idempotently.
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
        self.publisher
            .hub()
            .clear_node_progress(&input.audit_id, NODE_KEY_SYNTHESIZER);
        if res.changed && res.detail.audit.status != ReviewAuditStatus::Cancelled {
            self.publisher
                .publish_audit_detail_updated(res.detail, "")
                .await;
        }
        Ok(())
    }

    /// Reconciles failed reviewers and finalizes audit status idempotently.
    pub async fn finalize_audit(
        &self,
        input: FinalizeAuditInput,
    ) -> Result<FinalizeAuditOutput, StoreError> {
        let res = self
            .store
            .finalize_audit(&input.review_id, &input.audit_id, &input.failed_reviewers)
            .await?;
        let detail = if res.changed {
            self.publisher.publish_finalized_audit(res.detail).await
        } else {
            if res.detail.audit.status.is_terminal() {
                self.publisher.hub().clear_audit_progress(&input.audit_id);
            }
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

    async fn ensure_revision_snapshot(
        &self,
        detail: &ReviewDetail,
        bundles_md: &str,
    ) -> Result<String, StoreError> {
        let key = ArtifactKey::revision_snapshot(&detail.review.id, detail.revision.revision)
            .map_err(artifact_err)?;
        if self.artifacts.head(&key).await.map_err(artifact_err)? {
            return Ok(key.to_string());
        }
        let packed = pack_review_snapshot_tar_zst_async(
            detail.clone(),
            detail.review.design_doc_md.clone(),
            bundles_md.to_string(),
            detail.revision.impact_md.clone(),
        )
        .await
        .map_err(artifact_err)?;
        self.artifacts
            .put_bytes(&key, packed)
            .await
            .map_err(artifact_err)?;
        Ok(key.to_string())
    }
}

fn artifact_err(err: ArtifactError) -> StoreError {
    StoreError::Other(format!("artifact store error: {err}"))
}
