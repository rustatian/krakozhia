use std::cell::RefCell;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::{Root, WindowExt as _};
use prost_types::Timestamp;
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::codec::CompressionEncoding;
use tonic::codegen::BoxStream;
use tonic::{Request, Response, Status};

use super::learnings_view::ActiveLearningPanel;
use super::*;
use crate::api::{ConnectionConfig, ConnectionState, GrpcClient, ResourceItem};
use crate::pb;
use crate::pb::knowledge_service_server::{KnowledgeService, KnowledgeServiceServer};
use crate::pb::ops_service_server::{OpsService, OpsServiceServer};
use crate::pb::review_service_server::{ReviewService, ReviewServiceServer};
use crate::pb::tutorial_service_server::{TutorialService, TutorialServiceServer};
use crate::pb::workspace_service_server::{WorkspaceService, WorkspaceServiceServer};
use crate::state::{AppRoute, DesktopSettings};
use crate::test_support::{draw_frames, pump_until};
use crate::theme::{ThemePreference, apply_theme, register_bundled_fonts};
use crate::ui::review::valid_http_url;
use crate::ui::{AppShell, bind_keys};

const VALID_TOKEN: &str = "krakozhia-kb-test-token";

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

fn ts(secs: i64) -> Timestamp {
    Timestamp {
        seconds: secs,
        nanos: 0,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedDocumentCall {
    id: String,
    revision: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedLinkCall {
    target_kind: i32,
    target_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedRelatedCall {
    kind: i32,
    id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedNoteUpdate {
    revision: i32,
    content_md: String,
}

struct StreamActiveGuard {
    counter: Arc<AtomicU32>,
}

impl StreamActiveGuard {
    fn acquire(counter: Arc<AtomicU32>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self { counter }
    }
}

impl Drop for StreamActiveGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct HeldStatusGate {
    target_id: String,
    entered: Arc<AtomicBool>,
    release: watch::Receiver<bool>,
}

#[derive(Default)]
struct MockKbState {
    project_details: HashMap<String, pb::GetProjectDetailResponse>,
    documents_by_rev: HashMap<String, Vec<pb::Document>>,
    notes: HashMap<String, pb::Note>,
    links: HashMap<String, Vec<pb::RecordLink>>,
    related: HashMap<String, pb::FindRelatedResponse>,
    instructions: Vec<pb::GlobalInstructions>,
    prompts: pb::GetPromptsResponse,
    jobs: Vec<pb::EnrichmentJob>,
    learnings: Vec<pb::Learning>,
    overlaps: HashMap<String, Vec<pb::SimilarLearningRef>>,
    resources: Vec<pb::Resource>,
    reviews: Vec<pb::ReviewSummary>,
    tutorials: Vec<pb::TutorialSummary>,
    workspace_snapshot: pb::WorkspaceSnapshot,
    workspace_subscribers: Vec<mpsc::UnboundedSender<Result<pb::WatchWorkspaceResponse, Status>>>,
    jobs_subscribers: Vec<mpsc::UnboundedSender<Result<pb::WatchJobsResponse, Status>>>,
    next_workspace_seq: u64,
    next_resource_id: u32,
    next_learning_id: u32,
    fail_next_save_instructions: bool,
    fail_next_list_learnings: bool,
    fail_next_list_resources: bool,
    held_status: Option<HeldStatusGate>,
    project_detail_calls: Vec<String>,
    document_calls: Vec<RecordedDocumentCall>,
    link_calls: Vec<RecordedLinkCall>,
    related_calls: Vec<RecordedRelatedCall>,
    note_calls: Vec<String>,
    get_instructions_calls: Vec<i32>,
    save_instructions_calls: Vec<RecordedNoteUpdate>,
    get_prompts_calls: usize,
    list_jobs_calls: Vec<pb::ListJobsRequest>,
    watch_jobs_calls: Vec<pb::WatchJobsRequest>,
    list_learnings_calls: Vec<pb::ListLearningsRequest>,
    save_learning_calls: Vec<pb::SaveLearningRequest>,
    update_scope_calls: Vec<pb::UpdateLearningScopeRequest>,
    draft_merge_calls: Vec<Vec<String>>,
    apply_merge_calls: Vec<pb::ApplyLearningMergeRequest>,
    delete_learning_calls: Vec<String>,
    list_resources_calls: Vec<pb::ListResourcesRequest>,
    save_resource_calls: Vec<pb::SaveResourceRequest>,
    delete_resource_calls: Vec<String>,
    list_reviews_calls: Vec<pb::ListReviewsRequest>,
    list_tutorials_calls: Vec<pb::ListTutorialsRequest>,
}

impl MockKbState {
    fn fixture() -> Self {
        let now_ts = ts(1_797_640_000);
        let doc1_r1 = pb::Document {
            id: "doc-1".to_string(),
            project: "alpha".to_string(),
            name: "arch-plan".to_string(),
            doc_type: "spec".to_string(),
            title: "Architecture Plan".to_string(),
            summary: "Initial gRPC architecture".to_string(),
            tags: vec!["grpc".to_string()],
            current_revision: 2,
            revision: 1,
            content_md: "# Architecture r1\nInitial content.".to_string(),
            source_agent: "planner".to_string(),
            created_at: Some(ts(1_797_630_000)),
            updated_at: Some(ts(1_797_635_000)),
        };
        let doc1_r2 = pb::Document {
            revision: 2,
            content_md: "# Architecture r2\nUpdated streaming spec.".to_string(),
            updated_at: Some(now_ts),
            ..doc1_r1.clone()
        };
        let doc2 = pb::Document {
            id: "doc-2".to_string(),
            project: "alpha".to_string(),
            name: "locking-spec".to_string(),
            doc_type: "design".to_string(),
            title: "Locking Spec".to_string(),
            summary: "Advisory locks".to_string(),
            tags: vec!["storage".to_string()],
            current_revision: 1,
            revision: 1,
            content_md: "# Locking Spec".to_string(),
            source_agent: "planner".to_string(),
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };
        let note1 = pb::Note {
            id: "note-1".to_string(),
            project: "alpha".to_string(),
            note_type: "decision".to_string(),
            name: "Locking Decision".to_string(),
            description: "Keep Postgres advisory locks".to_string(),
            summary: "Decision note".to_string(),
            tags: vec!["postgres".to_string()],
            content: "# Locking Decision\nUse transaction-scoped locks.".to_string(),
            content_hash: "abc123".to_string(),
            source_agent: "architect".to_string(),
            updated_at: Some(now_ts),
        };
        let benchmark1 = pb::Benchmark {
            id: 1,
            project: "alpha".to_string(),
            suite: "grpc".to_string(),
            metric: "p99_ms".to_string(),
            value: 12.4,
            unit: "ms".to_string(),
            baseline_id: None,
            delta_pct: Some(-18.5),
            git_commit: "abcdef1".to_string(),
            branch: "main".to_string(),
            environment: "macOS".to_string(),
            status: pb::BenchmarkStatus::Kept as i32,
            notes: "Improved stream framing".to_string(),
            document_id: Some("doc-1".to_string()),
            source_agent: "bench".to_string(),
            recorded_at: Some(now_ts),
        };
        let review1 = pb::ReviewSummary {
            url: "https://kb.example/reviews/rev-1".to_string(),
            review: Some(pb::Review {
                id: "rev-1".to_string(),
                project: "alpha".to_string(),
                repo_full_name: "rustatian/alpha".to_string(),
                title: "Refactor gRPC client".to_string(),
                branch: "feat/grpc".to_string(),
                base_ref: "main".to_string(),
                base_sha: "0001111".to_string(),
                design_doc_id: String::new(),
                status: pb::ReviewStatus::Open as i32,
                current_revision: 1,
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            }),
            file_count: 3,
            added_lines: 42,
            deleted_lines: 10,
            open_comment_count: 1,
            latest_revision_status: pb::RevisionStatus::Ready as i32,
            audit_summary: None,
        };
        let tut1 = pb::TutorialSummary {
            url: "https://kb.example/tutorials/tut-1".to_string(),
            tutorial: Some(pb::Tutorial {
                id: "tut-1".to_string(),
                review_id: Some("rev-1".to_string()),
                project: "alpha".to_string(),
                title: "Tour gRPC Changes".to_string(),
                subtitle: "Walkthrough".to_string(),
                language: "rust".to_string(),
                status: pb::TutorialStatus::Ready as i32,
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
                ..Default::default()
            }),
            step_count: 2,
            completed_step_count: 1,
            open_comment_count: 0,
        };
        let learning1 = pb::Learning {
            id: "learn-1".to_string(),
            project: "alpha".to_string(),
            languages: vec!["rust".to_string()],
            category: pb::LearningCategory::Engineering as i32,
            title: "Use named structs".to_string(),
            content: "Avoid multi-field tuples.".to_string(),
            evidence: "PR review comment".to_string(),
            status: pb::LearningStatus::Candidate as i32,
            source_agent: "human".to_string(),
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };
        let learning2 = pb::Learning {
            id: "learn-2".to_string(),
            project: "alpha".to_string(),
            languages: vec!["rust".to_string()],
            category: pb::LearningCategory::Engineering as i32,
            title: "Name helper outputs".to_string(),
            content: "Use helper structs for paired return values.".to_string(),
            evidence: "Clippy audit".to_string(),
            status: pb::LearningStatus::Active as i32,
            source_agent: "agent".to_string(),
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };
        let res1 = pb::Resource {
            id: "res-1".to_string(),
            project: "alpha".to_string(),
            languages: vec!["rust".to_string()],
            topics: vec!["gpui".to_string()],
            title: "GPUI Book".to_string(),
            url: "https://zed.dev/docs".to_string(),
            when_to_read: "When building desktop panels".to_string(),
            notes: "Covers entities and focus".to_string(),
            source_agent: "human".to_string(),
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        };
        let job1 = pb::EnrichmentJob {
            id: 101,
            job_type: "embed_doc".to_string(),
            target_kind: "doc".to_string(),
            target_id: "doc-1".to_string(),
            project: "alpha".to_string(),
            status: pb::JobStatus::Running as i32,
            attempts: 1,
            last_error: String::new(),
            lease_owner: "worker-1".to_string(),
            lease_expires_at: None,
            created_at: Some(now_ts),
            run_after: None,
            updated_at: Some(now_ts),
        };
        let job2 = pb::EnrichmentJob {
            id: 102,
            job_type: "sync_repo".to_string(),
            target_kind: "note".to_string(),
            target_id: "note-1".to_string(),
            project: "alpha".to_string(),
            status: pb::JobStatus::Failed as i32,
            attempts: 3,
            last_error: "timeout waiting for embedding".to_string(),
            lease_owner: String::new(),
            lease_expires_at: None,
            created_at: Some(now_ts),
            run_after: None,
            updated_at: Some(now_ts),
        };

        let mut project_details = HashMap::new();
        project_details.insert(
            "alpha".to_string(),
            pb::GetProjectDetailResponse {
                project: "alpha".to_string(),
                documents: vec![doc1_r2.clone(), doc2.clone()],
                notes: vec![note1.clone()],
                benchmarks: vec![benchmark1],
                github_repos: vec![pb::GitHubRepo {
                    full_name: "rustatian/alpha".to_string(),
                    owner: "rustatian".to_string(),
                    name: "alpha".to_string(),
                    project: "alpha".to_string(),
                    description: "Alpha repo".to_string(),
                    is_private: false,
                    is_archived: false,
                    has_discussions: true,
                    pushed_at: Some(now_ts),
                    last_synced_at: Some(now_ts),
                    sync_hash: "h1".to_string(),
                    updated_at: Some(now_ts),
                    ..Default::default()
                }],
                github_items: vec![pb::GitHubItem {
                    id: "gh-1".to_string(),
                    repo_full_name: "rustatian/alpha".to_string(),
                    owner: "rustatian".to_string(),
                    project: "alpha".to_string(),
                    kind: "pr".to_string(),
                    number: 42,
                    state: "open".to_string(),
                    issue_type: String::new(),
                    title: "Add live stream".to_string(),
                    body: String::new(),
                    labels: vec!["desktop".to_string()],
                    milestone_title: String::new(),
                    parent_number: None,
                    sub_issues_total: 0,
                    sub_issues_completed: 0,
                    url: "https://github.com/rustatian/alpha/pull/42".to_string(),
                    content_hash: "gh1".to_string(),
                    github_created_at: Some(now_ts),
                    github_updated_at: Some(now_ts),
                    synced_at: Some(now_ts),
                    ..Default::default()
                }],
                reviews: vec![review1.clone()],
                tutorials: vec![tut1.clone()],
                resources: vec![res1.clone()],
                jobs: vec![job1.clone(), job2.clone()],
            },
        );

        let mut documents_by_rev = HashMap::new();
        documents_by_rev.insert("doc-1".to_string(), vec![doc1_r1, doc1_r2]);
        documents_by_rev.insert("doc-2".to_string(), vec![doc2]);

        let mut notes = HashMap::new();
        notes.insert("note-1".to_string(), note1);

        let mut links = HashMap::new();
        links.insert(
            "doc-1".to_string(),
            vec![pb::RecordLink {
                id: 11,
                source_kind: "note".to_string(),
                source_id: "note-1".to_string(),
                target_kind: "doc".to_string(),
                target_id: "doc-1".to_string(),
                relation: "references".to_string(),
                source: "human".to_string(),
                note: "Linked from locking decision".to_string(),
                created_at: Some(now_ts),
            }],
        );
        links.insert(
            "note-1".to_string(),
            vec![pb::RecordLink {
                id: 12,
                source_kind: "doc".to_string(),
                source_id: "doc-2".to_string(),
                target_kind: "note".to_string(),
                target_id: "note-1".to_string(),
                relation: "implements".to_string(),
                source: "human".to_string(),
                note: "Locking spec".to_string(),
                created_at: Some(now_ts),
            }],
        );

        let mut related = HashMap::new();
        related.insert(
            "doc-1".to_string(),
            pb::FindRelatedResponse {
                kind: "doc".to_string(),
                id: "doc-1".to_string(),
                graph_links: vec![pb::RelatedRecord {
                    kind: "note".to_string(),
                    id: "note-1".to_string(),
                    project: "alpha".to_string(),
                    r#type: "decision".to_string(),
                    state: String::new(),
                    title: "Locking Decision".to_string(),
                    relation: "references".to_string(),
                    direction: "incoming".to_string(),
                    depth: 1,
                    note: String::new(),
                    distance: None,
                    url: String::new(),
                }],
                semantic_neighbors: vec![pb::RelatedRecord {
                    kind: "doc".to_string(),
                    id: "doc-2".to_string(),
                    project: "alpha".to_string(),
                    r#type: "design".to_string(),
                    state: String::new(),
                    title: "Locking Spec".to_string(),
                    relation: String::new(),
                    direction: String::new(),
                    depth: 1,
                    note: String::new(),
                    distance: Some(0.18),
                    url: String::new(),
                }],
            },
        );
        related.insert(
            "note-1".to_string(),
            pb::FindRelatedResponse {
                kind: "note".to_string(),
                id: "note-1".to_string(),
                graph_links: vec![pb::RelatedRecord {
                    kind: "doc".to_string(),
                    id: "doc-2".to_string(),
                    project: "alpha".to_string(),
                    r#type: "design".to_string(),
                    state: String::new(),
                    title: "Locking Spec".to_string(),
                    relation: "implements".to_string(),
                    direction: "outgoing".to_string(),
                    depth: 1,
                    note: String::new(),
                    distance: None,
                    url: String::new(),
                }],
                semantic_neighbors: Vec::new(),
            },
        );

        let instructions = vec![
            pb::GlobalInstructions {
                revision: 1,
                content_md: "# Rules v1\nOld rule.".to_string(),
                content_hash: "hash-r1".to_string(),
                source_agent: "system".to_string(),
                created_at: Some(ts(1_797_620_000)),
            },
            pb::GlobalInstructions {
                revision: 2,
                content_md: "# Initial rules\nAlways sign commits.".to_string(),
                content_hash: "hash-r2".to_string(),
                source_agent: "human".to_string(),
                created_at: Some(now_ts),
            },
        ];

        let prompts = pb::GetPromptsResponse {
            templates: vec![
                pb::PromptTemplate {
                    id: "r1-correctness".to_string(),
                    title: "Round 1 Correctness".to_string(),
                    description: "Audits correctness and edge cases".to_string(),
                    body_md: "Check Rust error handling and lifetimes.".to_string(),
                    category: "review".to_string(),
                },
                pb::PromptTemplate {
                    id: "r2-security".to_string(),
                    title: "Round 2 Security".to_string(),
                    description: "Audits auth and input safety".to_string(),
                    body_md: "Verify URL validation.".to_string(),
                    category: "tutorial".to_string(),
                },
            ],
            skills: vec![pb::BuiltinInjectedSkill {
                name: "rust-gpui-review".to_string(),
                description: "Checks GPUI entity ownership".to_string(),
                content_md: "Never clone channels across dead tasks.".to_string(),
            }],
            review_skills: vec![
                pb::ReviewSkillSummary {
                    name: "scoped-rust".to_string(),
                    description: "Audit unsafe Rust code".to_string(),
                    project: "rapira".to_string(),
                    languages: vec!["rust".to_string()],
                    path_patterns: vec!["crates/**".to_string()],
                    lenses: vec!["correctness-security".to_string()],
                    enabled: true,
                    has_overlay: true,
                    file_count: 2,
                    total_bytes: 2048,
                },
                pb::ReviewSkillSummary {
                    name: "legacy-docs".to_string(),
                    description: "Archived docs rule".to_string(),
                    project: String::new(),
                    languages: Vec::new(),
                    path_patterns: Vec::new(),
                    lenses: Vec::new(),
                    enabled: false,
                    has_overlay: false,
                    file_count: 1,
                    total_bytes: 256,
                },
            ],
        };

        let mut overlaps = HashMap::new();
        overlaps.insert(
            "learn-1".to_string(),
            vec![pb::SimilarLearningRef {
                id: "learn-2".to_string(),
                project: "alpha".to_string(),
                status: pb::LearningStatus::Active as i32,
                title: "Name helper outputs".to_string(),
                distance: 0.14,
            }],
        );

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
                active_review_agents: 1,
                online_tutorial_workers: 1,
                sampled_at: Some(now_ts),
                ..Default::default()
            }),
            stats: Some(pb::StoreStats {
                documents: 2,
                notes: 1,
                learnings: 2,
                candidate_learnings: 1,
                resources: 1,
                reviews: 1,
                ..Default::default()
            }),
            reviews: vec![review1.clone()],
            candidate_learnings: vec![learning1.clone()],
            tutorials: vec![tut1.clone()],
            projects: vec![pb::WorkspaceProjectSummary {
                project: "alpha".to_string(),
                documents: 2,
                notes: 1,
                active_learnings: 1,
                candidate_learnings: 1,
                open_reviews: 1,
                active_tutorials: 1,
                active_jobs: 1,
                failed_jobs: 1,
                benchmarks: 1,
                last_updated_at: Some(now_ts),
                ..Default::default()
            }],
            jobs: Some(pb::WorkspaceJobsSnapshot {
                jobs: vec![job1.clone(), job2.clone()],
                counts_by_status: HashMap::from([
                    ("running".to_string(), 1),
                    ("failed".to_string(), 1),
                ]),
                sampled_at: Some(now_ts),
            }),
            recent_activity: Vec::new(),
        };

        Self {
            project_details,
            documents_by_rev,
            notes,
            links,
            related,
            instructions,
            prompts,
            jobs: vec![job1, job2],
            learnings: vec![learning1, learning2],
            overlaps,
            resources: vec![res1],
            reviews: vec![review1],
            tutorials: vec![tut1],
            workspace_snapshot,
            workspace_subscribers: Vec::new(),
            jobs_subscribers: Vec::new(),
            next_workspace_seq: 2,
            next_resource_id: 2,
            next_learning_id: 3,
            fail_next_save_instructions: false,
            fail_next_list_learnings: false,
            fail_next_list_resources: false,
            ..Default::default()
        }
    }
}

struct FilteredJobsPage {
    jobs: Vec<pb::EnrichmentJob>,
    counts_by_status: HashMap<String, i64>,
}

fn filter_jobs_for_request(
    jobs: &[pb::EnrichmentJob],
    project: &str,
    status: i32,
) -> FilteredJobsPage {
    let mut counts_by_status: HashMap<String, i64> = HashMap::new();
    let mut filtered = Vec::new();
    for job in jobs {
        if !project.is_empty() && job.project != project {
            continue;
        }
        if let Some(key) = match pb::JobStatus::try_from(job.status) {
            Ok(pb::JobStatus::Pending) => Some("pending"),
            Ok(pb::JobStatus::Running) => Some("running"),
            Ok(pb::JobStatus::Done) => Some("done"),
            Ok(pb::JobStatus::Failed) => Some("failed"),
            _ => None,
        } {
            *counts_by_status.entry(key.to_string()).or_insert(0) += 1;
        }
        if status == pb::JobStatus::Unspecified as i32 || job.status == status {
            filtered.push(job.clone());
        }
    }
    FilteredJobsPage {
        jobs: filtered,
        counts_by_status,
    }
}

struct MockOps {
    state: Arc<Mutex<MockKbState>>,
    active_watch_jobs_streams: Arc<AtomicU32>,
    shutdown: watch::Receiver<bool>,
}

#[tonic::async_trait]
impl OpsService for MockOps {
    async fn get_meta(
        &self,
        request: Request<pb::GetMetaRequest>,
    ) -> Result<Response<pb::GetMetaResponse>, Status> {
        require_bearer(&request)?;
        let stats = self
            .state
            .lock()
            .expect("lock state")
            .workspace_snapshot
            .stats
            .clone();
        Ok(Response::new(pb::GetMetaResponse {
            version: "0.9.0-test".to_string(),
            public_url: "https://kb.example".to_string(),
            temporal_ui_url: "https://temporal.example".to_string(),
            inference_enabled: true,
            github_sync_enabled: true,
            temporal_enabled: true,
            database_status: "ok".to_string(),
            inference_status: "ok".to_string(),
            stats,
            ..Default::default()
        }))
    }

    async fn get_prompts(
        &self,
        request: Request<pb::GetPromptsRequest>,
    ) -> Result<Response<pb::GetPromptsResponse>, Status> {
        require_bearer(&request)?;
        let mut guard = self.state.lock().expect("lock state");
        guard.get_prompts_calls += 1;
        Ok(Response::new(guard.prompts.clone()))
    }

    async fn list_jobs(
        &self,
        request: Request<pb::ListJobsRequest>,
    ) -> Result<Response<pb::ListJobsResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let guard = {
            let mut guard = self.state.lock().expect("lock state");
            guard.list_jobs_calls.push(req.clone());
            guard
        };
        let page = filter_jobs_for_request(&guard.jobs, &req.project, req.status);
        Ok(Response::new(pb::ListJobsResponse {
            jobs: page.jobs,
            counts_by_status: page.counts_by_status,
        }))
    }

    async fn watch_jobs(
        &self,
        request: Request<pb::WatchJobsRequest>,
    ) -> Result<Response<BoxStream<pb::WatchJobsResponse>>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let (push_tx, mut push_rx) = mpsc::unbounded_channel();
        {
            let mut guard = self.state.lock().expect("lock state");
            guard.watch_jobs_calls.push(req.clone());
            let page = filter_jobs_for_request(&guard.jobs, &req.project, req.status);
            let _ = push_tx.send(Ok(pb::WatchJobsResponse {
                jobs: page.jobs,
                counts_by_status: page.counts_by_status,
                sampled_at: Some(ts(1_797_640_000)),
            }));
            guard.jobs_subscribers.push(push_tx);
        }

        let (stream_tx, stream_rx) = mpsc::channel(16);
        let active_counter = Arc::clone(&self.active_watch_jobs_streams);
        let mut shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            let _guard = StreamActiveGuard::acquire(active_counter);
            while !*shutdown.borrow() {
                tokio::select! {
                    _ = stream_tx.closed() => break,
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

struct MockKnowledge {
    state: Arc<Mutex<MockKbState>>,
}

#[tonic::async_trait]
impl KnowledgeService for MockKnowledge {
    async fn get_project_detail(
        &self,
        request: Request<pb::GetProjectDetailRequest>,
    ) -> Result<Response<pb::GetProjectDetailResponse>, Status> {
        require_bearer(&request)?;
        let project = request.into_inner().project;
        let mut guard = self.state.lock().expect("lock state");
        guard.project_detail_calls.push(project.clone());
        guard
            .project_details
            .get(&project)
            .cloned()
            .map(Response::new)
            .ok_or_else(|| Status::not_found(format!("project '{project}' not found")))
    }

    async fn get_document(
        &self,
        request: Request<pb::GetDocumentRequest>,
    ) -> Result<Response<pb::GetDocumentResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.document_calls.push(RecordedDocumentCall {
            id: req.id.clone(),
            revision: req.revision,
        });
        let revs = guard
            .documents_by_rev
            .get(&req.id)
            .ok_or_else(|| Status::not_found("document not found"))?;
        let doc = if req.revision <= 0 {
            revs.last().cloned()
        } else {
            revs.iter().find(|d| d.revision == req.revision).cloned()
        }
        .ok_or_else(|| Status::not_found("revision not found"))?;
        Ok(Response::new(pb::GetDocumentResponse {
            kind: "doc".to_string(),
            document: Some(doc),
            chunk: None,
        }))
    }

    async fn list_links(
        &self,
        request: Request<pb::ListLinksRequest>,
    ) -> Result<Response<pb::ListLinksResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.link_calls.push(RecordedLinkCall {
            target_kind: req.target_kind,
            target_id: req.target_id.clone(),
        });
        let links = guard.links.get(&req.target_id).cloned().unwrap_or_default();
        Ok(Response::new(pb::ListLinksResponse { links }))
    }

    async fn find_related(
        &self,
        request: Request<pb::FindRelatedRequest>,
    ) -> Result<Response<pb::FindRelatedResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.related_calls.push(RecordedRelatedCall {
            kind: req.kind,
            id: req.id.clone(),
        });
        let res = guard
            .related
            .get(&req.id)
            .cloned()
            .unwrap_or(pb::FindRelatedResponse {
                kind: "doc".to_string(),
                id: req.id,
                graph_links: Vec::new(),
                semantic_neighbors: Vec::new(),
            });
        Ok(Response::new(res))
    }

    async fn get_note(
        &self,
        request: Request<pb::GetNoteRequest>,
    ) -> Result<Response<pb::GetNoteResponse>, Status> {
        require_bearer(&request)?;
        let id = request.into_inner().id;
        let mut guard = self.state.lock().expect("lock state");
        guard.note_calls.push(id.clone());
        let note = guard
            .notes
            .get(&id)
            .cloned()
            .ok_or_else(|| Status::not_found("note not found"))?;
        Ok(Response::new(pb::GetNoteResponse { note: Some(note) }))
    }

    async fn get_global_instructions(
        &self,
        request: Request<pb::GetGlobalInstructionsRequest>,
    ) -> Result<Response<pb::GetGlobalInstructionsResponse>, Status> {
        require_bearer(&request)?;
        let rev = request.into_inner().revision;
        let mut guard = self.state.lock().expect("lock state");
        guard.get_instructions_calls.push(rev);
        let latest_revision = guard.instructions.last().map_or(0, |item| item.revision);
        let item = if rev <= 0 {
            guard.instructions.last().cloned()
        } else {
            guard
                .instructions
                .iter()
                .find(|item| item.revision == rev)
                .cloned()
        };
        let Some(instructions) = item else {
            return Err(Status::not_found("global instructions not found"));
        };
        Ok(Response::new(pb::GetGlobalInstructionsResponse {
            instructions: Some(instructions),
            latest_revision,
        }))
    }

    async fn save_global_instructions(
        &self,
        request: Request<pb::SaveGlobalInstructionsRequest>,
    ) -> Result<Response<pb::SaveGlobalInstructionsResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        if guard.fail_next_save_instructions {
            guard.fail_next_save_instructions = false;
            return Err(Status::unavailable("simulated save instructions error"));
        }
        let next_rev = guard
            .instructions
            .last()
            .map_or(1, |item| item.revision + 1);
        guard.save_instructions_calls.push(RecordedNoteUpdate {
            revision: next_rev,
            content_md: req.content_md.clone(),
        });
        let content_hash = format!("hash-r{next_rev}");
        guard.instructions.push(pb::GlobalInstructions {
            revision: next_rev,
            content_md: req.content_md,
            content_hash: content_hash.clone(),
            source_agent: req.source_agent,
            created_at: Some(ts(1_797_640_100 + i64::from(next_rev))),
        });
        Ok(Response::new(pb::SaveGlobalInstructionsResponse {
            revision: next_rev,
            content_hash,
            unchanged: false,
        }))
    }

    async fn list_learnings(
        &self,
        request: Request<pb::ListLearningsRequest>,
    ) -> Result<Response<pb::ListLearningsResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.list_learnings_calls.push(req.clone());
        if guard.fail_next_list_learnings {
            guard.fail_next_list_learnings = false;
            return Err(Status::unavailable("simulated list learnings error"));
        }
        let q = req.q.trim().to_ascii_lowercase();
        let learnings: Vec<pb::Learning> = guard
            .learnings
            .iter()
            .filter(|l| {
                if !req.all_statuses
                    && req.status != pb::LearningStatus::Unspecified as i32
                    && l.status != req.status
                {
                    return false;
                }
                if req.category != pb::LearningCategory::Unspecified as i32
                    && l.category != req.category
                {
                    return false;
                }
                if !req.project.is_empty() {
                    if req.project == GENERAL_PROJECT_TOKEN {
                        if !l.project.is_empty() {
                            return false;
                        }
                    } else if l.project != req.project
                        && !(req.include_general && l.project.is_empty())
                    {
                        return false;
                    }
                }
                if req.languages_none && !l.languages.is_empty() {
                    return false;
                }
                if !req.languages.is_empty() {
                    let matches_lang = req.languages.iter().any(|want| {
                        l.languages
                            .iter()
                            .any(|have| have.eq_ignore_ascii_case(want))
                    });
                    if !matches_lang && !(req.include_agnostic && l.languages.is_empty()) {
                        return false;
                    }
                }
                if !q.is_empty() {
                    let hay = format!("{} {} {}", l.id, l.title, l.content).to_ascii_lowercase();
                    if !hay.contains(&q) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();

        let overlaps = if req.include_overlaps {
            guard
                .overlaps
                .iter()
                .map(|(k, items)| {
                    (
                        k.clone(),
                        pb::SimilarLearningList {
                            items: items.clone(),
                        },
                    )
                })
                .collect()
        } else {
            HashMap::new()
        };

        Ok(Response::new(pb::ListLearningsResponse {
            learnings,
            overlaps,
            facets: Some(pb::LearningFacets {
                projects: vec!["alpha".to_string()],
                languages: vec!["rust".to_string(), "go".to_string()],
            }),
        }))
    }

    async fn save_learning(
        &self,
        request: Request<pb::SaveLearningRequest>,
    ) -> Result<Response<pb::SaveLearningResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.save_learning_calls.push(req.clone());
        let id = if req.id.trim().is_empty() {
            let next = guard.next_learning_id;
            guard.next_learning_id += 1;
            format!("learn-{next}")
        } else {
            req.id.clone()
        };
        let saved = pb::Learning {
            id: id.clone(),
            project: req.project,
            languages: req.languages,
            category: req.category,
            title: req.title,
            content: req.content,
            evidence: req.evidence,
            status: req.status,
            source_agent: req.source_agent,
            created_at: Some(ts(1_797_640_200)),
            updated_at: Some(ts(1_797_640_200)),
        };
        guard.learnings.retain(|l| l.id != id);
        guard.learnings.push(saved.clone());
        Ok(Response::new(pb::SaveLearningResponse {
            learning: Some(saved),
            warning: String::new(),
            similar: Vec::new(),
        }))
    }

    async fn update_learning_scope(
        &self,
        request: Request<pb::UpdateLearningScopeRequest>,
    ) -> Result<Response<pb::UpdateLearningScopeResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.update_scope_calls.push(req.clone());
        let item = guard
            .learnings
            .iter_mut()
            .find(|l| l.id == req.id)
            .ok_or_else(|| Status::not_found("learning not found"))?;
        item.project = req.project;
        item.languages = req.languages;
        let updated = item.clone();
        Ok(Response::new(pb::UpdateLearningScopeResponse {
            learning: Some(updated),
        }))
    }

    async fn update_learning_status(
        &self,
        request: Request<pb::UpdateLearningStatusRequest>,
    ) -> Result<Response<pb::UpdateLearningStatusResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let held_gate = {
            let mut guard = self.state.lock().expect("lock state");
            if guard
                .held_status
                .as_ref()
                .is_some_and(|gate| gate.target_id == req.id)
            {
                guard.held_status.take()
            } else {
                None
            }
        };
        if let Some(mut gate) = held_gate {
            gate.entered.store(true, Ordering::SeqCst);
            let _ = gate.release.wait_for(|&released| released).await;
        }
        let mut guard = self.state.lock().expect("lock state");
        let item = guard
            .learnings
            .iter_mut()
            .find(|l| l.id == req.id)
            .ok_or_else(|| Status::not_found("learning not found"))?;
        item.status = req.status;
        let updated = item.clone();
        Ok(Response::new(pb::UpdateLearningStatusResponse {
            learning: Some(updated),
        }))
    }

    async fn draft_learning_merge(
        &self,
        request: Request<pb::DraftLearningMergeRequest>,
    ) -> Result<Response<pb::DraftLearningMergeResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.draft_merge_calls.push(req.source_ids.clone());
        Ok(Response::new(pb::DraftLearningMergeResponse {
            source_ids: req.source_ids,
            id: "merged-naming-rule".to_string(),
            project: "alpha".to_string(),
            languages: vec!["rust".to_string()],
            category: pb::LearningCategory::Engineering as i32,
            title: "Use named structs for multi-field helpers".to_string(),
            content: "Prefer private named structs instead of tuples.".to_string(),
            evidence: "Merged from learn-1 and learn-2".to_string(),
            status: pb::LearningStatus::Active as i32,
            warnings: vec!["Merged 2 overlapping rules".to_string()],
        }))
    }

    async fn apply_learning_merge(
        &self,
        request: Request<pb::ApplyLearningMergeRequest>,
    ) -> Result<Response<pb::ApplyLearningMergeResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.apply_merge_calls.push(req.clone());
        let target = req.target.unwrap_or_default();
        let merged = pb::Learning {
            id: target.id.clone(),
            project: target.project,
            languages: target.languages,
            category: target.category,
            title: target.title,
            content: target.content,
            evidence: target.evidence,
            status: target.status,
            source_agent: target.source_agent,
            created_at: Some(ts(1_797_640_300)),
            updated_at: Some(ts(1_797_640_300)),
        };
        guard.learnings.retain(|l| !req.source_ids.contains(&l.id));
        guard.learnings.push(merged.clone());
        Ok(Response::new(pb::ApplyLearningMergeResponse {
            learning: Some(merged),
            deleted_ids: req.source_ids,
        }))
    }

    async fn delete_learning(
        &self,
        request: Request<pb::DeleteLearningRequest>,
    ) -> Result<Response<pb::DeleteLearningResponse>, Status> {
        require_bearer(&request)?;
        let id = request.into_inner().id;
        let mut guard = self.state.lock().expect("lock state");
        guard.delete_learning_calls.push(id.clone());
        guard.learnings.retain(|l| l.id != id);
        Ok(Response::new(pb::DeleteLearningResponse { deleted: id }))
    }

    async fn list_resources(
        &self,
        request: Request<pb::ListResourcesRequest>,
    ) -> Result<Response<pb::ListResourcesResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.list_resources_calls.push(req.clone());
        if guard.fail_next_list_resources {
            guard.fail_next_list_resources = false;
            return Err(Status::unavailable("simulated resources error"));
        }
        let q = req.q.trim().to_ascii_lowercase();
        let resources: Vec<pb::Resource> = guard
            .resources
            .iter()
            .filter(|r| {
                if !req.project.is_empty()
                    && r.project != req.project
                    && !(req.include_general && r.project.is_empty())
                {
                    return false;
                }
                if !req.topics.is_empty()
                    && !req.topics.iter().any(|t| r.topics.iter().any(|rt| rt == t))
                {
                    return false;
                }
                if !q.is_empty() {
                    let hay = format!("{} {} {}", r.id, r.title, r.notes).to_ascii_lowercase();
                    if !hay.contains(&q) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        Ok(Response::new(pb::ListResourcesResponse {
            resources,
            facets: Some(pb::ResourceFacets {
                projects: vec!["alpha".to_string()],
                languages: vec!["rust".to_string()],
                topics: vec!["gpui".to_string(), "caching".to_string()],
            }),
        }))
    }

    async fn save_resource(
        &self,
        request: Request<pb::SaveResourceRequest>,
    ) -> Result<Response<pb::SaveResourceResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.save_resource_calls.push(req.clone());
        let id = if req.id.trim().is_empty() {
            let next = guard.next_resource_id;
            guard.next_resource_id += 1;
            format!("res-{next}")
        } else {
            req.id.clone()
        };
        let saved = pb::Resource {
            id: id.clone(),
            project: req.project,
            languages: req.languages,
            topics: req.topics,
            title: req.title,
            url: req.url,
            when_to_read: req.when_to_read,
            notes: req.notes,
            source_agent: req.source_agent,
            created_at: Some(ts(1_797_640_400)),
            updated_at: Some(ts(1_797_640_400)),
        };
        guard.resources.retain(|r| r.id != id);
        guard.resources.push(saved.clone());
        Ok(Response::new(pb::SaveResourceResponse {
            resource: Some(saved),
        }))
    }

    async fn delete_resource(
        &self,
        request: Request<pb::DeleteResourceRequest>,
    ) -> Result<Response<pb::DeleteResourceResponse>, Status> {
        require_bearer(&request)?;
        let id = request.into_inner().id;
        let mut guard = self.state.lock().expect("lock state");
        guard.delete_resource_calls.push(id.clone());
        guard.resources.retain(|r| r.id != id);
        Ok(Response::new(pb::DeleteResourceResponse { deleted: id }))
    }
}

