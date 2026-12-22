use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{AppContext as _, Entity, SharedString, SystemNotificationResponse, TestAppContext};
use gpui_component::Root;
use gpui_component::WindowExt as _;
use gpui_component::tree::TreeItem;
use tokio::sync::{broadcast, oneshot, watch};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::codec::CompressionEncoding;
use tonic::codegen::BoxStream;
use tonic::{Request, Response, Status};

use crate::api::{
    ApiError, ConnectionConfig, ConnectionState, GrpcClient, ReviewAudit, ReviewAuditDetail,
    ReviewRevision, StreamEvent,
};
use crate::pb;
use crate::pb::ops_service_server::{OpsService, OpsServiceServer};
use crate::pb::review_service_server::{ReviewService, ReviewServiceServer};
use crate::pb::tutorial_service_server::{TutorialService, TutorialServiceServer};
use crate::state::{AppRoute, DesktopSettings, ReviewFileCacheKey, WorkspaceStoreGlobal};
use crate::test_support::{draw_frames, pump_until};
use crate::theme::{ThemePreference, apply_theme, register_bundled_fonts};
use crate::ui::code_diff::{DiffLineRange, DiffMode, DiffSide};
use crate::ui::review::{
    InboxStatusFilter, ReviewTab, detail::WatchStreamState, header::valid_http_url,
    review_notification_tag,
};
use crate::ui::{AppShell, bind_keys};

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
    expected_revision: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FindingDecisionCall {
    audit_id: String,
    finding_id: i64,
    decision: i32,
}

struct HeldFileFetch {
    file_id: i64,
    gate: oneshot::Receiver<()>,
}

struct MockReviewState {
    reviews: Vec<pb::ReviewSummary>,
    detail_by_id: HashMap<String, pb::GetReviewResponse>,
    files_by_id: HashMap<i64, pb::ReviewFile>,
    compare_files: HashMap<String, pb::CompareReviewFileResponse>,
    fail_file_ids: HashSet<i64>,
    fail_next_get_review: bool,
    hold_get_review: Option<oneshot::Receiver<()>>,
    in_flight_get_reviews: usize,
    hold_file: Option<HeldFileFetch>,
    in_flight_held_files: usize,
    hold_create_comment: Option<oneshot::Receiver<()>>,
    in_flight_create_comments: usize,
    hold_update_status: Option<oneshot::Receiver<()>>,
    in_flight_status_updates: usize,
    hold_list_reviews: Option<oneshot::Receiver<()>>,
    in_flight_list_reviews: usize,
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
    deleted_reviews: Vec<String>,
    learn_pr_requests: Vec<pb::RequestTutorialFromReviewRequest>,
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
                references: vec![pb::CodeReference {
                    file_path: "outside/external.rs".to_string(),
                    symbol: "reconnect_loop".to_string(),
                    start_line: 14,
                    end_line: 15,
                    snippet: "let backoff = next_backoff(attempt);".to_string(),
                }],
                triage_status: pb::FindingTriageStatus::Confirmed as i32,
                main_agent_note: "Confirmed in src/api.rs".to_string(),
                main_agent_rebuttals: 0,
                human_decision: pb::FindingFixDecision::Pending as i32,
                fixed_in_revision: 0,
                node_key: String::new(),
                found_by_nodes: Vec::new(),
                anchor_verified: None,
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
                node_key: String::new(),
                found_by_nodes: Vec::new(),
                anchor_verified: None,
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
                graph_edges: Vec::new(),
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
                    node_key: String::new(),
                    node_kind: String::new(),
                    label: String::new(),
                    model: String::new(),
                    reasoning_effort: String::new(),
                    focus_md: String::new(),
                    target_bundles: Vec::new(),
                    assigned_skills: Vec::new(),
                    raw_finding_count: 0,
                    skip_reason: String::new(),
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
                    node_key: String::new(),
                    node_kind: String::new(),
                    label: String::new(),
                    model: String::new(),
                    reasoning_effort: String::new(),
                    focus_md: String::new(),
                    target_bundles: Vec::new(),
                    assigned_skills: Vec::new(),
                    raw_finding_count: 0,
                    skip_reason: String::new(),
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
            design_doc: Some(pb::Document {
                id: "krakozhia/gpui-grpc-rewrite-plan".to_string(),
                title: "GPUI Desktop Rewrite".to_string(),
                current_revision: 2,
                revision: 2,
                content_md: "# Architecture\nUses gRPC streams.\n\n## Transport\nHTTP/2 tonic."
                    .to_string(),
                ..Default::default()
            }),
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
                base_sha: String::new(),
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
                base_sha: String::new(),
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
            fail_next_get_review: false,
            hold_get_review: None,
            in_flight_get_reviews: 0,
            hold_file: None,
            in_flight_held_files: 0,
            hold_create_comment: None,
            in_flight_create_comments: 0,
            hold_update_status: None,
            in_flight_status_updates: 0,
            hold_list_reviews: None,
            in_flight_list_reviews: 0,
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
            database_status: "ok".to_string(),
            inference_status: "ok".to_string(),
            stats: None,
            ..Default::default()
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
        let hold = {
            let mut guard = self.state.lock().expect("lock state");
            guard.list_reviews_requests.push(req.clone());
            guard.in_flight_list_reviews += 1;
            guard.hold_list_reviews.take()
        };
        if let Some(rx) = hold {
            let _ = rx.await;
        }
        let mut guard = self.state.lock().expect("lock state");
        guard.in_flight_list_reviews = guard.in_flight_list_reviews.saturating_sub(1);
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
        let hold = {
            let mut guard = self.state.lock().expect("lock state");
            guard.get_review_requests.push(req.clone());
            if guard.fail_next_get_review {
                guard.fail_next_get_review = false;
                return Err(Status::unavailable("simulated reload failure"));
            }
            guard.in_flight_get_reviews += 1;
            guard.hold_get_review.take()
        };
        if let Some(rx) = hold {
            let _ = rx.await;
        }
        let mut guard = self.state.lock().expect("lock state");
        guard.in_flight_get_reviews = guard.in_flight_get_reviews.saturating_sub(1);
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
                    added_lines: 0,
                    deleted_lines: 0,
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
                    deleted_lines: 0,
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
        let hold = {
            let mut guard = self.state.lock().expect("lock state");
            guard.get_review_file_calls.push(req.file_id);
            if guard.fail_file_ids.contains(&req.file_id) {
                return Err(Status::unavailable("simulated file fetch error"));
            }
            if guard
                .hold_file
                .as_ref()
                .is_some_and(|h| h.file_id == req.file_id)
            {
                guard.in_flight_held_files += 1;
                guard.hold_file.take().map(|h| h.gate)
            } else {
                None
            }
        };
        if let Some(rx) = hold {
            let _ = rx.await;
            let mut guard = self.state.lock().expect("lock state");
            guard.in_flight_held_files = guard.in_flight_held_files.saturating_sub(1);
        }
        let guard = self.state.lock().expect("lock state");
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
        let hold = {
            let mut guard = self.state.lock().expect("lock state");
            guard.in_flight_status_updates += 1;
            guard.hold_update_status.take()
        };
        if let Some(rx) = hold {
            let _ = rx.await;
        }

        let mut guard = self.state.lock().expect("lock state");
        guard.in_flight_status_updates = guard.in_flight_status_updates.saturating_sub(1);
        let current_revision = guard
            .detail_by_id
            .get(&req.review_id)
            .and_then(|d| d.review.as_ref())
            .map(|r| r.current_revision)
            .or_else(|| {
                guard
                    .reviews
                    .iter()
                    .find_map(|s| s.review.as_ref().filter(|r| r.id == req.review_id))
                    .map(|r| r.current_revision)
            })
            .ok_or_else(|| Status::not_found("review not found"))?;
        if req.expected_revision > 0 && req.expected_revision != current_revision {
            return Err(Status::failed_precondition(format!(
                "stale revision: expected {}, actual {current_revision}",
                req.expected_revision
            )));
        }

        guard.review_status_updates.push(ReviewStatusCall {
            review_id: req.review_id.clone(),
            status: req.status,
            expected_revision: req.expected_revision,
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
        _request: Request<pb::SyncReviewBranchRequest>,
    ) -> Result<Response<pb::SyncReviewBranchResponse>, Status> {
        Err(Status::unimplemented("removed"))
    }

    async fn create_review_comment(
        &self,
        request: Request<pb::CreateReviewCommentRequest>,
    ) -> Result<Response<pb::CreateReviewCommentResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let hold = {
            let mut guard = self.state.lock().expect("lock state");
            guard.in_flight_create_comments += 1;
            guard.hold_create_comment.take()
        };
        if let Some(rx) = hold {
            let _ = rx.await;
        }

        let mut guard = self.state.lock().expect("lock state");
        guard.in_flight_create_comments = guard.in_flight_create_comments.saturating_sub(1);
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
        let target_key = if req.node_key.trim().is_empty() {
            req.reviewer.clone()
        } else {
            req.node_key.clone()
        };
        guard.retry_run_calls.push(target_key.clone());
        let detail = guard
            .detail_by_id
            .get_mut(&req.review_id)
            .ok_or_else(|| Status::not_found("review not found"))?;
        if let Some(audit_detail) = &mut detail.latest_audit {
            for run in &mut audit_detail.runs {
                let run_key = if run.node_key.trim().is_empty() {
                    run.reviewer.as_str()
                } else {
                    run.node_key.as_str()
                };
                if run_key == target_key {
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
            history: Vec::new(),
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
        let (review_status, current_revision) = {
            let guard = self.state.lock().expect("lock state");
            guard
                .detail_by_id
                .get(&review_id)
                .and_then(|d| d.review.as_ref())
                .map_or((pb::ReviewStatus::Open as i32, 2), |r| {
                    (r.status, r.current_revision)
                })
        };
        let mut rx_bcast = self.event_tx.subscribe();
        let mut shutdown = self.shutdown.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(16);

        tokio::spawn(async move {
            let init = pb::WatchReviewEventsResponse {
                payload: Some(pb::watch_review_events_response::Payload::InitialState(
                    pb::ReviewInitialState {
                        review_id: review_id.clone(),
                        review_status,
                        current_revision,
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

struct WorkbenchHarness {
    server: MockReviewServer,
    shell: Entity<AppShell>,
    _dir: tempfile::TempDir,
}

fn open_connected_shell(
    cx: &mut TestAppContext,
) -> (WorkbenchHarness, &mut gpui::VisualTestContext) {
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
        apply_theme(ThemePreference::Dark, None, cx).expect("apply OpenCode Dark theme");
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
            let inbox = shell.reviews_inbox.read(cx);
            !inbox.loading && inbox.reviews.len() == 1
        })
    });
    draw_frames(visual_cx, 2);

    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.reviews_inbox.clone());
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(InboxStatusFilter::All, cx);
    });
    pump_until(visual_cx, "inbox loaded all statuses", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading && inbox.reviews.len() == 2
        })
    });

    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.set_project_filter("krakozhia".to_string(), cx);
        });
    });
    pump_until(visual_cx, "inbox filtered by project", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading && inbox.reviews.len() == 1 && inbox.reviews[0].review.id == "rev_1"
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
            !inbox.busy
                && !inbox.loading
                && inbox
                    .reviews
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
            !inbox.busy
                && !inbox.loading
                && inbox
                    .reviews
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
            !inbox.busy
                && !inbox.loading
                && inbox
                    .reviews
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
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 2);

    let guard = h.server.state.lock().expect("lock state");
    assert_eq!(
        guard.review_status_updates,
        vec![
            ReviewStatusCall {
                review_id: "rev_1".to_string(),
                status: pb::ReviewStatus::Approved as i32,
                expected_revision: 2,
            },
            ReviewStatusCall {
                review_id: "rev_1".to_string(),
                status: pb::ReviewStatus::Archived as i32,
                expected_revision: 2,
            },
            ReviewStatusCall {
                review_id: "rev_1".to_string(),
                status: pb::ReviewStatus::Open as i32,
                expected_revision: 2,
            },
        ]
    );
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
            let Some(detail) = shell.review_detail.as_ref() else {
                return false;
            };
            let view = detail.read(cx);
            view.detail.is_some() && !view.diff_state.read(cx).files().is_empty()
        })
    });
    draw_frames(visual_cx, 2);

    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("review detail entity");

    // 13 changed files -> auto-defaults Focused mode, and lazy-loaded only file 101.
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert!(view.focused_mode);
        assert_eq!(view.selected_file_path.as_deref(), Some("src/lib.rs"));
        assert_eq!(view.diff_state.read(cx).files().len(), 1);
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
            view.diff_state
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

    // Revisit file 101 -> hits ReviewFileCache with 0 additional GetReviewFile RPCs and switches DiffState.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_file_by_path("src/lib.rs", window, cx)
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert!(
            view.diff_state
                .read(cx)
                .files()
                .first()
                .is_some_and(|f| f.path() == "src/lib.rs")
        );
    });
    assert_eq!(
        h.server.state.lock().expect("lock").get_review_file_calls,
        vec![101, 102]
    );

    // Toggle Split mode + Show full on multi-hunk file + Mark viewed.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_diff_mode(DiffMode::Split, cx);
            view.toggle_full_context(cx);
            assert_eq!(view.diff_mode, DiffMode::Split);
            assert_eq!(view.diff_state.read(cx).mode(), DiffMode::Split);
            assert!(view.show_full_context);
            assert_eq!(view.diff_state.read(cx).context_lines(), None);
            view.toggle_file_viewed(101, true, window, cx);
        });
    });
    pump_until(visual_cx, "file 101 viewed persisted", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.files_meta.iter().any(|f| f.id == 101 && f.viewed))
        })
    });
    assert_eq!(
        h.server.state.lock().expect("lock").viewed_updates,
        vec![ViewedCall {
            file_id: 101,
            viewed: true,
        }]
    );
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
            view.compare_revision == 1 && view.diff_state.read(cx).files().len() == 2
        })
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert!(!view.focused_mode);
        let diff_paths: Vec<String> = view
            .diff_state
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
        assert!(guard.compare_review_file_calls.contains(&CompareCall {
            base_revision: 1,
            head_revision: 2,
            path: "src/lib.rs".to_string(),
        }));
        assert!(guard.compare_review_file_calls.contains(&CompareCall {
            base_revision: 1,
            head_revision: 2,
            path: "src/reverted_only.rs".to_string(),
        }));
    }

    // Selecting older revision r1 hides compare picker and Re-check delta without InvalidArgument.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "switched to r1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && view.compare_revision == 0 && !view.loading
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
            view.viewed_revision == 2 && view.focused_mode && !view.loading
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
        visual_cx.read_entity(&detail_entity, |view, _| view.file_errors.len() == 1)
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
            view.file_errors.is_empty()
                && view
                    .diff_state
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
                .review_detail
                .as_ref()
                .is_some_and(|d| !d.read(cx).diff_state.read(cx).files().is_empty())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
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
                .inline_composer
                .as_ref()
                .expect("inline composer opened")
                .input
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
            !view.busy
                && view.inline_composer.is_none()
                && view.detail.as_ref().is_some_and(|d| {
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
            let reply = view
                .reply_composers
                .get(&500)
                .expect("reply composer")
                .input
                .clone();
            reply.update(cx, |ta, cx| ta.set_value("Will fix today", window, cx));
            view.submit_reply_comment(500, window, cx);
        });
    });
    pump_until(visual_cx, "reply submitted", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view.detail.as_ref().is_some_and(|d| {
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
            !view.busy
                && view.detail.as_ref().is_some_and(|d| {
                    d.comments
                        .iter()
                        .find(|t| t.root.id == 500)
                        .is_some_and(|t| t.root.status == pb::CommentStatus::Resolved)
                })
        })
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.toggle_comment_status(500, pb::CommentStatus::Open, window, cx);
        });
    });
    pump_until(visual_cx, "comment reopened", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view.detail.as_ref().is_some_and(|d| {
                    d.comments
                        .iter()
                        .find(|t| t.root.id == 500)
                        .is_some_and(|t| t.root.status == pb::CommentStatus::Open)
                })
        })
    });

    // Post general comment from Discussion tab.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Discussion, window, cx);
            let composer = view.general_composer.clone();
            composer.update(cx, |ta, cx| {
                ta.set_value("General review takeaway", window, cx);
            });
            view.submit_general_comment(window, cx);
        });
    });
    pump_until(visual_cx, "general comment posted", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view.detail.as_ref().is_some_and(|d| {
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
    let inline = &guard.created_comments[0];
    assert_eq!(inline.file_path, "src/lib.rs");
    assert_eq!(inline.side, pb::CommentSide::After as i32);
    assert_eq!(inline.start_line, 3);
    assert_eq!(inline.end_line, 4);
    assert_eq!(inline.code_snippet, "line 3 updated\nline 4");
    assert_eq!(inline.parent_id, None);
    assert_eq!(inline.body, "Check locking order");

    let reply = &guard.created_comments[1];
    assert_eq!(reply.parent_id, Some(500));
    assert_eq!(reply.body, "Will fix today");

    let general = &guard.created_comments[2];
    assert_eq!(general.side, pb::CommentSide::General as i32);
    assert_eq!(general.body, "General review takeaway");

    assert_eq!(
        guard.comment_status_updates,
        vec![
            CommentStatusCall {
                comment_id: 500,
                status: pb::CommentStatus::Resolved as i32,
            },
            CommentStatusCall {
                comment_id: 500,
                status: pb::CommentStatus::Open as i32,
            },
        ]
    );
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
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    // Audit lifecycle: retry failed run, open Prompts modal, start/cancel/delta.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Findings, window, cx);
            view.retry_audit_run(
                "aud_1".to_string(),
                String::new(),
                "agy".to_string(),
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "agy run retried", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .is_some_and(|a| {
                        a.runs
                            .iter()
                            .find(|r| r.reviewer == "agy")
                            .is_some_and(|r| r.status == pb::AuditRunStatus::Completed)
                    })
        })
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.open_prompts_modal("aud_1".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "prompts fetch completed", || {
        visual_cx.read_entity(&detail_entity, |view, _| !view.busy)
    });
    draw_frames(visual_cx, 2);
    assert!(visual_cx.update(|window, cx| window.has_active_dialog(cx)));
    visual_cx.update(|window, cx| window.close_dialog(cx));

    // Ask reviewer, Queue fix / Skip / Reset, Stage confirmed, Submit Fix Plan.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.toggle_ask_composer(901, window, cx);
            let ask = view
                .ask_composers
                .get(&901)
                .expect("ask composer")
                .input
                .clone();
            ask.update(cx, |ta, cx| ta.set_value("Why critical here?", window, cx));
            view.submit_ask_finding("aud_1".to_string(), 901, window, cx);
        });
    });
    pump_until(visual_cx, "finding question posted", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .and_then(|a| a.findings.iter().find(|f| f.id == 901))
                    .is_some_and(|f| f.messages.iter().any(|m| m.body_md == "Why critical here?"))
        })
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
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .and_then(|a| a.findings.iter().find(|f| f.id == 901))
                    .is_some_and(|f| f.human_decision == pb::FindingFixDecision::Rejected)
        })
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
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .and_then(|a| a.findings.iter().find(|f| f.id == 901))
                    .is_some_and(|f| f.human_decision == pb::FindingFixDecision::Pending)
        })
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.stage_confirmed("aud_1".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "confirmed findings staged", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .and_then(|a| a.findings.iter().find(|f| f.id == 901))
                    .is_some_and(|f| f.human_decision == pb::FindingFixDecision::Approved)
        })
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.submit_fix_plan("aud_1".to_string(), true, window, cx);
        });
    });
    pump_until(visual_cx, "fix plan approved", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .is_some_and(|a| a.audit.status == pb::AuditStatus::FixesApproved)
        })
    });

    // Full + Cancel + Delta audit calls.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.start_audit(pb::AuditMode::Full, window, cx);
        });
    });
    pump_until(visual_cx, "full audit started", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .is_some_and(|a| a.audit.status == pb::AuditStatus::Reviewing)
        })
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.cancel_audit("aud_1".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "audit cancelled", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .is_some_and(|a| a.audit.status == pb::AuditStatus::Cancelled)
        })
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.start_audit(pb::AuditMode::Delta, window, cx);
        });
    });
    pump_until(visual_cx, "delta audit started", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .is_some_and(|a| {
                        a.audit.mode == pb::AuditMode::Delta
                            && a.audit.status == pb::AuditStatus::Reviewing
                    })
        })
    });

    // Overview tab: render Preview & Code diagram modes, then jump to src/api.rs.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Overview, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|_, cx| {
        detail_entity.update(cx, |view, cx| {
            view.toggle_diagram_code(true, cx);
            assert!(view.show_diagram_code);
            view.toggle_diagram_code(false, cx);
            assert!(!view.show_diagram_code);
            view.toggle_diagram_code(true, cx);
            assert!(view.show_diagram_code);
        });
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
        assert_eq!(view.active_tab, ReviewTab::Changes);
        assert_eq!(view.selected_file_path.as_deref(), Some("src/api.rs"));
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.jump_to_file_line(None, "src/lib.rs", DiffSide::Original, 3, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Changes);
        assert_eq!(view.selected_file_path.as_deref(), Some("src/lib.rs"));
    });

    let guard = h.server.state.lock().expect("lock");
    assert_eq!(guard.retry_run_calls, vec!["agy".to_string()]);
    assert_eq!(
        guard.ask_finding_calls,
        vec!["Why critical here?".to_string()]
    );
    assert_eq!(guard.stage_confirmed_calls, 1);
    assert_eq!(guard.cancel_audit_calls, vec!["aud_1".to_string()]);
    assert_eq!(
        guard.finding_decision_calls,
        vec![
            FindingDecisionCall {
                audit_id: "aud_1".to_string(),
                finding_id: 901,
                decision: pb::FindingFixDecision::Rejected as i32,
            },
            FindingDecisionCall {
                audit_id: "aud_1".to_string(),
                finding_id: 901,
                decision: pb::FindingFixDecision::Pending as i32,
            },
        ]
    );
    assert_eq!(guard.start_audit_requests.len(), 2);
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
            let Some(d) = shell.review_detail.as_ref() else {
                return false;
            };
            let view = d.read(cx);
            view.detail.is_some()
                && view.agent_status == pb::AgentPresenceStatus::Listening
                && view.watchers == 1
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    // Populate unsent drafts in all four composers simultaneously.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            let composer = view.general_composer.clone();
            composer.update(cx, |ta, cx| ta.set_value("draft general", window, cx));

            view.open_inline_composer(
                &DiffLineRange::new("src/lib.rs", DiffSide::Modified, 3, 3),
                window,
                cx,
            );
            view.inline_composer
                .as_ref()
                .expect("inline input")
                .input
                .update(cx, |ta, cx| ta.set_value("draft inline", window, cx));

            view.toggle_reply_composer(500, window, cx);
            view.reply_composers
                .get(&500)
                .expect("reply input")
                .input
                .update(cx, |ta, cx| ta.set_value("draft reply", window, cx));

            view.toggle_ask_composer(901, window, cx);
            view.ask_composers
                .get(&901)
                .expect("ask input")
                .input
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
        "reviewer-run audit.updated scheduled debounce",
        || {
            visual_cx.read_entity(&detail_entity, |view, _| {
                view.debounced_refresh_task.is_some()
            })
        },
    );
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(200));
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
                && visual_cx.read_entity(&detail_entity, |view, _| !view.loading)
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
    {
        let mut guard = h.server.state.lock().expect("lock");
        let detail = guard.detail_by_id.get_mut("rev_1").expect("rev_1");
        let thread = detail
            .comments
            .iter_mut()
            .find(|t| t.root.as_ref().is_some_and(|r| r.id == 500))
            .expect("thread 500");
        thread.replies.push(pb::ReviewComment {
            id: 650,
            review_id: "rev_1".to_string(),
            revision: 2,
            parent_id: Some(500),
            author: pb::CommentAuthor::Agent as i32,
            body: "Agent investigated and replied.".to_string(),
            ..Default::default()
        });
    }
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
    pump_until(visual_cx, "audit and comment events received", || {
        let notifs = visual_cx.shown_system_notifications();
        let tags: Vec<String> = notifs.iter().map(|n| n.tag.to_string()).collect();
        tags.contains(&review_notification_tag("rev_1", "audit"))
            && tags.contains(&review_notification_tag("rev_1", "comment"))
            && visual_cx.read_entity(&detail_entity, |view, _| {
                view.debounced_refresh_task.is_some()
            })
    });
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(200));
    pump_until(
        visual_cx,
        "debounced stream refresh applied reply 650",
        || {
            visual_cx.read_entity(&detail_entity, |view, _| {
                !view.loading
                    && view.detail.as_ref().is_some_and(|d| {
                        d.comments
                            .iter()
                            .any(|t| t.replies.iter().any(|r| r.id == 650))
                    })
            })
        },
    );
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .get_review_requests
            .len(),
        before_get_count + 1,
        "150ms debounce must collapse back-to-back events into one GetReview request"
    );
    draw_frames(visual_cx, 2);

    // Every unsent draft survived the live refresh.
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert_eq!(
            view.general_composer.read(cx).value().as_ref(),
            "draft general"
        );
        assert_eq!(
            view.inline_composer
                .as_ref()
                .expect("inline kept")
                .input
                .read(cx)
                .value()
                .as_ref(),
            "draft inline"
        );
        assert_eq!(
            view.reply_composers
                .get(&500)
                .expect("reply kept")
                .input
                .read(cx)
                .value()
                .as_ref(),
            "draft reply"
        );
        assert_eq!(
            view.ask_composers
                .get(&901)
                .expect("ask kept")
                .input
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
            view.pending_revision_notice
                .as_ref()
                .is_some_and(|n| n.revision == 3)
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
            view.general_composer
                .clone()
                .update(cx, |ta, cx| ta.set_value("", window, cx));
            view.cancel_inline_composer(cx);
            if let Some(reply) = view.reply_composers.get(&500).map(|e| e.input.clone()) {
                reply.update(cx, |ta, cx| ta.set_value("", window, cx));
            }
            if let Some(ask) = view.ask_composers.get(&901).map(|e| e.input.clone()) {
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
                    .review_detail
                    .as_ref()
                    .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });

    // Header Learn PR mutation.
    let active_detail = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("reopened detail");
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

    // Navigate back to rev_1, wait until watch stream is subscribed, then emit review.deleted -> Inbox.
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
    pump_until(visual_cx, "reopened rev_1 and watch subscribed", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.review_detail.as_ref().is_some_and(|d| {
                let view = d.read(cx);
                view.detail.is_some()
                    && view.agent_status == pb::AgentPresenceStatus::Listening
                    && view.watchers == 1
            })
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
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let rev2_detail = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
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

#[gpui::test]
fn review_workbench_stream_mode_over_32_files_without_eviction_loop(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);

    {
        let mut guard = h.server.state.lock().expect("lock");
        let now_ts = prost_types::Timestamp {
            seconds: 1_768_478_100,
            nanos: 0,
        };
        let rev_info = pb::Review {
            id: "rev_stream35".to_string(),
            project: "krakozhia".to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            title: "Large stream diff".to_string(),
            branch: "feat/large".to_string(),
            base_ref: "main".to_string(),
            base_sha: "ddd1111".to_string(),
            design_doc_id: String::new(),
            status: pb::ReviewStatus::Open as i32,
            current_revision: 1,
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };
        let mut files_meta = Vec::with_capacity(35);
        for idx in 0..35 {
            let fid = 301 + idx as i64;
            let path = format!("src/bulk_{idx:02}.rs");
            files_meta.push(pb::ReviewFileMeta {
                id: fid,
                review_id: "rev_stream35".to_string(),
                revision: 1,
                path: path.clone(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 1,
                deleted_lines: 1,
                before_sha: format!("b{fid}"),
                after_sha: format!("a{fid}"),
                omitted_reason: String::new(),
                viewed: false,
            });
            guard.files_by_id.insert(
                fid,
                pb::ReviewFile {
                    id: fid,
                    review_id: "rev_stream35".to_string(),
                    revision: 1,
                    path,
                    old_path: String::new(),
                    change_type: pb::FileChangeType::Modified as i32,
                    language: "rust".to_string(),
                    added_lines: 1,
                    deleted_lines: 1,
                    before_content: format!("pub fn b_{idx}() {{}}\n"),
                    after_content: format!("pub fn b_{idx}() -> usize {{ {idx} }}\n"),
                    before_sha: format!("b{fid}"),
                    after_sha: format!("a{fid}"),
                    unified_diff: String::new(),
                    omitted_reason: String::new(),
                    viewed: false,
                },
            );
        }
        guard.detail_by_id.insert(
            "rev_stream35".to_string(),
            pb::GetReviewResponse {
                url: "https://kb.example/reviews/rev_stream35".to_string(),
                audit_workflow_url: String::new(),
                temporal_ui_url: String::new(),
                agent_online: true,
                review: Some(rev_info),
                design_doc: None,
                revisions: vec![pb::ReviewRevisionInfo {
                    revision: 1,
                    head_sha: "ddd2222".to_string(),
                    step_summary_md: String::new(),
                    status: pb::RevisionStatus::Ready as i32,
                    source_agent: "main".to_string(),
                    created_at: Some(now_ts),
                }],
                revision: Some(pb::ReviewRevision {
                    review_id: "rev_stream35".to_string(),
                    revision: 1,
                    base_sha: String::new(),
                    head_sha: "ddd2222".to_string(),
                    summary_md: String::new(),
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
                files_meta,
                compare_files_meta: Vec::new(),
                why_notes: Vec::new(),
                comments: Vec::new(),
                latest_audit: None,
            },
        );
    }

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_stream35".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "initial focused file 301 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.review_detail.as_ref().is_some_and(|d| {
                let v = d.read(cx);
                v.detail.is_some() && !v.diff_state.read(cx).files().is_empty()
            })
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_focused_mode(false, window, cx);
        });
    });
    pump_until(
        visual_cx,
        "stream loaded all 35 diffs without eviction",
        || {
            visual_cx.read_entity(&detail_entity, |view, cx| {
                view.file_load_tasks.is_empty()
                    && view.file_errors.is_empty()
                    && view.diff_state.read(cx).files().len() == 35
            })
        },
    );
    draw_frames(visual_cx, 3);

    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.file_cache.len(), 35);
    });
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .get_review_file_calls
            .len(),
        35
    );
}

