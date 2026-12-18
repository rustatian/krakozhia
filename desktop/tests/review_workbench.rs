use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Entity, SystemNotificationResponse, TestAppContext, VisualTestContext,
};
use gpui_component::Root;
use gpui_component::WindowExt as _;
use gpui_component::diff::{DiffLineRange, DiffMode, DiffSide};
use krakozhia_desktop::api::{ConnectionConfig, ConnectionState, GrpcClient};
use krakozhia_desktop::pb;
use krakozhia_desktop::pb::ops_service_server::{OpsService, OpsServiceServer};
use krakozhia_desktop::pb::review_service_server::{ReviewService, ReviewServiceServer};
use krakozhia_desktop::pb::tutorial_service_server::{TutorialService, TutorialServiceServer};
use krakozhia_desktop::state::{AppRoute, DesktopSettings};
use krakozhia_desktop::theme::{ThemePreference, apply_theme, register_bundled_fonts};
use krakozhia_desktop::ui::review::{InboxStatusFilter, ReviewTab, review_notification_tag};
use krakozhia_desktop::ui::{AppShell, bind_keys};
use tokio::sync::{broadcast, watch};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::codec::CompressionEncoding;
use tonic::codegen::BoxStream;
use tonic::{Request, Response, Status};

const VALID_TOKEN: &str = "krakozhia-test-bearer-token";

