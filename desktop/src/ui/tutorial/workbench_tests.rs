use std::cell::RefCell;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui::{AppContext as _, Entity, SystemNotificationResponse, TestAppContext};
use gpui_component::Root;
use gpui_component::WindowExt as _;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::codec::CompressionEncoding;
use tonic::codegen::BoxStream;
use tonic::{Request, Response, Status};

use crate::api::{ConnectionConfig, ConnectionState, GrpcClient};
use crate::pb;
use crate::pb::ops_service_server::{OpsService, OpsServiceServer};
use crate::pb::review_service_server::{ReviewService, ReviewServiceServer};
use crate::pb::tutorial_service_server::{TutorialService, TutorialServiceServer};
use crate::pb::workspace_service_server::{WorkspaceService, WorkspaceServiceServer};
use crate::state::{AppRoute, DesktopSettings};
use crate::test_support::{draw_frames, pump_until};
use crate::theme::{ThemePreference, apply_theme, register_bundled_fonts};
use crate::ui::code_diff::{DiffLineRange, DiffSide};
use crate::ui::{AppShell, NextTutorialStep, PrevTutorialStep, bind_keys};

use super::detail::{
    ExplorerKey, StepFileCacheKey, TutorialDiffCheckpointTarget, TutorialResizeTarget,
    WatchStreamState,
};
use super::{
    TutorialCodeMode, TutorialSelection, TutorialStatusFilter, TutorialsInboxEvent,
    tutorial_notification_tag,
};