#[gpui::test]
fn review_workbench_focus_and_unsent_draft_guards_and_inflight_edits(cx: &mut TestAppContext) {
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
    pump_until(visual_cx, "rev_1 loaded with stream active", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.review_detail.as_ref().is_some_and(|d| {
                let v = d.read(cx);
                v.detail.is_some()
                    && v.agent_status == pb::AgentPresenceStatus::Listening
                    && v.watchers == 1
            })
        })
    });
    draw_frames(visual_cx, 2);

    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    // #447: Navigation to ReviewDetail focuses detail.focus_handle.
    visual_cx.update(|window, cx| {
        assert!(detail_entity.read(cx).focus_handle.is_focused(window));
    });

    // #473: Opening an inline composer over an unsent inline draft prompts confirmation.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.open_inline_composer(
                &DiffLineRange::new("src/lib.rs", DiffSide::Modified, 3, 3),
                window,
                cx,
            );
            view.inline_composer
                .as_ref()
                .expect("inline open")
                .input
                .update(cx, |ta, cx| ta.set_value("unsent inline", window, cx));
            view.open_inline_composer(
                &DiffLineRange::new("src/lib.rs", DiffSide::Modified, 12, 12),
                window,
                cx,
            );
        });
    });
    visual_cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
        assert_eq!(
            detail_entity
                .read(cx)
                .inline_composer
                .as_ref()
                .expect("inline draft preserved")
                .input
                .read(cx)
                .value()
                .as_ref(),
            "unsent inline"
        );
    });

    // #475: Switching revisions with unsent drafts prompts confirmation and keeps r2 active.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(1, window, cx);
        });
    });
    visual_cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
        assert_eq!(detail_entity.read(cx).viewed_revision, 2);
    });

    // #474: Typing while a comment submission is in flight does not clear the newer edit.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.cancel_inline_composer(cx);
            view.general_composer
                .clone()
                .update(cx, |ta, cx| ta.set_value("first draft", window, cx));
        });
    });
    let (gate_tx, gate_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_create_comment = Some(gate_rx);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.submit_general_comment(window, cx);
        });
    });
    pump_until(visual_cx, "create_review_comment in flight", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .in_flight_create_comments
            == 1
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.general_composer.clone().update(cx, |ta, cx| {
                ta.set_value("edited while sending", window, cx)
            });
        });
    });
    let _ = gate_tx.send(());
    pump_until(visual_cx, "in-flight general comment saved", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.comments.iter().any(|t| t.root.body == "first draft"))
        })
    });
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert_eq!(
            view.general_composer.read(cx).value().as_ref(),
            "edited while sending"
        );
    });

    // #451: Remote review.deleted closes an active navigation confirmation dialog and routes to Inbox.
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate(AppRoute::Home, window, cx));
        assert!(window.has_active_dialog(cx));
    });
    h.server.emit_event(pb::ReviewEvent {
        event: "review.deleted".to_string(),
        review_id: "rev_1".to_string(),
        ..Default::default()
    });
    pump_until(visual_cx, "remote delete navigated to Reviews", || {
        visual_cx.read_entity(&h.shell, |shell, _| shell.route() == &AppRoute::Reviews)
    });
    visual_cx.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
    });
}

#[gpui::test]
fn review_workbench_older_revision_audit_and_missing_jump_and_archived_guards(
    cx: &mut TestAppContext,
) {
    let (h, visual_cx) = open_connected_shell(cx);

    // Add a review whose latest audit is terminal (Completed) for #455 check.
    {
        let mut guard = h.server.state.lock().expect("lock");
        let now_ts = prost_types::Timestamp {
            seconds: 1_768_478_200,
            nanos: 0,
        };
        let rev_term_info = pb::Review {
            id: "rev_term".to_string(),
            project: "krakozhia".to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            title: "Terminal audit review".to_string(),
            branch: "feat/term".to_string(),
            base_ref: "main".to_string(),
            base_sha: "eee1111".to_string(),
            design_doc_id: String::new(),
            status: pb::ReviewStatus::Open as i32,
            current_revision: 1,
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };
        let term_audit = pb::ReviewAuditDetail {
            audit: Some(pb::ReviewAudit {
                id: "aud_term".to_string(),
                review_id: "rev_term".to_string(),
                revision: 1,
                mode: pb::AuditMode::Full as i32,
                base_revision: 0,
                workflow_id: "wf-term".to_string(),
                workflow_run_id: "run-term".to_string(),
                status: pb::AuditStatus::Completed as i32,
                triage_summary_md: String::new(),
                error_message: String::new(),
                graph_edges: Vec::new(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            }),
            runs: Vec::new(),
            findings: vec![pb::ReviewFinding {
                id: 950,
                audit_id: "aud_term".to_string(),
                review_id: "rev_term".to_string(),
                revision: 1,
                reviewer: "codex".to_string(),
                duplicate_of_id: None,
                severity: pb::FindingSeverity::Medium as i32,
                likelihood: pb::FindingLikelihood::Low as i32,
                category: pb::FindingCategory::Standards as i32,
                file_path: "src/lib.rs".to_string(),
                side: pb::CommentSide::After as i32,
                start_line: 1,
                end_line: 1,
                code_snippet: String::new(),
                title: "Historical note".to_string(),
                body_md: "Completed audit finding.".to_string(),
                trigger_md: String::new(),
                suggested_fix_md: String::new(),
                references: Vec::new(),
                triage_status: pb::FindingTriageStatus::Confirmed as i32,
                main_agent_note: String::new(),
                main_agent_rebuttals: 0,
                human_decision: pb::FindingFixDecision::Approved as i32,
                fixed_in_revision: 0,
                node_key: String::new(),
                found_by_nodes: Vec::new(),
                anchor_verified: None,
                messages: Vec::new(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            }],
            workflow_url: "https://temporal.example/wf-term".to_string(),
        };
        guard.detail_by_id.insert(
            "rev_term".to_string(),
            pb::GetReviewResponse {
                url: "https://kb.example/reviews/rev_term".to_string(),
                audit_workflow_url: String::new(),
                temporal_ui_url: String::new(),
                agent_online: false,
                review: Some(rev_term_info),
                design_doc: None,
                revisions: vec![pb::ReviewRevisionInfo {
                    revision: 1,
                    head_sha: "eee2222".to_string(),
                    step_summary_md: String::new(),
                    status: pb::RevisionStatus::Ready as i32,
                    source_agent: "main".to_string(),
                    created_at: Some(now_ts),
                }],
                revision: Some(pb::ReviewRevision {
                    review_id: "rev_term".to_string(),
                    revision: 1,
                    base_sha: String::new(),
                    head_sha: "eee2222".to_string(),
                    summary_md: String::new(),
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
                files_meta: Vec::new(),
                compare_files_meta: Vec::new(),
                why_notes: Vec::new(),
                comments: Vec::new(),
                latest_audit: Some(term_audit),
            },
        );
    }

    // #445 + #448 + #489 + #453 + #454 on rev_1.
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
    pump_until(visual_cx, "rev_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("rev_1 detail");

    // #507, #509/#528, #529/#506, #537, #544: Workflow URL scoping, inherited guidance, URL validation, and code-ref jump checks.
    visual_cx.read_entity(&detail_entity, |view, _| {
        let d = view.detail.as_ref().expect("detail");
        assert!(view.revision_audit(d).is_some());
        assert_eq!(
            super::header::revision_workflow_url(d, view.revision_audit(d)).as_deref(),
            Some("https://temporal.example/wf-1")
        );
        assert_eq!(
            super::overview::inherited_guidance_revision(&d.revision),
            Some(1)
        );
        assert_eq!(
            super::overview::inherited_guidance_revision(&ReviewRevision {
                revision: 2,
                guidance_from_revision: 2,
                ..Default::default()
            }),
            None
        );

        struct UrlCase {
            raw: &'static str,
            expected: Option<&'static str>,
        }
        let url_cases = [
            UrlCase {
                raw: "HTTPS://TEMPORAL.EXAMPLE/wf-1",
                expected: Some("https://temporal.example/wf-1"),
            },
            UrlCase {
                raw: "https://temporal.example/wf\t-1\n",
                expected: Some("https://temporal.example/wf-1"),
            },
            UrlCase {
                raw: "http://",
                expected: None,
            },
            UrlCase {
                raw: "javascript:alert(1)",
                expected: None,
            },
        ];
        for case in url_cases {
            assert_eq!(valid_http_url(case.raw).as_deref(), case.expected);
        }

        let mut cmp_detail = d.clone();
        cmp_detail.compare_files_meta.clear();
        assert!(super::findings::code_ref_can_jump(
            &cmp_detail,
            Some(2),
            "src/api.rs"
        ));
        assert!(super::findings::code_ref_can_jump(
            &cmp_detail,
            Some(1),
            "src/old_r1_only.rs"
        ));
        assert!(!super::findings::code_ref_can_jump(
            &cmp_detail,
            Some(2),
            "src/missing.rs"
        ));
    });

    // #453/#476: Jumping to a missing file keeps filters intact and does not arm pending_scroll_line.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_findings_only(true, window, cx);
            view.jump_to_file_line(
                None,
                "src/nonexistent.rs",
                DiffSide::Modified,
                42,
                window,
                cx,
            );
        });
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert!(view.findings_only);
        assert!(view.pending_scroll_line.is_none());
        assert_ne!(
            view.selected_file_path.as_deref(),
            Some("src/nonexistent.rs")
        );
    });

    // #445: Viewing r1 isolates latest_audit targeting r2.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "switched to r1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && !view.loading
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        let d = view.detail.as_ref().expect("detail");
        assert!(view.revision_audit(d).is_none());
        assert_eq!(
            super::header::revision_workflow_url(d, view.revision_audit(d)),
            None
        );
    });

    // #454: Post-load reload failure keeps existing detail visible and populates view.error.
    h.server.state.lock().expect("lock").fail_next_get_review = true;
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.reload(window, cx);
        });
    });
    pump_until(visual_cx, "post-load reload error recorded", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.error.is_some()
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert!(view.detail.is_some());
        assert!(view.error.is_some());
    });

    // #493: Archived review rev_2 blocks mutating actions without issuing RPCs.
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
    pump_until(visual_cx, "rev_2 archived detail loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let rev2_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("rev_2 entity");
    visual_cx.update(|window, cx| {
        rev2_entity.update(cx, |view, cx| {
            assert!(view.is_archived());
            view.start_audit(pb::AuditMode::Full, window, cx);
            assert!(!view.busy && view.action_task.is_none());
            view.cancel_audit("aud_x".to_string(), window, cx);
            assert!(!view.busy && view.action_task.is_none());
            view.retry_audit_run(
                "aud_x".to_string(),
                String::new(),
                "agy".to_string(),
                window,
                cx,
            );
            assert!(!view.busy && view.action_task.is_none());
        });
    });
    visual_cx.run_until_parked();
    draw_frames(visual_cx, 1);
    {
        let guard = h.server.state.lock().expect("lock");
        assert!(guard.start_audit_requests.is_empty());
        assert!(guard.cancel_audit_calls.is_empty());
        assert!(guard.retry_run_calls.is_empty());
    }

    // #455, #522, #532: Terminal audit rejects submit_ask_finding without issuing AskReviewFinding RPC.
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_term".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "rev_term detail loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let term_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("rev_term entity");
    visual_cx.update(|window, cx| {
        term_entity.update(cx, |view, cx| {
            view.toggle_ask_composer(950, window, cx);
            let ask = view
                .ask_composers
                .get(&950)
                .expect("ask composer opened")
                .input
                .clone();
            ask.update(cx, |ta, cx| ta.set_value("follow up?", window, cx));
            view.submit_ask_finding("aud_term".to_string(), 950, window, cx);
            assert!(!view.busy && view.action_task.is_none());
        });
    });
    visual_cx.run_until_parked();
    draw_frames(visual_cx, 1);
    assert!(
        h.server
            .state
            .lock()
            .expect("lock")
            .ask_finding_calls
            .is_empty()
    );
}

#[gpui::test]
fn review_workbench_inbox_custom_project_input_and_concurrent_reload_mutation(
    cx: &mut TestAppContext,
) {
    let (h, visual_cx) = open_connected_shell(cx);

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx)
        });
    });
    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.reviews_inbox.clone());
    pump_until(visual_cx, "initial inbox loaded", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading && inbox.reviews.len() == 1
        })
    });

    // #492: Custom unlisted project filter queries server and survives reload().
    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.add_project_filter("  unlisted-proj  ".to_string(), cx);
        });
    });
    pump_until(visual_cx, "custom project filter applied", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading
                && inbox.selected_projects.len() == 1
                && inbox.selected_projects.contains("unlisted-proj")
        })
    });
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.reload(cx);
    });
    pump_until(visual_cx, "refresh preserves custom project filter", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| !inbox.loading)
    });
    visual_cx.read_entity(&inbox_entity, |inbox, _| {
        assert!(inbox.selected_projects.contains("unlisted-proj"));
        assert!(inbox.reviews.is_empty());
    });
    assert!(
        h.server
            .state
            .lock()
            .expect("lock")
            .list_reviews_requests
            .iter()
            .any(|r| r.project == "unlisted-proj")
    );

    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.clear_project_filter(cx);
        });
    });
    pump_until(visual_cx, "project filter cleared", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading && inbox.selected_projects.is_empty() && inbox.reviews.len() == 1
        })
    });

    // #450: Concurrent reload while update_row_status is in flight must still clear busy and reload updated status.
    let (status_tx, status_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_update_status = Some(status_rx);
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
    pump_until(visual_cx, "update_row_status in flight", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .in_flight_status_updates
            == 1
    });

    // Trigger concurrent reload() mid-flight.
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.reload(cx);
    });
    pump_until(
        visual_cx,
        "concurrent reload finished while mutation still in flight",
        || visual_cx.read_entity(&inbox_entity, |inbox, _| !inbox.loading && inbox.busy),
    );

    let _ = status_tx.send(());
    pump_until(
        visual_cx,
        "post-mutation reload cleared busy and updated rev_1 status to Approved",
        || {
            visual_cx.read_entity(&inbox_entity, |inbox, _| {
                !inbox.busy
                    && !inbox.loading
                    && inbox
                        .reviews
                        .first()
                        .is_some_and(|r| r.review.status == pb::ReviewStatus::Approved)
            })
        },
    );
}

#[gpui::test]
fn review_workbench_audit_draft_retry_and_stream_recovery_guards(cx: &mut TestAppContext) {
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
    pump_until(visual_cx, "rev_1 loaded with stream active", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.review_detail.as_ref().is_some_and(|d| {
                let v = d.read(cx);
                v.detail.is_some()
                    && v.agent_status == pb::AgentPresenceStatus::Listening
                    && v.watchers == 1
            })
        })
    });
    draw_frames(visual_cx, 2);

    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    // #502: Cross-side inline range is rejected and does not open inline_composer.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            let cross = DiffLineRange::new("src/lib.rs", DiffSide::Original, 3, 5)
                .with_end_side(DiffSide::Modified);
            view.open_inline_composer(&cross, window, cx);
            assert!(view.inline_composer.is_none());
        });
    });

    // #499: Starting an audit on older r1 while r2 has an active audit prompts confirmation first.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.select_revision(1, window, cx));
    });
    pump_until(visual_cx, "switched to r1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && !view.loading
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.start_audit(pb::AuditMode::Full, window, cx)
        });
    });
    visual_cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
    });
    assert!(
        h.server
            .state
            .lock()
            .expect("lock")
            .start_audit_requests
            .is_empty()
    );
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.select_revision(2, window, cx));
    });
    pump_until(visual_cx, "switched back to r2", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });

    // #504/#536: No-op switch avoids dialogs; general drafts stay isolated per revision without discard prompts.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.general_composer
                .clone()
                .update(cx, |ta, cx| ta.set_value("draft on r2", window, cx));
            view.select_revision(2, window, cx);
            assert!(!view.loading);
        });
    });
    visual_cx.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
        detail_entity.update(cx, |view, cx| view.select_revision(1, window, cx));
        assert!(!window.has_active_dialog(cx));
    });
    pump_until(visual_cx, "switched to r1 without prompt", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && !view.loading
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert_eq!(view.general_composer.read(cx).value().as_ref(), "");
            assert_eq!(
                view.general_drafts_by_revision.get(&2).map(String::as_str),
                Some("draft on r2")
            );
            assert!(view.has_unsent_drafts(cx));
            view.general_composer
                .clone()
                .update(cx, |ta, cx| ta.set_value("draft on r1", window, cx));
            view.select_revision(2, window, cx);
        });
    });
    pump_until(visual_cx, "restored r2 draft", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert_eq!(
                view.general_composer.read(cx).value().as_ref(),
                "draft on r2"
            );
            assert_eq!(
                view.general_drafts_by_revision.get(&1).map(String::as_str),
                Some("draft on r1")
            );
            assert!(!view.general_drafts_by_revision.contains_key(&2));
            view.general_composer
                .clone()
                .update(cx, |ta, cx| ta.set_value("", window, cx));
            view.general_drafts_by_revision.clear();
        });
    });

    // #500: While switching revisions is in flight, open_inline_composer is ignored.
    let (switch_tx, switch_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_get_review = Some(switch_rx);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.select_revision(1, window, cx));
    });
    pump_until(visual_cx, "revision switch in flight", || {
        h.server.state.lock().expect("lock").in_flight_get_reviews == 1
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.is_switching_view());
            view.open_inline_composer(
                &DiffLineRange::new("src/lib.rs", DiffSide::Modified, 3, 3),
                window,
                cx,
            );
            assert!(view.inline_composer.is_none());
        });
    });
    let _ = switch_tx.send(());
    pump_until(visual_cx, "r1 loaded after gate", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && !view.loading
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.select_revision(2, window, cx));
    });
    pump_until(visual_cx, "returned to r2", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });

    // #505: Replacing latest_audit prunes stale ask_composers entries and updates has_unsent_drafts.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.toggle_ask_composer(901, window, cx);
            if let Some(entry) = view.ask_composers.get(&901).map(|e| e.input.clone()) {
                entry.update(cx, |ta, cx| ta.set_value("question on 901", window, cx));
            }
            assert!(view.has_unsent_drafts(cx));
            view.apply_audit_detail(
                ReviewAuditDetail {
                    audit: ReviewAudit {
                        id: "aud_2".to_string(),
                        review_id: "rev_1".to_string(),
                        revision: 2,
                        status: pb::AuditStatus::Reviewing,
                        ..Default::default()
                    },
                    runs: Vec::new(),
                    findings: Vec::new(),
                    workflow_url: String::new(),
                },
                cx,
            );
            assert!(!view.ask_composers.contains_key(&901));
            assert!(!view.has_unsent_drafts(cx));
        });
    });

    // #508: Failed switch stores failed_load_target and retry_load retries switching to r1.
    h.server.state.lock().expect("lock").fail_next_get_review = true;
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.select_revision(1, window, cx));
    });
    pump_until(visual_cx, "r1 switch failed", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.error.is_some()
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.viewed_revision, 2);
        assert!(
            view.failed_load_target
                .as_ref()
                .is_some_and(|f| f.target.revision == 1 && f.target.is_switching())
        );
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.retry_load(window, cx));
    });
    pump_until(visual_cx, "retry_load loaded r1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.viewed_revision == 1 && view.error.is_none()
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert!(view.failed_load_target.is_none());
    });

    // #515: file.viewed received while GetReview is in flight survives apply_loaded_detail.
    let (viewed_tx, viewed_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_get_review = Some(viewed_rx);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.select_revision(2, window, cx));
    });
    pump_until(visual_cx, "r2 get_review held in flight", || {
        h.server.state.lock().expect("lock").in_flight_get_reviews == 1
    });
    h.server.emit_event(pb::ReviewEvent {
        event: "file.viewed".to_string(),
        review_id: "rev_1".to_string(),
        file_id: 101,
        viewed: Some(true),
        ..Default::default()
    });
    pump_until(visual_cx, "pending_viewed_updates captured", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.pending_viewed_updates.get(&101) == Some(&true)
        })
    });
    let _ = viewed_tx.send(());
    pump_until(visual_cx, "r2 loaded with preserved viewed state", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.viewed_revision == 2
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert!(
            view.detail
                .as_ref()
                .expect("detail")
                .files_meta
                .iter()
                .find(|f| f.id == 101)
                .expect("file 101")
                .viewed
        );
    });

    // #514 & #525: StreamEvent::Failed resets agent_status/replying_comment_id; reconnect_watch_stream recovers.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.replying_comment_id = 42;
            view.handle_watch_stream_event(
                StreamEvent::Failed(ApiError::Status {
                    code: tonic::Code::PermissionDenied,
                    message: "stream denied".to_string(),
                }),
                window,
                cx,
            );
            assert_eq!(view.agent_status, pb::AgentPresenceStatus::Unspecified);
            assert_eq!(view.replying_comment_id, 0);
            assert_eq!(view.watchers, 0);
            assert!(view.stream_interrupted);
            assert!(matches!(
                view.watch_stream_state,
                WatchStreamState::Failed(_)
            ));
            view.stream_had_initial_state = false;
        });
    });
    let prev_reqs = h
        .server
        .state
        .lock()
        .expect("lock")
        .get_review_requests
        .len();
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.reconnect_watch_stream(window, cx));
    });
    pump_until(
        visual_cx,
        "watch reconnect restored presence and scheduled refresh",
        || {
            visual_cx.read_entity(&detail_entity, |view, _| {
                !view.stream_interrupted
                    && view.agent_status == pb::AgentPresenceStatus::Listening
                    && view.debounced_refresh_task.is_some()
            })
        },
    );
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(200));
    pump_until(visual_cx, "watch reconnect refreshed detail", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .get_review_requests
            .len()
            > prev_reqs
            && visual_cx.read_entity(&detail_entity, |view, _| !view.loading)
    });
}