struct MockWorkspace {
    state: Arc<Mutex<MockKbState>>,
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
    state: Arc<Mutex<MockKbState>>,
}

#[tonic::async_trait]
impl ReviewService for MockReview {
    async fn list_reviews(
        &self,
        request: Request<pb::ListReviewsRequest>,
    ) -> Result<Response<pb::ListReviewsResponse>, Status> {
        require_bearer(&request)?;
        let req = request.into_inner();
        let mut guard = self.state.lock().expect("lock state");
        guard.list_reviews_calls.push(req.clone());
        let reviews = guard
            .reviews
            .iter()
            .filter(|r| {
                req.project.is_empty()
                    || r.review
                        .as_ref()
                        .is_some_and(|info| info.project == req.project)
            })
            .cloned()
            .collect();
        Ok(Response::new(pb::ListReviewsResponse { reviews }))
    }
}

struct MockTutorial {
    state: Arc<Mutex<MockKbState>>,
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
        guard.list_tutorials_calls.push(req.clone());
        let tutorials = guard
            .tutorials
            .iter()
            .filter(|t| {
                req.project.is_empty()
                    || t.tutorial
                        .as_ref()
                        .is_some_and(|info| info.project == req.project)
            })
            .cloned()
            .collect();
        Ok(Response::new(pb::ListTutorialsResponse { tutorials }))
    }
}

