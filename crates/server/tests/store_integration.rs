//! PostgreSQL integration tests isolated per schema using `KRAKOZHIA_TEST_DSN`.

use krakozhia_api::types::{
    AddRevisionRequest, CompleteAuditRunRequest, CreateReviewRequest, FailedReviewerRun,
    FileChangeType, FinalizeAuditRequest, InjectedContextItem, MarkFindingsFixedRequest,
    RawFindingInput, ReviewAuditGraphEdge, ReviewAuditNodeKind, ReviewAuditPromptPhase,
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewDiagram, ReviewDiagramEdge, ReviewDiagramGroup,
    ReviewDiagramNode, ReviewFileInput, ReviewFindingCategory, ReviewFindingHumanDecision,
    ReviewFindingLikelihood, ReviewFindingReference, ReviewFindingSeverity, ReviewFindingSide,
    ReviewFindingTriageStatus, ReviewSkillFilePayload, ReviewStatus, SaveReviewNotesRequest,
    SetFindingDecisionRequest, StageConfirmedRequest, StartAuditRequest, SubmitFixPlanRequest,
    SynthesizerCluster, SynthesizerDismissal, SynthesizerOutput, TriageDecisionInput,
    TriageFindingsRequest, UpdateAuditRunStatusRequest, UpsertReviewSkillRequest,
};
use krakozhia_server::store::anchors::verify_finding_anchor;
use krakozhia_server::store::audits::AuditRunSeed;
use krakozhia_server::store::skills::SkillFilter;
use krakozhia_server::store::{Store, StoreError};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use std::str::FromStr;
use uuid::Uuid;

struct TestDb {
    schema: String,
    admin_pool: PgPool,
    store: Store,
}

impl TestDb {
    async fn new_empty() -> Self {
        let dsn = std::env::var("KRAKOZHIA_TEST_DSN")
            .expect("KRAKOZHIA_TEST_DSN must be set for store integration tests");
        let schema = format!("test_{}", Uuid::new_v4().simple());
        assert!(
            schema
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "invalid test schema: {schema}"
        );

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

        Self {
            schema,
            admin_pool,
            store: Store::from_pool(pool),
        }
    }

    async fn migrated() -> Self {
        let db = Self::new_empty().await;
        db.store.migrate().await.expect("run migrations");
        db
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

fn sample_create_request(title: &str) -> CreateReviewRequest {
    CreateReviewRequest {
        project: "krakozhia".to_string(),
        repo_full_name: "rustatian/krakozhia".to_string(),
        title: title.to_string(),
        branch: "feat/store".to_string(),
        base_ref: "main".to_string(),
        base_sha: "base0001".to_string(),
        head_sha: "head0001".to_string(),
        design_doc_md: "# Design\nSafe spec.".to_string(),
        impact_md: "# Impact\nTouches store.".to_string(),
        files: vec![
            ReviewFileInput {
                path: "src/main.rs".to_string(),
                change_type: FileChangeType::Modified,
                language: "rust".to_string(),
                added_lines: 3,
                deleted_lines: 1,
                before_content: "fn main() {\n    old();\n}\n".to_string(),
                after_content: "fn main() {\n    let x = 1;\n    run(x);\n    done();\n}\n"
                    .to_string(),
                unified_diff: "@@ -1,3 +1,5 @@\n fn main() {\n-    old();\n+    let x = 1;\n+    run(x);\n+    done();\n }\n".to_string(),
                ..Default::default()
            },
            ReviewFileInput {
                path: "src/ctx.rs".to_string(),
                change_type: FileChangeType::Context,
                language: "rust".to_string(),
                after_content: "pub fn run(_: i32) {}\n".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

fn skill_md(name: &str, description: &str) -> Vec<u8> {
    format!("---\nname: {name}\ndescription: {description}\n---\n# {name}\nBody.\n").into_bytes()
}

#[tokio::test]
async fn migrate_skips_existing_001_041_042_and_applies_043_impact_md() {
    let db = TestDb::new_empty().await;

    sqlx::raw_sql(include_str!(
        "../src/store/migrations/001_reviews_schema.sql"
    ))
    .execute(db.store.pool())
    .await
    .expect("apply 001");
    sqlx::raw_sql(include_str!(
        "../src/store/migrations/041_drop_non_review_tables.sql"
    ))
    .execute(db.store.pool())
    .await
    .expect("apply 041");
    sqlx::raw_sql(include_str!(
        "../src/store/migrations/042_drop_discussions_and_followups.sql"
    ))
    .execute(db.store.pool())
    .await
    .expect("apply 042");
    sqlx::query(
        "CREATE TABLE schema_migrations (version TEXT PRIMARY KEY, applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW())",
    )
    .execute(db.store.pool())
    .await
    .expect("create schema_migrations");
    for version in [
        "001_reviews_schema.sql",
        "041_drop_non_review_tables.sql",
        "042_drop_discussions_and_followups.sql",
    ] {
        sqlx::query("INSERT INTO schema_migrations (version) VALUES ($1)")
            .bind(version)
            .execute(db.store.pool())
            .await
            .expect("seed schema_migrations");
    }

    sqlx::query("INSERT INTO reviews (id, project, title) VALUES ('rev_pre', 'demo', 'Pre')")
        .execute(db.store.pool())
        .await
        .expect("seed review");
    sqlx::query(
        "INSERT INTO review_revisions (review_id, revision, head_sha, summary_md) VALUES ('rev_pre', 1, 'abc', 'kept')",
    )
    .execute(db.store.pool())
    .await
    .expect("seed revision");

    db.store.migrate().await.expect("run migrate");

    let (impact_md, summary_md): (String, String) = sqlx::query_as(
        "SELECT impact_md, summary_md FROM review_revisions WHERE review_id = 'rev_pre' AND revision = 1",
    )
    .fetch_one(db.store.pool())
    .await
    .expect("read surviving revision");
    assert_eq!(impact_md, "");
    assert_eq!(summary_md, "kept");

    let applied: Vec<(String,)> =
        sqlx::query_as("SELECT version FROM schema_migrations ORDER BY version")
            .fetch_all(db.store.pool())
            .await
            .expect("read applied versions");
    assert_eq!(
        applied.into_iter().map(|r| r.0).collect::<Vec<_>>(),
        vec![
            "001_reviews_schema.sql",
            "041_drop_non_review_tables.sql",
            "042_drop_discussions_and_followups.sql",
            "043_impact_md.sql",
            "044_kb_schema.sql",
        ]
    );

    db.teardown().await;
}

#[tokio::test]
async fn migrate_is_idempotent_on_second_run() {
    let db = TestDb::migrated().await;
    db.store.migrate().await.expect("second migrate succeeds");

    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM schema_migrations")
        .fetch_one(db.store.pool())
        .await
        .expect("count migrations");
    assert_eq!(count, 5);

    db.teardown().await;
}

#[tokio::test]
async fn reviews_crud_persists_impact_md_and_diagram_limits() {
    let db = TestDb::migrated().await;

    let created = db
        .store
        .create_review(&sample_create_request("feat: initial review"))
        .await
        .expect("create review");
    assert_eq!(created.revision.impact_md, "# Impact\nTouches store.");
    assert_eq!(created.files.len(), 2);

    let diagram = ReviewDiagram {
        title: "Flow".to_string(),
        subtitle: "Store write path".to_string(),
        direction: "lr".to_string(),
        groups: vec![ReviewDiagramGroup {
            id: "g1".to_string(),
            title: "Store".to_string(),
            tone: "blue".to_string(),
        }],
        nodes: vec![
            ReviewDiagramNode {
                id: "n1".to_string(),
                group: "g1".to_string(),
                label: "create_review".to_string(),
                detail: "Persists revision 1.".to_string(),
                role: "entry".to_string(),
                references: vec![ReviewFindingReference {
                    file_path: "src/main.rs".to_string(),
                    symbol: "main".to_string(),
                    start_line: 1,
                    end_line: 4,
                    snippet: "fn main() {}".to_string(),
                }],
            },
            ReviewDiagramNode {
                id: "n2".to_string(),
                group: "g1".to_string(),
                label: "save_notes".to_string(),
                detail: "Promotes revision.".to_string(),
                role: "io".to_string(),
                references: Vec::new(),
            },
        ],
        edges: vec![ReviewDiagramEdge {
            from: "n1".to_string(),
            to: "n2".to_string(),
            label: "next".to_string(),
            style: "solid".to_string(),
        }],
    };
    let notes = db
        .store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: created.review.id.clone(),
                summary_md: "Ready overview.".to_string(),
                diagram: Some(diagram.clone()),
                ..Default::default()
            },
            "https://kb.example.test/",
        )
        .await
        .expect("save notes");
    assert_eq!(
        notes.url,
        format!("https://kb.example.test/reviews/{}", created.review.id)
    );
    assert_eq!(notes.status, ReviewStatus::Open);

    let rev2 = db
        .store
        .add_review_revision(
            &created.review.id,
            &AddRevisionRequest {
                head_sha: "head0002".to_string(),
                impact_md: "# Impact\nRev 2.".to_string(),
                files: vec![ReviewFileInput {
                    path: "src/main.rs".to_string(),
                    change_type: FileChangeType::Modified,
                    language: "rust".to_string(),
                    added_lines: 1,
                    after_content: "fn main() {}\n".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await
        .expect("add revision");
    assert_eq!(rev2.revision.revision, 2);
    assert_eq!(rev2.revision.impact_md, "# Impact\nRev 2.");

    let rev1_meta = db
        .store
        .get_review(&created.review.id, Some(1), false)
        .await
        .expect("get rev1 meta");
    assert!(rev1_meta.files.is_empty());
    assert_eq!(rev1_meta.files_meta.len(), 2);
    assert_eq!(rev1_meta.revision.diagram, Some(diagram));

    let updated = db
        .store
        .update_review_status(&created.review.id, ReviewStatus::ChangesRequested, None)
        .await
        .expect("update status");
    assert_eq!(updated.status, ReviewStatus::ChangesRequested);

    let listed = db
        .store
        .list_reviews(Some("krakozhia"), None, 10)
        .await
        .expect("list reviews");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].review.id, created.review.id);

    db.store
        .delete_review(&created.review.id)
        .await
        .expect("delete review");
    let err = db
        .store
        .get_review(&created.review.id, None, false)
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::NotFound(_)), "got {err:?}");

    db.teardown().await;
}

#[tokio::test]
async fn reviews_save_notes_rejects_secret_and_oversized_diagram() {
    let db = TestDb::migrated().await;
    let created = db
        .store
        .create_review(&sample_create_request("feat: limits"))
        .await
        .expect("create review");

    let secret_err = db
        .store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: created.review.id.clone(),
                summary_md: format!("token {}{}", "ghp_", "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890"),
                ..Default::default()
            },
            "https://kb.example.test",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(secret_err, StoreError::InvalidArgument(_)),
        "got {secret_err:?}"
    );

    let too_many_refs: Vec<ReviewFindingReference> = (0..13)
        .map(|i| ReviewFindingReference {
            file_path: "src/main.rs".to_string(),
            symbol: String::new(),
            start_line: 0,
            end_line: 0,
            snippet: format!("line {i}"),
        })
        .collect();
    let refs_err = db
        .store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: created.review.id.clone(),
                summary_md: "ok".to_string(),
                diagram: Some(ReviewDiagram {
                    title: String::new(),
                    subtitle: String::new(),
                    direction: String::new(),
                    groups: Vec::new(),
                    nodes: vec![ReviewDiagramNode {
                        id: "n1".to_string(),
                        group: String::new(),
                        label: "step".to_string(),
                        detail: String::new(),
                        role: String::new(),
                        references: too_many_refs,
                    }],
                    edges: Vec::new(),
                }),
                ..Default::default()
            },
            "",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(refs_err, StoreError::InvalidArgument(_)),
        "got {refs_err:?}"
    );