#[gpui::test]
fn review_workbench_viewport_preservation_tree_reveal_and_stream_navigation(
    cx: &mut TestAppContext,
) {
    let (h, visual_cx) = open_connected_shell(cx);

    {
        let mut guard = h.server.state.lock().expect("lock");
        let now_ts = prost_types::Timestamp {
            seconds: 1_768_478_300,
            nanos: 0,
        };
        let rev_info = pb::Review {
            id: "rev_stream".to_string(),
            project: "krakozhia".to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            title: "Stream & viewport review".to_string(),
            branch: "feat/viewport".to_string(),
            base_ref: "main".to_string(),
            base_sha: "fff1111".to_string(),
            design_doc_id: String::new(),
            status: pb::ReviewStatus::Open as i32,
            current_revision: 1,
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };
        let make_meta = |id: i64, path: &str, change_type: pb::FileChangeType, omitted: &str| {
            pb::ReviewFileMeta {
                id,
                review_id: "rev_stream".to_string(),
                revision: 1,
                path: path.to_string(),
                old_path: String::new(),
                change_type: change_type as i32,
                language: "rust".to_string(),
                added_lines: 1,
                deleted_lines: 1,
                before_sha: format!("b{id}"),
                after_sha: format!("a{id}"),
                omitted_reason: omitted.to_string(),
                viewed: false,
            }
        };
        let mut files_meta = Vec::new();
        files_meta.push(make_meta(
            1001,
            "a/b/c/deep.rs",
            pb::FileChangeType::Modified,
            "",
        ));
        guard.files_by_id.insert(
            1001,
            pb::ReviewFile {
                id: 1001,
                review_id: "rev_stream".to_string(),
                revision: 1,
                path: "a/b/c/deep.rs".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 1,
                deleted_lines: 1,
                before_content: "l1\nl2\nold\nl4\nl5\nl6\n".to_string(),
                after_content: "l1\nl2\nnew\nl4\nl5\nl6\n".to_string(),
                before_sha: "b1001".to_string(),
                after_sha: "a1001".to_string(),
                unified_diff: String::new(),
                omitted_reason: String::new(),
                viewed: false,
            },
        );
        files_meta.push(make_meta(1002, "bad.rs", pb::FileChangeType::Modified, ""));
        guard.files_by_id.insert(
            1002,
            pb::ReviewFile {
                id: 1002,
                review_id: "rev_stream".to_string(),
                revision: 1,
                path: "bad.rs".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 0,
                deleted_lines: 0,
                before_content: String::new(),
                after_content: String::new(),
                before_sha: "b1002".to_string(),
                after_sha: "a1002".to_string(),
                unified_diff: "corrupt diff payload".to_string(),
                omitted_reason: String::new(),
                viewed: false,
            },
        );
        files_meta.push(make_meta(
            1003,
            "deleted.rs",
            pb::FileChangeType::Deleted,
            "",
        ));
        guard.files_by_id.insert(
            1003,
            pb::ReviewFile {
                id: 1003,
                review_id: "rev_stream".to_string(),
                revision: 1,
                path: "deleted.rs".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Deleted as i32,
                language: "rust".to_string(),
                added_lines: 0,
                deleted_lines: 2,
                before_content: "old1\nold2\n".to_string(),
                after_content: String::new(),
                before_sha: "b1003".to_string(),
                after_sha: String::new(),
                unified_diff: String::new(),
                omitted_reason: String::new(),
                viewed: false,
            },
        );
        files_meta.push(make_meta(
            1004,
            "src/held.rs",
            pb::FileChangeType::Modified,
            "",
        ));
        guard.files_by_id.insert(
            1004,
            pb::ReviewFile {
                id: 1004,
                review_id: "rev_stream".to_string(),
                revision: 1,
                path: "src/held.rs".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 1,
                deleted_lines: 1,
                before_content: "held_before\n".to_string(),
                after_content: "held_after\n".to_string(),
                before_sha: "b1004".to_string(),
                after_sha: "a1004".to_string(),
                unified_diff: String::new(),
                omitted_reason: String::new(),
                viewed: false,
            },
        );
        for idx in 0..255 {
            let fid = 1100 + idx as i64;
            let path = format!("filler/f_{idx:03}.rs");
            files_meta.push(make_meta(
                fid,
                &path,
                pb::FileChangeType::Modified,
                "generated",
            ));
        }
        files_meta.push(make_meta(
            1400,
            "z/tail.rs",
            pb::FileChangeType::Modified,
            "",
        ));
        guard.files_by_id.insert(
            1400,
            pb::ReviewFile {
                id: 1400,
                review_id: "rev_stream".to_string(),
                revision: 1,
                path: "z/tail.rs".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 1,
                deleted_lines: 1,
                before_content: "tail_before\n".to_string(),
                after_content: "tail_after\n".to_string(),
                before_sha: "b1400".to_string(),
                after_sha: "a1400".to_string(),
                unified_diff: String::new(),
                omitted_reason: String::new(),
                viewed: false,
            },
        );
        guard.detail_by_id.insert(
            "rev_stream".to_string(),
            pb::GetReviewResponse {
                url: "https://kb.example/reviews/rev_stream".to_string(),
                audit_workflow_url: String::new(),
                temporal_ui_url: String::new(),
                agent_online: false,
                review: Some(rev_info),
                design_doc: None,
                revisions: vec![pb::ReviewRevisionInfo {
                    revision: 1,
                    head_sha: "fff2222".to_string(),
                    step_summary_md: String::new(),
                    status: pb::RevisionStatus::Ready as i32,
                    source_agent: "main".to_string(),
                    created_at: Some(now_ts),
                }],
                revision: Some(pb::ReviewRevision {
                    review_id: "rev_stream".to_string(),
                    revision: 1,
                    base_sha: String::new(),
                    head_sha: "fff2222".to_string(),
                    summary_md: String::new(),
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
                files_meta,
                compare_files_meta: Vec::new(),
                why_notes: Vec::new(),
                comments: Vec::new(),
                latest_audit: None,
            },
        );
    }

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::ReviewDetail {
                    id: "rev_stream".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "rev_stream loaded with deep.rs", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.review_detail.as_ref().is_some_and(|d| {
                let v = d.read(cx);
                v.detail.is_some() && v.focused_mode && v.diff_state.read(cx).files().len() == 1
            })
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("rev_stream entity");

    // #501: Metadata refresh with unchanged diff files preserves diff_state.selected_lines().
    let expected_sel = DiffLineRange::new("a/b/c/deep.rs", DiffSide::Modified, 2, 4);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.diff_state.update(cx, |state, cx| {
                state.set_selected_lines(Some(expected_sel.clone()), cx);
            });
            assert_eq!(
                view.diff_state.read(cx).selected_lines(),
                Some(expected_sel.clone())
            );
            view.reload(window, cx);
        });
    });
    pump_until(visual_cx, "rev_stream reload complete", || {
        visual_cx.read_entity(&detail_entity, |view, _| !view.loading)
    });
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert_eq!(
            view.diff_state.read(cx).selected_lines(),
            Some(expected_sel)
        );
    });

    // #534: Out-of-range line jump on an already-cached file clears pending_scroll_line.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.jump_to_file_line(None, "a/b/c/deep.rs", DiffSide::Modified, 999, window, cx);
            assert!(view.pending_scroll_line.is_none());
        });
    });

    // #513: jump_to_file_header opens a deleted file without arming pending_scroll_line.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.jump_to_file_header("deleted.rs", window, cx));
            assert!(view.pending_scroll_line.is_none());
        });
    });
    let deleted_key = ReviewFileCacheKey::RevisionFile {
        review_id: "rev_stream".to_string(),
        file_id: 1003,
    };
    pump_until(visual_cx, "deleted.rs cached", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.file_cache.peek(&deleted_key).is_some()
        })
    });

    // #512: Collapsing parent directory and jumping to deep.rs reveals ancestors before selecting.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            let collapsed_root = TreeItem::new("dir:a", "a").expanded(false).children(vec![
                TreeItem::new("dir:a/b", "b").expanded(false).children(vec![
                    TreeItem::new("dir:a/b/c", "c")
                        .expanded(false)
                        .children(vec![TreeItem::new("file:a/b/c/deep.rs", "deep.rs")]),
                ]),
            ]);
            view.tree_state.update(cx, |tree, cx| {
                tree.set_items(
                    vec![
                        collapsed_root,
                        TreeItem::new("file:bad.rs", "bad.rs"),
                        TreeItem::new("file:deleted.rs", "deleted.rs"),
                        TreeItem::new("dir:src", "src")
                            .expanded(true)
                            .children(vec![TreeItem::new("file:src/held.rs", "held.rs")]),
                        TreeItem::new("dir:z", "z")
                            .expanded(true)
                            .children(vec![TreeItem::new("file:z/tail.rs", "tail.rs")]),
                    ],
                    cx,
                );
                assert!(
                    tree.index_of(&SharedString::from("file:a/b/c/deep.rs"))
                        .is_none()
                );
            });
            view.jump_to_file_line(None, "a/b/c/deep.rs", DiffSide::Modified, 3, window, cx);
            let tree = view.tree_state.read(cx);
            assert!(
                tree.index_of(&SharedString::from("file:a/b/c/deep.rs"))
                    .is_some()
            );
            assert_eq!(
                tree.selected_item().map(|item| item.id.as_ref()),
                Some("file:a/b/c/deep.rs")
            );
        });
    });

    // #535: Unparseable diff with empty omitted_reason records a parse error instead of caching Ok.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_file_by_path("bad.rs", window, cx);
        });
    });
    let bad_key = ReviewFileCacheKey::RevisionFile {
        review_id: "rev_stream".to_string(),
        file_id: 1002,
    };
    pump_until(visual_cx, "bad.rs recorded parse error", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.file_errors.contains_key(&bad_key)
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert!(view.file_cache.peek(&bad_key).is_none());
    });

    // #510: Selecting an unloaded file in Stream mode arms pending_scroll_file and resolves on load.
    let (held_tx, held_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_file = Some(HeldFileFetch {
        file_id: 1004,
        gate: held_rx,
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.set_focused_mode(false, window, cx));
    });
    pump_until(visual_cx, "src/held.rs fetch in flight", || {
        h.server.state.lock().expect("lock").in_flight_held_files == 1
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_file_by_path("src/held.rs", window, cx);
            assert_eq!(view.pending_scroll_file.as_deref(), Some("src/held.rs"));
        });
    });
    let _ = held_tx.send(());
    pump_until(visual_cx, "pending_scroll_file cleared once loaded", || {
        visual_cx.read_entity(&detail_entity, |view, cx| {
            view.pending_scroll_file.is_none()
                && view
                    .diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/held.rs")
        })
    });

    // #511/#533: Selecting or jumping to a file at index >= MAX_STREAM_MODE_FILES switches to Focused mode.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(!view.focused_mode);
            view.select_file_by_path("z/tail.rs", window, cx);
            assert!(view.focused_mode);
            assert_eq!(view.selected_file_path.as_deref(), Some("z/tail.rs"));

            view.set_focused_mode(false, window, cx);
            assert!(!view.focused_mode);
            view.jump_to_file_line(None, "z/tail.rs", DiffSide::Modified, 1, window, cx);
            assert!(view.focused_mode);
            assert_eq!(view.selected_file_path.as_deref(), Some("z/tail.rs"));
        });
    });
}

#[gpui::test]
fn review_workbench_revision3_edge_regressions(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);

    // Load inbox rows first so mark_connection_failed clearing can be observed later.
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx)
        });
    });
    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.reviews_inbox.clone());
    pump_until(visual_cx, "inbox populated", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading && !inbox.reviews.is_empty()
        })
    });

    // Navigate to rev_1 (r2).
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
    pump_until(visual_cx, "rev_1 detail loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    // #541 (pending_load_target): reload() while select_revision(1) is in flight keeps target r1.
    let (gate_tx, gate_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_get_review = Some(gate_rx);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.select_revision(1, window, cx));
    });
    pump_until(visual_cx, "select_revision(1) in flight", || {
        h.server.state.lock().expect("lock").in_flight_get_reviews == 1
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.reload(window, cx));
    });
    let _ = gate_tx.send(());
    pump_until(visual_cx, "reload preserved r1 target", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.viewed_revision == 1
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.select_revision(2, window, cx));
    });
    pump_until(visual_cx, "returned to r2", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.viewed_revision == 2
        })
    });

    // #541 (revision.ready): same rev refreshes without notice; higher notice is not overwritten by older rev.
    h.server.emit_event(pb::ReviewEvent {
        event: "revision.ready".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        ..Default::default()
    });
    pump_until(
        visual_cx,
        "same-rev revision.ready scheduled refresh",
        || {
            visual_cx.read_entity(&detail_entity, |view, _| {
                view.debounced_refresh_task.is_some() && view.pending_revision_notice.is_none()
            })
        },
    );
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(200));
    pump_until(visual_cx, "same-rev refresh finished", || {
        visual_cx.read_entity(&detail_entity, |view, _| !view.loading)
    });

    h.server.emit_event(pb::ReviewEvent {
        event: "revision.ready".to_string(),
        review_id: "rev_1".to_string(),
        revision: 4,
        ..Default::default()
    });
    pump_until(visual_cx, "r4 notice set", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.pending_revision_notice
                .as_ref()
                .is_some_and(|n| n.revision == 4)
        })
    });
    h.server.emit_event(pb::ReviewEvent {
        event: "revision.ready".to_string(),
        review_id: "rev_1".to_string(),
        revision: 3,
        ..Default::default()
    });
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(200));
    pump_until(visual_cx, "older r3 notice did not overwrite r4", || {
        visual_cx.read_entity(&detail_entity, |view, _| !view.loading)
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(
            view.pending_revision_notice.as_ref().map(|n| n.revision),
            Some(4)
        );
    });

    // #541: Cross-revision jump switches revision and clears pending_scroll_line; failed file also clears it.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.jump_to_file_line(Some(1), "src/lib.rs", DiffSide::Modified, 3, window, cx);
        });
    });
    pump_until(
        visual_cx,
        "cross-revision jump loaded r1 src/lib.rs",
        || {
            visual_cx.read_entity(&detail_entity, |view, cx| {
                !view.loading
                    && view.viewed_revision == 1
                    && view.selected_file_path.as_deref() == Some("src/lib.rs")
                    && !view.diff_state.read(cx).files().is_empty()
            })
        },
    );
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert!(view.pending_scroll_line.is_none());
    });

    h.server
        .state
        .lock()
        .expect("lock")
        .fail_file_ids
        .insert(102);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.jump_to_file_line(None, "src/api.rs", DiffSide::Modified, 2, window, cx);
        });
    });
    let err_key = ReviewFileCacheKey::RevisionFile {
        review_id: "rev_1".to_string(),
        file_id: 102,
    };
    pump_until(visual_cx, "failed file jump recorded error", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.file_errors.contains_key(&err_key)
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert!(view.pending_scroll_line.is_none());
    });

    // #541: Active -> terminal audit transition while Ask composer is open prunes ask_composers.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| view.select_revision(2, window, cx));
    });
    pump_until(visual_cx, "back on r2", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.viewed_revision == 2
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.toggle_ask_composer(901, window, cx);
            let input = view
                .ask_composers
                .get(&901)
                .expect("ask open")
                .input
                .clone();
            input.update(cx, |ta, cx| ta.set_value("question in flight", window, cx));
            assert!(view.has_unsent_drafts(cx));
            view.cancel_audit("aud_1".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "cancelled audit pruned ask composer", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && !view.loading
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .is_some_and(|a| a.audit.status == pb::AuditStatus::Cancelled)
        })
    });
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert!(view.ask_composers.is_empty());
        assert!(!view.has_unsent_drafts(cx));
    });

    // #541: close_command_search restores focus to ReviewDetailView.
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.open_command_search(window, cx);
            assert!(shell.is_search_open());
            shell.close_command_search(window, cx);
            assert!(!shell.is_search_open());
        });
    });
    draw_frames(visual_cx, 1);
    visual_cx.update(|window, cx| {
        assert!(detail_entity.read(cx).focus_handle.is_focused(window));
    });

    // #541: Connection failure clears reviews_inbox and disconnects open review_detail.
    visual_cx.update(|_, cx| {
        h.shell.update(cx, |shell, cx| {
            assert!(!shell.connect_with_config(
                &ConnectionConfig {
                    grpc_url: "http://[invalid".to_string(),
                    token: VALID_TOKEN.to_string(),
                },
                cx,
            ));
            assert!(matches!(
                shell.connection_state(),
                ConnectionState::Failed(_)
            ));
        });
    });
    visual_cx.read_entity(&inbox_entity, |inbox, _| {
        assert!(inbox.reviews.is_empty());
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert!(!view.connected);
        assert!(view.detail.is_none());
    });
}

#[gpui::test]
fn review_workbench_inplace_stream_deltas_skip_reload_and_preserve_drafts(cx: &mut TestAppContext) {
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

    pump_until(visual_cx, "review rev_1 loaded for in-place deltas", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.review_detail.as_ref().is_some_and(|d| {
                let d = d.read(cx);
                !d.loading && d.detail.is_some()
            })
        })
    });
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("detail_entity")
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.general_composer.update(cx, |ta, cx| {
                ta.set_value("draft general inplace", window, cx)
            });
            view.open_inline_composer(
                &DiffLineRange::new(
                    SharedString::from("crates/app/src/main.rs"),
                    DiffSide::Modified,
                    2,
                    2,
                ),
                window,
                cx,
            );
            view.inline_composer
                .as_ref()
                .expect("inline open")
                .input
                .update(cx, |ta, cx| {
                    ta.set_value("draft inline inplace", window, cx)
                });
            view.toggle_ask_composer(901, window, cx);
            view.ask_composers
                .get(&901)
                .expect("ask open")
                .input
                .update(cx, |ta, cx| ta.set_value("draft ask inplace", window, cx));
        });
    });

    let before_get_count = h
        .server
        .state
        .lock()
        .expect("lock")
        .get_review_requests
        .len();

    h.server.emit_event(pb::ReviewEvent {
        event: "comment.created".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        comment: Some(pb::ReviewComment {
            id: 700,
            review_id: "rev_1".to_string(),
            revision: 2,
            file_path: "crates/app/src/main.rs".to_string(),
            side: pb::CommentSide::After as i32,
            start_line: 2,
            end_line: 2,
            author: pb::CommentAuthor::Human as i32,
            body: "Root comment streamed in-place".to_string(),
            status: pb::CommentStatus::Open as i32,
            ..Default::default()
        }),
        ..Default::default()
    });
    h.server.emit_event(pb::ReviewEvent {
        event: "comment.replied".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        status: "addressed".to_string(),
        comment: Some(pb::ReviewComment {
            id: 701,
            review_id: "rev_1".to_string(),
            revision: 2,
            parent_id: Some(700),
            author: pb::CommentAuthor::Agent as i32,
            body: "Agent reply streamed in-place".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    });
    pump_until(
        visual_cx,
        "comment.replied updated parent thread status to Addressed in place",
        || {
            visual_cx.read_entity(&detail_entity, |view, _| {
                view.detail.as_ref().is_some_and(|d| {
                    d.comments.iter().any(|t| {
                        t.root.id == 700
                            && t.root.status == pb::CommentStatus::Addressed
                            && t.replies.iter().any(|r| r.id == 701)
                    })
                })
            })
        },
    );
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .get_review_requests
            .len(),
        before_get_count,
        "comment.replied with parent status must not trigger GetReview"
    );
    h.server.emit_event(pb::ReviewEvent {
        event: "comment.status".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        comment: Some(pb::ReviewComment {
            id: 700,
            review_id: "rev_1".to_string(),
            revision: 2,
            file_path: "crates/app/src/main.rs".to_string(),
            side: pb::CommentSide::After as i32,
            start_line: 2,
            end_line: 2,
            author: pb::CommentAuthor::Human as i32,
            body: "Root comment streamed in-place".to_string(),
            status: pb::CommentStatus::Resolved as i32,
            ..Default::default()
        }),
        ..Default::default()
    });
    h.server.emit_event(pb::ReviewEvent {
        event: "audit.updated".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        audit_id: "aud_1".to_string(),
        audit_status: "awaiting_human".to_string(),
        audit_detail: Some(pb::ReviewAuditDetail {
            audit: Some(pb::ReviewAudit {
                id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                status: pb::AuditStatus::AwaitingHuman as i32,
                triage_summary_md: "Streamed updated triage summary".to_string(),
                ..Default::default()
            }),
            findings: vec![pb::ReviewFinding {
                id: 901,
                audit_id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                reviewer: "codex".to_string(),
                severity: pb::FindingSeverity::High as i32,
                category: pb::FindingCategory::Bug as i32,
                file_path: "src/lib.rs".to_string(),
                start_line: 2,
                end_line: 2,
                title: "Confirmed finding".to_string(),
                triage_status: pb::FindingTriageStatus::Confirmed as i32,
                ..Default::default()
            }],
            ..Default::default()
        }),
        review_summary: Some(pb::ReviewSummary {
            review: Some(pb::Review {
                id: "rev_1".to_string(),
                project: "krakozhia".to_string(),
                title: "Initial review title".to_string(),
                status: pb::ReviewStatus::ChangesRequested as i32,
                current_revision: 2,
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    });

    pump_until(
        visual_cx,
        "all comment, audit, and summary deltas applied in place",
        || {
            visual_cx.read_entity(&detail_entity, |view, _| {
                view.detail.as_ref().is_some_and(|d| {
                    d.review.status == pb::ReviewStatus::ChangesRequested
                        && d.comments.iter().any(|t| {
                            t.root.id == 700
                                && t.root.status == pb::CommentStatus::Resolved
                                && t.replies.iter().any(|r| r.id == 701)
                        })
                        && d.latest_audit.as_ref().is_some_and(|a| {
                            a.audit.triage_summary_md == "Streamed updated triage summary"
                        })
                })
            })
        },
    );

    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(250));
    draw_frames(visual_cx, 2);

    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .get_review_requests
            .len(),
        before_get_count,
        "in-place stream deltas must not emit fallback GetReview RPCs"
    );
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert!(view.debounced_refresh_task.is_none());
        assert_eq!(
            view.general_composer.read(cx).value().as_ref(),
            "draft general inplace"
        );
        assert_eq!(
            view.inline_composer
                .as_ref()
                .expect("inline draft preserved")
                .input
                .read(cx)
                .value()
                .as_ref(),
            "draft inline inplace"
        );
        assert_eq!(
            view.ask_composers
                .get(&901)
                .expect("ask draft preserved")
                .input
                .read(cx)
                .value()
                .as_ref(),
            "draft ask inplace"
        );
    });

    // audit.updated while findings_only is active syncs tree_state and diff_state in place.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_focused_mode(false, window, cx);
            view.set_findings_only(true, window, cx);
        });
    });
    pump_until(
        visual_cx,
        "findings_only hides src/api.rs initially",
        || {
            visual_cx.read_entity(&detail_entity, |view, cx| {
                let files = view.diff_state.read(cx).files();
                files.iter().any(|f| f.path().as_ref() == "src/lib.rs")
                    && !files.iter().any(|f| f.path().as_ref() == "src/api.rs")
                    && view
                        .tree_state
                        .read(cx)
                        .index_of(&SharedString::from("file:src/api.rs"))
                        .is_none()
            })
        },
    );
    let before_audit_tree_sync_calls = h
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
        audit_detail: Some(pb::ReviewAuditDetail {
            audit: Some(pb::ReviewAudit {
                id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                status: pb::AuditStatus::AwaitingHuman as i32,
                ..Default::default()
            }),
            findings: vec![
                pb::ReviewFinding {
                    id: 901,
                    audit_id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    reviewer: "codex".to_string(),
                    severity: pb::FindingSeverity::High as i32,
                    category: pb::FindingCategory::Bug as i32,
                    file_path: "src/lib.rs".to_string(),
                    start_line: 2,
                    end_line: 2,
                    title: "Confirmed finding".to_string(),
                    triage_status: pb::FindingTriageStatus::Confirmed as i32,
                    ..Default::default()
                },
                pb::ReviewFinding {
                    id: 903,
                    audit_id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    reviewer: "codex".to_string(),
                    severity: pb::FindingSeverity::Medium as i32,
                    category: pb::FindingCategory::Security as i32,
                    file_path: "src/api.rs".to_string(),
                    start_line: 2,
                    end_line: 2,
                    title: "New api finding".to_string(),
                    triage_status: pb::FindingTriageStatus::Confirmed as i32,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    });
    pump_until(
        visual_cx,
        "audit.updated revealed src/api.rs in findings_only tree and diff_state",
        || {
            visual_cx.read_entity(&detail_entity, |view, cx| {
                view.tree_state
                    .read(cx)
                    .index_of(&SharedString::from("file:src/api.rs"))
                    .is_some()
                    && view
                        .diff_state
                        .read(cx)
                        .files()
                        .iter()
                        .any(|f| f.path().as_ref() == "src/api.rs")
            })
        },
    );
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .get_review_requests
            .len(),
        before_audit_tree_sync_calls,
        "findings_only tree/diff sync after audit.updated must not reload GetReview"
    );

    // Older revision audit event must not overwrite newer revision latest_audit.
    visual_cx.update_entity(&detail_entity, |view, cx| {
        view.detail
            .as_mut()
            .expect("detail present")
            .revision
            .revision = 1;
        let applied = view.apply_audit_detail(
            ReviewAuditDetail {
                workflow_url: String::new(),
                audit: ReviewAudit {
                    id: "aud_old_r1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 1,
                    status: pb::AuditStatus::Completed,
                    ..Default::default()
                },
                runs: Vec::new(),
                findings: Vec::new(),
            },
            cx,
        );
        assert!(!applied);
        assert_eq!(
            view.detail
                .as_ref()
                .and_then(|d| d.latest_audit.as_ref())
                .map(|a| a.audit.revision),
            Some(2)
        );
        view.detail
            .as_mut()
            .expect("detail present")
            .revision
            .revision = 2;
    });

    // comment.replied with empty status triggers fallback GetReview while preserving drafts.
    let before_missing_status_calls = h
        .server
        .state
        .lock()
        .expect("lock")
        .get_review_requests
        .len();
    h.server.emit_event(pb::ReviewEvent {
        event: "comment.replied".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        status: String::new(),
        comment: Some(pb::ReviewComment {
            id: 702,
            review_id: "rev_1".to_string(),
            revision: 2,
            parent_id: Some(700),
            author: pb::CommentAuthor::Agent as i32,
            body: "Reply without status triggers refresh".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    });
    pump_until(
        visual_cx,
        "reply 702 applied and debounced refresh armed",
        || {
            visual_cx.read_entity(&detail_entity, |view, _| {
                view.debounced_refresh_task.is_some()
                    && view.detail.as_ref().is_some_and(|d| {
                        d.comments
                            .iter()
                            .any(|t| t.replies.iter().any(|r| r.id == 702))
                    })
            })
        },
    );
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(250));
    pump_until(
        visual_cx,
        "fallback GetReview ran when comment.replied lacked status",
        || {
            h.server
                .state
                .lock()
                .expect("lock")
                .get_review_requests
                .len()
                > before_missing_status_calls
                && visual_cx.read_entity(&detail_entity, |view, _| !view.loading)
        },
    );
    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert_eq!(
            view.general_composer.read(cx).value().as_ref(),
            "draft general inplace"
        );
        assert_eq!(
            view.ask_composers
                .get(&901)
                .expect("ask draft still preserved")
                .input
                .read(cx)
                .value()
                .as_ref(),
            "draft ask inplace"
        );
    });
}