struct MockKbServer {
    grpc_url: String,
    state: Arc<Mutex<MockKbState>>,
    active_watch_jobs_streams: Arc<AtomicU32>,
    shutdown_tx: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockKbServer {
    fn start() -> Self {
        let state = Arc::new(Mutex::new(MockKbState::fixture()));
        let active_watch_jobs_streams = Arc::new(AtomicU32::new(0));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();

        let srv_state = Arc::clone(&state);
        let srv_jobs_counter = Arc::clone(&active_watch_jobs_streams);
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("build mock kb server runtime");
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind loopback port");
                let addr = listener.local_addr().expect("local addr");
                addr_tx.send(addr).expect("send addr");

                let ops_svc = OpsServiceServer::new(MockOps {
                    state: Arc::clone(&srv_state),
                    active_watch_jobs_streams: srv_jobs_counter,
                    shutdown: shutdown_rx.clone(),
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let kb_svc = KnowledgeServiceServer::new(MockKnowledge {
                    state: Arc::clone(&srv_state),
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
                })
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);

                let tut_svc = TutorialServiceServer::new(MockTutorial { state: srv_state })
                    .accept_compressed(CompressionEncoding::Gzip)
                    .send_compressed(CompressionEncoding::Gzip);

                let mut server_shutdown = shutdown_rx;
                tonic::transport::Server::builder()
                    .add_service(ops_svc)
                    .add_service(kb_svc)
                    .add_service(ws_svc)
                    .add_service(rev_svc)
                    .add_service(tut_svc)
                    .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                        let _ = server_shutdown.wait_for(|&stopped| stopped).await;
                    })
                    .await
                    .expect("serve mock kb grpc");
            });
        });

        let addr = addr_rx.recv().expect("receive mock addr");
        Self {
            grpc_url: format!("http://{addr}"),
            state,
            active_watch_jobs_streams,
            shutdown_tx,
            thread: Some(thread),
        }
    }

    fn active_jobs_streams(&self) -> u32 {
        self.active_watch_jobs_streams.load(Ordering::SeqCst)
    }

    fn push_workspace_delta(&self, change: pb::workspace_delta::Change) {
        let mut guard = self.state.lock().expect("lock state");
        let seq = guard.next_workspace_seq;
        guard.next_workspace_seq += 1;
        let delta = pb::WorkspaceDelta {
            seq,
            change: Some(change),
        };
        guard.workspace_subscribers.retain(|tx| {
            tx.send(Ok(pb::WatchWorkspaceResponse {
                payload: Some(pb::watch_workspace_response::Payload::Delta(delta.clone())),
            }))
            .is_ok()
        });
    }

    fn push_jobs_frame(&self, jobs: Vec<pb::EnrichmentJob>, counts: HashMap<String, i64>) {
        let mut guard = self.state.lock().expect("lock state");
        guard.jobs = jobs.clone();
        let frame = pb::WatchJobsResponse {
            jobs,
            counts_by_status: counts,
            sampled_at: Some(ts(1_797_640_500)),
        };
        guard
            .jobs_subscribers
            .retain(|tx| tx.send(Ok(frame.clone())).is_ok());
    }
}

impl Drop for MockKbServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct KbHarness {
    shell: Entity<AppShell>,
    server: MockKbServer,
    _settings_dir: tempfile::TempDir,
}

fn open_kb_shell(cx: &mut TestAppContext) -> (KbHarness, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let server = MockKbServer::start();
    let dir = tempfile::tempdir().expect("create tempdir");
    let settings_path = dir.path().join("settings.json");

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
    let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
        let shell = cx.new(|cx| AppShell::new(settings, settings_path, None, window, cx));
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
    draw_frames(visual_cx, 2);

    (
        KbHarness {
            shell,
            server,
            _settings_dir: dir,
        },
        visual_cx,
    )
}

fn navigate_shell(shell: &Entity<AppShell>, visual_cx: &mut VisualTestContext, route: AppRoute) {
    visual_cx.update(|window, cx| {
        shell.update(cx, |this, cx| this.navigate(route, window, cx));
    });
    draw_frames(visual_cx, 2);
}

#[gpui::test]
fn kb_boot_lazy_load_project_detail_not_found_and_filtered_jumps(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);

    // Booting on Dashboard must not fire eager RPCs for unvisited Phase 6 singletons.
    {
        let guard = h.server.state.lock().expect("lock state");
        assert!(guard.get_instructions_calls.is_empty());
        assert_eq!(guard.get_prompts_calls, 0);
        assert!(guard.list_jobs_calls.is_empty());
        assert!(guard.watch_jobs_calls.is_empty());
        assert!(guard.list_learnings_calls.is_empty());
        assert!(guard.list_resources_calls.is_empty());
    }
    assert_eq!(h.server.active_jobs_streams(), 0);

    // Load full ProjectDetail for alpha.
    navigate_shell(
        &h.shell,
        visual_cx,
        AppRoute::Project {
            name: "alpha".to_string(),
        },
    );
    pump_until(visual_cx, "alpha project detail loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.project_detail
                .as_ref()
                .is_some_and(|v| v.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 2);

    visual_cx.read_entity(&h.shell, |this, cx| {
        let view = this
            .project_detail
            .as_ref()
            .expect("project_detail entity")
            .read(cx);
        let detail = view.detail.as_ref().expect("detail populated");
        assert_eq!(detail.project, "alpha");
        assert_eq!(detail.documents.len(), 2);
        assert_eq!(detail.notes.len(), 1);
        assert_eq!(detail.benchmarks.len(), 1);
        assert_eq!(detail.github_repos.len(), 1);
        assert_eq!(detail.github_items.len(), 1);
        assert_eq!(detail.reviews.len(), 1);
        assert_eq!(detail.tutorials.len(), 1);
        assert_eq!(detail.resources.len(), 1);
        assert_eq!(detail.jobs.len(), 2);
    });

    // Click Reviews filter button directly to jump into filtered ReviewsInboxView.
    let rev_btn = visual_cx
        .debug_bounds("proj-filter-reviews")
        .expect("proj-filter-reviews button");
    visual_cx.simulate_click(rev_btn.center(), Modifiers::none());
    draw_frames(visual_cx, 2);
    pump_until(visual_cx, "filtered list_reviews sent", || {
        let guard = h.server.state.lock().expect("lock state");
        guard
            .list_reviews_calls
            .iter()
            .any(|req| req.project == "alpha")
    });
    visual_cx.read_entity(&h.shell, |this, _| {
        assert_eq!(this.route(), &AppRoute::Reviews);
    });

    // Test OpenFiltered transitions into Learnings, Resources, Tutorials, and Jobs.
    let targets = [
        (ProjectFilterTarget::Tutorials, AppRoute::Tutorials),
        (ProjectFilterTarget::Learnings, AppRoute::Learnings),
        (ProjectFilterTarget::Resources, AppRoute::Resources),
        (ProjectFilterTarget::Jobs, AppRoute::Jobs),
    ];
    for (target, want_route) in targets {
        navigate_shell(
            &h.shell,
            visual_cx,
            AppRoute::Project {
                name: "alpha".to_string(),
            },
        );
        pump_until(visual_cx, "alpha detail ready", || {
            visual_cx.read_entity(&h.shell, |this, cx| {
                this.project_detail
                    .as_ref()
                    .is_some_and(|v| v.read(cx).detail.is_some())
            })
        });
        let proj_view = visual_cx.read_entity(&h.shell, |this, _| {
            this.project_detail.clone().expect("project_detail")
        });
        visual_cx.update_entity(&proj_view, |view, cx| view.open_filtered(target, cx));
        draw_frames(visual_cx, 2);
        visual_cx.read_entity(&h.shell, |this, _| assert_eq!(this.route(), &want_route));
    }
    pump_until(
        visual_cx,
        "filtered views and RPCs for project alpha recorded",
        || {
            let tutorial_filtered = visual_cx.read_entity(&h.shell, |this, cx| {
                let inbox = this.tutorials_inbox.read(cx);
                inbox.selected_projects.len() == 1
                    && inbox.selected_projects.contains("alpha")
                    && inbox
                        .tutorials()
                        .iter()
                        .all(|t| t.tutorial.project == "alpha")
            });
            let guard = h.server.state.lock().expect("lock state");
            tutorial_filtered
                && guard
                    .list_learnings_calls
                    .iter()
                    .any(|r| r.project == "alpha")
                && guard
                    .list_resources_calls
                    .iter()
                    .any(|r| r.project == "alpha")
                && guard.watch_jobs_calls.iter().any(|r| r.project == "alpha")
        },
    );

    // Unknown project handles NotFound gracefully as empty project state (no error banner).
    navigate_shell(
        &h.shell,
        visual_cx,
        AppRoute::Project {
            name: "missing-proj".to_string(),
        },
    );
    pump_until(visual_cx, "missing project empty fallback loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.project_detail
                .as_ref()
                .is_some_and(|v| v.read(cx).detail.is_some())
        })
    });
    visual_cx.read_entity(&h.shell, |this, cx| {
        let view = this
            .project_detail
            .as_ref()
            .expect("project_detail")
            .read(cx);
        assert!(view.error.is_none());
        let detail = view.detail.as_ref().expect("empty fallback detail");
        assert_eq!(detail.project, "missing-proj");
        assert!(detail.documents.is_empty());
    });
}