const VALID_TOKEN: &str = "krakozhia-tutorial-test-token";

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
struct StepFilesCall {
    tutorial_id: String,
    step_index: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StepCompletedCall {
    tutorial_id: String,
    step_index: i32,
    completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ArchiveCall {
    tutorial_id: String,
    step_index: Option<i32>,
}

struct HeldStepFilesFetch {
    step_index: i32,
    gate: tokio::sync::oneshot::Receiver<()>,
}

struct MockState {
    workspace_snapshot: pb::WorkspaceSnapshot,
    workspace_subscribers: Vec<mpsc::UnboundedSender<Result<pb::WatchWorkspaceResponse, Status>>>,
    next_workspace_seq: u64,
    reviews: HashMap<String, pb::GetReviewResponse>,
    review_files: HashMap<i64, pb::ReviewFile>,
    summaries: Vec<pb::TutorialSummary>,
    detail_by_id: HashMap<String, pb::GetTutorialResponse>,
    step_files: HashMap<StepFileCacheKey, Vec<pb::TutorialFile>>,
    next_comment_id: i64,
    list_requests: Vec<pb::ListTutorialsRequest>,
    step_files_calls: Vec<StepFilesCall>,
    step_completed_calls: Vec<StepCompletedCall>,
    created_comments: Vec<pb::CreateTutorialCommentRequest>,
    retry_calls: Vec<String>,
    cancel_calls: Vec<String>,
    archive_calls: Vec<ArchiveCall>,
    archive_chunks: Vec<Vec<u8>>,
    hold_step_files: Option<HeldStepFilesFetch>,
    in_flight_held_step_files: usize,
}

fn make_tut1_detail(now_ts: prost_types::Timestamp) -> pb::GetTutorialResponse {
    let tut1 = pb::Tutorial {
        id: "tut_1".to_string(),
        review_id: Some("rev_1".to_string()),
        project: "krakozhia".to_string(),
        title: "Learn GPUI Desktop Architecture".to_string(),
        subtitle: "Streaming gRPC walkthrough".to_string(),
        language: "rust".to_string(),
        focus_prompt: "Focus on live gRPC streaming and step navigation".to_string(),
        status: pb::TutorialStatus::Ready as i32,
        status_message: "Ready to read".to_string(),
        error_message: String::new(),
        overview_md: "## Overview\nUnderstand live workspace projection and step caching."
            .to_string(),
        scope: Some(pb::TutorialScope {
            included: vec![pb::TutorialScopeItem {
                title: "Desktop Streaming Client".to_string(),
                summary: "Core gRPC step and event handling".to_string(),
                files: vec!["src/tut.rs".to_string(), "src/step2.rs".to_string()],
            }],
            omitted: vec![pb::TutorialOmittedItem {
                title: "Legacy Bridge Adapter".to_string(),
                reason: "Unchanged legacy fallback retained only in the PR.".to_string(),
                review_file_path: "src/omitted.rs".to_string(),
                review_start_line: 7,
                review_end_line: 9,
                snippet: "pub fn legacy_line_7() -> i32 { 7 }".to_string(),
            }],
        }),
        diagram: Some(pb::ReviewDiagram {
            title: "Tutorial Streaming Flow".to_string(),
            subtitle: "Overview to Lazy Step Files".to_string(),
            direction: "LR".to_string(),
            groups: vec![pb::ReviewDiagramGroup {
                id: "core".to_string(),
                title: "Core".to_string(),
                tone: "blue".to_string(),
            }],
            nodes: vec![
                pb::ReviewDiagramNode {
                    id: "stream".to_string(),
                    group: "core".to_string(),
                    label: "Event Stream".to_string(),
                    detail: "src/tut.rs:4".to_string(),
                    role: "io".to_string(),
                    references: vec![pb::CodeReference {
                        file_path: "src/tut.rs".to_string(),
                        symbol: "watch_step".to_string(),
                        start_line: 4,
                        end_line: 5,
                        snippet: "let mode = next_mode();".to_string(),
                    }],
                },
                pb::ReviewDiagramNode {
                    id: "legacy".to_string(),
                    group: "core".to_string(),
                    label: "Legacy Fallback".to_string(),
                    detail: "src/omitted.rs:7".to_string(),
                    role: "adapter".to_string(),
                    references: vec![pb::CodeReference {
                        file_path: "src/omitted.rs".to_string(),
                        symbol: "legacy_line_7".to_string(),
                        start_line: 7,
                        end_line: 7,
                        snippet: String::new(),
                    }],
                },
            ],
            edges: vec![pb::ReviewDiagramEdge {
                from: "stream".to_string(),
                to: "legacy".to_string(),
                label: "falls back".to_string(),
                style: "dashed".to_string(),
            }],
        }),
        sources: vec![pb::TutorialSourceGroup {
            group: "Design Specs".to_string(),
            links: vec![pb::TutorialSourceLink {
                title: "Learn the PR Design".to_string(),
                url: "https://kb.example/docs/learn-pr".to_string(),
                note: "Primary desktop spec".to_string(),
            }],
        }],
        source_agent: "claude".to_string(),
        source_conversation_id: "conv-1".to_string(),
        worker_id: "worker-alpha".to_string(),
        claim_token: String::new(),
        heartbeat_at: Some(now_ts),
        created_at: Some(now_ts),
        updated_at: Some(now_ts),
    };

    let step1 = pb::TutorialStep {
        id: 11,
        tutorial_id: "tut_1".to_string(),
        step_index: 1,
        title: "Stream Client".to_string(),
        summary_md: "Subscribe to live tutorial events with reconnect backoff.".to_string(),
        commit_sha: "abc1234deadbeef".to_string(),
        completed: false,
        visuals: vec![
            pb::TutorialVisual {
                kind: pb::TutorialVisualKind::Comparison as i32,
                title: "Push vs Poll".to_string(),
                subtitle: "gRPC streaming trade-offs".to_string(),
                diagram: None,
                cards: vec![
                    pb::TutorialComparisonCard {
                        title: "WatchTutorialEvents".to_string(),
                        tone: "green".to_string(),
                        summary: "Immediate UI deltas".to_string(),
                        points: vec!["Preserves open drafts".to_string()],
                    },
                    pb::TutorialComparisonCard {
                        title: "Full Polling".to_string(),
                        tone: "amber".to_string(),
                        summary: "Higher server load".to_string(),
                        points: vec!["Drops local scroll state".to_string()],
                    },
                ],
                explorer: None,
            },
            pb::TutorialVisual {
                kind: pb::TutorialVisualKind::Explorer as i32,
                title: "Code Mode Explorer".to_string(),
                subtitle: "Interactive mode picker".to_string(),
                diagram: None,
                cards: Vec::new(),
                explorer: Some(pb::TutorialExplorer {
                    mode: pb::TutorialExplorerMode::Layout as i32,
                    prompt: "Select a reading mode preset".to_string(),
                    items: vec![
                        pb::TutorialExplorerItem {
                            id: "guided".to_string(),
                            label: "Guided".to_string(),
                            meta: "Annotated excerpts".to_string(),
                            tone: "blue".to_string(),
                            detail_md: "Shows focused line slices and callouts.".to_string(),
                            steps: vec!["Open step 1".to_string()],
                        },
                        pb::TutorialExplorerItem {
                            id: "diff".to_string(),
                            label: "Diff".to_string(),
                            meta: "Unified or Split".to_string(),
                            tone: "green".to_string(),
                            detail_md: "Compares before and after lines.".to_string(),
                            steps: vec!["Switch to Diff mode".to_string()],
                        },
                    ],
                }),
            },
        ],
        sections: vec![pb::TutorialSection {
            id: "sec-stream".to_string(),
            title: "Bounded reconnect loop".to_string(),
            file_path: "src/tut.rs".to_string(),
            start_line: 2,
            end_line: 6,
            intro_md: "Start reading from the excerpt range.".to_string(),
            after_md: "Notice backoff clamps cleanly.".to_string(),
            hint_md: "Inspect `next_mode()` at line 4.".to_string(),
            command: "cargo test --offline".to_string(),
            callouts: vec![pb::TutorialCallout {
                kind: pb::TutorialCalloutKind::BreaksIfSkipped as i32,
                title: "Keep generation guard".to_string(),
                body_md: "Stale async completions corrupt state if unchecked.".to_string(),
            }],
        }],
        checks: vec![pb::TutorialCheck {
            command: "cargo test --offline".to_string(),
            passed: true,
            output_excerpt: "89 passed".to_string(),
        }],
        created_at: Some(now_ts),
    };

    let step2 = pb::TutorialStep {
        id: 12,
        tutorial_id: "tut_1".to_string(),
        step_index: 2,
        title: "Diff Builder".to_string(),
        summary_md: "Construct bounded line excerpts cleanly.".to_string(),
        commit_sha: "def5678cafebabe".to_string(),
        completed: false,
        visuals: Vec::new(),
        sections: vec![pb::TutorialSection {
            id: "sec-diff".to_string(),
            title: "Excerpt slice".to_string(),
            file_path: "src/step2.rs".to_string(),
            start_line: 1,
            end_line: 5,
            intro_md: "Excerpt starts at line 1.".to_string(),
            after_md: String::new(),
            hint_md: String::new(),
            command: String::new(),
            callouts: Vec::new(),
        }],
        checks: Vec::new(),
        created_at: Some(now_ts),
    };

    pb::GetTutorialResponse {
        url: "https://kb.example/tutorials/tut_1".to_string(),
        worker_online: true,
        tutorial: Some(tut1),
        steps: vec![step1, step2],
        files: Vec::new(),
        files_meta: vec![
            pb::TutorialFileMeta {
                id: 1001,
                tutorial_id: "tut_1".to_string(),
                step_index: 1,
                path: "src/tut.rs".to_string(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 2,
                deleted_lines: 1,
            },
            pb::TutorialFileMeta {
                id: 1002,
                tutorial_id: "tut_1".to_string(),
                step_index: 2,
                path: "src/step2.rs".to_string(),
                change_type: pb::FileChangeType::Added as i32,
                language: "rust".to_string(),
                added_lines: 6,
                deleted_lines: 0,
            },
        ],
        notes: vec![
            pb::TutorialNote {
                id: 201,
                tutorial_id: "tut_1".to_string(),
                step_index: 1,
                file_path: "src/tut.rs".to_string(),
                start_line: 4,
                end_line: 5,
                order_index: 0,
                category: pb::TutorialNoteCategory::SkipRisk as i32,
                body_md: "Critical invariant: never skip retry jitter.".to_string(),
                references: Vec::new(),
                created_at: Some(now_ts),
            },
            pb::TutorialNote {
                id: 202,
                tutorial_id: "tut_1".to_string(),
                step_index: 1,
                file_path: "src/tut.rs".to_string(),
                start_line: 2,
                end_line: 3,
                order_index: 1,
                category: pb::TutorialNoteCategory::Why as i32,
                body_md: "Why: prevents unbounded memory growth.".to_string(),
                references: Vec::new(),
                created_at: Some(now_ts),
            },
        ],
        comments: vec![
            pb::TutorialCommentThread {
                root: Some(pb::TutorialComment {
                    id: 300,
                    tutorial_id: "tut_1".to_string(),
                    step_index: 0,
                    parent_id: None,
                    file_path: String::new(),
                    side: pb::CommentSide::General as i32,
                    start_line: 0,
                    end_line: 0,
                    code_snippet: String::new(),
                    author: pb::CommentAuthor::Human as i32,
                    body: "Initial overview scope question".to_string(),
                    status: pb::CommentStatus::Open as i32,
                    references: Vec::new(),
                    created_at: Some(now_ts),
                    updated_at: Some(now_ts),
                }),
                replies: Vec::new(),
            },
            pb::TutorialCommentThread {
                root: Some(pb::TutorialComment {
                    id: 301,
                    tutorial_id: "tut_1".to_string(),
                    step_index: 1,
                    parent_id: None,
                    file_path: "src/tut.rs".to_string(),
                    side: pb::CommentSide::File as i32,
                    start_line: 4,
                    end_line: 5,
                    code_snippet: "    let mode = next_mode();".to_string(),
                    author: pb::CommentAuthor::Human as i32,
                    body: "Why compute next_mode here?".to_string(),
                    status: pb::CommentStatus::Open as i32,
                    references: Vec::new(),
                    created_at: Some(now_ts),
                    updated_at: Some(now_ts),
                }),
                replies: Vec::new(),
            },
        ],
    }
}

impl MockState {
    fn fixture() -> Self {
        let now_ts = prost_types::Timestamp {
            seconds: 1_768_478_100,
            nanos: 0,
        };
        let earlier_ts = prost_types::Timestamp {
            seconds: 1_768_478_050,
            nanos: 0,
        };
        let oldest_ts = prost_types::Timestamp {
            seconds: 1_768_478_010,
            nanos: 0,
        };

        let tut1_detail = make_tut1_detail(now_ts);
        let tut1 = tut1_detail.tutorial.clone().expect("tut1 record");

        let tut2 = pb::Tutorial {
            id: "tut_2".to_string(),
            review_id: None,
            project: "infra".to_string(),
            title: "Kubernetes Sync Controller".to_string(),
            subtitle: "Operator reconciliation".to_string(),
            language: "go".to_string(),
            status: pb::TutorialStatus::Generating as i32,
            status_message: "Generating step 1".to_string(),
            created_at: Some(earlier_ts),
            updated_at: Some(earlier_ts),
            ..Default::default()
        };

        let tut3 = pb::Tutorial {
            id: "tut_3".to_string(),
            review_id: None,
            project: "krakozhia".to_string(),
            title: "Failed Archive Pipeline".to_string(),
            subtitle: "Recovery test".to_string(),
            language: "rust".to_string(),
            status: pb::TutorialStatus::Failed as i32,
            status_message: "Generation failed".to_string(),
            error_message: "Worker timed out".to_string(),
            created_at: Some(oldest_ts),
            updated_at: Some(oldest_ts),
            ..Default::default()
        };

        let summaries = vec![
            pb::TutorialSummary {
                url: "https://kb.example/tutorials/tut_1".to_string(),
                tutorial: Some(tut1),
                step_count: 2,
                completed_step_count: 0,
                open_comment_count: 2,
            },
            pb::TutorialSummary {
                url: "https://kb.example/tutorials/tut_2".to_string(),
                tutorial: Some(tut2.clone()),
                step_count: 1,
                completed_step_count: 0,
                open_comment_count: 0,
            },
            pb::TutorialSummary {
                url: "https://kb.example/tutorials/tut_3".to_string(),
                tutorial: Some(tut3.clone()),
                step_count: 1,
                completed_step_count: 0,
                open_comment_count: 0,
            },
        ];

        let tut2_detail = pb::GetTutorialResponse {
            url: "https://kb.example/tutorials/tut_2".to_string(),
            worker_online: false,
            tutorial: Some(tut2),
            steps: vec![pb::TutorialStep {
                id: 21,
                tutorial_id: "tut_2".to_string(),
                step_index: 1,
                title: "Initial Sync".to_string(),
                summary_md: "Pending step generation.".to_string(),
                commit_sha: "111aaaa".to_string(),
                completed: false,
                visuals: Vec::new(),
                sections: Vec::new(),
                checks: Vec::new(),
                created_at: Some(earlier_ts),
            }],
            files: Vec::new(),
            files_meta: Vec::new(),
            notes: Vec::new(),
            comments: Vec::new(),
        };

        let tut3_detail = pb::GetTutorialResponse {
            url: "https://kb.example/tutorials/tut_3".to_string(),
            worker_online: false,
            tutorial: Some(tut3),
            steps: Vec::new(),
            files: Vec::new(),
            files_meta: Vec::new(),
            notes: Vec::new(),
            comments: Vec::new(),
        };

        let mut detail_by_id = HashMap::new();
        detail_by_id.insert("tut_1".to_string(), tut1_detail);
        detail_by_id.insert("tut_2".to_string(), tut2_detail);
        detail_by_id.insert("tut_3".to_string(), tut3_detail);

        let tut1_before = (1..=10)
            .map(|n| format!("// old line {n}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let tut1_after = [
            "pub fn watch_step() {",
            "    let attempts = 3;",
            "    let cap = 10;",
            "    let mode = next_mode();",
            "    apply_mode(mode, attempts, cap);",
            "}",
            "pub fn helper_a() {}",
            "pub fn helper_b() {}",
            "pub fn helper_c() {}",
            "pub fn helper_d() {}",
        ]
        .join("\n")
            + "\n";
        let tut1_unified = [
            "--- a/src/tut.rs",
            "+++ b/src/tut.rs",
            "@@ -1,5 +1,6 @@",
            "-// old line 1",
            "+pub fn watch_step() {",
            "+    let attempts = 3;",
            "+    let cap = 10;",
            "+    let mode = next_mode();",
            "+    apply_mode(mode, attempts, cap);",
            "+}",
        ]
        .join("\n")
            + "\n";

        let step2_after = [
            "pub fn build_slice() -> usize {",
            "    let start = 1;",
            "    let end = 5;",
            "    end - start + 1",
            "}",
            "// tail",
        ]
        .join("\n")
            + "\n";
        let step2_unified = [
            "--- /dev/null",
            "+++ b/src/step2.rs",
            "@@ -0,0 +1,6 @@",
            "+pub fn build_slice() -> usize {",
            "+    let start = 1;",
            "+    let end = 5;",
            "+    end - start + 1",
            "+}",
            "+// tail",
        ]
        .join("\n")
            + "\n";

        let mut step_files = HashMap::new();
        step_files.insert(
            StepFileCacheKey {
                tutorial_id: "tut_1".to_string(),
                step_index: 1,
            },
            vec![pb::TutorialFile {
                id: 1001,
                tutorial_id: "tut_1".to_string(),
                step_index: 1,
                path: "src/tut.rs".to_string(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 6,
                deleted_lines: 1,
                before_content: tut1_before.clone(),
                after_content: tut1_after.clone(),
                unified_diff: tut1_unified,
            }],
        );
        step_files.insert(
            StepFileCacheKey {
                tutorial_id: "tut_1".to_string(),
                step_index: 2,
            },
            vec![pb::TutorialFile {
                id: 1002,
                tutorial_id: "tut_1".to_string(),
                step_index: 2,
                path: "src/step2.rs".to_string(),
                change_type: pb::FileChangeType::Added as i32,
                language: "rust".to_string(),
                added_lines: 6,
                deleted_lines: 0,
                before_content: String::new(),
                after_content: step2_after,
                unified_diff: step2_unified,
            }],
        );

        let rev1 = pb::Review {
            id: "rev_1".to_string(),
            project: "krakozhia".to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            title: "GPUI Learn the PR Review".to_string(),
            branch: "feat/desktop-tutorials".to_string(),
            base_ref: "main".to_string(),
            base_sha: "0001111".to_string(),
            design_doc_id: String::new(),
            status: pb::ReviewStatus::Open as i32,
            current_revision: 1,
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };
        let omitted_after = (1..=12)
            .map(|n| format!("pub fn legacy_line_{n}() -> i32 {{ {n} }}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let mut review_files = HashMap::new();
        review_files.insert(
            901,
            pb::ReviewFile {
                id: 901,
                review_id: "rev_1".to_string(),
                revision: 1,
                path: "src/tut.rs".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 6,
                deleted_lines: 1,
                before_content: tut1_before,
                after_content: tut1_after,
                before_sha: "b901".to_string(),
                after_sha: "a901".to_string(),
                unified_diff: String::new(),
                omitted_reason: String::new(),
                viewed: false,
            },
        );
        review_files.insert(
            902,
            pb::ReviewFile {
                id: 902,
                review_id: "rev_1".to_string(),
                revision: 1,
                path: "src/omitted.rs".to_string(),
                old_path: String::new(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 1,
                deleted_lines: 1,
                before_content: "// legacy\n".to_string(),
                after_content: omitted_after,
                before_sha: "b902".to_string(),
                after_sha: "a902".to_string(),
                unified_diff: String::new(),
                omitted_reason: String::new(),
                viewed: false,
            },
        );

        let rev1_resp = pb::GetReviewResponse {
            url: "https://kb.example/reviews/rev_1".to_string(),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online: false,
            review: Some(rev1),
            design_doc: None,
            revisions: vec![pb::ReviewRevisionInfo {
                revision: 1,
                head_sha: "abc1234".to_string(),
                step_summary_md: "Initial".to_string(),
                status: pb::RevisionStatus::Ready as i32,
                source_agent: "main".to_string(),
                created_at: Some(now_ts),
            }],
            revision: Some(pb::ReviewRevision {
                review_id: "rev_1".to_string(),
                revision: 1,
                base_sha: String::new(),
                head_sha: "abc1234".to_string(),
                summary_md: "Includes omitted legacy adapter".to_string(),
                step_summary_md: String::new(),
                tests: Vec::new(),
                reading_order: vec!["src/tut.rs".to_string(), "src/omitted.rs".to_string()],
                diagram: None,
                diagram_mermaid: String::new(),
                guidance_from_revision: 0,
                snapshot_origin: pb::SnapshotOrigin::Unspecified as i32,
                status: pb::RevisionStatus::Ready as i32,
                source_agent: "main".to_string(),
                created_at: Some(now_ts),
            }),
            files: Vec::new(),
            files_meta: vec![
                pb::ReviewFileMeta {
                    id: 901,
                    review_id: "rev_1".to_string(),
                    revision: 1,
                    path: "src/tut.rs".to_string(),
                    old_path: String::new(),
                    change_type: pb::FileChangeType::Modified as i32,
                    language: "rust".to_string(),
                    added_lines: 6,
                    deleted_lines: 1,
                    before_sha: "b901".to_string(),
                    after_sha: "a901".to_string(),
                    omitted_reason: String::new(),
                    viewed: false,
                },
                pb::ReviewFileMeta {
                    id: 902,
                    review_id: "rev_1".to_string(),
                    revision: 1,
                    path: "src/omitted.rs".to_string(),
                    old_path: String::new(),
                    change_type: pb::FileChangeType::Modified as i32,
                    language: "rust".to_string(),
                    added_lines: 1,
                    deleted_lines: 1,
                    before_sha: "b902".to_string(),
                    after_sha: "a902".to_string(),
                    omitted_reason: String::new(),
                    viewed: false,
                },
            ],
            compare_files_meta: Vec::new(),
            why_notes: Vec::new(),
            comments: Vec::new(),
            latest_audit: None,
        };
        let mut reviews = HashMap::new();
        reviews.insert("rev_1".to_string(), rev1_resp);

        let workspace_snapshot = pb::WorkspaceSnapshot {
            seq: 1,
            health: Some(pb::WorkspaceHealth {
                version: "0.9.0-test".to_string(),
                public_url: "https://kb.example".to_string(),
                temporal_ui_url: "https://temporal.example".to_string(),
                inference_enabled: true,
                github_sync_enabled: true,
                temporal_enabled: true,
                database_status: "ok".to_string(),
                inference_status: "ok".to_string(),
                active_review_agents: 0,
                online_tutorial_workers: 1,
                sampled_at: Some(now_ts),
                ..Default::default()
            }),
            stats: Some(pb::StoreStats {
                documents: 12,
                notes: 8,
                learnings: 4,
                reviews: 1,
                benchmarks: 1,
                resources: 2,
                ..Default::default()
            }),
            reviews: Vec::new(),
            candidate_learnings: Vec::new(),
            tutorials: summaries[..2].to_vec(),
            projects: vec![
                pb::WorkspaceProjectSummary {
                    project: "krakozhia".to_string(),
                    documents: 10,
                    notes: 5,
                    active_learnings: 3,
                    candidate_learnings: 0,
                    open_reviews: 1,
                    active_tutorials: 1,
                    active_jobs: 0,
                    failed_jobs: 0,
                    benchmarks: 1,
                    last_updated_at: Some(now_ts),
                    ..Default::default()
                },
                pb::WorkspaceProjectSummary {
                    project: "infra".to_string(),
                    documents: 2,
                    notes: 3,
                    active_learnings: 1,
                    candidate_learnings: 0,
                    open_reviews: 0,
                    active_tutorials: 1,
                    active_jobs: 0,
                    failed_jobs: 0,
                    benchmarks: 0,
                    last_updated_at: Some(earlier_ts),
                    ..Default::default()
                },
            ],
            jobs: Some(pb::WorkspaceJobsSnapshot::default()),
            recent_activity: Vec::new(),
        };

        Self {
            workspace_snapshot,
            workspace_subscribers: Vec::new(),
            next_workspace_seq: 2,
            reviews,
            review_files,
            summaries,
            detail_by_id,
            step_files,
            next_comment_id: 400,
            list_requests: Vec::new(),
            step_files_calls: Vec::new(),
            step_completed_calls: Vec::new(),
            created_comments: Vec::new(),
            retry_calls: Vec::new(),
            cancel_calls: Vec::new(),
            archive_calls: Vec::new(),
            archive_chunks: vec![
                b"\x1f\x8b\x08\x00archive-part-1-".to_vec(),
                b"archive-part-2-payload".to_vec(),
            ],
            hold_step_files: None,
            in_flight_held_step_files: 0,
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
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            let _ = tx.send(Ok(pb::WatchJobsResponse::default())).await;
            tokio::select! {
                _ = tx.closed() => {}
                _ = shutdown.wait_for(|&stopped| stopped) => {}
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }
}

struct MockWorkspace {
    state: Arc<Mutex<MockState>>,
    shutdown: watch::Receiver<bool>,
}

#[tonic::async_trait]
impl WorkspaceService for MockWorkspace {
    async fn watch_workspace(
        &self,
        request: Request<pb::WatchWorkspaceRequest>,
    ) -> Result<Response<BoxStream<pb::WatchWorkspaceResponse>>, Status> {
        require_bearer(&request)?;
        let (push_tx, mut push_rx) = mpsc::unbounded_channel();
        {
            let mut guard = self.state.lock().expect("lock state");
            let snapshot = guard.workspace_snapshot.clone();
            let _ = push_tx.send(Ok(pb::WatchWorkspaceResponse {
                payload: Some(pb::watch_workspace_response::Payload::Snapshot(snapshot)),
            }));
            guard.workspace_subscribers.push(push_tx);
        }

        let (stream_tx, stream_rx) = mpsc::channel(32);
        let mut shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            while !*shutdown.borrow() {
                tokio::select! {
                    msg = push_rx.recv() => {
                        let Some(frame) = msg else { break; };
                        if stream_tx.send(frame).await.is_err() {
                            break;
                        }
                    }
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(stream_rx))))
    }
}

struct MockReview {
    state: Arc<Mutex<MockState>>,
    shutdown: watch::Receiver<bool>,
}

#[tonic::async_trait]
impl ReviewService for MockReview {
    async fn get_review(
        &self,
        request: Request<pb::GetReviewRequest>,
    ) -> Result<Response<pb::GetReviewResponse>, Status> {
        require_bearer(&request)?;
        let review_id = request.into_inner().review_id;
        let guard = self.state.lock().expect("lock state");
        guard
            .reviews
            .get(&review_id)
            .cloned()
            .map(Response::new)
            .ok_or_else(|| Status::not_found("review not found"))
    }

    async fn get_review_file(
        &self,
        request: Request<pb::GetReviewFileRequest>,
    ) -> Result<Response<pb::GetReviewFileResponse>, Status> {
        require_bearer(&request)?;
        let file_id = request.into_inner().file_id;
        let guard = self.state.lock().expect("lock state");
        let file = guard
            .review_files
            .get(&file_id)
            .cloned()
            .ok_or_else(|| Status::not_found("review file not found"))?;
        Ok(Response::new(pb::GetReviewFileResponse {
            file: Some(file),
        }))
    }

    async fn watch_review_events(
        &self,
        request: Request<pb::WatchReviewEventsRequest>,
    ) -> Result<Response<BoxStream<pb::WatchReviewEventsResponse>>, Status> {
        require_bearer(&request)?;
        let review_id = request.into_inner().review_id;
        let mut shutdown = self.shutdown.clone();
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            let init = pb::WatchReviewEventsResponse {
                payload: Some(pb::watch_review_events_response::Payload::InitialState(
                    pb::ReviewInitialState {
                        review_id,
                        review_status: pb::ReviewStatus::Open as i32,
                        current_revision: 1,
                        agent_status: pb::AgentPresenceStatus::Offline as i32,
                        watchers: 0,
                        replying_comment_id: 0,
                    },
                )),
            };
            let _ = tx.send(Ok(init)).await;
            tokio::select! {
                _ = tx.closed() => {}
                _ = shutdown.wait_for(|&stopped| stopped) => {}
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }
}

struct MockTutorial {
    state: Arc<Mutex<MockState>>,
    event_tx: broadcast::Sender<pb::WatchTutorialEventsResponse>,
    shutdown: watch::Receiver<bool>,
}

#[tonic::async_trait]
impl TutorialService for MockTutorial {
    async fn list_tutorials(
        &self,
        request: Request<pb::ListTutorialsRequest>,
    ) -> Result<Response<pb::ListTutorialsResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.list_requests.push(req.clone());
        let rows = guard
            .summaries
            .iter()
            .filter(|summary| {
                let Some(tut) = &summary.tutorial else {
                    return false;
                };
                if !req.project.is_empty() && tut.project != req.project {
                    return false;
                }
                if req.all_statuses {
                    return true;
                }
                if req.status != pb::TutorialStatus::Unspecified as i32 {
                    return tut.status == req.status;
                }
                true
            })
            .cloned()
            .collect();
        Ok(Response::new(pb::ListTutorialsResponse { tutorials: rows }))
    }

    async fn get_tutorial(
        &self,
        request: Request<pb::GetTutorialRequest>,
    ) -> Result<Response<pb::GetTutorialResponse>, Status> {
        require_bearer(&request)?;
        let tutorial_id = request.into_inner().tutorial_id;
        let guard = self.state.lock().expect("lock state");
        guard
            .detail_by_id
            .get(&tutorial_id)
            .cloned()
            .map(Response::new)
            .ok_or_else(|| Status::not_found("tutorial not found"))
    }

    async fn get_tutorial_step_files(
        &self,
        request: Request<pb::GetTutorialStepFilesRequest>,
    ) -> Result<Response<pb::GetTutorialStepFilesResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let (hold, files) = {
            let mut guard = self.state.lock().expect("lock state");
            guard.step_files_calls.push(StepFilesCall {
                tutorial_id: req.tutorial_id.clone(),
                step_index: req.step_index,
            });
            let key = StepFileCacheKey {
                tutorial_id: req.tutorial_id.clone(),
                step_index: req.step_index,
            };
            let files = guard.step_files.get(&key).cloned().unwrap_or_default();
            let hold = if guard
                .hold_step_files
                .as_ref()
                .is_some_and(|h| h.step_index == req.step_index)
            {
                guard.in_flight_held_step_files += 1;
                guard.hold_step_files.take().map(|h| h.gate)
            } else {
                None
            };
            (hold, files)
        };
        if let Some(rx) = hold {
            let _ = rx.await;
            let mut guard = self.state.lock().expect("lock state");
            guard.in_flight_held_step_files = guard.in_flight_held_step_files.saturating_sub(1);
        }
        Ok(Response::new(pb::GetTutorialStepFilesResponse {
            tutorial_id: req.tutorial_id,
            step_index: req.step_index,
            files,
        }))
    }

    async fn set_tutorial_step_completed(
        &self,
        request: Request<pb::SetTutorialStepCompletedRequest>,
    ) -> Result<Response<pb::SetTutorialStepCompletedResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.step_completed_calls.push(StepCompletedCall {
            tutorial_id: req.tutorial_id.clone(),
            step_index: req.step_index,
            completed: req.completed,
        });
        let detail = guard
            .detail_by_id
            .get_mut(&req.tutorial_id)
            .ok_or_else(|| Status::not_found("tutorial not found"))?;
        let step = detail
            .steps
            .iter_mut()
            .find(|s| s.step_index == req.step_index)
            .ok_or_else(|| Status::not_found("step not found"))?;
        step.completed = req.completed;
        Ok(Response::new(pb::SetTutorialStepCompletedResponse {
            step: Some(step.clone()),
        }))
    }

    async fn retry_tutorial(
        &self,
        request: Request<pb::RetryTutorialRequest>,
    ) -> Result<Response<pb::RetryTutorialResponse>, Status> {
        require_bearer(&request)?;
        let tutorial_id = request.into_inner().tutorial_id;
        let mut guard = self.state.lock().expect("lock state");
        guard.retry_calls.push(tutorial_id.clone());
        let detail = guard
            .detail_by_id
            .get_mut(&tutorial_id)
            .ok_or_else(|| Status::not_found("tutorial not found"))?;
        let tut = detail
            .tutorial
            .as_mut()
            .ok_or_else(|| Status::not_found("tutorial record missing"))?;
        tut.status = pb::TutorialStatus::Requested as i32;
        tut.status_message = "Requeued".to_string();
        tut.error_message.clear();
        Ok(Response::new(pb::RetryTutorialResponse {
            tutorial: Some(tut.clone()),
        }))
    }

    async fn cancel_tutorial(
        &self,
        request: Request<pb::CancelTutorialRequest>,
    ) -> Result<Response<pb::CancelTutorialResponse>, Status> {
        require_bearer(&request)?;
        let tutorial_id = request.into_inner().tutorial_id;
        let mut guard = self.state.lock().expect("lock state");
        guard.cancel_calls.push(tutorial_id.clone());
        let detail = guard
            .detail_by_id
            .get_mut(&tutorial_id)
            .ok_or_else(|| Status::not_found("tutorial not found"))?;
        let tut = detail
            .tutorial
            .as_mut()
            .ok_or_else(|| Status::not_found("tutorial record missing"))?;
        tut.status = pb::TutorialStatus::Cancelled as i32;
        tut.status_message = "Cancelled by reader".to_string();
        Ok(Response::new(pb::CancelTutorialResponse {
            tutorial: Some(tut.clone()),
        }))
    }

    async fn delete_tutorial(
        &self,
        request: Request<pb::DeleteTutorialRequest>,
    ) -> Result<Response<pb::DeleteTutorialResponse>, Status> {
        require_bearer(&request)?;
        let tutorial_id = request.into_inner().tutorial_id;
        let mut guard = self.state.lock().expect("lock state");
        guard.detail_by_id.remove(&tutorial_id);
        guard
            .summaries
            .retain(|s| s.tutorial.as_ref().is_none_or(|t| t.id != tutorial_id));
        Ok(Response::new(pb::DeleteTutorialResponse {
            deleted: tutorial_id,
        }))
    }

    async fn create_tutorial_comment(
        &self,
        request: Request<pb::CreateTutorialCommentRequest>,
    ) -> Result<Response<pb::CreateTutorialCommentResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        let id = guard.next_comment_id;
        guard.next_comment_id += 1;
        guard.created_comments.push(req.clone());
        let comment = pb::TutorialComment {
            id,
            tutorial_id: req.tutorial_id,
            step_index: req.step_index,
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
        Ok(Response::new(pb::CreateTutorialCommentResponse {
            comment: Some(comment),
        }))
    }

    async fn update_tutorial_comment_status(
        &self,
        request: Request<pb::UpdateTutorialCommentStatusRequest>,
    ) -> Result<Response<pb::UpdateTutorialCommentStatusResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let guard = self.state.lock().expect("lock state");
        let detail = guard
            .detail_by_id
            .get(&req.tutorial_id)
            .ok_or_else(|| Status::not_found("tutorial not found"))?;
        let mut comment = detail
            .comments
            .iter()
            .filter_map(|t| t.root.as_ref())
            .find(|c| c.id == req.comment_id)
            .cloned()
            .ok_or_else(|| Status::not_found("comment not found"))?;
        comment.status = req.status;
        Ok(Response::new(pb::UpdateTutorialCommentStatusResponse {
            comment: Some(comment),
        }))
    }

    async fn download_tutorial_archive(
        &self,
        request: Request<pb::DownloadTutorialArchiveRequest>,
    ) -> Result<Response<BoxStream<pb::DownloadTutorialArchiveResponse>>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let chunks = {
            let mut guard = self.state.lock().expect("lock state");
            guard.archive_calls.push(ArchiveCall {
                tutorial_id: req.tutorial_id.clone(),
                step_index: req.step_index,
            });
            guard.archive_chunks.clone()
        };
        let total_bytes: usize = chunks.iter().map(Vec::len).sum();
        let (tx, rx) = mpsc::channel(8);
        tokio::spawn(async move {
            for (idx, data) in chunks.into_iter().enumerate() {
                let filename = if idx == 0 {
                    "learn-gpui-desktop-architecture.tar.gz".to_string()
                } else {
                    String::new()
                };
                if tx
                    .send(Ok(pb::DownloadTutorialArchiveResponse {
                        filename,
                        data,
                        total_bytes: total_bytes as i64,
                    }))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn watch_tutorial_events(
        &self,
        request: Request<pb::WatchTutorialEventsRequest>,
    ) -> Result<Response<BoxStream<pb::WatchTutorialEventsResponse>>, Status> {
        require_bearer(&request)?;
        let tutorial_id = request.into_inner().tutorial_id;
        let status = {
            let guard = self.state.lock().expect("lock state");
            guard
                .detail_by_id
                .get(&tutorial_id)
                .and_then(|d| d.tutorial.as_ref())
                .map_or(pb::TutorialStatus::Ready as i32, |t| t.status)
        };
        let mut rx_bcast = self.event_tx.subscribe();
        let mut shutdown = self.shutdown.clone();
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            let init = pb::WatchTutorialEventsResponse {
                payload: Some(pb::watch_tutorial_events_response::Payload::InitialState(
                    pb::TutorialInitialState {
                        tutorial_id: tutorial_id.clone(),
                        status,
                        worker_status: pb::WorkerPresenceStatus::Online as i32,
                        workers: 1,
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
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }
}

struct MockTutorialServer {
    grpc_url: String,
    state: Arc<Mutex<MockState>>,
    event_tx: broadcast::Sender<pb::WatchTutorialEventsResponse>,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockTutorialServer {
    fn start() -> Self {
        let state = Arc::new(Mutex::new(MockState::fixture()));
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
                .expect("build mock tutorial server runtime");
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

                let ws_svc = WorkspaceServiceServer::new(MockWorkspace {
                    state: Arc::clone(&srv_state),
                    shutdown: shutdown_rx.clone(),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let rev_svc = ReviewServiceServer::new(MockReview {
                    state: Arc::clone(&srv_state),
                    shutdown: shutdown_rx.clone(),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let tut_svc = TutorialServiceServer::new(MockTutorial {
                    state: srv_state,
                    event_tx: srv_events,
                    shutdown: shutdown_rx.clone(),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let mut server_shutdown = shutdown_rx;
                tonic::transport::Server::builder()
                    .add_service(ops_svc)
                    .add_service(ws_svc)
                    .add_service(rev_svc)
                    .add_service(tut_svc)
                    .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                        let _ = server_shutdown.wait_for(|&stopped| stopped).await;
                    })
                    .await
                    .expect("serve mock tutorial grpc");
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

    fn emit_tutorial_event(&self, ev: pb::TutorialEvent) {
        let _ = self.event_tx.send(pb::WatchTutorialEventsResponse {
            payload: Some(pb::watch_tutorial_events_response::Payload::Event(ev)),
        });
    }

    fn push_tutorial_upsert(&self, summary: pb::TutorialSummary) {
        let mut guard = self.state.lock().expect("lock state");
        let seq = guard.next_workspace_seq;
        guard.next_workspace_seq += 1;
        let frame = pb::WatchWorkspaceResponse {
            payload: Some(pb::watch_workspace_response::Payload::Delta(
                pb::WorkspaceDelta {
                    seq,
                    change: Some(pb::workspace_delta::Change::TutorialUpserted(summary)),
                },
            )),
        };
        guard
            .workspace_subscribers
            .retain(|tx| tx.send(Ok(frame.clone())).is_ok());
    }
}

impl Drop for MockTutorialServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct TutorialHarness {
    server: MockTutorialServer,
    shell: Entity<AppShell>,
    _dir: tempfile::TempDir,
}

fn open_connected_shell(
    cx: &mut TestAppContext,
) -> (TutorialHarness, &mut gpui::VisualTestContext) {
    cx.executor().allow_parking();
    let server = MockTutorialServer::start();
    let dir = tempfile::tempdir().expect("create tempdir");
    let settings_path = dir.path().join("settings.json");
    let (_url_tx, url_rx) = async_channel::unbounded();

    cx.update(|cx| {
        cx.set_app_identity("me.rustatian.krakozhia.desktop", "Krakozhia");
        register_bundled_fonts(cx).expect("register bundled fonts");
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
    pump_until(visual_cx, "shell connected with workspace snapshot", || {
        visual_cx.read_entity(&shell, |this, cx| {
            matches!(this.connection_state(), ConnectionState::Connected(_))
                && this.workspace_store.read(cx).state.has_snapshot
        })
    });

    (
        TutorialHarness {
            server,
            shell,
            _dir: dir,
        },
        visual_cx,
    )
}

#[gpui::test]
fn tutorial_workbench_inbox_live_projection_filters_fallback_and_open(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    let initial_list_calls = h.server.state.lock().expect("lock").list_requests.len();

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Tutorials, window, cx)
        });
    });
    pump_until(visual_cx, "inbox projected live active tutorials", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            let inbox = shell.tutorials_inbox.read(cx);
            !inbox.loading && inbox.tutorials.len() == 2
        })
    });
    draw_frames(visual_cx, 2);

    assert_eq!(
        h.server.state.lock().expect("lock").list_requests.len(),
        initial_list_calls,
        "Active view must project from WorkspaceStore without ListTutorials RPC"
    );

    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.tutorials_inbox.clone());
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(TutorialStatusFilter::Ready, cx);
    });
    assert_eq!(
        visual_cx.read_entity(&inbox_entity, |inbox, _| inbox.tutorials.len()),
        1
    );
    assert_eq!(
        visual_cx.read_entity(&inbox_entity, |inbox, _| inbox.tutorials[0]
            .tutorial
            .id
            .clone()),
        "tut_1"
    );

    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(TutorialStatusFilter::Generating, cx);
    });
    assert_eq!(
        visual_cx.read_entity(&inbox_entity, |inbox, _| inbox.tutorials.len()),
        1
    );
    assert_eq!(
        visual_cx.read_entity(&inbox_entity, |inbox, _| inbox.tutorials[0]
            .tutorial
            .id
            .clone()),
        "tut_2"
    );
    assert_eq!(
        h.server.state.lock().expect("lock").list_requests.len(),
        initial_list_calls,
        "Ready and Generating filters must project locally while snapshot is uncapped"
    );

    // Stream live TutorialUpserted delta into WorkspaceStore and verify Active projection updates immediately.
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(TutorialStatusFilter::Active, cx);
    });
    h.server.push_tutorial_upsert(pb::TutorialSummary {
        url: "https://kb.example/tutorials/tut_live".to_string(),
        tutorial: Some(pb::Tutorial {
            id: "tut_live".to_string(),
            project: "krakozhia".to_string(),
            title: "Live Delta Tutorial".to_string(),
            status: pb::TutorialStatus::Requested as i32,
            created_at: Some(prost_types::Timestamp {
                seconds: 1_768_478_200,
                nanos: 0,
            }),
            updated_at: Some(prost_types::Timestamp {
                seconds: 1_768_478_200,
                nanos: 0,
            }),
            ..Default::default()
        }),
        step_count: 0,
        completed_step_count: 0,
        open_comment_count: 0,
    });
    pump_until(
        visual_cx,
        "inbox received live WorkspaceDelta tutorial",
        || {
            visual_cx.read_entity(&inbox_entity, |inbox, _| {
                inbox.tutorials.len() == 3
                    && inbox.tutorials.iter().any(|t| t.tutorial.id == "tut_live")
            })
        },
    );
    assert_eq!(
        h.server.state.lock().expect("lock").list_requests.len(),
        initial_list_calls,
        "Live WorkspaceDelta updates should stay projection-only on Active"
    );

    // Project filter on Active projects locally from WorkspaceStore with zero extra RPCs.
    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.set_project_filter("krakozhia".to_string(), cx);
        });
    });
    assert_eq!(
        visual_cx.read_entity(&inbox_entity, |inbox, _| inbox.tutorials.len()),
        2
    );
    assert_eq!(
        h.server.state.lock().expect("lock").list_requests.len(),
        initial_list_calls
    );
    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.clear_project_filter(cx);
        });
    });

    // Terminal Failed filter falls back to ListTutorials RPC.
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(TutorialStatusFilter::Failed, cx);
    });
    pump_until(
        visual_cx,
        "Failed filter fell back to ListTutorials",
        || {
            visual_cx.read_entity(&inbox_entity, |inbox, _| {
                !inbox.loading
                    && inbox.tutorials.len() == 1
                    && inbox.tutorials[0].tutorial.id == "tut_3"
            })
        },
    );
    assert_eq!(
        h.server.state.lock().expect("lock").list_requests.len(),
        initial_list_calls + 1
    );
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .list_requests
            .last()
            .expect("failed request recorded")
            .status,
        pb::TutorialStatus::Failed as i32
    );

    // All filter falls back to ListTutorials(all_statuses = true), then project filter narrows to infra.
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.set_status_filter(TutorialStatusFilter::All, cx);
    });
    pump_until(visual_cx, "All filter loaded all tutorials", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading && inbox.tutorials.len() == 3
        })
    });
    let all_req = h
        .server
        .state
        .lock()
        .expect("lock")
        .list_requests
        .last()
        .cloned()
        .expect("all request recorded");
    assert!(all_req.all_statuses);

    visual_cx.update(|_, cx| {
        inbox_entity.update(cx, |inbox, cx| {
            inbox.set_project_filter("infra".to_string(), cx);
        });
    });
    pump_until(visual_cx, "project filter narrowed All view", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading
                && inbox.tutorials.len() == 1
                && inbox.tutorials[0].tutorial.id == "tut_2"
        })
    });

    // Adding a second project tag queries both projects and merges results cleanly.
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.add_project_filter("krakozhia".to_string(), cx);
    });
    pump_until(visual_cx, "multi-project filter merged All results", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.loading && inbox.selected_projects.len() == 2 && inbox.tutorials.len() == 3
        })
    });

    // Opening a tutorial emits OpenTutorial and navigates Shell to TutorialDetail.
    visual_cx.update_entity(&inbox_entity, |_, cx| {
        cx.emit(TutorialsInboxEvent::OpenTutorial {
            id: "tut_1".to_string(),
        });
    });
    pump_until(visual_cx, "opened tut_1 workbench", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.route()
                == &AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                }
                && shell
                    .tutorial_detail
                    .as_ref()
                    .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 2);
}