fn require_bearer<T>(req: &Request<T>) -> Result<(), Status> {
    let expected = format!("Bearer {VALID_TOKEN}");
    match req
        .metadata()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
    {
        Some(actual) if actual == expected => Ok(()),
        _ => Err(Status::unauthenticated("missing or invalid bearer token")),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CompareCall {
    base_revision: i32,
    head_revision: i32,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewedCall {
    file_id: i64,
    viewed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CommentStatusCall {
    comment_id: i64,
    status: i32,
}

struct FileFixtureContents {
    before: String,
    after: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReviewStatusCall {
    review_id: String,
    status: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FindingDecisionCall {
    audit_id: String,
    finding_id: i64,
    decision: i32,
}

struct MockReviewState {
    reviews: Vec<pb::ReviewSummary>,
    detail_by_id: HashMap<String, pb::GetReviewResponse>,
    files_by_id: HashMap<i64, pb::ReviewFile>,
    compare_files: HashMap<String, pb::CompareReviewFileResponse>,
    fail_file_ids: HashSet<i64>,
    prompts: Vec<pb::ReviewAuditRunPrompt>,
    next_comment_id: i64,
    list_reviews_requests: Vec<pb::ListReviewsRequest>,
    get_review_requests: Vec<pb::GetReviewRequest>,
    get_review_file_calls: Vec<i64>,
    compare_review_file_calls: Vec<CompareCall>,
    viewed_updates: Vec<ViewedCall>,
    created_comments: Vec<pb::CreateReviewCommentRequest>,
    comment_status_updates: Vec<CommentStatusCall>,
    review_status_updates: Vec<ReviewStatusCall>,
    start_audit_requests: Vec<pb::StartReviewAuditRequest>,
    cancel_audit_calls: Vec<String>,
    retry_run_calls: Vec<String>,
    ask_finding_calls: Vec<String>,
    finding_decision_calls: Vec<FindingDecisionCall>,
    stage_confirmed_calls: usize,
    submit_fix_plan_requests: Vec<pb::SubmitReviewFixPlanRequest>,
    sync_branch_calls: usize,
    deleted_reviews: Vec<String>,
    learn_pr_requests: Vec<pb::RequestTutorialFromReviewRequest>,
}

impl Default for MockReviewState {
    fn default() -> Self {
        Self::fixture()
    }
}

impl MockReviewState {
    fn fixture() -> Self {
        let now_ts = prost_types::Timestamp {
            seconds: 1_768_478_000,
            nanos: 0,
        };

        let rev1_info = pb::Review {
            id: "rev_1".to_string(),
            project: "krakozhia".to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            title: "Add GPUI review workbench".to_string(),
            branch: "feat/review-ui".to_string(),
            base_ref: "main".to_string(),
            base_sha: "aaa1111".to_string(),
            design_doc_id: "krakozhia/gpui-grpc-rewrite-plan".to_string(),
            status: pb::ReviewStatus::Open as i32,
            current_revision: 2,
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };

        let rev2_info = pb::Review {
            id: "rev_2".to_string(),
            project: "infra".to_string(),
            repo_full_name: "rustatian/infra".to_string(),
            title: "Upgrade deployment chart".to_string(),
            branch: "chore/chart".to_string(),
            base_ref: "master".to_string(),
            base_sha: "bbb2222".to_string(),
            design_doc_id: String::new(),
            status: pb::ReviewStatus::Archived as i32,
            current_revision: 1,
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };

        let mut files_meta = Vec::new();
        let mut files_by_id = HashMap::new();

        let multi_before = (1..=15)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let multi_after = (1..=15)
            .map(|n| match n {
                3 => "line 3 updated".to_string(),
                12 => "line 12 updated".to_string(),
                _ => format!("line {n}"),
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";

        for idx in 0..13 {
            let fid = 101 + idx as i64;
            let path = match idx {
                0 => "src/lib.rs".to_string(),
                1 => "src/api.rs".to_string(),
                _ => format!("src/module_{idx}.rs"),
            };
            let contents = if idx == 0 {
                FileFixtureContents {
                    before: multi_before.clone(),
                    after: multi_after.clone(),
                }
            } else {
                FileFixtureContents {
                    before: format!("pub fn f_{idx}() -> i32 {{ {idx} }}\n"),
                    after: format!("pub fn f_{idx}() -> i32 {{ {} }}\n", idx + 10),
                }
            };
            files_meta.push(pb::ReviewFileMeta {
                id: fid,
                review_id: "rev_1".to_string(),
                revision: 2,
                path: path.clone(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: if idx == 0 { 2 } else { 1 },
                deleted_lines: if idx == 0 { 2 } else { 1 },
                before_sha: format!("b{fid}"),
                after_sha: format!("a{fid}"),
                omitted_reason: String::new(),
                viewed: false,
            });
            files_by_id.insert(
                fid,
                pb::ReviewFile {
                    id: fid,
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    path,
                    old_path: String::new(),
                    change_type: pb::FileChangeType::Modified as i32,
                    language: "rust".to_string(),
                    added_lines: if idx == 0 { 2 } else { 1 },
                    deleted_lines: if idx == 0 { 2 } else { 1 },
                    before_content: contents.before,
                    after_content: contents.after,
                    before_sha: format!("b{fid}"),
                    after_sha: format!("a{fid}"),
                    unified_diff: String::new(),
                    omitted_reason: String::new(),
                    viewed: false,
                },
            );
        }

        let diagram = pb::ReviewDiagram {
            title: "Review Pipeline".to_string(),
            subtitle: "gRPC to GPUI".to_string(),
            direction: "LR".to_string(),
            groups: vec![pb::ReviewDiagramGroup {
                id: "core".to_string(),
                title: "Core".to_string(),
                tone: "blue".to_string(),
            }],
            nodes: vec![
                pb::ReviewDiagramNode {
                    id: "client".to_string(),
                    group: "core".to_string(),
                    label: "Desktop Client".to_string(),
                    detail: "src/lib.rs:3".to_string(),
                    role: "entry".to_string(),
                    references: vec![pb::CodeReference {
                        file_path: "src/lib.rs".to_string(),
                        symbol: "f_lib".to_string(),
                        start_line: 3,
                        end_line: 4,
                        snippet: String::new(),
                    }],
                },
                pb::ReviewDiagramNode {
                    id: "api".to_string(),
                    group: "core".to_string(),
                    label: "Review API".to_string(),
                    detail: "src/api.rs:1".to_string(),
                    role: "io".to_string(),
                    references: vec![pb::CodeReference {
                        file_path: "src/api.rs".to_string(),
                        symbol: "f_1".to_string(),
                        start_line: 1,
                        end_line: 1,
                        snippet: String::new(),
                    }],
                },
            ],
            edges: vec![pb::ReviewDiagramEdge {
                from: "client".to_string(),
                to: "api".to_string(),
                label: "gRPC call".to_string(),
                style: "solid".to_string(),
            }],
        };

        let existing_comment = pb::ReviewCommentThread {
            root: Some(pb::ReviewComment {
                id: 500,
                review_id: "rev_1".to_string(),
                revision: 2,
                parent_id: None,
                file_path: "src/lib.rs".to_string(),
                side: pb::CommentSide::After as i32,
                start_line: 12,
                end_line: 12,
                code_snippet: "line 12 updated".to_string(),
                author: pb::CommentAuthor::Human as i32,
                body: "Existing thread note".to_string(),
                status: pb::CommentStatus::Open as i32,
                references: Vec::new(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            }),
            replies: Vec::new(),
            nearby_why_notes: Vec::new(),
        };

        let initial_findings = vec![
            pb::ReviewFinding {
                id: 901,
                audit_id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                reviewer: "codex".to_string(),
                duplicate_of_id: None,
                severity: pb::FindingSeverity::High as i32,
                likelihood: pb::FindingLikelihood::Medium as i32,
                category: pb::FindingCategory::Concurrency as i32,
                file_path: "src/api.rs".to_string(),
                side: pb::CommentSide::After as i32,
                start_line: 1,
                end_line: 1,
                code_snippet: "pub fn f_1()".to_string(),
                title: "Guard channel reconnect".to_string(),
                body_md: "Check race during stream shutdown.".to_string(),
                trigger_md: "Disconnect while streaming.".to_string(),
                suggested_fix_md: "Check generation counter.".to_string(),
                references: Vec::new(),
                triage_status: pb::FindingTriageStatus::Confirmed as i32,
                main_agent_note: "Confirmed in src/api.rs".to_string(),
                main_agent_rebuttals: 0,
                human_decision: pb::FindingFixDecision::Pending as i32,
                fixed_in_revision: 0,
                messages: Vec::new(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            },
            pb::ReviewFinding {
                id: 902,
                audit_id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                reviewer: "agy".to_string(),
                duplicate_of_id: None,
                severity: pb::FindingSeverity::Low as i32,
                likelihood: pb::FindingLikelihood::Low as i32,
                category: pb::FindingCategory::Standards as i32,
                file_path: "src/lib.rs".to_string(),
                side: pb::CommentSide::After as i32,
                start_line: 3,
                end_line: 3,
                code_snippet: String::new(),
                title: "Style nit dismissed".to_string(),
                body_md: "Dismissed stylistic suggestion.".to_string(),
                trigger_md: String::new(),
                suggested_fix_md: String::new(),
                references: Vec::new(),
                triage_status: pb::FindingTriageStatus::Dismissed as i32,
                main_agent_note: String::new(),
                main_agent_rebuttals: 0,
                human_decision: pb::FindingFixDecision::Pending as i32,
                fixed_in_revision: 0,
                messages: Vec::new(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            },
        ];

        let initial_audit = pb::ReviewAuditDetail {
            audit: Some(pb::ReviewAudit {
                id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                mode: pb::AuditMode::Full as i32,
                base_revision: 0,
                workflow_id: "wf-1".to_string(),
                workflow_run_id: "run-1".to_string(),
                status: pb::AuditStatus::AwaitingHuman as i32,
                triage_summary_md: "One confirmed finding ready for fix queue.".to_string(),
                error_message: String::new(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            }),
            runs: vec![
                pb::ReviewAuditRun {
                    id: 1,
                    audit_id: "aud_1".to_string(),
                    reviewer: "codex".to_string(),
                    status: pb::AuditRunStatus::Completed as i32,
                    stage_message: "Finished".to_string(),
                    session_id: "sess-codex".to_string(),
                    summary_md: "1 issue".to_string(),
                    error_message: String::new(),
                    has_prompt: true,
                    started_at: Some(now_ts),
                    finished_at: Some(now_ts),
                    updated_at: Some(now_ts),
                },
                pb::ReviewAuditRun {
                    id: 2,
                    audit_id: "aud_1".to_string(),
                    reviewer: "agy".to_string(),
                    status: pb::AuditRunStatus::Failed as i32,
                    stage_message: String::new(),
                    session_id: "sess-agy".to_string(),
                    summary_md: String::new(),
                    error_message: "Temporary timeout".to_string(),
                    has_prompt: true,
                    started_at: Some(now_ts),
                    finished_at: Some(now_ts),
                    updated_at: Some(now_ts),
                },
            ],
            findings: initial_findings,
            workflow_url: "https://temporal.example/wf-1".to_string(),
        };

        let rev1_detail = pb::GetReviewResponse {
            url: "https://kb.example/reviews/rev_1".to_string(),
            audit_workflow_url: "https://temporal.example/wf-1".to_string(),
            temporal_ui_url: "https://temporal.example".to_string(),
            agent_online: true,
            review: Some(rev1_info.clone()),
            design_doc: None,
            revisions: vec![
                pb::ReviewRevisionInfo {
                    revision: 1,
                    head_sha: "1111111abcdef".to_string(),
                    step_summary_md: "Initial push".to_string(),
                    status: pb::RevisionStatus::Ready as i32,
                    source_agent: "main".to_string(),
                    created_at: Some(now_ts),
                },
                pb::ReviewRevisionInfo {
                    revision: 2,
                    head_sha: "2222222abcdef".to_string(),
                    step_summary_md: "Updated diff and diagram".to_string(),
                    status: pb::RevisionStatus::Ready as i32,
                    source_agent: "main".to_string(),
                    created_at: Some(now_ts),
                },
            ],
            revision: Some(pb::ReviewRevision {
                review_id: "rev_1".to_string(),
                revision: 2,
                head_sha: "2222222abcdef".to_string(),
                summary_md: "```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```".to_string(),
                step_summary_md: "Updated line 3 and line 12".to_string(),
                tests: vec![pb::ReviewTestEntry {
                    command: "cargo test".to_string(),
                    scope: "desktop".to_string(),
                    passed: true,
                    summary: "All tests pass".to_string(),
                }],
                reading_order: vec!["src/lib.rs".to_string(), "src/api.rs".to_string()],
                diagram: Some(diagram),
                diagram_mermaid: "flowchart LR\n  client --> api".to_string(),
                guidance_from_revision: 1,
                snapshot_origin: pb::SnapshotOrigin::Commit as i32,
                status: pb::RevisionStatus::Ready as i32,
                source_agent: "main".to_string(),
                created_at: Some(now_ts),
            }),
            files: Vec::new(),
            files_meta,
            compare_files_meta: Vec::new(),
            why_notes: Vec::new(),
            comments: vec![existing_comment],
            latest_audit: Some(initial_audit),
        };

        let rev2_detail = pb::GetReviewResponse {
            url: "https://kb.example/reviews/rev_2".to_string(),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online: false,
            review: Some(rev2_info.clone()),
            design_doc: None,
            revisions: vec![pb::ReviewRevisionInfo {
                revision: 1,
                head_sha: "cccc111".to_string(),
                step_summary_md: "Chart bump".to_string(),
                status: pb::RevisionStatus::Ready as i32,
                source_agent: "main".to_string(),
                created_at: Some(now_ts),
            }],
            revision: Some(pb::ReviewRevision {
                review_id: "rev_2".to_string(),
                revision: 1,
                head_sha: "cccc111".to_string(),
                summary_md: "Chart values update".to_string(),
                step_summary_md: String::new(),
                tests: Vec::new(),
                reading_order: Vec::new(),
                diagram: None,
                diagram_mermaid: String::new(),
                guidance_from_revision: 0,
                snapshot_origin: pb::SnapshotOrigin::Commit as i32,
                status: pb::RevisionStatus::Ready as i32,
                source_agent: "main".to_string(),
                created_at: Some(now_ts),
            }),
            files: Vec::new(),
            files_meta: vec![pb::ReviewFileMeta {
                id: 201,
                review_id: "rev_2".to_string(),
                revision: 1,
                path: "Chart.yaml".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "yaml".to_string(),
                added_lines: 1,
                deleted_lines: 1,
                before_sha: "b201".to_string(),
                after_sha: "a201".to_string(),
                omitted_reason: String::new(),
                viewed: false,
            }],
            compare_files_meta: Vec::new(),
            why_notes: Vec::new(),
            comments: Vec::new(),
            latest_audit: None,
        };
        files_by_id.insert(
            201,
            pb::ReviewFile {
                id: 201,
                review_id: "rev_2".to_string(),
                revision: 1,
                path: "Chart.yaml".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "yaml".to_string(),
                added_lines: 1,
                deleted_lines: 1,
                before_content: "version: 1.0.0\n".to_string(),
                after_content: "version: 1.0.1\n".to_string(),
                before_sha: "b201".to_string(),
                after_sha: "a201".to_string(),
                unified_diff: String::new(),
                omitted_reason: String::new(),
                viewed: false,
            },
        );

        let mut detail_by_id = HashMap::new();
        detail_by_id.insert("rev_1".to_string(), rev1_detail);
        detail_by_id.insert("rev_2".to_string(), rev2_detail);

        let reviews = vec![
            pb::ReviewSummary {
                url: "https://kb.example/reviews/rev_1".to_string(),
                review: Some(rev1_info),
                file_count: 13,
                added_lines: 14,
                deleted_lines: 14,
                open_comment_count: 0,
                latest_revision_status: pb::RevisionStatus::Ready as i32,
                audit_summary: Some(pb::ReviewAuditSummary {
                    audit_id: "aud_1".to_string(),
                    revision: 2,
                    status: pb::AuditStatus::AwaitingHuman as i32,
                    total_reviewers: 2,
                    done_reviewers: 1,
                    failed_reviewers: 1,
                    total_findings: 2,
                    confirmed_count: 1,
                    dismissed_count: 1,
                    approved_fix_count: 0,
                    fixed_count: 0,
                }),
            },
            pb::ReviewSummary {
                url: "https://kb.example/reviews/rev_2".to_string(),
                review: Some(rev2_info),
                file_count: 1,
                added_lines: 1,
                deleted_lines: 1,
                open_comment_count: 0,
                latest_revision_status: pb::RevisionStatus::Ready as i32,
                audit_summary: None,
            },
        ];

        let mut compare_files = HashMap::new();
        compare_files.insert(
            "src/lib.rs".to_string(),
            pb::CompareReviewFileResponse {
                path: "src/lib.rs".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                before_content: "r1 line\n".to_string(),
                after_content: "r2 line\n".to_string(),
                omitted_reason: String::new(),
                unchanged: false,
            },
        );
        compare_files.insert(
            "src/reverted_only.rs".to_string(),
            pb::CompareReviewFileResponse {
                path: "src/reverted_only.rs".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Deleted as i32,
                language: "rust".to_string(),
                before_content: "old r1 helper\n".to_string(),
                after_content: String::new(),
                omitted_reason: String::new(),
                unchanged: false,
            },
        );

        let prompts = vec![pb::ReviewAuditRunPrompt {
            reviewer: "codex".to_string(),
            status: pb::AuditRunStatus::Completed as i32,
            prompt_md: "Review all changed Rust files.".to_string(),
            injected_context: vec![pb::InjectedContextItem {
                name: "rust-best-practices".to_string(),
                kind: "learning".to_string(),
                description: "Workspace engineering guide".to_string(),
                content_md: "Prefer named structs over tuples.".to_string(),
            }],
            started_at: Some(now_ts),
            finished_at: Some(now_ts),
        }];

        Self {
            reviews,
            detail_by_id,
            files_by_id,
            compare_files,
            fail_file_ids: HashSet::new(),
            prompts,
            next_comment_id: 501,
            list_reviews_requests: Vec::new(),
            get_review_requests: Vec::new(),
            get_review_file_calls: Vec::new(),
            compare_review_file_calls: Vec::new(),
            viewed_updates: Vec::new(),
            created_comments: Vec::new(),
            comment_status_updates: Vec::new(),
            review_status_updates: Vec::new(),
            start_audit_requests: Vec::new(),
            cancel_audit_calls: Vec::new(),
            retry_run_calls: Vec::new(),
            ask_finding_calls: Vec::new(),
            finding_decision_calls: Vec::new(),
            stage_confirmed_calls: 0,
            submit_fix_plan_requests: Vec::new(),
            sync_branch_calls: 0,
            deleted_reviews: Vec::new(),
            learn_pr_requests: Vec::new(),
        }
    }
}

struct MockOps {
    shutdown: watch::Receiver<bool>,
}

#[tonic::async_trait]
impl OpsService for MockOps {
    async fn get_meta(
        &self,
        request: Request<pb::GetMetaRequest>,
    ) -> Result<Response<pb::GetMetaResponse>, Status> {
        require_bearer(&request)?;
        Ok(Response::new(pb::GetMetaResponse {
            version: "0.9.0-test".to_string(),
            public_url: "https://kb.example".to_string(),
            temporal_ui_url: "https://temporal.example".to_string(),
            inference_enabled: true,
            github_sync_enabled: true,
            temporal_enabled: true,
            branch_sync_enabled: true,
            database_status: "ok".to_string(),
            inference_status: "ok".to_string(),
            stats: None,
        }))
    }

    async fn watch_jobs(
        &self,
        request: Request<pb::WatchJobsRequest>,
    ) -> Result<Response<BoxStream<pb::WatchJobsResponse>>, Status> {
        require_bearer(&request)?;
        let mut shutdown = self.shutdown.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            let _ = tx.send(Ok(pb::WatchJobsResponse::default())).await;
            tokio::select! {
                _ = tx.closed() => {}
                _ = shutdown.wait_for(|&stopped| stopped) => {}
            }
        });
        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }
}

struct MockTutorialSvc {
    state: Arc<Mutex<MockReviewState>>,
}

#[tonic::async_trait]
impl TutorialService for MockTutorialSvc {
    async fn request_tutorial_from_review(
        &self,
        request: Request<pb::RequestTutorialFromReviewRequest>,
    ) -> Result<Response<pb::RequestTutorialFromReviewResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.learn_pr_requests.push(req);
        Ok(Response::new(pb::RequestTutorialFromReviewResponse {
            tutorial: Some(pb::Tutorial {
                id: "tut_from_rev".to_string(),
                review_id: Some("rev_1".to_string()),
                project: "krakozhia".to_string(),
                title: "GPUI Workbench Walkthrough".to_string(),
                ..Default::default()
            }),
            url: "https://kb.example/tutorials/tut_from_rev".to_string(),
        }))
    }
}

struct MockReviewSvc {
    state: Arc<Mutex<MockReviewState>>,
    event_tx: broadcast::Sender<pb::WatchReviewEventsResponse>,
    shutdown: watch::Receiver<bool>,
}

#[tonic::async_trait]
impl ReviewService for MockReviewSvc {
    async fn list_reviews(
        &self,
        request: Request<pb::ListReviewsRequest>,
    ) -> Result<Response<pb::ListReviewsResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.list_reviews_requests.push(req.clone());
        let rows = guard
            .reviews
            .iter()
            .filter(|summary| {
                let Some(rev) = &summary.review else {
                    return false;
                };
                if !req.project.is_empty() && rev.project != req.project {
                    return false;
                }
                if req.all_statuses {
                    return true;
                }
                if req.status != pb::ReviewStatus::Unspecified as i32 {
                    return rev.status == req.status;
                }
                rev.status != pb::ReviewStatus::Archived as i32
            })
            .cloned()
            .collect();
        Ok(Response::new(pb::ListReviewsResponse { reviews: rows }))
    }

    async fn get_review(
        &self,
        request: Request<pb::GetReviewRequest>,
    ) -> Result<Response<pb::GetReviewResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.get_review_requests.push(req.clone());
        let mut detail = guard
            .detail_by_id
            .get(&req.review_id)
            .cloned()
            .ok_or_else(|| Status::not_found("review not found"))?;
        if req.review_id == "rev_1" && req.revision == 1 {
            if req.compare_revision >= 1 {
                return Err(Status::invalid_argument(
                    "compare_revision must be less than revision",
                ));
            }
            if let Some(rev) = &mut detail.revision {
                rev.revision = 1;
                rev.head_sha = "aaaa111".to_string();
            }
        } else if req.review_id == "rev_1"
            && (req.revision == 0 || req.revision == 2)
            && req.compare_revision == 1
        {
            detail.compare_files_meta = vec![
                pb::ReviewFileMeta {
                    id: 101,
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    path: "src/lib.rs".to_string(),
                    old_path: String::new(),
                    change_type: pb::FileChangeType::Modified as i32,
                    language: "rust".to_string(),
                    added_lines: 1,
                    deleted_lines: 1,
                    before_sha: "b101".to_string(),
                    after_sha: "a101".to_string(),
                    omitted_reason: String::new(),
                    viewed: false,
                },
                pb::ReviewFileMeta {
                    id: 199,
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    path: "src/reverted_only.rs".to_string(),
                    old_path: String::new(),
                    change_type: pb::FileChangeType::Deleted as i32,
                    language: "rust".to_string(),
                    added_lines: 0,
                    deleted_lines: 1,
                    before_sha: "b199".to_string(),
                    after_sha: String::new(),
                    omitted_reason: String::new(),
                    viewed: false,
                },
            ];
        }
        Ok(Response::new(detail))
    }

    async fn get_review_file(
        &self,
        request: Request<pb::GetReviewFileRequest>,
    ) -> Result<Response<pb::GetReviewFileResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.get_review_file_calls.push(req.file_id);
        if guard.fail_file_ids.contains(&req.file_id) {
            return Err(Status::unavailable("simulated file fetch error"));
        }
        let file = guard
            .files_by_id
            .get(&req.file_id)
            .cloned()
            .ok_or_else(|| Status::not_found("file not found"))?;
        Ok(Response::new(pb::GetReviewFileResponse {
            file: Some(file),
        }))
    }

    async fn compare_review_file(
        &self,
        request: Request<pb::CompareReviewFileRequest>,
    ) -> Result<Response<pb::CompareReviewFileResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.compare_review_file_calls.push(CompareCall {
            base_revision: req.base_revision,
            head_revision: req.head_revision,
            path: req.path.clone(),
        });
        let resp = guard
            .compare_files
            .get(&req.path)
            .cloned()
            .unwrap_or_else(|| pb::CompareReviewFileResponse {
                path: req.path,
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                before_content: "before\n".to_string(),
                after_content: "after\n".to_string(),
                unchanged: false,
                ..Default::default()
            });
        Ok(Response::new(resp))
    }

    async fn set_review_file_viewed(
        &self,
        request: Request<pb::SetReviewFileViewedRequest>,
    ) -> Result<Response<pb::SetReviewFileViewedResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.viewed_updates.push(ViewedCall {
            file_id: req.file_id,
            viewed: req.viewed,
        });
        if let Some(detail) = guard.detail_by_id.get_mut(&req.review_id)
            && let Some(meta) = detail.files_meta.iter_mut().find(|f| f.id == req.file_id)
        {
            meta.viewed = req.viewed;
        }
        Ok(Response::new(pb::SetReviewFileViewedResponse {
            file_id: req.file_id,
            viewed: req.viewed,
        }))
    }

    async fn update_review_status(
        &self,
        request: Request<pb::UpdateReviewStatusRequest>,
    ) -> Result<Response<pb::UpdateReviewStatusResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.review_status_updates.push(ReviewStatusCall {
            review_id: req.review_id.clone(),
            status: req.status,
        });
        let mut updated = None;
        for summary in &mut guard.reviews {
            if let Some(rev) = &mut summary.review
                && rev.id == req.review_id
            {
                rev.status = req.status;
                updated = Some(rev.clone());
            }
        }
        if let Some(detail) = guard.detail_by_id.get_mut(&req.review_id)
            && let Some(rev) = &mut detail.review
        {
            rev.status = req.status;
        }
        Ok(Response::new(pb::UpdateReviewStatusResponse {
            review: updated,
        }))
    }

    async fn delete_review(
        &self,
        request: Request<pb::DeleteReviewRequest>,
    ) -> Result<Response<pb::DeleteReviewResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.deleted_reviews.push(req.review_id.clone());
        guard
            .reviews
            .retain(|s| s.review.as_ref().is_none_or(|r| r.id != req.review_id));
        guard.detail_by_id.remove(&req.review_id);
        Ok(Response::new(pb::DeleteReviewResponse {
            deleted: req.review_id,
        }))
    }

    async fn sync_review_branch(
        &self,
        request: Request<pb::SyncReviewBranchRequest>,
    ) -> Result<Response<pb::SyncReviewBranchResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.sync_branch_calls += 1;
        Ok(Response::new(pb::SyncReviewBranchResponse {
            review_id: req.review_id,
            revision: 2,
            head_sha: "2222222abcdef".to_string(),
            base_sha: "aaa1111".to_string(),
            status: pb::ReviewStatus::Open as i32,
            synced: true,
            up_to_date: true,
            commit_count: 0,
            message: "Already up to date.".to_string(),
            url: "https://kb.example/reviews/rev_1".to_string(),
        }))
    }

    async fn create_review_comment(
        &self,
        request: Request<pb::CreateReviewCommentRequest>,
    ) -> Result<Response<pb::CreateReviewCommentResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.created_comments.push(req.clone());
        let id = guard.next_comment_id;
        guard.next_comment_id += 1;
        let comment = pb::ReviewComment {
            id,
            review_id: req.review_id.clone(),
            revision: req.revision,
            parent_id: req.parent_id,
            file_path: req.file_path,
            side: req.side,
            start_line: req.start_line,
            end_line: req.end_line,
            code_snippet: req.code_snippet,
            author: pb::CommentAuthor::Human as i32,
            body: req.body,
            status: pb::CommentStatus::Open as i32,
            references: req.references,
            created_at: None,
            updated_at: None,
        };
        if let Some(detail) = guard.detail_by_id.get_mut(&req.review_id) {
            if let Some(parent_id) = req.parent_id {
                if let Some(thread) = detail
                    .comments
                    .iter_mut()
                    .find(|t| t.root.as_ref().is_some_and(|r| r.id == parent_id))
                {
                    thread.replies.push(comment.clone());
                }
            } else {
                detail.comments.push(pb::ReviewCommentThread {
                    root: Some(comment.clone()),
                    replies: Vec::new(),
                    nearby_why_notes: Vec::new(),
                });
            }
        }
        Ok(Response::new(pb::CreateReviewCommentResponse {
            comment: Some(comment),
        }))
    }

    async fn update_review_comment_status(
        &self,
        request: Request<pb::UpdateReviewCommentStatusRequest>,
    ) -> Result<Response<pb::UpdateReviewCommentStatusResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.comment_status_updates.push(CommentStatusCall {
            comment_id: req.comment_id,
            status: req.status,
        });
        let mut updated = None;
        if let Some(detail) = guard.detail_by_id.get_mut(&req.review_id) {
            for thread in &mut detail.comments {
                if let Some(root) = &mut thread.root
                    && root.id == req.comment_id
                {
                    root.status = req.status;
                    updated = Some(root.clone());
                }
            }
        }
        Ok(Response::new(pb::UpdateReviewCommentStatusResponse {
            comment: updated,
        }))
    }

    async fn start_review_audit(
        &self,
        request: Request<pb::StartReviewAuditRequest>,
    ) -> Result<Response<pb::StartReviewAuditResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.start_audit_requests.push(req.clone());
        let detail = guard
            .detail_by_id
            .get_mut(&req.review_id)
            .ok_or_else(|| Status::not_found("review not found"))?;
        if let Some(audit_detail) = &mut detail.latest_audit
            && let Some(audit) = &mut audit_detail.audit
        {
            audit.mode = req.mode;
            audit.status = pb::AuditStatus::Reviewing as i32;
        }
        Ok(Response::new(pb::StartReviewAuditResponse {
            audit: detail.latest_audit.clone(),
        }))
    }

    async fn cancel_review_audit(
        &self,
        request: Request<pb::CancelReviewAuditRequest>,
    ) -> Result<Response<pb::CancelReviewAuditResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.cancel_audit_calls.push(req.audit_id.clone());
        let detail = guard
            .detail_by_id
            .get_mut(&req.review_id)
            .ok_or_else(|| Status::not_found("review not found"))?;
        if let Some(audit_detail) = &mut detail.latest_audit
            && let Some(audit) = &mut audit_detail.audit
        {
            audit.status = pb::AuditStatus::Cancelled as i32;
        }
        Ok(Response::new(pb::CancelReviewAuditResponse {
            audit: detail.latest_audit.clone(),
        }))
    }

    async fn retry_review_audit_run(
        &self,
        request: Request<pb::RetryReviewAuditRunRequest>,
    ) -> Result<Response<pb::RetryReviewAuditRunResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.retry_run_calls.push(req.reviewer.clone());
        let detail = guard
            .detail_by_id
            .get_mut(&req.review_id)
            .ok_or_else(|| Status::not_found("review not found"))?;
        if let Some(audit_detail) = &mut detail.latest_audit {
            for run in &mut audit_detail.runs {
                if run.reviewer == req.reviewer {
                    run.status = pb::AuditRunStatus::Completed as i32;
                    run.error_message.clear();
                }
            }
            if let Some(audit) = &mut audit_detail.audit {
                audit.status = pb::AuditStatus::AwaitingHuman as i32;
            }
        }
        Ok(Response::new(pb::RetryReviewAuditRunResponse {
            audit: detail.latest_audit.clone(),
        }))
    }

    async fn get_review_audit_prompts(
        &self,
        request: Request<pb::GetReviewAuditPromptsRequest>,
    ) -> Result<Response<pb::GetReviewAuditPromptsResponse>, Status> {
        require_bearer(&request)?;
        let guard = self.state.lock().expect("lock state");
        Ok(Response::new(pb::GetReviewAuditPromptsResponse {
            prompts: guard.prompts.clone(),
        }))
    }

    async fn ask_review_finding(
        &self,
        request: Request<pb::AskReviewFindingRequest>,
    ) -> Result<Response<pb::AskReviewFindingResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.ask_finding_calls.push(req.body_md.clone());
        let detail = guard
            .detail_by_id
            .get_mut(&req.review_id)
            .ok_or_else(|| Status::not_found("review not found"))?;
        if let Some(audit_detail) = &mut detail.latest_audit
            && let Some(finding) = audit_detail
                .findings
                .iter_mut()
                .find(|f| f.id == req.finding_id)
        {
            finding.messages.push(pb::ReviewFindingMessage {
                id: 1001,
                finding_id: req.finding_id,
                reply_to_message_id: 0,
                author: pb::FindingMessageAuthor::Human as i32,
                reviewer: finding.reviewer.clone(),
                stance: pb::FindingStance::Question as i32,
                body_md: req.body_md,
                references: Vec::new(),
                created_at: None,
            });
        }
        Ok(Response::new(pb::AskReviewFindingResponse {
            audit: detail.latest_audit.clone(),
        }))
    }

    async fn set_review_finding_decision(
        &self,
        request: Request<pb::SetReviewFindingDecisionRequest>,
    ) -> Result<Response<pb::SetReviewFindingDecisionResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.finding_decision_calls.push(FindingDecisionCall {
            audit_id: req.audit_id.clone(),
            finding_id: req.finding_id,
            decision: req.decision,
        });
        let detail = guard
            .detail_by_id
            .get_mut(&req.review_id)
            .ok_or_else(|| Status::not_found("review not found"))?;
        if let Some(audit_detail) = &mut detail.latest_audit
            && let Some(finding) = audit_detail
                .findings
                .iter_mut()
                .find(|f| f.id == req.finding_id)
        {
            finding.human_decision = req.decision;
        }
        Ok(Response::new(pb::SetReviewFindingDecisionResponse {
            audit: detail.latest_audit.clone(),
        }))
    }

    async fn stage_confirmed_findings(
        &self,
        request: Request<pb::StageConfirmedFindingsRequest>,
    ) -> Result<Response<pb::StageConfirmedFindingsResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.stage_confirmed_calls += 1;
        let detail = guard
            .detail_by_id
            .get_mut(&req.review_id)
            .ok_or_else(|| Status::not_found("review not found"))?;
        if let Some(audit_detail) = &mut detail.latest_audit {
            for finding in &mut audit_detail.findings {
                if finding.triage_status == pb::FindingTriageStatus::Confirmed as i32
                    && finding.human_decision == pb::FindingFixDecision::Pending as i32
                {
                    finding.human_decision = pb::FindingFixDecision::Approved as i32;
                }
            }
        }
        Ok(Response::new(pb::StageConfirmedFindingsResponse {
            audit: detail.latest_audit.clone(),
        }))
    }

    async fn submit_review_fix_plan(
        &self,
        request: Request<pb::SubmitReviewFixPlanRequest>,
    ) -> Result<Response<pb::SubmitReviewFixPlanResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.submit_fix_plan_requests.push(req.clone());
        let detail = guard
            .detail_by_id
            .get_mut(&req.review_id)
            .ok_or_else(|| Status::not_found("review not found"))?;
        if let Some(audit_detail) = &mut detail.latest_audit
            && let Some(audit) = &mut audit_detail.audit
        {
            audit.status = if req.use_queued {
                pb::AuditStatus::FixesApproved as i32
            } else {
                pb::AuditStatus::Completed as i32
            };
        }
        Ok(Response::new(pb::SubmitReviewFixPlanResponse {
            audit: detail.latest_audit.clone(),
        }))
    }

    async fn watch_review_events(
        &self,
        request: Request<pb::WatchReviewEventsRequest>,
    ) -> Result<Response<BoxStream<pb::WatchReviewEventsResponse>>, Status> {
        require_bearer(&request)?;
        let review_id = request.into_inner().review_id;
        let mut rx_bcast = self.event_tx.subscribe();
        let mut shutdown = self.shutdown.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(16);

        tokio::spawn(async move {
            let init = pb::WatchReviewEventsResponse {
                payload: Some(pb::watch_review_events_response::Payload::InitialState(
                    pb::ReviewInitialState {
                        review_id: review_id.clone(),
                        review_status: pb::ReviewStatus::Open as i32,
                        current_revision: 2,
                        agent_status: pb::AgentPresenceStatus::Listening as i32,
                        watchers: 1,
                        replying_comment_id: 0,
                    },
                )),
            };
            if tx.send(Ok(init)).await.is_err() {
                return;
            }
            loop {
                let next_msg = tokio::select! {
                    _ = async {
                        let _ = shutdown.wait_for(|&stopped| stopped).await;
                    } => break,
                    msg = rx_bcast.recv() => msg,
                };
                match next_msg {
                    Ok(item) => {
                        if tx.send(Ok(item)).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        )))
    }
}

struct MockReviewServer {
    grpc_url: String,
    state: Arc<Mutex<MockReviewState>>,
    event_tx: broadcast::Sender<pb::WatchReviewEventsResponse>,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockReviewServer {
    fn start() -> Self {
        let state = Arc::new(Mutex::new(MockReviewState::fixture()));
        let (event_tx, _) = broadcast::channel(32);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();

        let srv_state = Arc::clone(&state);
        let srv_events = event_tx.clone();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("build mock review server runtime");
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind loopback port");
                let addr = listener.local_addr().expect("mock local_addr");
                addr_tx.send(addr).expect("send addr");

                let ops_svc = OpsServiceServer::new(MockOps {
                    shutdown: shutdown_rx.clone(),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let review_svc = ReviewServiceServer::new(MockReviewSvc {
                    state: Arc::clone(&srv_state),
                    event_tx: srv_events,
                    shutdown: shutdown_rx.clone(),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let tutorial_svc = TutorialServiceServer::new(MockTutorialSvc { state: srv_state })
                    .accept_compressed(CompressionEncoding::Gzip)
                    .send_compressed(CompressionEncoding::Gzip);

                let mut server_shutdown = shutdown_rx;
                tonic::transport::Server::builder()
                    .add_service(ops_svc)
                    .add_service(review_svc)
                    .add_service(tutorial_svc)
                    .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                        let _ = server_shutdown.wait_for(|&stopped| stopped).await;
                    })
                    .await
                    .expect("serve mock review grpc");
            });
        });

        let addr = addr_rx.recv().expect("receive mock addr");
        Self {
            grpc_url: format!("http://{addr}"),
            state,
            event_tx,
            shutdown_tx,
            thread: Some(thread),
        }
    }

    fn emit_event(&self, ev: pb::ReviewEvent) {
        let _ = self.event_tx.send(pb::WatchReviewEventsResponse {
            payload: Some(pb::watch_review_events_response::Payload::Event(ev)),
        });
    }
}