#[gpui::test]
fn document_and_note_revisions_links_related_and_breadcrumbs(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);

    navigate_shell(
        &h.shell,
        visual_cx,
        AppRoute::Document {
            id: "doc-1".to_string(),
        },
    );
    pump_until(visual_cx, "document doc-1 loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.document_view
                .as_ref()
                .is_some_and(|v| v.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 2);

    visual_cx.read_entity(&h.shell, |this, cx| {
        let ws = &this.workspace_store.read(cx).state;
        assert_eq!(this.detail_title(ws, cx), Some("Architecture Plan"));
        let segments = this.route().breadcrumb_segments(this.detail_title(ws, cx));
        assert_eq!(
            segments.last().map(|s| s.label.as_str()),
            Some("Architecture Plan")
        );

        let dv = this.document_view.as_ref().expect("doc_view").read(cx);
        let doc = dv.detail.as_ref().expect("doc payload");
        assert_eq!(doc.revision, 2);
        assert_eq!(doc.current_revision, 2);
        assert_eq!(dv.links.len(), 1);
        assert_eq!(dv.related.graph_links.len(), 1);
        assert_eq!(dv.related.semantic_neighbors.len(), 1);
    });
    assert!(visual_cx.debug_bounds("doc-historical-banner").is_none());

    // Switch to historical revision r1.
    let doc_view = visual_cx.read_entity(&h.shell, |this, _| {
        this.document_view.clone().expect("doc_view")
    });
    visual_cx.update_entity(&doc_view, |v, cx| v.select_revision(1, cx));
    pump_until(visual_cx, "historical revision r1 loaded", || {
        visual_cx.read_entity(&doc_view, |v, _| {
            v.detail.as_ref().is_some_and(|d| d.revision == 1)
        })
    });
    draw_frames(visual_cx, 2);
    assert!(visual_cx.debug_bounds("doc-historical-banner").is_some());

    // Navigate to related Note note-1.
    visual_cx.update_entity(&doc_view, |v, cx| {
        v.navigate(
            AppRoute::Note {
                id: "note-1".to_string(),
            },
            cx,
        );
    });
    pump_until(visual_cx, "note-1 loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.note_view
                .as_ref()
                .is_some_and(|v| v.read(cx).note.is_some())
        })
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&h.shell, |this, cx| {
        let ws = &this.workspace_store.read(cx).state;
        assert_eq!(this.detail_title(ws, cx), Some("Locking Decision"));
        let nv = this.note_view.as_ref().expect("note_view").read(cx);
        assert_eq!(nv.links.len(), 1);
        assert_eq!(nv.related.graph_links.len(), 1);
    });

    // Follow incoming record link to doc-2.
    let note_view = visual_cx.read_entity(&h.shell, |this, _| {
        this.note_view.clone().expect("note_view")
    });
    visual_cx.update_entity(&note_view, |v, cx| {
        v.navigate(
            AppRoute::Document {
                id: "doc-2".to_string(),
            },
            cx,
        );
    });
    pump_until(visual_cx, "linked doc-2 loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.document_view
                .as_ref()
                .is_some_and(|v| v.read(cx).detail.as_ref().is_some_and(|d| d.id == "doc-2"))
        })
    });
}

#[gpui::test]
fn instructions_modes_historical_lock_save_unsaved_guards_and_live_update(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);

    navigate_shell(&h.shell, visual_cx, AppRoute::Instructions);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.instructions_view.clone());
    pump_until(visual_cx, "instructions r2 loaded", || {
        visual_cx.read_entity(&view, |v, _| {
            v.loaded.is_some() && v.viewing_revision == 2 && v.latest_revision == 2
        })
    });
    draw_frames(visual_cx, 2);

    // Switch through Rendered -> Raw -> Edit modes.
    visual_cx.update_entity(&view, |v, cx| v.set_mode(InstructionsMode::Raw, cx));
    assert_eq!(
        visual_cx.read_entity(&view, |v, _| v.mode()),
        InstructionsMode::Raw
    );
    visual_cx.update_entity(&view, |v, cx| v.set_mode(InstructionsMode::Edit, cx));
    assert_eq!(
        visual_cx.read_entity(&view, |v, _| v.mode()),
        InstructionsMode::Edit
    );

    // Viewing historical r1 locks editing.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.select_revision(1, window, cx));
    });
    pump_until(visual_cx, "historical instructions r1 loaded", || {
        visual_cx.read_entity(&view, |v, _| {
            v.viewing_revision == 1 && v.latest_revision == 2
        })
    });
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx
            .debug_bounds("instructions-historical-banner")
            .is_some()
    );
    visual_cx.read_entity(&view, |v, _| assert!(!v.can_edit()));
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.save(window, cx));
    });
    draw_frames(visual_cx, 1);
    assert!(
        h.server
            .state
            .lock()
            .expect("lock state")
            .save_instructions_calls
            .is_empty(),
        "historical revision must reject save"
    );

    // Return to latest r2 and make unsaved edits.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.select_revision(0, window, cx));
    });
    pump_until(visual_cx, "returned to latest r2", || {
        visual_cx.read_entity(&view, |v, _| v.viewing_revision == 2 && v.can_edit())
    });
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.editor_state
                .update(cx, |ed, cx| ed.set_value("# Updated rules", window, cx));
        });
    });
    visual_cx.read_entity(&view, |v, cx| assert!(v.has_unsaved_edits(cx)));

    // Failed save records save_error cleanly without disabling edit/dirty guards.
    h.server
        .state
        .lock()
        .expect("lock state")
        .fail_next_save_instructions = true;
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.save(window, cx));
    });
    pump_until(visual_cx, "save_error recorded after failed save", || {
        visual_cx.read_entity(&view, |v, _| !v.saving && v.save_error.is_some())
    });
    visual_cx.read_entity(&view, |v, cx| {
        assert!(v.error.is_none(), "save failure must not set load error");
        assert!(v.can_edit());
        assert!(v.has_unsaved_edits(cx));
    });

    // Leaving route while dirty opens confirmation dialog instead of navigating away.
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |this, cx| this.navigate(AppRoute::Home, window, cx));
    });
    draw_frames(visual_cx, 1);
    visual_cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        assert_eq!(h.shell.read(cx).route(), &AppRoute::Instructions);
        window.close_all_dialogs(cx);
    });

    // Switching revision while dirty also opens confirmation dialog.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.select_revision(1, window, cx));
    });
    draw_frames(visual_cx, 1);
    visual_cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        assert_eq!(view.read(cx).viewing_revision, 2);
        window.close_all_dialogs(cx);
    });

    // Incoming remote save notification sets banner without overwriting dirty editor draft.
    h.server
        .push_workspace_delta(pb::workspace_delta::Change::ActivityAppended(
            pb::WorkspaceActivityItem {
                seq: 10,
                kind: pb::WorkspaceActivityKind::Document as i32,
                action: "instructions.saved".to_string(),
                project: String::new(),
                target_id: "AGENTS.md".to_string(),
                title: "AGENTS.md".to_string(),
                detail: "Saved remotely".to_string(),
                occurred_at: Some(ts(1_797_640_150)),
            },
        ));
    pump_until(
        visual_cx,
        "remote update banner flagged while dirty",
        || visual_cx.read_entity(&view, |v, _| v.remote_update_available),
    );
    visual_cx.read_entity(&view, |v, cx| {
        assert_eq!(v.editor_state.read(cx).value().as_ref(), "# Updated rules");
    });

    // Save succeeds, creates r3, clears dirty and remote_update_available flags.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.save(window, cx));
    });
    pump_until(visual_cx, "instructions r3 saved", || {
        visual_cx.read_entity(&view, |v, cx| {
            !v.saving
                && v.viewing_revision == 3
                && v.latest_revision == 3
                && !v.has_unsaved_edits(cx)
                && !v.remote_update_available
        })
    });

    // Confirmed leave resets dirty instructions draft cleanly.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.editor_state
                .update(cx, |ed, cx| ed.set_value("# Temporary draft", window, cx));
        });
        assert!(view.read(cx).has_unsaved_edits(cx));
        h.shell.update(cx, |this, cx| {
            this.navigate_confirmed(AppRoute::Home, window, cx)
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&view, |v, cx| assert!(!v.has_unsaved_edits(cx)));
}

#[gpui::test]
fn prompts_load_filter_and_open_instructions_jump(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);

    navigate_shell(&h.shell, visual_cx, AppRoute::Prompts);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.prompts_view.clone());
    pump_until(visual_cx, "prompts catalog loaded", || {
        visual_cx.read_entity(&view, |v, _| v.catalog.is_some())
    });
    draw_frames(visual_cx, 2);

    assert_eq!(
        h.server.state.lock().expect("lock state").get_prompts_calls,
        1
    );

    // Filter locally without hitting backend again.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.filter_input
                .update(cx, |input, cx| input.insert("security", window, cx));
        });
    });
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&view, |v, _| {
        let cat = v.catalog.as_ref().expect("catalog");
        assert!(!v.matches_template(&cat.templates[0]));
        assert!(v.matches_template(&cat.templates[1]));
        assert!(!v.matches_skill(&cat.skills[0]));
        assert!(v.matches_review_skill(&cat.review_skills[0]));
        assert!(!v.matches_review_skill(&cat.review_skills[1]));
    });

    // Verify category and review-skill metadata filters (language, path pattern, lens).
    struct FilterCase {
        query: &'static str,
        want_tpl_idxs: &'static [usize],
        want_rskill_idxs: &'static [usize],
    }
    let cases = [
        FilterCase {
            query: "tutorial",
            want_tpl_idxs: &[1],
            want_rskill_idxs: &[],
        },
        FilterCase {
            query: "rust",
            want_tpl_idxs: &[0],
            want_rskill_idxs: &[0],
        },
        FilterCase {
            query: "crates/**",
            want_tpl_idxs: &[],
            want_rskill_idxs: &[0],
        },
        FilterCase {
            query: "correctness-security",
            want_tpl_idxs: &[],
            want_rskill_idxs: &[0],
        },
        FilterCase {
            query: "legacy-docs",
            want_tpl_idxs: &[],
            want_rskill_idxs: &[1],
        },
        FilterCase {
            query: "general",
            want_tpl_idxs: &[],
            want_rskill_idxs: &[1],
        },
        FilterCase {
            query: "overlay",
            want_tpl_idxs: &[],
            want_rskill_idxs: &[0],
        },
        FilterCase {
            query: "disabled",
            want_tpl_idxs: &[],
            want_rskill_idxs: &[1],
        },
        FilterCase {
            query: "review prompts",
            want_tpl_idxs: &[0],
            want_rskill_idxs: &[],
        },
    ];
    for case in cases {
        visual_cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.filter_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                    input.insert(case.query, window, cx);
                });
            });
        });
        draw_frames(visual_cx, 1);
        visual_cx.read_entity(&view, |v, _| {
            let cat = v.catalog.as_ref().expect("catalog");
            for (idx, tpl) in cat.templates.iter().enumerate() {
                assert_eq!(
                    v.matches_template(tpl),
                    case.want_tpl_idxs.contains(&idx),
                    "query={} template[{idx}]",
                    case.query
                );
            }
            for (idx, sk) in cat.review_skills.iter().enumerate() {
                assert_eq!(
                    v.matches_review_skill(sk),
                    case.want_rskill_idxs.contains(&idx),
                    "query={} review_skill[{idx}]",
                    case.query
                );
            }
        });
    }
    assert_eq!(
        h.server.state.lock().expect("lock state").get_prompts_calls,
        1
    );

    // Clicking Refresh triggers another GetPrompts RPC.
    let refresh_btn = visual_cx
        .debug_bounds("prompts-refresh")
        .expect("prompts-refresh button");
    visual_cx.simulate_click(refresh_btn.center(), Modifiers::none());
    pump_until(visual_cx, "prompts refreshed manually", || {
        h.server.state.lock().expect("lock state").get_prompts_calls == 2
    });
    draw_frames(visual_cx, 1);

    // Click Edit AGENTS.md button to jump to Instructions, then return and confirm refresh on re-enter.
    let edit_btn = visual_cx
        .debug_bounds("prompts-edit-agents")
        .expect("prompts-edit-agents button");
    visual_cx.simulate_click(edit_btn.center(), Modifiers::none());
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&h.shell, |this, _| {
        assert_eq!(this.route(), &AppRoute::Instructions);
    });

    navigate_shell(&h.shell, visual_cx, AppRoute::Prompts);
    pump_until(visual_cx, "prompts refreshed on re-enter", || {
        h.server.state.lock().expect("lock state").get_prompts_calls == 3
    });
}

#[gpui::test]
fn jobs_active_only_stream_filters_and_stop_on_leave(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);
    assert_eq!(h.server.active_jobs_streams(), 0);

    navigate_shell(&h.shell, visual_cx, AppRoute::Jobs);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.jobs_view.clone());
    pump_until(
        visual_cx,
        "jobs WatchJobs stream live with initial frame",
        || {
            h.server.active_jobs_streams() == 1
                && visual_cx.read_entity(&view, |v, _| {
                    v.jobs().len() == 2 && matches!(v.stream_health, JobsStreamHealth::Live)
                })
        },
    );
    draw_frames(visual_cx, 2);

    // Push live update frame over WatchJobs stream.
    let mut updated_jobs = visual_cx.read_entity(&view, |v, _| v.jobs().to_vec());
    updated_jobs.push(crate::api::EnrichmentJobItem {
        id: 103,
        job_type: "embed_note".to_string(),
        target_kind: "note".to_string(),
        target_id: "note-1".to_string(),
        project: "alpha".to_string(),
        status: pb::JobStatus::Done,
        attempts: 1,
        last_error: String::new(),
        lease_owner: String::new(),
        lease_expires_at: None,
        created_at: Some(1_797_640_500),
        run_after: None,
        updated_at: Some(1_797_640_500),
    });
    let pb_jobs = updated_jobs
        .iter()
        .map(|j| pb::EnrichmentJob {
            id: j.id,
            job_type: j.job_type.clone(),
            target_kind: j.target_kind.clone(),
            target_id: j.target_id.clone(),
            project: j.project.clone(),
            status: j.status as i32,
            attempts: j.attempts,
            last_error: j.last_error.clone(),
            lease_owner: j.lease_owner.clone(),
            lease_expires_at: j.lease_expires_at.map(ts),
            created_at: j.created_at.map(ts),
            run_after: j.run_after.map(ts),
            updated_at: j.updated_at.map(ts),
        })
        .collect();
    h.server.push_jobs_frame(
        pb_jobs,
        HashMap::from([
            ("running".to_string(), 1),
            ("failed".to_string(), 1),
            ("done".to_string(), 5),
        ]),
    );
    pump_until(visual_cx, "jobs stream frame 2 applied", || {
        visual_cx.read_entity(&view, |v, _| {
            v.jobs().len() == 3 && v.snapshot.counts.done == 5
        })
    });

    // Switch status filter: restarts WatchJobs stream with the selected status filter.
    visual_cx.update_entity(&view, |v, cx| {
        v.set_status_filter(JobStatusFilter::Failed, cx)
    });
    pump_until(visual_cx, "filtered WatchJobs stream applied", || {
        h.server.active_jobs_streams() == 1
            && visual_cx.read_entity(&view, |v, _| {
                matches!(v.stream_health, JobsStreamHealth::Live)
                    && v.jobs().len() == 1
                    && v.jobs()[0].id == 102
                    && v.snapshot.counts.failed == 1
                    && v.snapshot.counts.running == 1
                    && v.snapshot.counts.done == 1
                    && v.snapshot.counts.pending == 0
            })
    });
    assert!(
        h.server
            .state
            .lock()
            .expect("lock state")
            .list_jobs_calls
            .is_empty()
    );

    // Leaving /jobs closes the active stream.
    navigate_shell(&h.shell, visual_cx, AppRoute::Home);
    pump_until(
        visual_cx,
        "leaving /jobs drops active WatchJobs stream",
        || h.server.active_jobs_streams() == 0,
    );
}

