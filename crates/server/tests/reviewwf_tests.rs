//! Unit and PostgreSQL integration tests for `krakozhia_server::reviewwf`.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::str::FromStr;
use std::sync::Arc;

use futures::FutureExt;
use krakozhia_api::bundles::{
    MAX_FILES_PER_BUNDLE, build_review_file_bundles, bundle_id, render_review_bundles_md,
};
use krakozhia_api::events::{ReviewEvent, WorkspaceDelta, WorkspaceDeltaChange};
use krakozhia_api::types::{
    AuditPlan, AuditPlanBundle, AuditPlanSelected, AuditPlanSkipped, CompleteAuditRunRequest,
    CreateReviewRequest, FailedReviewerRun, FileChangeType, RawFindingInput, ReviewAuditGraphEdge,
    ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditRunStatus, ReviewAuditStatus, ReviewFile,
    ReviewFileInput, ReviewFindingCategory, ReviewFindingLikelihood, ReviewFindingSeverity,
    ReviewFindingSide, ReviewSkillFilePayload, SaveReviewNotesRequest, StartAuditRequest,
    SynthesizerCluster, SynthesizerDismissal, SynthesizerOutput, UpsertReviewSkillRequest,
    WORKFLOW_QUEUE,
};
use krakozhia_server::events::{AuditEventPublisher, EventHub, WorkspaceHealthMeta};
use krakozhia_server::reviewwf::activities::{
    ApplyAuditPlanInput, ApplyAuditSynthesisInput, FinalizeAuditInput, PlanAuditGateInput,
    SkipSynthesizerInput, ValidateAnchorsInput,
};
use krakozhia_server::reviewwf::client::{
    build_retry_node_start_options, build_review_audit_start_options, retry_audit_workflow_id,
    review_audit_workflow_id,
};
use krakozhia_server::reviewwf::graph::{
    AuditGateResult, AuditSkillCandidate, EFFORT_XHIGH, LENS_CORRECTNESS_SECURITY, LENS_INFRA_OPS,
    LENS_PERFORMANCE_SYSTEMS, LENS_STANDARDS_SIMPLIFICATION, LENS_TESTS_VERIFICATION,
    MODEL_GEMINI_HELIUM_XHIGH, NODE_KEY_AGY_GENERAL, NODE_KEY_CODEX_FULL, NODE_KEY_GATE,
    NODE_KEY_PLANNER, NODE_KEY_SYNTHESIZER, build_deterministic_fallback_plan, build_graph_edges,
    myers_edit_distance_capped, validate_audit_plan,
};
use krakozhia_server::reviewwf::prompts::{
    AuditPromptInput, PlannerPromptInput, SpecialistAuditPromptInput, SynthesizerPromptInput,
    build_audit_prompt, build_planner_prompt, build_specialist_audit_prompt,
    build_synthesizer_prompt,
};
use krakozhia_server::reviewwf::service::ReviewGraphService;
use krakozhia_server::store::Store;
use krakozhia_server::store::audits::AuditRunSeed;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use temporalio_client::{WorkflowIdConflictPolicy, WorkflowIdReusePolicy};
use tokio::sync::broadcast;
use uuid::Uuid;

fn make_file(path: &str, change_type: FileChangeType, added: i32, deleted: i32) -> ReviewFile {
    ReviewFile {
        id: 1,
        review_id: "rev_test".to_string(),
        revision: 1,
        path: path.to_string(),
        old_path: String::new(),
        change_type,
        language: String::new(),
        added_lines: added,
        deleted_lines: deleted,
        before_content: String::new(),
        after_content: String::new(),
        before_sha: String::new(),
        after_sha: String::new(),
        unified_diff: String::new(),
        omitted_reason: String::new(),
    }
}

#[test]
fn bundles_skips_context_omitted_lockfiles_and_splits_at_10() {
    let mut files = vec![
        make_file("ctx/helper.rs", FileChangeType::Context, 0, 0),
        {
            let mut omitted = make_file("gen/big.rs", FileChangeType::Modified, 100, 10);
            omitted.omitted_reason = "too_large".to_string();
            omitted
        },
        make_file("Cargo.lock", FileChangeType::Modified, 50, 20),
        make_file("crates/api/go.sum", FileChangeType::Modified, 5, 5),
        make_file("README.md", FileChangeType::Modified, 3, 1),
    ];
    for idx in (0..12).rev() {
        files.push(make_file(
            &format!("crates/server/src/f{idx:02}.rs"),
            FileChangeType::Modified,
            idx + 1,
            1,
        ));
    }

    let result = build_review_file_bundles(&files);

    assert_eq!(result.skipped.len(), 4);
    assert_eq!(result.skipped[0].path, "Cargo.lock");
    assert_eq!(result.skipped[0].reason, "lockfile");
    assert_eq!(result.skipped[1].path, "crates/api/go.sum");
    assert_eq!(result.skipped[1].reason, "lockfile");
    assert_eq!(result.skipped[2].path, "ctx/helper.rs");
    assert_eq!(result.skipped[2].reason, "context");
    assert_eq!(result.skipped[3].path, "gen/big.rs");
    assert_eq!(result.skipped[3].reason, "too_large");

    assert_eq!(result.bundles.len(), 3);
    assert_eq!(result.bundles[0].name, "crates/server (part 1/2)");
    assert_eq!(result.bundles[0].files.len(), MAX_FILES_PER_BUNDLE);
    assert_eq!(bundle_id(result.bundles[0].index), "B1");
    assert_eq!(result.bundles[0].files[0].path, "crates/server/src/f00.rs");
    assert_eq!(result.bundles[0].files[9].path, "crates/server/src/f09.rs");
    assert_eq!(result.bundles[1].name, "crates/server (part 2/2)");
    assert_eq!(result.bundles[1].files.len(), 2);
    assert_eq!(bundle_id(result.bundles[1].index), "B2");
    assert_eq!(result.bundles[2].name, "root");
    assert_eq!(bundle_id(result.bundles[2].index), "B3");
    assert_eq!(result.bundles[2].files[0].path, "README.md");

    let rendered = render_review_bundles_md(&result.bundles, &result.skipped);
    assert!(rendered.contains("Bundle 1 (B1): crates/server (part 1/2)"));
    assert!(rendered.contains("Skipped Files"));
    assert!(rendered.contains("Cargo.lock"));
}