impl Drop for MockReviewServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn draw_frames(cx: &mut VisualTestContext, count: usize) {
    for _ in 0..count {
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
    }
}

fn pump_until(cx: &VisualTestContext, description: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        cx.run_until_parked();
        if cond() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {description}"
        );
        cx.executor().advance_clock(Duration::from_millis(25));
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct WorkbenchHarness {
    server: MockReviewServer,
    shell: Entity<AppShell>,
    _dir: tempfile::TempDir,
}

fn open_connected_shell(cx: &mut TestAppContext) -> (WorkbenchHarness, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let server = MockReviewServer::start();
    let dir = tempfile::tempdir().expect("create tempdir");
    let settings_path = dir.path().join("settings.json");
    let (_url_tx, url_rx) = async_channel::unbounded();

    cx.update(|cx| {
        cx.set_app_identity("me.rustatian.krakozhia.desktop", "Krakozhia");
        register_bundled_fonts(cx).expect("register OpenMono fonts");
        gpui_component::init(cx);
        bind_keys(cx);
        apply_theme(ThemePreference::Dark, None, cx).expect("apply Gruvbox Dark theme");
        cx.set_global(GrpcClient::new().expect("create GrpcClient"));
    });

    let settings = DesktopSettings {
        grpc_url: server.grpc_url.clone(),
        ..Default::default()
    };
    let captured: Rc<RefCell<Option<Entity<AppShell>>>> = Rc::new(RefCell::new(None));
    let captured_ref = Rc::clone(&captured);
    let sp = settings_path;
    let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(settings, sp, Some(url_rx), window, cx));
        *captured_ref.borrow_mut() = Some(shell.clone());
        Root::new(shell, window, cx)
    });
    let shell = captured.borrow_mut().take().expect("capture AppShell");
    draw_frames(visual_cx, 2);

    visual_cx.update_entity(&shell, |this, cx| {
        assert!(this.connect_with_config(
            &ConnectionConfig {
                grpc_url: server.grpc_url.clone(),
                token: VALID_TOKEN.to_string(),
            },
            cx,
        ));
    });
    pump_until(visual_cx, "shell connected", || {
        visual_cx.read_entity(&shell, |this, _| {
            matches!(this.connection_state(), ConnectionState::Connected(_))
        })
    });

    (
        WorkbenchHarness {
            server,
            shell,
            _dir: dir,
        },
        visual_cx,
    )
}

