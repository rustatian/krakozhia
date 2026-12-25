use krakozhia_protocol::audit::{
    AuditRunSeed, ReviewAuditGraphEdge, ReviewAuditMode, ReviewAuditNodeKind,
    ReviewAuditPromptPhase, ReviewAuditRunStatus, ReviewAuditStatus, ReviewerScope,
    StartAuditRequest, SynthesizerCluster, SynthesizerDismissal, SynthesizerOutput,
};
use krakozhia_protocol::finding::{
    RawFindingInput, ReviewFindingCategory, ReviewFindingLikelihood, ReviewFindingSeverity,
    ReviewFindingSide, ReviewFindingTriageStatus,
};
use krakozhia_protocol::review::{
    CreateReviewRequest, FileChangeType, ReviewFileInput, ReviewStatus, SaveReviewNotesRequest,
};
use krakozhia_store::test_support::TestDb;
use krakozhia_store::{
    CommitNodeResultParams, RecordNodeFailureParams, SkillFilter, UpsertSkillMetadataParams,
};
use sqlx::Row;

fn sample_review_req(title: &str) -> CreateReviewRequest {
    CreateReviewRequest {
        project: "krakozhia".to_string(),
        title: title.to_string(),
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
async fn migration_045_backfills_reviewer_scope_ignoring_synthesizer_and_drops_skill_blobs() {
    let Some(db) = TestDb::new_before("045_rustfs_artifacts.sql").await else {
        eprintln!("skipping PG integration test: KRAKOZHIA_TEST_DSN unset");
        return;
    };
    let pool = db.store.pool();

    sqlx::query(
        "INSERT INTO reviews (id, project, title, status, current_revision)
         VALUES ('rev_m', 'p', 'Migration Test', 'open', 1)",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO review_revisions (review_id, revision, status)
         VALUES ('rev_m', 1, 'ready')",
    )
    .execute(pool)
    .await
    .unwrap();

    for (aid, nodes) in [
        ("aud_codex", vec!["codex:full", "synthesizer"]),
        ("aud_agy", vec!["planner", "agy:general", "synthesizer"]),
        ("aud_both", vec!["planner", "codex:full", "synthesizer"]),
    ] {
        sqlx::query(
            "INSERT INTO review_audits (id, review_id, revision, mode, status)
             VALUES ($1, 'rev_m', 1, 'full', 'completed')",
        )
        .bind(aid)
        .execute(pool)
        .await
        .unwrap();
        for nk in nodes {
            sqlx::query(
                "INSERT INTO review_audit_runs (audit_id, reviewer, node_key, node_kind, status)
                 VALUES ($1, 'agy', $2, 'reviewer', 'completed')",
            )
            .bind(aid)
            .bind(nk)
            .execute(pool)
            .await
            .unwrap();
        }
    }

    sqlx::query(
        "INSERT INTO review_skills (name, description, content_hash)
         VALUES ('legacy-skill', 'desc', 'abc123')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO review_skill_files (skill_name, rel_path, content, sha256)
         VALUES ('legacy-skill', 'SKILL.md', $1, 'deadbeef')",
    )
    .bind(b"hello".as_slice())
    .execute(pool)
    .await
    .unwrap();

    db.store.migrate().await.unwrap();

    let rows = sqlx::query("SELECT id, reviewer_scope FROM review_audits ORDER BY id ASC")
        .fetch_all(pool)
        .await
        .unwrap();
    let scopes: Vec<(String, String)> = rows
        .into_iter()
        .map(|r| (r.get("id"), r.get("reviewer_scope")))
        .collect();
    assert_eq!(
        scopes,
        vec![
            ("aud_agy".to_string(), "agy_only".to_string()),
            ("aud_both".to_string(), "both".to_string()),
            ("aud_codex".to_string(), "codex_only".to_string()),
        ]
    );

    let (skill_count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM review_skills")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(skill_count, 0);

    let (has_old_table,): (bool,) =
        sqlx::query_as("SELECT to_regclass(current_schema() || '.review_skill_files') IS NOT NULL")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(!has_old_table);

    let recorded = db
        .store
        .record_audit_prompt_key(
            "aud_codex",
            "codex:full",
            ReviewAuditPromptPhase::Pass1,
            "audits/aud_codex/prompts/codex-full/attempt-1-tok.json.zst",
        )
        .await
        .unwrap();
    assert_eq!(recorded.attempt, 1);

    db.drop_schema().await;
}

#[tokio::test]
async fn audit_transitions_are_idempotent_and_unnest_batches_work() {
    let Some(db) = TestDb::new().await else {
        eprintln!("skipping PG integration test: KRAKOZHIA_TEST_DSN unset");
        return;
    };
    let created = db
        .store
        .create_review(&sample_review_req("Audit Idempotency"))
        .await
        .unwrap();
    let review_id = created.review.id;
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: review_id.clone(),
                revision: 1,
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "https://example.test",
        )
        .await
        .unwrap();

    let runs = vec![
        AuditRunSeed {
            node_key: "gate".to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Gate,
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: "codex:full".to_string(),
            reviewer: "codex".to_string(),
            node_kind: ReviewAuditNodeKind::Reviewer,
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: "agy:general".to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Reviewer,
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: "synthesizer".to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Synthesizer,
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
    ];
    let audit = db
        .store
        .create_audit(
            &review_id,
            &StartAuditRequest {
                revision: 1,
                mode: ReviewAuditMode::Full,
                ..Default::default()
            },
            ReviewerScope::Both,
            &runs,
            &[],
            false,
        )
        .await
        .unwrap()
        .detail
        .unwrap();
    let audit_id = audit.audit.id;
    assert_eq!(audit.audit.reviewer_scope, ReviewerScope::Both);

    let edges = vec![ReviewAuditGraphEdge {
        from_node: "gate".to_string(),
        to_node: "codex:full".to_string(),
        label: "full".to_string(),
        style: String::new(),
    }];
    let patch_runs = vec![AuditRunSeed {
        node_key: "gate".to_string(),
        reviewer: "agy".to_string(),
        node_kind: ReviewAuditNodeKind::Gate,
        status: ReviewAuditRunStatus::Completed,
        ..Default::default()
    }];
    assert!(
        db.store
            .apply_graph_patch(&review_id, &audit_id, &patch_runs, &edges, None)
            .await
            .unwrap()
            .changed
    );
    assert!(
        !db.store
            .apply_graph_patch(&review_id, &audit_id, &patch_runs, &edges, None)
            .await
            .unwrap()
            .changed
    );

    let commit_params = CommitNodeResultParams {
        review_id: review_id.clone(),
        audit_id: audit_id.clone(),
        revision: 1,
        node_key: "codex:full".to_string(),
        reviewer: "codex".to_string(),
        session_id: "sess-1".to_string(),
        summary_md: "Found two issues".to_string(),
        findings: vec![
            RawFindingInput {
                title: "Issue A".to_string(),
                severity: ReviewFindingSeverity::High,
                likelihood: ReviewFindingLikelihood::High,
                category: ReviewFindingCategory::Bug,
                file_path: "src/lib.rs".to_string(),
                side: ReviewFindingSide::After,
                start_line: 1,
                end_line: 2,
                body_md: "Details A".to_string(),
                ..Default::default()
            },
            RawFindingInput {
                title: "Issue B".to_string(),
                severity: ReviewFindingSeverity::Low,
                likelihood: ReviewFindingLikelihood::Low,
                category: ReviewFindingCategory::Standards,
                file_path: "src/lib.rs".to_string(),
                side: ReviewFindingSide::After,
                start_line: 2,
                end_line: 3,
                body_md: "Details B".to_string(),
                ..Default::default()
            },
        ],
        prompt_key: "audits/a/prompts/codex-full/attempt-1-t1.json.zst".to_string(),
    };
    let committed = db.store.commit_node_result(&commit_params).await.unwrap();
    assert!(committed.changed);
    assert_eq!(committed.detail.findings.len(), 2);
    assert!(
        !db.store
            .commit_node_result(&commit_params)
            .await
            .unwrap()
            .changed
    );

    let f1 = committed.detail.findings[0].id;
    let f2 = committed.detail.findings[1].id;
    assert!(
        db.store
            .set_finding_anchor_verifications(&review_id, &audit_id, &[(f1, true), (f2, false)])
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        db.store
            .set_finding_anchor_verifications(&review_id, &audit_id, &[(f1, true), (f2, false)])
            .await
            .unwrap()
            .is_none()
    );

    let synth_out = SynthesizerOutput {
        summary_md: "Merged".to_string(),
        clusters: vec![SynthesizerCluster {
            canonical_finding_id: f1,
            duplicate_ids: vec![],
            found_by_nodes: vec!["codex:full".to_string(), "agy:general".to_string()],
        }],
        dismissals: vec![SynthesizerDismissal {
            finding_id: f2,
            reason: "noise".to_string(),
        }],
        failed_message: String::new(),
    };
    let synth_res = db
        .store
        .apply_audit_synthesis(&review_id, &audit_id, "synthesizer", &synth_out, "s2", "p2")
        .await
        .unwrap();
    assert!(synth_res.changed);
    assert_eq!(
        synth_res
            .detail
            .findings
            .iter()
            .find(|f| f.id == f2)
            .unwrap()
            .triage_status,
        ReviewFindingTriageStatus::Dismissed
    );
    assert!(
        !db.store
            .apply_audit_synthesis(&review_id, &audit_id, "synthesizer", &synth_out, "s2", "p2")
            .await
            .unwrap()
            .changed
    );

    let fail_params = RecordNodeFailureParams {
        review_id: review_id.clone(),
        audit_id: audit_id.clone(),
        node_key: "agy:general".to_string(),
        reviewer: "agy".to_string(),
        phase: ReviewAuditPromptPhase::Pass1,
        error: "timed out".to_string(),
        session_id: "agy-s1".to_string(),
        prompt_key: "audits/a/prompts/agy-general/attempt-1-t2.json.zst".to_string(),
    };
    assert!(
        db.store
            .record_node_failure(&fail_params)
            .await
            .unwrap()
            .changed
    );
    assert!(
        !db.store
            .record_node_failure(&fail_params)
            .await
            .unwrap()
            .changed
    );

    let fin = db
        .store
        .finalize_audit(&review_id, &audit_id, &[])
        .await
        .unwrap();
    assert!(fin.changed);
    assert_eq!(fin.detail.audit.status, ReviewAuditStatus::AwaitingTriage);
    assert!(
        !db.store
            .finalize_audit(&review_id, &audit_id, &[])
            .await
            .unwrap()
            .changed
    );

    db.drop_schema().await;
}

#[tokio::test]
async fn list_reviews_include_archived_and_skill_metadata_lifecycle() {
    let Some(db) = TestDb::new().await else {
        eprintln!("skipping PG integration test: KRAKOZHIA_TEST_DSN unset");
        return;
    };
    let active = db
        .store
        .create_review(&sample_review_req("Active"))
        .await
        .unwrap();
    let archived = db
        .store
        .create_review(&sample_review_req("Archived"))
        .await
        .unwrap();
    db.store
        .update_review_status(&archived.review.id, ReviewStatus::Archived, None)
        .await
        .unwrap();

    let only_active = db.store.list_reviews(None, None, false, 50).await.unwrap();
    assert_eq!(only_active.len(), 1);
    assert_eq!(only_active[0].review.id, active.review.id);

    let with_archived = db.store.list_reviews(None, None, true, 50).await.unwrap();
    assert_eq!(with_archived.len(), 2);

    let saved = db
        .store
        .upsert_skill_metadata(&UpsertSkillMetadataParams {
            name: "rust-rules".to_string(),
            description: "Rust engineering rules".to_string(),
            languages: Some(vec!["rust".to_string()]),
            content_hash: "a".repeat(64),
            artifact_key: format!("skills/rust-rules/{}.tar.zst", "a".repeat(64)),
            file_count: 2,
            total_bytes: 128,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.file_count, 2);
    let listed = db.store.list_skills(&SkillFilter::default()).await.unwrap();
    assert_eq!(listed.len(), 1);
    let fetched = db.store.get_skill_record("rust-rules").await.unwrap();
    assert_eq!(fetched.summary.total_bytes, 128);
    db.store.delete_skill("rust-rules").await.unwrap();
    assert!(db.store.get_skill_record("rust-rules").await.is_err());

    db.drop_schema().await;
}