#[gpui::test]
fn learnings_filters_overlaps_merge_create_scope_and_delete(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);

    navigate_shell(&h.shell, visual_cx, AppRoute::Learnings);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.learnings_view.clone());
    pump_until(visual_cx, "learnings loaded with overlaps", || {
        visual_cx.read_entity(&view, |v, _| {
            !v.learnings().is_empty() && !v.overlaps.is_empty()
        })
    });
    draw_frames(visual_cx, 2);

    // Verify scoped filters map cleanly onto ListLearningsRequest.
    visual_cx.update_entity(&view, |v, cx| {
        v.status_filter = LearningStatusFilter::Candidate;
        v.project_filter = ProjectScopeFilter::Project("alpha".to_string());
        v.language_filter = LanguageScopeFilter::Language("rust".to_string());
        v.category_filter = LearningCategoryFilter::Engineering;
        v.reload(true, cx);
    });
    pump_until(visual_cx, "filtered ListLearnings recorded", || {
        let calls = &h
            .server
            .state
            .lock()
            .expect("lock state")
            .list_learnings_calls;
        calls.last().is_some_and(|c| {
            !c.all_statuses
                && c.status == pb::LearningStatus::Candidate as i32
                && c.project == "alpha"
                && !c.include_general
                && c.languages == vec!["rust".to_string()]
                && !c.include_agnostic
                && c.category == pb::LearningCategory::Engineering as i32
        })
    });
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.clear_filters(window, cx));
    });
    pump_until(
        visual_cx,
        "both learnings visible after filter clear",
        || visual_cx.read_entity(&view, |v, _| v.learnings().len() == 2),
    );

    // Multi-select 2 learnings -> 2-step AI merge draft + apply.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.toggle_merge_id("learn-1".to_string(), window, cx);
            v.toggle_merge_id("learn-2".to_string(), window, cx);
            v.start_merge_draft(window, cx);
        });
    });
    pump_until(visual_cx, "merge draft loaded", || {
        visual_cx.read_entity(&view, |v, cx| {
            matches!(
                v.panel,
                ActiveLearningPanel::MergeDraft { loaded: true, .. }
            ) && v.has_unsaved_drafts(cx)
        })
    });
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.submit_apply_merge(window, cx));
    });
    pump_until(visual_cx, "apply_learning_merge completed", || {
        let guard = h.server.state.lock().expect("lock state");
        guard.apply_merge_calls.len() == 1
            && visual_cx.read_entity(&view, |v, _| {
                v.selected_merge_ids().is_empty()
                    && matches!(v.panel, ActiveLearningPanel::None)
                    && v.learnings().iter().any(|l| l.id == "merged-naming-rule")
            })
    });

    // Create new learning.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_create_form(window, cx);
            v.form_inputs
                .id
                .update(cx, |i, cx| i.set_value("custom-rule", window, cx));
            v.form_inputs
                .title
                .update(cx, |i, cx| i.set_value("Signed commits", window, cx));
            v.form_inputs
                .content
                .update(cx, |i, cx| i.set_value("Use git commit -s -S.", window, cx));
            assert!(v.has_unsaved_drafts(cx));
            v.submit_create_learning(window, cx);
        });
    });
    pump_until(visual_cx, "new learning saved", || {
        visual_cx.read_entity(&view, |v, _| {
            v.learnings().iter().any(|l| l.id == "custom-rule")
        })
    });

    // Inline scope edit on custom-rule.
    let target_item = visual_cx.read_entity(&view, |v, _| {
        v.learnings()
            .iter()
            .find(|l| l.id == "custom-rule")
            .cloned()
            .expect("custom-rule exists")
    });
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_scope_editor(&target_item, window, cx);
            v.editing_scope_project = "alpha".to_string();
            v.scope_langs_input
                .update(cx, |i, cx| i.set_value("go, rust", window, cx));
            v.save_scope_edit(window, cx);
        });
    });
    pump_until(visual_cx, "scope updated", || {
        visual_cx.read_entity(&view, |v, _| {
            v.learnings().iter().any(|l| {
                l.id == "custom-rule"
                    && l.project == "alpha"
                    && l.languages == vec!["go".to_string(), "rust".to_string()]
            })
        })
    });

    // Delete learning.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.delete_confirmed("custom-rule".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "learning deleted", || {
        visual_cx.read_entity(&view, |v, _| {
            !v.learnings().iter().any(|l| l.id == "custom-rule")
        })
    });
}

#[gpui::test]
fn resources_filters_fake_clock_debounce_create_edit_url_validation_delete(
    cx: &mut TestAppContext,
) {
    let (h, visual_cx) = open_kb_shell(cx);

    navigate_shell(&h.shell, visual_cx, AppRoute::Resources);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.resources_view.clone());
    pump_until(visual_cx, "resources loaded", || {
        visual_cx.read_entity(&view, |v, _| !v.resources().is_empty())
    });
    draw_frames(visual_cx, 2);

    let initial_calls = h
        .server
        .state
        .lock()
        .expect("lock state")
        .list_resources_calls
        .len();

    // Typing search query debounces via background timer (180ms).
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.query_input
                .update(cx, |i, cx| i.insert("gpui", window, cx));
        });
    });
    visual_cx.run_until_parked();
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock state")
            .list_resources_calls
            .len(),
        initial_calls
    );
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(180));
    pump_until(visual_cx, "debounced resource search sent", || {
        let calls = &h
            .server
            .state
            .lock()
            .expect("lock state")
            .list_resources_calls;
        calls.len() > initial_calls && calls.last().is_some_and(|c| c.q == "gpui")
    });

    // Clear query for full CRUD checks.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.clear_filters(window, cx));
    });
    pump_until(visual_cx, "resources reset after clear_filters", || {
        visual_cx.read_entity(&view, |v, _| v.resources().len() == 1)
    });

    // Reject unsafe non-http(s) URL locally without calling SaveResource.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_create_form(window, cx);
            v.form_inputs
                .title
                .update(cx, |i, cx| i.set_value("Unsafe Link", window, cx));
            v.form_inputs
                .url
                .update(cx, |i, cx| i.set_value("javascript:alert(1)", window, cx));
            assert!(v.has_unsaved_drafts(cx));
            v.submit_form(window, cx);
        });
    });
    visual_cx.read_entity(&view, |v, _| assert!(v.form_error.is_some()));
    assert!(
        h.server
            .state
            .lock()
            .expect("lock state")
            .save_resource_calls
            .is_empty()
    );

    // Fix URL to valid https:// and create.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.form_inputs.url.update(cx, |i, cx| {
                i.set_value("https://docs.rs/gpui/latest", window, cx);
            });
            v.form_inputs
                .topics
                .update(cx, |i, cx| i.set_value("gpui", window, cx));
            v.form_inputs.when_to_read.update(cx, |i, cx| {
                i.set_value("When implementing GPUI views", window, cx);
            });
            v.submit_form(window, cx);
        });
    });
    pump_until(visual_cx, "new resource created", || {
        visual_cx.read_entity(&view, |v, _| v.resources().len() == 2)
    });

    // Edit the created resource.
    let created: ResourceItem = visual_cx.read_entity(&view, |v, _| {
        v.resources()
            .iter()
            .find(|r| r.url == "https://docs.rs/gpui/latest")
            .cloned()
            .expect("created resource")
    });
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_edit_form(&created, window, cx);
            v.form_inputs
                .title
                .update(cx, |i, cx| i.set_value("GPUI API Docs", window, cx));
            v.submit_form(window, cx);
        });
    });
    pump_until(visual_cx, "resource edited", || {
        visual_cx.read_entity(&view, |v, _| {
            v.resources()
                .iter()
                .any(|r| r.id == created.id && r.title == "GPUI API Docs")
        })
    });

    // Delete resource.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.delete_confirmed(created.id.clone(), window, cx)
        });
    });
    pump_until(visual_cx, "resource deleted", || {
        visual_cx.read_entity(&view, |v, _| {
            !v.resources().iter().any(|r| r.id == created.id)
        })
    });
}

#[gpui::test]
fn learnings_concurrent_item_mutations_and_discard_cleanup(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);

    navigate_shell(&h.shell, visual_cx, AppRoute::Learnings);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.learnings_view.clone());
    pump_until(visual_cx, "learnings loaded", || {
        visual_cx.read_entity(&view, |v, _| v.learnings().len() == 2)
    });

    // Hold learn-1's status update while learn-2 completes concurrently.
    let entered = Arc::new(AtomicBool::new(false));
    let (release_tx, release_rx) = watch::channel(false);
    h.server.state.lock().expect("lock state").held_status = Some(HeldStatusGate {
        target_id: "learn-1".to_string(),
        entered: Arc::clone(&entered),
        release: release_rx,
    });

    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.update_status(
                "learn-1".to_string(),
                pb::LearningStatus::Active,
                window,
                cx,
            );
            v.update_status(
                "learn-2".to_string(),
                pb::LearningStatus::Archived,
                window,
                cx,
            );
            // Duplicate call for in-flight learn-1 must be ignored.
            v.update_status(
                "learn-1".to_string(),
                pb::LearningStatus::Rejected,
                window,
                cx,
            );
        });
    });

    pump_until(
        visual_cx,
        "learn-2 finishes while learn-1 stays pending",
        || {
            entered.load(Ordering::SeqCst)
                && visual_cx.read_entity(&view, |v, _| {
                    v.pending_item_tasks.contains_key("learn-1")
                        && !v.pending_item_tasks.contains_key("learn-2")
                        && v.learnings()
                            .iter()
                            .any(|l| l.id == "learn-2" && l.status == pb::LearningStatus::Archived)
                })
        },
    );

    let _ = release_tx.send(true);
    pump_until(
        visual_cx,
        "learn-1 finishes after release without losing Archived learn-2",
        || {
            visual_cx.read_entity(&view, |v, _| {
                v.pending_item_tasks.is_empty()
                    && v.learnings()
                        .iter()
                        .any(|l| l.id == "learn-1" && l.status == pb::LearningStatus::Active)
                    && v.learnings()
                        .iter()
                        .any(|l| l.id == "learn-2" && l.status == pb::LearningStatus::Archived)
            })
        },
    );

    // Create form captures initial languages so toolbar filter changes do not cause false dirty state.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.language_filter = LanguageScopeFilter::Language("rust".to_string());
            v.open_create_form(window, cx);
            v.language_filter = LanguageScopeFilter::All;
        });
    });
    visual_cx.read_entity(&view, |v, cx| {
        assert!(
            !v.has_unsaved_drafts(cx),
            "toolbar language filter change must not mark untouched create form dirty"
        );
    });

    // Editing languages marks Create form dirty, triggers confirm, and clears on confirmed leave.
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.form_inputs
                .languages
                .update(cx, |i, cx| i.set_value("go", window, cx));
        });
    });
    visual_cx.read_entity(&view, |v, cx| assert!(v.has_unsaved_drafts(cx)));

    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |this, cx| this.navigate(AppRoute::Home, window, cx));
    });
    draw_frames(visual_cx, 1);
    visual_cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        assert!(h.shell.update(cx, |this, cx| this.navigate_confirmed(
            AppRoute::Home,
            window,
            cx
        )));
        assert_eq!(h.shell.read(cx).route(), &AppRoute::Home);
    });
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&view, |v, cx| {
        assert!(!v.has_unsaved_drafts(cx));
        assert_eq!(v.panel, ActiveLearningPanel::None);
        assert!(v.form_inputs.languages.read(cx).value().is_empty());
    });
}

#[gpui::test]
fn instructions_empty_db_not_found_edit_save_and_discard(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);
    h.server
        .state
        .lock()
        .expect("lock state")
        .instructions
        .clear();

    navigate_shell(&h.shell, visual_cx, AppRoute::Instructions);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.instructions_view.clone());
    pump_until(visual_cx, "empty instructions initialized at r0", || {
        visual_cx.read_entity(&view, |v, _| {
            v.loaded.is_some()
                && v.viewing_revision == 0
                && v.latest_revision == 0
                && v.error.is_none()
        })
    });

    visual_cx.read_entity(&view, |v, cx| {
        assert!(v.can_edit());
        assert!(!v.has_unsaved_edits(cx));
    });

    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.editor_state
                .update(cx, |ed, cx| ed.set_value("# First AGENTS.md", window, cx));
            assert!(v.has_unsaved_edits(cx));
            v.save(window, cx);
        });
    });
    pump_until(visual_cx, "first instructions revision r1 saved", || {
        visual_cx.read_entity(&view, |v, cx| {
            !v.saving
                && v.viewing_revision == 1
                && v.latest_revision == 1
                && !v.has_unsaved_edits(cx)
                && v.save_error.is_none()
        })
    });

    // Silent refresh with a newer remote revision while dirty keeps edit mode and dirty guard active.
    h.server
        .state
        .lock()
        .expect("lock state")
        .instructions
        .push(pb::GlobalInstructions {
            revision: 2,
            content_md: "# Remote r2".to_string(),
            content_hash: "hash-r2".to_string(),
            source_agent: "agent".to_string(),
            created_at: Some(ts(1_797_640_250)),
        });
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.editor_state
                .update(cx, |ed, cx| ed.set_value("# Unsaved draft", window, cx));
            v.load_revision(0, false, window, cx);
        });
    });
    pump_until(
        visual_cx,
        "silent refresh flagged remote_update_available while dirty",
        || visual_cx.read_entity(&view, |v, _| v.remote_update_available),
    );
    visual_cx.read_entity(&view, |v, cx| {
        assert!(v.can_edit(), "silent newer revision must not lock editor");
        assert!(
            v.has_unsaved_edits(cx),
            "silent newer revision must keep dirty leave guard active"
        );
        assert_eq!(v.viewing_revision, 1);
        assert_eq!(v.latest_revision, 1);
    });

    // Confirmed leave resets draft back to saved r1 content without firing an extra fetch RPC.
    let calls_before_leave = h
        .server
        .state
        .lock()
        .expect("lock state")
        .get_instructions_calls
        .len();
    visual_cx.update(|window, cx| {
        assert!(view.read(cx).has_unsaved_edits(cx));
        h.shell.update(cx, |this, cx| {
            this.navigate_confirmed(AppRoute::Home, window, cx)
        });
        assert_eq!(h.shell.read(cx).route(), &AppRoute::Home);
    });
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&view, |v, cx| {
        assert!(!v.has_unsaved_edits(cx));
        assert_eq!(
            v.editor_state.read(cx).value().as_ref(),
            "# First AGENTS.md"
        );
    });
    assert_eq!(
        h.server
            .state
            .lock()
            .expect("lock state")
            .get_instructions_calls
            .len(),
        calls_before_leave
    );
}

#[gpui::test]
fn resources_edit_dirty_detection_and_discard_cleanup(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);

    navigate_shell(&h.shell, visual_cx, AppRoute::Resources);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.resources_view.clone());
    pump_until(visual_cx, "resources loaded", || {
        visual_cx.read_entity(&view, |v, _| !v.resources().is_empty())
    });

    let item = visual_cx.read_entity(&view, |v, _| v.resources()[0].clone());
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.open_edit_form(&item, window, cx));
    });
    visual_cx.read_entity(&view, |v, cx| {
        assert!(v.form_open);
        assert!(
            !v.has_unsaved_drafts(cx),
            "untouched edit form must not trigger dirty guard"
        );
    });

    // Untouched edit form allows immediate navigation without a modal dialog.
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |this, cx| this.navigate(AppRoute::Home, window, cx));
    });
    draw_frames(visual_cx, 1);
    visual_cx.update(|window, cx| {
        assert!(!window.has_active_dialog(cx));
        assert_eq!(h.shell.read(cx).route(), &AppRoute::Home);
    });

    // Navigate back and verify edits to individual fields mark the form dirty.
    navigate_shell(&h.shell, visual_cx, AppRoute::Resources);
    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.open_edit_form(&item, window, cx);
            v.form_inputs
                .topics
                .update(cx, |i, cx| i.set_value("gpui, layout", window, cx));
        });
    });
    visual_cx.read_entity(&view, |v, cx| assert!(v.has_unsaved_drafts(cx)));

    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.form_inputs
                .topics
                .update(cx, |i, cx| i.set_value("gpui", window, cx));
        });
    });
    visual_cx.read_entity(&view, |v, cx| assert!(!v.has_unsaved_drafts(cx)));

    visual_cx.update(|_window, cx| {
        view.update(cx, |v, _| {
            v.form_project = "beta".to_string();
        });
    });
    visual_cx.read_entity(&view, |v, cx| assert!(v.has_unsaved_drafts(cx)));

    // Dirty Edit form opens confirm dialog and clears baseline + fields on confirmed leave.
    visual_cx.update(|window, cx| {
        h.shell
            .update(cx, |this, cx| this.navigate(AppRoute::Home, window, cx));
    });
    draw_frames(visual_cx, 1);
    visual_cx.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        assert_eq!(h.shell.read(cx).route(), &AppRoute::Resources);
        assert!(h.shell.update(cx, |this, cx| this.navigate_confirmed(
            AppRoute::Home,
            window,
            cx
        )));
        assert_eq!(h.shell.read(cx).route(), &AppRoute::Home);
    });
    draw_frames(visual_cx, 1);
    visual_cx.read_entity(&view, |v, cx| {
        assert!(!v.form_open);
        assert!(!v.has_unsaved_drafts(cx));
        assert!(v.form_inputs.title.read(cx).value().is_empty());
        assert!(v.form_inputs.topics.read(cx).value().is_empty());
        assert!(v.form_inputs.notes.read(cx).value().is_empty());
    });
}

#[test]
fn valid_http_url_scheme_and_host_table() {
    struct UrlCase {
        input: &'static str,
        expected: Option<&'static str>,
    }

    let cases = [
        UrlCase {
            input: "https://example.com/docs",
            expected: Some("https://example.com/docs"),
        },
        UrlCase {
            input: "  http://localhost:8080/path?x=1  ",
            expected: Some("http://localhost:8080/path?x=1"),
        },
        UrlCase {
            input: "javascript:alert(1)",
            expected: None,
        },
        UrlCase {
            input: "data:text/html,<script>",
            expected: None,
        },
        UrlCase {
            input: "file:///etc/passwd",
            expected: None,
        },
        UrlCase {
            input: "ftp://example.com/file",
            expected: None,
        },
        UrlCase {
            input: "",
            expected: None,
        },
        UrlCase {
            input: "https://",
            expected: None,
        },
        UrlCase {
            input: "not a url",
            expected: None,
        },
    ];

    for case in cases {
        assert_eq!(
            valid_http_url(case.input).as_deref(),
            case.expected,
            "case input: {:?}",
            case.input
        );
    }
}