#[gpui::test]
fn review_workbench_inbox_filters_status_mutations_and_navigation(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx)
        });
    });

    pump_until(visual_cx, "inbox loaded active reviews", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            let inbox = shell.reviews_inbox().read(cx);
            !inbox.loading() && inbox.reviews().len() == 1
        })
    });
    draw_frames(visual_cx, 2);

    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.reviews_inbox().clone());
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(InboxStatusFilter::All, cx);
    });
    pump_until(visual_cx, "inbox loaded all statuses", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading() && inbox.reviews().len() == 2
        })
    });

    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_project_filter("krakozhia".to_string(), cx);
    });
    pump_until(visual_cx, "inbox filtered by project", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading()
                && inbox.reviews().len() == 1
                && inbox.reviews()[0].review.id == "rev_1"
        })
    });

    // Inline Approve -> Archive -> Reopen mutations from Inbox.
    visual_cx.update(|window, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.update_row_status(
                "rev_1".to_string(),
                pb::ReviewStatus::Approved,
                2,
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "inbox approve updated status", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading()
                && inbox
                    .reviews()
                    .first()
                    .is_some_and(|r| r.review.status == pb::ReviewStatus::Approved)
        })
    });

    visual_cx.update(|window, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.update_row_status(
                "rev_1".to_string(),
                pb::ReviewStatus::Archived,
                2,
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "inbox archive updated status", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading()
                && inbox
                    .reviews()
                    .first()
                    .is_some_and(|r| r.review.status == pb::ReviewStatus::Archived)
        })
    });

    visual_cx.update(|window, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.update_row_status("rev_1".to_string(), pb::ReviewStatus::Open, 2, window, cx);
        });
    });
    pump_until(visual_cx, "inbox reopen updated status", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading()
                && inbox
                    .reviews()
                    .first()
                    .is_some_and(|r| r.review.status == pb::ReviewStatus::Open)
        })
    });

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "detail loaded from inbox", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail()
                .is_some_and(|d| d.read(cx).detail().is_some())
        })
    });
    draw_frames(visual_cx, 2);

    let guard = h.server.state.lock().expect("lock state");
    assert_eq!(guard.review_status_updates.len(), 3);
    assert!(
        guard
            .list_reviews_requests
            .iter()
            .any(|r| r.project == "krakozhia" && r.all_statuses)
    );
}