#[gpui::test]
fn review_workbench_inbox_live_workspace_updates_and_typeahead(cx: &mut TestAppContext) {
    for (idx, filter) in [
        InboxStatusFilter::Active,
        InboxStatusFilter::All,
        InboxStatusFilter::Open,
        InboxStatusFilter::ChangesRequested,
        InboxStatusFilter::Approved,
        InboxStatusFilter::Archived,
        InboxStatusFilter::Draft,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(filter.index(), idx);
        assert_eq!(InboxStatusFilter::from_index(idx), filter);
    }

    let (h, visual_cx) = open_connected_shell(cx);

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx)
        });
    });

    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.reviews_inbox.clone());
    pump_until(visual_cx, "initial inbox loaded via ListReviews", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading && inbox.reviews.len() == 1
        })
    });
    let initial_list_calls = h
        .server
        .state
        .lock()
        .expect("lock")
        .list_reviews_requests
        .len();

    let ws_entity = visual_cx.update(|_, cx| cx.global::<WorkspaceStoreGlobal>().0.clone());
    visual_cx.update_entity(&ws_entity, |store, cx| {
        store.state.apply_snapshot(pb::WorkspaceSnapshot {
            seq: 10,
            reviews: vec![
                pb::ReviewSummary {
                    review: Some(pb::Review {
                        id: "rev_ws_1".to_string(),
                        project: "krakozhia".to_string(),
                        title: "Live review one".to_string(),
                        status: pb::ReviewStatus::Open as i32,
                        current_revision: 1,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                pb::ReviewSummary {
                    review: Some(pb::Review {
                        id: "rev_ws_2".to_string(),
                        project: "rapira".to_string(),
                        title: "Live review two".to_string(),
                        status: pb::ReviewStatus::Approved as i32,
                        current_revision: 2,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        cx.notify();
    });
    draw_frames(visual_cx, 2);

    visual_cx.read_entity(&inbox_entity, |inbox, _| {
        assert_eq!(inbox.reviews.len(), 2);
        assert!(inbox.reviews.iter().any(|r| r.review.id == "rev_ws_1"));
        assert!(inbox.reviews.iter().any(|r| r.review.id == "rev_ws_2"));
    });
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .list_reviews_requests
            .len(),
        initial_list_calls,
        "live WorkspaceStore snapshot should update Inbox without ListReviews"
    );

    // Multi-select project filtering projects locally from WorkspaceStore with zero extra RPCs.
    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.add_project_filter("rapira".to_string(), cx);
        });
    });
    pump_until(
        visual_cx,
        "single project filter projected matching WorkspaceStore row",
        || {
            visual_cx.read_entity(&inbox_entity, |inbox, _| {
                inbox.selected_projects.contains("rapira")
                    && inbox.reviews.len() == 1
                    && inbox.reviews[0].review.id == "rev_ws_2"
            })
        },
    );
    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.add_project_filter("krakozhia".to_string(), cx);
        });
    });
    pump_until(
        visual_cx,
        "multi-project filter projected both WorkspaceStore rows",
        || {
            visual_cx.read_entity(&inbox_entity, |inbox, _| {
                inbox.selected_projects.len() == 2 && inbox.reviews.len() == 2
            })
        },
    );
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .list_reviews_requests
            .len(),
        initial_list_calls,
        "WorkspaceStore projection should filter without extra ListReviews calls"
    );

    // Removing one pill narrows back to the remaining project; clearing shows live deltas too.
    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.remove_project_filter("rapira", cx);
        });
    });
    pump_until(
        visual_cx,
        "removing one project pill narrows to remaining project",
        || {
            visual_cx.read_entity(&inbox_entity, |inbox, _| {
                inbox.selected_projects.len() == 1
                    && inbox.selected_projects.contains("krakozhia")
                    && inbox.reviews.len() == 1
                    && inbox.reviews[0].review.id == "rev_ws_1"
            })
        },
    );

    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.clear_project_filter(cx);
        });
    });
    visual_cx.update_entity(&ws_entity, |store, cx| {
        store.state.apply_delta(pb::WorkspaceDelta {
            seq: 11,
            change: Some(pb::workspace_delta::Change::ReviewUpserted(
                pb::ReviewSummary {
                    review: Some(pb::Review {
                        id: "rev_ws_3".to_string(),
                        project: "delta-proj".to_string(),
                        title: "Live delta three".to_string(),
                        status: pb::ReviewStatus::Open as i32,
                        current_revision: 1,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        });
        cx.notify();
    });
    pump_until(
        visual_cx,
        "incremental WorkspaceDelta reflected without Refresh",
        || {
            visual_cx.read_entity(&inbox_entity, |inbox, _| {
                inbox.selected_projects.is_empty()
                    && inbox.reviews.len() == 3
                    && inbox.reviews.iter().any(|r| r.review.id == "rev_ws_3")
            })
        },
    );
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .list_reviews_requests
            .len(),
        initial_list_calls
    );

    // Status tab switch to Open uses WorkspaceStore projection directly.
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(InboxStatusFilter::Open, cx);
    });
    visual_cx.read_entity(&inbox_entity, |inbox, _| {
        assert_eq!(inbox.reviews.len(), 2);
        assert!(
            inbox
                .reviews
                .iter()
                .all(|r| r.review.status == pb::ReviewStatus::Open)
        );
    });
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .list_reviews_requests
            .len(),
        initial_list_calls
    );

    // Switching to All queries server; subsequent WorkspaceDelta auto-reloads All/Archived.
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(InboxStatusFilter::All, cx);
    });
    pump_until(visual_cx, "all tab reloaded from ListReviews", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| !inbox.loading)
    });
    let after_all_calls = h
        .server
        .state
        .lock()
        .expect("lock")
        .list_reviews_requests
        .len();
    assert!(after_all_calls > initial_list_calls);

    visual_cx.update_entity(&ws_entity, |store, cx| {
        store.state.apply_delta(pb::WorkspaceDelta {
            seq: 12,
            change: Some(pb::workspace_delta::Change::ReviewUpserted(
                pb::ReviewSummary {
                    review: Some(pb::Review {
                        id: "rev_ws_4".to_string(),
                        project: "delta-proj".to_string(),
                        title: "Live delta four".to_string(),
                        status: pb::ReviewStatus::Open as i32,
                        current_revision: 1,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        });
        cx.notify();
    });
    pump_until(
        visual_cx,
        "All view auto-reloaded after WorkspaceDelta",
        || {
            h.server
                .state
                .lock()
                .expect("lock")
                .list_reviews_requests
                .len()
                > after_all_calls
                && visual_cx.read_entity(&inbox_entity, |inbox, _| !inbox.loading)
        },
    );

    // Delta arriving while All ListReviews is in flight triggers a follow-up reload.
    let (list_tx, list_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_list_reviews = Some(list_rx);
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.reload(cx);
    });
    pump_until(visual_cx, "All ListReviews held in flight", || {
        h.server.state.lock().expect("lock").in_flight_list_reviews == 1
    });
    let calls_while_held = h
        .server
        .state
        .lock()
        .expect("lock")
        .list_reviews_requests
        .len();
    visual_cx.update_entity(&ws_entity, |store, cx| {
        store.state.apply_delta(pb::WorkspaceDelta {
            seq: 13,
            change: Some(pb::workspace_delta::Change::ReviewUpserted(
                pb::ReviewSummary {
                    review: Some(pb::Review {
                        id: "rev_ws_5".to_string(),
                        project: "delta-proj".to_string(),
                        title: "Mid-flight delta".to_string(),
                        status: pb::ReviewStatus::Open as i32,
                        current_revision: 1,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        });
        cx.notify();
    });
    let _ = list_tx.send(());
    pump_until(
        visual_cx,
        "follow-up ListReviews ran after mid-flight WorkspaceDelta",
        || {
            h.server
                .state
                .lock()
                .expect("lock")
                .list_reviews_requests
                .len()
                > calls_while_held
                && visual_cx.read_entity(&inbox_entity, |inbox, _| !inbox.loading)
        },
    );

    // Capped snapshot (>= 50 reviews) uses ListReviews even after archiving below 50.
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(InboxStatusFilter::Active, cx);
    });
    let capped_reviews: Vec<pb::ReviewSummary> = (0..50)
        .map(|i| pb::ReviewSummary {
            review: Some(pb::Review {
                id: format!("rev_cap_{i}"),
                project: "krakozhia".to_string(),
                title: format!("Capped {i}"),
                status: pb::ReviewStatus::Open as i32,
                current_revision: 1,
                ..Default::default()
            }),
            ..Default::default()
        })
        .collect();
    let before_cap_calls = h
        .server
        .state
        .lock()
        .expect("lock")
        .list_reviews_requests
        .len();
    visual_cx.update_entity(&ws_entity, |store, cx| {
        store.state.apply_snapshot(pb::WorkspaceSnapshot {
            seq: 20,
            reviews: capped_reviews,
            ..Default::default()
        });
        assert!(store.state.reviews_snapshot_capped);
        cx.notify();
    });
    pump_until(
        visual_cx,
        "capped WorkspaceSnapshot fell back to ListReviews on Active",
        || {
            h.server
                .state
                .lock()
                .expect("lock")
                .list_reviews_requests
                .len()
                > before_cap_calls
                && visual_cx.read_entity(&inbox_entity, |inbox, _| !inbox.loading)
        },
    );
    let after_cap_calls = h
        .server
        .state
        .lock()
        .expect("lock")
        .list_reviews_requests
        .len();
    visual_cx.update_entity(&ws_entity, |store, cx| {
        store.state.apply_delta(pb::WorkspaceDelta {
            seq: 21,
            change: Some(pb::workspace_delta::Change::ReviewUpserted(
                pb::ReviewSummary {
                    review: Some(pb::Review {
                        id: "rev_cap_0".to_string(),
                        project: "krakozhia".to_string(),
                        title: "Capped 0".to_string(),
                        status: pb::ReviewStatus::Archived as i32,
                        current_revision: 1,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        });
        assert_eq!(store.state.reviews.len(), 49);
        assert!(store.state.reviews_snapshot_capped);
        cx.notify();
    });
    pump_until(
        visual_cx,
        "archiving below 50 still triggers ListReviews while snapshot capped",
        || {
            h.server
                .state
                .lock()
                .expect("lock")
                .list_reviews_requests
                .len()
                > after_cap_calls
                && visual_cx.read_entity(&inbox_entity, |inbox, _| !inbox.loading)
        },
    );
}

#[gpui::test]
async fn overview_tab_cards_keep_full_height_and_scroll_with_toc(cx: &mut TestAppContext) {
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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "review detail loaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| view.detail.is_some())
    });

    // Replace design doc with 15 verbose sections so content overflows a standard window height.
    let mut big_md = String::new();
    for i in 1..=15 {
        big_md.push_str(&format!(
            "## Section {i}\n\nParagraph one explaining architectural decision {i} in detail.\n\n- Detail item A for section {i}\n- Detail item B for section {i}\n- Detail item C for section {i}\n\n"
        ));
    }
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            if let Some(detail) = view.detail.as_mut()
                && let Some(doc) = detail.design_doc.as_mut()
            {
                doc.content_md = big_md;
            }
            view.set_tab(ReviewTab::Overview, window, cx);
        });
    });
    draw_frames(visual_cx, 3);

    let max_scroll_y = visual_cx.read_entity(&detail_entity, |view, _| {
        view.overview_scroll_handle.max_offset().y
    });
    assert!(
        max_scroll_y > gpui::px(200.),
        "overview scroll container should overflow vertically instead of shrinking cards, got max_offset.y={max_scroll_y:?}"
    );

    let toc_bounds = visual_cx
        .debug_bounds("overview-toc-10")
        .expect("overview TOC entry 10 bounds must exist");
    visual_cx.simulate_click(toc_bounds.center(), gpui::Modifiers::default());
    draw_frames(visual_cx, 2);
    let scrolled_y = visual_cx.read_entity(&detail_entity, |view, _| {
        view.overview_scroll_handle.offset().y
    });
    assert!(
        scrolled_y < gpui::px(0.),
        "scrolling overview to a later TOC section must move scroll offset upward, got {scrolled_y:?}"
    );
}

#[gpui::test]
async fn review_overview_code_jump_back_restores_tab_and_scroll_offset(cx: &mut TestAppContext) {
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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "review detail loaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| view.detail.is_some())
    });

    let mut big_md = String::new();
    for i in 1..=15 {
        big_md.push_str(&format!(
            "## Section {i}\n\nParagraph one explaining architectural decision {i} in detail.\n\n- Detail item A for section {i}\n- Detail item B for section {i}\n\n"
        ));
    }
    let first_file = visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            let path = view
                .detail
                .as_ref()
                .expect("detail loaded")
                .files_meta
                .first()
                .expect("at least one file")
                .path
                .clone();
            if let Some(detail) = view.detail.as_mut()
                && let Some(doc) = detail.design_doc.as_mut()
            {
                doc.content_md = big_md;
            }
            view.set_tab(ReviewTab::Overview, window, cx);
            path
        })
    });
    draw_frames(visual_cx, 3);

    visual_cx.update(|_, cx| {
        detail_entity.update(cx, |view, cx| {
            view.overview_scroll_handle
                .set_offset(gpui::point(gpui::px(0.), gpui::px(-140.)));
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    let saved_y = visual_cx.read_entity(&detail_entity, |view, _| {
        view.overview_scroll_handle.offset().y
    });
    assert!(
        saved_y < gpui::px(0.),
        "overview should start scrolled: {saved_y:?}"
    );

    let jumped = visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.jump_to_file_header(&first_file, window, cx)
        })
    });
    assert!(jumped, "jump_to_file_header must succeed for {first_file}");
    draw_frames(visual_cx, 2);

    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Changes);
        assert_eq!(view.back_return_label(), Some("Overview"));
        assert!(view.can_go_back());
    });

    let went_back = visual_cx
        .update(|window, cx| detail_entity.update(cx, |view, cx| view.go_back(window, cx)));
    assert!(went_back);
    draw_frames(visual_cx, 3);

    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Overview);
        assert_eq!(
            view.overview_scroll_handle.offset().y,
            saved_y,
            "returning to Overview must restore scroll offset"
        );
        assert!(view.can_go_forward());
    });

    let went_forward = visual_cx
        .update(|window, cx| detail_entity.update(cx, |view, cx| view.go_forward(window, cx)));
    assert!(went_forward);
    draw_frames(visual_cx, 2);

    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Changes);
        assert_eq!(
            view.selected_file_path.as_deref(),
            Some(first_file.as_str())
        );
    });
}

#[gpui::test]
async fn shell_navigate_back_unwinds_intra_review_history_before_route(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx);
        });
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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "review detail loaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| view.detail.is_some())
    });

    let first_file = visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            let path = view
                .detail
                .as_ref()
                .expect("detail loaded")
                .files_meta
                .first()
                .expect("at least one file")
                .path
                .clone();
            view.set_tab(ReviewTab::Overview, window, cx);
            assert!(view.jump_to_file_header(&path, window, cx));
            path
        })
    });
    assert!(!first_file.is_empty());
    draw_frames(visual_cx, 2);

    // Back #1 returns from Changes to Overview within ReviewDetail.
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate_back(window, cx));
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&h.shell, |shell, cx| {
        assert_eq!(
            shell.route(),
            &AppRoute::ReviewDetail {
                id: "rev_1".to_string(),
            }
        );
        assert_eq!(detail_entity.read(cx).active_tab, ReviewTab::Overview);
    });

    // Back #2 returns from Overview to Changes within ReviewDetail.
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate_back(window, cx));
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&h.shell, |shell, cx| {
        assert_eq!(
            shell.route(),
            &AppRoute::ReviewDetail {
                id: "rev_1".to_string(),
            }
        );
        assert_eq!(detail_entity.read(cx).active_tab, ReviewTab::Changes);
    });

    // Back #3 exits ReviewDetail back to Reviews inbox.
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate_back(window, cx));
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&h.shell, |shell, _| {
        assert_eq!(shell.route(), &AppRoute::Reviews);
    });

    // Forward re-enters ReviewDetail.
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate_forward(window, cx));
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&h.shell, |shell, _| {
        assert_eq!(
            shell.route(),
            &AppRoute::ReviewDetail {
                id: "rev_1".to_string(),
            }
        );
    });
}