#[gpui::test]
fn learnings_resize_virtualizes_and_keeps_scrolled_card_anchored(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);
    let now_ts = ts(1_797_640_000);
    {
        let mut guard = h.server.state.lock().expect("lock state");
        guard.learnings = (0..200)
            .map(|idx| match idx {
                0 => pb::Learning {
                    id: "reject-hacky-solutions-verify-before-recommending".to_string(),
                    project: String::new(),
                    languages: vec![],
                    category: pb::LearningCategory::Engineering as i32,
                    title: "Reject hacky solutions and verify runtime semantics before recommending".to_string(),
                    content: "Never propose or accept hacky workarounds in code or infrastructure. Before recommending an architecture, verify actual runtime behavior (such as proxy idle timeouts, keepalive framing, and library semantics) against the real codebase and upstream docs. Push back when a cleaner direct design exists, and ask directly when trade-offs are unclear instead of defaulting to global overrides or dummy heartbeats.".to_string(),
                    evidence: "Verified across multiple upstream audits and runtime checks.".to_string(),
                    status: pb::LearningStatus::Active as i32,
                    source_agent: "human".to_string(),
                    created_at: Some(now_ts),
                    updated_at: Some(now_ts),
                },
                1 => pb::Learning {
                    id: "mark-completed-issue-checkboxes".to_string(),
                    project: String::new(),
                    languages: vec![],
                    category: pb::LearningCategory::Workflow as i32,
                    title: "Mark completed issue checkboxes after merging PRs".to_string(),
                    content: "Update and check off completed checkboxes on parent GitHub issues immediately after merging a related PR.".to_string(),
                    evidence: String::new(),
                    status: pb::LearningStatus::Active as i32,
                    source_agent: "human".to_string(),
                    created_at: Some(now_ts),
                    updated_at: Some(now_ts),
                },
                _ => pb::Learning {
                    id: format!("rule-{idx:03}"),
                    project: "alpha".to_string(),
                    languages: vec!["rust".to_string()],
                    category: pb::LearningCategory::Engineering as i32,
                    title: format!("Use clear named types for state {idx}"),
                    content: "Keep helper functions focused and avoid opaque multi-field tuples across modules.".to_string(),
                    evidence: String::new(),
                    status: pb::LearningStatus::Active as i32,
                    source_agent: "agent".to_string(),
                    created_at: Some(now_ts),
                    updated_at: Some(now_ts),
                },
            })
            .collect();
    }

    navigate_shell(&h.shell, visual_cx, AppRoute::Learnings);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.learnings_view.clone());
    pump_until(visual_cx, "200 learnings loaded", || {
        visual_cx.read_entity(&view, |v, _| {
            !v.loading && v.error.is_none() && v.learnings().len() == 200
        })
    });

    visual_cx.simulate_resize(gpui::size(px(1360.), px(900.)));
    draw_frames(visual_cx, 3);

    let header = visual_cx
        .debug_bounds("learnings-header")
        .expect("learnings-header bounds");
    let scroll = visual_cx
        .debug_bounds("learnings-view-scroll")
        .expect("learnings-view-scroll bounds");
    let card0 = visual_cx
        .debug_bounds("learning-card-0")
        .expect("learning-card-0 bounds");
    assert!(
        header.bottom() <= scroll.top() + px(1.0),
        "header bottom ({:?}) must not overlap scroll top ({:?})",
        header.bottom(),
        scroll.top()
    );
    assert!(
        card0.top() >= scroll.top() + px(20.0),
        "card0 top ({:?}) must stay below scroll top + 20px ({:?})",
        card0.top(),
        scroll.top() + px(20.0)
    );
    assert!(
        visual_cx.debug_bounds("learning-card-199").is_none(),
        "off-screen learning-card-199 must not be mounted when scrolled to top"
    );

    let card1_initial = visual_cx
        .debug_bounds("learning-card-1")
        .expect("learning-card-1 bounds");
    let mut remaining = (card1_initial.top() - scroll.top() + px(4.0)).max(px(1.0));
    while remaining > px(0.0) {
        let step = remaining.min(px(100.0));
        visual_cx.simulate_event(gpui::ScrollEvent {
            position: scroll.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), -step)),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 1);
        remaining -= step;
    }
    draw_frames(visual_cx, 2);

    let scroll_before = visual_cx
        .debug_bounds("learnings-view-scroll")
        .expect("learnings-view-scroll bounds after scroll");
    let card1_before = visual_cx
        .debug_bounds("learning-card-1")
        .expect("learning-card-1 bounds after scroll");
    let card1_rel_before = card1_before.top() - scroll_before.top();
    assert!(
        card1_rel_before <= px(0.0) && card1_rel_before >= px(-20.0),
        "expected card1 to be anchored at top of scroll viewport (got rel top {:?})",
        card1_rel_before
    );

    for (label, sz) in [
        ("narrow-960x720", gpui::size(px(960.), px(720.))),
        ("wide-1360x900", gpui::size(px(1360.), px(900.))),
    ] {
        visual_cx.simulate_resize(sz);
        draw_frames(visual_cx, 3);
        let header_after = visual_cx
            .debug_bounds("learnings-header")
            .expect("learnings-header bounds after resize");
        let scroll_after = visual_cx
            .debug_bounds("learnings-view-scroll")
            .expect("learnings-view-scroll bounds after resize");
        assert!(
            header_after.bottom() <= scroll_after.top() + px(1.0),
            "[{label}] header bottom ({:?}) must not overlap scroll top ({:?})",
            header_after.bottom(),
            scroll_after.top()
        );
        let card1_after = visual_cx
            .debug_bounds("learning-card-1")
            .expect("learning-card-1 bounds after resize");
        let card1_rel_after = card1_after.top() - scroll_after.top();
        assert!(
            (card1_rel_after - card1_rel_before).abs() <= px(1.0),
            "[{label}] card1 viewport-relative top shifted from {:?} to {:?} when card0 wrapped above viewport",
            card1_rel_before,
            card1_rel_after
        );
    }
}

#[gpui::test]
fn resources_resize_virtualizes_and_keeps_scrolled_card_anchored(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);
    let now_ts = ts(1_797_640_000);
    {
        let mut guard = h.server.state.lock().expect("lock state");
        guard.resources = (0..200)
            .map(|idx| match idx {
                0 => pb::Resource {
                    id: "rust-perf-book-long".to_string(),
                    project: String::new(),
                    languages: vec!["rust".to_string()],
                    topics: vec!["performance".to_string()],
                    title: "The Rust Performance Book".to_string(),
                    url: "https://nnethercote.github.io/perf-book/".to_string(),
                    when_to_read: "Read before profiling allocations, benchmarking hot loops, optimizing layout, or changing data structures across desktop and backend Rust crates so every change is backed by measurements rather than guesswork.".to_string(),
                    notes: "Always verify memory allocations, layout thrashing, and off-screen work before adding caches. Measure baseline timing with reproducible datasets, isolate one hypothesis per change, and verify that resize paths only lay out visible cards instead of remounting hundreds of markdown widgets.".to_string(),
                    source_agent: "human".to_string(),
                    created_at: Some(now_ts),
                    updated_at: Some(now_ts),
                },
                1 => pb::Resource {
                    id: "gpui-api-reference".to_string(),
                    project: String::new(),
                    languages: vec!["rust".to_string()],
                    topics: vec!["ui".to_string()],
                    title: "GPUI API Reference".to_string(),
                    url: "https://docs.rs/gpui/latest".to_string(),
                    when_to_read: "Read when implementing virtualized lists and scrollbars.".to_string(),
                    notes: String::new(),
                    source_agent: "human".to_string(),
                    created_at: Some(now_ts),
                    updated_at: Some(now_ts),
                },
                _ => pb::Resource {
                    id: format!("res-{idx:03}"),
                    project: "alpha".to_string(),
                    languages: vec!["go".to_string()],
                    topics: vec!["docs".to_string()],
                    title: format!("Reference Guide {idx}"),
                    url: format!("https://example.com/guide/{idx}"),
                    when_to_read: "Read when working on service internals.".to_string(),
                    notes: String::new(),
                    source_agent: "agent".to_string(),
                    created_at: Some(now_ts),
                    updated_at: Some(now_ts),
                },
            })
            .collect();
    }

    navigate_shell(&h.shell, visual_cx, AppRoute::Resources);
    let view = visual_cx.read_entity(&h.shell, |this, _| this.resources_view.clone());
    pump_until(visual_cx, "200 resources loaded", || {
        visual_cx.read_entity(&view, |v, _| {
            !v.loading && v.error.is_none() && v.resources().len() == 200
        })
    });

    visual_cx.simulate_resize(gpui::size(px(1360.), px(900.)));
    draw_frames(visual_cx, 3);

    let header = visual_cx
        .debug_bounds("resources-header")
        .expect("resources-header bounds");
    let scroll = visual_cx
        .debug_bounds("resources-view-scroll")
        .expect("resources-view-scroll bounds");
    let card0 = visual_cx
        .debug_bounds("resource-card-0")
        .expect("resource-card-0 bounds");
    assert!(
        header.bottom() <= scroll.top() + px(1.0),
        "header bottom ({:?}) must not overlap scroll top ({:?})",
        header.bottom(),
        scroll.top()
    );
    assert!(
        card0.top() >= scroll.top() + px(20.0),
        "card0 top ({:?}) must stay below scroll top + 20px ({:?})",
        card0.top(),
        scroll.top() + px(20.0)
    );
    assert!(
        visual_cx.debug_bounds("resource-card-199").is_none(),
        "off-screen resource-card-199 must not be mounted when scrolled to top"
    );

    let card1_initial = visual_cx
        .debug_bounds("resource-card-1")
        .expect("resource-card-1 bounds");
    let mut remaining = (card1_initial.top() - scroll.top() + px(4.0)).max(px(1.0));
    while remaining > px(0.0) {
        let step = remaining.min(px(100.0));
        visual_cx.simulate_event(gpui::ScrollEvent {
            position: scroll.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), -step)),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw_frames(visual_cx, 1);
        remaining -= step;
    }
    draw_frames(visual_cx, 2);

    let scroll_before = visual_cx
        .debug_bounds("resources-view-scroll")
        .expect("resources-view-scroll bounds after scroll");
    let card1_before = visual_cx
        .debug_bounds("resource-card-1")
        .expect("resource-card-1 bounds after scroll");
    let card1_rel_before = card1_before.top() - scroll_before.top();
    assert!(
        card1_rel_before <= px(0.0) && card1_rel_before >= px(-20.0),
        "expected card1 to be anchored at top of scroll viewport (got rel top {:?})",
        card1_rel_before
    );

    for (label, sz) in [
        ("narrow-960x720", gpui::size(px(960.), px(720.))),
        ("wide-1360x900", gpui::size(px(1360.), px(900.))),
    ] {
        visual_cx.simulate_resize(sz);
        draw_frames(visual_cx, 3);
        let header_after = visual_cx
            .debug_bounds("resources-header")
            .expect("resources-header bounds after resize");
        let scroll_after = visual_cx
            .debug_bounds("resources-view-scroll")
            .expect("resources-view-scroll bounds after resize");
        assert!(
            header_after.bottom() <= scroll_after.top() + px(1.0),
            "[{label}] header bottom ({:?}) must not overlap scroll top ({:?})",
            header_after.bottom(),
            scroll_after.top()
        );
        let card1_after = visual_cx
            .debug_bounds("resource-card-1")
            .expect("resource-card-1 bounds after resize");
        let card1_rel_after = card1_after.top() - scroll_after.top();
        assert!(
            (card1_rel_after - card1_rel_before).abs() <= px(1.0),
            "[{label}] card1 viewport-relative top shifted from {:?} to {:?} when card0 wrapped above viewport",
            card1_rel_before,
            card1_rel_after
        );
    }
}

#[gpui::test]
fn learnings_and_resources_transition_cleanly_between_zero_and_one_item(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);
    let now_ts = ts(1_797_640_000);
    {
        let mut guard = h.server.state.lock().expect("lock state");
        guard.learnings.clear();
        guard.resources.clear();
    }

    // Learnings: 0 -> 1 -> 0.
    navigate_shell(&h.shell, visual_cx, AppRoute::Learnings);
    let learnings_view = visual_cx.read_entity(&h.shell, |this, _| this.learnings_view.clone());
    pump_until(visual_cx, "empty learnings loaded", || {
        visual_cx.read_entity(&learnings_view, |v, _| {
            !v.loading && v.learnings().is_empty()
        })
    });
    draw_frames(visual_cx, 2);
    assert!(visual_cx.debug_bounds("learning-card-0").is_none());
    assert!(
        visual_cx.debug_bounds("learnings-empty-state").is_some(),
        "initial empty learnings view must render learnings-empty-state"
    );

    {
        let mut guard = h.server.state.lock().expect("lock state");
        guard.learnings.push(pb::Learning {
            id: "single-rule".to_string(),
            project: "alpha".to_string(),
            languages: vec!["rust".to_string()],
            category: pb::LearningCategory::Engineering as i32,
            title: "Single rule".to_string(),
            content: "Rule body.".to_string(),
            evidence: String::new(),
            status: pb::LearningStatus::Active as i32,
            source_agent: "human".to_string(),
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        });
    }
    visual_cx.update_entity(&learnings_view, |v, cx| v.reload(false, cx));
    pump_until(visual_cx, "single learning loaded", || {
        visual_cx.read_entity(&learnings_view, |v, _| {
            !v.loading && v.learnings().len() == 1
        })
    });
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx.debug_bounds("learning-card-0").is_some(),
        "0 -> 1 learnings transition must mount learning-card-0 instead of keeping EmptyState"
    );

    h.server.state.lock().expect("lock state").learnings.clear();
    visual_cx.update_entity(&learnings_view, |v, cx| v.reload(false, cx));
    pump_until(visual_cx, "learnings cleared", || {
        visual_cx.read_entity(&learnings_view, |v, _| {
            !v.loading && v.learnings().is_empty()
        })
    });
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx.debug_bounds("learning-card-0").is_none(),
        "1 -> 0 learnings transition must replace learning-card-0 with EmptyState"
    );
    assert!(
        visual_cx.debug_bounds("learnings-empty-state").is_some(),
        "1 -> 0 learnings transition must render learnings-empty-state"
    );

    // Resources: 0 -> 1 -> 0.
    navigate_shell(&h.shell, visual_cx, AppRoute::Resources);
    let resources_view = visual_cx.read_entity(&h.shell, |this, _| this.resources_view.clone());
    pump_until(visual_cx, "empty resources loaded", || {
        visual_cx.read_entity(&resources_view, |v, _| {
            !v.loading && v.resources().is_empty()
        })
    });
    draw_frames(visual_cx, 2);
    assert!(visual_cx.debug_bounds("resource-card-0").is_none());
    assert!(
        visual_cx.debug_bounds("resources-empty-state").is_some(),
        "initial empty resources view must render resources-empty-state"
    );

    {
        let mut guard = h.server.state.lock().expect("lock state");
        guard.resources.push(pb::Resource {
            id: "single-res".to_string(),
            project: "alpha".to_string(),
            languages: vec!["rust".to_string()],
            topics: vec!["docs".to_string()],
            title: "Single resource".to_string(),
            url: "https://example.com/single".to_string(),
            when_to_read: "Read when testing 0 to 1 transitions.".to_string(),
            notes: String::new(),
            source_agent: "human".to_string(),
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        });
    }
    visual_cx.update_entity(&resources_view, |v, cx| v.reload(false, cx));
    pump_until(visual_cx, "single resource loaded", || {
        visual_cx.read_entity(&resources_view, |v, _| {
            !v.loading && v.resources().len() == 1
        })
    });
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx.debug_bounds("resource-card-0").is_some(),
        "0 -> 1 resources transition must mount resource-card-0 instead of keeping EmptyState"
    );

    h.server.state.lock().expect("lock state").resources.clear();
    visual_cx.update_entity(&resources_view, |v, cx| v.reload(false, cx));
    pump_until(visual_cx, "resources cleared", || {
        visual_cx.read_entity(&resources_view, |v, _| {
            !v.loading && v.resources().is_empty()
        })
    });
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx.debug_bounds("resource-card-0").is_none(),
        "1 -> 0 resources transition must replace resource-card-0 with EmptyState"
    );
    assert!(
        visual_cx.debug_bounds("resources-empty-state").is_some(),
        "1 -> 0 resources transition must render resources-empty-state"
    );
}