#[gpui::test]
fn review_workbench_diff_cache_modes_compare_and_stream_retry(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "detail and initial file loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            let Some(detail) = shell.review_detail() else {
                return false;
            };
            let view = detail.read(cx);
            view.detail().is_some() && !view.diff_state().read(cx).files().is_empty()
        })
    });
    draw_frames(visual_cx, 2);

    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail().cloned())
        .expect("review detail entity");

    // 13 changed files -> auto-defaults Focused mode, and lazy-loaded only file 101.
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert!(view.focused_mode());
        assert_eq!(view.selected_file_path(), Some("src/lib.rs"));
        assert_eq!(view.diff_state().read(cx).files().len(), 1);
    });
    assert_eq!(
        h.server.state.lock().expect("lock").get_review_file_calls,
        vec![101]
    );

    // Switch to file 102 -> lazy fetches 102.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_file_by_path("src/api.rs", window, cx)
        });
    });
    pump_until(visual_cx, "file 102 loaded", || {
        visual_cx.read_entity(&detail_entity, |view, cx| {
            view.diff_state()
                .read(cx)
                .files()
                .first()
                .is_some_and(|f| f.path() == "src/api.rs")
        })
    });
    assert_eq!(
        h.server.state.lock().expect("lock").get_review_file_calls,
        vec![101, 102]
    );

    // Revisit file 101 -> hits ReviewFileCache with 0 additional GetReviewFile RPCs.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_file_by_path("src/lib.rs", window, cx)
        });
    });
    draw_frames(visual_cx, 2);
    assert_eq!(
        h.server.state.lock().expect("lock").get_review_file_calls,
        vec![101, 102]
    );

    // Toggle Split mode + Show full on multi-hunk file + Mark viewed.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_diff_mode(DiffMode::Split, cx);
            view.toggle_full_context(cx);
            view.toggle_file_viewed(101, true, window, cx);
        });
    });
    pump_until(visual_cx, "file 101 viewed persisted", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.detail()
                .is_some_and(|d| d.files_meta.iter().any(|f| f.id == 101 && f.viewed))
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.diff_mode(), DiffMode::Split);
        assert!(view.show_full_context());
    });
    draw_frames(visual_cx, 2);

    // Switch to compare mode r1 -> r2 -> uses compare_files_meta and fetches both compare diffs.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_diff_mode(DiffMode::Unified, cx);
            view.select_compare_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "compare files loaded", || {
        visual_cx.read_entity(&detail_entity, |view, cx| {
            view.compare_revision() == 1 && view.diff_state().read(cx).files().len() == 2
        })
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert_eq!(view.compare_revision(), 1);
        assert!(!view.focused_mode());
        let diff_paths: Vec<String> = view
            .diff_state()
            .read(cx)
            .files()
            .iter()
            .map(|f| f.path().to_string())
            .collect();
        assert!(diff_paths.contains(&"src/lib.rs".to_string()));
        assert!(diff_paths.contains(&"src/reverted_only.rs".to_string()));
        assert!(!diff_paths.contains(&"src/api.rs".to_string()));
    });
    {
        let guard = h.server.state.lock().expect("lock");
        assert!(
            guard
                .compare_review_file_calls
                .iter()
                .any(|c| c.path == "src/lib.rs")
        );
        assert!(
            guard
                .compare_review_file_calls
                .iter()
                .any(|c| c.path == "src/reverted_only.rs")
        );
    }

    // Selecting older revision r1 hides compare picker and Re-check delta without InvalidArgument.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "switched to r1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision() == 1 && view.compare_revision() == 0 && !view.loading()
        })
    });
    draw_frames(visual_cx, 2);

    // Switch back to r2, inject a transient failure on uncached file 103 in Stream mode, then retry.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(2, window, cx);
        });
    });
    pump_until(visual_cx, "switched back to r2", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision() == 2 && view.focused_mode() && !view.loading()
        })
    });
    h.server
        .state
        .lock()
        .expect("lock")
        .fail_file_ids
        .insert(103);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_focused_mode(false, window, cx);
        });
    });
    pump_until(visual_cx, "stream file 103 failure recorded", || {
        visual_cx.read_entity(&detail_entity, |view, _| view.file_error_count() == 1)
    });
    draw_frames(visual_cx, 2);

    h.server
        .state
        .lock()
        .expect("lock")
        .fail_file_ids
        .remove(&103);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.retry_failed_files(window, cx);
        });
    });
    pump_until(visual_cx, "retried stream file 103 loaded", || {
        visual_cx.read_entity(&detail_entity, |view, cx| {
            view.file_error_count() == 0
                && view
                    .diff_state()
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path() == "src/module_2.rs")
        })
    });
    draw_frames(visual_cx, 2);
}