#[gpui::test]
async fn inbox_and_list_columns_fit_worst_case_labels_without_overlap(cx: &mut TestAppContext) {
    use gpui::{Font, FontFeatures, FontStyle, FontWeight, TextRun, px};
    use gpui_component::ActiveTheme as _;

    use crate::api::{ReviewInfo, ReviewSummary, relative_time_label};
    use crate::assets::ICON_MICRO;
    use crate::theme::MONO_FONT;
    use crate::ui::dashboard::{
        DASH_COL_COUNTER_PILL_W, DASH_COL_DIFF_ADD_W, DASH_COL_DIFF_DEL_W, DASH_COL_STEPS_W,
    };
    use crate::ui::kit::Metrics;
    use crate::ui::knowledge::jobs_view::{
        COL_TIME_W as JOBS_COL_TIME_W, COL_TRIES_W as JOBS_COL_TRIES_W,
        COL_TYPE_W as JOBS_COL_TYPE_W,
    };
    use crate::ui::knowledge::project_detail::{
        PROJ_COL_GH_KIND_W, PROJ_COL_GH_STATE_W, PROJ_COL_JOB_STATUS_W, PROJ_COL_REV_W,
        PROJ_COL_REVIEW_STATUS_WIDE_W, PROJ_COL_STEPS_W, PROJ_COL_TIME_W,
        PROJ_COL_TUTORIAL_STATUS_W, PROJ_COL_TYPE_W,
    };
    use crate::ui::review::badges::now_unix_secs;
    use crate::ui::review::inbox::{
        COL_ACTION_BTN_W, COL_APPROVE_BTN_W, COL_AUDIT_COMPACT_W, COL_AUDIT_WIDE_W,
        COL_CONFIRMED_W, COL_DIFF_ADD_W, COL_DIFF_DEL_W, COL_DIFF_FILES_W, COL_OPEN_COMMENTS_W,
        COL_REVIEWER_PROGRESS_W, COL_STATUS_COMPACT_W, COL_STATUS_WIDE_W, COL_TIME_W,
    };
    use crate::ui::tutorial::inbox::{
        COL_OPEN_COMMENTS_W as TUT_COL_OPEN_COMMENTS_W, COL_STATUS_W as TUT_COL_STATUS_W,
        COL_STEPS_LABEL_W as TUT_COL_STEPS_LABEL_W, COL_TIME_W as TUT_COL_TIME_W,
    };

    let (h, visual_cx) = open_connected_shell(cx);

    struct ColumnWidthCase {
        name: &'static str,
        text: &'static str,
        mono: bool,
        font_size: f32,
        weight: FontWeight,
        chrome_px: f32,
        col_width: f32,
    }

    let badge_chrome = 16.0;
    let icon_badge_chrome = 16.0 + 4.0 + ICON_MICRO;
    let counter_pill_chrome = 14.0 + 4.0 + ICON_MICRO;

    let cases = [
        ColumnWidthCase {
            name: "review status compact",
            text: "archived",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: COL_STATUS_COMPACT_W,
        },
        ColumnWidthCase {
            name: "review status wide",
            text: "changes_requested",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: COL_STATUS_WIDE_W,
        },
        ColumnWidthCase {
            name: "review open comments",
            text: "999 open",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: COL_OPEN_COMMENTS_W,
        },
        ColumnWidthCase {
            name: "review audit compact",
            text: "completed",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: COL_AUDIT_COMPACT_W,
        },
        ColumnWidthCase {
            name: "review audit wide",
            text: "rebuttal_running",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: COL_AUDIT_WIDE_W,
        },
        ColumnWidthCase {
            name: "review reviewer progress",
            text: "10/10",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: COL_REVIEWER_PROGRESS_W,
        },
        ColumnWidthCase {
            name: "review confirmed",
            text: "99 confirmed",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: COL_CONFIRMED_W,
        },
        ColumnWidthCase {
            name: "review diff add",
            text: "+123456",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: COL_DIFF_ADD_W,
        },
        ColumnWidthCase {
            name: "review diff del",
            text: "-123456",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: COL_DIFF_DEL_W,
        },
        ColumnWidthCase {
            name: "review diff files 172f",
            text: "(172f)",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: COL_DIFF_FILES_W,
        },
        ColumnWidthCase {
            name: "review diff files 1234f",
            text: "(1234f)",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: COL_DIFF_FILES_W,
        },
        ColumnWidthCase {
            name: "review time 10h ago",
            text: "10h ago",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: COL_TIME_W,
        },
        ColumnWidthCase {
            name: "review time just now",
            text: "just now",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: COL_TIME_W,
        },
        ColumnWidthCase {
            name: "review time date",
            text: "2026-12-19",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: COL_TIME_W,
        },
        ColumnWidthCase {
            name: "review approve button",
            text: "Approve",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: 23.0 + ICON_MICRO,
            col_width: COL_APPROVE_BTN_W,
        },
        ColumnWidthCase {
            name: "review archive button",
            text: "Archive",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: 23.0 + ICON_MICRO,
            col_width: COL_ACTION_BTN_W,
        },
        ColumnWidthCase {
            name: "review reopen button",
            text: "Reopen",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: 23.0 + ICON_MICRO,
            col_width: COL_ACTION_BTN_W,
        },
        ColumnWidthCase {
            name: "tutorial status",
            text: "generating",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: TUT_COL_STATUS_W,
        },
        ColumnWidthCase {
            name: "tutorial steps label",
            text: "12/12 steps",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: TUT_COL_STEPS_LABEL_W,
        },
        ColumnWidthCase {
            name: "tutorial open comments",
            text: "99 open",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: icon_badge_chrome,
            col_width: TUT_COL_OPEN_COMMENTS_W,
        },
        ColumnWidthCase {
            name: "tutorial time date",
            text: "2026-12-19",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: TUT_COL_TIME_W,
        },
        ColumnWidthCase {
            name: "dashboard diff add",
            text: "+123456",
            mono: true,
            font_size: Metrics::TYPE_META,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: DASH_COL_DIFF_ADD_W,
        },
        ColumnWidthCase {
            name: "dashboard diff del",
            text: "-123456",
            mono: true,
            font_size: Metrics::TYPE_META,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: DASH_COL_DIFF_DEL_W,
        },
        ColumnWidthCase {
            name: "dashboard counter pill",
            text: "999",
            mono: false,
            font_size: Metrics::TYPE_META,
            weight: FontWeight::MEDIUM,
            chrome_px: counter_pill_chrome,
            col_width: DASH_COL_COUNTER_PILL_W,
        },
        ColumnWidthCase {
            name: "dashboard tutorial steps",
            text: "12/12 steps",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: DASH_COL_STEPS_W,
        },
        ColumnWidthCase {
            name: "project detail time date",
            text: "2026-12-19",
            mono: true,
            font_size: Metrics::TYPE_META,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: PROJ_COL_TIME_W,
        },
        ColumnWidthCase {
            name: "project detail type",
            text: "reference",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: PROJ_COL_TYPE_W,
        },
        ColumnWidthCase {
            name: "project detail rev",
            text: "r100",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: PROJ_COL_REV_W,
        },
        ColumnWidthCase {
            name: "project detail github kind",
            text: "discussion",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: PROJ_COL_GH_KIND_W,
        },
        ColumnWidthCase {
            name: "project detail github state",
            text: "closed",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: PROJ_COL_GH_STATE_W,
        },
        ColumnWidthCase {
            name: "project detail review status wide",
            text: "changes_requested",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: PROJ_COL_REVIEW_STATUS_WIDE_W,
        },
        ColumnWidthCase {
            name: "project detail tutorial status",
            text: "generating",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: PROJ_COL_TUTORIAL_STATUS_W,
        },
        ColumnWidthCase {
            name: "project detail steps",
            text: "12/12 steps",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: PROJ_COL_STEPS_W,
        },
        ColumnWidthCase {
            name: "project detail job status",
            text: "running",
            mono: false,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: PROJ_COL_JOB_STATUS_W,
        },
        ColumnWidthCase {
            name: "jobs type embed_github_item",
            text: "embed_github_item",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: JOBS_COL_TYPE_W,
        },
        ColumnWidthCase {
            name: "jobs type extract_learnings",
            text: "extract_learnings",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::MEDIUM,
            chrome_px: badge_chrome,
            col_width: JOBS_COL_TYPE_W,
        },
        ColumnWidthCase {
            name: "jobs tries",
            text: "100 try",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: JOBS_COL_TRIES_W,
        },
        ColumnWidthCase {
            name: "jobs time date",
            text: "2026-12-19",
            mono: true,
            font_size: Metrics::TYPE_DESC,
            weight: FontWeight::NORMAL,
            chrome_px: 0.0,
            col_width: JOBS_COL_TIME_W,
        },
    ];

    let mut failures = Vec::new();
    visual_cx.update(|window, cx| {
        let sans_font = cx.theme().font_family.clone();
        for case in &cases {
            let run = TextRun {
                len: case.text.len(),
                font: Font {
                    family: if case.mono {
                        SharedString::from(MONO_FONT)
                    } else {
                        sans_font.clone()
                    },
                    features: FontFeatures::default(),
                    fallbacks: None,
                    weight: case.weight,
                    style: FontStyle::Normal,
                },
                color: gpui::white(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                SharedString::from(case.text),
                px(case.font_size),
                &[run],
                None,
            );
            let needed = f32::from(shaped.width) + case.chrome_px + 2.0;
            if needed > case.col_width {
                failures.push(format!(
                    "{}: '{}' needs {:.2}px (text {:.2}px + chrome {:.2}px + 2.0px) > col_width {:.2}px",
                    case.name,
                    case.text,
                    needed,
                    f32::from(shaped.width),
                    case.chrome_px,
                    case.col_width
                ));
            }
        }
    });
    assert!(
        failures.is_empty(),
        "undersized columns:\n{}",
        failures.join("\n")
    );

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx);
        });
    });
    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.reviews_inbox.clone());
    pump_until(visual_cx, "reviews inbox loaded", || {
        visual_cx.read_entity(&inbox_entity, |view, _| !view.loading)
    });

    let now = now_unix_secs();
    let row_51_ts = now - 10 * 3600;
    let row_172_ts = now - 14 * 86_400;
    let row_51_label = relative_time_label(Some(row_51_ts), now);
    let row_172_label = relative_time_label(Some(row_172_ts), now);

    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |view, cx| {
            view.reviews = vec![
                ReviewSummary {
                    review: ReviewInfo {
                        id: "rev_51f".to_string(),
                        project: "krakozhia".to_string(),
                        title: "Monotonic delta sequence".to_string(),
                        branch: "fix/delta-seq".to_string(),
                        base_ref: "main".to_string(),
                        status: pb::ReviewStatus::Open,
                        current_revision: 3,
                        updated_at: Some(row_51_ts),
                        ..Default::default()
                    },
                    added_lines: 5761,
                    deleted_lines: 391,
                    file_count: 51,
                    ..Default::default()
                },
                ReviewSummary {
                    review: ReviewInfo {
                        id: "rev_172f".to_string(),
                        project: "krakozhia".to_string(),
                        title: "Large refactor".to_string(),
                        branch: "refactor/core".to_string(),
                        base_ref: "main".to_string(),
                        status: pb::ReviewStatus::Open,
                        current_revision: 1,
                        updated_at: Some(row_172_ts),
                        ..Default::default()
                    },
                    added_lines: 42608,
                    deleted_lines: 908,
                    file_count: 172,
                    ..Default::default()
                },
            ];
            view.loading = false;
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);

    for (id, files_sel, time_sel, time_label) in [
        (
            "rev_51f",
            "review-inbox-files-rev_51f",
            "review-inbox-time-rev_51f",
            row_51_label,
        ),
        (
            "rev_172f",
            "review-inbox-files-rev_172f",
            "review-inbox-time-rev_172f",
            row_172_label,
        ),
    ] {
        let files_bounds = visual_cx
            .debug_bounds(files_sel)
            .unwrap_or_else(|| panic!("missing bounds for {files_sel}"));
        let time_bounds = visual_cx
            .debug_bounds(time_sel)
            .unwrap_or_else(|| panic!("missing bounds for {time_sel}"));
        let shaped_time_w = visual_cx.update(|window, _| {
            let run = TextRun {
                len: time_label.len(),
                font: Font {
                    family: SharedString::from(MONO_FONT),
                    features: FontFeatures::default(),
                    fallbacks: None,
                    weight: FontWeight::NORMAL,
                    style: FontStyle::Normal,
                },
                color: gpui::white(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            f32::from(
                window
                    .text_system()
                    .shape_line(
                        SharedString::from(time_label.clone()),
                        px(Metrics::TYPE_DESC),
                        &[run],
                        None,
                    )
                    .width,
            )
        });
        assert!(
            f32::from(files_bounds.right()) + 7.5 <= f32::from(time_bounds.left()),
            "{id}: files right {:.2} overlaps time left {:.2}",
            f32::from(files_bounds.right()),
            f32::from(time_bounds.left())
        );
        assert!(
            f32::from(time_bounds.size.width) >= shaped_time_w,
            "{id}: time bounds width {:.2} < shaped '{}' width {:.2}",
            f32::from(time_bounds.size.width),
            time_label,
            shaped_time_w
        );
    }
}

#[gpui::test]
async fn reviews_inbox_keeps_actions_visible_at_900_and_1280(cx: &mut TestAppContext) {
    use gpui::{px, size};

    use crate::api::{ReviewAuditSummary, ReviewInfo, ReviewSummary};
    use crate::ui::review::badges::now_unix_secs;

    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx);
        });
    });
    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.reviews_inbox.clone());
    pump_until(visual_cx, "reviews inbox loaded", || {
        visual_cx.read_entity(&inbox_entity, |view, _| !view.loading)
    });

    let now = now_unix_secs();
    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |view, cx| {
            view.reviews = vec![
                ReviewSummary {
                    review: ReviewInfo {
                        id: "rev_wide".to_string(),
                        project: "krakozhia".to_string(),
                        title: "Wide review row with every optional badge visible".to_string(),
                        branch: "fix/long-feature-branch-name".to_string(),
                        base_ref: "main".to_string(),
                        status: pb::ReviewStatus::ChangesRequested,
                        current_revision: 4,
                        updated_at: Some(now - 10 * 3600),
                        ..Default::default()
                    },
                    open_comment_count: 12,
                    added_lines: 42608,
                    deleted_lines: 13456,
                    file_count: 172,
                    audit_summary: Some(ReviewAuditSummary {
                        status: pb::AuditStatus::AwaitingTriage,
                        done_reviewers: 2,
                        total_reviewers: 2,
                        confirmed_count: 14,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                ReviewSummary {
                    review: ReviewInfo {
                        id: "rev_approvable".to_string(),
                        project: "krakozhia".to_string(),
                        title: "Approvable review row with Approve button".to_string(),
                        branch: "fix/approvable".to_string(),
                        base_ref: "main".to_string(),
                        status: pb::ReviewStatus::Open,
                        current_revision: 2,
                        updated_at: Some(now - 3600),
                        ..Default::default()
                    },
                    open_comment_count: 0,
                    added_lines: 120,
                    deleted_lines: 45,
                    file_count: 6,
                    audit_summary: Some(ReviewAuditSummary {
                        status: pb::AuditStatus::Completed,
                        done_reviewers: 2,
                        total_reviewers: 2,
                        confirmed_count: 3,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ];
            view.loading = false;
            cx.notify();
        });
    });

    for width in [1600.0_f32, 1280.0_f32, 900.0_f32] {
        visual_cx.simulate_resize(size(px(width), px(720.)));
        draw_frames(visual_cx, 2);
        let wide_archive = visual_cx
            .debug_bounds("inbox-archive-rev_wide")
            .expect("wide archive button bounds must exist");
        let approve_bounds = visual_cx
            .debug_bounds("inbox-approve-rev_approvable")
            .expect("approve button bounds must exist");
        let approvable_archive = visual_cx
            .debug_bounds("inbox-archive-rev_approvable")
            .expect("approvable archive button bounds must exist");
        let max_right = width - 50.0;
        assert!(
            f32::from(wide_archive.right()) <= max_right,
            "width {width}: wide archive button right {:.2} exceeds {max_right:.2}",
            f32::from(wide_archive.right())
        );
        assert!(
            f32::from(approve_bounds.right()) <= max_right,
            "width {width}: approve button right {:.2} exceeds {max_right:.2}",
            f32::from(approve_bounds.right())
        );
        assert!(
            f32::from(approvable_archive.right()) <= max_right,
            "width {width}: approvable archive button right {:.2} exceeds {max_right:.2}",
            f32::from(approvable_archive.right())
        );
        if width == 1600.0 {
            assert!(
                (f32::from(wide_archive.left()) - f32::from(approvable_archive.left())).abs()
                    <= 1.0,
                "single-line mode at 1600px must align Archive column across rows ({:?} vs {:?})",
                wide_archive.left(),
                approvable_archive.left()
            );
        }
    }
}

#[gpui::test]
async fn cross_revision_history_back_resets_stale_state_and_preserves_focused_mode(
    cx: &mut TestAppContext,
) {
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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "rev_1 r2 loaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });

    let target_focused = visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            let flipped = !view.focused_mode;
            view.set_focused_mode(flipped, window, cx);
            view.file_filter_input
                .update(cx, |input, cx| input.set_value("src", window, cx));
            view.select_revision(1, window, cx);
            flipped
        })
    });
    pump_until(visual_cx, "switched to r1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && !view.loading
        })
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_focused_mode(!target_focused, window, cx);
            view.expanded_code_refs.insert("stale-ref".to_string());
            view.file_filter_input
                .update(cx, |input, cx| input.set_value("r1-only", window, cx));
            let went_back = view.go_back(window, cx);
            assert!(went_back, "history back must start loading r2");
            assert_eq!(
                view.file_filter_input.read(cx).value(),
                "r1-only",
                "file filter must wait until r2 finishes loading"
            );
        });
    });
    pump_until(visual_cx, "history back restored r2", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });

    visual_cx.read_entity(&detail_entity, |view, cx| {
        assert_eq!(view.focused_mode, target_focused);
        assert_eq!(view.file_filter_input.read(cx).value(), "src");
        assert!(view.expanded_code_refs.is_empty());
    });
}

#[gpui::test]
async fn same_revision_history_step_keeps_metadata_reload_and_cancels_cross_revision_load(
    cx: &mut TestAppContext,
) {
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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "rev_1 r2 loaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Overview, window, cx);
            view.reload(window, cx);
            assert!(view.loading, "same-revision metadata reload must be active");
            assert!(view.go_back(window, cx));
            assert!(
                view.loading
                    && view
                        .pending_load_target
                        .as_ref()
                        .is_some_and(|t| !t.is_switching()),
                "same-revision history step must keep in-flight same-revision metadata reload"
            );
        });
    });
    pump_until(visual_cx, "same-revision reload finished", || {
        visual_cx.read_entity(&detail_entity, |view, _| !view.loading)
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.go_forward(window, cx));
            view.select_revision(1, window, cx);
            assert!(
                view.pending_load_target
                    .as_ref()
                    .is_some_and(|t| t.is_switching() && t.revision == 1),
                "cross-revision load must be active"
            );
            assert!(view.go_back(window, cx));
            assert!(
                !view.loading && view.pending_load_target.is_none(),
                "same-revision history step must cancel in-flight cross-revision load"
            );
        });
    });
}

#[gpui::test]
async fn history_restore_guards_draft_retry_preserves_reload_and_rolls_back_on_dismiss_or_cancel(
    cx: &mut TestAppContext,
) {
    use crate::ui::review::detail::LoadKind;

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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "rev_1 r2 loaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });

    // Switch to r1 so r2 is on nav_back.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "switched to r1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && !view.loading
        })
    });

    // #727: Failed cross-revision history back rolls back nav_back/nav_forward on Dismiss.
    h.server.state.lock().expect("lock").fail_next_get_review = true;
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.go_back(window, cx));
        });
    });
    pump_until(visual_cx, "history back failed", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.error.is_some()
        })
    });

    // #725/#763: Retrying failed history restore with an unsent inline draft opens confirmation and preserves failed_load_target.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.open_inline_composer(
                &DiffLineRange::new("src/lib.rs", DiffSide::Modified, 3, 3),
                window,
                cx,
            );
            view.inline_composer
                .as_ref()
                .expect("inline composer")
                .input
                .update(cx, |ta, cx| ta.set_value("unsent draft", window, cx));
            view.retry_load(window, cx);
            assert!(
                window.has_active_dialog(cx),
                "retry with unsent inline draft must ask for confirmation"
            );
            assert!(
                view.failed_load_target.is_some(),
                "failed_load_target must stay set while confirmation is open"
            );
            assert_eq!(
                view.nav_back.len(),
                0,
                "retry must not push duplicate history checkpoints"
            );
        });
    });
    visual_cx.update(|window, cx| {
        window.close_dialog(cx);
        detail_entity.update(cx, |view, cx| {
            view.cancel_inline_composer(cx);
            view.dismiss_load_error(cx);
            assert!(
                view.error.is_none() && view.failed_load_target.is_none(),
                "dismiss must clear error and failed target"
            );
            assert!(
                view.can_go_back() && !view.can_go_forward(),
                "dismiss must roll back history stacks"
            );
        });
    });

    // #726: reload() while a cross-revision RestoreCheckpoint is in flight preserves the checkpoint.
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    h.server.state.lock().expect("lock").hold_get_review = Some(release_rx);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.go_back(window, cx));
            view.reload(window, cx);
            assert!(
                matches!(
                    view.pending_load_target.as_ref().map(|t| &t.kind),
                    Some(LoadKind::RestoreCheckpoint(_))
                ),
                "reload during history restore must keep RestoreCheckpoint"
            );
        });
    });
    let _ = release_tx.send(());
    pump_until(visual_cx, "history back completed after reload", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Changes);
        assert!(view.nav_back.is_empty());
        assert_eq!(
            view.nav_forward
                .iter()
                .map(|c| c.viewed_revision)
                .collect::<Vec<_>>(),
            vec![1]
        );
    });

    // #765: Manual tab switch cancels a truly held cross-revision restore and ignores late response.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "switched back to r1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && !view.loading
        })
    });
    let (release_tx2, release_rx2) = tokio::sync::oneshot::channel();
    h.server.state.lock().expect("lock").hold_get_review = Some(release_rx2);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.go_back(window, cx));
            assert!(view.loading && view.is_switching_view());
            view.set_tab(ReviewTab::Overview, window, cx);
            assert!(
                !view.loading && view.pending_load_target.is_none(),
                "manual tab switch must cancel in-flight cross-revision restore"
            );
            let back_revs: Vec<i32> = view.nav_back.iter().map(|c| c.viewed_revision).collect();
            assert_eq!(
                back_revs,
                vec![2, 1],
                "manual tab switch must roll back history to [r2] before pushing r1"
            );
            assert!(
                view.nav_forward.is_empty(),
                "manual tab switch must clear nav_forward after rollback"
            );
        });
    });
    let _ = release_tx2.send(());
    draw_frames(visual_cx, 3);
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(
            view.viewed_revision, 1,
            "cancelled restore response must not overwrite viewed_revision"
        );
        assert_eq!(
            view.active_tab,
            ReviewTab::Overview,
            "cancelled restore response must not overwrite active_tab"
        );
    });

    // #725/#763: Confirming "Discard and retry" on a failed SwitchView actually retries the load.
    h.server.state.lock().expect("lock").fail_next_get_review = true;
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(2, window, cx);
        });
    });
    pump_until(visual_cx, "switch view to r2 failed", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.error.is_some()
        })
    });
    // #789/#808: Back on failed SwitchView rolls back history stacks cleanly.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.go_back(window, cx));
            assert!(view.error.is_none() && view.failed_load_target.is_none());
            assert_eq!(
                view.nav_back
                    .iter()
                    .map(|c| c.viewed_revision)
                    .collect::<Vec<_>>(),
                vec![2, 1]
            );
        });
    });
    // Fail again, open inline draft, click retry -> confirm "Discard and retry" -> load succeeds.
    h.server.state.lock().expect("lock").fail_next_get_review = true;
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(2, window, cx);
        });
    });
    pump_until(visual_cx, "second switch view to r2 failed", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.error.is_some()
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.open_inline_composer(
                &DiffLineRange::new("src/lib.rs", DiffSide::Modified, 3, 3),
                window,
                cx,
            );
            view.inline_composer
                .as_ref()
                .expect("inline composer")
                .input
                .update(cx, |ta, cx| ta.set_value("unsent retry draft", window, cx));
            view.retry_load(window, cx);
            assert!(window.has_active_dialog(cx));
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(gpui_component::dialog::Confirm { secondary: false }),
            cx,
        );
    });
    pump_until(visual_cx, "confirmed retry loaded r2", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading && view.error.is_none()
        })
    });

    // #800: Re-selecting displayed revision cancels in-flight switch without reload or duplicate checkpoint.
    let (hold_r1_tx, hold_r1_rx) = tokio::sync::oneshot::channel();
    h.server.state.lock().expect("lock").hold_get_review = Some(hold_r1_rx);
    let back_before_switch = visual_cx.read_entity(&detail_entity, |view, _| view.nav_back.len());
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(1, window, cx);
            assert!(view.loading && view.pending_load_target.is_some());
            view.select_revision(2, window, cx);
            assert!(
                !view.loading && view.pending_load_target.is_none(),
                "re-selecting displayed revision must cancel in-flight switch"
            );
            assert_eq!(
                view.nav_back.len(),
                back_before_switch,
                "re-selecting displayed revision must not push duplicate checkpoint"
            );
        });
    });
    let _ = hold_r1_tx.send(());
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.viewed_revision, 2);
    });
}

#[gpui::test]
async fn rapid_history_steps_preserve_intermediate_checkpoint_and_narrow_viewport_clamps_panes(
    cx: &mut TestAppContext,
) {
    use gpui::{px, size};

    use crate::ui::kit::Metrics;
    use crate::ui::review::detail::{FILES_PANE_MAX_W, OVERVIEW_RAIL_MAX_W, REVIEW_MIN_CENTER_W};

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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "rev_1 r2 loaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });

    // #766: Narrow viewport clamps stored max pane widths and expands when sidebar collapses.
    visual_cx.simulate_resize(size(px(860.), px(720.)));
    draw_frames(visual_cx, 2);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.files_pane_width = FILES_PANE_MAX_W;
            view.overview_rail_width = OVERVIEW_RAIL_MAX_W;
            view.set_sidebar_collapsed(false, cx);
            let files_w = view.effective_files_pane_width(window);
            let rail_w = view.effective_overview_rail_width(window);
            assert!(
                files_w <= 860.0 - Metrics::SIDEBAR_W - Metrics::PANEL_INSET - 2.0 - REVIEW_MIN_CENTER_W,
                "expanded sidebar must clamp files pane width, got {files_w}"
            );
            assert!(
                rail_w <= 860.0 - Metrics::SIDEBAR_W - Metrics::PANEL_INSET - 2.0 - Metrics::PAGE_EDGE * 2.0 - 16.0 - REVIEW_MIN_CENTER_W,
                "expanded sidebar must clamp overview rail width, got {rail_w}"
            );
            view.set_sidebar_collapsed(true, cx);
            let collapsed_files_w = view.effective_files_pane_width(window);
            assert!(
                collapsed_files_w > files_w,
                "collapsing sidebar must widen effective files pane ({collapsed_files_w} vs {files_w})"
            );
        });
    });

    // #762: Rapid Back+Back preserves the intermediate checkpoint on nav_forward.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Overview, window, cx);
            view.select_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "switched to r1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && !view.loading
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            // Back #1 jumps to r2 (Overview); before it completes, Back #2 pops r2 (Changes).
            assert!(view.go_back(window, cx));
            assert!(view.go_back(window, cx));
            let forward_steps: Vec<(i32, ReviewTab)> = view
                .nav_forward
                .iter()
                .map(|c| (c.viewed_revision, c.active_tab))
                .collect();
            assert_eq!(
                forward_steps,
                vec![(1, ReviewTab::Overview), (2, ReviewTab::Overview)],
                "rapid Back+Back must preserve intermediate r2 Overview checkpoint on nav_forward"
            );
        });
    });
}

#[gpui::test]
async fn rev5_review_anchor_restore_dialog_focus_drag_release_and_inbox_title(
    cx: &mut TestAppContext,
) {
    use crate::ui::code_diff::DiffLinePosition;
    use crate::ui::kit::PaneResizeDrag;
    use crate::ui::review::detail::{FILES_PANE_MAX_W, OVERVIEW_RAIL_MAX_W};
    use gpui::{Focusable as _, Modifiers, point, px, size};

    let (h, visual_cx) = open_connected_shell(cx);

    // #820: Long project slug must leave clickable inbox open link >= 80px wide.
    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.reviews_inbox.clone());
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx);
        });
    });
    pump_until(visual_cx, "inbox loaded initial reviews", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.reviews.is_empty() && !inbox.loading
        })
    });
    let long_project = "very-long-project-slug-name-for-layout-truncation-check".to_string();
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        let mut r = inbox.reviews[0].clone();
        r.review.id = "rev_long_proj".to_string();
        r.review.project = long_project.clone();
        r.review.title = "Review title must stay visible next to long project".to_string();
        inbox.reviews = vec![r];
        cx.notify();
    });
    visual_cx.simulate_resize(size(px(720.), px(600.)));
    draw_frames(visual_cx, 3);
    let title_bounds = visual_cx
        .debug_bounds("review-inbox-open-rev_long_proj")
        .expect("review inbox open link bounds");
    let badge_bounds = visual_cx
        .debug_bounds("review-inbox-project-rev_long_proj")
        .expect("review inbox project badge bounds");
    assert!(
        f32::from(title_bounds.size.width) >= 80.0,
        "long project slug must not collapse title link below 80px, got {:?}",
        title_bounds.size.width
    );
    assert!(
        f32::from(badge_bounds.size.width) <= 140.5,
        "long project badge must stay capped at 140px, got {:?}",
        badge_bounds.size.width
    );

    // Screenshot UI bug: short title keeps the project badge immediately beside it (gap 8px), not floated right.
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        let mut r = inbox.reviews[0].clone();
        r.review.id = "rev_short_proj".to_string();
        r.review.project = "krakozhia".to_string();
        r.review.title = "Short review title".to_string();
        inbox.reviews = vec![r];
        cx.notify();
    });
    visual_cx.simulate_resize(size(px(1200.), px(600.)));
    draw_frames(visual_cx, 3);
    let short_title = visual_cx
        .debug_bounds("review-inbox-open-rev_short_proj")
        .expect("short title bounds");
    let short_badge = visual_cx
        .debug_bounds("review-inbox-project-rev_short_proj")
        .expect("short badge bounds");
    assert!(
        (f32::from(short_badge.origin.x) - f32::from(short_title.right()) - 8.0).abs() <= 1.0,
        "project badge must sit 8px after title (title={short_title:?}, badge={short_badge:?})"
    );
    assert!(
        f32::from(short_title.size.width) < 260.0,
        "short title must not stretch across the row, got {:?}",
        short_title.size.width
    );

    // Mount rev_1 detail and check #801 / #838 / #870 (missing anchor ignores stale offset after files load).
    visual_cx.simulate_resize(size(px(1200.), px(800.)));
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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "rev_1 and files loaded", || {
        visual_cx.read_entity(&detail_entity, |view, cx| {
            view.viewed_revision == 2
                && !view.loading
                && !view.diff_state.read(cx).files().is_empty()
                && view.file_load_tasks.is_empty()
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.diff_state.update(cx, |s, cx| {
                s.restore_scroll_top(
                    gpui::ListOffset {
                        item_ix: 1,
                        offset_in_item: px(0.),
                    },
                    cx,
                );
                assert_eq!(
                    s.scroll_top().item_ix,
                    1,
                    "fixture diff must allow scrolling to item_ix 1"
                );
                s.restore_scroll_top(
                    gpui::ListOffset {
                        item_ix: 0,
                        offset_in_item: px(0.),
                    },
                    cx,
                );
            });
            view.pending_diff_restore_anchor = Some(crate::ui::code_diff::DiffTopAnchor {
                anchor: crate::ui::code_diff::DiffRowAnchor::Line(DiffLinePosition::new(
                    "src/nonexistent_file.rs",
                    DiffSide::Modified,
                    42,
                )),
                offset_in_item: px(0.),
                mode: crate::ui::code_diff::DiffMode::Unified,
            });
            view.pending_diff_scroll_top = Some(gpui::ListOffset {
                item_ix: 1,
                offset_in_item: px(10.),
            });
            view.sync_tree_and_diff(window, cx);
            assert!(!view.diff_state.read(cx).files().is_empty());
            assert!(view.pending_diff_restore_anchor.is_none());
            assert!(view.pending_diff_scroll_top.is_none());
            assert_eq!(
                view.diff_state.read(cx).scroll_top(),
                gpui::ListOffset {
                    item_ix: 0,
                    offset_in_item: px(0.),
                },
                "missing pending_diff_restore_anchor must not fall back to stale ListOffset"
            );
        });
    });

    // #786: Non-dragging mouse release must not overwrite stored preferred widths with clamped values.
    visual_cx.simulate_resize(size(px(860.), px(720.)));
    draw_frames(visual_cx, 2);
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Changes, window, cx);
            view.focused_mode = false;
            view.files_pane_width = FILES_PANE_MAX_W;
            view.overview_rail_width = OVERVIEW_RAIL_MAX_W;
            view.set_sidebar_collapsed(false, cx);
            view.resizing_files_pane = Some(PaneResizeDrag {
                start_x: px(300.),
                start_width: 240.0,
            });
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.simulate_mouse_move(point(px(400.), px(400.)), None, Modifiers::none());
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(
            view.files_pane_width, FILES_PANE_MAX_W,
            "non-dragging mouse move must not overwrite stored files_pane_width"
        );
        assert!(view.resizing_files_pane.is_none());
    });
    visual_cx.simulate_resize(size(px(1200.), px(800.)));
    draw_frames(visual_cx, 2);

    // #811: Compare overview tracks overview_scroll_handle for checkpoint capture.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Overview, window, cx);
            view.compare_revisions(2, 1, window, cx);
        });
    });
    pump_until(visual_cx, "compare r1..r2 loaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.compare_revision == 1 && !view.loading
        })
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|_, cx| {
        let h = detail_entity.read(cx).overview_scroll_handle.clone();
        assert!(
            h.bounds().size.height > px(0.),
            "compare overview must attach overview_scroll_handle, got {:?}",
            h.bounds()
        );
    });

    // #814: Confirmed cross-revision history dialog focuses ReviewDetailView.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.select_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "rev_1 r1 loaded", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 1 && !view.loading
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.open_inline_composer(
                &DiffLineRange::new("src/lib.rs", DiffSide::Modified, 3, 3),
                window,
                cx,
            );
            view.inline_composer
                .as_ref()
                .expect("inline composer")
                .input
                .update(cx, |ta, cx| ta.set_value("unsent nav draft", window, cx));
            assert!(view.go_back(window, cx));
            assert!(window.has_active_dialog(cx));
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(gpui_component::dialog::Confirm { secondary: false }),
            cx,
        );
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|window, cx| {
        let focused = detail_entity.read(cx).focus_handle(cx).is_focused(window);
        assert!(
            focused,
            "confirming cross-revision history dialog must restore focus to ReviewDetailView"
        );
    });
    pump_until(visual_cx, "confirmed back loaded r2", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.viewed_revision == 2 && !view.loading
        })
    });
}