#[gpui::test]
fn tutorial_workbench_overview_jumps_omitted_pr_jump_sources_and_general_qa(
    cx: &mut TestAppContext,
) {
    let (h, visual_cx) = open_connected_shell(cx);

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 detail loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 2);

    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.selection(), TutorialSelection::Overview);
        let detail = tut.detail.as_ref().expect("detail loaded");
        assert_eq!(detail.tutorial.diagram.nodes.len(), 2);
        assert_eq!(detail.tutorial.scope.omitted.len(), 1);
        assert_eq!(detail.tutorial.sources.len(), 1);
        assert_eq!(detail.comments.len(), 2);
    });

    // Post a step-0 general question from Overview.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.overview_composer.update(cx, |input, cx| {
                input.set_value("Does overview cover retry backoff?", window, cx);
            });
            tut.submit_general_question(0, true, window, cx);
        });
    });
    pump_until(visual_cx, "step-0 general Q&A submitted", || {
        visual_cx.read_entity(&tut_entity, |tut, cx| {
            !tut.busy
                && tut.overview_composer.read(cx).value().is_empty()
                && tut.detail.as_ref().is_some_and(|d| d.comments.len() == 3)
        })
    });
    {
        let guard = h.server.state.lock().expect("lock");
        assert_eq!(guard.created_comments.len(), 1);
        assert_eq!(guard.created_comments[0].step_index, 0);
        assert_eq!(
            guard.created_comments[0].side,
            pb::CommentSide::General as i32
        );
        assert_eq!(guard.created_comments[0].file_path, "");
    }

    // Jump to an in-tutorial file from an Overview diagram reference.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.jump_to_file_and_line("src/tut.rs", 4, None, None, window, cx);
        });
    });
    pump_until(visual_cx, "in-tutorial code ref jumped to Step 1", || {
        visual_cx.read_entity(&tut_entity, |tut, _| {
            tut.selection() == TutorialSelection::Step(1)
                && tut.selected_file_path.as_deref() == Some("src/tut.rs")
                && tut.cached_step_files(1).is_some()
        })
    });
    draw_frames(visual_cx, 2);

    // Jump to an omitted production concern only present in the linked PR -> opens ReviewDetailView at target file.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.jump_to_file_and_line("src/omitted.rs", 7, None, None, window, cx);
        });
    });
    pump_until(
        visual_cx,
        "omitted item jumped into PR ReviewDetailView",
        || {
            visual_cx.read_entity(&h.shell, |shell, cx| {
                shell.route()
                    == &AppRoute::ReviewDetail {
                        id: "rev_1".to_string(),
                    }
                    && shell.review_detail.as_ref().is_some_and(|rev| {
                        let rev = rev.read(cx);
                        !rev.loading
                            && rev.detail.is_some()
                            && rev.selected_file_path.as_deref() == Some("src/omitted.rs")
                            && rev
                                .diff_state
                                .read(cx)
                                .files()
                                .iter()
                                .any(|f| f.path() == "src/omitted.rs")
                    })
            })
        },
    );
    draw_frames(visual_cx, 2);
}

#[gpui::test]
fn tutorial_workbench_step_lazy_lru_modes_build_mode_visuals_and_completion(
    cx: &mut TestAppContext,
) {
    let (h, visual_cx) = open_connected_shell(cx);

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded in workbench", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail");
    draw_frames(visual_cx, 2);

    // Focus root explicitly so `TutorialDetail && !Input` keybindings dispatch cleanly.
    visual_cx.update(|window, cx| {
        let focus = tut_entity.read(cx).focus_handle.clone();
        focus.focus(window, cx);
    });
    draw_frames(visual_cx, 1);

    // `n` moves Overview -> Step 1 and lazily fetches step 1 files once.
    visual_cx.simulate_keystrokes("n");
    pump_until(
        visual_cx,
        "Step 1 loaded via NextTutorialStep shortcut",
        || {
            visual_cx.read_entity(&tut_entity, |tut, _| {
                tut.selection() == TutorialSelection::Step(1) && tut.cached_step_files(1).is_some()
            })
        },
    );
    draw_frames(visual_cx, 2);
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .step_files_calls
            .iter()
            .filter(|c| c.tutorial_id == "tut_1" && c.step_index == 1)
            .count(),
        1
    );

    // `n` moves Step 1 -> Step 2 and lazily fetches step 2 files.
    visual_cx.simulate_keystrokes("n");
    pump_until(visual_cx, "Step 2 loaded via NextTutorialStep", || {
        visual_cx.read_entity(&tut_entity, |tut, _| {
            tut.selection() == TutorialSelection::Step(2) && tut.cached_step_files(2).is_some()
        })
    });
    draw_frames(visual_cx, 2);

    // `p` returns Step 2 -> Step 1 using BoundedLru cache without a second RPC.
    visual_cx.simulate_keystrokes("p");
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.selection(), TutorialSelection::Step(1));
        assert!(tut.cached_step_files(1).is_some());
    });
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock")
            .step_files_calls
            .iter()
            .filter(|c| c.tutorial_id == "tut_1" && c.step_index == 1)
            .count(),
        1,
        "Step 1 must hit BoundedLru cache on revisit"
    );

    // `2`, `3`, `1` keyboard bindings switch Diff -> Full -> Guided modes while `tut-detail-root` has focus.
    visual_cx.update(|window, cx| {
        let focus = tut_entity.read(cx).focus_handle.clone();
        focus.focus(window, cx);
    });
    draw_frames(visual_cx, 1);

    visual_cx.simulate_keystrokes("2");
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.code_mode(), TutorialCodeMode::Diff);
    });

    visual_cx.simulate_keystrokes("3");
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.code_mode(), TutorialCodeMode::Full);
    });

    visual_cx.simulate_keystrokes("1");
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.code_mode(), TutorialCodeMode::Guided);
    });

    // `b` toggles Build Mode, hiding code until revealed while keeping `skip_risk` notes visible.
    visual_cx.simulate_keystrokes("b");
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert!(tut.build_mode());
        assert!(!tut.revealed_steps.contains(&1));
        let detail = tut.detail.as_ref().expect("detail");
        assert!(
            detail
                .notes
                .iter()
                .any(|n| n.step_index == 1 && n.category == pb::TutorialNoteCategory::SkipRisk),
            "SkipRisk notes remain attached to the step while code is hidden in Build Mode"
        );
        assert_eq!(tut.selection(), TutorialSelection::Step(1));
    });

    // Focusing an Input/Textarea suppresses tutorial single-key shortcuts (`b`, `n`, `p`, `1..3`).
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.step_composer.update(cx, |input, cx| {
                input.focus(window, cx);
            });
        });
    });
    draw_frames(visual_cx, 1);
    visual_cx.simulate_keystrokes("b n");
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&tut_entity, |tut, cx| {
        assert!(
            tut.build_mode(),
            "`b` must not toggle Build Mode while typing in composer"
        );
        assert_eq!(
            tut.selection(),
            TutorialSelection::Step(1),
            "`n` must not advance step while typing in composer"
        );
        assert_eq!(tut.step_composer.read(cx).value(), "bn");
    });
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.step_composer
                .update(cx, |input, cx| input.set_value("", window, cx));
            tut.focus_handle.focus(window, cx);
        });
    });
    draw_frames(visual_cx, 1);

    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.toggle_step_revealed(1, window, cx);
            tut.select_explorer_item(
                ExplorerKey {
                    step_index: 1,
                    visual_index: 1,
                },
                1,
                cx,
            );
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.toggle_checks_drawer(window, cx);
            tut.toggle_step_completed(1, true, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    pump_until(visual_cx, "step 1 marked completed", || {
        visual_cx.read_entity(&tut_entity, |tut, _| {
            !tut.busy
                && tut.detail.as_ref().is_some_and(|d| {
                    d.steps
                        .iter()
                        .find(|s| s.step_index == 1)
                        .is_some_and(|s| s.completed)
                })
        })
    });
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert!(tut.revealed_steps.contains(&1));
        assert!(tut.checks_drawer_open);
        assert_eq!(
            tut.explorer_selection
                .get(&ExplorerKey {
                    step_index: 1,
                    visual_index: 1,
                })
                .copied(),
            Some(1)
        );
        assert_eq!(
            tut.detail
                .as_ref()
                .expect("detail")
                .steps
                .iter()
                .filter(|s| s.completed)
                .count(),
            1
        );
    });
    assert_eq!(
        h.server.state.lock().expect("lock").step_completed_calls,
        vec![StepCompletedCall {
            tutorial_id: "tut_1".to_string(),
            step_index: 1,
            completed: true,
        }]
    );

    // Also test PrevTutorialStep -> Overview and NextTutorialStep -> Step 1 actions directly.
    visual_cx.dispatch_action(PrevTutorialStep);
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.selection(), TutorialSelection::Overview);
    });
    visual_cx.dispatch_action(NextTutorialStep);
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.selection(), TutorialSelection::Step(1));
    });
}

