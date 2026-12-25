use krakozhia_protocol::audit::{
    ReviewAuditMode, ReviewAuditRunStatus, ReviewAuditStatus, ReviewerScope, SpecialistLens,
    StartAuditRequest, SynthesizerCluster, SynthesizerDismissal, SynthesizerOutput,
    TriageDecisionInput, TriageFindingsRequest,
};
use krakozhia_protocol::finding::{ReviewFindingCategory, ReviewFindingTriageStatus};
use krakozhia_protocol::review::{
    FileChangeType, ReviewFileInput, ReviewStatus, SaveReviewNotesRequest,
};
use krakozhia_protocol::temporal::{PlannedSpecialist, VerifiedFinding};
use krakozhia_store::test_support::TestDb;
use krakozhia_store::{
    NewRevisionParams, SaveAuditResultInput, SavePlanResult, SaveStepResult, SaveSynthesisResult,
    SkillFilter, StepFindingRecord, StoreError, UpsertSkillMetadataParams, UpsertSkillOutcome,
};

fn sample_params(title: &str, snapshot_key: &str) -> NewRevisionParams {
    NewRevisionParams {
        title: title.to_string(),
        snapshot_key: snapshot_key.to_string(),
        files: vec![ReviewFileInput {
            path: "src/lib.rs".to_string(),
            change_type: FileChangeType::Modified,
            language: "rust".to_string(),
            added_lines: 5,
            deleted_lines: 2,
            before_content: "fn old() {}\n".to_string(),
            after_content: "fn a() {}\nfn b() {}\nfn c() {}\n".to_string(),
            unified_diff: "@@ -1 +1,3 @@\n-fn old() {}\n+fn a() {}\n+fn b() {}\n+fn c() {}\n"
                .to_string(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[tokio::test]
async fn migration_046_replaces_legacy_tables_with_jsonb_reviews() {
    let db = TestDb::new_before("046_jsonb_reviews.sql").await;
    db.store.migrate().await.unwrap();

    let (has_reviews,): (bool,) =
        sqlx::query_as("SELECT to_regclass(current_schema() || '.reviews') IS NOT NULL")
            .fetch_one(db.store.pool())
            .await
            .unwrap();
    assert!(has_reviews);

    for old_table in [
        "review_revisions",
        "review_files",
        "review_audits",
        "review_audit_runs",
        "review_findings",
        "review_audit_prompt_history",
    ] {
        let (exists,): (bool,) =
            sqlx::query_as("SELECT to_regclass(current_schema() || '.' || $1) IS NOT NULL")
                .bind(old_table)
                .fetch_one(db.store.pool())
                .await
                .unwrap();
        assert!(!exists, "legacy table {old_table} should be dropped");
    }

    db.drop_schema().await;
}

#[tokio::test]
async fn review_ordering_save_audit_idempotency_retry_cas_and_triage_guards() {
    let db = TestDb::new().await;
    let r_arch = db
        .store
        .create_review(
            "krakozhia",
            &sample_params("Archived", "revisions/a/1/snapshot.tar.zst"),
        )
        .await
        .unwrap();
    db.store
        .update_review_status(&r_arch.review.id, ReviewStatus::Archived, None)
        .await
        .unwrap();

    let r_app = db
        .store
        .create_review(
            "krakozhia",
            &sample_params("Approved", "revisions/b/1/snapshot.tar.zst"),
        )
        .await
        .unwrap();
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: r_app.review.id.clone(),
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "https://example.test",
        )
        .await
        .unwrap();
    db.store
        .update_review_status(&r_app.review.id, ReviewStatus::Approved, Some(1))
        .await
        .unwrap();

    let r_open = db
        .store
        .create_review(
            "krakozhia",
            &sample_params("Open", "revisions/c/1/snapshot.tar.zst"),
        )
        .await
        .unwrap();
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: r_open.review.id.clone(),
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "https://example.test",
        )
        .await
        .unwrap();

    let listed = db.store.list_reviews(None, None, true, 50).await.unwrap();
    let ids: Vec<&str> = listed.iter().map(|r| r.review.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            r_open.review.id.as_str(),
            r_app.review.id.as_str(),
            r_arch.review.id.as_str()
        ]
    );

    let audit = db
        .store
        .create_audit(
            &r_open.review.id,
            &StartAuditRequest {
                revision: 1,
                mode: ReviewAuditMode::Full,
                ..Default::default()
            },
            ReviewerScope::Both,
            false,
            false,
        )
        .await
        .unwrap();
    let audit_id = audit.detail.unwrap().audit.id;

    let save_input = SaveAuditResultInput {
        review_id: r_open.review.id.clone(),
        audit_id: audit_id.clone(),
        plan: Some(SavePlanResult {
            planned: vec![PlannedSpecialist {
                lens: SpecialistLens::CorrectnessSecurity,
                focus_bullets: Vec::new(),
                target_bundles: Vec::new(),
                assigned_skills: Vec::new(),
            }],
            ..Default::default()
        }),
        steps: vec![
            SaveStepResult {
                step: krakozhia_protocol::audit::ReviewStep::Codex,
                succeeded: true,
                error_message: String::new(),
                findings: vec![
                    StepFindingRecord {
                        step: krakozhia_protocol::audit::ReviewStep::Codex,
                        finding: VerifiedFinding {
                            title: "Root bug".to_string(),
                            category: ReviewFindingCategory::Bug,
                            anchor_verified: true,
                            ..Default::default()
                        },
                    },
                    StepFindingRecord {
                        step: krakozhia_protocol::audit::ReviewStep::Codex,
                        finding: VerifiedFinding {
                            title: "Noise".to_string(),
                            category: ReviewFindingCategory::Standards,
                            anchor_verified: false,
                            ..Default::default()
                        },
                    },
                ],
                prompt_key: "audits/a/prompts/codex-full/attempt-1-t.json.zst".to_string(),
                session_id: String::new(),
                started_at: None,
                finished_at: None,
            },
            SaveStepResult {
                step: krakozhia_protocol::audit::ReviewStep::CorrectnessSecurity,
                succeeded: false,
                error_message: "boom".to_string(),
                findings: Vec::new(),
                prompt_key: String::new(),
                session_id: String::new(),
                started_at: None,
                finished_at: None,
            },
        ],
        synthesis: Some(SaveSynthesisResult {
            output: Some(SynthesizerOutput {
                summary_md: "Merged".to_string(),
                clusters: vec![SynthesizerCluster {
                    canonical_finding_id: 1,
                    duplicate_ids: vec![],
                    found_by_nodes: vec!["codex:full".to_string()],
                }],
                dismissals: vec![SynthesizerDismissal {
                    finding_id: 2,
                    reason: "unanchored".to_string(),
                }],
                failed_message: String::new(),
            }),
            ..Default::default()
        }),
        first_finding_id: 1,
        ..Default::default()
    };
    let saved = db.store.save_audit_result(&save_input).await.unwrap();
    assert!(saved.changed);
    assert_eq!(saved.detail.audit.status, ReviewAuditStatus::AwaitingTriage);
    assert_eq!(
        saved.detail.findings[1].triage_status,
        ReviewFindingTriageStatus::Dismissed
    );
    assert!(
        !db.store
            .save_audit_result(&save_input)
            .await
            .unwrap()
            .changed
    );

    // Retry allowlist and CAS revert.
    let reset = db
        .store
        .reset_step_for_retry(
            &r_open.review.id,
            &audit_id,
            krakozhia_protocol::audit::ReviewStep::CorrectnessSecurity,
        )
        .await
        .unwrap();
    assert_eq!(reset.detail.audit.status, ReviewAuditStatus::Reviewing);
    assert!(
        db.store
            .revert_step_retry(
                &r_open.review.id,
                &audit_id,
                krakozhia_protocol::audit::ReviewStep::CorrectnessSecurity,
                reset.previous_audit_status,
                &reset.previous_audit_error,
                &reset.previous_run_error,
            )
            .await
            .unwrap()
    );
    let after = db
        .store
        .get_audit_detail(&r_open.review.id, &audit_id)
        .await
        .unwrap();
    assert_eq!(after.audit.status, ReviewAuditStatus::AwaitingTriage);
    assert!(
        after
            .runs
            .iter()
            .any(|r| r.node_key == "agy:correctness-security"
                && r.status == ReviewAuditRunStatus::Failed)
    );

    // Duplicate finding ID in triage is rejected.
    let err = db
        .store
        .triage_findings(&TriageFindingsRequest {
            review_id: r_open.review.id.clone(),
            audit_id,
            decisions: vec![
                TriageDecisionInput {
                    finding_id: 1,
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    likelihood: None,
                    duplicate_of_id: None,
                    main_agent_note: String::new(),
                },
                TriageDecisionInput {
                    finding_id: 1,
                    triage_status: ReviewFindingTriageStatus::Dismissed,
                    likelihood: None,
                    duplicate_of_id: None,
                    main_agent_note: String::new(),
                },
            ],
            ..Default::default()
        })
        .await;
    assert!(matches!(err, Err(StoreError::InvalidArgument(_))));

    db.drop_schema().await;
}

#[tokio::test]
async fn skill_metadata_supports_optimistic_overlay_cas() {
    let db = TestDb::new().await;
    let hash = "a".repeat(64);
    let saved = db
        .store
        .upsert_skill_metadata(&UpsertSkillMetadataParams {
            name: "rust-rules".to_string(),
            description: "Rust rules".to_string(),
            languages: Some(vec!["rust".to_string()]),
            overlay_md: Some("v1".to_string()),
            content_hash: hash.clone(),
            artifact_key: format!("skills/rust-rules/{hash}.tar.zst"),
            file_count: 1,
            total_bytes: 64,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(matches!(saved, UpsertSkillOutcome::Saved(_)));

    let mismatch = db
        .store
        .upsert_skill_metadata(&UpsertSkillMetadataParams {
            name: "rust-rules".to_string(),
            description: "Rust rules".to_string(),
            expected_existing_overlay: Some("stale".to_string()),
            content_hash: hash.clone(),
            artifact_key: format!("skills/rust-rules/{hash}.tar.zst"),
            file_count: 1,
            total_bytes: 64,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        mismatch,
        UpsertSkillOutcome::OverlayChanged {
            current_overlay: "v1".to_string()
        }
    );

    assert_eq!(
        db.store
            .list_skills(&SkillFilter::default())
            .await
            .unwrap()
            .len(),
        1
    );
    db.store.delete_skill("rust-rules").await.unwrap();
    assert!(db.store.get_skill_record("rust-rules").await.is_err());

    db.drop_schema().await;
}