#[gpui::test]
async fn rev6_review_reselect_failed_switch_hidden_drag_scroll_reset_focus_filter_and_anchors(
    cx: &mut TestAppContext,
) {
    use crate::ui::code_diff::{DiffDocument, DiffFileStatus, DiffLinePosition, DiffRowAnchor};
    use crate::ui::kit::PaneResizeDrag;
    use gpui::{Modifiers, MouseButton, point, px, size};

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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "rev_1 r2 and files loaded", || {
        visual_cx.read_entity(&detail_entity, |view, cx| {
            view.viewed_revision == 2
                && !view.loading
                && !view.diff_state.read(cx).files().is_empty()
                && view.file_load_tasks.is_empty()
        })
    });
    visual_cx.simulate_resize(size(px(1200.), px(800.)));
    draw_frames(visual_cx, 2);

    // #841: Re-selecting displayed revision rolls back a failed switch and clears error.
    let (back_before, fwd_before) = visual_cx.read_entity(&detail_entity, |v, _| {
        (v.nav_back.len(), v.nav_forward.len())
    });
    h.server.state.lock().expect("lock").fail_next_get_review = true;
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| v.select_revision(1, window, cx));
    });
    pump_until(visual_cx, "switch to r1 failed", || {
        visual_cx.read_entity(&detail_entity, |v, _| v.error.is_some() && !v.loading)
    });
    visual_cx.read_entity(&detail_entity, |v, _| {
        assert!(v.failed_load_target.is_some());
        assert_eq!(v.nav_back.len(), back_before + 1);
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| v.select_revision(2, window, cx));
    });
    visual_cx.read_entity(&detail_entity, |v, _| {
        assert!(v.error.is_none());
        assert!(v.failed_load_target.is_none());
        assert_eq!(v.nav_back.len(), back_before);
        assert_eq!(v.nav_forward.len(), fwd_before);
    });

    // #858: focus_file_filter routes through set_tab so history is recorded and forward cleared.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.nav_back.clear();
            v.nav_forward.clear();
            v.set_tab(ReviewTab::Overview, window, cx);
            v.set_tab(ReviewTab::Discussion, window, cx);
            assert!(v.go_back(window, cx));
            let back_after_overview = v.nav_back.len();
            assert!(!v.nav_forward.is_empty());
            v.focus_file_filter(window, cx);
            assert_eq!(v.active_tab, ReviewTab::Changes);
            assert!(v.files_pane_open);
            assert_eq!(v.nav_back.len(), back_after_overview + 1);
            assert_eq!(
                v.nav_back.back().map(|cp| cp.active_tab),
                Some(ReviewTab::Overview)
            );
            assert!(v.nav_forward.is_empty());
            let stable_len = v.nav_back.len();
            v.focus_file_filter(window, cx);
            assert_eq!(v.nav_back.len(), stable_len);
        });
    });

    // #842 & #843: View switch clears drag flags and resets tab scroll offsets (compare overview starts at top).
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.files_pane_open = true;
            v.set_tab(ReviewTab::Overview, window, cx);
            v.overview_scroll_handle
                .set_offset(point(px(0.), px(-120.)));
            v.resizing_files_pane = Some(PaneResizeDrag {
                start_x: px(200.),
                start_width: 240.0,
            });
            v.resizing_overview_rail = Some(PaneResizeDrag {
                start_x: px(900.),
                start_width: 240.0,
            });
            v.compare_revisions(2, 1, window, cx);
        });
    });
    pump_until(visual_cx, "compare r1..r2 loaded for #843", || {
        visual_cx.read_entity(&detail_entity, |v, _| v.compare_revision == 1 && !v.loading)
    });
    visual_cx.read_entity(&detail_entity, |v, _| {
        assert!(v.resizing_files_pane.is_none());
        assert!(v.resizing_overview_rail.is_none());
        assert_eq!(v.overview_scroll_handle.offset().y, px(0.));
    });

    // Switch back to r2 and verify disconnect_for_connection clears resize drags (#842).
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.select_revision(2, window, cx);
        });
    });
    pump_until(visual_cx, "rev_1 r2 reloaded", || {
        visual_cx.read_entity(&detail_entity, |v, _| {
            v.viewed_revision == 2 && v.compare_revision == 0 && !v.loading
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.set_tab(ReviewTab::Changes, window, cx);
            v.resizing_files_pane = Some(PaneResizeDrag {
                start_x: px(200.),
                start_width: 240.0,
            });
            v.resizing_overview_rail = Some(PaneResizeDrag {
                start_x: px(900.),
                start_width: 240.0,
            });
            v.disconnect_for_connection(cx);
            assert!(v.resizing_files_pane.is_none());
            assert!(v.resizing_overview_rail.is_none());
        });
    });

    // Reconnect for #849, #850, #851.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| v.reset_for_connection(true, window, cx));
    });
    pump_until(visual_cx, "rev_1 r2 reconnected and files loaded", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.viewed_revision == 2
                && !v.loading
                && !v.diff_state.read(cx).files().is_empty()
                && v.file_load_tasks.is_empty()
        })
    });

    // #849: Incremental Stream load keeps FileHeader at row 0 with its pixel offset.
    let (held_tx, held_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_file = Some(HeldFileFetch {
        file_id: 103,
        gate: held_rx,
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.file_cache.clear_review("rev_1");
            v.last_diff_keys.clear();
            v.diff_state.update(cx, |s, cx| s.set_files(Vec::new(), cx));
            v.set_focused_mode(false, window, cx);
        });
    });
    pump_until(
        visual_cx,
        "initial stream files loaded while 103 held",
        || {
            visual_cx.read_entity(&detail_entity, |v, cx| {
                v.diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/lib.rs")
                    && !v.file_load_tasks.is_empty()
            })
        },
    );
    let files_before_release =
        visual_cx.read_entity(&detail_entity, |v, cx| v.diff_state.read(cx).files().len());
    visual_cx.update(|_window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.diff_state.update(cx, |s, cx| {
                s.restore_scroll_top(
                    gpui::ListOffset {
                        item_ix: 0,
                        offset_in_item: px(12.),
                    },
                    cx,
                );
            });
        });
    });
    let _ = held_tx.send(());
    pump_until(visual_cx, "held stream file loaded", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.file_load_tasks.is_empty()
                && v.diff_state.read(cx).files().len() > files_before_release
        })
    });
    visual_cx.read_entity(&detail_entity, |v, cx| {
        assert_eq!(v.diff_state.read(cx).scroll_top().item_ix, 0);
        assert_eq!(v.diff_state.read(cx).scroll_top().offset_in_item, px(12.));
    });

    // #850: Same-revision history restore re-expands collapsed fold and lands on interior line 20.
    let before_lines: Vec<String> = (1..=40).map(|i| format!("let line_{i} = {i};")).collect();
    let mut after_lines = before_lines.clone();
    after_lines[0] = "let line_1 = 999;".to_string();
    after_lines[39] = "let line_40 = 888;".to_string();
    let before_str = before_lines.join("\n") + "\n";
    let after_str = after_lines.join("\n") + "\n";
    let foldable_doc = DiffDocument::from_snapshots(
        "src/lib.rs",
        None,
        DiffFileStatus::Modified,
        "rust",
        &before_str,
        &after_str,
    );
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.nav_back.clear();
            v.nav_forward.clear();
            v.set_focused_mode(true, window, cx);
            let meta = v
                .detail
                .as_ref()
                .expect("detail")
                .files_meta
                .iter()
                .find(|m| m.path == "src/lib.rs")
                .cloned()
                .expect("src/lib.rs meta");
            let key = v.cache_key_for_parts(2, meta.id, &meta.path);
            v.file_cache.insert(
                key,
                crate::state::CachedFileEntry {
                    omitted_reason: String::new(),
                    before_content: before_str.clone(),
                    after_content: after_str.clone(),
                    diff: Some(foldable_doc),
                },
            );
            v.last_diff_keys.clear();
            v.selected_file_path = Some("src/lib.rs".to_string());
            v.sync_tree_and_diff(window, cx);
            v.diff_state.update(cx, |s, cx| {
                s.restore_top_anchor(
                    &crate::ui::code_diff::DiffTopAnchor {
                        anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                            "src/lib.rs",
                            DiffSide::Modified,
                            20,
                        )),
                        offset_in_item: px(0.),
                        mode: crate::ui::code_diff::DiffMode::Unified,
                    },
                    true,
                    cx,
                );
            });
            v.set_tab(ReviewTab::Findings, window, cx);
            v.select_file_by_path("src/api.rs", window, cx);
            assert!(
                v.diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/api.rs")
            );
            v.set_tab(ReviewTab::Changes, window, cx);
            assert!(v.go_back(window, cx));
            assert!(v.go_back(window, cx));
        });
    });
    pump_until(visual_cx, "src/lib.rs restored", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.active_tab == ReviewTab::Changes
                && v.selected_file_path.as_deref() == Some("src/lib.rs")
                && !v.diff_state.read(cx).files().is_empty()
        })
    });
    visual_cx.read_entity(&detail_entity, |v, cx| {
        let anchor = v
            .diff_state
            .read(cx)
            .top_visible_anchor()
            .expect("restored anchor");
        assert_eq!(
            anchor.anchor,
            DiffRowAnchor::Line(DiffLinePosition::new("src/lib.rs", DiffSide::Modified, 20))
        );
    });

    // #851: Back/Forward while a pending jump file fetch is in flight preserves pending_scroll_line.
    let (held_tx2, held_rx2) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_file = Some(HeldFileFetch {
        file_id: 101,
        gate: held_rx2,
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.file_cache.clear_review("rev_1");
            v.last_diff_keys.clear();
            v.diff_state.update(cx, |s, cx| s.set_files(Vec::new(), cx));
            v.set_tab(ReviewTab::Findings, window, cx);
            v.jump_to_file_line(None, "src/lib.rs", DiffSide::Modified, 3, window, cx);
            assert_eq!(
                v.pending_scroll_line,
                Some(DiffLinePosition::new("src/lib.rs", DiffSide::Modified, 3))
            );
            assert!(v.go_back(window, cx));
            assert_eq!(v.active_tab, ReviewTab::Findings);
            assert!(v.pending_scroll_line.is_none());
            assert!(v.go_forward(window, cx));
            assert_eq!(
                v.pending_scroll_line,
                Some(DiffLinePosition::new("src/lib.rs", DiffSide::Modified, 3))
            );
        });
    });
    let _ = held_tx2.send(());
    pump_until(visual_cx, "pending jump resolved after forward", || {
        visual_cx.read_entity(&detail_entity, |v, _| v.pending_scroll_line.is_none())
    });

    // #845: Aborting a drag on a hidden pane clears resizing_files_pane without stopping move propagation.
    let saw_move = std::rc::Rc::new(std::cell::Cell::new(false));
    let saw_move_clone = std::rc::Rc::clone(&saw_move);
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate(AppRoute::Home, window, cx));
        detail_entity.update(cx, |v, cx| {
            v.set_tab(ReviewTab::Changes, window, cx);
            v.files_pane_open = false;
            v.resizing_files_pane = Some(PaneResizeDrag {
                start_x: px(300.),
                start_width: 240.0,
            });
            cx.notify();
        });
    });
    struct MoveProbe {
        detail: Entity<crate::ui::review::ReviewDetailView>,
        saw_move: std::rc::Rc<std::cell::Cell<bool>>,
    }
    impl gpui::Render for MoveProbe {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{InteractiveElement as _, ParentElement as _, Styled as _};
            let saw_move = std::rc::Rc::clone(&self.saw_move);
            gpui::div()
                .size_full()
                .on_mouse_move(move |_, _, _| saw_move.set(true))
                .child(self.detail.clone())
        }
    }
    let detail_for_probe = detail_entity.clone();
    let (_probe_root, probe_cx) = cx.add_window_view(move |window, cx| {
        let probe = cx.new(|_| MoveProbe {
            detail: detail_for_probe,
            saw_move: saw_move_clone,
        });
        gpui_component::Root::new(probe, window, cx)
    });
    probe_cx.simulate_resize(size(px(1200.), px(800.)));
    draw_frames(probe_cx, 2);
    probe_cx.simulate_mouse_move(
        point(px(350.), px(500.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    draw_frames(probe_cx, 1);
    probe_cx.read_entity(&detail_entity, |v, _| {
        assert!(v.resizing_files_pane.is_none());
    });
    assert!(
        saw_move.get(),
        "hidden-pane drag abort must not swallow MouseMoveEvent"
    );

    // #879: Hidden-pane mouse-up also clears drag without swallowing MouseUpEvent.
    let saw_up = std::rc::Rc::new(std::cell::Cell::new(false));
    let saw_up_clone = std::rc::Rc::clone(&saw_up);
    probe_cx.update(|_window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.files_pane_open = false;
            v.resizing_files_pane = Some(PaneResizeDrag {
                start_x: px(300.),
                start_width: 240.0,
            });
            cx.notify();
        });
    });
    struct UpProbe {
        detail: Entity<crate::ui::review::ReviewDetailView>,
        saw_up: std::rc::Rc<std::cell::Cell<bool>>,
    }
    impl gpui::Render for UpProbe {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{InteractiveElement as _, ParentElement as _, Styled as _};
            let saw_up = std::rc::Rc::clone(&self.saw_up);
            gpui::div()
                .size_full()
                .on_mouse_up(MouseButton::Left, move |_, _, _| saw_up.set(true))
                .child(self.detail.clone())
        }
    }
    let detail_for_up = detail_entity.clone();
    let (_up_root, up_cx) = cx.add_window_view(move |window, cx| {
        let probe = cx.new(|_| UpProbe {
            detail: detail_for_up,
            saw_up: saw_up_clone,
        });
        gpui_component::Root::new(probe, window, cx)
    });
    up_cx.simulate_resize(size(px(1200.), px(800.)));
    draw_frames(up_cx, 2);
    up_cx.simulate_mouse_up(
        point(px(350.), px(500.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    draw_frames(up_cx, 1);
    up_cx.read_entity(&detail_entity, |v, _| {
        assert!(v.resizing_files_pane.is_none());
    });
    assert!(
        saw_up.get(),
        "hidden-pane drag release must not swallow MouseUpEvent"
    );
}

#[gpui::test]
async fn rev7_review_badge_no_shrink_disconnect_scroll_reset_and_hunk_nav_clears_restore(
    cx: &mut TestAppContext,
) {
    use crate::ui::code_diff::{DiffLinePosition, DiffRowAnchor, DiffTopAnchor};
    use crate::ui::kit::PaneResizeDrag;
    use gpui::{Modifiers, point, px, size};

    let (h, visual_cx) = open_connected_shell(cx);

    // #872: Long title must not shrink project badge wrapper below its capped/natural width.
    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.reviews_inbox.clone());
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx);
        });
    });
    pump_until(visual_cx, "inbox loaded for badge test", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.reviews.is_empty() && !inbox.loading
        })
    });
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        let mut r = inbox.reviews[0].clone();
        r.review.id = "rev_badge_noshrink".to_string();
        r.review.project = "krakozhia".to_string();
        r.review.title =
            "Very long review title that must truncate before shrinking the adjacent project pill"
                .to_string();
        inbox.reviews = vec![r];
        cx.notify();
    });
    visual_cx.simulate_resize(size(px(1200.), px(700.)));
    draw_frames(visual_cx, 3);
    let wide_badge_w = visual_cx
        .debug_bounds("review-inbox-project-rev_badge_noshrink")
        .expect("wide badge bounds")
        .size
        .width;
    visual_cx.simulate_resize(size(px(720.), px(700.)));
    draw_frames(visual_cx, 3);
    let narrow_badge_w = visual_cx
        .debug_bounds("review-inbox-project-rev_badge_noshrink")
        .expect("narrow badge bounds")
        .size
        .width;
    assert!(
        f32::from(narrow_badge_w) >= f32::from(wide_badge_w) - 0.5,
        "project badge must not shrink below natural width (wide={wide_badge_w:?}, narrow={narrow_badge_w:?})"
    );

    // #876 & #893: disconnect resets all 4 non-diff scroll handles; history restore clears drags.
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
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail mounted")
    });
    pump_until(visual_cx, "rev_1 loaded for rev7", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            !v.loading && !v.diff_state.read(cx).files().is_empty() && v.file_load_tasks.is_empty()
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.overview_scroll_handle.set_offset(point(px(0.), px(-40.)));
            v.overview_rail_scroll_handle
                .set_offset(point(px(0.), px(-25.)));
            v.findings_scroll_handle.set_offset(point(px(0.), px(-30.)));
            v.discussion_scroll_handle
                .set_offset(point(px(0.), px(-20.)));
            v.disconnect_for_connection(cx);
            assert_eq!(v.overview_scroll_handle.offset(), point(px(0.), px(0.)));
            assert_eq!(
                v.overview_rail_scroll_handle.offset(),
                point(px(0.), px(0.))
            );
            assert_eq!(v.findings_scroll_handle.offset(), point(px(0.), px(0.)));
            assert_eq!(v.discussion_scroll_handle.offset(), point(px(0.), px(0.)));

            v.reset_for_connection(true, window, cx);
        });
    });
    pump_until(visual_cx, "rev_1 reconnected for #884/#893", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            !v.loading && !v.diff_state.read(cx).files().is_empty() && v.file_load_tasks.is_empty()
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.set_tab(ReviewTab::Changes, window, cx);
            v.set_tab(ReviewTab::Overview, window, cx);
            v.resizing_files_pane = Some(PaneResizeDrag {
                start_x: px(200.),
                start_width: 240.0,
            });
            v.resizing_overview_rail = Some(PaneResizeDrag {
                start_x: px(800.),
                start_width: 240.0,
            });
            assert!(v.go_back(window, cx));
            assert!(v.resizing_files_pane.is_none());
            assert!(v.resizing_overview_rail.is_none());
        });
    });

    // #884: Pressing Next change clears pending_diff_restore_anchor so late Stream fetch cannot overwrite.
    visual_cx.simulate_resize(size(px(1200.), px(800.)));
    draw_frames(visual_cx, 2);
    visual_cx.update(|_window, cx| {
        detail_entity.update(cx, |v, _| {
            v.pending_diff_restore_anchor = Some(DiffTopAnchor {
                anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                    "src/lib.rs",
                    DiffSide::Modified,
                    12,
                )),
                offset_in_item: px(0.),
                mode: DiffMode::Unified,
            });
            v.pending_diff_scroll_top = Some(gpui::ListOffset {
                item_ix: 5,
                offset_in_item: px(0.),
            });
        });
    });
    draw_frames(visual_cx, 2);
    let next_btn = visual_cx
        .debug_bounds("changes-next-hunk")
        .expect("next hunk button");
    visual_cx.simulate_click(next_btn.center(), Modifiers::none());
    visual_cx.run_until_parked();
    visual_cx.read_entity(&detail_entity, |v, _| {
        assert!(v.pending_diff_restore_anchor.is_none());
        assert!(v.pending_diff_scroll_top.is_none());
    });

    // #930: Leaving Changes via set_tab or history restore cancels DiffState.resizing_split.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.set_diff_mode(DiffMode::Split, cx);
            v.diff_state.update(cx, |s, cx| {
                s.begin_split_resize(px(400.), 800.0, 0.2, 0.8, cx)
            });
            assert!(v.diff_state.read(cx).is_resizing_split());
            v.set_tab(ReviewTab::Overview, window, cx);
            assert!(!v.diff_state.read(cx).is_resizing_split());
            v.set_tab(ReviewTab::Changes, window, cx);
            v.diff_state.update(cx, |s, cx| {
                s.begin_split_resize(px(400.), 800.0, 0.2, 0.8, cx)
            });
            assert!(v.diff_state.read(cx).is_resizing_split());
            assert!(v.go_back(window, cx));
            assert!(!v.diff_state.read(cx).is_resizing_split());
            v.set_tab(ReviewTab::Changes, window, cx);
            v.set_diff_mode(DiffMode::Unified, cx);
        });
    });

    // #909 / #919: Early anchor restore runs before unrelated held fetch finishes,
    // and manual scrolling while waiting cancels pending restore.
    let (held_tx, held_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_file = Some(HeldFileFetch {
        file_id: 103,
        gate: held_rx,
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.file_cache.clear_review("rev_1");
            v.last_diff_keys.clear();
            v.diff_state.update(cx, |s, cx| s.set_files(Vec::new(), cx));
            v.set_focused_mode(false, window, cx);
        });
    });
    pump_until(
        visual_cx,
        "lib.rs loaded while 103 held for #909/#919",
        || {
            visual_cx.read_entity(&detail_entity, |v, cx| {
                v.diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/lib.rs")
                    && !v.file_load_tasks.is_empty()
            })
        },
    );
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            // Early restore succeeds immediately even while file 103 is still held.
            let target = DiffTopAnchor {
                anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                    "src/lib.rs",
                    DiffSide::Modified,
                    1,
                )),
                offset_in_item: px(4.),
                mode: DiffMode::Unified,
            };
            v.pending_diff_restore_anchor = Some(target.clone());
            v.sync_tree_and_diff(window, cx);
            // #945 / #958: Restores immediately while remaining armed until trailing fetch completes.
            assert_eq!(v.pending_diff_restore_anchor, Some(target.clone()));
            assert_eq!(v.diff_state.read(cx).top_visible_anchor(), Some(target));

            // Pending restore for an unloaded file is cancelled if the user scrolls manually.
            v.pending_diff_restore_anchor = Some(DiffTopAnchor {
                anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                    "src/not_yet_loaded.rs",
                    DiffSide::Modified,
                    10,
                )),
                offset_in_item: px(0.),
                mode: DiffMode::Unified,
            });
            v.sync_tree_and_diff(window, cx);
            assert!(v.pending_diff_restore_anchor.is_some());
        });
    });
    draw_frames(visual_cx, 2);
    let vp = visual_cx.read_entity(&detail_entity, |v, cx| {
        v.diff_state.read(cx).viewport_bounds()
    });
    assert!(
        !vp.is_empty(),
        "diff viewport must be laid out before scroll, got {vp:?}"
    );
    let gen_before = visual_cx.read_entity(&detail_entity, |v, cx| {
        v.diff_state.read(cx).user_scroll_generation()
    });
    let scroll_pos = vp.origin + gpui::point(px(24.), px(24.));
    visual_cx.update(|window, cx| {
        let _ = window.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: scroll_pos,
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-24.))),
                modifiers: Modifiers::none(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::default(),
            }),
            cx,
        );
    });
    let gen_after = visual_cx.read_entity(&detail_entity, |v, cx| {
        v.diff_state.read(cx).user_scroll_generation()
    });
    assert!(
        gen_after > gen_before,
        "ScrollEvent at {vp:?} must bump user_scroll_generation (before={gen_before}, after={gen_after})"
    );
    let scrolled_top =
        visual_cx.read_entity(&detail_entity, |v, cx| v.diff_state.read(cx).scroll_top());
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.sync_tree_and_diff(window, cx);
            assert!(
                v.pending_diff_restore_anchor.is_none(),
                "manual scroll must cancel pending restore before held fetch completes"
            );
        });
    });
    let _ = held_tx.send(());
    pump_until(visual_cx, "held 103 finished for #919", || {
        visual_cx.read_entity(&detail_entity, |v, _| v.file_load_tasks.is_empty())
    });
    visual_cx.read_entity(&detail_entity, |v, cx| {
        assert!(v.pending_diff_restore_anchor.is_none());
        assert_eq!(v.diff_state.read(cx).scroll_top(), scrolled_top);
    });
}