    let big_snippet_err = db
        .store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: created.review.id.clone(),
                summary_md: "ok".to_string(),
                diagram: Some(ReviewDiagram {
                    title: String::new(),
                    subtitle: String::new(),
                    direction: String::new(),
                    groups: Vec::new(),
                    nodes: vec![ReviewDiagramNode {
                        id: "n1".to_string(),
                        group: String::new(),
                        label: "step".to_string(),
                        detail: String::new(),
                        role: String::new(),
                        references: vec![ReviewFindingReference {
                            file_path: "src/main.rs".to_string(),
                            symbol: String::new(),
                            start_line: 0,
                            end_line: 0,
                            snippet: "x".repeat(8193),
                        }],
                    }],
                    edges: Vec::new(),
                }),
                ..Default::default()
            },
            "",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(big_snippet_err, StoreError::InvalidArgument(_)),
        "got {big_snippet_err:?}"
    );

    let too_many_groups: Vec<ReviewDiagramGroup> = (0..17)
        .map(|i| ReviewDiagramGroup {
            id: format!("g{i}"),
            title: format!("Group {i}"),
            tone: String::new(),
        })
        .collect();
    let groups_err = db
        .store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: created.review.id.clone(),
                summary_md: "ok".to_string(),
                diagram: Some(ReviewDiagram {
                    title: String::new(),
                    subtitle: String::new(),
                    direction: String::new(),
                    groups: too_many_groups,
                    nodes: vec![ReviewDiagramNode {
                        id: "n1".to_string(),
                        group: String::new(),
                        label: "step".to_string(),
                        detail: String::new(),
                        role: String::new(),
                        references: Vec::new(),
                    }],
                    edges: Vec::new(),
                }),
                ..Default::default()
            },
            "",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(groups_err, StoreError::InvalidArgument(_)),
        "got {groups_err:?}"
    );

    let too_many_nodes: Vec<ReviewDiagramNode> = (0..65)
        .map(|i| ReviewDiagramNode {
            id: format!("n{i}"),
            group: String::new(),
            label: format!("Node {i}"),
            detail: String::new(),
            role: String::new(),
            references: Vec::new(),
        })
        .collect();
    let nodes_err = db
        .store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: created.review.id.clone(),
                summary_md: "ok".to_string(),
                diagram: Some(ReviewDiagram {
                    title: String::new(),
                    subtitle: String::new(),
                    direction: String::new(),
                    groups: Vec::new(),
                    nodes: too_many_nodes,
                    edges: Vec::new(),
                }),
                ..Default::default()
            },
            "",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(nodes_err, StoreError::InvalidArgument(_)),
        "got {nodes_err:?}"
    );

    let too_many_edges: Vec<ReviewDiagramEdge> = (0..129)
        .map(|_| ReviewDiagramEdge {
            from: "n1".to_string(),
            to: "n1".to_string(),
            label: String::new(),
            style: String::new(),
        })
        .collect();
    let edges_err = db
        .store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: created.review.id.clone(),
                summary_md: "ok".to_string(),
                diagram: Some(ReviewDiagram {
                    title: String::new(),
                    subtitle: String::new(),
                    direction: String::new(),
                    groups: Vec::new(),
                    nodes: vec![ReviewDiagramNode {
                        id: "n1".to_string(),
                        group: String::new(),
                        label: "step".to_string(),
                        detail: String::new(),
                        role: String::new(),
                        references: Vec::new(),
                    }],
                    edges: too_many_edges,
                }),
                ..Default::default()
            },
            "",
        )
        .await
        .unwrap_err();
    assert!(
        matches!(edges_err, StoreError::InvalidArgument(_)),
        "got {edges_err:?}"
    );

    db.teardown().await;
}