#[gpui::test]
fn tutorial_workbench_live_events_preserve_drafts_guard_navigation_and_notifications(
    cx: &mut TestAppContext,
) {
    let (h, visual_cx) = open_connected_shell(cx);

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 detail and watch stream connected", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell.tutorial_detail.as_ref().is_some_and(|d| {
                let tut = d.read(cx);
                tut.detail.is_some() && tut.watch_stream_state == WatchStreamState::Connected
            })
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail");

    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
        });
    });
    pump_until(visual_cx, "step 1 files ready for inline composer", || {
        visual_cx.read_entity(&tut_entity, |tut, _| tut.cached_step_files(1).is_some())
    });

    // Populate unsent drafts in all four composer locations.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.overview_composer.update(cx, |input, cx| {
                input.set_value("unsent overview draft", window, cx);
            });
            tut.step_composer.update(cx, |input, cx| {
                input.set_value("unsent step draft", window, cx);
            });
            let range = DiffLineRange::new(
                gpui::SharedString::from("src/tut.rs"),
                DiffSide::Modified,
                4,
                4,
            );
            tut.open_inline_composer(1, &range, "step-1-sec-stream".to_string(), 2, 6, window, cx);
            if let Some(inline) = &tut.inline_composer {
                inline.input.update(cx, |input, cx| {
                    input.set_value("unsent inline draft", window, cx);
                });
            }
            tut.open_reply_composer(301, "tut-qa-step".to_string(), window, cx);
            if let Some(entry) = tut.reply_composers.get(&301) {
                entry.input.update(cx, |input, cx| {
                    input.set_value("unsent reply draft", window, cx);
                });
            }
        });
    });

    // Emit live gRPC WatchTutorialEvents deltas: presence, worker reply, comment resolve, status update.
    h.server.emit_tutorial_event(pb::TutorialEvent {
        event: "presence".to_string(),
        tutorial_id: "tut_1".to_string(),
        worker_status: pb::WorkerPresenceStatus::Replying as i32,
        workers: 1,
        replying_comment_id: 301,
        ..Default::default()
    });
    pump_until(visual_cx, "presence event updated worker status", || {
        visual_cx.read_entity(&tut_entity, |tut, _| {
            tut.worker_status == pb::WorkerPresenceStatus::Replying
                && tut.workers == 1
                && tut.replying_comment_id == 301
        })
    });
    h.server.emit_tutorial_event(pb::TutorialEvent {
        event: "comment.replied".to_string(),
        tutorial_id: "tut_1".to_string(),
        worker_status: pb::WorkerPresenceStatus::Online as i32,
        workers: 1,
        comment_status: pb::CommentStatus::Addressed as i32,
        comment: Some(pb::TutorialComment {
            id: 901,
            tutorial_id: "tut_1".to_string(),
            step_index: 1,
            parent_id: Some(301),
            file_path: "src/tut.rs".to_string(),
            side: pb::CommentSide::File as i32,
            start_line: 4,
            end_line: 5,
            author: pb::CommentAuthor::Agent as i32,
            body: "next_mode() reads the local code mode enum cleanly.".to_string(),
            status: pb::CommentStatus::Open as i32,
            ..Default::default()
        }),
        ..Default::default()
    });
    h.server.emit_tutorial_event(pb::TutorialEvent {
        event: "comment.status".to_string(),
        tutorial_id: "tut_1".to_string(),
        comment_status: pb::CommentStatus::Resolved as i32,
        comment: Some(pb::TutorialComment {
            id: 301,
            tutorial_id: "tut_1".to_string(),
            step_index: 1,
            status: pb::CommentStatus::Resolved as i32,
            ..Default::default()
        }),
        ..Default::default()
    });
    h.server.emit_tutorial_event(pb::TutorialEvent {
        event: "tutorial.status".to_string(),
        tutorial_id: "tut_1".to_string(),
        status: pb::TutorialStatus::Ready as i32,
        status_message: "Worker answered thread 301".to_string(),
        tutorial_summary: Some(pb::TutorialSummary {
            url: "https://kb.example/tutorials/tut_1".to_string(),
            tutorial: Some(pb::Tutorial {
                id: "tut_1".to_string(),
                status: pb::TutorialStatus::Ready as i32,
                status_message: "Worker answered thread 301".to_string(),
                ..Default::default()
            }),
            step_count: 2,
            completed_step_count: 0,
            open_comment_count: 1,
        }),
        ..Default::default()
    });

    pump_until(
        visual_cx,
        "all live WatchTutorialEvents deltas applied",
        || {
            visual_cx.read_entity(&tut_entity, |tut, _| {
                tut.detail.as_ref().is_some_and(|d| {
                    d.tutorial.status_message == "Worker answered thread 301"
                        && d.comments.iter().any(|t| {
                            t.root.id == 301
                                && t.root.status == pb::CommentStatus::Resolved
                                && t.replies.iter().any(|r| r.id == 901)
                        })
                })
            })
        },
    );

    // Verify every open composer draft stayed intact across live deltas.
    visual_cx.read_entity(&tut_entity, |tut, cx| {
        assert_eq!(
            tut.overview_composer.read(cx).value(),
            "unsent overview draft"
        );
        assert_eq!(tut.step_composer.read(cx).value(), "unsent step draft");
        assert_eq!(
            tut.inline_composer
                .as_ref()
                .expect("inline composer preserved")
                .input
                .read(cx)
                .value(),
            "unsent inline draft"
        );
        assert_eq!(
            tut.reply_composers
                .get(&301)
                .expect("reply composer preserved")
                .input
                .read(cx)
                .value(),
            "unsent reply draft"
        );
    });

    // Navigating away with unsent drafts opens AlertDialog and keeps current route until cleared.
    visual_cx.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
        h.shell
            .update(cx, |shell, cx| shell.navigate(AppRoute::Home, window, cx));
        assert!(window.has_active_dialog(cx));
    });
    visual_cx.read_entity(&h.shell, |shell, _| {
        assert_eq!(
            shell.route(),
            &AppRoute::TutorialDetail {
                id: "tut_1".to_string()
            }
        );
    });

    // Clearing drafts allows navigation and macOS notification click routes directly to a tutorial.
    visual_cx.update(|window, cx| {
        window.close_all_dialogs(cx);
        tut_entity.update(cx, |tut, cx| {
            tut.overview_composer
                .update(cx, |i, cx| i.set_value("", window, cx));
            tut.step_composer
                .update(cx, |i, cx| i.set_value("", window, cx));
            tut.cancel_inline_composer(cx);
            tut.close_reply_composer(301, cx);
        });
        h.shell
            .update(cx, |shell, cx| shell.navigate(AppRoute::Home, window, cx));
    });
    visual_cx.read_entity(&h.shell, |shell, _| {
        assert_eq!(shell.route(), &AppRoute::Home);
    });

    visual_cx.simulate_system_notification_response(SystemNotificationResponse {
        tag: tutorial_notification_tag("tut_2", "ready").into(),
        action_id: None,
    });
    pump_until(
        visual_cx,
        "tutorial notification navigated to tut_2",
        || {
            visual_cx.read_entity(&h.shell, |shell, _| {
                shell.route()
                    == &AppRoute::TutorialDetail {
                        id: "tut_2".to_string(),
                    }
            })
        },
    );
}

#[gpui::test]
fn tutorial_workbench_archive_streaming_export_and_retry_cancel(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_2".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_2 loaded in workbench", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail");
    draw_frames(visual_cx, 2);

    // Export `.tar.gz` via TestPlatform file save dialog into an isolated TempDir.
    let export_dir = tempfile::tempdir().expect("create export dir");
    let out_path = export_dir.path().join("exported.tar.gz");
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.prompt_and_download_archive(window, cx);
        });
    });
    pump_until(visual_cx, "save path prompt opened", || {
        visual_cx.did_prompt_for_new_path()
    });
    visual_cx.simulate_new_path_selection({
        let target = out_path.clone();
        move |_| Some(target)
    });
    pump_until(visual_cx, "archive streaming export finished", || {
        visual_cx.read_entity(&tut_entity, |tut, _| !tut.downloading_archive)
    });

    let written = std::fs::read(&out_path).expect("read exported archive");
    assert_eq!(
        written,
        b"\x1f\x8b\x08\x00archive-part-1-archive-part-2-payload"
    );
    let leftover_entries: Vec<_> = std::fs::read_dir(export_dir.path())
        .expect("read export dir")
        .collect();
    assert_eq!(
        leftover_entries.len(),
        1,
        "No temporary .part files may remain after atomic rename"
    );
    assert_eq!(
        h.server.state.lock().expect("lock").archive_calls,
        vec![ArchiveCall {
            tutorial_id: "tut_2".to_string(),
            step_index: None,
        }]
    );

    // Cancel generating tutorial -> Cancelled, then Retry -> Requested.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.cancel_tutorial(window, cx);
        });
    });
    pump_until(visual_cx, "tut_2 cancelled", || {
        visual_cx.read_entity(&tut_entity, |tut, _| {
            !tut.busy
                && tut
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.tutorial.status == pb::TutorialStatus::Cancelled)
        })
    });

    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.retry_tutorial(window, cx);
        });
    });
    pump_until(visual_cx, "tut_2 retried", || {
        visual_cx.read_entity(&tut_entity, |tut, _| {
            !tut.busy
                && tut
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.tutorial.status == pb::TutorialStatus::Requested)
        })
    });

    let guard = h.server.state.lock().expect("lock");
    assert_eq!(guard.cancel_calls, vec!["tut_2".to_string()]);
    assert_eq!(guard.retry_calls, vec!["tut_2".to_string()]);
}

#[gpui::test]
fn tutorial_workbench_generating_to_ready_and_steps_replaced_live_refresh(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_2".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(
        visual_cx,
        "tut_2 generating detail and stream ready",
        || {
            visual_cx.read_entity(&h.shell, |shell, cx| {
                shell.tutorial_detail.as_ref().is_some_and(|d| {
                    let tut = d.read(cx);
                    tut.detail.as_ref().is_some_and(|det| {
                        det.tutorial.status == pb::TutorialStatus::Generating
                            && det.files_meta.is_empty()
                    }) && tut.watch_stream_state == WatchStreamState::Connected
                })
            })
        },
    );
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tut_2 detail");

    let sync_before = (1..=12)
        .map(|n| format!("// sync before {n}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let sync_after_v1 = [
        "pub fn sync_v1() {",
        "    reconcile();",
        "}",
        "// sync before 4",
        "// sync before 5",
        "// sync before 6",
        "// sync before 7",
        "// sync before 8",
        "// sync before 9",
        "// sync before 10",
        "// sync before 11",
        "// sync before 12",
    ]
    .join("\n")
        + "\n";
    let sync_diff_v1 = [
        "--- a/src/sync.rs",
        "+++ b/src/sync.rs",
        "@@ -1,3 +1,3 @@",
        "-// sync before 1",
        "-// sync before 2",
        "-// sync before 3",
        "+pub fn sync_v1() {",
        "+    reconcile();",
        "+}",
    ]
    .join("\n")
        + "\n";

    {
        let mut guard = h.server.state.lock().expect("lock");
        let detail = guard.detail_by_id.get_mut("tut_2").expect("tut_2 detail");
        let tut = detail.tutorial.as_mut().expect("tut_2 record");
        tut.status = pb::TutorialStatus::Ready as i32;
        tut.status_message = "Ready".to_string();
        tut.error_message.clear();
        detail.steps[0].sections = vec![pb::TutorialSection {
            id: "sec-sync".to_string(),
            title: "Sync loop".to_string(),
            file_path: "src/sync.rs".to_string(),
            start_line: 1,
            end_line: 3,
            ..Default::default()
        }];
        detail.files_meta = vec![pb::TutorialFileMeta {
            id: 2001,
            tutorial_id: "tut_2".to_string(),
            step_index: 1,
            path: "src/sync.rs".to_string(),
            change_type: pb::FileChangeType::Modified as i32,
            language: "rust".to_string(),
            added_lines: 3,
            deleted_lines: 3,
        }];
        guard.step_files.insert(
            StepFileCacheKey {
                tutorial_id: "tut_2".to_string(),
                step_index: 1,
            },
            vec![pb::TutorialFile {
                id: 2001,
                tutorial_id: "tut_2".to_string(),
                step_index: 1,
                path: "src/sync.rs".to_string(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 3,
                deleted_lines: 3,
                before_content: sync_before.clone(),
                after_content: sync_after_v1,
                unified_diff: sync_diff_v1,
            }],
        );
    }

    // Emit Ready event WITH tutorial_summary attached (matches production publishTutorialLifecycleEvent).
    h.server.emit_tutorial_event(pb::TutorialEvent {
        event: "tutorial.status".to_string(),
        tutorial_id: "tut_2".to_string(),
        status: pb::TutorialStatus::Ready as i32,
        status_message: "Ready".to_string(),
        tutorial_summary: Some(pb::TutorialSummary {
            url: "https://kb.example/tutorials/tut_2".to_string(),
            tutorial: Some(pb::Tutorial {
                id: "tut_2".to_string(),
                status: pb::TutorialStatus::Ready as i32,
                status_message: "Ready".to_string(),
                ..Default::default()
            }),
            step_count: 1,
            completed_step_count: 0,
            open_comment_count: 0,
        }),
        ..Default::default()
    });

    pump_until(visual_cx, "Ready event scheduled debounced reload", || {
        visual_cx.read_entity(&tut_entity, |tut, _| tut.debounced_refresh_task.is_some())
    });
    visual_cx
        .executor()
        .advance_clock(std::time::Duration::from_millis(200));

    pump_until(
        visual_cx,
        "tut_2 transitioned Generating -> Ready and reloaded new steps/files_meta",
        || {
            visual_cx.read_entity(&tut_entity, |tut, _| {
                !tut.loading
                    && tut.detail.as_ref().is_some_and(|d| {
                        d.tutorial.status == pb::TutorialStatus::Ready && !d.files_meta.is_empty()
                    })
            })
        },
    );

    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
        });
    });
    pump_until(visual_cx, "tut_2 step 1 Diff loaded with 1 hunk", || {
        visual_cx.read_entity(&tut_entity, |tut, cx| {
            tut.cached_step_files(1).is_some()
                && tut
                    .diff_state
                    .read(cx)
                    .files()
                    .first()
                    .map(|f| f.additions())
                    == Some(3)
        })
    });
    draw_frames(visual_cx, 2);

    let calls_before_steps = h
        .server
        .state
        .lock()
        .expect("lock")
        .step_files_calls
        .iter()
        .filter(|c| c.tutorial_id == "tut_2" && c.step_index == 1)
        .count();

    // Mutate step 1 file with 2 disjoint hunks and emit `tutorial.steps` while viewing Diff mode.
    let sync_after_v2 = [
        "// updated step content",
        "pub fn sync_v2() {",
        "    reconcile();",
        "// sync before 4",
        "// sync before 5",
        "// sync before 6",
        "// sync before 7",
        "// sync before 8",
        "// sync before 9",
        "// sync before 10",
        "    verify_second_hunk();",
        "}",
    ]
    .join("\n")
        + "\n";
    let sync_diff_v2 = [
        "--- a/src/sync.rs",
        "+++ b/src/sync.rs",
        "@@ -1,3 +1,3 @@",
        "-// sync before 1",
        "-// sync before 2",
        "-// sync before 3",
        "+// updated step content",
        "+pub fn sync_v2() {",
        "+    reconcile();",
        "@@ -11,2 +11,2 @@",
        "-// sync before 11",
        "-// sync before 12",
        "+    verify_second_hunk();",
        "+}",
    ]
    .join("\n")
        + "\n";
    {
        let mut guard = h.server.state.lock().expect("lock");
        guard.step_files.insert(
            StepFileCacheKey {
                tutorial_id: "tut_2".to_string(),
                step_index: 1,
            },
            vec![pb::TutorialFile {
                id: 2001,
                tutorial_id: "tut_2".to_string(),
                step_index: 1,
                path: "src/sync.rs".to_string(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 5,
                deleted_lines: 5,
                before_content: sync_before,
                after_content: sync_after_v2,
                unified_diff: sync_diff_v2,
            }],
        );
    }

    h.server.emit_tutorial_event(pb::TutorialEvent {
        event: "tutorial.steps".to_string(),
        tutorial_id: "tut_2".to_string(),
        ..Default::default()
    });

    pump_until(
        visual_cx,
        "tutorial.steps scheduled debounced reload",
        || visual_cx.read_entity(&tut_entity, |tut, _| tut.debounced_refresh_task.is_some()),
    );
    visual_cx
        .executor()
        .advance_clock(std::time::Duration::from_millis(200));

    pump_until(
        visual_cx,
        "tutorial.steps invalidated Diff signature and reloaded updated step file",
        || {
            let calls_now = h
                .server
                .state
                .lock()
                .expect("lock")
                .step_files_calls
                .iter()
                .filter(|c| c.tutorial_id == "tut_2" && c.step_index == 1)
                .count();
            calls_now > calls_before_steps
                && visual_cx.read_entity(&tut_entity, |tut, cx| {
                    tut.cached_step_files(1).is_some_and(|files| {
                        files
                            .iter()
                            .any(|f| f.after_content.contains("updated step content"))
                    }) && tut
                        .diff_state
                        .read(cx)
                        .files()
                        .first()
                        .map(|f| f.additions())
                        == Some(5)
                })
        },
    );
    draw_frames(visual_cx, 2);
}

#[gpui::test]
async fn tutorial_overview_code_jump_back_restores_selection_and_scroll(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 detail loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    let mut big_md = String::new();
    for i in 1..=20 {
        big_md.push_str(&format!(
            "## Tutorial Section {i}\n\nExplanation paragraph {i} covering live updates and step navigation.\n\n"
        ));
    }
    visual_cx.update(|_, cx| {
        tut_entity.update(cx, |tut, cx| {
            if let Some(d) = tut.detail.as_mut() {
                d.tutorial.overview_md = big_md;
            }
            cx.notify();
        });
    });
    draw_frames(visual_cx, 3);

    visual_cx.update(|_, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.overview_scroll_handle
                .set_offset(gpui::point(gpui::px(0.), gpui::px(-120.)));
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    let saved_y =
        visual_cx.read_entity(&tut_entity, |tut, _| tut.overview_scroll_handle.offset().y);
    assert!(
        saved_y < gpui::px(0.),
        "tutorial overview should start scrolled: {saved_y:?}"
    );

    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.jump_to_file_and_line("src/tut.rs", 4, None, None, window, cx);
        });
    });
    pump_until(visual_cx, "jumped to step 1 file", || {
        visual_cx.read_entity(&tut_entity, |tut, _| {
            tut.selection() == TutorialSelection::Step(1) && tut.can_go_back()
        })
    });
    draw_frames(visual_cx, 2);

    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate_back(window, cx));
    });
    draw_frames(visual_cx, 3);

    visual_cx.read_entity(&h.shell, |shell, cx| {
        assert_eq!(
            shell.route(),
            &AppRoute::TutorialDetail {
                id: "tut_1".to_string(),
            }
        );
        let tut = tut_entity.read(cx);
        assert_eq!(tut.selection(), TutorialSelection::Overview);
        assert_eq!(
            tut.overview_scroll_handle.offset().y,
            saved_y,
            "returning to tutorial Overview must restore scroll offset"
        );
        assert!(tut.can_go_forward());
    });

    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate_forward(window, cx));
    });
    draw_frames(visual_cx, 2);

    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.selection(), TutorialSelection::Step(1));
        assert_eq!(tut.selected_file_path.as_deref(), Some("src/tut.rs"));
    });
}