#[gpui::test]
fn rev5_knowledge_scroll_hints_inactive_filter_and_error_scroll(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);
    let now_ts = ts(1_797_640_000);
    {
        let mut guard = h.server.state.lock().expect("lock state");
        guard.learnings = (0..50)
            .map(|idx| pb::Learning {
                id: format!("learn-{idx:02}"),
                project: if idx < 40 { "alpha" } else { "beta" }.to_string(),
                languages: vec!["rust".to_string()],
                category: pb::LearningCategory::Engineering as i32,
                title: format!("Rule {idx}"),
                content: "Keep code concise and measured.".to_string(),
                evidence: String::new(),
                status: pb::LearningStatus::Active as i32,
                source_agent: "agent".to_string(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            })
            .collect();
        guard.resources = (0..40)
            .map(|idx| pb::Resource {
                id: format!("res-{idx:02}"),
                project: "alpha".to_string(),
                languages: vec!["rust".to_string()],
                topics: vec!["docs".to_string()],
                title: format!("Guide {idx}"),
                url: format!("https://example.com/{idx}"),
                when_to_read: "Read when verifying scroll height hints.".to_string(),
                notes: String::new(),
                source_agent: "agent".to_string(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            })
            .collect();
    }

    navigate_shell(&h.shell, visual_cx, AppRoute::Learnings);
    let learnings = visual_cx.read_entity(&h.shell, |this, _| this.learnings_view.clone());
    pump_until(visual_cx, "50 learnings loaded", || {
        visual_cx.read_entity(&learnings, |v, _| v.learnings().len() == 50)
    });
    visual_cx.simulate_resize(gpui::size(px(1200.), px(720.)));
    draw_frames(visual_cx, 4);
    let learn_max_y =
        visual_cx.read_entity(&learnings, |v, _| v.list_state.max_offset_for_scrollbar().y);
    assert!(
        learn_max_y > px(2500.),
        "learnings scrollbar must reflect full 50-item estimated height, got {learn_max_y:?}"
    );
    visual_cx.simulate_resize(gpui::size(px(960.), px(720.)));
    draw_frames(visual_cx, 4);
    let learn_max_y_resized =
        visual_cx.read_entity(&learnings, |v, _| v.list_state.max_offset_for_scrollbar().y);
    assert!(
        learn_max_y_resized > px(2500.),
        "learnings scrollbar must keep height hint after resize, got {learn_max_y_resized:?}"
    );

    // #822: Pre-seed an error row via failing reload, then clear_filters with NO draw_frames between.
    h.server
        .state
        .lock()
        .expect("lock")
        .fail_next_list_learnings = true;
    visual_cx.update(|_window, cx| {
        learnings.update(cx, |v, cx| v.reload(false, cx));
    });
    pump_until(visual_cx, "pre-seeded learnings error", || {
        visual_cx.read_entity(&learnings, |v, _| v.error.is_some() && !v.loading)
    });
    visual_cx.update(|window, cx| {
        learnings.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 12,
                offset_in_item: px(10.),
            });
            h.server
                .state
                .lock()
                .expect("lock")
                .fail_next_list_learnings = true;
            v.clear_filters(window, cx);
        });
    });
    pump_until(visual_cx, "failed filter reload recorded error", || {
        visual_cx.read_entity(&learnings, |v, _| v.error.is_some() && !v.loading)
    });
    visual_cx.read_entity(&learnings, |v, _| {
        assert_eq!(v.list_state.logical_scroll_top().item_ix, 0);
        assert_eq!(v.list_state.logical_scroll_top().offset_in_item, px(0.));
    });

    // Narrow learnings to the 40 "alpha" items before switching away for #793 / #869.
    visual_cx.update(|window, cx| {
        learnings.update(cx, |v, cx| {
            v.set_project_filter("alpha".to_string(), window, cx);
        });
    });
    pump_until(visual_cx, "40 alpha learnings loaded", || {
        visual_cx.read_entity(&learnings, |v, _| v.learnings().len() == 40 && !v.loading)
    });

    // #793 / #869: Inactive filter change appends 10 trailing items (splice 40..40, 10) without touching item 10.
    navigate_shell(&h.shell, visual_cx, AppRoute::Resources);
    let resources = visual_cx.read_entity(&h.shell, |this, _| this.resources_view.clone());
    pump_until(visual_cx, "40 resources loaded", || {
        visual_cx.read_entity(&resources, |v, _| v.resources().len() == 40)
    });
    visual_cx.simulate_resize(gpui::size(px(1200.), px(720.)));
    draw_frames(visual_cx, 4);
    let res_max_y =
        visual_cx.read_entity(&resources, |v, _| v.list_state.max_offset_for_scrollbar().y);
    assert!(
        res_max_y > px(2500.),
        "resources scrollbar must reflect full 40-item estimated height, got {res_max_y:?}"
    );
    visual_cx.simulate_resize(gpui::size(px(960.), px(720.)));
    draw_frames(visual_cx, 4);
    let res_max_y_resized =
        visual_cx.read_entity(&resources, |v, _| v.list_state.max_offset_for_scrollbar().y);
    assert!(
        res_max_y_resized > px(2500.),
        "resources scrollbar must keep height hint after resize, got {res_max_y_resized:?}"
    );
    // Matching #822 check for ResourcesView.
    h.server
        .state
        .lock()
        .expect("lock")
        .fail_next_list_resources = true;
    visual_cx.update(|_window, cx| {
        resources.update(cx, |v, cx| v.reload(false, cx));
    });
    pump_until(visual_cx, "pre-seeded resources error", || {
        visual_cx.read_entity(&resources, |v, _| v.error.is_some() && !v.loading)
    });
    visual_cx.update(|window, cx| {
        resources.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 12,
                offset_in_item: px(10.),
            });
            h.server
                .state
                .lock()
                .expect("lock")
                .fail_next_list_resources = true;
            v.clear_filters(window, cx);
        });
    });
    pump_until(
        visual_cx,
        "failed resources filter reload recorded error",
        || visual_cx.read_entity(&resources, |v, _| v.error.is_some() && !v.loading),
    );
    visual_cx.read_entity(&resources, |v, _| {
        assert_eq!(v.list_state.logical_scroll_top().item_ix, 0);
        assert_eq!(v.list_state.logical_scroll_top().offset_in_item, px(0.));
    });

    visual_cx.update(|window, cx| {
        learnings.update(cx, |v, cx| {
            assert!(v.error.is_none());
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 10,
                offset_in_item: px(8.),
            });
            v.set_project_filter(String::new(), window, cx);
            assert!(v.stale);
            assert!(v.pending_scroll_to_top);
            assert_eq!(v.list_state.logical_scroll_top().item_ix, 10);
        });
    });
    navigate_shell(&h.shell, visual_cx, AppRoute::Learnings);
    pump_until(visual_cx, "learnings reloaded after activation", || {
        visual_cx.read_entity(&learnings, |v, _| {
            v.learnings().len() == 50 && !v.stale && !v.loading
        })
    });
    visual_cx.read_entity(&learnings, |v, _| {
        assert!(!v.pending_scroll_to_top);
        assert_eq!(v.list_state.logical_scroll_top().item_ix, 0);
        assert_eq!(v.list_state.logical_scroll_top().offset_in_item, px(0.));
    });

    // Disconnected filter change scrolls list to top immediately.
    visual_cx.update(|window, cx| {
        learnings.update(cx, |v, cx| {
            v.connected = false;
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 5,
                offset_in_item: px(6.),
            });
            v.clear_filters(window, cx);
            assert!(v.stale);
            assert!(!v.pending_scroll_to_top);
            assert_eq!(v.list_state.logical_scroll_top().item_ix, 0);
            assert_eq!(v.list_state.logical_scroll_top().offset_in_item, px(0.));
        });
    });
}

#[gpui::test]
fn rev9_job_target_keyboard_activation_and_offscreen_form_focus(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);
    let now_ts = ts(1_797_640_000);
    {
        let mut guard = h.server.state.lock().expect("lock state");
        guard.resources = (0..40)
            .map(|idx| pb::Resource {
                id: format!("res-{idx:02}"),
                project: "alpha".to_string(),
                languages: vec!["rust".to_string()],
                topics: vec!["docs".to_string()],
                title: format!("Guide {idx}"),
                url: format!("https://example.com/{idx}"),
                when_to_read: "Read when testing offscreen form focus.".to_string(),
                notes: String::new(),
                source_agent: "agent".to_string(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            })
            .collect();
        guard.learnings = (0..40)
            .map(|idx| pb::Learning {
                id: format!("learn-{idx:02}"),
                project: "alpha".to_string(),
                languages: vec!["rust".to_string()],
                category: pb::LearningCategory::Engineering as i32,
                title: format!("Rule {idx}"),
                content: "Keep focus when scrolled offscreen.".to_string(),
                evidence: String::new(),
                status: pb::LearningStatus::Active as i32,
                source_agent: "agent".to_string(),
                created_at: Some(now_ts),
                updated_at: Some(now_ts),
            })
            .collect();
    }

    // #957: Tab reaches job-target-101 and Enter navigates to its document.
    navigate_shell(&h.shell, visual_cx, AppRoute::Jobs);
    let jobs = visual_cx.read_entity(&h.shell, |this, _| this.jobs_view.clone());
    pump_until(visual_cx, "jobs loaded for #957", || {
        visual_cx.read_entity(&jobs, |v, _| !v.jobs().is_empty())
    });
    visual_cx.simulate_accessibility_activation();
    visual_cx.simulate_resize(gpui::size(px(1200.), px(720.)));
    draw_frames(visual_cx, 3);
    assert!(visual_cx.debug_bounds("job-target-101").is_some());
    let tree_json =
        visual_cx.update(|window, _| window.debug_a11y_tree_json().expect("a11y tree json"));
    let tree: serde_json::Value = serde_json::from_str(&tree_json).expect("parse a11y tree json");
    let link_node = tree["nodes"]
        .as_object()
        .expect("nodes object")
        .values()
        .find(|n| n["element_id"].as_str() == Some("Name(\"job-target-101\")"))
        .unwrap_or_else(|| panic!("missing a11y node for job-target-101 in {tree_json}"));
    assert_eq!(link_node["aria"]["role"].as_str(), Some("Link"));
    assert_eq!(link_node["aria"]["label"].as_str(), Some("doc:doc-1"));
    let mut navigated = false;
    let enter = gpui::Keystroke::parse("enter").expect("enter keystroke");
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
        if matches!(route, AppRoute::Document { .. }) {
            navigated = true;
            break;
        }
        if !matches!(route, AppRoute::Jobs) {
            navigate_shell(&h.shell, visual_cx, AppRoute::Jobs);
            draw_frames(visual_cx, 2);
        }
    }
    assert!(
        navigated,
        "Tab + Enter in Jobs must activate a job target link"
    );

    // #960: Focused Resources form input stays reachable by keyboard after scrolling offscreen.
    navigate_shell(&h.shell, visual_cx, AppRoute::Resources);
    let resources = visual_cx.read_entity(&h.shell, |this, _| this.resources_view.clone());
    pump_until(visual_cx, "40 resources loaded for #960", || {
        visual_cx.read_entity(&resources, |v, _| v.resources().len() == 40)
    });
    visual_cx.update(|window, cx| {
        resources.update(cx, |v, cx| {
            v.open_create_form(window, cx);
            gpui::Focusable::focus_handle(v.form_inputs.title.read(cx), cx).focus(window, cx);
        });
    });
    draw_frames(visual_cx, 3);
    visual_cx.update(|_, cx| {
        resources.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 30,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
    });
    draw_frames(visual_cx, 3);
    visual_cx.simulate_keystrokes("x y z");
    visual_cx.run_until_parked();
    visual_cx.read_entity(&resources, |v, cx| {
        assert_eq!(v.form_inputs.title.read(cx).value().as_ref(), "xyz");
    });
    visual_cx.update(|_, cx| {
        resources.update(cx, |v, cx| {
            v.form_open = false;
            cx.notify();
        });
    });

    // #960: Focused Learnings ActivePanel input stays reachable after scrolling offscreen.
    navigate_shell(&h.shell, visual_cx, AppRoute::Learnings);
    let learnings = visual_cx.read_entity(&h.shell, |this, _| this.learnings_view.clone());
    pump_until(visual_cx, "40 learnings loaded for #960", || {
        visual_cx.read_entity(&learnings, |v, _| v.learnings().len() == 40)
    });
    visual_cx.update(|window, cx| {
        learnings.update(cx, |v, cx| {
            v.open_create_form(window, cx);
            gpui::Focusable::focus_handle(v.form_inputs.title.read(cx), cx).focus(window, cx);
        });
    });
    draw_frames(visual_cx, 3);
    visual_cx.update(|_, cx| {
        learnings.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 30,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
    });
    draw_frames(visual_cx, 3);
    visual_cx.simulate_keystrokes("a b c");
    visual_cx.run_until_parked();
    visual_cx.read_entity(&learnings, |v, cx| {
        assert_eq!(v.form_inputs.title.read(cx).value().as_ref(), "abc");
    });

    // #960: Focused Learnings inline tail scope editor input stays reachable offscreen.
    visual_cx.update(|window, cx| {
        learnings.update(cx, |v, cx| {
            v.panel = ActiveLearningPanel::None;
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            let first = v.learnings()[0].clone();
            v.open_scope_editor(&first, window, cx);
            v.scope_langs_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            cx.notify();
        });
    });
    draw_frames(visual_cx, 3);
    visual_cx.update(|window, cx| {
        learnings.update(cx, |v, cx| {
            gpui::Focusable::focus_handle(v.scope_langs_input.read(cx), cx).focus(window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.update(|_, cx| {
        learnings.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 30,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
    });
    draw_frames(visual_cx, 3);
    visual_cx.simulate_keystrokes("g o");
    visual_cx.run_until_parked();
    visual_cx.read_entity(&learnings, |v, cx| {
        assert_eq!(v.scope_langs_input.read(cx).value().as_ref(), "go");
    });
}

#[gpui::test]
fn project_detail_virtualizes_large_lists_with_visible_scrollbar(cx: &mut TestAppContext) {
    let (h, visual_cx) = open_kb_shell(cx);

    let now_ts = ts(1_797_640_000);
    let documents = (0..100)
        .map(|i| pb::Document {
            id: format!("big-doc-{i}"),
            project: "bigproj".to_string(),
            name: format!("doc-{i}"),
            doc_type: "spec".to_string(),
            title: format!("Document {i}"),
            summary: format!("Summary for document {i}"),
            tags: Vec::new(),
            current_revision: 1,
            revision: 1,
            content_md: String::new(),
            source_agent: "planner".to_string(),
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        })
        .collect();
    let notes = (0..100)
        .map(|i| pb::Note {
            id: format!("big-note-{i}"),
            project: "bigproj".to_string(),
            note_type: "project".to_string(),
            name: format!("note-{i}"),
            description: format!("Description for note {i}"),
            summary: String::new(),
            tags: Vec::new(),
            content: String::new(),
            content_hash: format!("h-{i}"),
            source_agent: "architect".to_string(),
            updated_at: Some(now_ts),
        })
        .collect();

    h.server
        .state
        .lock()
        .expect("lock state")
        .project_details
        .insert(
            "bigproj".to_string(),
            pb::GetProjectDetailResponse {
                project: "bigproj".to_string(),
                documents,
                notes,
                ..Default::default()
            },
        );

    navigate_shell(
        &h.shell,
        visual_cx,
        AppRoute::Project {
            name: "bigproj".to_string(),
        },
    );
    pump_until(visual_cx, "bigproj project detail loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.project_detail
                .as_ref()
                .is_some_and(|v| v.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 3);

    assert!(
        visual_cx.debug_bounds("project-detail-scroll").is_some(),
        "project-detail-scroll container must render"
    );
    assert!(
        visual_cx.debug_bounds("proj-doc-0").is_some(),
        "top document row must render"
    );
    assert!(
        visual_cx.debug_bounds("proj-note-99").is_none(),
        "bottom note row must be virtualized away before scrolling"
    );

    let (max_h, rows_len) = visual_cx.read_entity(&h.shell, |this, cx| {
        let v = this
            .project_detail
            .as_ref()
            .expect("project_detail")
            .read(cx);
        (v.list_state.max_offset_for_scrollbar().y, v.rows.len())
    });
    assert!(
        max_h > px(0.),
        "project-detail list must overflow vertically (got {max_h:?})"
    );
    assert_eq!(rows_len, 1 + 1 + 100 + 1 + 100);

    // Wheel-scroll over the virtualized list viewport and verify scroll_top advances.
    let vp_bounds = visual_cx
        .debug_bounds("project-detail-scroll")
        .expect("project-detail-scroll bounds");
    let top_before_wheel = visual_cx.read_entity(&h.shell, |this, cx| {
        this.project_detail
            .as_ref()
            .expect("project_detail")
            .read(cx)
            .list_state
            .logical_scroll_top()
    });
    visual_cx.simulate_event(gpui::ScrollEvent {
        position: vp_bounds.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-320.))),
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    draw_frames(visual_cx, 2);
    let top_after_wheel = visual_cx.read_entity(&h.shell, |this, cx| {
        this.project_detail
            .as_ref()
            .expect("project_detail")
            .read(cx)
            .list_state
            .logical_scroll_top()
    });
    assert!(
        top_after_wheel.item_ix > top_before_wheel.item_ix
            || (top_after_wheel.item_ix == top_before_wheel.item_ix
                && top_after_wheel.offset_in_item > top_before_wheel.offset_in_item),
        "wheel scroll over project-detail-scroll must advance scroll_top (before={top_before_wheel:?}, after={top_after_wheel:?})"
    );

    // Reset to top, then drag the always-visible vertical scrollbar thumb via pointer input.
    visual_cx.update(|window, cx| {
        let pd = h
            .shell
            .read(cx)
            .project_detail
            .clone()
            .expect("project_detail");
        pd.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        window.refresh();
    });
    draw_frames(visual_cx, 2);
    let sb_start = gpui::point(vp_bounds.right() - px(6.), vp_bounds.top() + px(24.));
    let sb_end = gpui::point(vp_bounds.right() - px(6.), vp_bounds.top() + px(220.));
    visual_cx.simulate_mouse_move(sb_start, None, Modifiers::none());
    draw_frames(visual_cx, 2);
    let top_before_drag = visual_cx.read_entity(&h.shell, |this, cx| {
        this.project_detail
            .as_ref()
            .expect("project_detail")
            .read(cx)
            .list_state
            .logical_scroll_top()
    });
    visual_cx.simulate_mouse_down(sb_start, gpui::MouseButton::Left, Modifiers::none());
    visual_cx.simulate_mouse_move(sb_end, Some(gpui::MouseButton::Left), Modifiers::none());
    visual_cx.simulate_mouse_up(sb_end, gpui::MouseButton::Left, Modifiers::none());
    draw_frames(visual_cx, 2);
    let top_after_drag = visual_cx.read_entity(&h.shell, |this, cx| {
        this.project_detail
            .as_ref()
            .expect("project_detail")
            .read(cx)
            .list_state
            .logical_scroll_top()
    });
    assert!(
        top_after_drag.item_ix > top_before_drag.item_ix
            || (top_after_drag.item_ix == top_before_drag.item_ix
                && top_after_drag.offset_in_item > top_before_drag.offset_in_item),
        "dragging project-detail scrollbar thumb must advance scroll_top (before={top_before_drag:?}, after={top_after_drag:?})"
    );

    // Scroll to the dynamically computed final row.
    visual_cx.update(|window, cx| {
        let pd = h
            .shell
            .read(cx)
            .project_detail
            .clone()
            .expect("project_detail");
        pd.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: rows_len - 1,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        window.refresh();
    });
    draw_frames(visual_cx, 3);

    assert!(
        visual_cx.debug_bounds("proj-note-99").is_some(),
        "scrolling to the bottom must render proj-note-99"
    );
}

#[gpui::test]
fn project_detail_renders_all_row_types_and_empty_sections(cx: &mut TestAppContext) {
    use super::project_detail::{ProjectCardKind, ProjectRow, ProjectSectionKind};

    let (h, visual_cx) = open_kb_shell(cx);
    navigate_shell(
        &h.shell,
        visual_cx,
        AppRoute::Project {
            name: "alpha".to_string(),
        },
    );
    pump_until(visual_cx, "alpha project detail loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.project_detail
                .as_ref()
                .is_some_and(|v| v.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 2);

    let (jobs_hdr_ix, rows) = visual_cx.read_entity(&h.shell, |this, cx| {
        let v = this
            .project_detail
            .as_ref()
            .expect("project_detail")
            .read(cx);
        let jobs_ix = v.rows.iter().position(|r| {
            matches!(
                r,
                ProjectRow::SectionHeader {
                    kind: ProjectSectionKind::Jobs,
                    ..
                }
            )
        });
        (jobs_ix.expect("jobs section header"), v.rows.clone())
    });
    assert!(rows.contains(&ProjectRow::Kpis));
    assert!(rows.contains(&ProjectRow::ReposCard));
    for kind in [
        ProjectCardKind::Document,
        ProjectCardKind::Note,
        ProjectCardKind::Benchmark,
        ProjectCardKind::GitHubItem,
        ProjectCardKind::Review,
        ProjectCardKind::Tutorial,
        ProjectCardKind::Resource,
        ProjectCardKind::Job,
    ] {
        assert!(
            rows.iter()
                .any(|r| matches!(r, ProjectRow::Card { kind: k, .. } if *k == kind))
        );
    }

    visual_cx.update(|window, cx| {
        let pd = h
            .shell
            .read(cx)
            .project_detail
            .clone()
            .expect("project_detail");
        pd.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: jobs_hdr_ix,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        window.refresh();
    });
    draw_frames(visual_cx, 2);
    assert!(
        visual_cx.debug_bounds("proj-open-jobs").is_some(),
        "proj-open-jobs button must render when scrolled to jobs section"
    );

    h.server
        .state
        .lock()
        .expect("lock state")
        .project_details
        .insert(
            "emptyproj".to_string(),
            pb::GetProjectDetailResponse {
                project: "emptyproj".to_string(),
                ..Default::default()
            },
        );
    navigate_shell(
        &h.shell,
        visual_cx,
        AppRoute::Project {
            name: "emptyproj".to_string(),
        },
    );
    pump_until(visual_cx, "emptyproj loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.project_detail.as_ref().is_some_and(|v| {
                v.read(cx)
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.project == "emptyproj")
            })
        })
    });
    draw_frames(visual_cx, 2);
    let empty_count = visual_cx.read_entity(&h.shell, |this, cx| {
        this.project_detail
            .as_ref()
            .expect("project_detail")
            .read(cx)
            .rows
            .iter()
            .filter(|r| matches!(r, ProjectRow::EmptySection(_)))
            .count()
    });
    assert_eq!(
        empty_count, 2,
        "empty project must render docs and notes empty sections"
    );
}