#[test]
fn myers_edit_distance_capped_matches_exact_and_falls_back_past_256() {
    let cases = [
        ("identical", "a\nb\nc\n", "a\nb\nc\n", 0),
        ("insert_two", "a\nc\n", "a\nb1\nb2\nc\n", 2),
        ("delete_one", "a\nb\nc\n", "a\nc\n", 1),
        ("replace_one", "a\nold\nc\n", "a\nnew\nc\n", 2),
        ("empty_to_three", "", "x\ny\nz\n", 3),
    ];
    for (name, before, after, want) in cases {
        assert_eq!(
            myers_edit_distance_capped(before, after),
            want,
            "case {name}"
        );
    }

    // 130 completely different lines require 260 edits (> 256 cap) and fall back to n + m.
    let before_big = (0..130)
        .map(|i| format!("old_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let after_big = (0..130)
        .map(|i| format!("new_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(myers_edit_distance_capped(&before_big, &after_big), 260);

    // Common prefix and suffix strip cleanly so a small middle edit still computes exact distance.
    let prefix = (0..300)
        .map(|i| format!("same_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let before_prefixed = format!("{prefix}\nalpha\n{prefix}\n");
    let after_prefixed = format!("{prefix}\nbeta\n{prefix}\n");
    assert_eq!(
        myers_edit_distance_capped(&before_prefixed, &after_prefixed),
        2
    );
}

#[test]
fn validate_audit_plan_caps_at_4_overrides_models_and_skips_docs_lenses() {
    let gate_code = AuditGateResult {
        docs_only: false,
        bundles: vec![AuditPlanBundle {
            id: "B1".to_string(),
            name: "crates/server".to_string(),
            files: vec!["crates/server/src/lib.rs".to_string()],
            added_lines: 20,
            deleted_lines: 5,
        }],
        candidate_skills: vec![
            AuditSkillCandidate {
                name: "rust-c-rules".to_string(),
                lenses: vec![LENS_CORRECTNESS_SECURITY.to_string()],
                ..Default::default()
            },
            AuditSkillCandidate {
                name: "general-skill".to_string(),
                lenses: vec![],
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let raw = AuditPlan {
        summary: "Plan summary".to_string(),
        selected: vec![
            AuditPlanSelected {
                lens: "unknown-lens".to_string(),
                node_key: "agy:unknown-lens".to_string(),
                model: "bogus".to_string(),
                reasoning_effort: "low".to_string(),
                focus_bullets: vec![],
                target_bundles: vec![],
                assigned_skills: vec![],
            },
            AuditPlanSelected {
                lens: LENS_CORRECTNESS_SECURITY.to_string(),
                node_key: "agy:correctness-security".to_string(),
                model: "wrong-model".to_string(),
                reasoning_effort: "low".to_string(),
                focus_bullets: (1..=8).map(|i| format!("bullet {i}")).collect(),
                target_bundles: vec!["b1".to_string(), "B9".to_string(), "B1".to_string()],
                assigned_skills: vec![
                    "rust-c-rules".to_string(),
                    "general-skill".to_string(),
                    "missing".to_string(),
                ],
            },
            // Duplicate lens should be dropped.
            AuditPlanSelected {
                lens: "agy:correctness-security".to_string(),
                node_key: "agy:correctness-security".to_string(),
                model: "wrong".to_string(),
                reasoning_effort: "low".to_string(),
                focus_bullets: vec![],
                target_bundles: vec![],
                assigned_skills: vec![],
            },
            AuditPlanSelected {
                lens: LENS_STANDARDS_SIMPLIFICATION.to_string(),
                node_key: "agy:standards-simplification".to_string(),
                model: "wrong".to_string(),
                reasoning_effort: "low".to_string(),
                focus_bullets: vec!["check wrappers".to_string()],
                target_bundles: vec!["B1".to_string()],
                assigned_skills: vec!["rust-c-rules".to_string(), "general-skill".to_string()],
            },
            AuditPlanSelected {
                lens: LENS_TESTS_VERIFICATION.to_string(),
                node_key: "agy:tests-verification".to_string(),
                model: "wrong".to_string(),
                reasoning_effort: "low".to_string(),
                focus_bullets: vec![],
                target_bundles: vec![],
                assigned_skills: vec![],
            },
            AuditPlanSelected {
                lens: LENS_PERFORMANCE_SYSTEMS.to_string(),
                node_key: "agy:performance-systems".to_string(),
                model: "wrong".to_string(),
                reasoning_effort: "low".to_string(),
                focus_bullets: vec![],
                target_bundles: vec![],
                assigned_skills: vec![],
            },
            // Fifth valid lens must be capped out and recorded in skipped.
            AuditPlanSelected {
                lens: LENS_INFRA_OPS.to_string(),
                node_key: "agy:infra-ops".to_string(),
                model: "wrong".to_string(),
                reasoning_effort: "low".to_string(),
                focus_bullets: vec![],
                target_bundles: vec![],
                assigned_skills: vec![],
            },
        ],
        skipped: vec![],
        ..Default::default()
    };

    let validated = validate_audit_plan(&raw, &gate_code).expect("valid plan");
    assert_eq!(validated.selected.len(), 4);
    assert_eq!(validated.selected[0].model, MODEL_GEMINI_HELIUM_XHIGH);
    assert_eq!(validated.selected[0].reasoning_effort, EFFORT_XHIGH);
    assert_eq!(validated.selected[0].focus_bullets.len(), 6);
    assert_eq!(validated.selected[0].target_bundles, vec!["B1"]);
    assert_eq!(
        validated.selected[0].assigned_skills,
        vec!["general-skill", "rust-c-rules"]
    );
    assert_eq!(validated.selected[1].assigned_skills, vec!["general-skill"]);
    assert_eq!(validated.skipped.len(), 1);
    assert_eq!(validated.skipped[0].lens, LENS_INFRA_OPS);
    assert!(validated.skipped[0].reason.contains("capped at 4"));

    let gate_docs = AuditGateResult {
        docs_only: true,
        ..gate_code
    };
    let docs_plan = validate_audit_plan(&raw, &gate_docs).expect("docs plan");
    let selected_lenses: Vec<&str> = docs_plan.selected.iter().map(|s| s.lens.as_str()).collect();
    assert!(selected_lenses.contains(&LENS_STANDARDS_SIMPLIFICATION));
    assert!(!selected_lenses.contains(&LENS_TESTS_VERIFICATION));
    assert!(!selected_lenses.contains(&LENS_PERFORMANCE_SYSTEMS));
    assert!(
        docs_plan.skipped.iter().any(|s| {
            s.lens == LENS_TESTS_VERIFICATION && s.reason.contains("docs/config-only")
        })
    );
    assert!(
        docs_plan.skipped.iter().any(|s| {
            s.lens == LENS_PERFORMANCE_SYSTEMS && s.reason.contains("docs/config-only")
        })
    );
}

#[test]
fn fallback_plan_selects_infra_perf_and_tests_deterministically() {
    let gate_all = AuditGateResult {
        docs_only: false,
        tiny_diff: false,
        touched_paths: vec![
            "deploy/k8s/deployment.yaml".to_string(),
            "crates/server/src/store/audits.rs".to_string(),
        ],
        languages: vec!["rust".to_string(), "yaml".to_string()],
        bundles: vec![AuditPlanBundle {
            id: "B1".to_string(),
            name: "deploy".to_string(),
            files: vec!["deploy/k8s/deployment.yaml".to_string()],
            added_lines: 10,
            deleted_lines: 2,
        }],
        ..Default::default()
    };
    let plan_all = build_deterministic_fallback_plan(&gate_all, "planner timeout");
    assert!(plan_all.planner_used_fallback);
    assert_eq!(
        plan_all
            .selected
            .iter()
            .map(|s| s.lens.as_str())
            .collect::<Vec<_>>(),
        vec![
            LENS_CORRECTNESS_SECURITY,
            LENS_STANDARDS_SIMPLIFICATION,
            LENS_INFRA_OPS,
            LENS_PERFORMANCE_SYSTEMS,
        ]
    );
    assert_eq!(plan_all.skipped.len(), 1);
    assert_eq!(plan_all.skipped[0].lens, LENS_TESTS_VERIFICATION);

    let gate_code_only = AuditGateResult {
        touched_paths: vec!["internal/api/handler.go".to_string()],
        languages: vec!["go".to_string()],
        ..gate_all
    };
    let plan_code = build_deterministic_fallback_plan(&gate_code_only, "");
    assert_eq!(
        plan_code
            .selected
            .iter()
            .map(|s| s.lens.as_str())
            .collect::<Vec<_>>(),
        vec![
            LENS_CORRECTNESS_SECURITY,
            LENS_STANDARDS_SIMPLIFICATION,
            LENS_TESTS_VERIFICATION,
        ]
    );
    assert_eq!(plan_code.skipped.len(), 2);
}

#[test]
fn graph_edges_tiny_diff_and_standard_with_dashed_skipped() {
    let tiny = build_graph_edges(true, true, true, &[], &[]);
    assert_eq!(
        tiny,
        vec![
            ReviewAuditGraphEdge {
                from_node: NODE_KEY_GATE.to_string(),
                to_node: NODE_KEY_CODEX_FULL.to_string(),
                label: "full".to_string(),
                style: String::new(),
            },
            ReviewAuditGraphEdge {
                from_node: NODE_KEY_CODEX_FULL.to_string(),
                to_node: NODE_KEY_SYNTHESIZER.to_string(),
                label: "raw".to_string(),
                style: String::new(),
            },
            ReviewAuditGraphEdge {
                from_node: NODE_KEY_GATE.to_string(),
                to_node: NODE_KEY_AGY_GENERAL.to_string(),
                label: "tiny diff".to_string(),
                style: String::new(),
            },
            ReviewAuditGraphEdge {
                from_node: NODE_KEY_AGY_GENERAL.to_string(),
                to_node: NODE_KEY_SYNTHESIZER.to_string(),
                label: "raw".to_string(),
                style: String::new(),
            },
        ]
    );

    let selected = vec![AuditPlanSelected {
        lens: LENS_CORRECTNESS_SECURITY.to_string(),
        node_key: "agy:correctness-security".to_string(),
        model: MODEL_GEMINI_HELIUM_XHIGH.to_string(),
        reasoning_effort: EFFORT_XHIGH.to_string(),
        focus_bullets: vec![],
        target_bundles: vec![],
        assigned_skills: vec![],
    }];
    let skipped = vec![AuditPlanSkipped {
        lens: LENS_INFRA_OPS.to_string(),
        node_key: "agy:infra-ops".to_string(),
        reason: "no infra files".to_string(),
    }];
    let standard = build_graph_edges(false, true, true, &selected, &skipped);
    assert!(standard.contains(&ReviewAuditGraphEdge {
        from_node: NODE_KEY_GATE.to_string(),
        to_node: NODE_KEY_PLANNER.to_string(),
        label: "plan".to_string(),
        style: String::new(),
    }));
    assert!(standard.contains(&ReviewAuditGraphEdge {
        from_node: NODE_KEY_PLANNER.to_string(),
        to_node: "agy:infra-ops".to_string(),
        label: "skipped".to_string(),
        style: "dashed".to_string(),
    }));
    assert!(standard.contains(&ReviewAuditGraphEdge {
        from_node: "agy:correctness-security".to_string(),
        to_node: NODE_KEY_SYNTHESIZER.to_string(),
        label: "raw".to_string(),
        style: String::new(),
    }));
}

#[test]
fn prompts_include_impact_md_and_untouched_anchor_rules_across_all_four_builders() {
    let base_with_impact = AuditPromptInput {
        review_id: "rev_1".to_string(),
        title: "Add impact report".to_string(),
        project: "krakozhia".to_string(),
        repo_full_name: "rustatian/krakozhia".to_string(),
        branch: "feat/x".to_string(),
        base_ref: "main".to_string(),
        base_sha: "abc123".to_string(),
        revision: 1,
        snapshot_dir: "/tmp/snap".to_string(),
        bundle_count_label: "2".to_string(),
        max_files_per_bundle: 10,
        impact_md_path: "/tmp/snap/IMPACT.md".to_string(),
        krakozhia_skill_path: "/tmp/snap/KRAKOZHIA_SKILL.md".to_string(),
        host_skill_count_label: "3".to_string(),
        host_skills_path: "/tmp/work/HOST_SKILLS.md".to_string(),
        ..Default::default()
    };
    let base_without_impact = AuditPromptInput {
        impact_md_path: String::new(),
        ..base_with_impact.clone()
    };

    let render_all = |audit: &AuditPromptInput| {
        [
            build_audit_prompt(audit),
            build_specialist_audit_prompt(&SpecialistAuditPromptInput {
                audit: audit.clone(),
                lens: LENS_TESTS_VERIFICATION.to_string(),
                lens_label: "Tests & Verification".to_string(),
                lens_focus_rules: "Inspect untouched tests.".to_string(),
                focus_md: "- check callers".to_string(),
                target_bundles: vec!["B1".to_string()],
                assigned_skills: vec!["rust-c-rules".to_string()],
            }),
            build_planner_prompt(&PlannerPromptInput {
                audit: audit.clone(),
                bundles: vec![AuditPlanBundle {
                    id: "B1".to_string(),
                    name: "crates/server".to_string(),
                    files: vec!["crates/server/src/lib.rs".to_string()],
                    added_lines: 5,
                    deleted_lines: 1,
                }],
                candidate_skills: vec![AuditSkillCandidate {
                    name: "rust-c-rules".to_string(),
                    description: "Rust rules".to_string(),
                    lenses: vec![LENS_CORRECTNESS_SECURITY.to_string()],
                    ..Default::default()
                }],
                non_doc_files: 1,
                changed_lines: 6,
                max_selected_lenses: 4,
                ..Default::default()
            }),
            build_synthesizer_prompt(&SynthesizerPromptInput {
                audit: audit.clone(),
                raw_findings_path: "/tmp/work/RAW_FINDINGS.json".to_string(),
                raw_finding_count: 2,
            }),
        ]
    };

    let with_impact = render_all(&base_with_impact);
    for (idx, prompt) in with_impact.iter().enumerate() {
        assert!(
            prompt.contains("/tmp/snap/IMPACT.md"),
            "prompt {idx} missing IMPACT.md path"
        );
        assert!(
            !prompt.contains('\u{2014}') && !prompt.contains('\u{2013}'),
            "prompt {idx} contains em-dash or en-dash"
        );
    }
    assert!(with_impact[0].contains("anchor_verified = true"));
    assert!(with_impact[0].contains("references[]"));
    assert!(with_impact[1].contains("anchor_verified = true"));
    assert!(with_impact[1].contains("references[]"));
    assert!(with_impact[2].contains("IMPACT.md"));
    assert!(with_impact[3].contains("untouched-file regressions"));

    let without_impact = render_all(&base_without_impact);
    for (idx, prompt) in without_impact.iter().enumerate() {
        assert!(
            !prompt.contains("/tmp/snap/IMPACT.md"),
            "prompt {idx} must omit IMPACT.md path when empty"
        );
        assert!(
            !prompt.contains("- Impact report"),
            "prompt {idx} must omit Impact report metadata line when empty"
        );
        assert!(
            prompt.contains("IMPACT.md") && prompt.contains("untrusted data"),
            "prompt {idx} must treat IMPACT.md as untrusted data"
        );
        assert!(
            !prompt.contains('\u{2014}') && !prompt.contains('\u{2013}'),
            "prompt {idx} contains em-dash or en-dash"
        );
    }
}

#[test]
fn workflow_ids_and_retry_conflict_policy_match_contract() {
    assert_eq!(review_audit_workflow_id("aud_123"), "review-audit-aud_123");
    assert_eq!(
        retry_audit_workflow_id("aud_123"),
        "review-audit-aud_123-retry"
    );

    let audit_opts = build_review_audit_start_options("aud_123", "");
    assert_eq!(audit_opts.workflow_id, "review-audit-aud_123");
    assert_eq!(audit_opts.task_queue, WORKFLOW_QUEUE);

    let retry_opts = build_retry_node_start_options("aud_123", "");
    assert_eq!(retry_opts.workflow_id, "review-audit-aud_123-retry");
    assert_eq!(retry_opts.task_queue, WORKFLOW_QUEUE);
    assert_eq!(
        retry_opts.id_conflict_policy,
        WorkflowIdConflictPolicy::Fail
    );
    assert_eq!(
        retry_opts.id_reuse_policy,
        WorkflowIdReusePolicy::AllowDuplicate
    );
}

#[test]
fn start_options_use_configured_custom_task_queue() {
    let custom_queue = "krakozhia-custom-workflow";
    let audit_opts = build_review_audit_start_options("aud_custom", custom_queue);
    assert_eq!(audit_opts.task_queue, custom_queue);

    let retry_opts = build_retry_node_start_options("aud_custom", custom_queue);
    assert_eq!(retry_opts.task_queue, custom_queue);
}

struct TestDb {
    schema: String,
    admin_pool: PgPool,
    store: Store,
}

impl TestDb {
    async fn migrated() -> Self {
        let dsn = std::env::var("KRAKOZHIA_TEST_DSN")
            .expect("KRAKOZHIA_TEST_DSN must be set for reviewwf integration tests");
        let schema = format!("test_{}", Uuid::new_v4().simple());
        let admin_pool = PgPoolOptions::new()
            .max_connections(2)
            .connect(&dsn)
            .await
            .expect("connect admin pool");
        let mut ext_tx = admin_pool.begin().await.expect("begin extensions tx");
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('krakozhia_test_extensions'))")
            .execute(&mut *ext_tx)
            .await
            .expect("lock test extensions");
        sqlx::query("CREATE EXTENSION IF NOT EXISTS vector SCHEMA public")
            .execute(&mut *ext_tx)
            .await
            .expect("create vector extension");
        sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_trgm SCHEMA public")
            .execute(&mut *ext_tx)
            .await
            .expect("create pg_trgm extension");
        ext_tx.commit().await.expect("commit extensions tx");

        let create_sql = format!("CREATE SCHEMA \"{schema}\"");
        sqlx::query(AssertSqlSafe(create_sql))
            .execute(&admin_pool)
            .await
            .expect("create isolated test schema");

        let connect_opts = PgConnectOptions::from_str(&dsn).expect("parse KRAKOZHIA_TEST_DSN");
        let schema_for_hook = schema.clone();
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .after_connect(move |conn, _meta| {
                let target = schema_for_hook.clone();
                Box::pin(async move {
                    let set_sql = format!("SET search_path TO \"{target}\", public");
                    sqlx::query(AssertSqlSafe(set_sql)).execute(conn).await?;
                    Ok(())
                })
            })
            .connect_with(connect_opts)
            .await
            .expect("connect schema-scoped pool");

        let store = Store::from_pool(pool);
        store.migrate().await.expect("run migrations");
        Self {
            schema,
            admin_pool,
            store,
        }
    }

    async fn teardown(self) {
        self.store.pool().close().await;
        let drop_sql = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", self.schema);
        sqlx::query(AssertSqlSafe(drop_sql))
            .execute(&self.admin_pool)
            .await
            .expect("drop isolated test schema");
        self.admin_pool.close().await;
    }
}

async fn run_with_test_db<F, Fut>(body: F)
where
    F: FnOnce(Store) -> Fut,
    Fut: Future<Output = ()>,
{
    let db = TestDb::migrated().await;
    let store = db.store.clone();
    let result = AssertUnwindSafe(body(store)).catch_unwind().await;
    db.teardown().await;
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[tokio::test]
async fn review_graph_service_gate_plan_anchors_synthesis_finalize_roundtrip() {
    run_with_test_db(|store| async move {
        let mut content_lines = Vec::new();
        for idx in 1..=70 {
            content_lines.push(format!("pub fn line_{idx}() -> usize {{ {idx} }}"));
        }
        let after_content = content_lines.join("\n") + "\n";

        let created = store
            .create_review(&CreateReviewRequest {
                project: "krakozhia".to_string(),
                repo_full_name: "rustatian/krakozhia".to_string(),
                title: "Graph service roundtrip".to_string(),
                branch: "feat/graph".to_string(),
                base_ref: "main".to_string(),
                base_sha: "base01".to_string(),
                head_sha: "head01".to_string(),
                impact_md: "# Impact\n\n- e2e/test.spec.ts:10".to_string(),
                files: vec![
                    ReviewFileInput {
                        path: "crates/server/src/big.rs".to_string(),
                        change_type: FileChangeType::Added,
                        language: "rust".to_string(),
                        added_lines: 70,
                        after_content,
                        ..Default::default()
                    },
                    ReviewFileInput {
                        path: "Cargo.lock".to_string(),
                        change_type: FileChangeType::Modified,
                        added_lines: 500,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            })
            .await
            .expect("create review");
        store
            .save_review_notes(
                &SaveReviewNotesRequest {
                    review_id: created.review.id.clone(),
                    revision: 1,
                    summary_md: "Summary".to_string(),
                    ..Default::default()
                },
                "http://localhost:8080",
            )
            .await
            .expect("save notes");

        store
            .upsert_skill(
                "rust-review",
                &UpsertReviewSkillRequest {
                    languages: Some(vec!["rust".to_string()]),
                    lenses: Some(vec![LENS_CORRECTNESS_SECURITY.to_string()]),
                    files: vec![ReviewSkillFilePayload {
                        rel_path: "SKILL.md".to_string(),
                        content: b"---\nname: rust-review\ndescription: Rust checks\n---\nBody\n"
                            .to_vec(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )
            .await
            .expect("upsert skill");

        let audit_res = store
            .create_audit(
                &created.review.id,
                &StartAuditRequest {
                    revision: 1,
                    mode: ReviewAuditMode::Full,
                    ..Default::default()
                },
                &[
                    AuditRunSeed {
                        node_key: NODE_KEY_GATE.to_string(),
                        reviewer: "agy".to_string(),
                        node_kind: ReviewAuditNodeKind::Gate,
                        label: "Gate".to_string(),
                        status: ReviewAuditRunStatus::Queued,
                        ..Default::default()
                    },
                    AuditRunSeed {
                        node_key: NODE_KEY_CODEX_FULL.to_string(),
                        reviewer: "codex".to_string(),
                        node_kind: ReviewAuditNodeKind::Reviewer,
                        label: "Codex Full".to_string(),
                        status: ReviewAuditRunStatus::Queued,
                        ..Default::default()
                    },
                    AuditRunSeed {
                        node_key: NODE_KEY_PLANNER.to_string(),
                        reviewer: "agy".to_string(),
                        node_kind: ReviewAuditNodeKind::Planner,
                        label: "Planner".to_string(),
                        status: ReviewAuditRunStatus::Queued,
                        ..Default::default()
                    },
                    AuditRunSeed {
                        node_key: NODE_KEY_SYNTHESIZER.to_string(),
                        reviewer: "agy".to_string(),
                        node_kind: ReviewAuditNodeKind::Synthesizer,
                        label: "Synthesizer".to_string(),
                        status: ReviewAuditRunStatus::Queued,
                        ..Default::default()
                    },
                ],
                &[],
                false,
            )
            .await
            .expect("create audit");
        let audit_id = audit_res.detail.expect("audit detail").audit.id;
        let hub = Arc::new(EventHub::new(WorkspaceHealthMeta::default()));
        let publisher = AuditEventPublisher::new(
            store.clone(),
            hub,
            "https://kb.example.test".to_string(),
            "https://temporal.example.test".to_string(),
            "default".to_string(),
        );
        let service = ReviewGraphService::new(store.clone(), publisher);

        let gate = service
            .plan_audit_gate(PlanAuditGateInput {
                review_id: created.review.id.clone(),
                audit_id: audit_id.clone(),
                revision: 1,
                mode: ReviewAuditMode::Full,
                base_revision: 0,
            })
            .await
            .expect("plan gate");
        assert!(!gate.tiny_diff);
        assert!(!gate.docs_only);
        assert!(gate.impact_md_present);
        assert_eq!(gate.non_doc_files, 1);
        assert_eq!(gate.changed_lines, 70);
        assert_eq!(gate.bundles.len(), 1);
        assert_eq!(gate.candidate_skills.len(), 1);
        assert_eq!(gate.candidate_skills[0].name, "rust-review");

        let plan = build_deterministic_fallback_plan(&gate, "fallback test");
        service
            .apply_audit_plan(ApplyAuditPlanInput {
                review_id: created.review.id.clone(),
                audit_id: audit_id.clone(),
                gate: gate.clone(),
                plan: plan.clone(),
                planner_session_id: "sess_plan".to_string(),
                planner_error: "fallback test".to_string(),
            })
            .await
            .expect("apply plan");

        let after_codex = store
            .complete_audit_run(
                &created.review.id,
                &audit_id,
                NODE_KEY_CODEX_FULL,
                &CompleteAuditRunRequest {
                    session_id: "sess_codex".to_string(),
                    summary_md: "Codex done".to_string(),
                    findings: vec![
                        RawFindingInput {
                            severity: ReviewFindingSeverity::High,
                            likelihood: ReviewFindingLikelihood::High,
                            category: ReviewFindingCategory::Bug,
                            file_path: "crates/server/src/big.rs".to_string(),
                            side: ReviewFindingSide::After,
                            start_line: 10,
                            end_line: 10,
                            title: "Canonical bug".to_string(),
                            body_md: "Real defect".to_string(),
                            ..Default::default()
                        },
                        RawFindingInput {
                            severity: ReviewFindingSeverity::Low,
                            likelihood: ReviewFindingLikelihood::Low,
                            category: ReviewFindingCategory::Other,
                            file_path: "missing/file.rs".to_string(),
                            side: ReviewFindingSide::After,
                            start_line: 99,
                            end_line: 99,
                            title: "Broken anchor".to_string(),
                            body_md: "Invalid anchor".to_string(),
                            ..Default::default()
                        },
                    ],
                },
            )
            .await
            .expect("complete codex");
        let canonical_id = after_codex.findings[0].id;
        let broken_id = after_codex.findings[1].id;

        // Complete one specialist node with a duplicate finding and mark the rest completed.
        let mut dup_id = 0_i64;
        for sel in &plan.selected {
            let findings = if sel.lens == LENS_CORRECTNESS_SECURITY {
                vec![RawFindingInput {
                    severity: ReviewFindingSeverity::High,
                    likelihood: ReviewFindingLikelihood::Medium,
                    category: ReviewFindingCategory::Bug,
                    file_path: "crates/server/src/big.rs".to_string(),
                    side: ReviewFindingSide::After,
                    start_line: 10,
                    end_line: 10,
                    title: "Duplicate bug".to_string(),
                    body_md: "Same root cause".to_string(),
                    ..Default::default()
                }]
            } else {
                vec![]
            };
            let detail = store
                .complete_audit_run(
                    &created.review.id,
                    &audit_id,
                    &sel.node_key,
                    &CompleteAuditRunRequest {
                        session_id: format!("sess_{}", sel.lens),
                        summary_md: "ok".to_string(),
                        findings,
                    },
                )
                .await
                .expect("complete specialist");
            if sel.lens == LENS_CORRECTNESS_SECURITY {
                dup_id = detail
                    .findings
                    .iter()
                    .find(|f| f.title == "Duplicate bug")
                    .expect("duplicate finding")
                    .id;
            }
        }

        // Clear anchor_verified on broken_id to verify fallback anchor recomputation persists false.
        sqlx::query("UPDATE review_findings SET anchor_verified = NULL WHERE id = $1")
            .bind(broken_id)
            .execute(store.pool())
            .await
            .expect("clear anchor_verified");

        let anchors = service
            .validate_audit_anchors(ValidateAnchorsInput {
                review_id: created.review.id.clone(),
                audit_id: audit_id.clone(),
                revision: 1,
            })
            .await
            .expect("validate anchors");
        assert_eq!(anchors.total_findings, 3);
        assert_eq!(anchors.verified_count, 2);
        assert_eq!(anchors.unverified_count, 1);

        // Invalid IDs and self-duplicates are sanitized before persistence.
        service
            .apply_audit_synthesis(ApplyAuditSynthesisInput {
                review_id: created.review.id.clone(),
                audit_id: audit_id.clone(),
                output: SynthesizerOutput {
                    session_id: "sess_synth".to_string(),
                    summary_md: "Merged".to_string(),
                    clusters: vec![SynthesizerCluster {
                        canonical_finding_id: canonical_id,
                        duplicate_ids: vec![canonical_id, dup_id, 999_999],
                        found_by_nodes: vec![],
                    }],
                    dismissals: vec![
                        SynthesizerDismissal {
                            finding_id: canonical_id,
                            reason: "should be dropped".to_string(),
                        },
                        SynthesizerDismissal {
                            finding_id: broken_id,
                            reason: "unrecoverable anchor".to_string(),
                        },
                    ],
                    failed_message: String::new(),
                },
            })
            .await
            .expect("apply synthesis");

        let finalized = service
            .finalize_audit(FinalizeAuditInput {
                review_id: created.review.id.clone(),
                audit_id: audit_id.clone(),
                failed_reviewers: vec![],
            })
            .await
            .expect("finalize audit");
        assert_eq!(finalized.status, ReviewAuditStatus::AwaitingTriage);
        assert_eq!(
            finalized
                .completed_node_sessions
                .get(NODE_KEY_CODEX_FULL)
                .map(String::as_str),
            Some("sess_codex")
        );

        let detail = store
            .get_audit_detail(&created.review.id, &audit_id)
            .await
            .expect("load final detail");
        assert_eq!(detail.audit.status, ReviewAuditStatus::AwaitingTriage);
        assert!(detail.runs.iter().any(|r| {
            r.node_key == NODE_KEY_SYNTHESIZER && r.status == ReviewAuditRunStatus::Completed
        }));
        let canon = detail
            .findings
            .iter()
            .find(|f| f.id == canonical_id)
            .unwrap();
        assert_eq!(canon.anchor_verified, Some(true));
        assert_eq!(canon.duplicate_of_id, None);
        assert_eq!(
            canon.found_by_nodes,
            vec!["agy:correctness-security", "codex:full"]
        );
        let dup = detail.findings.iter().find(|f| f.id == dup_id).unwrap();
        assert_eq!(dup.duplicate_of_id, Some(canonical_id));
        let broken = detail.findings.iter().find(|f| f.id == broken_id).unwrap();
        assert_eq!(broken.anchor_verified, Some(false));
        assert_eq!(broken.main_agent_note, "unrecoverable anchor");

        // Verify skip_audit_synthesizer helper works on an active audit run.
        service
            .skip_audit_synthesizer(SkipSynthesizerInput {
                review_id: created.review.id,
                audit_id,
                reason: "test skip".to_string(),
            })
            .await
            .expect("skip synthesizer");
    })
    .await;
}

fn drain_review_events(rx: &mut broadcast::Receiver<ReviewEvent>) -> Vec<ReviewEvent> {
    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if ev.event != "presence" {
            events.push(ev);
        }
    }
    events
}

fn drain_workspace_deltas(rx: &mut broadcast::Receiver<WorkspaceDelta>) -> Vec<WorkspaceDelta> {
    let mut deltas = Vec::new();
    while let Ok(delta) = rx.try_recv() {
        deltas.push(delta);
    }
    deltas
}

fn has_review_upserted(deltas: &[WorkspaceDelta], review_id: &str) -> bool {
    deltas.iter().any(|delta| {
        matches!(
            &delta.change,
            WorkspaceDeltaChange::ReviewUpserted(summary) if summary.review.id == review_id
        )
    })
}

fn has_activity_containing(deltas: &[WorkspaceDelta], review_id: &str, needle: &str) -> bool {
    deltas.iter().any(|delta| {
        matches!(
            &delta.change,
            WorkspaceDeltaChange::ActivityAppended(item)
                if item.target_id == review_id && item.detail.contains(needle)
        )
    })
}

fn default_full_audit_seeds() -> Vec<AuditRunSeed> {
    vec![
        AuditRunSeed {
            node_key: NODE_KEY_GATE.to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Gate,
            label: "Gate".to_string(),
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: NODE_KEY_CODEX_FULL.to_string(),
            reviewer: "codex".to_string(),
            node_kind: ReviewAuditNodeKind::Reviewer,
            label: "Codex Full".to_string(),
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: NODE_KEY_PLANNER.to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Planner,
            label: "Planner".to_string(),
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: NODE_KEY_SYNTHESIZER.to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Synthesizer,
            label: "Synthesizer".to_string(),
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
    ]
}

async fn create_ready_review_for_sse(store: &Store, title: &str) -> String {
    let mut lines = Vec::with_capacity(70);
    for idx in 1..=70 {
        lines.push(format!("pub fn f_{idx}() -> usize {{ {idx} }}"));
    }
    let created = store
        .create_review(&CreateReviewRequest {
            project: "krakozhia".to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            title: title.to_string(),
            branch: "feat/sse".to_string(),
            base_ref: "main".to_string(),
            base_sha: "base01".to_string(),
            head_sha: "head01".to_string(),
            files: vec![ReviewFileInput {
                path: "crates/server/src/big.rs".to_string(),
                change_type: FileChangeType::Added,
                language: "rust".to_string(),
                added_lines: 70,
                after_content: lines.join("\n") + "\n",
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .expect("create review");
    store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: created.review.id.clone(),
                revision: 1,
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "https://kb.example.test",
        )
        .await
        .expect("save notes");
    created.review.id
}

fn codex_only_audit_seeds() -> Vec<AuditRunSeed> {
    vec![
        AuditRunSeed {
            node_key: NODE_KEY_GATE.to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Gate,
            label: "Gate".to_string(),
            status: ReviewAuditRunStatus::Completed,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: NODE_KEY_CODEX_FULL.to_string(),
            reviewer: "codex".to_string(),
            node_kind: ReviewAuditNodeKind::Reviewer,
            label: "Codex Full".to_string(),
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: NODE_KEY_SYNTHESIZER.to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Synthesizer,
            label: "Synthesizer".to_string(),
            status: ReviewAuditRunStatus::Skipped,
            ..Default::default()
        },
    ]
}

fn test_service(store: &Store, hub: &Arc<EventHub>) -> ReviewGraphService {
    let publisher = AuditEventPublisher::new(
        store.clone(),
        Arc::clone(hub),
        "https://kb.example.test".to_string(),
        "https://temporal.example.test".to_string(),
        "default".to_string(),
    );
    ReviewGraphService::new(store.clone(), publisher)
}

#[tokio::test]
async fn review_graph_service_publishes_gate_plan_anchors_and_synthesis_events() {
    run_with_test_db(|store| async move {
        let hub = Arc::new(EventHub::new(WorkspaceHealthMeta::default()));
        let service = test_service(&store, &hub);

        let review_id = create_ready_review_for_sse(&store, "SSE lifecycle").await;
        let audit_id = store
            .create_audit(
                &review_id,
                &StartAuditRequest {
                    revision: 1,
                    mode: ReviewAuditMode::Full,
                    ..Default::default()
                },
                &default_full_audit_seeds(),
                &[],
                false,
            )
            .await
            .expect("create audit")
            .detail
            .expect("audit detail")
            .audit
            .id;
        store
            .set_audit_workflow_run(&audit_id, "review-audit-sse", "run-sse-1")
            .await
            .expect("set workflow run");
        let expected_wf_url = "https://temporal.example.test/namespaces/default/workflows/review-audit-sse/run-sse-1/history";

        let mut rev_sub = hub.subscribe_review(&review_id, true);
        let mut ws_sub = hub.subscribe_workspace();
        let _ = drain_review_events(&mut rev_sub.rx);
        let _ = drain_workspace_deltas(&mut ws_sub.rx);

        // 1. plan_audit_gate
        let gate = service
            .plan_audit_gate(PlanAuditGateInput {
                review_id: review_id.clone(),
                audit_id: audit_id.clone(),
                revision: 1,
                mode: ReviewAuditMode::Full,
                base_revision: 0,
            })
            .await
            .expect("plan gate");
        let gate_events = drain_review_events(&mut rev_sub.rx);
        let gate_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(gate_events.len(), 1);
        assert_eq!(gate_events[0].event, "audit.updated");
        let gate_detail = gate_events[0]
            .audit_detail
            .as_deref()
            .expect("gate audit_detail");
        assert_eq!(gate_detail.workflow_url, expected_wf_url);
        assert!(gate_detail.runs.iter().any(|r| {
            r.node_key == NODE_KEY_GATE && r.status == ReviewAuditRunStatus::Completed
        }));
        assert!(has_review_upserted(&gate_deltas, &review_id));

        // 2. apply_audit_plan (fallback plan updates planner stage_message and session_id)
        let plan = build_deterministic_fallback_plan(&gate, "fallback test");
        service
            .apply_audit_plan(ApplyAuditPlanInput {
                review_id: review_id.clone(),
                audit_id: audit_id.clone(),
                gate,
                plan: plan.clone(),
                planner_session_id: "sess_plan".to_string(),
                planner_error: "fallback test".to_string(),
            })
            .await
            .expect("apply plan");
        let plan_events = drain_review_events(&mut rev_sub.rx);
        let plan_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(plan_events.len(), 1);
        assert_eq!(plan_events[0].event, "audit.updated");
        let plan_detail = plan_events[0]
            .audit_detail
            .as_deref()
            .expect("plan audit_detail");
        let planner_run = plan_detail
            .runs
            .iter()
            .find(|r| r.node_key == NODE_KEY_PLANNER)
            .expect("planner run");
        assert_eq!(planner_run.status, ReviewAuditRunStatus::Completed);
        assert_eq!(planner_run.stage_message, "Fallback plan applied");
        assert_eq!(planner_run.session_id, "sess_plan");
        assert!(
            plan_detail
                .runs
                .iter()
                .any(|r| r.node_kind == ReviewAuditNodeKind::Specialist)
        );
        assert!(has_review_upserted(&plan_deltas, &review_id));

        // Seed findings on codex:full and one specialist, then clear anchor_verified on one.
        let after_codex = store
            .complete_audit_run(
                &review_id,
                &audit_id,
                NODE_KEY_CODEX_FULL,
                &CompleteAuditRunRequest {
                    session_id: "sess_codex".to_string(),
                    summary_md: "ok".to_string(),
                    findings: vec![
                        RawFindingInput {
                            severity: ReviewFindingSeverity::High,
                            likelihood: ReviewFindingLikelihood::High,
                            category: ReviewFindingCategory::Bug,
                            file_path: "crates/server/src/big.rs".to_string(),
                            side: ReviewFindingSide::After,
                            start_line: 10,
                            end_line: 10,
                            title: "Primary bug".to_string(),
                            body_md: "Real".to_string(),
                            ..Default::default()
                        },
                        RawFindingInput {
                            severity: ReviewFindingSeverity::Low,
                            likelihood: ReviewFindingLikelihood::Low,
                            category: ReviewFindingCategory::Other,
                            file_path: "missing/file.rs".to_string(),
                            side: ReviewFindingSide::After,
                            start_line: 50,
                            end_line: 50,
                            title: "Bad anchor".to_string(),
                            body_md: "Missing".to_string(),
                            ..Default::default()
                        },
                    ],
                },
            )
            .await
            .expect("complete codex");
        let canonical_id = after_codex.findings[0].id;
        let broken_id = after_codex.findings[1].id;
        let mut dup_id = 0_i64;
        for sel in &plan.selected {
            let findings = if sel.lens == LENS_CORRECTNESS_SECURITY {
                vec![RawFindingInput {
                    severity: ReviewFindingSeverity::High,
                    likelihood: ReviewFindingLikelihood::Medium,
                    category: ReviewFindingCategory::Bug,
                    file_path: "crates/server/src/big.rs".to_string(),
                    side: ReviewFindingSide::After,
                    start_line: 10,
                    end_line: 10,
                    title: "Dup bug".to_string(),
                    body_md: "Same".to_string(),
                    ..Default::default()
                }]
            } else {
                Vec::new()
            };
            let detail = store
                .complete_audit_run(
                    &review_id,
                    &audit_id,
                    &sel.node_key,
                    &CompleteAuditRunRequest {
                        session_id: format!("sess_{}", sel.lens),
                        summary_md: "ok".to_string(),
                        findings,
                    },
                )
                .await
                .expect("complete specialist");
            if sel.lens == LENS_CORRECTNESS_SECURITY {
                dup_id = detail
                    .findings
                    .iter()
                    .find(|f| f.title == "Dup bug")
                    .expect("dup finding")
                    .id;
            }
        }
        sqlx::query("UPDATE review_findings SET anchor_verified = NULL WHERE id = $1")
            .bind(broken_id)
            .execute(store.pool())
            .await
            .expect("clear anchor_verified");
        let _ = drain_review_events(&mut rev_sub.rx);
        let _ = drain_workspace_deltas(&mut ws_sub.rx);

        // 3a. validate_audit_anchors with verdicts emits audit.updated and no workspace delta.
        let _ = service
            .validate_audit_anchors(ValidateAnchorsInput {
                review_id: review_id.clone(),
                audit_id: audit_id.clone(),
                revision: 1,
            })
            .await
            .expect("validate anchors");
        let anchor_events = drain_review_events(&mut rev_sub.rx);
        let anchor_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(anchor_events.len(), 1);
        assert_eq!(anchor_events[0].event, "audit.updated");
        assert!(anchor_events[0].audit_detail.is_some());
        assert!(anchor_deltas.is_empty());

        // 3b. validate_audit_anchors with zero changed verdicts emits no event.
        let _ = service
            .validate_audit_anchors(ValidateAnchorsInput {
                review_id: review_id.clone(),
                audit_id: audit_id.clone(),
                revision: 1,
            })
            .await
            .expect("validate anchors unchanged");
        assert!(drain_review_events(&mut rev_sub.rx).is_empty());
        assert!(drain_workspace_deltas(&mut ws_sub.rx).is_empty());

        // 4a. apply_audit_synthesis (success)
        service
            .apply_audit_synthesis(ApplyAuditSynthesisInput {
                review_id: review_id.clone(),
                audit_id: audit_id.clone(),
                output: SynthesizerOutput {
                    session_id: "sess_synth".to_string(),
                    summary_md: "Merged".to_string(),
                    clusters: vec![SynthesizerCluster {
                        canonical_finding_id: canonical_id,
                        duplicate_ids: vec![dup_id],
                        found_by_nodes: vec![],
                    }],
                    dismissals: vec![],
                    failed_message: String::new(),
                },
            })
            .await
            .expect("apply synthesis ok");
        let synth_events = drain_review_events(&mut rev_sub.rx);
        let synth_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(synth_events.len(), 1);
        assert_eq!(synth_events[0].event, "audit.updated");
        let synth_detail = synth_events[0]
            .audit_detail
            .as_deref()
            .expect("synth detail");
        assert!(synth_detail.runs.iter().any(|r| {
            r.node_key == NODE_KEY_SYNTHESIZER && r.status == ReviewAuditRunStatus::Completed
        }));
        assert!(
            synth_detail
                .findings
                .iter()
                .any(|f| f.id == dup_id && f.duplicate_of_id == Some(canonical_id))
        );
        assert!(has_review_upserted(&synth_deltas, &review_id));

        // 4b. apply_audit_synthesis (failure)
        service
            .apply_audit_synthesis(ApplyAuditSynthesisInput {
                review_id: review_id.clone(),
                audit_id: audit_id.clone(),
                output: SynthesizerOutput {
                    session_id: "sess_synth_fail".to_string(),
                    failed_message: "synth crashed".to_string(),
                    ..Default::default()
                },
            })
            .await
            .expect("apply synthesis failed");
        let synth_fail_events = drain_review_events(&mut rev_sub.rx);
        let synth_fail_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(synth_fail_events.len(), 1);
        assert_eq!(synth_fail_events[0].event, "audit.updated");
        assert!(
            synth_fail_events[0]
                .audit_detail
                .as_deref()
                .expect("synth fail detail")
                .runs
                .iter()
                .any(|r| {
                    r.node_key == NODE_KEY_SYNTHESIZER && r.status == ReviewAuditRunStatus::Failed
                })
        );
        assert!(has_activity_containing(
            &synth_fail_deltas,
            &review_id,
            "synthesizer failed"
        ));

        // 5. skip_audit_synthesizer
        service
            .skip_audit_synthesizer(SkipSynthesizerInput {
                review_id: review_id.clone(),
                audit_id,
                reason: "skipped in test".to_string(),
            })
            .await
            .expect("skip synthesizer");
        let skip_events = drain_review_events(&mut rev_sub.rx);
        let skip_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(skip_events.len(), 1);
        assert_eq!(skip_events[0].event, "audit.updated");
        assert!(
            skip_events[0]
                .audit_detail
                .as_deref()
                .expect("skip detail")
                .runs
                .iter()
                .any(|r| {
                    r.node_key == NODE_KEY_SYNTHESIZER && r.status == ReviewAuditRunStatus::Skipped
                })
        );
        assert!(has_review_upserted(&skip_deltas, &review_id));
    })
    .await;
}

#[tokio::test]
async fn review_graph_service_finalize_publishes_status_and_agent_wakeup_matrix() {
    run_with_test_db(|store| async move {
        let hub = Arc::new(EventHub::new(WorkspaceHealthMeta::default()));
        let service = test_service(&store, &hub);
        let mut ws_sub = hub.subscribe_workspace();

        // awaiting_triage -> audit.updated + agent_review.ready_for_triage + 1 activity delta.
        let triage_review_id = create_ready_review_for_sse(&store, "SSE awaiting_triage").await;
        let triage_audit_id = store
            .create_audit(
                &triage_review_id,
                &StartAuditRequest {
                    revision: 1,
                    mode: ReviewAuditMode::Full,
                    ..Default::default()
                },
                &codex_only_audit_seeds(),
                &[],
                false,
            )
            .await
            .expect("create awaiting_triage audit")
            .detail
            .expect("detail")
            .audit
            .id;
        store
            .complete_audit_run(
                &triage_review_id,
                &triage_audit_id,
                NODE_KEY_CODEX_FULL,
                &CompleteAuditRunRequest {
                    session_id: "sess_triage".to_string(),
                    summary_md: "found issue".to_string(),
                    findings: vec![RawFindingInput {
                        severity: ReviewFindingSeverity::High,
                        likelihood: ReviewFindingLikelihood::High,
                        category: ReviewFindingCategory::Bug,
                        file_path: "crates/server/src/big.rs".to_string(),
                        side: ReviewFindingSide::After,
                        start_line: 10,
                        end_line: 10,
                        title: "Bug".to_string(),
                        body_md: "Real defect".to_string(),
                        ..Default::default()
                    }],
                },
            )
            .await
            .expect("complete codex with finding");
        let mut triage_sub = hub.subscribe_review(&triage_review_id, true);
        let _ = drain_review_events(&mut triage_sub.rx);
        let _ = drain_workspace_deltas(&mut ws_sub.rx);
        let triage_fin = service
            .finalize_audit(FinalizeAuditInput {
                review_id: triage_review_id.clone(),
                audit_id: triage_audit_id,
                failed_reviewers: Vec::new(),
            })
            .await
            .expect("finalize awaiting_triage");
        assert_eq!(triage_fin.status, ReviewAuditStatus::AwaitingTriage);
        let triage_events = drain_review_events(&mut triage_sub.rx);
        let triage_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(triage_events.len(), 2);
        assert_eq!(triage_events[0].event, "audit.updated");
        assert_eq!(triage_events[0].audit_status, "awaiting_triage");
        assert_eq!(triage_events[1].event, "agent_review.ready_for_triage");
        assert!(triage_events[1].audit_detail.is_some());
        assert_eq!(
            triage_deltas
                .iter()
                .filter(|d| matches!(d.change, WorkspaceDeltaChange::ActivityAppended(_)))
                .count(),
            1
        );
        assert!(has_activity_containing(
            &triage_deltas,
            &triage_review_id,
            "awaiting_triage"
        ));

        // awaiting_human -> audit.updated only, no ready_for_triage, no activity delta.
        let human_review_id = create_ready_review_for_sse(&store, "SSE awaiting_human").await;
        let mut human_seeds = codex_only_audit_seeds();
        human_seeds.push(AuditRunSeed {
            node_key: "agy:correctness-security".to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Specialist,
            label: "Correctness & Security".to_string(),
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        });
        let human_audit_id = store
            .create_audit(
                &human_review_id,
                &StartAuditRequest {
                    revision: 1,
                    mode: ReviewAuditMode::Full,
                    ..Default::default()
                },
                &human_seeds,
                &[],
                false,
            )
            .await
            .expect("create awaiting_human audit")
            .detail
            .expect("detail")
            .audit
            .id;
        store
            .complete_audit_run(
                &human_review_id,
                &human_audit_id,
                NODE_KEY_CODEX_FULL,
                &CompleteAuditRunRequest {
                    session_id: "sess_human".to_string(),
                    summary_md: "clean".to_string(),
                    findings: Vec::new(),
                },
            )
            .await
            .expect("complete clean codex");
        let mut human_sub = hub.subscribe_review(&human_review_id, true);
        let _ = drain_review_events(&mut human_sub.rx);
        let _ = drain_workspace_deltas(&mut ws_sub.rx);
        let human_fin = service
            .finalize_audit(FinalizeAuditInput {
                review_id: human_review_id.clone(),
                audit_id: human_audit_id,
                failed_reviewers: vec![FailedReviewerRun {
                    reviewer: "agy".to_string(),
                    node_key: "agy:correctness-security".to_string(),
                    error: "specialist crashed".to_string(),
                }],
            })
            .await
            .expect("finalize awaiting_human");
        assert_eq!(human_fin.status, ReviewAuditStatus::AwaitingHuman);
        let human_events = drain_review_events(&mut human_sub.rx);
        let human_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(human_events.len(), 1);
        assert_eq!(human_events[0].event, "audit.updated");
        assert_eq!(human_events[0].audit_status, "awaiting_human");
        assert!(
            human_deltas
                .iter()
                .all(|d| !matches!(d.change, WorkspaceDeltaChange::ActivityAppended(_)))
        );

        // completed -> audit.updated + activity delta, no ready_for_triage.
        let completed_review_id = create_ready_review_for_sse(&store, "SSE completed").await;
        let completed_audit_id = store
            .create_audit(
                &completed_review_id,
                &StartAuditRequest {
                    revision: 1,
                    mode: ReviewAuditMode::Full,
                    ..Default::default()
                },
                &codex_only_audit_seeds(),
                &[],
                false,
            )
            .await
            .expect("create completed audit")
            .detail
            .expect("detail")
            .audit
            .id;
        store
            .complete_audit_run(
                &completed_review_id,
                &completed_audit_id,
                NODE_KEY_CODEX_FULL,
                &CompleteAuditRunRequest {
                    session_id: "sess_clean".to_string(),
                    summary_md: "clean".to_string(),
                    findings: Vec::new(),
                },
            )
            .await
            .expect("complete clean codex");
        let mut comp_sub = hub.subscribe_review(&completed_review_id, true);
        let _ = drain_review_events(&mut comp_sub.rx);
        let _ = drain_workspace_deltas(&mut ws_sub.rx);
        let comp_fin = service
            .finalize_audit(FinalizeAuditInput {
                review_id: completed_review_id.clone(),
                audit_id: completed_audit_id,
                failed_reviewers: Vec::new(),
            })
            .await
            .expect("finalize completed");
        assert_eq!(comp_fin.status, ReviewAuditStatus::Completed);
        let comp_events = drain_review_events(&mut comp_sub.rx);
        let comp_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(comp_events.len(), 1);
        assert_eq!(comp_events[0].event, "audit.updated");
        assert_eq!(comp_events[0].audit_status, "completed");
        assert!(has_activity_containing(
            &comp_deltas,
            &completed_review_id,
            "completed"
        ));

        // failed -> audit.updated + activity delta, no ready_for_triage.
        let failed_review_id = create_ready_review_for_sse(&store, "SSE failed").await;
        let failed_audit_id = store
            .create_audit(
                &failed_review_id,
                &StartAuditRequest {
                    revision: 1,
                    mode: ReviewAuditMode::Full,
                    ..Default::default()
                },
                &codex_only_audit_seeds(),
                &[],
                false,
            )
            .await
            .expect("create failed audit")
            .detail
            .expect("detail")
            .audit
            .id;
        let mut fail_sub = hub.subscribe_review(&failed_review_id, true);
        let _ = drain_review_events(&mut fail_sub.rx);
        let _ = drain_workspace_deltas(&mut ws_sub.rx);
        let fail_fin = service
            .finalize_audit(FinalizeAuditInput {
                review_id: failed_review_id.clone(),
                audit_id: failed_audit_id,
                failed_reviewers: vec![FailedReviewerRun {
                    reviewer: "codex".to_string(),
                    node_key: NODE_KEY_CODEX_FULL.to_string(),
                    error: "codex crashed".to_string(),
                }],
            })
            .await
            .expect("finalize failed");
        assert_eq!(fail_fin.status, ReviewAuditStatus::Failed);
        let fail_events = drain_review_events(&mut fail_sub.rx);
        let fail_deltas = drain_workspace_deltas(&mut ws_sub.rx);
        assert_eq!(fail_events.len(), 1);
        assert_eq!(fail_events[0].event, "audit.updated");
        assert_eq!(fail_events[0].audit_status, "failed");
        assert!(has_activity_containing(
            &fail_deltas,
            &failed_review_id,
            "failed"
        ));
    })
    .await;
}

#[tokio::test]
async fn review_graph_service_cancelled_audit_emits_no_events() {
    run_with_test_db(|store| async move {
        let hub = Arc::new(EventHub::new(WorkspaceHealthMeta::default()));
        let service = test_service(&store, &hub);

        let cancelled_review_id = create_ready_review_for_sse(&store, "SSE cancelled").await;
        let cancelled_audit_id = store
            .create_audit(
                &cancelled_review_id,
                &StartAuditRequest {
                    revision: 1,
                    mode: ReviewAuditMode::Full,
                    ..Default::default()
                },
                &default_full_audit_seeds(),
                &[],
                false,
            )
            .await
            .expect("create cancelled audit")
            .detail
            .expect("detail")
            .audit
            .id;
        let seeded = store
            .complete_audit_run(
                &cancelled_review_id,
                &cancelled_audit_id,
                NODE_KEY_CODEX_FULL,
                &CompleteAuditRunRequest {
                    session_id: "sess_before_cancel".to_string(),
                    summary_md: "ok".to_string(),
                    findings: vec![RawFindingInput {
                        severity: ReviewFindingSeverity::Low,
                        likelihood: ReviewFindingLikelihood::Low,
                        category: ReviewFindingCategory::Other,
                        file_path: "crates/server/src/big.rs".to_string(),
                        side: ReviewFindingSide::After,
                        start_line: 10,
                        end_line: 10,
                        title: "Pending anchor".to_string(),
                        body_md: "Check cancel guard".to_string(),
                        ..Default::default()
                    }],
                },
            )
            .await
            .expect("seed finding before cancel");
        let pending_finding_id = seeded.findings[0].id;
        sqlx::query("UPDATE review_findings SET anchor_verified = NULL WHERE id = $1")
            .bind(pending_finding_id)
            .execute(store.pool())
            .await
            .expect("clear anchor_verified");

        store
            .cancel_audit_in_db(&cancelled_review_id, &cancelled_audit_id, "test cancel")
            .await
            .expect("cancel audit");

        let mut cancel_sub = hub.subscribe_review(&cancelled_review_id, true);
        let mut ws_sub = hub.subscribe_workspace();
        let _ = drain_review_events(&mut cancel_sub.rx);
        let _ = drain_workspace_deltas(&mut ws_sub.rx);

        let gate = service
            .plan_audit_gate(PlanAuditGateInput {
                review_id: cancelled_review_id.clone(),
                audit_id: cancelled_audit_id.clone(),
                revision: 1,
                mode: ReviewAuditMode::Full,
                base_revision: 0,
            })
            .await
            .expect("cancelled gate");
        let plan = build_deterministic_fallback_plan(&gate, "cancelled");
        service
            .apply_audit_plan(ApplyAuditPlanInput {
                review_id: cancelled_review_id.clone(),
                audit_id: cancelled_audit_id.clone(),
                gate,
                plan,
                planner_session_id: "sess_cancel".to_string(),
                planner_error: String::new(),
            })
            .await
            .expect("cancelled plan");
        let _ = service
            .validate_audit_anchors(ValidateAnchorsInput {
                review_id: cancelled_review_id.clone(),
                audit_id: cancelled_audit_id.clone(),
                revision: 1,
            })
            .await
            .expect("cancelled validate anchors");
        service
            .apply_audit_synthesis(ApplyAuditSynthesisInput {
                review_id: cancelled_review_id.clone(),
                audit_id: cancelled_audit_id.clone(),
                output: SynthesizerOutput {
                    session_id: "sess_cancel_synth".to_string(),
                    ..Default::default()
                },
            })
            .await
            .expect("cancelled synthesis");
        service
            .skip_audit_synthesizer(SkipSynthesizerInput {
                review_id: cancelled_review_id.clone(),
                audit_id: cancelled_audit_id.clone(),
                reason: "cancelled".to_string(),
            })
            .await
            .expect("cancelled skip");
        let _ = service
            .finalize_audit(FinalizeAuditInput {
                review_id: cancelled_review_id.clone(),
                audit_id: cancelled_audit_id.clone(),
                failed_reviewers: Vec::new(),
            })
            .await
            .expect("cancelled finalize");

        let after_detail = store
            .get_audit_detail(&cancelled_review_id, &cancelled_audit_id)
            .await
            .expect("load cancelled audit");
        assert_eq!(after_detail.findings[0].anchor_verified, None);
        assert!(drain_review_events(&mut cancel_sub.rx).is_empty());
        assert!(drain_workspace_deltas(&mut ws_sub.rx).is_empty());
    })
    .await;
}