#[gpui::test]
async fn tutorial_jump_checkpoint_restores_file_filter(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.file_filter_input
                .update(cx, |input, cx| input.set_value("tut", window, cx));
            tut.open_section_in_mode(TutorialCodeMode::Full, "src/tut.rs", 1, window, cx);
            tut.file_filter_input
                .update(cx, |input, cx| input.set_value("other", window, cx));
            assert!(tut.go_back(window, cx));
        });
    });
    draw_frames(visual_cx, 1);

    visual_cx.read_entity(&tut_entity, |tut, cx| {
        assert_eq!(tut.code_mode(), TutorialCodeMode::Diff);
        assert_eq!(tut.file_filter_input.read(cx).value(), "tut");
    });
}

#[gpui::test]
async fn tutorial_step_drafts_preserve_per_step_text_and_guard_unsent_drafts(
    cx: &mut TestAppContext,
) {
    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.step_composer.update(cx, |input, cx| {
                input.set_value("question for step 1", window, cx);
            });
            tut.select_step(2, window, cx);
            assert_eq!(tut.step_composer.read(cx).value(), "");
            assert!(tut.has_unsent_drafts(cx));
            tut.step_composer.update(cx, |input, cx| {
                input.set_value("question for step 2", window, cx);
            });
            tut.select_step(1, window, cx);
            assert_eq!(tut.step_composer.read(cx).value(), "question for step 1");
            tut.select_step(2, window, cx);
            assert_eq!(tut.step_composer.read(cx).value(), "question for step 2");

            let mut detail_without_step_2 = tut.detail.clone().expect("detail loaded");
            detail_without_step_2.steps.retain(|s| s.step_index != 2);
            tut.apply_loaded_detail(detail_without_step_2, window, cx);
            assert_eq!(tut.selection(), TutorialSelection::Overview);
            assert_eq!(tut.step_composer.read(cx).value(), "");
        });
    });
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.step_composer
                .update(cx, |input, cx| input.set_value("", window, cx));
            assert!(!tut.has_unsent_drafts(cx));
        });
    });
}

#[gpui::test]
async fn tutorial_narrow_viewport_clamps_side_panes_to_preserve_center_width(
    cx: &mut TestAppContext,
) {
    use super::detail::{
        CURRICULUM_RAIL_MAX_W, TUTORIAL_CHECKS_DRAWER_W, TUTORIAL_FILES_PANE_MAX_W,
        TUTORIAL_MIN_CENTER_CODE_W,
    };
    use crate::ui::kit::Metrics;

    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.curriculum_rail_width = CURRICULUM_RAIL_MAX_W;
            tut.files_pane_width = TUTORIAL_FILES_PANE_MAX_W;
            tut.checks_drawer_open = true;
            tut.set_sidebar_collapsed(false, cx);
            cx.notify();
        });
    });

    // At 1000px expanded sidebar (budget 790px), files and rail hide temporarily while Checks stays visible.
    visual_cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(720.)));
    draw_frames(visual_cx, 2);
    visual_cx.update(|window, cx| {
        let tut = tut_entity.read(cx);
        let layout = tut.effective_pane_layout(window);
        assert!(tut.files_pane_open && tut.curriculum_rail_open);
        assert_eq!(layout.files_pane, None);
        assert_eq!(layout.curriculum_rail, None);
        assert!(layout.show_checks_drawer);
        let center_w = tut.content_pane_budget(window) - TUTORIAL_CHECKS_DRAWER_W;
        assert!(
            center_w >= TUTORIAL_MIN_CENTER_CODE_W,
            "center code width must stay >= 320px at 1000px, got {center_w}"
        );
    });

    // Collapsing the sidebar at 1000px expands budget to 938px so the curriculum rail reappears at 318px.
    visual_cx.update(|_, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_sidebar_collapsed(true, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|window, cx| {
        let tut = tut_entity.read(cx);
        let layout = tut.effective_pane_layout(window);
        assert_eq!(layout.files_pane, None);
        assert_eq!(layout.curriculum_rail, Some(318.0));
        assert!(layout.show_checks_drawer);
    });

    visual_cx.update(|_, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_sidebar_collapsed(false, cx);
            tut.checks_drawer_open = false;
            cx.notify();
        });
    });
    visual_cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(720.)));
    draw_frames(visual_cx, 2);
    visual_cx.update(|window, cx| {
        let tut = tut_entity.read(cx);
        let layout = tut.effective_pane_layout(window);
        let rail_w = layout.curriculum_rail.expect("rail visible at 1200px");
        let files_w = layout.files_pane.expect("files visible at 1200px");
        let expected_budget = 1200.0 - Metrics::SIDEBAR_W - Metrics::PANEL_INSET - 2.0;
        assert!(rail_w + files_w <= expected_budget - TUTORIAL_MIN_CENTER_CODE_W + 0.1);
        assert!(files_w < TUTORIAL_FILES_PANE_MAX_W);
        assert!(expected_budget - rail_w - files_w >= TUTORIAL_MIN_CENTER_CODE_W);
    });
}

#[gpui::test]
async fn tutorial_drag_ratchet_empty_filter_drafts_and_deleted_step_cleanup(
    cx: &mut TestAppContext,
) {
    use gpui::{Modifiers, MouseButton, point, px, size};

    use super::detail::{CURRICULUM_RAIL_MIN_W, TUTORIAL_FILES_PANE_MAX_W};
    use crate::ui::kit::Metrics;

    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    // #769: Narrowing and widening the curriculum rail while files pane was clamped has no ratchet.
    visual_cx.simulate_resize(size(px(1200.), px(720.)));
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.set_sidebar_collapsed(false, cx);
            tut.checks_drawer_open = false;
            tut.curriculum_rail_width = 300.0;
            tut.files_pane_width = TUTORIAL_FILES_PANE_MAX_W;
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    let initial_rail = visual_cx.update(|window, cx| {
        tut_entity
            .read(cx)
            .effective_pane_layout(window)
            .curriculum_rail
            .expect("rail visible")
    });
    let start_x = px(Metrics::SIDEBAR_W + initial_rail);
    let drag_y = px(300.);
    visual_cx.simulate_mouse_down(point(start_x, drag_y), MouseButton::Left, Modifiers::none());
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(
            tut.resizing_pane.map(|r| r.target),
            Some(super::detail::TutorialResizeTarget::CurriculumRail)
        );
    });
    visual_cx.simulate_mouse_move(
        point(px(Metrics::SIDEBAR_W + CURRICULUM_RAIL_MIN_W), drag_y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert!(tut.curriculum_rail_width < initial_rail);
        assert_eq!(
            tut.last_resized_pane,
            Some(super::detail::TutorialResizeTarget::CurriculumRail)
        );
        assert_eq!(tut.files_pane_width, TUTORIAL_FILES_PANE_MAX_W);
    });
    visual_cx.simulate_mouse_move(
        point(start_x, drag_y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_up(point(start_x, drag_y), MouseButton::Left, Modifiers::none());
    draw_frames(visual_cx, 2);
    let final_rail = visual_cx.update(|window, cx| {
        tut_entity
            .read(cx)
            .effective_pane_layout(window)
            .curriculum_rail
            .expect("rail visible")
    });
    assert!(
        (final_rail - initial_rail).abs() <= 1.5,
        "rail must drag back to {initial_rail} without ratcheting, got {final_rail}"
    );
    // #816: Dragging CurriculumRail must not mutate stored files_pane_width.
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert!(tut.resizing_pane.is_none());
        assert_eq!(tut.files_pane_width, TUTORIAL_FILES_PANE_MAX_W);
    });

    // #787: Dragging FilesPane preserves curriculum_rail_width, and non-dragging move clears drag without overwriting.
    let (rail_after_first, files_w) = visual_cx.update(|window, cx| {
        let layout = tut_entity.read(cx).effective_pane_layout(window);
        (
            layout.curriculum_rail.expect("rail"),
            layout.files_pane.expect("files"),
        )
    });
    let rail_before_files_drag =
        visual_cx.read_entity(&tut_entity, |tut, _| tut.curriculum_rail_width);
    let files_handle_x = px(Metrics::SIDEBAR_W + rail_after_first + files_w);
    visual_cx.simulate_mouse_down(
        point(files_handle_x, drag_y),
        MouseButton::Left,
        Modifiers::none(),
    );
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(
            tut.resizing_pane.map(|r| r.target),
            Some(super::detail::TutorialResizeTarget::FilesPane)
        );
    });
    visual_cx.simulate_mouse_move(
        point(files_handle_x - px(40.), drag_y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert!(tut.files_pane_width < files_w);
        assert_eq!(
            tut.last_resized_pane,
            Some(super::detail::TutorialResizeTarget::FilesPane)
        );
        assert_eq!(tut.curriculum_rail_width, rail_before_files_drag);
    });
    visual_cx.simulate_mouse_up(
        point(files_handle_x - px(40.), drag_y),
        MouseButton::Left,
        Modifiers::none(),
    );
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert!(tut.resizing_pane.is_none());
        assert_eq!(
            tut.curriculum_rail_width, rail_before_files_drag,
            "dragging FilesPane must not mutate stored curriculum_rail_width"
        );
    });
    visual_cx.update(|_, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.files_pane_width = TUTORIAL_FILES_PANE_MAX_W;
            tut.resizing_pane = Some(super::detail::TutorialPaneResize {
                target: super::detail::TutorialResizeTarget::FilesPane,
                drag: crate::ui::kit::PaneResizeDrag {
                    start_x: px(400.),
                    start_width: 220.0,
                },
                locked_rail: None,
            });
            cx.notify();
        });
    });
    draw_frames(visual_cx, 1);
    visual_cx.simulate_mouse_move(point(px(10.), px(10.)), None, Modifiers::none());
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert!(tut.resizing_pane.is_none());
        assert_eq!(tut.files_pane_width, TUTORIAL_FILES_PANE_MAX_W);
    });

    // #731: After switching steps, empty filtered_paths must still update tree_state and last_tree_paths.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.file_filter_input.update(cx, |input, cx| {
                input.set_value("nonexistent-file", window, cx)
            });
            tut.select_step(2, window, cx);
            assert_eq!(tut.last_tree_paths.as_deref(), Some(&[][..]));
            let tree = tut.tree_state.read(cx);
            assert!(tree.entry(0).is_none());
            assert!(tree.selected_item().is_none());
        });
    });

    // #767: reset_for_connection preserves all 5 composers when clear_drafts=false, clears all 5 when true.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.file_filter_input
                .update(cx, |input, cx| input.set_value("", window, cx));
            tut.select_step(1, window, cx);
            tut.overview_composer
                .update(cx, |i, cx| i.set_value("ov draft", window, cx));
            tut.step_composer
                .update(cx, |i, cx| i.set_value("step draft", window, cx));
            tut.step_drafts.insert(2, "step 2 draft".to_string());
            let range = DiffLineRange::new(
                gpui::SharedString::from("src/tut.rs"),
                DiffSide::Modified,
                4,
                4,
            );
            tut.open_inline_composer(1, &range, "step-1-sec-stream".to_string(), 2, 6, window, cx);
            if let Some(inline) = &tut.inline_composer {
                inline
                    .input
                    .update(cx, |i, cx| i.set_value("inline draft", window, cx));
            }
            tut.open_reply_composer(301, "tut-qa-step".to_string(), window, cx);
            if let Some(entry) = tut.reply_composers.get(&301) {
                entry
                    .input
                    .update(cx, |i, cx| i.set_value("reply draft", window, cx));
            }
            tut.reset_for_connection(false, false, window, cx);
            assert_eq!(tut.overview_composer.read(cx).value(), "ov draft");
            assert_eq!(tut.step_composer.read(cx).value(), "step draft");
            assert_eq!(
                tut.step_drafts.get(&2).map(String::as_str),
                Some("step 2 draft")
            );
            assert!(tut.inline_composer.is_some());
            assert!(tut.reply_composers.contains_key(&301));

            tut.reset_for_connection(false, true, window, cx);
            assert!(tut.overview_composer.read(cx).value().is_empty());
            assert!(tut.step_composer.read(cx).value().is_empty());
            assert!(tut.step_drafts.is_empty());
            assert!(tut.inline_composer.is_none());
            assert!(tut.reply_composers.is_empty());
        });
    });

    // #770: Deleted-step fallback clears inline_composer and step diff/tree state.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.reset_for_connection(true, false, window, cx);
        });
    });
    pump_until(visual_cx, "tut_1 reloaded", || {
        visual_cx.read_entity(&tut_entity, |tut, _| tut.detail.is_some())
    });
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            let range = DiffLineRange::new(
                gpui::SharedString::from("src/tut.rs"),
                DiffSide::Modified,
                4,
                4,
            );
            tut.open_inline_composer(1, &range, "step-1-sec-stream".to_string(), 2, 6, window, cx);
            tut.selected_file_path = Some("src/tut.rs".to_string());
            tut.last_diff_signature = Some("sig".to_string());
            tut.last_tree_paths = Some(vec!["src/tut.rs".to_string()]);
            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::ScrollOffset(
                gpui::ListOffset {
                    item_ix: 1,
                    offset_in_item: px(0.),
                },
            ));
            let mut reduced = tut.detail.clone().expect("detail");
            reduced.steps.retain(|s| s.step_index != 1);
            tut.apply_loaded_detail(reduced, window, cx);
            assert_eq!(tut.selection, TutorialSelection::Overview);
            assert!(tut.inline_composer.is_none());
            assert!(tut.selected_file_path.is_none());
            assert!(tut.last_diff_signature.is_none());
            assert!(tut.last_tree_paths.is_none());
            assert!(tut.pending_diff_target.is_none());
        });
    });
}

#[gpui::test]
async fn rev5_tutorial_pane_toggles_anchor_restore_disconnect_and_dialog_focus(
    cx: &mut TestAppContext,
) {
    use gpui::{Focusable as _, px, size};

    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    // #788 / #815: At 900px with sidebar open, toggling files_pane closes curriculum_rail to fit budget.
    visual_cx.simulate_resize(size(px(900.), px(720.)));
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.set_sidebar_collapsed(false, cx);
            tut.curriculum_rail_open = true;
            tut.files_pane_open = true;
            tut.checks_drawer_open = false;
            let layout = tut.effective_pane_layout(window);
            assert!(layout.files_pane.is_none());
            assert!(layout.curriculum_rail.is_some());
            tut.toggle_files_pane(window, cx);
            let layout_after = tut.effective_pane_layout(window);
            assert!(layout_after.files_pane.is_some());
            assert!(layout_after.curriculum_rail.is_none());
        });
    });

    // #810: History checkpoint restores exact DiffRowAnchor across fold collapse.
    visual_cx.simulate_resize(size(px(1200.), px(720.)));
    let before_lines: Vec<String> = (1..=40).map(|i| format!("let line_{i} = {i};")).collect();
    let mut after_lines = before_lines.clone();
    after_lines[0] = "let line_1 = 999;".to_string();
    after_lines[39] = "let line_40 = 888;".to_string();
    let long_file = crate::api::TutorialFile {
        id: 1001,
        tutorial_id: "tut_1".to_string(),
        step_index: 1,
        path: "src/tut.rs".to_string(),
        change_type: crate::pb::FileChangeType::Modified,
        language: "rust".to_string(),
        added_lines: 2,
        deleted_lines: 2,
        before_content: before_lines.join("\n") + "\n",
        after_content: after_lines.join("\n") + "\n",
        unified_diff: String::new(),
    };
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.step_files_cache.insert(
                StepFileCacheKey {
                    tutorial_id: "tut_1".to_string(),
                    step_index: 1,
                },
                vec![long_file],
            );
            tut.selected_file_path = Some("src/tut.rs".to_string());
            tut.last_diff_signature = None;
            tut.show_full_context = true;
            tut.sync_step_views(window, cx);
            tut.diff_state.update(cx, |diff, cx| {
                diff.restore_top_anchor(
                    &crate::ui::code_diff::DiffTopAnchor {
                        anchor: crate::ui::code_diff::DiffRowAnchor::Line(
                            crate::ui::code_diff::DiffLinePosition::new(
                                "src/tut.rs",
                                DiffSide::Modified,
                                20,
                            ),
                        ),
                        offset_in_item: px(0.),
                        mode: crate::ui::code_diff::DiffMode::Unified,
                    },
                    true,
                    cx,
                );
            });
            tut.select_step(2, window, cx);
            tut.show_full_context = false;
            assert!(tut.go_back(window, cx));
            assert!(!tut.show_full_context);
            let restored = tut
                .diff_state
                .read(cx)
                .top_visible_anchor()
                .expect("restored anchor");
            assert_eq!(
                restored.anchor,
                crate::ui::code_diff::DiffRowAnchor::Line(
                    crate::ui::code_diff::DiffLinePosition::new(
                        "src/tut.rs",
                        DiffSide::Modified,
                        20,
                    )
                )
            );
        });
    });

    // #802: disconnect_for_connection and reset_for_connection clear pending scroll anchors.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            let pos =
                crate::ui::code_diff::DiffLinePosition::new("src/tut.rs", DiffSide::Modified, 5);
            let anchor = crate::ui::code_diff::DiffTopAnchor {
                anchor: crate::ui::code_diff::DiffRowAnchor::Line(pos.clone()),
                offset_in_item: px(0.),
                mode: crate::ui::code_diff::DiffMode::Unified,
            };
            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::PendingLine(pos));
            tut.disconnect_for_connection(cx);
            assert!(tut.pending_diff_target.is_none());

            // #913: reset_for_connection resets overview and guided scroll handles.
            tut.overview_scroll_handle
                .set_offset(gpui::point(px(0.), px(-45.)));
            tut.guided_scroll_handle
                .set_offset(gpui::point(px(0.), px(-30.)));
            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::TopAnchor(anchor));
            tut.reset_for_connection(false, false, window, cx);
            assert!(tut.pending_diff_target.is_none());
            assert_eq!(
                tut.overview_scroll_handle.offset(),
                gpui::point(px(0.), px(0.))
            );
            assert_eq!(
                tut.guided_scroll_handle.offset(),
                gpui::point(px(0.), px(0.))
            );
        });
    });

    // #814: Confirming cross-step history dialog restores focus to TutorialDetailView.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.reset_for_connection(true, false, window, cx);
        });
    });
    pump_until(visual_cx, "tut_1 reloaded for #814", || {
        visual_cx.read_entity(&tut_entity, |tut, _| tut.detail.is_some())
    });
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.select_step(2, window, cx);
            let range = DiffLineRange::new(
                gpui::SharedString::from("src/step2.rs"),
                DiffSide::Modified,
                1,
                1,
            );
            tut.open_inline_composer(2, &range, "sec".to_string(), 1, 2, window, cx);
            tut.inline_composer
                .as_ref()
                .expect("inline composer")
                .input
                .update(cx, |ta, cx| ta.set_value("unsent tut draft", window, cx));
            assert!(tut.go_back(window, cx));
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
        let focused = tut_entity.read(cx).focus_handle(cx).is_focused(window);
        assert!(
            focused,
            "confirming tutorial history dialog must restore focus to TutorialDetailView"
        );
    });
}