#[tokio::test]
async fn audits_full_delta_run_findings_and_anchors() {
    let db = TestDb::migrated().await;
    let rev = db
        .store
        .create_review(&sample_create_request("feat: audit graph"))
        .await
        .expect("create review");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                summary_md: "Rev 1 ready".to_string(),
                ..Default::default()
            },
            "",
        )
        .await
        .expect("save notes rev 1");

    let created = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &[
                AuditRunSeed {
                    node_key: "codex:full".to_string(),
                    reviewer: "codex".to_string(),
                    node_kind: ReviewAuditNodeKind::Reviewer,
                    label: "Codex Full".to_string(),
                    status: ReviewAuditRunStatus::Queued,
                    ..Default::default()
                },
                AuditRunSeed {
                    node_key: "agy:general".to_string(),
                    reviewer: "agy".to_string(),
                    node_kind: ReviewAuditNodeKind::Reviewer,
                    label: "AGY General".to_string(),
                    status: ReviewAuditRunStatus::Queued,
                    ..Default::default()
                },
            ],
            &[ReviewAuditGraphEdge {
                from_node: "gate".to_string(),
                to_node: "codex:full".to_string(),
                label: "full".to_string(),
                style: "solid".to_string(),
            }],
            true,
        )
        .await
        .expect("create audit");
    assert!(created.created);
    let audit_id = created.detail.expect("detail").audit.id;

    db.store
        .upsert_audit_gate(
            &rev.review.id,
            &audit_id,
            &[AuditRunSeed {
                node_key: "gate".to_string(),
                reviewer: "agy".to_string(),
                node_kind: ReviewAuditNodeKind::Gate,
                label: "Gate".to_string(),
                status: ReviewAuditRunStatus::Completed,
                ..Default::default()
            }],
            &[ReviewAuditGraphEdge {
                from_node: "gate".to_string(),
                to_node: "agy:general".to_string(),
                label: "tiny".to_string(),
                style: "solid".to_string(),
            }],
        )
        .await
        .expect("upsert gate");

    let rec = db
        .store
        .record_audit_prompt(
            &rev.review.id,
            &audit_id,
            "codex:full",
            ReviewAuditPromptPhase::Pass1,
            "Inspect diff carefully.",
            &[InjectedContextItem {
                name: "rust".to_string(),
                kind: "skill".to_string(),
                description: "Rust rules".to_string(),
                content_md: "# Rust".to_string(),
            }],
        )
        .await
        .expect("record prompt");
    assert_eq!(rec.attempt, 1);

    let prompts = db
        .store
        .get_audit_prompts(&rev.review.id, &audit_id)
        .await
        .expect("get prompts");
    assert_eq!(prompts.len(), 1);

    db.store
        .update_audit_run_status(
            &rev.review.id,
            &audit_id,
            "codex:full",
            &UpdateAuditRunStatusRequest {
                status: Some(ReviewAuditRunStatus::Running),
                session_id: "sess-codex-1".to_string(),
                stage_message: "Reading".to_string(),
                ..Default::default()
            },
        )
        .await
        .expect("mark codex running");

    let completed = db
        .store
        .complete_audit_run(
            &rev.review.id,
            &audit_id,
            "codex:full",
            &CompleteAuditRunRequest {
                session_id: "sess-codex-1".to_string(),
                summary_md: "Found regression.".to_string(),
                findings: vec![
                    RawFindingInput {
                        severity: ReviewFindingSeverity::High,
                        likelihood: ReviewFindingLikelihood::High,
                        category: ReviewFindingCategory::Bug,
                        file_path: "src/main.rs".to_string(),
                        side: ReviewFindingSide::After,
                        start_line: 2,
                        end_line: 3,
                        title: "Breaks untouched e2e test".to_string(),
                        body_md: "Changes contract used by tutor spec.".to_string(),
                        references: vec![ReviewFindingReference {
                            file_path: "e2e/tutor.spec.ts".to_string(),
                            symbol: "tutor navigation".to_string(),
                            start_line: 297,
                            end_line: 299,
                            snippet: "expect(items).toHaveCount(5)".to_string(),
                        }],
                        ..Default::default()
                    },
                    RawFindingInput {
                        severity: ReviewFindingSeverity::Low,
                        category: ReviewFindingCategory::Other,
                        file_path: "missing/file.rs".to_string(),
                        side: ReviewFindingSide::After,
                        start_line: 10,
                        end_line: 10,
                        title: "Unanchored noise".to_string(),
                        body_md: "Missing file.".to_string(),
                        ..Default::default()
                    },
                ],
            },
        )
        .await
        .expect("complete codex");
    assert_eq!(completed.findings.len(), 2);
    assert_eq!(completed.findings[0].anchor_verified, Some(true));
    assert_eq!(
        completed.findings[0].references[0].file_path,
        "e2e/tutor.spec.ts"
    );
    assert_eq!(completed.findings[0].references[0].start_line, 297);
    assert_eq!(completed.findings[1].anchor_verified, Some(false));

    assert!(verify_finding_anchor(
        "src/main.rs",
        ReviewFindingSide::After,
        2,
        2,
        "let   x = 1;",
        &rev.files
    ));
    assert!(verify_finding_anchor(
        "src/main.rs",
        ReviewFindingSide::After,
        5,
        5,
        "run(x);",
        &rev.files
    ));
    assert!(!verify_finding_anchor(
        "src/main.rs",
        ReviewFindingSide::After,
        1,
        1,
        "does_not_exist()",
        &rev.files
    ));
    assert!(verify_finding_anchor(
        "",
        ReviewFindingSide::General,
        0,
        0,
        "",
        &rev.files
    ));
    assert!(!verify_finding_anchor(
        "",
        ReviewFindingSide::After,
        1,
        1,
        "",
        &rev.files
    ));

    db.store
        .complete_audit_run(
            &rev.review.id,
            &audit_id,
            "agy:general",
            &CompleteAuditRunRequest {
                session_id: "sess-agy-1".to_string(),
                summary_md: "Same issue.".to_string(),
                findings: vec![RawFindingInput {
                    severity: ReviewFindingSeverity::High,
                    category: ReviewFindingCategory::Bug,
                    file_path: "src/main.rs".to_string(),
                    side: ReviewFindingSide::After,
                    start_line: 3,
                    end_line: 3,
                    title: "Duplicate regression".to_string(),
                    body_md: "Matches codex finding.".to_string(),
                    ..Default::default()
                }],
            },
        )
        .await
        .expect("complete agy");

    let before_synth = db
        .store
        .get_audit_detail(&rev.review.id, &audit_id)
        .await
        .expect("detail before synth");
    let f_codex = before_synth.findings[0].id;
    let f_noise = before_synth.findings[1].id;
    let f_agy = before_synth.findings[2].id;

    db.store
        .apply_audit_plan(
            &rev.review.id,
            &audit_id,
            &[AuditRunSeed {
                node_key: "synthesizer".to_string(),
                reviewer: "agy".to_string(),
                node_kind: ReviewAuditNodeKind::Synthesizer,
                label: "Synthesizer".to_string(),
                status: ReviewAuditRunStatus::Queued,
                ..Default::default()
            }],
            &[],
            None,
        )
        .await
        .expect("seed synthesizer");

    let synth_res = db
        .store
        .apply_audit_synthesis(
            &rev.review.id,
            &audit_id,
            "synthesizer",
            &SynthesizerOutput {
                session_id: "sess-synth".to_string(),
                summary_md: "Merged duplicates.".to_string(),
                clusters: vec![SynthesizerCluster {
                    canonical_finding_id: f_codex,
                    duplicate_ids: vec![f_agy],
                    found_by_nodes: vec!["codex:full".to_string(), "agy:general".to_string()],
                }],
                dismissals: vec![SynthesizerDismissal {
                    finding_id: f_noise,
                    reason: "unanchored".to_string(),
                }],
                failed_message: String::new(),
            },
        )
        .await
        .expect("apply synthesis");
    assert!(synth_res.changed);
    let synth = synth_res.detail;
    assert_eq!(
        synth
            .findings
            .iter()
            .find(|f| f.id == f_codex)
            .unwrap()
            .found_by_nodes,
        vec!["agy:general".to_string(), "codex:full".to_string()]
    );
    assert_eq!(
        synth
            .findings
            .iter()
            .find(|f| f.id == f_agy)
            .unwrap()
            .duplicate_of_id,
        Some(f_codex)
    );
    assert_eq!(
        synth
            .findings
            .iter()
            .find(|f| f.id == f_noise)
            .unwrap()
            .triage_status,
        ReviewFindingTriageStatus::Dismissed
    );

    let finalized_res = db
        .store
        .finalize_audit(&rev.review.id, &audit_id, &FinalizeAuditRequest::default())
        .await
        .expect("finalize audit");
    assert!(finalized_res.changed);
    let finalized = finalized_res.detail;
    assert_eq!(finalized.audit.status, ReviewAuditStatus::AwaitingTriage);

    let latest_rev = db
        .store
        .get_latest_audited_revision_before(&rev.review.id, 2)
        .await
        .expect("latest audited before rev 2");
    assert_eq!(latest_rev, Some(1));

    let sessions = db
        .store
        .latest_prior_sessions(&rev.review.id, 2)
        .await
        .expect("prior sessions");
    assert_eq!(
        sessions.get("codex:full").map(String::as_str),
        Some("sess-codex-1")
    );
    assert_eq!(
        sessions.get("agy:general").map(String::as_str),
        Some("sess-agy-1")
    );

    let context = db
        .store
        .get_audit_context(&audit_id)
        .await
        .expect("get audit context");
    assert_eq!(context.review_detail.review.id, rev.review.id);

    db.store
        .add_review_revision(
            &rev.review.id,
            &AddRevisionRequest {
                head_sha: "head0002".to_string(),
                files: vec![ReviewFileInput {
                    path: "src/main.rs".to_string(),
                    change_type: FileChangeType::Modified,
                    after_content: "fn main() {}\n".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await
        .expect("add rev 2");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                revision: 2,
                summary_md: "Rev 2 ready".to_string(),
                step_summary_md: "Delta update".to_string(),
                ..Default::default()
            },
            "",
        )
        .await
        .expect("save notes rev 2");

    let delta = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 2,
                mode: krakozhia_api::types::ReviewAuditMode::Delta,
                base_revision: 1,
                ..Default::default()
            },
            &[AuditRunSeed {
                node_key: "codex:full".to_string(),
                reviewer: "codex".to_string(),
                node_kind: ReviewAuditNodeKind::Reviewer,
                status: ReviewAuditRunStatus::Queued,
                ..Default::default()
            }],
            &[],
            false,
        )
        .await
        .expect("create delta audit");
    let delta_id = delta.detail.expect("delta detail").audit.id;
    let delta_ctx = db
        .store
        .get_audit_context(&delta_id)
        .await
        .expect("delta context");
    assert_eq!(
        delta_ctx.base_detail.as_ref().map(|d| d.revision.revision),
        Some(1)
    );
    assert!(delta_ctx.prior_audit.is_some());

    db.teardown().await;
}

