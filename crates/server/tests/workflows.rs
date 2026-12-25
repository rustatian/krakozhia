//! Integration tests for Review Graph workflows, retries, and idempotent service transitions.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use krakozhia_artifacts::{ArtifactKey, ArtifactStore};
use krakozhia_protocol::audit::{
    AuditPlan, AuditPlanSelected, ReviewAuditMode, ReviewAuditRunStatus, ReviewAuditStatus,
    ReviewerScope, StartAuditRequest, SynthesizerCluster, SynthesizerOutput,
};
use krakozhia_protocol::finding::{
    RawFindingInput, ReviewFindingCategory, ReviewFindingLikelihood, ReviewFindingSeverity,
    ReviewFindingSide,
};
use krakozhia_protocol::review::{CreateReviewRequest, ReviewFileInput};
use krakozhia_protocol::temporal::{
    NodeSpec, PlannerActivityInput, ReviewerActivityInput, ReviewerAuditPayload,
    SynthesizerActivityInput, WorkerActivityOutcome,
};
use krakozhia_review_graph::{
    LENS_CORRECTNESS_SECURITY, MODEL_GEMINI_HELIUM_XHIGH, NODE_KEY_AGY_GENERAL,
    NODE_KEY_CODEX_FULL, NODE_KEY_PLANNER, NODE_KEY_SYNTHESIZER, initial_graph,
};
use krakozhia_server::events::{AuditEventPublisher, EventHub, WorkspaceHealthMeta};
use krakozhia_server::workflows::activities::{
    ApplyAuditPlanInput, ApplyAuditSynthesisInput, CommitNodeResultInput, FinalizeAuditInput,
    FinalizeAuditOutput, PrepareAuditInput, PrepareAuditOutput, RecordNodeFailureInput,
    SkipSynthesizerInput, StageSynthesisInput, StageSynthesisOutput,
};
use krakozhia_server::workflows::audit::{
    AuditOpError, AuditOps, ReviewAuditWorkflowInput, run_review_audit_graph,
};
use krakozhia_server::workflows::retry::{RetryAuditNodeWorkflowInput, run_retry_audit_node};
use krakozhia_server::workflows::service::ReviewGraphService;
use krakozhia_store::test_support::TestDb;
use krakozhia_store::{Store, StoreError};

struct LiveAuditOps {
    svc: ReviewGraphService,
    artifacts: ArtifactStore,
    calls: Mutex<Vec<String>>,
    fail_codex_once: Mutex<bool>,
}

impl LiveAuditOps {
    fn new(svc: ReviewGraphService, artifacts: ArtifactStore, fail_codex: bool) -> Self {
        Self {
            svc,
            artifacts,
            calls: Mutex::new(Vec::new()),
            fail_codex_once: Mutex::new(fail_codex),
        }
    }