#[gpui::test]
fn review_workbench_comments_inline_composer_reply_and_resolve(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "detail loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail()
                .is_some_and(|d| !d.read(cx).diff_state().read(cx).files().is_empty())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail().cloned())
        .expect("detail entity");

    // Open inline composer on lines 3..4, draw frames with Textarea inside Diff::render_annotation.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.open_inline_composer(
                &DiffLineRange::new("src/lib.rs", DiffSide::Modified, 3, 4),
                window,
                cx,
            );
            let input = view
                .inline_composer_input()
                .expect("inline composer opened")
                .clone();
            input.update(cx, |ta, cx| {
                ta.set_value("Check locking order", window, cx);
            });
        });
    });
    draw_frames(visual_cx, 2);

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.submit_inline_comment(window, cx));
    });
    pump_until(visual_cx, "inline comment submitted and reloaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.inline_composer_input().is_none()
                && view.detail().is_some_and(|d| {
                    d.comments
                        .iter()
                        .any(|t| t.root.body == "Check locking order")
                })
        })
    });
    draw_frames(visual_cx, 2);

    // Reply + Resolve + Reopen on existing comment 500.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.toggle_reply_composer(500, window, cx);
            let reply = view.reply_composer(500).expect("reply composer").clone();
            reply.update(cx, |ta, cx| ta.set_value("Will fix today", window, cx));
            view.submit_reply_comment(500, window, cx);
        });
    });
    pump_until(visual_cx, "reply submitted", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.detail().is_some_and(|d| {
                d.comments
                    .iter()
                    .find(|t| t.root.id == 500)
                    .is_some_and(|t| t.replies.len() == 1)
            })
        })
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.toggle_comment_status(500, pb::CommentStatus::Resolved, window, cx);
        });
    });
    pump_until(visual_cx, "comment resolved", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.detail().is_some_and(|d| {
                d.comments
                    .iter()
                    .find(|t| t.root.id == 500)
                    .is_some_and(|t| t.root.status == pb::CommentStatus::Resolved)
            })
        })
    });

    // Post general comment from Discussion tab.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Discussion, window, cx);
            let composer = view.general_composer().clone();
            composer.update(cx, |ta, cx| {
                ta.set_value("General review takeaway", window, cx);
            });
            view.submit_general_comment(window, cx);
        });
    });
    pump_until(visual_cx, "general comment posted", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.detail().is_some_and(|d| {
                d.comments.iter().any(|t| {
                    t.root.side == pb::CommentSide::General
                        && t.root.body == "General review takeaway"
                })
            })
        })
    });
    draw_frames(visual_cx, 2);

    let guard = h.server.state.lock().expect("lock");
    assert_eq!(guard.created_comments.len(), 3);
    assert_eq!(guard.created_comments[0].file_path, "src/lib.rs");
    assert_eq!(guard.created_comments[1].parent_id, Some(500));
    assert_eq!(
        guard.created_comments[2].side,
        pb::CommentSide::General as i32
    );
    assert_eq!(guard.comment_status_updates.len(), 1);
}