#[tokio::test]
async fn triage_rejects_duplicate_chain_self_duplicate_and_closed_audit() {
    let db = TestDb::migrated().await;
    let rev = db
        .store
        .create_review(&sample_create_request("feat: triage guards"))
        .await
        .expect("create review");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "",
        )
        .await
        .expect("save notes");

    let created = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &[AuditRunSeed {
                node_key: "codex:full".to_string(),
                reviewer: "codex".to_string(),
                node_kind: ReviewAuditNodeKind::Reviewer,
                status: ReviewAuditRunStatus::Queued,
                ..Default::default()
            }],
            &[],
            false,
        )
        .await
        .expect("create audit");
    let audit_id = created.detail.expect("detail").audit.id;
    let after_run = db
        .store
        .complete_audit_run(
            &rev.review.id,
            &audit_id,
            "codex:full",
            &CompleteAuditRunRequest {
                summary_md: "done".to_string(),
                findings: vec![
                    RawFindingInput {
                        severity: ReviewFindingSeverity::High,
                        title: "F1".to_string(),
                        body_md: "B1".to_string(),
                        ..Default::default()
                    },
                    RawFindingInput {
                        severity: ReviewFindingSeverity::Medium,
                        title: "F2".to_string(),
                        body_md: "B2".to_string(),
                        ..Default::default()
                    },
                    RawFindingInput {
                        severity: ReviewFindingSeverity::Low,
                        title: "F3".to_string(),
                        body_md: "B3".to_string(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        )
        .await
        .expect("complete run");
    let (f1, f2, f3) = (
        after_run.findings[0].id,
        after_run.findings[1].id,
        after_run.findings[2].id,
    );

    let self_dup = db
        .store
        .triage_findings(&TriageFindingsRequest {
            review_id: rev.review.id.clone(),
            audit_id: audit_id.clone(),
            summary_md: "bad".to_string(),
            decisions: vec![TriageDecisionInput {
                finding_id: f1,
                triage_status: ReviewFindingTriageStatus::Confirmed,
                likelihood: None,
                duplicate_of_id: Some(f1),
                main_agent_note: String::new(),
            }],
        })
        .await
        .unwrap_err();
    assert!(
        matches!(self_dup, StoreError::InvalidArgument(_)),
        "got {self_dup:?}"
    );

    let chain_dup = db
        .store
        .triage_findings(&TriageFindingsRequest {
            review_id: rev.review.id.clone(),
            audit_id: audit_id.clone(),
            summary_md: "bad chain".to_string(),
            decisions: vec![
                TriageDecisionInput {
                    finding_id: f2,
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    likelihood: None,
                    duplicate_of_id: Some(f1),
                    main_agent_note: String::new(),
                },
                TriageDecisionInput {
                    finding_id: f3,
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    likelihood: None,
                    duplicate_of_id: Some(f2),
                    main_agent_note: String::new(),
                },
            ],
        })
        .await
        .unwrap_err();
    assert!(
        matches!(chain_dup, StoreError::InvalidArgument(_)),
        "got {chain_dup:?}"
    );

    db.store
        .cancel_audit_in_db(&rev.review.id, &audit_id, "cancelled")
        .await
        .expect("cancel audit");
    let closed_err = db
        .store
        .triage_findings(&TriageFindingsRequest {
            review_id: rev.review.id.clone(),
            audit_id,
            summary_md: "too late".to_string(),
            decisions: Vec::new(),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(closed_err, StoreError::Conflict(_)),
        "got {closed_err:?}"
    );

    db.teardown().await;
}

#[tokio::test]
async fn fix_plan_stage_submit_and_mark_fixed_closes_audit() {
    let db = TestDb::migrated().await;
    let rev = db
        .store
        .create_review(&sample_create_request("feat: fix plan"))
        .await
        .expect("create review");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "",
        )
        .await
        .expect("save notes");

    let created = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &[AuditRunSeed {
                node_key: "codex:full".to_string(),
                reviewer: "codex".to_string(),
                node_kind: ReviewAuditNodeKind::Reviewer,
                status: ReviewAuditRunStatus::Queued,
                ..Default::default()
            }],
            &[],
            false,
        )
        .await
        .expect("create audit");
    let audit_id = created.detail.expect("detail").audit.id;
    let run = db
        .store
        .complete_audit_run(
            &rev.review.id,
            &audit_id,
            "codex:full",
            &CompleteAuditRunRequest {
                summary_md: "done".to_string(),
                findings: vec![
                    RawFindingInput {
                        severity: ReviewFindingSeverity::High,
                        title: "Bug A".to_string(),
                        body_md: "Fix A".to_string(),
                        ..Default::default()
                    },
                    RawFindingInput {
                        severity: ReviewFindingSeverity::Low,
                        title: "Style B".to_string(),
                        body_md: "Ignore B".to_string(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        )
        .await
        .expect("complete run");
    let (f_a, f_b) = (run.findings[0].id, run.findings[1].id);

    db.store
        .triage_findings(&TriageFindingsRequest {
            review_id: rev.review.id.clone(),
            audit_id: audit_id.clone(),
            summary_md: "One confirmed.".to_string(),
            decisions: vec![
                TriageDecisionInput {
                    finding_id: f_a,
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    likelihood: None,
                    duplicate_of_id: None,
                    main_agent_note: "Confirmed bug".to_string(),
                },
                TriageDecisionInput {
                    finding_id: f_b,
                    triage_status: ReviewFindingTriageStatus::Dismissed,
                    likelihood: None,
                    duplicate_of_id: None,
                    main_agent_note: "Not needed".to_string(),
                },
            ],
        })
        .await
        .expect("triage");

    let staged = db
        .store
        .stage_confirmed_findings(
            &rev.review.id,
            &StageConfirmedRequest {
                audit_id: audit_id.clone(),
            },
        )
        .await
        .expect("stage confirmed");
    assert_eq!(staged.audit.status, ReviewAuditStatus::AwaitingHuman);
    assert_eq!(
        staged
            .findings
            .iter()
            .find(|f| f.id == f_a)
            .unwrap()
            .human_decision,
        ReviewFindingHumanDecision::Approved
    );

    let after_toggle = db
        .store
        .set_finding_decision(
            f_b,
            &SetFindingDecisionRequest {
                decision: ReviewFindingHumanDecision::Rejected,
            },
        )
        .await
        .expect("set finding decision");
    assert_eq!(
        after_toggle
            .findings
            .iter()
            .find(|f| f.id == f_b)
            .unwrap()
            .human_decision,
        ReviewFindingHumanDecision::Rejected
    );

    let submitted = db
        .store
        .submit_fix_plan(
            &rev.review.id,
            &SubmitFixPlanRequest {
                audit_id: audit_id.clone(),
                approved_finding_ids: Vec::new(),
                use_queued: true,
            },
        )
        .await
        .expect("submit queued fix plan");
    assert_eq!(submitted.audit.status, ReviewAuditStatus::FixesApproved);

    db.store
        .add_review_revision(
            &rev.review.id,
            &AddRevisionRequest {
                head_sha: "head0002".to_string(),
                files: vec![ReviewFileInput {
                    path: "src/main.rs".to_string(),
                    change_type: FileChangeType::Modified,
                    after_content: "fn main() { fixed(); }\n".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .await
        .expect("add rev 2");

    let fixed = db
        .store
        .mark_findings_fixed(&MarkFindingsFixedRequest {
            review_id: rev.review.id.clone(),
            finding_ids: vec![f_a],
            fixed_in_revision: 2,
        })
        .await
        .expect("mark findings fixed");
    assert!(fixed.completed_audit);
    assert_eq!(fixed.detail.audit.status, ReviewAuditStatus::Completed);
    assert_eq!(
        fixed
            .detail
            .findings
            .iter()
            .find(|f| f.id == f_a)
            .unwrap()
            .fixed_in_revision,
        2
    );

    db.teardown().await;
}

#[tokio::test]
async fn skills_upsert_list_filter_and_delete_not_found() {
    let db = TestDb::migrated().await;

    let created = db
        .store
        .upsert_skill(
            "Rust-Check",
            &UpsertReviewSkillRequest {
                project: Some("krakozhia".to_string()),
                languages: Some(vec!["rs".to_string()]),
                path_patterns: Some(vec!["crates/**/*.rs".to_string()]),
                lenses: Some(vec!["correctness-security".to_string()]),
                overlay_md: Some("Focus on error handling.".to_string()),
                enabled: Some(true),
                files: vec![ReviewSkillFilePayload {
                    rel_path: "SKILL.md".to_string(),
                    content: skill_md("rust-check", "Checks Rust safety invariants"),
                    executable: false,
                    sha256: String::new(),
                }],
            },
        )
        .await
        .expect("upsert skill");
    assert_eq!(created.name, "rust-check");
    assert_eq!(created.languages, vec!["rust".to_string()]);
    assert_eq!(created.file_count, 1);
    assert!(created.has_overlay);
    assert!(!created.content_hash.is_empty());

    let detail = db.store.get_skill("rust-check").await.expect("get skill");
    assert_eq!(detail.files.len(), 1);
    assert_eq!(detail.files[0].rel_path, "SKILL.md");

    let matched = db
        .store
        .list_skills(&SkillFilter {
            project: Some("krakozhia".to_string()),
            include_general: true,
            languages: vec!["rust".to_string()],
            include_language_agnostic: true,
            file_paths: vec!["crates/server/src/store/mod.rs".to_string()],
            lens: Some("correctness-security".to_string()),
            ..Default::default()
        })
        .await
        .expect("list matching skills");
    assert_eq!(matched.len(), 1);

    let miss = db
        .store
        .list_skills(&SkillFilter {
            project: Some("krakozhia".to_string()),
            languages: vec!["go".to_string()],
            file_paths: vec!["internal/main.go".to_string()],
            ..Default::default()
        })
        .await
        .expect("list non-matching skills");
    assert!(miss.is_empty());

    db.store
        .delete_skill("rust-check")
        .await
        .expect("delete existing skill");
    let err = db.store.delete_skill("rust-check").await.unwrap_err();
    assert!(matches!(err, StoreError::NotFound(_)), "got {err:?}");
    assert!(err.to_string().contains("not found"), "message: {err}");

    db.teardown().await;
}

#[tokio::test]
async fn workspace_snapshot_excludes_archived_and_sorts_recent() {
    let db = TestDb::migrated().await;

    let first = db
        .store
        .create_review(&sample_create_request("feat: first"))
        .await
        .expect("create first");
    let second = db
        .store
        .create_review(&sample_create_request("feat: second"))
        .await
        .expect("create second");
    let archived = db
        .store
        .create_review(&sample_create_request("feat: archived"))
        .await
        .expect("create archived");

    db.store
        .update_review_status(&archived.review.id, ReviewStatus::Archived, None)
        .await
        .expect("archive review");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: first.review.id.clone(),
                summary_md: "Touch first last".to_string(),
                ..Default::default()
            },
            "",
        )
        .await
        .expect("save notes first");

    let snap = db
        .store
        .workspace_snapshot(10, 10)
        .await
        .expect("workspace snapshot");
    let ids: Vec<&str> = snap.reviews.iter().map(|r| r.review.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![first.review.id.as_str(), second.review.id.as_str()]
    );
    assert_eq!(snap.projects.len(), 1);
    assert_eq!(snap.projects[0].open_reviews, 2);

    let summary = db
        .store
        .review_summary(&first.review.id)
        .await
        .expect("review summary");
    assert_eq!(summary.file_count, 1);

    db.teardown().await;
}

#[tokio::test]
async fn create_review_rejects_secret_in_impact_md() {
    let db = TestDb::migrated().await;
    let mut req = sample_create_request("feat: secret impact");
    let fake_key = format!("AKIA{}", "IOSFODNN7EXAMPLE");
    req.impact_md = fake_key.clone();

    let err = db.store.create_review(&req).await.unwrap_err();
    assert!(matches!(err, StoreError::InvalidArgument(_)), "got {err:?}");
    assert!(
        !err.to_string().contains(&fake_key),
        "error leaked secret: {err}"
    );

    db.teardown().await;
}

#[tokio::test]
async fn triage_rejects_persisted_duplicate_chain_and_duplicate_approval() {
    let db = TestDb::migrated().await;
    let rev = db
        .store
        .create_review(&sample_create_request("feat: persisted dup chain"))
        .await
        .expect("create review");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "",
        )
        .await
        .expect("save notes");
    let created = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &[AuditRunSeed {
                node_key: "codex:full".to_string(),
                reviewer: "codex".to_string(),
                node_kind: ReviewAuditNodeKind::Reviewer,
                status: ReviewAuditRunStatus::Queued,
                ..Default::default()
            }],
            &[],
            false,
        )
        .await
        .expect("create audit");
    let audit_id = created.detail.expect("detail").audit.id;
    let after_run = db
        .store
        .complete_audit_run(
            &rev.review.id,
            &audit_id,
            "codex:full",
            &CompleteAuditRunRequest {
                summary_md: "done".to_string(),
                findings: vec![
                    RawFindingInput {
                        severity: ReviewFindingSeverity::High,
                        title: "F1".to_string(),
                        body_md: "B1".to_string(),
                        ..Default::default()
                    },
                    RawFindingInput {
                        severity: ReviewFindingSeverity::Medium,
                        title: "F2".to_string(),
                        body_md: "B2".to_string(),
                        ..Default::default()
                    },
                    RawFindingInput {
                        severity: ReviewFindingSeverity::Low,
                        title: "F3".to_string(),
                        body_md: "B3".to_string(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        )
        .await
        .expect("complete run");
    let (f1, f2, f3) = (
        after_run.findings[0].id,
        after_run.findings[1].id,
        after_run.findings[2].id,
    );

    db.store
        .triage_findings(&TriageFindingsRequest {
            review_id: rev.review.id.clone(),
            audit_id: audit_id.clone(),
            summary_md: "Mark f2 duplicate of f1.".to_string(),
            decisions: vec![
                TriageDecisionInput {
                    finding_id: f1,
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    likelihood: None,
                    duplicate_of_id: None,
                    main_agent_note: "primary".to_string(),
                },
                TriageDecisionInput {
                    finding_id: f2,
                    triage_status: ReviewFindingTriageStatus::Dismissed,
                    likelihood: None,
                    duplicate_of_id: Some(f1),
                    main_agent_note: "dup of f1".to_string(),
                },
            ],
        })
        .await
        .expect("first triage");

    let persisted_chain_err = db
        .store
        .triage_findings(&TriageFindingsRequest {
            review_id: rev.review.id.clone(),
            audit_id: audit_id.clone(),
            summary_md: "Chain f3 to f2.".to_string(),
            decisions: vec![TriageDecisionInput {
                finding_id: f3,
                triage_status: ReviewFindingTriageStatus::Dismissed,
                likelihood: None,
                duplicate_of_id: Some(f2),
                main_agent_note: "dup of f2".to_string(),
            }],
        })
        .await
        .unwrap_err();
    assert!(
        matches!(persisted_chain_err, StoreError::InvalidArgument(_)),
        "got {persisted_chain_err:?}"
    );

    let reverse_chain_err = db
        .store
        .triage_findings(&TriageFindingsRequest {
            review_id: rev.review.id.clone(),
            audit_id: audit_id.clone(),
            summary_md: "Chain f1 to f3 while f2 duplicates f1.".to_string(),
            decisions: vec![TriageDecisionInput {
                finding_id: f1,
                triage_status: ReviewFindingTriageStatus::Dismissed,
                likelihood: None,
                duplicate_of_id: Some(f3),
                main_agent_note: "dup of f3".to_string(),
            }],
        })
        .await
        .unwrap_err();
    assert!(
        matches!(reverse_chain_err, StoreError::InvalidArgument(_)),
        "got {reverse_chain_err:?}"
    );

    let dup_decision_err = db
        .store
        .set_finding_decision(
            f2,
            &SetFindingDecisionRequest {
                decision: ReviewFindingHumanDecision::Approved,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(dup_decision_err, StoreError::InvalidArgument(_)),
        "got {dup_decision_err:?}"
    );

    let dup_plan_err = db
        .store
        .submit_fix_plan(
            &rev.review.id,
            &SubmitFixPlanRequest {
                audit_id,
                approved_finding_ids: vec![f2],
                use_queued: false,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(dup_plan_err, StoreError::InvalidArgument(_)),
        "got {dup_plan_err:?}"
    );

    db.teardown().await;
}

#[tokio::test]
async fn update_review_status_enforces_approval_guards() {
    let db = TestDb::migrated().await;
    let rev = db
        .store
        .create_review(&sample_create_request("feat: approval guards"))
        .await
        .expect("create review");

    let missing_rev_err = db
        .store
        .update_review_status(&rev.review.id, ReviewStatus::Approved, None)
        .await
        .unwrap_err();
    assert!(
        matches!(missing_rev_err, StoreError::InvalidArgument(_)),
        "got {missing_rev_err:?}"
    );

    let draft_err = db
        .store
        .update_review_status(&rev.review.id, ReviewStatus::Approved, Some(1))
        .await
        .unwrap_err();
    assert!(
        matches!(draft_err, StoreError::Conflict(_)),
        "got {draft_err:?}"
    );

    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "",
        )
        .await
        .expect("save notes rev 1");

    let mismatch_err = db
        .store
        .update_review_status(&rev.review.id, ReviewStatus::Approved, Some(2))
        .await
        .unwrap_err();
    assert!(
        matches!(mismatch_err, StoreError::Conflict(_)),
        "got {mismatch_err:?}"
    );

    let created = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &[AuditRunSeed {
                node_key: "codex:full".to_string(),
                reviewer: "codex".to_string(),
                node_kind: ReviewAuditNodeKind::Reviewer,
                status: ReviewAuditRunStatus::Queued,
                ..Default::default()
            }],
            &[],
            false,
        )
        .await
        .expect("create active audit");
    let audit_id = created.detail.expect("detail").audit.id;

    let active_audit_err = db
        .store
        .update_review_status(&rev.review.id, ReviewStatus::Approved, Some(1))
        .await
        .unwrap_err();
    assert!(
        matches!(active_audit_err, StoreError::Conflict(_)),
        "got {active_audit_err:?}"
    );

    db.store
        .cancel_audit_in_db(&rev.review.id, &audit_id, "cancelled")
        .await
        .expect("cancel audit");

    db.store
        .update_review_status(&rev.review.id, ReviewStatus::Archived, None)
        .await
        .expect("archive review");
    let archived_err = db
        .store
        .update_review_status(&rev.review.id, ReviewStatus::Approved, Some(1))
        .await
        .unwrap_err();
    assert!(
        matches!(archived_err, StoreError::Conflict(_)),
        "got {archived_err:?}"
    );

    db.store
        .update_review_status(&rev.review.id, ReviewStatus::Open, None)
        .await
        .expect("reopen review");
    let approved = db
        .store
        .update_review_status(&rev.review.id, ReviewStatus::Approved, Some(1))
        .await
        .expect("approve ready review");
    assert_eq!(approved.status, ReviewStatus::Approved);

    db.teardown().await;
}

#[tokio::test]
async fn reset_audit_run_for_retry_rejects_gate_planner_and_disallowed_audit_statuses() {
    let db = TestDb::migrated().await;
    let rev = db
        .store
        .create_review(&sample_create_request("feat: retry guards"))
        .await
        .expect("create review");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "",
        )
        .await
        .expect("save notes");

    let created = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &[
                AuditRunSeed {
                    node_key: "gate".to_string(),
                    reviewer: "agy".to_string(),
                    node_kind: ReviewAuditNodeKind::Gate,
                    label: "Gate".to_string(),
                    status: ReviewAuditRunStatus::Failed,
                    ..Default::default()
                },
                AuditRunSeed {
                    node_key: "planner".to_string(),
                    reviewer: "agy".to_string(),
                    node_kind: ReviewAuditNodeKind::Planner,
                    label: "Planner".to_string(),
                    status: ReviewAuditRunStatus::Failed,
                    ..Default::default()
                },
                AuditRunSeed {
                    node_key: "codex:full".to_string(),
                    reviewer: "codex".to_string(),
                    node_kind: ReviewAuditNodeKind::Reviewer,
                    label: "Codex Full".to_string(),
                    status: ReviewAuditRunStatus::Failed,
                    ..Default::default()
                },
            ],
            &[],
            false,
        )
        .await
        .expect("create audit");
    let audit_id = created.detail.expect("detail").audit.id;

    // Gate and planner nodes must be rejected with InvalidArgument.
    for node_key in ["gate", "planner"] {
        let err = db
            .store
            .reset_audit_run_for_retry(&rev.review.id, &audit_id, node_key)
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::InvalidArgument(_)),
            "node {node_key} got {err:?}"
        );
    }

    // Disallowed audit statuses must be rejected with Conflict.
    for status in ["reviewing", "completed", "cancelled"] {
        sqlx::query("UPDATE review_audits SET status = $2 WHERE id = $1")
            .bind(&audit_id)
            .bind(status)
            .execute(db.store.pool())
            .await
            .expect("force audit status");
        let err = db
            .store
            .reset_audit_run_for_retry(&rev.review.id, &audit_id, "codex:full")
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::Conflict(_)),
            "status {status} got {err:?}"
        );
    }

    // Allowed failed audit status resets codex:full to queued.
    sqlx::query("UPDATE review_audits SET status = 'failed' WHERE id = $1")
        .bind(&audit_id)
        .execute(db.store.pool())
        .await
        .expect("set audit failed");
    let reset = db
        .store
        .reset_audit_run_for_retry(&rev.review.id, &audit_id, "codex:full")
        .await
        .expect("retry failed reviewer on failed audit");
    assert_eq!(reset.detail.audit.status, ReviewAuditStatus::Reviewing);

    db.teardown().await;
}

#[tokio::test]
async fn update_audit_run_status_rejects_overwriting_terminal_run_status() {
    let db = TestDb::migrated().await;
    let rev = db
        .store
        .create_review(&sample_create_request("feat: terminal run guard"))
        .await
        .expect("create review");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "",
        )
        .await
        .expect("save notes");

    let created = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &[
                AuditRunSeed {
                    node_key: "codex:full".to_string(),
                    reviewer: "codex".to_string(),
                    node_kind: ReviewAuditNodeKind::Reviewer,
                    status: ReviewAuditRunStatus::Failed,
                    ..Default::default()
                },
                AuditRunSeed {
                    node_key: "agy:general".to_string(),
                    reviewer: "agy".to_string(),
                    node_kind: ReviewAuditNodeKind::Reviewer,
                    status: ReviewAuditRunStatus::Completed,
                    ..Default::default()
                },
            ],
            &[],
            false,
        )
        .await
        .expect("create audit");
    let audit_id = created.detail.expect("detail").audit.id;

    for node_key in ["codex:full", "agy:general"] {
        let err = db
            .store
            .update_audit_run_status(
                &rev.review.id,
                &audit_id,
                node_key,
                &UpdateAuditRunStatusRequest {
                    status: Some(ReviewAuditRunStatus::Running),
                    stage_message: "stale heartbeat".to_string(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::Conflict(_)),
            "node {node_key} got {err:?}"
        );
    }

    db.teardown().await;
}

#[tokio::test]
async fn create_review_rejects_secret_in_file_with_omitted_reason() {
    let db = TestDb::migrated().await;
    let fake_key = format!("AKIA{}", "IOSFODNN7EXAMPLE");
    let mut req = sample_create_request("feat: secret in omitted file");
    req.files = vec![ReviewFileInput {
        path: "assets/blob.bin".to_string(),
        change_type: FileChangeType::Added,
        omitted_reason: "binary".to_string(),
        after_content: format!("key={fake_key}\n"),
        ..Default::default()
    }];

    let err = db.store.create_review(&req).await.unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidArgument(_)),
        "expected InvalidArgument for secret in omitted file, got {err:?}"
    );

    db.teardown().await;
}

#[tokio::test]
async fn set_finding_anchor_verifications_handles_empty_active_and_cancelled_audits() {
    let db = TestDb::migrated().await;
    let rev = db
        .store
        .create_review(&sample_create_request("feat: anchor verdict contract"))
        .await
        .expect("create review");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                revision: 1,
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "https://kb.example.test",
        )
        .await
        .expect("save notes");

    let created = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &[AuditRunSeed {
                node_key: "codex:full".to_string(),
                reviewer: "codex".to_string(),
                node_kind: ReviewAuditNodeKind::Reviewer,
                label: "Codex Full".to_string(),
                status: ReviewAuditRunStatus::Running,
                ..Default::default()
            }],
            &[],
            false,
        )
        .await
        .expect("create audit");
    let audit_id = created.detail.expect("detail").audit.id;

    let empty = db
        .store
        .set_finding_anchor_verifications(&rev.review.id, &audit_id, &[])
        .await
        .expect("empty verdicts");
    assert_eq!(empty, None);

    let completed = db
        .store
        .complete_audit_run(
            &rev.review.id,
            &audit_id,
            "codex:full",
            &CompleteAuditRunRequest {
                session_id: "sess-1".to_string(),
                summary_md: "ok".to_string(),
                findings: vec![RawFindingInput {
                    severity: ReviewFindingSeverity::Low,
                    likelihood: ReviewFindingLikelihood::Low,
                    category: ReviewFindingCategory::Other,
                    file_path: "src/lib.rs".to_string(),
                    side: ReviewFindingSide::After,
                    start_line: 1,
                    end_line: 1,
                    title: "Anchor target".to_string(),
                    body_md: "Check".to_string(),
                    ..Default::default()
                }],
            },
        )
        .await
        .expect("complete run");
    let finding_id = completed.findings[0].id;
    sqlx::query("UPDATE review_findings SET anchor_verified = NULL WHERE id = $1")
        .bind(finding_id)
        .execute(db.store.pool())
        .await
        .expect("clear anchor_verified");

    let active_status = db
        .store
        .set_finding_anchor_verifications(&rev.review.id, &audit_id, &[(finding_id, false)])
        .await
        .expect("active verdicts");
    assert_eq!(active_status, Some(ReviewAuditStatus::Queued));
    let after_active = db
        .store
        .get_audit_detail(&rev.review.id, &audit_id)
        .await
        .expect("load active detail");
    assert_eq!(after_active.findings[0].anchor_verified, Some(false));

    sqlx::query("UPDATE review_findings SET anchor_verified = NULL WHERE id = $1")
        .bind(finding_id)
        .execute(db.store.pool())
        .await
        .expect("clear anchor_verified again");
    db.store
        .cancel_audit_in_db(&rev.review.id, &audit_id, "test cancel")
        .await
        .expect("cancel audit");

    let cancelled_status = db
        .store
        .set_finding_anchor_verifications(&rev.review.id, &audit_id, &[(finding_id, true)])
        .await
        .expect("cancelled verdicts");
    assert_eq!(cancelled_status, None);
    let after_cancel = db
        .store
        .get_audit_detail(&rev.review.id, &audit_id)
        .await
        .expect("load cancelled detail");
    assert_eq!(after_cancel.findings[0].anchor_verified, None);

    db.teardown().await;
}