    fn recorded_calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl AuditOps for LiveAuditOps {
    async fn prepare_audit_artifacts(
        &self,
        input: PrepareAuditInput,
    ) -> Result<PrepareAuditOutput, AuditOpError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("prepare:apply_gate={}", input.apply_gate_patch));
        self.svc
            .prepare_audit_artifacts(input)
            .await
            .map_err(store_op_err)
    }

    async fn run_planner(
        &self,
        input: PlannerActivityInput,
    ) -> Result<WorkerActivityOutcome, AuditOpError> {
        self.calls.lock().unwrap().push("run_planner".to_string());
        let gate: krakozhia_review_graph::AuditGateResult = self
            .artifacts
            .get_json(&ArtifactKey::parse(&input.gate_key).unwrap())
            .await
            .unwrap();
        let plan = AuditPlan {
            summary: "Pick correctness-security".to_string(),
            selected: vec![AuditPlanSelected {
                lens: LENS_CORRECTNESS_SECURITY.to_string(),
                node_key: format!("agy:{LENS_CORRECTNESS_SECURITY}"),
                model: MODEL_GEMINI_HELIUM_XHIGH.to_string(),
                reasoning_effort: "xhigh".to_string(),
                focus_bullets: vec!["Check error handling".to_string()],
                target_bundles: gate.bundles.iter().map(|b| b.id.clone()).collect(),
                assigned_skills: Vec::new(),
            }],
            ..Default::default()
        };
        let out_key = ArtifactKey::node_output(&input.audit_id, NODE_KEY_PLANNER, 1, "p1").unwrap();
        self.artifacts.put_json(&out_key, &plan).await.unwrap();
        Ok(WorkerActivityOutcome::Succeeded {
            output_key: out_key.to_string(),
            prompt_key: String::new(),
            session_id: "sess-plan".to_string(),
        })
    }

    async fn apply_audit_plan(
        &self,
        input: ApplyAuditPlanInput,
    ) -> Result<Vec<NodeSpec>, AuditOpError> {
        self.calls.lock().unwrap().push("apply_plan".to_string());
        self.svc.apply_audit_plan(input).await.map_err(store_op_err)
    }

    async fn run_reviewer(
        &self,
        input: ReviewerActivityInput,
    ) -> Result<WorkerActivityOutcome, AuditOpError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("run_reviewer:{}", input.spec.node_key));
        if input.spec.node_key == NODE_KEY_CODEX_FULL {
            let mut fail = self.fail_codex_once.lock().unwrap();
            if *fail {
                *fail = false;
                return Ok(WorkerActivityOutcome::TerminalFailure {
                    error: "codex timeout".to_string(),
                    prompt_key: String::new(),
                    session_id: "sess-codex-partial".to_string(),
                });
            }
        }
        let payload = ReviewerAuditPayload {
            summary_md: format!("reviewed by {}", input.spec.node_key),
            findings: vec![RawFindingInput {
                severity: ReviewFindingSeverity::High,
                likelihood: ReviewFindingLikelihood::High,
                category: ReviewFindingCategory::Bug,
                file_path: "src/lib.rs".to_string(),
                side: ReviewFindingSide::After,
                start_line: 1,
                end_line: 1,
                title: "Same root cause".to_string(),
                body_md: "Shared bug".to_string(),
                ..Default::default()
            }],
        };
        let out_key =
            ArtifactKey::node_output(&input.audit_id, &input.spec.node_key, 1, "r1").unwrap();
        let prompt_key =
            ArtifactKey::prompt_archive(&input.audit_id, &input.spec.node_key, 1, "r1").unwrap();
        self.artifacts.put_json(&out_key, &payload).await.unwrap();
        self.artifacts
            .put_json_zst(
                &prompt_key,
                &krakozhia_protocol::temporal::PromptArchive {
                    prompt_md: format!("prompt for {}", input.spec.node_key),
                    injected_context: Vec::new(),
                },
            )
            .await
            .unwrap();
        Ok(WorkerActivityOutcome::Succeeded {
            output_key: out_key.to_string(),
            prompt_key: prompt_key.to_string(),
            session_id: format!("sess-{}", input.spec.node_key),
        })
    }

    async fn commit_node_result(&self, input: CommitNodeResultInput) -> Result<(), AuditOpError> {
        self.svc
            .commit_node_result(input)
            .await
            .map_err(store_op_err)
    }

    async fn record_node_failure(&self, input: RecordNodeFailureInput) -> Result<(), AuditOpError> {
        self.svc
            .record_node_failure(input)
            .await
            .map_err(store_op_err)
    }

    async fn validate_anchors_and_stage_synthesis(
        &self,
        input: StageSynthesisInput,
    ) -> Result<StageSynthesisOutput, AuditOpError> {
        self.svc
            .validate_anchors_and_stage_synthesis(input)
            .await
            .map_err(store_op_err)
    }

    async fn run_synthesizer(
        &self,
        input: SynthesizerActivityInput,
    ) -> Result<WorkerActivityOutcome, AuditOpError> {
        self.calls
            .lock()
            .unwrap()
            .push("run_synthesizer".to_string());
        let raw_findings: Vec<krakozhia_protocol::finding::ReviewFinding> = self
            .artifacts
            .get_json(&ArtifactKey::parse(&input.raw_findings_key).unwrap())
            .await
            .unwrap();
        let clusters = if raw_findings.len() >= 2 {
            vec![SynthesizerCluster {
                canonical_finding_id: raw_findings[0].id,
                duplicate_ids: raw_findings[1..].iter().map(|f| f.id).collect(),
                found_by_nodes: raw_findings.iter().map(|f| f.node_key.clone()).collect(),
            }]
        } else {
            Vec::new()
        };
        let output = SynthesizerOutput {
            summary_md: "deduplicated".to_string(),
            clusters,
            dismissals: Vec::new(),
            failed_message: String::new(),
        };
        let out_key =
            ArtifactKey::node_output(&input.audit_id, NODE_KEY_SYNTHESIZER, 1, "s1").unwrap();
        self.artifacts.put_json(&out_key, &output).await.unwrap();
        Ok(WorkerActivityOutcome::Succeeded {
            output_key: out_key.to_string(),
            prompt_key: String::new(),
            session_id: "sess-synth".to_string(),
        })
    }

    async fn apply_audit_synthesis(
        &self,
        input: ApplyAuditSynthesisInput,
    ) -> Result<(), AuditOpError> {
        self.svc
            .apply_audit_synthesis(input)
            .await
            .map_err(store_op_err)
    }

    async fn skip_audit_synthesizer(
        &self,
        input: SkipSynthesizerInput,
    ) -> Result<(), AuditOpError> {
        self.calls
            .lock()
            .unwrap()
            .push("skip_synthesizer".to_string());
        self.svc
            .skip_audit_synthesizer(input)
            .await
            .map_err(store_op_err)
    }

    async fn finalize_audit(
        &self,
        input: FinalizeAuditInput,
    ) -> Result<FinalizeAuditOutput, AuditOpError> {
        self.svc.finalize_audit(input).await.map_err(store_op_err)
    }
}