#[gpui::test]
fn rev9_compare_counts_stream_clamp_checkpoint_scroll_and_jump_drag_cleanup(
    cx: &mut TestAppContext,
) {
    use crate::ui::code_diff::{
        DiffLinePosition, DiffMode, DiffRowAnchor, DiffSide, DiffTopAnchor,
    };
    use gpui::{Modifiers, px};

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
    pump_until(visual_cx, "rev_1 loaded for rev9", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx.read_entity(&h.shell, |shell, _| {
        shell.review_detail.clone().expect("review detail")
    });
    visual_cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    draw_frames(visual_cx, 2);

    // #951: prepare_file_jump from Overview clears resizing_overview_rail.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.set_tab(ReviewTab::Overview, window, cx);
            v.resizing_overview_rail = Some(crate::ui::kit::PaneResizeDrag {
                start_x: px(300.),
                start_width: 320.0,
            });
            assert!(v.prepare_file_jump("src/lib.rs", window, cx).is_some());
            assert!(v.resizing_overview_rail.is_none());
            assert_eq!(v.active_tab, ReviewTab::Changes);
        });
    });

    // #956: Compare mode shows snapshot +1 and -1 even when compare_files_meta zeroes counts.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.select_compare_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "compare r1->r2 loaded for #956", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.compare_revision == 1
                && v.diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/lib.rs")
        })
    });
    draw_frames(visual_cx, 3);
    assert!(
        visual_cx.debug_bounds("diff-added-src/lib.rs").is_some(),
        "compare header must display addition count even when metadata count is 0"
    );
    assert!(
        visual_cx.debug_bounds("diff-deleted-src/lib.rs").is_some(),
        "compare header must display deletion count even when metadata count is 0"
    );

    // Return to single-revision Stream mode for #945/#958 and #962.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.select_compare_revision(0, window, cx);
        });
    });
    pump_until(visual_cx, "single rev r2 reloaded", || {
        visual_cx.read_entity(&detail_entity, |v, _| v.compare_revision == 0 && !v.loading)
    });

    // #945 / #958: GPUI upward clamping while a trailing 40-line file is held must not lose target anchor.
    let long_before = (1..=45)
        .map(|n| format!("tail line {n}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let long_after = (1..=45)
        .map(|n| format!("tail line {n} updated"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    {
        let mut guard = h.server.state.lock().expect("lock");
        if let Some(f) = guard.files_by_id.get_mut(&113) {
            f.before_content = long_before;
            f.after_content = long_after;
        }
    }
    let (tail_tx, tail_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_file = Some(HeldFileFetch {
        file_id: 113,
        gate: tail_rx,
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.file_cache.clear_review("rev_1");
            v.last_diff_keys.clear();
            v.diff_state.update(cx, |s, cx| s.set_files(Vec::new(), cx));
            v.focused_mode = false;
            v.selected_file_path = Some("src/module_11.rs".to_string());
            v.sync_tree_and_diff(window, cx);
        });
    });
    pump_until(
        visual_cx,
        "module_11 loaded while trailing 113 held for #945/#958",
        || {
            visual_cx.read_entity(&detail_entity, |v, cx| {
                v.diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/module_11.rs")
                    && !v.file_load_tasks.is_empty()
            })
        },
    );
    let tail_target = DiffTopAnchor {
        anchor: DiffRowAnchor::Line(DiffLinePosition::new(
            "src/module_11.rs",
            DiffSide::Modified,
            1,
        )),
        offset_in_item: px(0.),
        mode: DiffMode::Unified,
    };
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.pending_diff_restore_anchor = Some(tail_target.clone());
            v.sync_tree_and_diff(window, cx);
        });
    });
    draw_frames(visual_cx, 3);
    visual_cx.read_entity(&detail_entity, |v, cx| {
        assert_eq!(v.pending_diff_restore_anchor, Some(tail_target.clone()));
        assert_ne!(
            v.diff_state.read(cx).top_visible_anchor(),
            Some(tail_target.clone()),
            "expected GPUI layout_items to clamp partial Stream list upward before trailing file loads"
        );
    });
    let _ = tail_tx.send(());
    pump_until(visual_cx, "trailing 113 loaded for #945/#958", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.file_load_tasks.is_empty()
                && v.diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/module_12.rs")
        })
    });
    draw_frames(visual_cx, 3);
    visual_cx.read_entity(&detail_entity, |v, cx| {
        assert!(v.pending_diff_restore_anchor.is_none());
        assert_eq!(
            v.diff_state.read(cx).top_visible_anchor(),
            Some(tail_target),
            "trailing file arrival must restore original target anchor after GPUI clamping"
        );
    });

    // #962: Manual scroll before leaving Changes saves scrolled position instead of obsolete pending target.
    let (hold2_tx, hold2_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_file = Some(HeldFileFetch {
        file_id: 103,
        gate: hold2_rx,
    });
    let obsolete_target = DiffTopAnchor {
        anchor: DiffRowAnchor::Line(DiffLinePosition::new(
            "src/module_2.rs",
            DiffSide::Modified,
            1,
        )),
        offset_in_item: px(0.),
        mode: DiffMode::Unified,
    };
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.file_cache.clear_review("rev_1");
            v.last_diff_keys.clear();
            v.diff_state.update(cx, |s, cx| s.set_files(Vec::new(), cx));
            v.selected_file_path = Some("src/lib.rs".to_string());
            v.sync_tree_and_diff(window, cx);
        });
    });
    pump_until(visual_cx, "lib.rs loaded while 103 held for #962", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.diff_state
                .read(cx)
                .files()
                .iter()
                .any(|f| f.path().as_ref() == "src/lib.rs")
                && !v.file_load_tasks.is_empty()
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.pending_diff_restore_anchor = Some(obsolete_target.clone());
            v.sync_tree_and_diff(window, cx);
        });
    });
    draw_frames(visual_cx, 4);
    let vp = visual_cx.read_entity(&detail_entity, |v, cx| {
        v.diff_state.read(cx).viewport_bounds()
    });
    assert!(
        !vp.is_empty(),
        "diff viewport must be laid out before scroll, got {vp:?}"
    );
    let gen_before = visual_cx.read_entity(&detail_entity, |v, cx| {
        v.diff_state.read(cx).user_scroll_generation()
    });
    let scroll_pos = vp.origin + gpui::point(px(24.), px(24.));
    visual_cx.update(|window, cx| {
        let _ = window.dispatch_event(
            gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                position: scroll_pos,
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-44.))),
                modifiers: Modifiers::none(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::default(),
            }),
            cx,
        );
    });
    let gen_after = visual_cx.read_entity(&detail_entity, |v, cx| {
        v.diff_state.read(cx).user_scroll_generation()
    });
    assert!(
        gen_after > gen_before,
        "ScrollEvent at {vp:?} must bump user_scroll_generation (before={gen_before}, after={gen_after})"
    );
    let scrolled_anchor = visual_cx.read_entity(&detail_entity, |v, cx| {
        v.diff_state.read(cx).top_visible_anchor()
    });
    assert!(scrolled_anchor.is_some());
    assert_ne!(scrolled_anchor, Some(obsolete_target.clone()));
    assert_ne!(
        scrolled_anchor,
        Some(DiffTopAnchor {
            anchor: DiffRowAnchor::FileHeader {
                path: "src/lib.rs".into(),
            },
            offset_in_item: px(0.),
            mode: DiffMode::Unified,
        }),
        "manual scroll must advance past the top FileHeader anchor"
    );
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.set_tab(ReviewTab::Overview, window, cx);
        });
    });
    let _ = hold2_tx.send(());
    pump_until(visual_cx, "held 103 finished for #962", || {
        visual_cx.read_entity(&detail_entity, |v, _| v.file_load_tasks.is_empty())
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            assert!(v.go_back(window, cx));
            assert_ne!(
                v.pending_diff_restore_anchor,
                Some(obsolete_target),
                "checkpoint captured after manual scroll must not save obsolete pending target"
            );
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |v, cx| {
        assert_eq!(
            v.diff_state.read(cx).top_visible_anchor(),
            scrolled_anchor,
            "go_back after manual scroll must restore the manually scrolled anchor"
        );
    });
}

#[gpui::test]
fn rev9_review_inbox_title_supports_tab_and_enter(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Reviews, window, cx);
        });
    });
    pump_until(visual_cx, "reviews loaded for #957", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            !shell.reviews_inbox.read(cx).reviews.is_empty()
        })
    });
    visual_cx.simulate_accessibility_activation();
    visual_cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(720.)));
    draw_frames(visual_cx, 3);
    assert!(visual_cx.debug_bounds("review-inbox-open-rev_1").is_some());
    let want_title = visual_cx.read_entity(&h.shell, |shell, cx| {
        shell
            .reviews_inbox
            .read(cx)
            .reviews
            .iter()
            .find(|r| r.review.id == "rev_1")
            .expect("rev_1 summary")
            .review
            .title
            .clone()
    });
    let tree_json =
        visual_cx.update(|window, _| window.debug_a11y_tree_json().expect("a11y tree json"));
    let tree: serde_json::Value = serde_json::from_str(&tree_json).expect("parse a11y tree json");
    let link_node = tree["nodes"]
        .as_object()
        .expect("nodes object")
        .values()
        .find(|n| n["element_id"].as_str() == Some("Name(\"inbox-open-rev_1\")"))
        .unwrap_or_else(|| panic!("missing a11y node for inbox-open-rev_1 in {tree_json}"));
    assert_eq!(link_node["aria"]["role"].as_str(), Some("Link"));
    assert_eq!(
        link_node["aria"]["label"].as_str(),
        Some(want_title.as_str())
    );

    // #1002: Whitespace-only review title falls back to review_id for aria_label.
    visual_cx.update(|_, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.reviews_inbox.update(cx, |inbox, cx| {
                if let Some(r) = inbox.reviews.iter_mut().find(|r| r.review.id == "rev_1") {
                    r.review.title = "   ".to_string();
                }
                cx.notify();
            });
        });
    });
    draw_frames(visual_cx, 2);
    let empty_tree_json =
        visual_cx.update(|window, _| window.debug_a11y_tree_json().expect("a11y tree json"));
    let empty_tree: serde_json::Value =
        serde_json::from_str(&empty_tree_json).expect("parse empty title a11y tree json");
    let empty_link_node = empty_tree["nodes"]
        .as_object()
        .expect("nodes object")
        .values()
        .find(|n| n["element_id"].as_str() == Some("Name(\"inbox-open-rev_1\")"))
        .unwrap_or_else(|| panic!("missing a11y node for inbox-open-rev_1 in {empty_tree_json}"));
    assert_eq!(empty_link_node["aria"]["role"].as_str(), Some("Link"));
    assert_eq!(empty_link_node["aria"]["label"].as_str(), Some("rev_1"));
    visual_cx.update(|_, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.reviews_inbox.update(cx, |inbox, cx| {
                if let Some(r) = inbox.reviews.iter_mut().find(|r| r.review.id == "rev_1") {
                    r.review.title = want_title.clone();
                }
                cx.notify();
            });
        });
    });
    draw_frames(visual_cx, 2);

    let enter = gpui::Keystroke::parse("enter").expect("enter keystroke");
    let mut opened = false;
    for _ in 0..40 {
        visual_cx.simulate_keystrokes("tab");
        visual_cx.run_until_parked();
        draw_frames(visual_cx, 1);
        visual_cx.simulate_event(gpui::KeyDownEvent {
            keystroke: enter.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        visual_cx.simulate_event(gpui::KeyUpEvent {
            keystroke: enter.clone(),
        });
        visual_cx.run_until_parked();
        draw_frames(visual_cx, 1);
        let route = visual_cx.read_entity(&h.shell, |s, _| s.route().clone());
        if matches!(route, AppRoute::ReviewDetail { .. }) {
            opened = true;
            break;
        }
        if !matches!(route, AppRoute::Reviews) {
            visual_cx.update(|window, cx| {
                h.shell.update(cx, |shell, cx| {
                    shell.navigate(AppRoute::Reviews, window, cx);
                });
            });
            draw_frames(visual_cx, 2);
        }
    }
    assert!(
        opened,
        "Tab + Enter in Reviews inbox must activate a review title link"
    );
}

#[gpui::test]
fn rev10_tab_switch_preserves_pending_file_jump_and_hunks_clears_restore(cx: &mut TestAppContext) {
    use crate::ui::code_diff::{
        DiffLinePosition, DiffMode, DiffRowAnchor, DiffSide, DiffTopAnchor,
    };
    use gpui::px;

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
    pump_until(visual_cx, "rev_1 loaded for rev10", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("review detail entity");

    let long_before = (1..=45)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let long_after_all_changed = (1..=45)
        .map(|n| format!("line {n} changed"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let long_after_one_changed = (1..=45)
        .map(|n| {
            if n == 1 {
                "line 1 modified".to_string()
            } else {
                format!("line {n}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    {
        let mut guard = h.server.state.lock().expect("lock");
        if let Some(f) = guard.files_by_id.get_mut(&113) {
            f.before_content = long_before;
            f.after_content = long_after_all_changed;
        }
    }

    // #987: Ordinary tab switches preserve pending_scroll_file until the held file loads.
    let (file_tx, file_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_file = Some(HeldFileFetch {
        file_id: 113,
        gate: file_rx,
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.file_cache.clear_review("rev_1");
            v.last_diff_keys.clear();
            v.diff_state.update(cx, |s, cx| s.set_files(Vec::new(), cx));
            v.focused_mode = false;
            v.selected_file_path = Some("src/lib.rs".to_string());
            v.sync_tree_and_diff(window, cx);
        });
    });
    pump_until(visual_cx, "lib.rs loaded while 113 held for #987", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.diff_state
                .read(cx)
                .files()
                .iter()
                .any(|f| f.path().as_ref() == "src/lib.rs")
                && !v.file_load_tasks.is_empty()
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            assert!(v.jump_to_file_header("src/module_12.rs", window, cx));
            v.set_tab(ReviewTab::Overview, window, cx);
            assert_eq!(v.pending_scroll_file.as_deref(), Some("src/module_12.rs"));
        });
    });
    let _ = file_tx.send(());
    pump_until(visual_cx, "held 113 loaded for #987", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.file_load_tasks.is_empty()
                && v.diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/module_12.rs")
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.set_tab(ReviewTab::Changes, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |v, cx| {
        assert!(v.pending_scroll_file.is_none());
        let top_anchor = v
            .diff_state
            .read(cx)
            .top_visible_anchor()
            .expect("top visible anchor for #987");
        let top_path = match &top_anchor.anchor {
            DiffRowAnchor::FileHeader { path } | DiffRowAnchor::HunkHeader { path, .. } => {
                path.as_ref()
            }
            DiffRowAnchor::Fold { first_line } | DiffRowAnchor::Line(first_line) => {
                first_line.path().as_ref()
            }
        };
        assert_eq!(
            top_path, "src/module_12.rs",
            "returning to Changes after held file loads must jump to src/module_12.rs, got {top_anchor:?}"
        );
    });

    // #988: Switching from Full to Hunks clears retained pending_diff_restore_anchor so a late
    // Stream response cannot re-expand the folded block.
    {
        let mut guard = h.server.state.lock().expect("lock");
        if let Some(f) = guard.files_by_id.get_mut(&113) {
            f.after_content = long_after_one_changed;
        }
    }
    let (tail_tx, tail_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_file = Some(HeldFileFetch {
        file_id: 103,
        gate: tail_rx,
    });
    let anchor_in_unchanged = DiffTopAnchor {
        anchor: DiffRowAnchor::Line(DiffLinePosition::new(
            "src/module_12.rs",
            DiffSide::Modified,
            25,
        )),
        offset_in_item: px(0.),
        mode: DiffMode::Unified,
    };
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.file_cache.clear_review("rev_1");
            v.last_diff_keys.clear();
            v.diff_state.update(cx, |s, cx| s.set_files(Vec::new(), cx));
            v.focused_mode = false;
            v.show_full_context = true;
            v.selected_file_path = Some("src/module_12.rs".to_string());
            v.sync_tree_and_diff(window, cx);
        });
    });
    pump_until(
        visual_cx,
        "module_12 loaded while 103 held for #988",
        || {
            visual_cx.read_entity(&detail_entity, |v, cx| {
                v.diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/module_12.rs")
                    && !v.file_load_tasks.is_empty()
            })
        },
    );
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.pending_diff_restore_anchor = Some(anchor_in_unchanged.clone());
            v.sync_tree_and_diff(window, cx);
            assert_eq!(
                v.pending_diff_restore_anchor,
                Some(anchor_in_unchanged.clone())
            );
            assert!(
                matches!(
                    v.diff_state.read(cx).top_visible_anchor(),
                    Some(DiffTopAnchor {
                        anchor: DiffRowAnchor::Line(ref pos),
                        ..
                    }) if pos.path().as_ref() == "src/module_12.rs" && pos.line() == 25
                ),
                "Full context must show src/module_12.rs line 25 unfolded"
            );
            v.toggle_full_context(cx);
            assert!(v.pending_diff_restore_anchor.is_none());
            assert!(
                matches!(
                    v.diff_state.read(cx).top_visible_anchor(),
                    Some(DiffTopAnchor {
                        anchor: DiffRowAnchor::Fold { ref first_line },
                        ..
                    }) if first_line.path().as_ref() == "src/module_12.rs"
                ),
                "switching to Hunks must fold unchanged block in src/module_12.rs"
            );
        });
    });
    let _ = tail_tx.send(());
    pump_until(visual_cx, "held 103 loaded for #988", || {
        visual_cx.read_entity(&detail_entity, |v, _| v.file_load_tasks.is_empty())
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|_, cx| {
        detail_entity.update(cx, |v, cx| {
            assert!(v.pending_diff_restore_anchor.is_none());
            let top = v.diff_state.read(cx).top_visible_anchor();
            assert_ne!(
                top,
                Some(anchor_in_unchanged.clone()),
                "late Stream response must not restore unfolded line 25 after selecting Hunks"
            );
            let mut still_folded = false;
            v.diff_state.update(cx, |s, cx| {
                assert!(s.restore_top_anchor(&anchor_in_unchanged, false, cx));
                still_folded = matches!(
                    s.top_visible_anchor(),
                    Some(DiffTopAnchor {
                        anchor: DiffRowAnchor::Fold { ref first_line },
                        ..
                    }) if first_line.path().as_ref() == "src/module_12.rs"
                );
            });
            assert!(
                still_folded,
                "late Stream response must keep unchanged block in src/module_12.rs folded"
            );
        });
    });

    // #1004: Switching from Hunks to Full while the target file is still loading preserves the
    // pending restore anchor so it restores once the file arrives.
    {
        let mut guard = h.server.state.lock().expect("lock");
        if let Some(f) = guard.files_by_id.get_mut(&113) {
            f.before_content = (1..=80)
                .map(|n| format!("line {n}"))
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            f.after_content = (1..=80)
                .map(|n| {
                    if n == 1 {
                        "line 1 modified".to_string()
                    } else {
                        format!("line {n}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
        }
    }
    let (full_tx, full_rx) = oneshot::channel::<()>();
    h.server.state.lock().expect("lock").hold_file = Some(HeldFileFetch {
        file_id: 113,
        gate: full_rx,
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.file_cache.clear_review("rev_1");
            v.last_diff_keys.clear();
            v.diff_state.update(cx, |s, cx| s.set_files(Vec::new(), cx));
            v.focused_mode = false;
            v.show_full_context = false;
            v.selected_file_path = Some("src/lib.rs".to_string());
            v.sync_tree_and_diff(window, cx);
        });
    });
    pump_until(visual_cx, "lib.rs loaded while 113 held for #1004", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.diff_state
                .read(cx)
                .files()
                .iter()
                .any(|f| f.path().as_ref() == "src/lib.rs")
                && !v.file_load_tasks.is_empty()
        })
    });
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |v, cx| {
            v.pending_diff_restore_anchor = Some(anchor_in_unchanged.clone());
            v.sync_tree_and_diff(window, cx);
            assert_eq!(
                v.pending_diff_restore_anchor,
                Some(anchor_in_unchanged.clone())
            );
            v.toggle_full_context(cx);
            assert!(v.show_full_context);
            assert_eq!(
                v.pending_diff_restore_anchor,
                Some(anchor_in_unchanged.clone()),
                "switching to Full while file is loading must preserve pending restore anchor"
            );
        });
    });
    let _ = full_tx.send(());
    pump_until(visual_cx, "held 113 loaded for #1004", || {
        visual_cx.read_entity(&detail_entity, |v, cx| {
            v.file_load_tasks.is_empty()
                && v.diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/module_12.rs")
        })
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |v, cx| {
        assert!(v.pending_diff_restore_anchor.is_none());
        assert_eq!(
            v.diff_state.read(cx).top_visible_anchor(),
            Some(anchor_in_unchanged),
            "pending anchor must restore on src/module_12.rs line 25 after switching to Full"
        );
    });
}

#[gpui::test]
fn review_graph_sibling_agy_nodes_use_distinct_ids_and_retry_node_key(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    let now_ts = prost_types::Timestamp {
        seconds: 1_796_000_000,
        nanos: 0,
    };
    {
        let mut guard = h.server.state.lock().expect("lock state");
        let detail = guard.detail_by_id.get_mut("rev_1").expect("rev_1");
        let audit_detail = detail.latest_audit.as_mut().expect("latest_audit");
        audit_detail.runs = vec![
            pb::ReviewAuditRun {
                id: 10,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "agy:correctness-security".to_string(),
                node_kind: "specialist".to_string(),
                label: "Correctness & Security".to_string(),
                status: pb::AuditRunStatus::Failed as i32,
                error_message: "Timeout 1".to_string(),
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 11,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "agy:standards-simplification".to_string(),
                node_kind: "specialist".to_string(),
                label: "Standards & Simplification".to_string(),
                status: pb::AuditRunStatus::Failed as i32,
                error_message: "Timeout 2".to_string(),
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
        ];
        if let Some(audit) = audit_detail.audit.as_mut() {
            audit.status = pb::AuditStatus::AwaitingHuman as i32;
        }
    }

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
    pump_until(visual_cx, "graph rev_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 2);

    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.retry_audit_run(
                "aud_1".to_string(),
                "agy:standards-simplification".to_string(),
                "agy".to_string(),
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "standards specialist retried", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .is_some_and(|a| {
                        a.runs.iter().any(|r| {
                            r.node_key == "agy:standards-simplification"
                                && r.status == pb::AuditRunStatus::Completed
                        })
                    })
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        let runs = &view
            .detail
            .as_ref()
            .and_then(|d| d.latest_audit.as_ref())
            .expect("audit")
            .runs;
        let sec = runs
            .iter()
            .find(|r| r.node_key == "agy:correctness-security")
            .expect("sec");
        assert_eq!(sec.status, pb::AuditRunStatus::Failed);
    });
    let guard = h.server.state.lock().expect("lock state");
    assert_eq!(
        guard.retry_run_calls,
        vec!["agy:standards-simplification".to_string()]
    );
}

#[gpui::test]
fn review_graph_tab_renders_live_nodes_and_updates_on_stream_event(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    let now_ts = prost_types::Timestamp {
        seconds: 1_796_000_000,
        nanos: 0,
    };
    let later_ts = prost_types::Timestamp {
        seconds: 1_796_000_045,
        nanos: 0,
    };

    let edges = vec![
        pb::ReviewGraphEdge {
            from_node: "gate".to_string(),
            to_node: "planner".to_string(),
            label: "plan".to_string(),
            style: String::new(),
        },
        pb::ReviewGraphEdge {
            from_node: "gate".to_string(),
            to_node: "codex:full".to_string(),
            label: "full".to_string(),
            style: String::new(),
        },
        pb::ReviewGraphEdge {
            from_node: "planner".to_string(),
            to_node: "agy:correctness-security".to_string(),
            label: "lens".to_string(),
            style: String::new(),
        },
        pb::ReviewGraphEdge {
            from_node: "planner".to_string(),
            to_node: "agy:infra-ops".to_string(),
            label: "skipped".to_string(),
            style: "dashed".to_string(),
        },
        pb::ReviewGraphEdge {
            from_node: "codex:full".to_string(),
            to_node: "synthesizer".to_string(),
            label: "raw".to_string(),
            style: String::new(),
        },
        pb::ReviewGraphEdge {
            from_node: "agy:correctness-security".to_string(),
            to_node: "synthesizer".to_string(),
            label: "raw".to_string(),
            style: String::new(),
        },
    ];

    let initial_runs = vec![
        pb::ReviewAuditRun {
            id: 1,
            audit_id: "aud_1".to_string(),
            reviewer: "gate".to_string(),
            node_key: "gate".to_string(),
            node_kind: "gate".to_string(),
            label: "Stage 0 Gate".to_string(),
            status: pb::AuditRunStatus::Completed as i32,
            started_at: Some(now_ts),
            finished_at: Some(now_ts),
            updated_at: Some(now_ts),
            ..Default::default()
        },
        pb::ReviewAuditRun {
            id: 2,
            audit_id: "aud_1".to_string(),
            reviewer: "agy".to_string(),
            node_key: "planner".to_string(),
            node_kind: "planner".to_string(),
            label: "Planner".to_string(),
            model: "gemini-4-neon-high".to_string(),
            reasoning_effort: "high".to_string(),
            status: pb::AuditRunStatus::Completed as i32,
            started_at: Some(now_ts),
            finished_at: Some(later_ts),
            updated_at: Some(later_ts),
            ..Default::default()
        },
        pb::ReviewAuditRun {
            id: 3,
            audit_id: "aud_1".to_string(),
            reviewer: "codex".to_string(),
            node_key: "codex:full".to_string(),
            node_kind: "reviewer".to_string(),
            label: "Codex Full".to_string(),
            model: "gpt-6.3-astra".to_string(),
            reasoning_effort: "ultra".to_string(),
            raw_finding_count: 2,
            status: pb::AuditRunStatus::Completed as i32,
            started_at: Some(now_ts),
            finished_at: Some(later_ts),
            updated_at: Some(later_ts),
            ..Default::default()
        },
        pb::ReviewAuditRun {
            id: 4,
            audit_id: "aud_1".to_string(),
            reviewer: "agy".to_string(),
            node_key: "agy:correctness-security".to_string(),
            node_kind: "specialist".to_string(),
            label: "Correctness & Security".to_string(),
            model: "gemini-helium-high".to_string(),
            assigned_skills: vec!["code-security".to_string()],
            stage_message: "Checking lock order".to_string(),
            status: pb::AuditRunStatus::Running as i32,
            started_at: Some(now_ts),
            updated_at: Some(later_ts),
            ..Default::default()
        },
        pb::ReviewAuditRun {
            id: 5,
            audit_id: "aud_1".to_string(),
            reviewer: "agy".to_string(),
            node_key: "agy:infra-ops".to_string(),
            node_kind: "specialist".to_string(),
            label: "Infra & Ops".to_string(),
            skip_reason: "no infra files changed".to_string(),
            status: pb::AuditRunStatus::Skipped as i32,
            updated_at: Some(later_ts),
            ..Default::default()
        },
        pb::ReviewAuditRun {
            id: 6,
            audit_id: "aud_1".to_string(),
            reviewer: "agy".to_string(),
            node_key: "synthesizer".to_string(),
            node_kind: "synthesizer".to_string(),
            label: "Synthesizer".to_string(),
            model: "gemini-helium-medium".to_string(),
            status: pb::AuditRunStatus::Queued as i32,
            updated_at: Some(later_ts),
            ..Default::default()
        },
    ];

    {
        let mut guard = h.server.state.lock().expect("lock state");
        let detail = guard.detail_by_id.get_mut("rev_1").expect("rev_1");
        let audit_detail = detail.latest_audit.as_mut().expect("latest_audit");
        audit_detail.runs = initial_runs.clone();
        if let Some(audit) = audit_detail.audit.as_mut() {
            audit.revision = 2;
            audit.status = pb::AuditStatus::Reviewing as i32;
            audit.graph_edges = edges.clone();
        }
    }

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
    pump_until(visual_cx, "graph stream rev_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.review_detail.as_ref().is_some_and(|d| {
                let v = d.read(cx);
                v.detail.is_some() && v.stream_had_initial_state
            })
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Graph, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx
            .debug_bounds("graph-node-agy:correctness-security")
            .is_some()
    );

    let mut updated_runs = initial_runs;
    updated_runs[3].status = pb::AuditRunStatus::Completed as i32;
    updated_runs[3].raw_finding_count = 1;
    updated_runs[3].finished_at = Some(later_ts);
    updated_runs[5].status = pb::AuditRunStatus::Completed as i32;
    updated_runs[5].started_at = Some(now_ts);
    updated_runs[5].finished_at = Some(later_ts);

    let updated_audit = pb::ReviewAuditDetail {
        audit: Some(pb::ReviewAudit {
            id: "aud_1".to_string(),
            review_id: "rev_1".to_string(),
            revision: 2,
            mode: pb::AuditMode::Full as i32,
            status: pb::AuditStatus::AwaitingTriage as i32,
            graph_edges: edges,
            created_at: Some(now_ts),
            updated_at: Some(later_ts),
            ..Default::default()
        }),
        runs: updated_runs,
        findings: Vec::new(),
        workflow_url: String::new(),
    };
    h.server.emit_event(pb::ReviewEvent {
        event: "audit.updated".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        audit_id: "aud_1".to_string(),
        audit_status: "awaiting_triage".to_string(),
        audit_detail: Some(updated_audit),
        ..Default::default()
    });

    pump_until(visual_cx, "graph stream audit updated", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.detail
                .as_ref()
                .and_then(|d| view.revision_audit(d))
                .is_some_and(|a| {
                    a.runs.iter().any(|r| {
                        r.node_key == "agy:correctness-security"
                            && r.status == pb::AuditRunStatus::Completed
                    }) && a.runs.iter().any(|r| {
                        r.node_key == "synthesizer" && r.status == pb::AuditRunStatus::Completed
                    })
                })
        })
    });
    draw_frames(visual_cx, 2);
    assert!(visual_cx.debug_bounds("graph-node-synthesizer").is_some());
}