#[gpui::test]
fn review_workbench_audit_findings_fix_queue_prompts_and_jumps(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "detail loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail()
                .is_some_and(|d| d.read(cx).detail().is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail().cloned())
        .expect("detail entity");

    // Audit lifecycle: retry failed run, open Prompts modal, start/cancel/delta.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Findings, window, cx);
            view.retry_audit_run("aud_1".to_string(), "agy".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "agy run retried", || {
        h.server.state.lock().expect("lock").retry_run_calls == vec!["agy".to_string()]
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.open_prompts_modal("aud_1".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "prompts fetch completed", || {
        visual_cx.read_entity(&detail_entity, |view, _| !view.busy())
    });
    draw_frames(visual_cx, 2);
    assert!(visual_cx.update(|window, cx| window.has_active_dialog(cx)));
    visual_cx.update(|window, cx| window.close_dialog(cx));

    // Ask reviewer, Queue fix / Skip / Reset, Stage confirmed, Submit Fix Plan.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.toggle_ask_composer(901, window, cx);
            let ask = view.ask_composer(901).expect("ask composer").clone();
            ask.update(cx, |ta, cx| ta.set_value("Why critical here?", window, cx));
            view.submit_ask_finding("aud_1".to_string(), 901, window, cx);
        });
    });
    pump_until(visual_cx, "finding question posted", || {
        h.server.state.lock().expect("lock").ask_finding_calls
            == vec!["Why critical here?".to_string()]
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_finding_decision(
                "aud_1".to_string(),
                901,
                pb::FindingFixDecision::Rejected,
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "finding 901 rejected", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .finding_decision_calls
            .len()
            == 1
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_finding_decision(
                "aud_1".to_string(),
                901,
                pb::FindingFixDecision::Pending,
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "finding 901 reset to pending", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .finding_decision_calls
            .len()
            == 2
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.stage_confirmed("aud_1".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "confirmed findings staged", || {
        h.server.state.lock().expect("lock").stage_confirmed_calls == 1
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.submit_fix_plan("aud_1".to_string(), true, window, cx);
        });
    });
    pump_until(visual_cx, "fix plan approved", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .submit_fix_plan_requests
            .len()
            == 1
    });

    // Full + Cancel + Delta audit calls.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.start_audit(pb::AuditMode::Full, window, cx);
        });
    });
    pump_until(visual_cx, "full audit started", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .start_audit_requests
            .len()
            == 1
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.cancel_audit("aud_1".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "audit cancelled", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .cancel_audit_calls
            .len()
            == 1
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.start_audit(pb::AuditMode::Delta, window, cx);
        });
    });
    pump_until(visual_cx, "delta audit started", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .start_audit_requests
            .len()
            == 2
    });

    // Overview tab: render Preview & Code diagram modes, then jump to src/api.rs.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Overview, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|_, cx| {
        detail_entity.update(cx, |view, cx| view.toggle_diagram_code(true, cx));
    });
    draw_frames(visual_cx, 1);

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_findings_only(true, window, cx);
            view.jump_to_file_line(None, "src/api.rs", DiffSide::Modified, 2, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab(), ReviewTab::Changes);
        assert_eq!(view.selected_file_path(), Some("src/api.rs"));
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.jump_to_file_line(None, "src/lib.rs", DiffSide::Original, 3, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab(), ReviewTab::Changes);
        assert_eq!(view.selected_file_path(), Some("src/lib.rs"));
    });

    let guard = h.server.state.lock().expect("lock");
    assert_eq!(
        guard.start_audit_requests[0].mode,
        pb::AuditMode::Full as i32
    );
    assert_eq!(
        guard.start_audit_requests[1].mode,
        pb::AuditMode::Delta as i32
    );
    assert!(guard.submit_fix_plan_requests[0].use_queued);
}