fn store_op_err(err: StoreError) -> AuditOpError {
    AuditOpError::Failed(err.to_string())
}

async fn seed_review(store: &Store, large: bool) -> String {
    let files = if large {
        vec![
            ReviewFileInput {
                path: "src/lib.rs".to_string(),
                after_content: "pub fn alpha() -> i32 { 1 }\n".to_string(),
                added_lines: 40,
                ..Default::default()
            },
            ReviewFileInput {
                path: "src/b.rs".to_string(),
                after_content: "pub fn beta() -> i32 { 2 }\n".to_string(),
                added_lines: 40,
                ..Default::default()
            },
            ReviewFileInput {
                path: "src/c.rs".to_string(),
                after_content: "pub fn gamma() -> i32 { 3 }\n".to_string(),
                added_lines: 40,
                ..Default::default()
            },
        ]
    } else {
        vec![ReviewFileInput {
            path: "src/lib.rs".to_string(),
            after_content: "pub fn alpha() -> i32 { 1 }\n".to_string(),
            added_lines: 5,
            ..Default::default()
        }]
    };
    let created = store
        .create_review(&CreateReviewRequest {
            project: "krakozhia".to_string(),
            title: "Workflow test".to_string(),
            files,
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .save_review_notes(
            &krakozhia_protocol::review::SaveReviewNotesRequest {
                review_id: created.review.id.clone(),
                revision: 1,
                summary_md: "ready".to_string(),
                skip_audit: true,
                ..Default::default()
            },
            "http://127.0.0.1:8080",
        )
        .await
        .unwrap();
    created.review.id
}

#[tokio::test]
async fn specialist_graph_runs_deduplicates_and_suppresses_duplicate_sse_on_retry() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let review_id = seed_review(&db.store, true).await;
    let init = initial_graph(ReviewerScope::Both);
    let created = db
        .store
        .create_audit(
            &review_id,
            &StartAuditRequest::default(),
            ReviewerScope::Both,
            &init.runs,
            &init.edges,
            false,
        )
        .await
        .unwrap();
    let audit_id = created.detail.unwrap().audit.id;

    let artifacts = ArtifactStore::in_memory();
    let hub = Arc::new(EventHub::new(WorkspaceHealthMeta::default()));
    let mut sub = hub.subscribe_review(&review_id, false);
    let pub_handle = AuditEventPublisher::new(
        db.store.clone(),
        Arc::clone(&hub),
        "http://127.0.0.1:8080".to_string(),
        String::new(),
        "default".to_string(),
    );
    let svc = ReviewGraphService::new(db.store.clone(), artifacts.clone(), pub_handle);
    let ops = LiveAuditOps::new(svc.clone(), artifacts, false);

    let out = run_review_audit_graph(
        &ops,
        &ReviewAuditWorkflowInput {
            audit_id: audit_id.clone(),
            review_id: review_id.clone(),
            revision: 1,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            reviewer_scope: ReviewerScope::Both,
            node_sessions: BTreeMap::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(out.status, ReviewAuditStatus::AwaitingTriage);

    let detail = db
        .store
        .get_audit_detail(&review_id, &audit_id)
        .await
        .unwrap();
    assert_eq!(detail.findings.len(), 2);
    assert!(detail.findings.iter().any(|f| f.duplicate_of_id.is_some()));
    assert!(
        detail
            .findings
            .iter()
            .all(|f| f.anchor_verified == Some(true))
    );
    assert!(
        detail
            .runs
            .iter()
            .any(|r| r.node_key == NODE_KEY_CODEX_FULL && r.has_prompt)
    );

    while sub.rx.try_recv().is_ok() {}
    // Replaying finalize_audit must emit zero duplicate SSE events.
    svc.finalize_audit(FinalizeAuditInput {
        review_id,
        audit_id,
        failed_reviewers: Vec::new(),
    })
    .await
    .unwrap();
    assert!(sub.rx.try_recv().is_err());

    db.drop_schema().await;
}

#[tokio::test]
async fn tiny_diff_and_codex_only_retry_preserve_graph_and_never_run_synthesizer() {
    let Some(db) = TestDb::new().await else {
        return;
    };
    let artifacts = ArtifactStore::in_memory();
    let hub = Arc::new(EventHub::new(WorkspaceHealthMeta::default()));
    let pub_handle = AuditEventPublisher::new(
        db.store.clone(),
        Arc::clone(&hub),
        "http://127.0.0.1:8080".to_string(),
        String::new(),
        "default".to_string(),
    );
    let svc = ReviewGraphService::new(db.store.clone(), artifacts.clone(), pub_handle);

    // Tiny diff runs agy:general instead of planner.
    let tiny_rev = seed_review(&db.store, false).await;
    let init_both = initial_graph(ReviewerScope::Both);
    let tiny_audit = db
        .store
        .create_audit(
            &tiny_rev,
            &StartAuditRequest::default(),
            ReviewerScope::Both,
            &init_both.runs,
            &init_both.edges,
            false,
        )
        .await
        .unwrap()
        .detail
        .unwrap()
        .audit
        .id;
    let tiny_ops = LiveAuditOps::new(svc.clone(), artifacts.clone(), false);
    run_review_audit_graph(
        &tiny_ops,
        &ReviewAuditWorkflowInput {
            audit_id: tiny_audit.clone(),
            review_id: tiny_rev.clone(),
            revision: 1,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            reviewer_scope: ReviewerScope::Both,
            node_sessions: BTreeMap::new(),
        },
    )
    .await
    .unwrap();
    let tiny_calls = tiny_ops.recorded_calls();
    assert!(tiny_calls.contains(&format!("run_reviewer:{NODE_KEY_AGY_GENERAL}")));
    assert!(!tiny_calls.contains(&"run_planner".to_string()));

    // Codex-only fails once, then retries without patching graph or calling synthesizer.
    let codex_rev = seed_review(&db.store, true).await;
    let init_codex = initial_graph(ReviewerScope::CodexOnly);
    let codex_audit = db
        .store
        .create_audit(
            &codex_rev,
            &StartAuditRequest {
                reviewers: vec!["codex".to_string()],
                ..Default::default()
            },
            ReviewerScope::CodexOnly,
            &init_codex.runs,
            &init_codex.edges,
            false,
        )
        .await
        .unwrap()
        .detail
        .unwrap()
        .audit
        .id;
    let codex_ops = LiveAuditOps::new(svc, artifacts, true);
    let first = run_review_audit_graph(
        &codex_ops,
        &ReviewAuditWorkflowInput {
            audit_id: codex_audit.clone(),
            review_id: codex_rev.clone(),
            revision: 1,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            reviewer_scope: ReviewerScope::CodexOnly,
            node_sessions: BTreeMap::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(first.status, ReviewAuditStatus::Failed);
    let calls_before = codex_ops.recorded_calls();
    assert!(!calls_before.iter().any(|c| c.contains("synthesizer")));

    db.store
        .reset_audit_run_for_retry(&codex_rev, &codex_audit, NODE_KEY_CODEX_FULL)
        .await
        .unwrap();
    let retried = run_retry_audit_node(
        &codex_ops,
        &RetryAuditNodeWorkflowInput {
            audit_id: codex_audit.clone(),
            review_id: codex_rev.clone(),
            revision: 1,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            reviewer_scope: ReviewerScope::CodexOnly,
            node_spec: Some(krakozhia_review_graph::codex_full_node_spec()),
            prior_session_id: "sess-codex-partial".to_string(),
        },
    )
    .await
    .unwrap();
    assert_eq!(retried.status, ReviewAuditStatus::AwaitingTriage);
    let all_calls = codex_ops.recorded_calls();
    assert!(all_calls.contains(&"prepare:apply_gate=false".to_string()));
    assert!(!all_calls.iter().any(|c| c.contains("synthesizer")));

    let codex_detail = db
        .store
        .get_audit_detail(&codex_rev, &codex_audit)
        .await
        .unwrap();
    assert!(
        codex_detail
            .runs
            .iter()
            .all(|r| r.node_key != NODE_KEY_SYNTHESIZER)
    );
    assert!(
        codex_detail
            .runs
            .iter()
            .any(|r| r.node_key == NODE_KEY_CODEX_FULL
                && r.status == ReviewAuditRunStatus::Completed)
    );

    db.drop_schema().await;
}