#[gpui::test]
async fn rev6_tutorial_inbox_badges_pending_clears_reset_priority_and_hidden_drag_abort(
    cx: &mut TestAppContext,
) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, point, px, size};

    use super::detail::{
        CURRICULUM_RAIL_DEFAULT_W, TUTORIAL_FILES_PANE_DEFAULT_W, TutorialPaneResize,
        TutorialResizeTarget,
    };
    use crate::ui::code_diff::{DiffLinePosition, DiffRowAnchor, DiffTopAnchor};
    use crate::ui::kit::{Metrics, PaneResizeDrag};

    let (h, visual_cx) = open_connected_shell(cx);

    // #836 / #855: Long badges keep title >= 80px and project <= 140.5px at 900px; short title keeps badge adjacent at 1280px.
    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.tutorials_inbox.clone());
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Tutorials, window, cx);
        });
    });
    pump_until(visual_cx, "tutorial inbox loaded initial rows", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.tutorials.is_empty() && !inbox.loading
        })
    });
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        let mut long_row = inbox.tutorials[0].clone();
        long_row.tutorial.id = "tut_long_badges".to_string();
        long_row.tutorial.title =
            "Tutorial title must stay readable beside long badges".to_string();
        long_row.tutorial.project =
            "very-long-project-slug-name-for-tutorial-badge-truncation".to_string();
        long_row.tutorial.language = "typescript-react-extended".to_string();

        let mut short_row = inbox.tutorials[0].clone();
        short_row.tutorial.id = "tut_short_badges".to_string();
        short_row.tutorial.title = "Short".to_string();
        short_row.tutorial.project = "krakozhia".to_string();
        short_row.tutorial.language = "rust".to_string();

        inbox.tutorials = vec![long_row, short_row];
        cx.notify();
    });
    visual_cx.simulate_resize(size(px(900.), px(640.)));
    draw_frames(visual_cx, 3);
    let long_title_b = visual_cx
        .debug_bounds("tutorial-inbox-open-tut_long_badges")
        .expect("long tutorial title bounds");
    let long_proj_b = visual_cx
        .debug_bounds("tutorial-inbox-project-tut_long_badges")
        .expect("long tutorial project badge bounds");
    assert!(
        f32::from(long_title_b.size.width) >= 80.0,
        "long badges must not collapse tutorial title below 80px, got {:?}",
        long_title_b.size.width
    );
    assert!(
        f32::from(long_proj_b.size.width) <= 140.5,
        "tutorial project badge must cap at 140px, got {:?}",
        long_proj_b.size.width
    );
    assert!(
        long_title_b.origin.x + long_title_b.size.width <= long_proj_b.origin.x + px(0.5),
        "tutorial title and project badge must not overlap"
    );

    visual_cx.simulate_resize(size(px(1280.), px(720.)));
    draw_frames(visual_cx, 3);
    let short_title_b = visual_cx
        .debug_bounds("tutorial-inbox-open-tut_short_badges")
        .expect("short tutorial title bounds");
    let short_proj_b = visual_cx
        .debug_bounds("tutorial-inbox-project-tut_short_badges")
        .expect("short tutorial project badge bounds");
    let gap =
        f32::from(short_proj_b.origin.x - (short_title_b.origin.x + short_title_b.size.width));
    assert!(
        (0.0..=16.0).contains(&gap),
        "short tutorial title must keep project badge adjacent within 16px, got {gap}"
    );

    // Navigate to TutorialDetail for #835, #844, #845.
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded for rev6", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    // #835: Navigation helpers clear stale pending_diff_restore_anchor (and line when line <= 0).
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            let pos = DiffLinePosition::new("src/tut.rs", DiffSide::Modified, 5);
            let anchor = DiffTopAnchor {
                anchor: DiffRowAnchor::Line(pos.clone()),
                offset_in_item: px(0.),
                mode: crate::ui::code_diff::DiffMode::Unified,
            };

            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::PendingLine(pos.clone()));
            tut.select_file_by_path("src/other.rs", window, cx);
            assert!(tut.pending_diff_target.is_none());

            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::PendingLine(pos));
            tut.open_section_in_mode(TutorialCodeMode::Diff, "src/tut.rs", 0, window, cx);
            assert!(tut.pending_diff_target.is_none());

            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::TopAnchor(anchor));
            tut.jump_to_file_and_line("src/step2.rs", 1, Some(2), None, window, cx);
            assert_eq!(
                tut.pending_diff_target,
                Some(TutorialDiffCheckpointTarget::PendingLine(
                    DiffLinePosition::new("src/step2.rs", DiffSide::Modified, 1),
                ))
            );
        });
    });

    // #844: Double-click reset updates last_resized_pane and resets width.
    visual_cx.simulate_resize(size(px(1200.), px(720.)));
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.set_sidebar_collapsed(false, cx);
            tut.curriculum_rail_open = true;
            tut.files_pane_open = true;
            tut.checks_drawer_open = false;
            tut.curriculum_rail_width = 320.0;
            tut.files_pane_width = 290.0;
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    let (rail_w, files_w) = visual_cx.update(|window, cx| {
        let layout = tut_entity.read(cx).effective_pane_layout(window);
        (
            layout.curriculum_rail.expect("rail"),
            layout.files_pane.expect("files"),
        )
    });
    visual_cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: point(px(Metrics::SIDEBAR_W + rail_w), px(300.)),
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.curriculum_rail_width, CURRICULUM_RAIL_DEFAULT_W);
        assert_eq!(
            tut.last_resized_pane,
            Some(TutorialResizeTarget::CurriculumRail)
        );
    });
    let rail_after_reset = visual_cx.update(|window, cx| {
        tut_entity
            .read(cx)
            .effective_pane_layout(window)
            .curriculum_rail
            .expect("rail")
    });
    visual_cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: point(
            px(Metrics::SIDEBAR_W + rail_after_reset + files_w),
            px(300.),
        ),
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert_eq!(tut.files_pane_width, TUTORIAL_FILES_PANE_DEFAULT_W);
        assert_eq!(tut.last_resized_pane, Some(TutorialResizeTarget::FilesPane));
    });
    // Constrained viewport preserves the last-resized FilesPane and shrinks CurriculumRail first.
    visual_cx.simulate_resize(size(px(1060.), px(720.)));
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, _| {
            tut.curriculum_rail_width = 360.0;
            let layout = tut.effective_pane_layout(window);
            assert_eq!(layout.files_pane, Some(TUTORIAL_FILES_PANE_DEFAULT_W));
            assert!(layout.curriculum_rail.is_some_and(|w| w < 360.0));
        });
    });

    // #845: Aborting a drag on a hidden pane clears resizing_pane without stopping move propagation.
    let saw_move = std::rc::Rc::new(std::cell::Cell::new(false));
    let saw_move_clone = std::rc::Rc::clone(&saw_move);
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |shell, cx| shell.navigate(AppRoute::Home, window, cx));
        tut_entity.update(cx, |tut, cx| {
            tut.files_pane_open = false;
            tut.resizing_pane = Some(TutorialPaneResize {
                target: TutorialResizeTarget::FilesPane,
                drag: PaneResizeDrag {
                    start_x: px(300.),
                    start_width: 240.0,
                },
                locked_rail: None,
            });
            cx.notify();
        });
    });
    struct MoveProbe {
        detail: gpui::Entity<super::detail::TutorialDetailView>,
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
    let detail_for_probe = tut_entity.clone();
    let (_probe_root, probe_cx) = cx.add_window_view(move |window, cx| {
        let probe = cx.new(|_| MoveProbe {
            detail: detail_for_probe,
            saw_move: saw_move_clone,
        });
        gpui_component::Root::new(probe, window, cx)
    });
    probe_cx.simulate_resize(size(px(1200.), px(720.)));
    draw_frames(probe_cx, 2);
    probe_cx.simulate_mouse_move(
        point(px(340.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    draw_frames(probe_cx, 1);
    probe_cx.read_entity(&tut_entity, |tut, _| {
        assert!(tut.resizing_pane.is_none());
    });
    assert!(
        saw_move.get(),
        "hidden pane drag abort must not swallow mouse move propagation"
    );
}

#[gpui::test]
async fn rev7_tutorial_language_badge_cap_pending_checkpoint_constrained_drag_and_toggle(
    cx: &mut TestAppContext,
) {
    use gpui::{Modifiers, MouseButton, point, px, size};

    use crate::ui::code_diff::{DiffLinePosition, DiffRowAnchor, DiffTopAnchor};
    use crate::ui::kit::Metrics;

    let (h, visual_cx) = open_connected_shell(cx);

    // #872 / #883: Long tutorial title must not shrink language or project badge wrappers,
    // and language badge stays capped at 96px.
    let inbox_entity = visual_cx.read_entity(&h.shell, |shell, _| shell.tutorials_inbox.clone());
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Tutorials, window, cx);
        });
    });
    pump_until(visual_cx, "tutorial inbox loaded for rev7", || {
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            !inbox.tutorials.is_empty() && !inbox.loading
        })
    });
    let saved_tutorials = visual_cx.read_entity(&inbox_entity, |inbox, _| inbox.tutorials.clone());
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        let mut r = inbox.tutorials[0].clone();
        r.tutorial.id = "tut_lang_cap".to_string();
        r.tutorial.title =
            "Very long tutorial title that must truncate before shrinking adjacent badges"
                .to_string();
        r.tutorial.project = "krakozhia".to_string();
        r.tutorial.language = "typescript-react-extended-edition".to_string();
        inbox.tutorials = vec![r];
        cx.notify();
    });
    visual_cx.simulate_resize(size(px(1280.), px(720.)));
    draw_frames(visual_cx, 3);
    let wide_proj = visual_cx
        .debug_bounds("tutorial-inbox-project-tut_lang_cap")
        .expect("wide tutorial project badge")
        .size
        .width;
    let wide_lang = visual_cx
        .debug_bounds("tutorial-inbox-language-tut_lang_cap")
        .expect("wide tutorial language badge")
        .size
        .width;
    assert!(
        f32::from(wide_lang) <= 96.5,
        "tutorial language badge must cap at 96px, got {wide_lang:?}"
    );
    visual_cx.simulate_resize(size(px(860.), px(720.)));
    draw_frames(visual_cx, 3);
    let narrow_proj = visual_cx
        .debug_bounds("tutorial-inbox-project-tut_lang_cap")
        .expect("narrow tutorial project badge")
        .size
        .width;
    let narrow_lang = visual_cx
        .debug_bounds("tutorial-inbox-language-tut_lang_cap")
        .expect("narrow tutorial language badge")
        .size
        .width;
    assert!(
        f32::from(narrow_proj) >= f32::from(wide_proj) - 0.5,
        "project badge must not shrink (wide={wide_proj:?}, narrow={narrow_proj:?})"
    );
    assert!(
        f32::from(narrow_lang) >= f32::from(wide_lang) - 0.5,
        "language badge must not shrink (wide={wide_lang:?}, narrow={narrow_lang:?})"
    );

    // #917 / #985 / #997 / #1006: Keep synthetic tut_lang_cap alongside infra row before filtering
    // so the test proves the server refresh replaced tut_lang_cap with tut_1.
    let infra_row = saved_tutorials
        .into_iter()
        .find(|t| t.tutorial.project == "infra")
        .expect("infra tutorial row");
    visual_cx.update_entity(&inbox_entity, |inbox, cx| {
        inbox.tutorials.push(infra_row);
        cx.notify();
    });
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx.read_entity(&inbox_entity, |inbox, _| {
            inbox
                .tutorials
                .iter()
                .any(|t| t.tutorial.project == "infra")
                && inbox
                    .tutorials
                    .iter()
                    .any(|t| t.tutorial.id == "tut_lang_cap")
        }),
        "both infra row and synthetic tut_lang_cap must be present before filtering to krakozhia"
    );
    let proj_trigger = visual_cx
        .debug_bounds("tutorials-project-filter-trigger")
        .expect("tutorials project filter trigger");
    visual_cx.simulate_click(proj_trigger.center(), Modifiers::none());
    visual_cx.run_until_parked();
    draw_frames(visual_cx, 2);
    let krak_opt = visual_cx
        .debug_bounds("tutorials-project-filter-opt-krakozhia")
        .expect("krakozhia option in tutorial filter");
    visual_cx.simulate_click(krak_opt.center(), Modifiers::none());
    pump_until(visual_cx, "filtered tutorials loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            let inbox = shell.tutorials_inbox.read(cx);
            !inbox.loading && inbox.selected_projects.contains("krakozhia")
        })
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&h.shell, |shell, cx| {
        let inbox = shell.tutorials_inbox.read(cx);
        assert!(
            inbox.selected_projects.contains("krakozhia"),
            "clicking krakozhia option must update selected_projects"
        );
        assert!(
            inbox
                .tutorials
                .iter()
                .all(|t| t.tutorial.project == "krakozhia"),
            "filtered tutorial inbox rows must match only krakozhia"
        );
        assert!(
            inbox.tutorials.iter().any(|t| t.tutorial.id == "tut_1"),
            "real krakozhia tutorial tut_1 must appear after filter refresh"
        );
        assert!(
            !inbox
                .tutorials
                .iter()
                .any(|t| t.tutorial.id == "tut_lang_cap"),
            "synthetic tut_lang_cap row must be replaced by filtered server rows"
        );
    });
    assert!(
        visual_cx
            .debug_bounds("tutorials-project-filter-opt-krakozhia")
            .is_some(),
        "popover must remain open before pressing escape"
    );
    visual_cx.simulate_keystrokes("escape");
    visual_cx.run_until_parked();
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx
            .debug_bounds("tutorials-project-filter-opt-krakozhia")
            .is_none(),
        "escape must close the tutorial project filter popover"
    );

    // Navigate to TutorialDetail for #878, #885, #887, #892, #912, #922, #925, #942.
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded for rev7", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    // #878 / #912 / #925 / #942: Delayed step-2 fetch preserves pending jump across Back -> Forward
    // and avoids capturing step 1's anchor against uncached step 2.
    let (step2_tx, step2_rx) = tokio::sync::oneshot::channel::<()>();
    {
        let mut guard = h.server.state.lock().expect("lock");
        let long_after: String = (1..=80)
            .map(|i| format!("pub fn step2_line_{i}() -> usize {{ {i} }}\n"))
            .collect();
        let long_unified: String =
            std::iter::once("--- /dev/null\n+++ b/src/step2.rs\n@@ -0,0 +1,80 @@\n".to_string())
                .chain((1..=80).map(|i| format!("+pub fn step2_line_{i}() -> usize {{ {i} }}\n")))
                .collect();
        guard.step_files.insert(
            StepFileCacheKey {
                tutorial_id: "tut_1".to_string(),
                step_index: 2,
            },
            vec![pb::TutorialFile {
                id: 1002,
                tutorial_id: "tut_1".to_string(),
                step_index: 2,
                path: "src/step2.rs".to_string(),
                change_type: pb::FileChangeType::Added as i32,
                language: "rust".to_string(),
                added_lines: 80,
                deleted_lines: 0,
                before_content: String::new(),
                after_content: long_after,
                unified_diff: long_unified,
            }],
        );
        guard.hold_step_files = Some(HeldStepFilesFetch {
            step_index: 2,
            gate: step2_rx,
        });
    }
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
        });
    });
    pump_until(visual_cx, "step 1 files loaded", || {
        visual_cx.read_entity(&tut_entity, |tut, cx| {
            !tut.diff_state.read(cx).files().is_empty()
        })
    });
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            let pos = DiffLinePosition::new("src/missing.rs", DiffSide::Modified, 9);
            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::PendingLine(pos.clone()));
            tut.set_code_mode(TutorialCodeMode::Full, window, cx);
            assert!(tut.pending_diff_target.is_none());

            // #925: Selecting uncached step 2 clears last_diff_signature so Back->Forward does not
            // capture step 1's scrolled anchor against step 2.
            tut.diff_state.update(cx, |s, cx| {
                s.restore_scroll_top(
                    gpui::ListOffset {
                        item_ix: 1,
                        offset_in_item: px(11.),
                    },
                    cx,
                );
            });
            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::PendingLine(pos));
            tut.select_step(2, window, cx);
            assert!(tut.pending_diff_target.is_none());
            assert!(tut.last_diff_signature.is_none());
            tut.select_overview(window, cx);
            assert!(tut.go_back(window, cx));
            assert_eq!(
                tut.pending_diff_target,
                Some(TutorialDiffCheckpointTarget::ScrollOffset(
                    gpui::ListOffset::default()
                ))
            );
            assert!(tut.go_back(window, cx));

            // #942: Real delayed jump to step 2 survives Back -> Forward until files arrive.
            tut.jump_to_file_and_line("src/step2.rs", 20, Some(2), None, window, cx);
            let want_pending = TutorialDiffCheckpointTarget::PendingLine(DiffLinePosition::new(
                "src/step2.rs",
                DiffSide::Modified,
                20,
            ));
            assert_eq!(tut.pending_diff_target, Some(want_pending));
            tut.resizing_pane = Some(super::detail::TutorialPaneResize {
                target: TutorialResizeTarget::FilesPane,
                drag: crate::ui::kit::PaneResizeDrag {
                    start_x: px(300.),
                    start_width: 240.0,
                },
                locked_rail: Some(super::detail::ConstrainedRailCap {
                    rail_width: 260.0,
                    side_budget: 530.0,
                }),
            });
        });
    });
    pump_until(visual_cx, "step 2 fetch in flight for #942", || {
        h.server
            .state
            .lock()
            .expect("lock")
            .in_flight_held_step_files
            == 1
    });
    let want_pending = TutorialDiffCheckpointTarget::PendingLine(DiffLinePosition::new(
        "src/step2.rs",
        DiffSide::Modified,
        20,
    ));
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            assert!(tut.go_back(window, cx));
            assert!(tut.resizing_pane.is_none());
            assert!(tut.pending_diff_target.is_none());
            assert!(tut.go_forward(window, cx));
            assert_eq!(tut.pending_diff_target, Some(want_pending));
        });
    });
    step2_tx.send(()).expect("deliver held step 2 files");
    pump_until(visual_cx, "step 2 files delivered for #942", || {
        visual_cx.read_entity(&tut_entity, |tut, cx| {
            tut.pending_diff_target.is_none()
                && tut
                    .diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/step2.rs")
        })
    });
    visual_cx.read_entity(&tut_entity, |tut, cx| {
        let state = tut.diff_state.read(cx);
        assert_eq!(
            state.scroll_top().item_ix,
            18,
            "pending jump to src/step2.rs line 20 must scroll to item 18"
        );
        assert_eq!(
            state.top_visible_anchor(),
            Some(DiffTopAnchor {
                anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                    "src/step2.rs",
                    DiffSide::Modified,
                    18,
                )),
                offset_in_item: px(0.),
                mode: crate::ui::code_diff::DiffMode::Unified,
            }),
            "top_visible_anchor must point at src/step2.rs line 18"
        );
    });

    // #878 / #912: Missing anchor skips ListOffset fallback, unresolved PendingLine clears,
    // and hunk buttons clear pending_diff_target.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            let pos = DiffLinePosition::new("src/missing.rs", DiffSide::Modified, 9);
            tut.diff_state.update(cx, |s, cx| {
                s.restore_scroll_top(
                    gpui::ListOffset {
                        item_ix: 0,
                        offset_in_item: px(0.),
                    },
                    cx,
                );
            });
            tut.pending_diff_target =
                Some(TutorialDiffCheckpointTarget::TopAnchor(DiffTopAnchor {
                    anchor: DiffRowAnchor::Line(pos.clone()),
                    offset_in_item: px(0.),
                    mode: crate::ui::code_diff::DiffMode::Unified,
                }));
            tut.sync_step_views(window, cx);
            assert!(tut.pending_diff_target.is_none());
            assert_eq!(tut.diff_state.read(cx).scroll_top().item_ix, 0);

            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::PendingLine(pos));
            tut.sync_step_views(window, cx);
            assert!(tut.pending_diff_target.is_none());
        });
    });
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|_, cx| {
        tut_entity.update(cx, |tut, _| {
            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::PendingLine(
                DiffLinePosition::new("src/step2.rs", DiffSide::Modified, 2),
            ));
        });
    });
    let next_hunk = visual_cx
        .debug_bounds("tut-diff-next-hunk")
        .expect("tutorial next hunk button");
    visual_cx.simulate_click(next_hunk.center(), Modifiers::none());
    visual_cx.run_until_parked();
    visual_cx.read_entity(&tut_entity, |tut, _| {
        assert!(tut.pending_diff_target.is_none());
    });

    // #892 / #917: Opening curriculum rail closes Checks before Files at 1000px, and closes both at 860px.
    visual_cx.simulate_resize(size(px(1000.), px(720.)));
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.set_sidebar_collapsed(false, cx);
            tut.curriculum_rail_open = false;
            tut.files_pane_open = true;
            tut.checks_drawer_open = true;
            tut.toggle_curriculum_rail(window, cx);
            assert!(tut.curriculum_rail_open);
            assert!(tut.files_pane_open);
            assert!(!tut.checks_drawer_open);
        });
    });
    visual_cx.simulate_resize(size(px(860.), px(720.)));
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.curriculum_rail_open = false;
            tut.files_pane_open = true;
            tut.checks_drawer_open = true;
            tut.toggle_curriculum_rail(window, cx);
            assert!(tut.curriculum_rail_open);
            assert!(!tut.checks_drawer_open);
            assert!(!tut.files_pane_open);
        });
    });

    // #887 / #922: Dragging Files divider right -> back to start -> left while CurriculumRail is clamped.
    visual_cx.simulate_resize(size(px(1060.), px(720.)));
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.set_sidebar_collapsed(false, cx);
            tut.curriculum_rail_open = true;
            tut.files_pane_open = true;
            tut.checks_drawer_open = false;
            tut.curriculum_rail_width = 360.0;
            tut.files_pane_width = 260.0;
            tut.last_resized_pane = Some(TutorialResizeTarget::FilesPane);
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    let (rail_before, files_before) = visual_cx.update(|window, cx| {
        let layout = tut_entity.read(cx).effective_pane_layout(window);
        (
            layout.curriculum_rail.expect("rail before"),
            layout.files_pane.expect("files before"),
        )
    });
    let files_handle_x = px(Metrics::SIDEBAR_W + rail_before + files_before);
    visual_cx.simulate_mouse_down(
        point(files_handle_x, px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_move(
        point(files_handle_x + px(40.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    draw_frames(visual_cx, 1);
    let (rail_after_right, files_after_right) = visual_cx.update(|window, cx| {
        let layout = tut_entity.read(cx).effective_pane_layout(window);
        (
            layout.curriculum_rail.expect("rail after right"),
            layout.files_pane.expect("files after right"),
        )
    });
    assert!(
        (rail_after_right - rail_before).abs() <= 1.0,
        "dragging Files right must not shrink clamped rail (before={rail_before}, after={rail_after_right})"
    );
    assert!(
        (files_after_right - files_before).abs() <= 1.0,
        "dragging Files right at max budget must keep Files width (before={files_before}, after={files_after_right})"
    );
    visual_cx.simulate_mouse_move(
        point(files_handle_x, px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    draw_frames(visual_cx, 1);
    let files_at_start = visual_cx.update(|window, cx| {
        tut_entity
            .read(cx)
            .effective_pane_layout(window)
            .files_pane
            .expect("files at start")
    });
    assert!(
        (files_at_start - files_before).abs() <= 1.0,
        "returning pointer to start must restore Files width (before={files_before}, after={files_at_start})"
    );
    visual_cx.simulate_mouse_move(
        point(files_handle_x - px(40.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_up(
        point(files_handle_x - px(40.), px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    draw_frames(visual_cx, 2);
    let (rail_after, files_after) = visual_cx.update(|window, cx| {
        let layout = tut_entity.read(cx).effective_pane_layout(window);
        (
            layout.curriculum_rail.expect("rail after"),
            layout.files_pane.expect("files after"),
        )
    });
    assert!(
        (rail_after - rail_before).abs() <= 1.0,
        "clamped rail must not expand while dragging Files left (before={rail_before}, after={rail_after})"
    );
    assert!(
        (files_after - (files_before - 40.0)).abs() <= 1.5,
        "Files divider must track cursor left by 40px (before={files_before}, after={files_after})"
    );
    // #961: Preferred curriculum_rail_width survives Files drag and restores when widened.
    let saved_rail = visual_cx.read_entity(&tut_entity, |tut, _| tut.curriculum_rail_width);
    assert!(
        (saved_rail - 360.0).abs() <= 0.1,
        "Files drag must not mutate preferred curriculum_rail_width (got {saved_rail})"
    );
    visual_cx.simulate_resize(size(px(1400.), px(720.)));
    draw_frames(visual_cx, 2);
    let widened_rail = visual_cx.update(|window, cx| {
        tut_entity
            .read(cx)
            .effective_pane_layout(window)
            .curriculum_rail
            .expect("widened rail")
    });
    assert!(
        (widened_rail - 360.0).abs() <= 0.1,
        "widening window must restore preferred curriculum_rail_width (got {widened_rail})"
    );
}

#[gpui::test]
fn rev9_tutorial_inbox_title_supports_tab_and_enter(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(AppRoute::Tutorials, window, cx);
        });
    });
    pump_until(visual_cx, "tutorials loaded for #957", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            !shell.tutorials_inbox.read(cx).tutorials.is_empty()
        })
    });
    visual_cx.simulate_accessibility_activation();
    visual_cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(720.)));
    draw_frames(visual_cx, 3);
    assert!(
        visual_cx
            .debug_bounds("tutorial-inbox-open-tut_1")
            .is_some()
    );
    let tree_json =
        visual_cx.update(|window, _| window.debug_a11y_tree_json().expect("a11y tree json"));
    let tree: serde_json::Value = serde_json::from_str(&tree_json).expect("parse a11y tree json");
    let link_node = tree["nodes"]
        .as_object()
        .expect("nodes object")
        .values()
        .find(|n| n["element_id"].as_str() == Some("Name(\"tutorial-inbox-open-tut_1\")"))
        .unwrap_or_else(|| {
            panic!("missing a11y node for tutorial-inbox-open-tut_1 in {tree_json}")
        });
    assert_eq!(link_node["aria"]["role"].as_str(), Some("Link"));
    assert_eq!(
        link_node["aria"]["label"].as_str(),
        Some("Learn GPUI Desktop Architecture")
    );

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
        if matches!(route, AppRoute::TutorialDetail { .. }) {
            opened = true;
            break;
        }
        if !matches!(route, AppRoute::Tutorials) {
            visual_cx.update(|window, cx| {
                h.shell.update(cx, |shell, cx| {
                    shell.navigate(AppRoute::Tutorials, window, cx);
                });
            });
            draw_frames(visual_cx, 2);
        }
    }
    assert!(
        opened,
        "Tab + Enter in Tutorials inbox must activate a tutorial title link"
    );
}

#[gpui::test]
fn rev9_tutorial_hunk_guards_empty_diff_targets_mid_drag_shrink_and_overview_shortcuts(
    cx: &mut TestAppContext,
) {
    use gpui::{Modifiers, MouseButton, point, px, size};

    use crate::ui::code_diff::{DiffLinePosition, DiffRowAnchor, DiffSide, DiffTopAnchor};
    use crate::ui::kit::Metrics;

    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded for rev9", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail entity");

    // #948 / #963 / #1001: Hunk buttons stay disabled while step 2 loads, and delivering a
    // modified file lands on the requested deleted-only Before line.
    let (step2_tx, step2_rx) = tokio::sync::oneshot::channel::<()>();
    {
        let mut guard = h.server.state.lock().expect("lock");
        let before_lines: String = (1..=80)
            .map(|i| {
                if (38..=40).contains(&i) {
                    format!("let removed_line_{i} = {i};\n")
                } else {
                    format!("pub fn step2_line_{i}() -> usize {{ {i} }}\n")
                }
            })
            .collect();
        let after_lines: String = (1..=80)
            .filter(|i| !(38..=40).contains(i))
            .map(|i| format!("pub fn step2_line_{i}() -> usize {{ {i} }}\n"))
            .collect();
        let mod_unified: String = std::iter::once(
            "--- a/src/step2.rs\n+++ b/src/step2.rs\n@@ -1,80 +1,77 @@\n".to_string(),
        )
        .chain((1..=80).map(|i| {
            if (38..=40).contains(&i) {
                format!("-let removed_line_{i} = {i};\n")
            } else {
                format!(" pub fn step2_line_{i}() -> usize {{ {i} }}\n")
            }
        }))
        .collect();
        guard.step_files.insert(
            StepFileCacheKey {
                tutorial_id: "tut_1".to_string(),
                step_index: 2,
            },
            vec![pb::TutorialFile {
                id: 1002,
                tutorial_id: "tut_1".to_string(),
                step_index: 2,
                path: "src/step2.rs".to_string(),
                change_type: pb::FileChangeType::Modified as i32,
                language: "rust".to_string(),
                added_lines: 0,
                deleted_lines: 3,
                before_content: before_lines,
                after_content: after_lines,
                unified_diff: mod_unified,
            }],
        );
        guard.hold_step_files = Some(HeldStepFilesFetch {
            step_index: 2,
            gate: step2_rx,
        });
    }
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            tut.show_full_context = true;
            tut.sync_step_views(window, cx);
        });
    });
    pump_until(visual_cx, "step 1 loaded for #948/#963", || {
        visual_cx.read_entity(&tut_entity, |tut, cx| {
            !tut.diff_state.read(cx).files().is_empty()
        })
    });
    let want_pending = TutorialDiffCheckpointTarget::PendingLine(DiffLinePosition::new(
        "src/step2.rs",
        DiffSide::Original,
        40,
    ));
    let scroll_before =
        visual_cx.read_entity(&tut_entity, |tut, cx| tut.diff_state.read(cx).scroll_top());
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.jump_to_file_and_line(
                "src/step2.rs",
                40,
                Some(2),
                Some(pb::CommentSide::Before),
                window,
                cx,
            );
        });
    });
    pump_until(
        visual_cx,
        "step 2 held fetch in flight for #948/#963",
        || {
            h.server
                .state
                .lock()
                .expect("lock")
                .in_flight_held_step_files
                == 1
        },
    );
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&tut_entity, |tut, cx| {
        assert!(!tut.active_diff_is_synced(None));
        assert!(!tut.is_step_diff_ready(2, None, cx));
        assert!(
            tut.diff_state
                .read(cx)
                .files()
                .iter()
                .any(|f| f.path().as_ref() == "src/tut.rs"),
            "step 1 diff must still be loaded in diff_state while step 2 fetches"
        );
        assert_eq!(tut.pending_diff_target, Some(want_pending.clone()));
    });
    let prev_hunk = visual_cx
        .debug_bounds("tut-diff-prev-hunk")
        .expect("prev hunk button");
    let next_hunk = visual_cx
        .debug_bounds("tut-diff-next-hunk")
        .expect("next hunk button");
    visual_cx.simulate_click(prev_hunk.center(), Modifiers::none());
    visual_cx.simulate_click(next_hunk.center(), Modifiers::none());
    visual_cx.run_until_parked();
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&tut_entity, |tut, cx| {
        assert_eq!(
            tut.pending_diff_target,
            Some(want_pending),
            "hunk clicks while step 2 is loading must not clear pending_diff_target"
        );
        assert_eq!(tut.diff_state.read(cx).scroll_top(), scroll_before);
    });
    step2_tx.send(()).expect("deliver step 2 for #948/#963");
    pump_until(visual_cx, "step 2 delivered for #948/#963", || {
        visual_cx.read_entity(&tut_entity, |tut, cx| {
            tut.pending_diff_target.is_none()
                && tut
                    .diff_state
                    .read(cx)
                    .files()
                    .iter()
                    .any(|f| f.path().as_ref() == "src/step2.rs")
        })
    });
    visual_cx.read_entity(&tut_entity, |tut, cx| {
        let state = tut.diff_state.read(cx);
        assert!(
            state.scroll_top().item_ix >= 35,
            "delayed Before line 40 jump must scroll to deleted hunk, got {:?}",
            state.scroll_top()
        );
        assert_eq!(
            state.top_visible_anchor(),
            Some(DiffTopAnchor {
                anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                    "src/step2.rs",
                    DiffSide::Original,
                    38,
                )),
                offset_in_item: px(0.),
                mode: crate::ui::code_diff::DiffMode::Unified,
            }),
            "delayed Before line 40 jump must land at Original line 38"
        );
    });

    // #949: TopAnchor and ScrollOffset clear when loaded step files produce an empty diff.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.step_files_cache.insert(
                StepFileCacheKey {
                    tutorial_id: "tut_1".to_string(),
                    step_index: 1,
                },
                vec![crate::api::TutorialFile {
                    id: 1001,
                    tutorial_id: "tut_1".to_string(),
                    step_index: 1,
                    path: "src/tut.rs".to_string(),
                    change_type: pb::FileChangeType::Modified,
                    language: "rust".to_string(),
                    added_lines: 0,
                    deleted_lines: 0,
                    before_content: String::new(),
                    after_content: String::new(),
                    unified_diff: "   \n".to_string(),
                }],
            );
            tut.selected_file_path = Some("src/tut.rs".to_string());
            tut.last_diff_signature = None;
            tut.pending_diff_target =
                Some(TutorialDiffCheckpointTarget::TopAnchor(DiffTopAnchor {
                    anchor: DiffRowAnchor::Line(DiffLinePosition::new(
                        "src/tut.rs",
                        DiffSide::Modified,
                        1,
                    )),
                    offset_in_item: px(0.),
                    mode: crate::ui::code_diff::DiffMode::Unified,
                }));
            tut.sync_step_views(window, cx);
            assert!(tut.diff_state.read(cx).files().is_empty());
            assert!(
                tut.pending_diff_target.is_none(),
                "TopAnchor must clear when loaded file yields an empty diff"
            );

            tut.pending_diff_target = Some(TutorialDiffCheckpointTarget::ScrollOffset(
                gpui::ListOffset {
                    item_ix: 3,
                    offset_in_item: px(5.),
                },
            ));
            tut.sync_step_views(window, cx);
            assert!(
                tut.pending_diff_target.is_none(),
                "ScrollOffset must clear when loaded file yields an empty diff"
            );
        });
    });

    // #950 / #961: Mid-drag viewport shrink recomputes locked rail width from current effective rail.
    visual_cx.simulate_resize(size(px(1060.), px(720.)));
    visual_cx.update(|_window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_sidebar_collapsed(false, cx);
            tut.curriculum_rail_open = true;
            tut.files_pane_open = true;
            tut.checks_drawer_open = false;
            tut.curriculum_rail_width = 360.0;
            tut.files_pane_width = 260.0;
            tut.constrained_rail_cap = None;
            tut.last_resized_pane = Some(TutorialResizeTarget::FilesPane);
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    let start_layout =
        visual_cx.update(|window, cx| tut_entity.read(cx).effective_pane_layout(window));
    let rail_start = start_layout.curriculum_rail.expect("rail start");
    let files_start = start_layout.files_pane.expect("files start");
    let handle_x = px(Metrics::SIDEBAR_W + rail_start + files_start);
    visual_cx.simulate_mouse_down(
        point(handle_x, px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    visual_cx.simulate_resize(size(px(980.), px(720.)));
    draw_frames(visual_cx, 1);
    visual_cx.simulate_mouse_move(
        point(handle_x + px(50.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    draw_frames(visual_cx, 1);
    let files_after_right = visual_cx.update(|window, cx| {
        tut_entity
            .read(cx)
            .effective_pane_layout(window)
            .files_pane
            .expect("files after right move")
    });
    assert!(
        files_after_right >= 245.0,
        "Files drag right after mid-drag shrink must not snap down to 180px (got {files_after_right})"
    );
    visual_cx.simulate_mouse_move(
        point(handle_x - px(30.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_up(
        point(handle_x - px(30.), px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    draw_frames(visual_cx, 2);
    let shrunk_layout =
        visual_cx.update(|window, cx| tut_entity.read(cx).effective_pane_layout(window));
    let rail_shrunk = shrunk_layout.curriculum_rail.expect("rail shrunk");
    let files_shrunk = shrunk_layout.files_pane.expect("files shrunk");
    assert!(
        (rail_shrunk - 200.0).abs() <= 1.0,
        "rail must shrink to 200px at 980px viewport (got {rail_shrunk})"
    );
    assert!(
        (225.0..=235.0).contains(&files_shrunk),
        "Files drag after mid-drag shrink must track ~230px using narrowed 200px rail (got {files_shrunk})"
    );
    let saved_rail = visual_cx.read_entity(&tut_entity, |tut, _| tut.curriculum_rail_width);
    assert!(
        (saved_rail - 360.0).abs() <= 0.1,
        "Files drag after mid-drag shrink must preserve preferred 360px rail (got {saved_rail})"
    );
    visual_cx.simulate_resize(size(px(1400.), px(720.)));
    draw_frames(visual_cx, 2);
    let rail_restored = visual_cx.update(|window, cx| {
        tut_entity
            .read(cx)
            .effective_pane_layout(window)
            .curriculum_rail
            .expect("rail restored")
    });
    assert!(
        (rail_restored - 360.0).abs() <= 0.1,
        "widening after mid-drag shrink must restore preferred 360px rail (got {rail_restored})"
    );

    // #982: Widening clears the expired ConstrainedRailCap so shrinking back recomputes cleanly.
    visual_cx.simulate_resize(size(px(1060.), px(720.)));
    visual_cx.update(|_window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_sidebar_collapsed(false, cx);
            tut.curriculum_rail_open = true;
            tut.files_pane_open = true;
            tut.checks_drawer_open = false;
            tut.curriculum_rail_width = 360.0;
            tut.files_pane_width = 260.0;
            tut.constrained_rail_cap = None;
            tut.last_resized_pane = Some(TutorialResizeTarget::FilesPane);
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    let layout_982 =
        visual_cx.update(|window, cx| tut_entity.read(cx).effective_pane_layout(window));
    let rail_982 = layout_982.curriculum_rail.expect("rail 982");
    let files_982 = layout_982.files_pane.expect("files 982");
    let h982_x = px(Metrics::SIDEBAR_W + rail_982 + files_982);
    visual_cx.simulate_mouse_down(
        point(h982_x, px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_move(
        point(h982_x - px(80.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_up(
        point(h982_x - px(80.), px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    draw_frames(visual_cx, 2);
    visual_cx.simulate_resize(size(px(1400.), px(720.)));
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx.read_entity(&tut_entity, |tut, _| tut.constrained_rail_cap.is_none()),
        "widening to restore preferred rail must clear expired ConstrainedRailCap"
    );
    visual_cx.simulate_resize(size(px(1060.), px(720.)));
    draw_frames(visual_cx, 2);
    let rail_recomputed = visual_cx.update(|window, cx| {
        tut_entity
            .read(cx)
            .effective_pane_layout(window)
            .curriculum_rail
            .expect("rail recomputed")
    });
    assert!(
        (rail_recomputed - 350.0).abs() <= 1.5,
        "shrinking back after cap cleared must recompute rail to ~350px instead of 270px (got {rail_recomputed})"
    );

    // #990: Widening mid-drag (collapsing sidebar) updates locked_rail instead of restoring 270px.
    visual_cx.update(|_window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_sidebar_collapsed(false, cx);
            tut.curriculum_rail_width = 360.0;
            tut.files_pane_width = 260.0;
            tut.constrained_rail_cap = None;
            tut.last_resized_pane = Some(TutorialResizeTarget::FilesPane);
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    let layout_990 =
        visual_cx.update(|window, cx| tut_entity.read(cx).effective_pane_layout(window));
    let rail_990 = layout_990.curriculum_rail.expect("rail 990");
    let files_990 = layout_990.files_pane.expect("files 990");
    let h990_x = px(Metrics::SIDEBAR_W + rail_990 + files_990);
    visual_cx.simulate_mouse_down(
        point(h990_x, px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_move(
        point(h990_x - px(20.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    draw_frames(visual_cx, 1);
    visual_cx.update(|_window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_sidebar_collapsed(true, cx);
            cx.notify();
        });
    });
    draw_frames(visual_cx, 1);
    visual_cx.simulate_mouse_move(
        point(h990_x - px(40.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_up(
        point(h990_x - px(40.), px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    draw_frames(visual_cx, 2);
    let rail_after_990 = visual_cx.update(|window, cx| {
        tut_entity
            .read(cx)
            .effective_pane_layout(window)
            .curriculum_rail
            .expect("rail after 990")
    });
    assert!(
        (rail_after_990 - 360.0).abs() <= 1.0,
        "widening layout mid-drag via sidebar collapse must keep preferred 360px rail (got {rail_after_990})"
    );

    // #1005: Widening then narrowing during one active Files drag must prune expired locked_rail.
    visual_cx.update(|_window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_sidebar_collapsed(false, cx);
            tut.curriculum_rail_width = 360.0;
            tut.files_pane_width = 260.0;
            tut.constrained_rail_cap = None;
            tut.last_resized_pane = Some(TutorialResizeTarget::FilesPane);
            cx.notify();
        });
    });
    draw_frames(visual_cx, 2);
    let layout_1005 =
        visual_cx.update(|window, cx| tut_entity.read(cx).effective_pane_layout(window));
    let rail_1005 = layout_1005.curriculum_rail.expect("rail 1005");
    let files_1005 = layout_1005.files_pane.expect("files 1005");
    let h1005_x = px(Metrics::SIDEBAR_W + rail_1005 + files_1005);
    visual_cx.simulate_mouse_down(
        point(h1005_x, px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_move(
        point(h1005_x - px(20.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    draw_frames(visual_cx, 1);
    visual_cx.update(|_window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_sidebar_collapsed(true, cx);
            cx.notify();
        });
    });
    draw_frames(visual_cx, 1);
    visual_cx.update(|_window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_sidebar_collapsed(false, cx);
            cx.notify();
        });
    });
    draw_frames(visual_cx, 1);
    visual_cx.simulate_mouse_move(
        point(h1005_x - px(15.), px(300.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    visual_cx.simulate_mouse_up(
        point(h1005_x - px(15.), px(300.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    draw_frames(visual_cx, 2);
    let after_1005 =
        visual_cx.update(|window, cx| tut_entity.read(cx).effective_pane_layout(window));
    let rail_after_1005 = after_1005.curriculum_rail.expect("rail after 1005");
    let files_after_1005 = after_1005.files_pane.expect("files after 1005");
    assert!(
        (rail_after_1005 - 290.0).abs() <= 1.5,
        "expired locked_rail must not snap rail back to 270px (got {rail_after_1005})"
    );
    assert!(
        (files_after_1005 - 240.0).abs() <= 1.5,
        "Files divider must stay near 240px instead of jumping left (got {files_after_1005})"
    );

    // #967: Mode shortcuts on Overview do not mutate code_mode or clear Forward history.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Guided, window, cx);
            tut.select_overview(window, cx);
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
            assert!(tut.go_back(window, cx));
            assert!(tut.go_back(window, cx));
            assert_eq!(tut.selection, super::TutorialSelection::Overview);
            assert_eq!(tut.code_mode, TutorialCodeMode::Guided);
            assert!(tut.can_go_forward());
            let back_before = tut.can_go_back();
            tut.set_code_mode(TutorialCodeMode::Full, window, cx);
            assert_eq!(tut.code_mode, TutorialCodeMode::Guided);
            assert_eq!(tut.can_go_back(), back_before);
            assert!(tut.can_go_forward());
            assert!(tut.go_forward(window, cx));
            assert_eq!(tut.selection, super::TutorialSelection::Step(1));
        });
    });
}

#[gpui::test]
fn tutorial_guided_diff_scroll_isolation_and_fold_shrink(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, px};
    use std::cell::Cell;

    let (h, visual_cx) = open_connected_shell(cx);

    let tall_after = (1..=60)
        .map(|i| format!("pub fn line_{i}() -> i32 {{ {i} }}"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let tall_unified = {
        let mut s = String::from("--- /dev/null\n+++ b/src/tut.rs\n@@ -0,0 +1,60 @@\n");
        for i in 1..=60 {
            s.push_str(&format!("+pub fn line_{i}() -> i32 {{ {i} }}\n"));
        }
        s
    };
    let long_after_md = (1..=40)
        .map(|i| format!("- Explanation line {i} to make the outer tutorial page overflow."))
        .collect::<Vec<_>>()
        .join("\n");

    {
        let mut guard = h.server.state.lock().expect("lock state");
        let detail = guard.detail_by_id.get_mut("tut_1").expect("tut_1");
        detail.steps[0].sections[0].start_line = 1;
        detail.steps[0].sections[0].end_line = 60;
        detail.steps[0].sections[0].after_md = long_after_md;
        guard.step_files.insert(
            StepFileCacheKey {
                tutorial_id: "tut_1".to_string(),
                step_index: 1,
            },
            vec![pb::TutorialFile {
                id: 1001,
                tutorial_id: "tut_1".to_string(),
                step_index: 1,
                path: "src/tut.rs".to_string(),
                change_type: pb::FileChangeType::Added as i32,
                language: "rust".to_string(),
                added_lines: 60,
                deleted_lines: 0,
                before_content: String::new(),
                after_content: tall_after,
                unified_diff: tall_unified,
            }],
        );
    }

    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail");
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Guided, window, cx);
        });
    });
    pump_until(visual_cx, "step 1 guided diff ready", || {
        visual_cx.read_entity(&tut_entity, |tut, _| !tut.guided_diffs.is_empty())
    });
    draw_frames(visual_cx, 3);

    let (guided_diff_state, guided_handle) = visual_cx.read_entity(&tut_entity, |tut, _| {
        let cached = tut.guided_diffs.values().next().expect("guided diff");
        (cached.diff_state.clone(), tut.guided_scroll_handle.clone())
    });
    let header_bounds = visual_cx
        .debug_bounds("code-diff-file-header-0")
        .expect("code-diff-file-header-0 bounds");
    let win_h = visual_cx.update(|window, _| window.viewport_size().height);
    // Scroll the outer page so the Guided Diff header sits comfortably inside the live window.
    let target_scroll_y = (px(160.) - header_bounds.origin.y).min(px(0.));
    visual_cx.update(|window, _| {
        guided_handle.set_offset(gpui::point(px(0.), target_scroll_y));
        window.refresh();
    });
    draw_frames(visual_cx, 2);

    let (expanded_viewport_h, vp_bounds) = visual_cx.read_entity(&guided_diff_state, |s, _| {
        let vb = s.viewport_bounds();
        (vb.size.height, vb)
    });
    assert!(
        expanded_viewport_h > px(400.),
        "expected tall guided diff viewport, got {expanded_viewport_h:?}"
    );
    let inside_diff = vp_bounds.center();
    assert!(
        inside_diff.y < win_h,
        "expected inside_diff to be visible in window, got {inside_diff:?} (win_h={win_h:?}, vp={vp_bounds:?})"
    );

    // 1. Vertical scroll over overflowing inner Diff must scroll the inner Diff without moving the parent page.
    let guided_y_before = guided_handle.offset().y;
    let top_before = visual_cx.read_entity(&guided_diff_state, |s, _| s.scroll_top());
    visual_cx.simulate_event(gpui::ScrollEvent {
        position: inside_diff,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-240.))),
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    draw_frames(visual_cx, 2);
    let top_after = visual_cx.read_entity(&guided_diff_state, |s, _| s.scroll_top());
    assert!(
        top_after.item_ix > top_before.item_ix
            || (top_after.item_ix == top_before.item_ix
                && top_after.offset_in_item > top_before.offset_in_item),
        "inner guided diff must scroll vertically (before={top_before:?}, after={top_after:?}, header={header_bounds:?}, vp={vp_bounds:?}, inside={inside_diff:?}, guided_y={:?})",
        guided_handle.offset().y
    );
    assert_eq!(
        guided_handle.offset().y,
        guided_y_before,
        "parent guided scroll container must stay put while inner diff scrolls"
    );

    // 2. Scroll inner Diff to bottom edge; stop once further downward scroll chains to the parent page.
    let mut chained = false;
    for _ in 0..20 {
        visual_cx.simulate_event(gpui::ScrollEvent {
            position: inside_diff,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-400.))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 1);
        if guided_handle.offset().y < guided_y_before {
            chained = true;
            break;
        }
    }
    assert!(
        chained,
        "scroll event at inner diff bottom edge must chain to parent guided page (before={guided_y_before:?}, after={:?})",
        guided_handle.offset().y
    );

    // 3. Re-position header into the visible window, click the fold midpoint, and assert immediate notify before frames.
    visual_cx.update(|window, cx| {
        guided_handle.set_offset(gpui::point(px(0.), target_scroll_y));
        guided_diff_state.update(cx, |s, cx| {
            s.restore_scroll_top(
                gpui::ListOffset {
                    item_ix: 0,
                    offset_in_item: px(0.),
                },
                cx,
            );
        });
        window.refresh();
    });
    draw_frames(visual_cx, 2);

    let notify_count = Rc::new(Cell::new(0usize));
    let notify_ref = Rc::clone(&notify_count);
    let _obs = visual_cx.update(|_, cx| {
        cx.observe(&tut_entity, move |_, _| {
            notify_ref.set(notify_ref.get() + 1);
        })
    });
    let count_before = notify_count.get();
    let header_before_collapse = visual_cx
        .debug_bounds("code-diff-file-header-0")
        .expect("header bounds before collapse");
    let collapse_click = gpui::point(
        header_before_collapse.origin.x + px(24.),
        header_before_collapse.origin.y + header_before_collapse.size.height / 2.0,
    );
    visual_cx.simulate_mouse_down(collapse_click, MouseButton::Left, Modifiers::none());
    visual_cx.simulate_mouse_up(collapse_click, MouseButton::Left, Modifiers::none());
    assert!(
        notify_count.get() > count_before,
        "folding guided diff must immediately notify TutorialDetailView before drawing frames"
    );
    draw_frames(visual_cx, 3);

    let (collapsed, collapsed_viewport_h) = visual_cx.read_entity(&guided_diff_state, |s, _| {
        (s.is_file_collapsed_at(0), s.viewport_bounds().size.height)
    });
    assert!(
        collapsed,
        "guided diff file 0 must be collapsed after click"
    );
    assert!(
        collapsed_viewport_h < px(80.),
        "collapsed guided diff viewport must shrink below 80px (expanded={expanded_viewport_h:?}, collapsed={collapsed_viewport_h:?})"
    );

    // 4. Re-expand the collapsed header and assert immediate notify + restored height.
    let count_before_expand = notify_count.get();
    let header_after_collapse = visual_cx
        .debug_bounds("code-diff-file-header-0")
        .expect("header bounds after collapse");
    let expand_click = gpui::point(
        header_after_collapse.origin.x + px(24.),
        header_after_collapse.origin.y + header_after_collapse.size.height / 2.0,
    );
    visual_cx.simulate_mouse_down(expand_click, MouseButton::Left, Modifiers::none());
    visual_cx.simulate_mouse_up(expand_click, MouseButton::Left, Modifiers::none());
    assert!(
        notify_count.get() > count_before_expand,
        "re-expanding guided diff must immediately notify TutorialDetailView before drawing frames"
    );
    draw_frames(visual_cx, 3);

    let (reexpanded_collapsed, reexpanded_viewport_h) = visual_cx
        .read_entity(&guided_diff_state, |s, _| {
            (s.is_file_collapsed_at(0), s.viewport_bounds().size.height)
        });
    assert!(
        !reexpanded_collapsed,
        "guided diff file 0 must be expanded after second click"
    );
    assert!(
        reexpanded_viewport_h > px(400.),
        "re-expanded guided diff viewport must restore tall height (got {reexpanded_viewport_h:?})"
    );
}

#[gpui::test]
fn tutorial_diff_observers_gate_by_active_mode_and_step(cx: &mut TestAppContext) {
    use std::cell::Cell;

    let (h, visual_cx) = open_connected_shell(cx);
    visual_cx.update(|window, cx| {
        h.shell.update(cx, |shell, cx| {
            shell.navigate(
                AppRoute::TutorialDetail {
                    id: "tut_1".to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(visual_cx, "tut_1 loaded", || {
        visual_cx.read_entity(&h.shell, |shell, cx| {
            shell
                .tutorial_detail
                .as_ref()
                .is_some_and(|d| d.read(cx).detail.is_some())
        })
    });
    let tut_entity = visual_cx
        .read_entity(&h.shell, |shell, _| shell.tutorial_detail.clone())
        .expect("tutorial detail");
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_step(1, window, cx);
            tut.set_code_mode(TutorialCodeMode::Guided, window, cx);
        });
    });
    pump_until(visual_cx, "step 1 guided diff ready", || {
        visual_cx.read_entity(&tut_entity, |tut, _| !tut.guided_diffs.is_empty())
    });

    let (diff_state, guided_diff_state) = visual_cx.read_entity(&tut_entity, |tut, _| {
        let cached = tut.guided_diffs.values().next().expect("guided diff");
        (tut.diff_state.clone(), cached.diff_state.clone())
    });
    let notify_count = Rc::new(Cell::new(0usize));
    let notify_ref = Rc::clone(&notify_count);
    let _obs = visual_cx.update(|_, cx| {
        cx.observe(&tut_entity, move |_, _| {
            notify_ref.set(notify_ref.get() + 1);
        })
    });

    // Active Guided mode on Step(1): guided_diff_state notifies, self.diff_state stays quiet.
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        guided_diff_state.update(cx, |s, cx| s.set_context_lines(Some(5), cx));
    });
    assert!(
        notify_count.get() > before,
        "active guided diff observer must notify immediately"
    );
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        diff_state.update(cx, |s, cx| s.set_context_lines(Some(5), cx));
    });
    assert_eq!(
        notify_count.get(),
        before,
        "inactive self.diff_state must not notify in Guided mode"
    );

    // Active Diff mode on Step(1): self.diff_state notifies, Step(1) guided_diff_state stays quiet.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_code_mode(TutorialCodeMode::Diff, window, cx);
        });
    });
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        diff_state.update(cx, |s, cx| s.set_context_lines(Some(8), cx));
    });
    assert!(
        notify_count.get() > before,
        "active Diff-mode observer must notify immediately"
    );
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        guided_diff_state.update(cx, |s, cx| s.set_context_lines(Some(8), cx));
    });
    assert_eq!(
        notify_count.get(),
        before,
        "inactive guided_diff_state must not notify in Diff mode on Step(1)"
    );

    // Active Full mode on Step(1): self.diff_state notifies, Step(1) guided_diff_state stays quiet.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_code_mode(TutorialCodeMode::Full, window, cx);
        });
    });
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        diff_state.update(cx, |s, cx| s.set_context_lines(Some(6), cx));
    });
    assert!(
        notify_count.get() > before,
        "active Full-mode observer must notify immediately"
    );
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        guided_diff_state.update(cx, |s, cx| s.set_context_lines(Some(6), cx));
    });
    assert_eq!(
        notify_count.get(),
        before,
        "inactive guided_diff_state must not notify in Full mode on Step(1)"
    );

    // Guided mode on Step(2): Step(1)'s guided_diff_state stays quiet (isolates step check).
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.set_code_mode(TutorialCodeMode::Guided, window, cx);
            tut.select_step(2, window, cx);
        });
    });
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        guided_diff_state.update(cx, |s, cx| s.set_context_lines(Some(4), cx));
    });
    assert_eq!(
        notify_count.get(),
        before,
        "Step(1) guided_diff_state must not notify while viewing Step(2) in Guided mode"
    );

    // Overview: both diff_state and cached guided_diffs stay quiet.
    visual_cx.update(|window, cx| {
        tut_entity.update(cx, |tut, cx| {
            tut.select_overview(window, cx);
        });
    });
    let before = notify_count.get();
    visual_cx.update(|_, cx| {
        diff_state.update(cx, |s, cx| s.set_context_lines(Some(3), cx));
        guided_diff_state.update(cx, |s, cx| s.set_context_lines(Some(3), cx));
    });
    assert_eq!(
        notify_count.get(),
        before,
        "inactive diff observers must not notify on Tutorial Overview"
    );
}