#[gpui::test]
fn project_detail_state_transitions_shrink_resize_delta_and_recovery(cx: &mut TestAppContext) {
    use super::project_detail::ProjectRow;

    let (h, visual_cx) = open_kb_shell(cx);
    let now_ts = ts(1_797_640_000);
    let docs_40: Vec<pb::Document> = (0..40)
        .map(|i| pb::Document {
            id: format!("dyn-doc-{i}"),
            project: "dyn-canonical".to_string(),
            name: format!("doc-{i}"),
            doc_type: "spec".to_string(),
            title: format!("Dynamic doc {i}"),
            summary: format!("Summary {i}"),
            tags: Vec::new(),
            current_revision: 1,
            revision: 1,
            content_md: String::new(),
            source_agent: "planner".to_string(),
            created_at: Some(now_ts),
            updated_at: Some(now_ts),
        })
        .collect();
    h.server
        .state
        .lock()
        .expect("lock state")
        .project_details
        .insert(
            "dyn-route".to_string(),
            pb::GetProjectDetailResponse {
                project: "dyn-canonical".to_string(),
                documents: docs_40.clone(),
                ..Default::default()
            },
        );

    navigate_shell(
        &h.shell,
        visual_cx,
        AppRoute::Project {
            name: "dyn-route".to_string(),
        },
    );
    pump_until(visual_cx, "dyn-route loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.project_detail
                .as_ref()
                .is_some_and(|v| v.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 2);

    // Resize updates hinted_width once and subsequent keep_row_height_hint returns false.
    let pd = visual_cx
        .read_entity(&h.shell, |this, _| this.project_detail.clone())
        .expect("project_detail");
    let hinted_before = visual_cx.read_entity(&pd, |v, _| v.hinted_width);
    assert!(
        hinted_before.is_some_and(|w| w > px(0.)),
        "expected positive hinted_width before resize, got {hinted_before:?}"
    );
    visual_cx.simulate_resize(gpui::size(px(900.), px(700.)));
    draw_frames(visual_cx, 3);
    let (hinted_w, repeated_rehint, max_scroll_y) = visual_cx.update_entity(&pd, |v, _| {
        let w = v.hinted_width;
        let repeat = v.keep_row_height_hint();
        let max_y = v.list_state.max_offset_for_scrollbar().y;
        (w, repeat, max_y)
    });
    assert!(hinted_w.is_some_and(|w| w > px(0.)));
    assert_ne!(
        hinted_w, hinted_before,
        "resize must update hinted_width (before={hinted_before:?}, after={hinted_w:?})"
    );
    assert!(
        !repeated_rehint,
        "repeat keep_row_height_hint must return false"
    );
    assert!(
        max_scroll_y > px(0.),
        "resized project detail list must still overflow vertically (got {max_scroll_y:?})"
    );

    // Push a workspace delta keyed by route slug (different from canonical detail.project).
    h.server
        .push_workspace_delta(pb::workspace_delta::Change::ProjectsUpdated(
            pb::WorkspaceProjectsUpdated {
                projects: vec![pb::WorkspaceProjectSummary {
                    project: "dyn-route".to_string(),
                    documents: 7,
                    notes: 3,
                    active_learnings: 2,
                    candidate_learnings: 0,
                    open_reviews: 1,
                    active_tutorials: 0,
                    active_jobs: 0,
                    failed_jobs: 0,
                    benchmarks: 4,
                    last_updated_at: Some(now_ts),
                    ..Default::default()
                }],
            },
        ));
    pump_until(visual_cx, "fallback route slug KPI updated", || {
        visual_cx.read_entity(&pd, |v, _| {
            v.last_signature
                .summary
                .as_ref()
                .is_some_and(|s| s.documents == 7 && s.notes == 3)
        })
    });

    // Scroll to item_ix 5 before disconnect/reconnect to exercise status-row +1/-1 index shifts.
    visual_cx.update(|window, cx| {
        pd.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: 5,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        window.refresh();
    });
    draw_frames(visual_cx, 2);
    assert_eq!(
        visual_cx.read_entity(&pd, |v, _| v.list_state.logical_scroll_top().item_ix),
        5,
        "precondition scroll must sit at item_ix 5 before disconnect"
    );

    // Disconnect clears cached summary, inserts DisconnectedState, and shifts scroll anchor +1.
    visual_cx.update_entity(&pd, |v, cx| v.disconnect_for_connection(cx));
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&pd, |v, _| {
        assert!(
            v.last_signature.summary.is_none(),
            "disconnect must clear cached project summary"
        );
        assert!(
            v.rows.contains(&ProjectRow::DisconnectedState),
            "disconnect must insert DisconnectedState row"
        );
        assert_eq!(
            v.list_state.logical_scroll_top().item_ix,
            6,
            "inserting DisconnectedState at index 1 must shift scroll anchor from 5 to 6"
        );
    });

    // Reconnect with cached detail and no error removes DisconnectedState, restores summary, and shifts anchor -1.
    visual_cx.update_entity(&pd, |v, cx| v.reload_if_needed_on_recovery(cx));
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&pd, |v, _| {
        assert!(
            !v.rows.contains(&ProjectRow::DisconnectedState),
            "reconnect recovery must remove DisconnectedState when detail is cached"
        );
        assert_eq!(
            v.last_signature.summary.as_ref().map(|s| s.documents),
            Some(7),
            "reconnect recovery must restore cached summary"
        );
        assert_eq!(
            v.list_state.logical_scroll_top().item_ix,
            5,
            "removing DisconnectedState at index 1 must shift scroll anchor from 6 back to 5"
        );
    });

    // Scroll to bottom, shrink payload to 25 overflowing docs, reload via workspace delta, and verify clamping.
    let initial_len = visual_cx.read_entity(&pd, |v, _| v.rows.len());
    visual_cx.update(|window, cx| {
        pd.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: initial_len - 1,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        window.refresh();
    });
    draw_frames(visual_cx, 2);
    h.server
        .state
        .lock()
        .expect("lock state")
        .project_details
        .insert(
            "dyn-route".to_string(),
            pb::GetProjectDetailResponse {
                project: "dyn-canonical".to_string(),
                documents: docs_40.into_iter().take(25).collect(),
                ..Default::default()
            },
        );
    h.server
        .push_workspace_delta(pb::workspace_delta::Change::ProjectsUpdated(
            pb::WorkspaceProjectsUpdated {
                projects: vec![pb::WorkspaceProjectSummary {
                    project: "dyn-route".to_string(),
                    documents: 25,
                    notes: 0,
                    active_learnings: 2,
                    candidate_learnings: 0,
                    open_reviews: 1,
                    active_tutorials: 0,
                    active_jobs: 0,
                    failed_jobs: 0,
                    benchmarks: 4,
                    last_updated_at: Some(now_ts),
                    ..Default::default()
                }],
            },
        ));
    pump_until(visual_cx, "shrink delta updated summary", || {
        visual_cx.read_entity(&pd, |v, _| {
            v.last_signature
                .summary
                .as_ref()
                .is_some_and(|s| s.documents == 25)
        })
    });
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(250));
    pump_until(visual_cx, "shrunk project detail reloaded", || {
        visual_cx.read_entity(&pd, |v, _| {
            v.detail.as_ref().is_some_and(|d| d.documents.len() == 25)
        })
    });
    assert_eq!(
        visual_cx.read_entity(&pd, |v, _| v.hinted_width),
        hinted_w,
        "rebuild_rows during reload must preserve hinted_width before prepaint"
    );
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&pd, |v, _| {
        let top_ix = v.list_state.logical_scroll_top().item_ix;
        assert!(
            top_ix > 0 && top_ix < v.rows.len(),
            "scroll position must clamp to a non-zero row inside shrunk overflowing list (top_ix={top_ix}, len={})",
            v.rows.len()
        );
    });

    // Connection reset returns scroll to top.
    visual_cx.update_entity(&pd, |v, cx| v.reset_for_connection(true, cx));
    pump_until(visual_cx, "reset reload complete", || {
        visual_cx.read_entity(&pd, |v, _| v.detail.is_some() && !v.loading)
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&pd, |v, _| {
        assert_eq!(v.list_state.logical_scroll_top().item_ix, 0);
    });
}

#[gpui::test]
fn project_detail_github_row_navigates_internally_and_keeps_external_link(cx: &mut TestAppContext) {
    use super::project_detail::{ProjectCardKind, ProjectDetailEvent, ProjectRow};

    let (h, visual_cx) = open_kb_shell(cx);
    navigate_shell(
        &h.shell,
        visual_cx,
        AppRoute::Project {
            name: "alpha".to_string(),
        },
    );
    pump_until(visual_cx, "alpha project detail loaded", || {
        visual_cx.read_entity(&h.shell, |this, cx| {
            this.project_detail
                .as_ref()
                .is_some_and(|v| v.read(cx).detail.is_some())
        })
    });
    draw_frames(visual_cx, 2);

    let (pd, gh_row_ix) = visual_cx.read_entity(&h.shell, |this, cx| {
        let pd = this.project_detail.clone().expect("project_detail");
        let ix = pd
            .read(cx)
            .rows
            .iter()
            .position(|r| {
                matches!(
                    r,
                    ProjectRow::Card {
                        kind: ProjectCardKind::GitHubItem,
                        index: 0
                    }
                )
            })
            .expect("github item row");
        (pd, ix)
    });

    let emitted: Rc<RefCell<Vec<ProjectDetailEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let emitted_ref = Rc::clone(&emitted);
    visual_cx.update(|_, cx| {
        cx.subscribe(&pd, move |_, event: &ProjectDetailEvent, _| {
            emitted_ref.borrow_mut().push(event.clone());
        })
        .detach();
    });

    visual_cx.update(|window, cx| {
        pd.update(cx, |v, cx| {
            v.list_state.scroll_to(gpui::ListOffset {
                item_ix: gh_row_ix,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        window.refresh();
    });
    draw_frames(visual_cx, 2);

    let ext_bounds = visual_cx
        .debug_bounds("proj-gh-ext-0")
        .expect("trailing external link icon bounds");
    visual_cx.simulate_click(ext_bounds.center(), Modifiers::none());
    draw_frames(visual_cx, 1);
    assert!(
        emitted.borrow().is_empty(),
        "clicking external link icon must not navigate internally"
    );

    let row_bounds = visual_cx
        .debug_bounds("proj-gh-0")
        .expect("github row debug bounds");
    visual_cx.simulate_click(row_bounds.center(), Modifiers::none());
    draw_frames(visual_cx, 1);
    assert_eq!(
        *emitted.borrow(),
        vec![ProjectDetailEvent::Navigate(AppRoute::GitHubItem {
            id: "gh-1".to_string(),
        })]
    );
}