#[tokio::test]
async fn apply_audit_synthesis_and_finalize_report_changed_accurately_on_retries() {
    let db = TestDb::migrated().await;
    let rev = db
        .store
        .create_review(&sample_create_request("feat: transition changed contract"))
        .await
        .expect("create review");
    db.store
        .save_review_notes(
            &SaveReviewNotesRequest {
                review_id: rev.review.id.clone(),
                revision: 1,
                summary_md: "Ready".to_string(),
                ..Default::default()
            },
            "https://kb.example.test",
        )
        .await
        .expect("save notes");

    let seeds = [
        AuditRunSeed {
            node_key: "codex:full".to_string(),
            reviewer: "codex".to_string(),
            node_kind: ReviewAuditNodeKind::Reviewer,
            label: "Codex Full".to_string(),
            status: ReviewAuditRunStatus::Running,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: "synthesizer".to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Synthesizer,
            label: "Synthesizer".to_string(),
            status: ReviewAuditRunStatus::Queued,
            ..Default::default()
        },
    ];

    // Audit 1: synthesis success retry, finalize awaiting_triage retry, then cancelled synthesis/finalize.
    let audit1 = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &seeds,
            &[],
            false,
        )
        .await
        .expect("create audit1")
        .detail
        .expect("detail1")
        .audit
        .id;
    let completed = db
        .store
        .complete_audit_run(
            &rev.review.id,
            &audit1,
            "codex:full",
            &CompleteAuditRunRequest {
                session_id: "sess-1".to_string(),
                summary_md: "ok".to_string(),
                findings: vec![
                    RawFindingInput {
                        severity: ReviewFindingSeverity::High,
                        likelihood: ReviewFindingLikelihood::High,
                        category: ReviewFindingCategory::Bug,
                        file_path: "src/lib.rs".to_string(),
                        side: ReviewFindingSide::After,
                        start_line: 1,
                        end_line: 1,
                        title: "Primary".to_string(),
                        body_md: "Root cause".to_string(),
                        ..Default::default()
                    },
                    RawFindingInput {
                        severity: ReviewFindingSeverity::Low,
                        likelihood: ReviewFindingLikelihood::Low,
                        category: ReviewFindingCategory::Bug,
                        file_path: "src/lib.rs".to_string(),
                        side: ReviewFindingSide::After,
                        start_line: 1,
                        end_line: 1,
                        title: "Dup".to_string(),
                        body_md: "Same cause".to_string(),
                        ..Default::default()
                    },
                    RawFindingInput {
                        severity: ReviewFindingSeverity::Low,
                        likelihood: ReviewFindingLikelihood::Low,
                        category: ReviewFindingCategory::Standards,
                        file_path: "src/lib.rs".to_string(),
                        side: ReviewFindingSide::After,
                        start_line: 2,
                        end_line: 2,
                        title: "Noise".to_string(),
                        body_md: "Auto-dismiss candidate".to_string(),
                        ..Default::default()
                    },
                    RawFindingInput {
                        severity: ReviewFindingSeverity::Medium,
                        likelihood: ReviewFindingLikelihood::Low,
                        category: ReviewFindingCategory::Bug,
                        file_path: "src/lib.rs".to_string(),
                        side: ReviewFindingSide::After,
                        start_line: 3,
                        end_line: 3,
                        title: "Protected dup".to_string(),
                        body_md: "Confirmed duplicate".to_string(),
                        ..Default::default()
                    },
                ],
            },
        )
        .await
        .expect("complete codex");
    let f1 = completed.findings[0].id;
    let f2 = completed.findings[1].id;
    let f3 = completed.findings[2].id;
    let f4 = completed.findings[3].id;
    fn synth_run(
        detail: &krakozhia_api::types::ReviewAuditDetailResponse,
    ) -> &krakozhia_api::types::ReviewAuditRun {
        detail
            .runs
            .iter()
            .find(|r| r.node_key == "synthesizer")
            .expect("synthesizer run")
    }
    fn finding(
        detail: &krakozhia_api::types::ReviewAuditDetailResponse,
        id: i64,
    ) -> &krakozhia_api::types::ReviewFinding {
        detail
            .findings
            .iter()
            .find(|f| f.id == id)
            .expect("finding")
    }
    let synth_ok = SynthesizerOutput {
        session_id: "sess-synth".to_string(),
        summary_md: "Merged".to_string(),
        clusters: vec![SynthesizerCluster {
            canonical_finding_id: f1,
            duplicate_ids: vec![f2, f4],
            found_by_nodes: Vec::new(),
        }],
        dismissals: vec![SynthesizerDismissal {
            finding_id: f3,
            reason: "noise".to_string(),
        }],
        failed_message: String::new(),
    };
    let s1 = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit1, "synthesizer", &synth_ok)
        .await
        .expect("first synthesis ok");
    assert!(s1.changed);
    assert_eq!(finding(&s1.detail, f2).duplicate_of_id, Some(f1));
    assert_eq!(finding(&s1.detail, f4).duplicate_of_id, Some(f1));
    assert_eq!(
        finding(&s1.detail, f3).triage_status,
        ReviewFindingTriageStatus::Dismissed
    );
    assert_eq!(finding(&s1.detail, f3).main_agent_note, "noise");
    let s2 = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit1, "synthesizer", &synth_ok)
        .await
        .expect("retry synthesis ok");
    assert!(!s2.changed);
    assert_eq!(
        synth_run(&s2.detail).updated_at,
        synth_run(&s1.detail).updated_at
    );
    for id in [f1, f2, f3, f4] {
        assert_eq!(
            finding(&s2.detail, id).updated_at,
            finding(&s1.detail, id).updated_at
        );
    }

    let fin1 = db
        .store
        .finalize_audit(&rev.review.id, &audit1, &FinalizeAuditRequest::default())
        .await
        .expect("first finalize awaiting_triage");
    assert!(fin1.changed);
    assert_eq!(fin1.detail.audit.status, ReviewAuditStatus::AwaitingTriage);
    let fin2 = db
        .store
        .finalize_audit(&rev.review.id, &audit1, &FinalizeAuditRequest::default())
        .await
        .expect("retry finalize awaiting_triage");
    assert!(!fin2.changed);
    assert_eq!(fin2.detail.audit.updated_at, fin1.detail.audit.updated_at);

    // Protect f4 as a confirmed duplicate, then clear clusters while repeating the dismissal.
    db.store
        .triage_findings(&TriageFindingsRequest {
            review_id: rev.review.id.clone(),
            audit_id: audit1.clone(),
            summary_md: "Confirmed dup".to_string(),
            decisions: vec![TriageDecisionInput {
                finding_id: f4,
                triage_status: ReviewFindingTriageStatus::Confirmed,
                likelihood: None,
                duplicate_of_id: Some(f1),
                main_agent_note: "confirmed protected dup".to_string(),
            }],
        })
        .await
        .expect("protect duplicate finding");
    let synth_clear = SynthesizerOutput {
        session_id: "sess-synth".to_string(),
        summary_md: "Merged".to_string(),
        clusters: Vec::new(),
        dismissals: vec![SynthesizerDismissal {
            finding_id: f3,
            reason: "noise".to_string(),
        }],
        failed_message: String::new(),
    };
    let s_clear = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit1, "synthesizer", &synth_clear)
        .await
        .expect("clear stale duplicate");
    assert!(s_clear.changed);
    assert_eq!(finding(&s_clear.detail, f2).duplicate_of_id, None);
    assert_eq!(finding(&s_clear.detail, f4).duplicate_of_id, Some(f1));
    let s_clear_retry = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit1, "synthesizer", &synth_clear)
        .await
        .expect("retry clear synthesis with dismissal");
    assert!(!s_clear_retry.changed);
    assert_eq!(finding(&s_clear_retry.detail, f4).duplicate_of_id, Some(f1));
    assert_eq!(
        synth_run(&s_clear_retry.detail).updated_at,
        synth_run(&s_clear.detail).updated_at
    );
    for id in [f1, f2, f3, f4] {
        assert_eq!(
            finding(&s_clear_retry.detail, id).updated_at,
            finding(&s_clear.detail, id).updated_at
        );
    }

    db.store
        .cancel_audit_in_db(&rev.review.id, &audit1, "cancel test")
        .await
        .expect("cancel audit1");
    let synth_after_cancel = SynthesizerOutput {
        session_id: "sess-after-cancel".to_string(),
        summary_md: "Should not apply".to_string(),
        clusters: Vec::new(),
        dismissals: Vec::new(),
        failed_message: String::new(),
    };
    let s_cancel = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit1, "synthesizer", &synth_after_cancel)
        .await
        .expect("cancelled synthesis");
    assert!(!s_cancel.changed);
    assert_eq!(s_cancel.detail.audit.status, ReviewAuditStatus::Cancelled);
    assert_eq!(synth_run(&s_cancel.detail).summary_md, "Merged");
    let skip_cancel = db
        .store
        .skip_audit_synthesizer(&rev.review.id, &audit1, "synthesizer", "after cancel")
        .await
        .expect("cancelled skip");
    assert!(!skip_cancel.changed);
    assert_eq!(
        skip_cancel.detail.audit.status,
        ReviewAuditStatus::Cancelled
    );
    let fin_cancel = db
        .store
        .finalize_audit(&rev.review.id, &audit1, &FinalizeAuditRequest::default())
        .await
        .expect("cancelled finalize");
    assert!(!fin_cancel.changed);
    assert_eq!(fin_cancel.detail.audit.status, ReviewAuditStatus::Cancelled);

    // Audit 2: failed synthesis retry, single-field run updates, and completed finalize retry.
    let audit2 = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &seeds,
            &[],
            false,
        )
        .await
        .expect("create audit2")
        .detail
        .expect("detail2")
        .audit
        .id;
    let fail1 = SynthesizerOutput {
        session_id: "sess-fail".to_string(),
        failed_message: "err one".to_string(),
        ..Default::default()
    };
    let sf1 = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit2, "synthesizer", &fail1)
        .await
        .expect("first synthesis fail");
    assert!(sf1.changed);
    let sf2 = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit2, "synthesizer", &fail1)
        .await
        .expect("retry identical synthesis fail");
    assert!(!sf2.changed);
    assert_eq!(
        synth_run(&sf2.detail).updated_at,
        synth_run(&sf1.detail).updated_at
    );
    let fail2 = SynthesizerOutput {
        session_id: "sess-fail".to_string(),
        failed_message: "err two".to_string(),
        ..Default::default()
    };
    let sf3 = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit2, "synthesizer", &fail2)
        .await
        .expect("changed synthesis fail");
    assert!(sf3.changed);
    assert_eq!(synth_run(&sf3.detail).error_message, "err two");

    let s_recover = db
        .store
        .apply_audit_synthesis(
            &rev.review.id,
            &audit2,
            "synthesizer",
            &SynthesizerOutput {
                session_id: "sess-fail".to_string(),
                summary_md: "Recovered".to_string(),
                clusters: Vec::new(),
                dismissals: Vec::new(),
                failed_message: String::new(),
            },
        )
        .await
        .expect("recover synthesis");
    assert!(s_recover.changed);
    assert_eq!(
        synth_run(&s_recover.detail).status,
        ReviewAuditRunStatus::Completed
    );
    assert!(synth_run(&s_recover.detail).error_message.is_empty());

    let s_sum = db
        .store
        .apply_audit_synthesis(
            &rev.review.id,
            &audit2,
            "synthesizer",
            &SynthesizerOutput {
                session_id: "sess-fail".to_string(),
                summary_md: "Recovered v2".to_string(),
                clusters: Vec::new(),
                dismissals: Vec::new(),
                failed_message: String::new(),
            },
        )
        .await
        .expect("update summary_md only");
    assert!(s_sum.changed);
    assert_eq!(synth_run(&s_sum.detail).summary_md, "Recovered v2");

    let synth_sess_update = SynthesizerOutput {
        session_id: "sess-synth-2".to_string(),
        summary_md: "Recovered v2".to_string(),
        clusters: Vec::new(),
        dismissals: Vec::new(),
        failed_message: String::new(),
    };
    let s_sess = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit2, "synthesizer", &synth_sess_update)
        .await
        .expect("update session_id only");
    assert!(s_sess.changed);
    assert_eq!(synth_run(&s_sess.detail).session_id, "sess-synth-2");
    let s_sess_retry = db
        .store
        .apply_audit_synthesis(&rev.review.id, &audit2, "synthesizer", &synth_sess_update)
        .await
        .expect("retry identical session_id update");
    assert!(!s_sess_retry.changed);
    assert_eq!(
        synth_run(&s_sess_retry.detail).updated_at,
        synth_run(&s_sess.detail).updated_at
    );

    db.store
        .complete_audit_run(
            &rev.review.id,
            &audit2,
            "codex:full",
            &CompleteAuditRunRequest {
                session_id: "sess-clean".to_string(),
                summary_md: "clean".to_string(),
                findings: Vec::new(),
            },
        )
        .await
        .expect("complete clean codex");
    let comp1 = db
        .store
        .finalize_audit(&rev.review.id, &audit2, &FinalizeAuditRequest::default())
        .await
        .expect("first finalize completed");
    assert!(comp1.changed);
    assert_eq!(comp1.detail.audit.status, ReviewAuditStatus::Completed);
    let comp2 = db
        .store
        .finalize_audit(&rev.review.id, &audit2, &FinalizeAuditRequest::default())
        .await
        .expect("retry finalize completed");
    assert!(!comp2.changed);
    assert_eq!(comp2.detail.audit.updated_at, comp1.detail.audit.updated_at);

    // Audit 3: skip_audit_synthesizer retries, NotFound, and Failed finalize retry.
    let audit3 = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &seeds,
            &[],
            false,
        )
        .await
        .expect("create audit3")
        .detail
        .expect("detail3")
        .audit
        .id;
    let skip1 = db
        .store
        .skip_audit_synthesizer(&rev.review.id, &audit3, "synthesizer", "no raw findings")
        .await
        .expect("first skip");
    assert!(skip1.changed);
    assert_eq!(
        synth_run(&skip1.detail).status,
        ReviewAuditRunStatus::Skipped
    );
    assert_eq!(synth_run(&skip1.detail).skip_reason, "no raw findings");
    let skip2 = db
        .store
        .skip_audit_synthesizer(&rev.review.id, &audit3, "synthesizer", "no raw findings")
        .await
        .expect("retry identical skip");
    assert!(!skip2.changed);
    assert_eq!(
        synth_run(&skip2.detail).finished_at,
        synth_run(&skip1.detail).finished_at
    );
    assert_eq!(
        synth_run(&skip2.detail).updated_at,
        synth_run(&skip1.detail).updated_at
    );
    let skip3 = db
        .store
        .skip_audit_synthesizer(&rev.review.id, &audit3, "synthesizer", "tiny diff")
        .await
        .expect("changed skip reason");
    assert!(skip3.changed);
    assert_eq!(synth_run(&skip3.detail).skip_reason, "tiny diff");
    let skip_missing = db
        .store
        .skip_audit_synthesizer(&rev.review.id, &audit3, "missing-node", "x")
        .await;
    assert!(matches!(skip_missing, Err(StoreError::NotFound(_))));

    let fail_req = FinalizeAuditRequest {
        failed_reviewers: vec![FailedReviewerRun {
            reviewer: "codex".to_string(),
            node_key: "codex:full".to_string(),
            error: "boom".to_string(),
        }],
    };
    let fail_fin1 = db
        .store
        .finalize_audit(&rev.review.id, &audit3, &fail_req)
        .await
        .expect("first finalize failed");
    assert!(fail_fin1.changed);
    assert_eq!(fail_fin1.detail.audit.status, ReviewAuditStatus::Failed);
    assert_eq!(fail_fin1.detail.audit.error_message, "all reviewers failed");
    let fail_fin2 = db
        .store
        .finalize_audit(&rev.review.id, &audit3, &fail_req)
        .await
        .expect("retry finalize failed");
    assert!(!fail_fin2.changed);
    assert_eq!(
        fail_fin2.detail.audit.updated_at,
        fail_fin1.detail.audit.updated_at
    );

    // Audit 4: AwaitingHuman finalize retry.
    let ah_seeds = [
        AuditRunSeed {
            node_key: "codex:full".to_string(),
            reviewer: "codex".to_string(),
            node_kind: ReviewAuditNodeKind::Reviewer,
            label: "Codex Full".to_string(),
            status: ReviewAuditRunStatus::Running,
            ..Default::default()
        },
        AuditRunSeed {
            node_key: "agy:correctness".to_string(),
            reviewer: "agy".to_string(),
            node_kind: ReviewAuditNodeKind::Specialist,
            label: "Correctness".to_string(),
            status: ReviewAuditRunStatus::Running,
            ..Default::default()
        },
    ];
    let audit4 = db
        .store
        .create_audit(
            &rev.review.id,
            &StartAuditRequest {
                revision: 1,
                ..Default::default()
            },
            &ah_seeds,
            &[],
            false,
        )
        .await
        .expect("create audit4")
        .detail
        .expect("detail4")
        .audit
        .id;
    db.store
        .complete_audit_run(
            &rev.review.id,
            &audit4,
            "codex:full",
            &CompleteAuditRunRequest {
                session_id: "sess-ah-clean".to_string(),
                summary_md: "clean".to_string(),
                findings: Vec::new(),
            },
        )
        .await
        .expect("complete codex for awaiting_human");
    let ah_req = FinalizeAuditRequest {
        failed_reviewers: vec![FailedReviewerRun {
            reviewer: "agy".to_string(),
            node_key: "agy:correctness".to_string(),
            error: "timeout".to_string(),
        }],
    };
    let ah1 = db
        .store
        .finalize_audit(&rev.review.id, &audit4, &ah_req)
        .await
        .expect("first finalize awaiting_human");
    assert!(ah1.changed);
    assert_eq!(ah1.detail.audit.status, ReviewAuditStatus::AwaitingHuman);
    assert!(!ah1.detail.audit.triage_summary_md.is_empty());
    let ah2 = db
        .store
        .finalize_audit(&rev.review.id, &audit4, &ah_req)
        .await
        .expect("retry finalize awaiting_human");
    assert!(!ah2.changed);
    assert_eq!(ah2.detail.audit.updated_at, ah1.detail.audit.updated_at);

    db.teardown().await;
}