#[gpui::test]
fn review_graph_node_click_filters_findings_including_agreed_and_restores_on_back(
    cx: &mut TestAppContext,
) {
    let (h, visual_cx) = open_connected_shell(cx);
    let now_ts = prost_types::Timestamp {
        seconds: 1_796_000_000,
        nanos: 0,
    };
    {
        let mut guard = h.server.state.lock().expect("lock state");
        let detail = guard.detail_by_id.get_mut("rev_1").expect("rev_1");
        let audit_detail = detail.latest_audit.as_mut().expect("latest_audit");
        audit_detail.runs = vec![
            pb::ReviewAuditRun {
                id: 21,
                audit_id: "aud_1".to_string(),
                reviewer: "codex".to_string(),
                node_key: "codex:full".to_string(),
                node_kind: "reviewer".to_string(),
                label: "Codex Full".to_string(),
                raw_finding_count: 2,
                status: pb::AuditRunStatus::Completed as i32,
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 22,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "agy:correctness-security".to_string(),
                node_kind: "specialist".to_string(),
                label: "Correctness & Security".to_string(),
                raw_finding_count: 1,
                status: pb::AuditRunStatus::Completed as i32,
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 23,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "agy:infra-ops".to_string(),
                node_kind: "specialist".to_string(),
                label: "Infra & Ops".to_string(),
                raw_finding_count: 0,
                status: pb::AuditRunStatus::Completed as i32,
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 24,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "agy:standards-simplification".to_string(),
                node_kind: "specialist".to_string(),
                label: "Standards & Simplification".to_string(),
                raw_finding_count: 0,
                status: pb::AuditRunStatus::Completed as i32,
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 25,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "agy:tests-verification".to_string(),
                node_kind: "specialist".to_string(),
                label: "Tests & Verification".to_string(),
                raw_finding_count: 0,
                status: pb::AuditRunStatus::Completed as i32,
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 26,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "synthesizer".to_string(),
                node_kind: "synthesizer".to_string(),
                label: "Synthesizer".to_string(),
                raw_finding_count: 0,
                status: pb::AuditRunStatus::Completed as i32,
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
        ];
        audit_detail.findings = vec![
            pb::ReviewFinding {
                id: 101,
                audit_id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                reviewer: "codex".to_string(),
                node_key: "codex:full".to_string(),
                found_by_nodes: vec![
                    "agy:correctness-security".to_string(),
                    "codex:full".to_string(),
                ],
                anchor_verified: Some(true),
                severity: pb::FindingSeverity::High as i32,
                category: pb::FindingCategory::Bug as i32,
                file_path: "src/lib.rs".to_string(),
                side: pb::CommentSide::After as i32,
                start_line: 3,
                end_line: 3,
                title: "Agreed finding".to_string(),
                body_md: "Both reviewers flagged this path.".to_string(),
                triage_status: pb::FindingTriageStatus::Confirmed as i32,
                ..Default::default()
            },
            pb::ReviewFinding {
                id: 102,
                audit_id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                reviewer: "codex".to_string(),
                node_key: "codex:full".to_string(),
                found_by_nodes: vec!["codex:full".to_string()],
                anchor_verified: Some(false),
                severity: pb::FindingSeverity::Low as i32,
                category: pb::FindingCategory::Standards as i32,
                file_path: "src/api.rs".to_string(),
                side: pb::CommentSide::After as i32,
                start_line: 1,
                end_line: 1,
                title: "Codex only finding".to_string(),
                body_md: "Only codex reported this item.".to_string(),
                triage_status: pb::FindingTriageStatus::Pending as i32,
                ..Default::default()
            },
        ];
        if let Some(audit) = audit_detail.audit.as_mut() {
            audit.revision = 2;
            audit.status = pb::AuditStatus::AwaitingHuman as i32;
            audit.graph_edges = vec![
                pb::ReviewGraphEdge {
                    from_node: "codex:full".to_string(),
                    to_node: "agy:correctness-security".to_string(),
                    label: "edge".to_string(),
                    style: String::new(),
                },
                pb::ReviewGraphEdge {
                    from_node: "codex:full".to_string(),
                    to_node: "agy:infra-ops".to_string(),
                    label: "edge".to_string(),
                    style: String::new(),
                },
                pb::ReviewGraphEdge {
                    from_node: "codex:full".to_string(),
                    to_node: "agy:standards-simplification".to_string(),
                    label: "edge".to_string(),
                    style: String::new(),
                },
                pb::ReviewGraphEdge {
                    from_node: "codex:full".to_string(),
                    to_node: "agy:tests-verification".to_string(),
                    label: "edge".to_string(),
                    style: String::new(),
                },
                pb::ReviewGraphEdge {
                    from_node: "agy:correctness-security".to_string(),
                    to_node: "synthesizer".to_string(),
                    label: "edge".to_string(),
                    style: String::new(),
                },
                pb::ReviewGraphEdge {
                    from_node: "agy:infra-ops".to_string(),
                    to_node: "synthesizer".to_string(),
                    label: "edge".to_string(),
                    style: String::new(),
                },
                pb::ReviewGraphEdge {
                    from_node: "agy:standards-simplification".to_string(),
                    to_node: "synthesizer".to_string(),
                    label: "edge".to_string(),
                    style: String::new(),
                },
                pb::ReviewGraphEdge {
                    from_node: "agy:tests-verification".to_string(),
                    to_node: "synthesizer".to_string(),
                    label: "edge".to_string(),
                    style: String::new(),
                },
            ];
        }
    }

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
    pump_until(visual_cx, "filter rev_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    visual_cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(560.)));
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Graph, window, cx);
        });
    });
    draw_frames(visual_cx, 2);

    visual_cx.read_entity(&detail_entity, |view, _| {
        view.graph_scroll_handle
            .set_offset(gpui::point(gpui::px(0.), gpui::px(-24.)));
        view.graph_canvas_scroll_handle
            .set_offset(gpui::point(gpui::px(-40.), gpui::px(0.)));
    });
    draw_frames(visual_cx, 2);
    let (saved_vertical_offset, saved_canvas_offset) =
        visual_cx.read_entity(&detail_entity, |view, _| {
            (
                view.graph_scroll_handle.offset(),
                view.graph_canvas_scroll_handle.offset(),
            )
        });
    assert!(
        saved_vertical_offset.y < gpui::px(0.),
        "expected nonzero vertical graph scroll offset, got {saved_vertical_offset:?}"
    );
    assert!(
        saved_canvas_offset.x < gpui::px(0.),
        "expected nonzero horizontal graph scroll offset, got {saved_canvas_offset:?}"
    );
    let node_bounds = visual_cx
        .debug_bounds("graph-node-agy:correctness-security")
        .expect("specialist node rendered");
    visual_cx.simulate_click(node_bounds.center(), gpui::Modifiers::default());
    draw_frames(visual_cx, 2);

    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Findings);
        assert_eq!(
            view.findings_node_filter.as_deref(),
            Some("agy:correctness-security")
        );
        // Mutate persistent graph scroll handles so Back restoration is actually verified.
        view.graph_scroll_handle
            .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        view.graph_canvas_scroll_handle
            .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        assert_eq!(
            view.graph_scroll_handle.offset(),
            gpui::point(gpui::px(0.), gpui::px(0.))
        );
        assert_eq!(
            view.graph_canvas_scroll_handle.offset(),
            gpui::point(gpui::px(0.), gpui::px(0.))
        );
    });
    assert!(visual_cx.debug_bounds("finding-card-101").is_some());
    assert!(visual_cx.debug_bounds("finding-card-102").is_none());
    assert!(visual_cx.debug_bounds("fix-queue-summary").is_some());

    // Jumping from Changes via the rendered gutter marker and inline button clears the node filter and restores it on Back.
    visual_cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(760.)));
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Changes, window, cx);
            view.select_file_by_path("src/api.rs", window, cx);
        });
    });
    pump_until(visual_cx, "src/api.rs loaded in Changes", || {
        visual_cx.read_entity(&detail_entity, |view, cx| {
            view.selected_file_path.as_deref() == Some("src/api.rs")
                && view
                    .diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path() == "src/api.rs")
        })
    });
    draw_frames(visual_cx, 2);
    let gutter_bounds = visual_cx
        .debug_bounds("gutter-finding-102")
        .expect("gutter finding marker rendered on src/api.rs");
    visual_cx.simulate_click(gutter_bounds.center(), gpui::Modifiers::default());
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Findings);
        assert_eq!(view.findings_node_filter, None);
    });
    assert!(visual_cx.debug_bounds("finding-card-101").is_some());
    assert!(visual_cx.debug_bounds("finding-card-102").is_some());

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.go_back(window, cx));
            assert_eq!(view.active_tab, ReviewTab::Changes);
            assert_eq!(
                view.findings_node_filter.as_deref(),
                Some("agy:correctness-security")
            );
        });
    });
    draw_frames(visual_cx, 2);
    let inline_btn_bounds = visual_cx
        .debug_bounds("inline-finding-tab-102")
        .expect("inline Inspect in Findings button rendered on src/api.rs");
    visual_cx.simulate_click(inline_btn_bounds.center(), gpui::Modifiers::default());
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Findings);
        assert_eq!(view.findings_node_filter, None);
    });
    assert!(visual_cx.debug_bounds("finding-card-101").is_some());
    assert!(visual_cx.debug_bounds("finding-card-102").is_some());

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.go_back(window, cx));
            assert_eq!(view.active_tab, ReviewTab::Changes);
            assert_eq!(
                view.findings_node_filter.as_deref(),
                Some("agy:correctness-security")
            );
            assert!(view.go_back(window, cx));
            assert_eq!(view.active_tab, ReviewTab::Findings);
        });
    });
    visual_cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(560.)));
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.go_back(window, cx));
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Graph);
        assert_eq!(view.graph_scroll_handle.offset(), saved_vertical_offset);
        assert_eq!(
            view.graph_canvas_scroll_handle.offset(),
            saved_canvas_offset
        );
    });
}

#[gpui::test]
fn review_graph_retry_targets_node_key_and_excludes_gate_and_planner(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    let now_ts = prost_types::Timestamp {
        seconds: 1_796_000_000,
        nanos: 0,
    };
    {
        let mut guard = h.server.state.lock().expect("lock state");
        let detail = guard.detail_by_id.get_mut("rev_1").expect("rev_1");
        let audit_detail = detail.latest_audit.as_mut().expect("latest_audit");
        audit_detail.runs = vec![
            pb::ReviewAuditRun {
                id: 31,
                audit_id: "aud_1".to_string(),
                reviewer: "gate".to_string(),
                node_key: "gate".to_string(),
                node_kind: "gate".to_string(),
                label: "Stage 0 Gate".to_string(),
                status: pb::AuditRunStatus::Failed as i32,
                error_message: "gate failed".to_string(),
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 32,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "planner".to_string(),
                node_kind: "planner".to_string(),
                label: "Planner".to_string(),
                status: pb::AuditRunStatus::Failed as i32,
                error_message: "planner failed".to_string(),
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 33,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "agy:correctness-security".to_string(),
                node_kind: "specialist".to_string(),
                label: "Correctness & Security".to_string(),
                status: pb::AuditRunStatus::Failed as i32,
                error_message: "specialist failed".to_string(),
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 34,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "synthesizer".to_string(),
                node_kind: "synthesizer".to_string(),
                label: "Synthesizer".to_string(),
                status: pb::AuditRunStatus::Failed as i32,
                error_message: "synthesizer failed".to_string(),
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
        ];
        if let Some(audit) = audit_detail.audit.as_mut() {
            audit.revision = 2;
            audit.status = pb::AuditStatus::Failed as i32;
        }
    }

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
    pump_until(visual_cx, "retry guard rev_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Graph, window, cx);
        });
    });
    draw_frames(visual_cx, 2);

    assert!(visual_cx.debug_bounds("graph-retry-run-gate").is_none());
    assert!(visual_cx.debug_bounds("graph-retry-run-planner").is_none());
    assert!(
        visual_cx
            .debug_bounds("graph-retry-run-agy:correctness-security")
            .is_some()
    );
    let synth_retry_bounds = visual_cx
        .debug_bounds("graph-retry-run-synthesizer")
        .expect("synthesizer retry button rendered");
    visual_cx.simulate_click(synth_retry_bounds.center(), gpui::Modifiers::default());

    pump_until(visual_cx, "synthesizer retried", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.busy
                && view
                    .detail
                    .as_ref()
                    .and_then(|d| d.latest_audit.as_ref())
                    .is_some_and(|a| {
                        a.runs.iter().any(|r| {
                            r.node_key == "synthesizer" && r.status == pb::AuditRunStatus::Completed
                        })
                    })
        })
    });
    let guard = h.server.state.lock().expect("lock state");
    assert_eq!(guard.retry_run_calls, vec!["synthesizer".to_string()]);
}

#[gpui::test]
fn review_graph_legacy_empty_edges_audit_renders_cleanly(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    {
        let mut guard = h.server.state.lock().expect("lock state");
        let detail = guard.detail_by_id.get_mut("rev_1").expect("rev_1");
        let audit_detail = detail.latest_audit.as_mut().expect("latest_audit");
        audit_detail.runs = vec![pb::ReviewAuditRun {
            id: 41,
            audit_id: "aud_1".to_string(),
            reviewer: "codex".to_string(),
            status: pb::AuditRunStatus::Completed as i32,
            ..Default::default()
        }];
        audit_detail.findings = vec![pb::ReviewFinding {
            id: 201,
            audit_id: "aud_1".to_string(),
            review_id: "rev_1".to_string(),
            revision: 2,
            reviewer: "codex".to_string(),
            anchor_verified: None,
            severity: pb::FindingSeverity::Medium as i32,
            category: pb::FindingCategory::Bug as i32,
            title: "Legacy finding".to_string(),
            body_md: "Pre-039 finding without graph fields.".to_string(),
            triage_status: pb::FindingTriageStatus::Confirmed as i32,
            ..Default::default()
        }];
        if let Some(audit) = audit_detail.audit.as_mut() {
            audit.revision = 2;
            audit.graph_edges.clear();
            audit.status = pb::AuditStatus::AwaitingHuman as i32;
        }
    }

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
    pump_until(visual_cx, "legacy rev_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Graph, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    assert!(visual_cx.debug_bounds("graph-node-codex").is_some());

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Findings, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    assert!(visual_cx.debug_bounds("finding-card-201").is_some());
}

#[gpui::test]
fn review_graph_elapsed_ticker_starts_dedups_ticks_and_cancels(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    let now_ts = prost_types::Timestamp {
        seconds: 1_796_000_000,
        nanos: 0,
    };
    let make_audit = |status: pb::AuditRunStatus, stage_message: &str| {
        let audit_status = if status == pb::AuditRunStatus::Running {
            pb::AuditStatus::Reviewing
        } else {
            pb::AuditStatus::AwaitingTriage
        };
        pb::ReviewAuditDetail {
            audit: Some(pb::ReviewAudit {
                id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                mode: pb::AuditMode::Full as i32,
                status: audit_status as i32,
                graph_edges: vec![pb::ReviewGraphEdge {
                    from_node: "gate".to_string(),
                    to_node: "agy:correctness-security".to_string(),
                    label: "run".to_string(),
                    style: String::new(),
                }],
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            }),
            runs: vec![
                pb::ReviewAuditRun {
                    id: 41,
                    audit_id: "aud_1".to_string(),
                    reviewer: "gate".to_string(),
                    node_key: "gate".to_string(),
                    node_kind: "gate".to_string(),
                    label: "Gate".to_string(),
                    status: pb::AuditRunStatus::Completed as i32,
                    started_at: Some(now_ts),
                    finished_at: Some(now_ts),
                    updated_at: Some(now_ts),
                    ..Default::default()
                },
                pb::ReviewAuditRun {
                    id: 42,
                    audit_id: "aud_1".to_string(),
                    reviewer: "agy".to_string(),
                    node_key: "agy:correctness-security".to_string(),
                    node_kind: "specialist".to_string(),
                    label: "Correctness & Security".to_string(),
                    status: status as i32,
                    stage_message: stage_message.to_string(),
                    started_at: Some(now_ts),
                    finished_at: (status != pb::AuditRunStatus::Running).then_some(now_ts),
                    updated_at: Some(now_ts),
                    ..Default::default()
                },
            ],
            findings: Vec::new(),
            workflow_url: String::new(),
        }
    };
    {
        let mut guard = h.server.state.lock().expect("lock state");
        let detail = guard.detail_by_id.get_mut("rev_1").expect("rev_1");
        detail.latest_audit = Some(make_audit(pb::AuditRunStatus::Running, "Initial stage"));
    }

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
    pump_until(visual_cx, "ticker rev_1 loaded with stream", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.review_detail.as_ref().is_some_and(|d| {
                let v = d.read(cx);
                v.detail.is_some() && v.stream_had_initial_state
            })
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    let notify_count = Rc::new(std::cell::Cell::new(0usize));
    let notify_count_cb = Rc::clone(&notify_count);
    let _obs = visual_cx.update(|_, cx| {
        cx.observe(&detail_entity, move |_, _| {
            notify_count_cb.set(notify_count_cb.get() + 1);
        })
    });

    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Changes);
        assert!(view.graph_elapsed_tick_task.is_none());
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Graph, window, cx);
            assert!(view.graph_elapsed_tick_task.is_some());
        });
    });
    visual_cx.run_until_parked();

    // Advance halfway through the 1s deadline, deliver a distinct running audit.updated,
    // wait until it lands, and verify the original timer still fires after the remaining 500ms.
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(500));
    visual_cx.run_until_parked();
    let updated_running = make_audit(pb::AuditRunStatus::Running, "Halfway stage");
    h.server.emit_event(pb::ReviewEvent {
        event: "audit.updated".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        audit_id: "aud_1".to_string(),
        audit_status: "running".to_string(),
        audit_detail: Some(updated_running),
        ..Default::default()
    });
    pump_until(visual_cx, "halfway stage update applied", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.detail
                .as_ref()
                .and_then(|d| view.revision_audit(d))
                .is_some_and(|a| {
                    a.runs.iter().any(|r| {
                        r.node_key == "agy:correctness-security"
                            && r.stage_message == "Halfway stage"
                    })
                })
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert!(view.graph_elapsed_tick_task.is_some());
    });

    let count_before_tick = notify_count.get();
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(500));
    visual_cx.run_until_parked();
    assert!(
        notify_count.get() > count_before_tick,
        "expected original elapsed ticker deadline to notify 500ms after mid-interval update"
    );

    // Leaving Graph via set_tab cancels immediately.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Changes, window, cx);
            assert!(view.graph_elapsed_tick_task.is_none());
            view.set_tab(ReviewTab::Graph, window, cx);
            assert!(view.graph_elapsed_tick_task.is_some());
        });
    });

    // Leaving Graph via prepare_file_jump cancels immediately without waiting for the next tick.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.jump_to_file_line(None, "src/lib.rs", DiffSide::Modified, 3, window, cx);
            assert_eq!(view.active_tab, ReviewTab::Changes);
            assert!(view.graph_elapsed_tick_task.is_none());
            view.set_tab(ReviewTab::Graph, window, cx);
            assert!(view.graph_elapsed_tick_task.is_some());
        });
    });

    // Completing the last Running node cancels the ticker when the update lands.
    h.server.emit_event(pb::ReviewEvent {
        event: "audit.updated".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        audit_id: "aud_1".to_string(),
        audit_status: "awaiting_triage".to_string(),
        audit_detail: Some(make_audit(pb::AuditRunStatus::Completed, "Done")),
        ..Default::default()
    });
    pump_until(visual_cx, "running node completed", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            view.graph_elapsed_tick_task.is_none()
        })
    });
}

#[gpui::test]
fn review_cross_revision_back_preserves_findings_node_filter(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    let now_ts = prost_types::Timestamp {
        seconds: 1_796_000_000,
        nanos: 0,
    };
    {
        let mut guard = h.server.state.lock().expect("lock state");
        let detail = guard.detail_by_id.get_mut("rev_1").expect("rev_1");
        let audit_detail = detail.latest_audit.as_mut().expect("latest_audit");
        audit_detail.runs = vec![
            pb::ReviewAuditRun {
                id: 51,
                audit_id: "aud_1".to_string(),
                reviewer: "codex".to_string(),
                node_key: "codex:full".to_string(),
                node_kind: "reviewer".to_string(),
                label: "Codex Full".to_string(),
                status: pb::AuditRunStatus::Completed as i32,
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
            pb::ReviewAuditRun {
                id: 52,
                audit_id: "aud_1".to_string(),
                reviewer: "agy".to_string(),
                node_key: "agy:infra-ops".to_string(),
                node_kind: "specialist".to_string(),
                label: "Infra & Ops".to_string(),
                status: pb::AuditRunStatus::Completed as i32,
                started_at: Some(now_ts),
                finished_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            },
        ];
        if let Some(audit) = audit_detail.audit.as_mut() {
            audit.revision = 2;
        }
    }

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
    pump_until(visual_cx, "cross-rev filter rev_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Findings, window, cx);
            view.set_findings_node_filter(Some("agy:infra-ops".to_string()), cx);
            assert_eq!(view.findings_node_filter.as_deref(), Some("agy:infra-ops"));
            view.select_revision(1, window, cx);
        });
    });
    pump_until(visual_cx, "switched to rev 1", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.viewed_revision == 1
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.findings_node_filter, None);
    });

    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            assert!(view.go_back(window, cx));
        });
    });
    pump_until(visual_cx, "restored rev 2 from Back", || {
        visual_cx.read_entity(&detail_entity, |view, _| {
            !view.loading && view.viewed_revision == 2
        })
    });
    visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Findings);
        assert_eq!(view.findings_node_filter.as_deref(), Some("agy:infra-ops"));
    });
}

#[gpui::test]
fn review_diff_observer_gates_on_changes_tab(cx: &mut TestAppContext) {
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
    pump_until(visual_cx, "review rev_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .review_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let detail_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.review_detail.clone())
        .expect("detail entity");
    let diff_state = visual_cx.read_entity(&detail_entity, |view, _| {
        assert_eq!(view.active_tab, ReviewTab::Changes);
        view.diff_state.clone()
    });

    let notify_count = Rc::new(std::cell::Cell::new(0usize));
    let notify_ref = Rc::clone(&notify_count);
    let _obs = visual_cx.update(|_, cx| {
        cx.observe(&detail_entity, move |_, _| {
            notify_ref.set(notify_ref.get() + 1);
        })
    });

    // Active Changes tab notifies immediately before drawing frames.
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        diff_state.update(cx, |s, cx| s.set_context_lines(Some(5), cx));
    });
    assert!(
        notify_count.get() > before,
        "ReviewDetailView diff_obs must notify immediately on Changes tab"
    );

    // Inactive Overview tab does not trigger full view re-render.
    visual_cx.update(|window, cx| {
        detail_entity.update(cx, |view, cx| {
            view.set_tab(ReviewTab::Overview, window, cx);
        });
    });
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        diff_state.update(cx, |s, cx| s.set_context_lines(Some(8), cx));
    });
    assert_eq!(
        notify_count.get(),
        before,
        "ReviewDetailView diff_obs must not notify on Overview tab"
    );
}