#[gpui::test]
fn review_workbench_live_stream_drafts_notifications_and_header_mutations(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "detail loaded with watch stream", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            let Some(d) = shell.review_detail() else {
                return false;
            };
            let view = d.read(cx);
            view.detail().is_some()
                && view.agent_status() == pb::AgentPresenceStatus::Listening
                && view.watchers() == 1
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail().cloned())
        .expect("detail entity");

    // Populate unsent drafts in all four composers simultaneously.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            let composer = view.general_composer().clone();
            composer.update(cx, |ta, cx| ta.set_value("draft general", window, cx));

            view.open_inline_composer(
                &DiffLineRange::new("src/lib.rs", DiffSide::Modified, 3, 3),
                window,
                cx,
            );
            view.inline_composer_input()
                .expect("inline input")
                .update(cx, |ta, cx| ta.set_value("draft inline", window, cx));

            view.toggle_reply_composer(500, window, cx);
            view.reply_composer(500)
                .expect("reply input")
                .update(cx, |ta, cx| ta.set_value("draft reply", window, cx));

            view.toggle_ask_composer(901, window, cx);
            view.ask_composer(901)
                .expect("ask input")
                .update(cx, |ta, cx| ta.set_value("draft ask", window, cx));
        });
    });

    let before_run_get_count = h
        .server
        .state
        .lock()
        .expect("lock")
        .get_review_requests
        .len();
    h.server.emit_event(pb::ReviewEvent {
        event: "audit.updated".to_string(),
        review_id: "rev_1".to_string(),
        revision: 0,
        audit_id: "aud_1".to_string(),
        audit_status: "completed".to_string(),
        ..Default::default()
    });
    pump_until(
        visual_cx,
        "reviewer-run audit.updated processed without notification",
        || {
            h.server
                .state
                .lock()
                .expect("lock")
                .get_review_requests
                .len()
                > before_run_get_count
        },
    );
    assert!(
        !visual_cx
            .shown_system_notifications()
            .iter()
            .any(|n| n.tag == review_notification_tag("rev_1", "audit")),
        "per-reviewer audit.updated (revision == 0) must not emit audit notification"
    );

    let before_get_count = h
        .server
        .state
        .lock()
        .expect("lock")
        .get_review_requests
        .len();
    h.server.emit_event(pb::ReviewEvent {
        event: "audit.updated".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        audit_id: "aud_1".to_string(),
        audit_status: "awaiting_human".to_string(),
        ..Default::default()
    });
    h.server.emit_event(pb::ReviewEvent {
        event: "comment.replied".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        comment: Some(pb::ReviewComment {
            id: 650,
            review_id: "rev_1".to_string(),
            revision: 2,
            parent_id: Some(500),
            author: pb::CommentAuthor::Agent as i32,
            body: "Agent investigated and replied.".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    });
    pump_until(visual_cx, "debounced stream refresh finished", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .get_review_requests
            .len()
            > before_get_count
    });
    draw_frames(visual_cx, 2);

    // Every unsent draft survived the live refresh.
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert_eq!(
            view.general_composer().read(cx).value().as_ref(),
            "draft general"
        );
        assert_eq!(
            view.inline_composer_input()
                .expect("inline kept")
                .read(cx)
                .value()
                .as_ref(),
            "draft inline"
        );
        assert_eq!(
            view.reply_composer(500)
                .expect("reply kept")
                .read(cx)
                .value()
                .as_ref(),
            "draft reply"
        );
        assert_eq!(
            view.ask_composer(901)
                .expect("ask kept")
                .read(cx)
                .value()
                .as_ref(),
            "draft ask"
        );
    });

    // Emit revision.ready for r3 while drafts stay open -> shows non-destructive notice.
    h.server.emit_event(pb::ReviewEvent {
        event: "revision.ready".to_string(),
        review_id: "rev_1".to_string(),
        revision: 3,
        ..Default::default()
    });
    pump_until(visual_cx, "revision notice banner visible", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.pending_revision_notice_revision() == Some(3)
        })
    });

    let notifs = visual_cx.shown_system_notifications();
    let tags: Vec<String> = notifs.iter().map(|n| n.tag.to_string()).collect();
    assert!(tags.contains(&review_notification_tag("rev_1", "audit")));
    assert!(tags.contains(&review_notification_tag("rev_1", "comment")));
    assert!(tags.contains(&review_notification_tag("rev_1", "revision")));

    // Navigating away while unsent drafts exist opens confirmation and keeps rev_1 open.
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate(AppRoute::Home, window, cx));
    });
    visual_cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
    });
    visual_cx.read_entity(&h.shell, |shell, _| {
        assert_eq!(
            shell.route(),
            &AppRoute::ReviewDetail {
                id: "rev_1".to_string(),
            }
        );
    });

    // Clear unsent drafts, then navigate away to Home, and click macOS notification -> rev_1.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.general_composer()
                .clone()
                .update(cx, |ta, cx| ta.set_value("", window, cx));
            view.cancel_inline_composer(cx);
            if let Some(reply) = view.reply_composer(500).cloned() {
                reply.update(cx, |ta, cx| ta.set_value("", window, cx));
            }
            if let Some(ask) = view.ask_composer(901).cloned() {
                ask.update(cx, |ta, cx| ta.set_value("", window, cx));
            }
        });
        h.shell
            .update(cx, |shell, cx| shell.navigate(AppRoute::Home, window, cx));
    });
    visual_cx.read_entity(&h.shell, |shell, _| {
        assert_eq!(shell.route(), &AppRoute::Home);
    });

    visual_cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: review_notification_tag("rev_1", "audit").into(),
        action_id: None,
    });
    pump_until(visual_cx, "notification activated rev_1", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.route()
                == &AppRoute::ReviewDetail {
                    id: "rev_1".to_string(),
                }
                && shell
                    .review_detail()
                    .is_some_and(|d| d.read(cx).detail().is_some())
        })
    });

    // Header Sync branch and Learn PR mutations.
    let active_detail = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail().cloned())
        .expect("reopened detail");
    visual_cx.update(|window, cx| {
        active_detail.update(cx, |view, cx| view.sync_branch(window, cx));
    });
    pump_until(visual_cx, "sync branch finished", || {
        h.server.state.lock().expect("lock").sync_branch_calls == 1
    });

    visual_cx.update(|window, cx| {
        active_detail.update(cx, |view, cx| {
            view.submit_learn_pr("focus on gRPC".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "navigated to generated tutorial", || {
        visual_cx.read_entity(&h.shell, |shell, _| {
            shell.route()
                == &AppRoute::TutorialDetail {
                    id: "tut_from_rev".to_string(),
                }
        })
    });

    // Navigate back to rev_1, then simulate remote review.deleted event -> back to Inbox.
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "reopened rev_1 for deleted event", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail()
                .is_some_and(|d| d.read(cx).detail().is_some())
        })
    });
    h.server.emit_event(pb::ReviewEvent {
        event: "review.deleted".to_string(),
        review_id: "rev_1".to_string(),
        ..Default::default()
    });
    pump_until(visual_cx, "review.deleted redirected to inbox", || {
        visual_cx.read_entity(&h.shell, |shell, _| shell.route() == &AppRoute::Reviews)
    });

    // Open rev_2 and execute manual delete flow -> navigates back to Inbox and removes rev_2.
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_2".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "rev_2 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail()
                .is_some_and(|d| d.read(cx).detail().is_some())
        })
    });
    let rev2_detail = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail().cloned())
        .expect("rev_2 detail");
    visual_cx.update(|window, cx| {
        rev2_detail.update(cx, |view, cx| view.delete_review_confirmed(window, cx));
    });
    pump_until(visual_cx, "manual delete redirected to inbox", || {
        visual_cx.read_entity(&h.shell, |shell, _| shell.route() == &AppRoute::Reviews)
    });

    let guard = h.server.state.lock().expect("lock");
    assert_eq!(guard.deleted_reviews, vec!["rev_2".to_string()]);
    assert_eq!(guard.learn_pr_requests.len(), 1);
    assert_eq!(guard.learn_pr_requests[0].focus_prompt, "focus on gRPC");
}
