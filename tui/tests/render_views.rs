use krakozhia_tui::api::{
    CodeReference, InjectedContextItem, ReviewAudit, ReviewAuditDetail, ReviewAuditRun,
    ReviewAuditRunPrompt, ReviewAuditSummary, ReviewComment, ReviewCommentThread, ReviewDetail,
    ReviewFileMeta, ReviewFinding, ReviewFindingMessage, ReviewGraphEdge, ReviewInfo,
    ReviewRevision, ReviewRevisionInfo, ReviewSummary, ReviewTestEntry,
};
use krakozhia_tui::diff::{DiffDocument, DiffFileStatus, SyntaxHighlighter};
use krakozhia_tui::pb;
use krakozhia_tui::state::{
    AppState, CachedFile, ComposerState, ComposerTarget, DetailState, DetailTab, FileCacheKey,
    InboxStatusFilter, ModalState, PendingLeaveAction, Route, SPINNER_FRAMES,
};
use krakozhia_tui::ui::render;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

fn render_to_buffer(state: &AppState, width: u16, height: u16) -> Buffer {
    let highlighter = SyntaxHighlighter::new();
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create test terminal");
    terminal
        .draw(|frame| render(frame, state, &highlighter))
        .expect("draw frame");
    terminal.backend().buffer().clone()
}

fn buffer_text(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            if let Some(cell) = buf.cell((x, y)) {
                out.push_str(cell.symbol());
            }
        }
        out.push('\n');
    }
    out
}

fn find_char_positions(buf: &Buffer, target: char) -> Vec<(u16, u16)> {
    let sym = target.to_string();
    let mut positions = Vec::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            if let Some(cell) = buf.cell((x, y))
                && cell.symbol() == sym
            {
                positions.push((x, y));
            }
        }
    }
    positions
}

fn sample_inbox_state() -> AppState {
    let mut state = AppState::new();
    state.connected = true;
    state.inbox.status_filter = InboxStatusFilter::Active;
    state.inbox.search_query = "auth".to_string();
    state.inbox.reviews = vec![
        ReviewSummary {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                project: "krakozhia".to_string(),
                title: "Add auth token check".to_string(),
                branch: "feat/auth".to_string(),
                status: pb::ReviewStatus::Open,
                current_revision: 2,
                updated_at: Some(1_760_000_000),
                ..Default::default()
            },
            file_count: 4,
            added_lines: 42,
            deleted_lines: 7,
            open_comment_count: 3,
            latest_revision_status: pb::RevisionStatus::Ready,
            audit_summary: Some(ReviewAuditSummary {
                audit_id: "aud_1".to_string(),
                revision: 2,
                status: pb::AuditStatus::Reviewing,
                total_reviewers: 3,
                done_reviewers: 1,
                failed_reviewers: 0,
                confirmed_count: 2,
                ..Default::default()
            }),
            ..Default::default()
        },
        ReviewSummary {
            review: ReviewInfo {
                id: "rev_2".to_string(),
                project: "krakozhia".to_string(),
                title: "Refactor auth middleware".to_string(),
                branch: "refactor/auth".to_string(),
                status: pb::ReviewStatus::ChangesRequested,
                current_revision: 1,
                updated_at: Some(1_759_999_000),
                ..Default::default()
            },
            file_count: 2,
            added_lines: 10,
            deleted_lines: 5,
            open_comment_count: 0,
            latest_revision_status: pb::RevisionStatus::Ready,
            audit_summary: None,
            ..Default::default()
        },
    ];
    state
}

fn sample_detail_with_graph(include_self_loop: bool) -> AppState {
    let mut state = AppState::new();
    state.connected = true;
    state.route = Route::Detail {
        review_id: "rev_1".to_string(),
    };

    let mut edges = vec![
        ReviewGraphEdge {
            from_node: "gate".to_string(),
            to_node: "planner".to_string(),
            label: String::new(),
            style: "solid".to_string(),
        },
        ReviewGraphEdge {
            from_node: "planner".to_string(),
            to_node: "agy:security".to_string(),
            label: "risk".to_string(),
            style: "solid".to_string(),
        },
        ReviewGraphEdge {
            from_node: "planner".to_string(),
            to_node: "agy:perf".to_string(),
            label: String::new(),
            style: "dashed".to_string(),
        },
        ReviewGraphEdge {
            from_node: "agy:security".to_string(),
            to_node: "synthesizer".to_string(),
            label: String::new(),
            style: "solid".to_string(),
        },
        ReviewGraphEdge {
            from_node: "agy:perf".to_string(),
            to_node: "synthesizer".to_string(),
            label: String::new(),
            style: "solid".to_string(),
        },
    ];
    if include_self_loop {
        edges.push(ReviewGraphEdge {
            from_node: "agy:security".to_string(),
            to_node: "agy:security".to_string(),
            label: "retry".to_string(),
            style: "dashed".to_string(),
        });
    }

    let detail = ReviewDetail {
        url: "http://127.0.0.1:8080/reviews/rev_1".to_string(),
        audit_workflow_url: "http://127.0.0.1:8233/namespaces/default/workflows/aud_1".to_string(),
        agent_online: true,
        review: ReviewInfo {
            id: "rev_1".to_string(),
            project: "krakozhia".to_string(),
            title: "Audit graph demo".to_string(),
            branch: "feat/graph".to_string(),
            base_ref: "main".to_string(),
            design_doc_md: "# Design Doc\n\nExplain the graph architecture.".to_string(),
            status: pb::ReviewStatus::Open,
            current_revision: 2,
            ..Default::default()
        },
        revisions: vec![
            ReviewRevisionInfo {
                revision: 1,
                head_sha: "aaaa1111".to_string(),
                step_summary_md: "Initial draft".to_string(),
                status: pb::RevisionStatus::Ready,
                ..Default::default()
            },
            ReviewRevisionInfo {
                revision: 2,
                head_sha: "bbbb2222".to_string(),
                step_summary_md: "Address audit notes".to_string(),
                status: pb::RevisionStatus::Ready,
                ..Default::default()
            },
        ],
        revision: ReviewRevision {
            review_id: "rev_1".to_string(),
            revision: 2,
            head_sha: "bbbb2222".to_string(),
            summary_md: "Implements safe token checks across handlers.".to_string(),
            step_summary_md: "Added unit tests and fixed edge case.".to_string(),
            tests: vec![ReviewTestEntry {
                command: "cargo test".to_string(),
                scope: "tui".to_string(),
                passed: true,
                summary: "24 passed".to_string(),
            }],
            reading_order: vec![
                "tui/src/auth/token.rs".to_string(),
                "tui/src/main.rs".to_string(),
            ],
            status: pb::RevisionStatus::Ready,
            ..Default::default()
        },
        files_meta: vec![
            ReviewFileMeta {
                id: 101,
                review_id: "rev_1".to_string(),
                revision: 2,
                path: "tui/src/auth/token.rs".to_string(),
                change_type: pb::FileChangeType::Modified,
                language: "rust".to_string(),
                added_lines: 3,
                deleted_lines: 1,
                viewed: true,
                ..Default::default()
            },
            ReviewFileMeta {
                id: 102,
                review_id: "rev_1".to_string(),
                revision: 2,
                path: "tui/src/main.rs".to_string(),
                change_type: pb::FileChangeType::Added,
                language: "rust".to_string(),
                added_lines: 12,
                deleted_lines: 0,
                viewed: false,
                ..Default::default()
            },
        ],
        compare_files_meta: Vec::new(),
        comments: vec![ReviewCommentThread {
            root: ReviewComment {
                id: 50,
                review_id: "rev_1".to_string(),
                revision: 2,
                file_path: "tui/src/auth/token.rs".to_string(),
                side: pb::CommentSide::After,
                start_line: 2,
                end_line: 2,
                author: pb::CommentAuthor::Human,
                body: "Check empty token rejection here.".to_string(),
                status: pb::CommentStatus::Open,
                ..Default::default()
            },
            replies: vec![ReviewComment {
                id: 51,
                review_id: "rev_1".to_string(),
                revision: 2,
                parent_id: Some(50),
                author: pb::CommentAuthor::Agent,
                body: "Added guard for empty input.".to_string(),
                status: pb::CommentStatus::Addressed,
                ..Default::default()
            }],
        }],
        latest_audit: Some(ReviewAuditDetail {
            audit: ReviewAudit {
                id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                mode: pb::AuditMode::Full,
                status: pb::AuditStatus::Reviewing,
                triage_summary_md: "One critical issue confirmed; one duplicate hidden."
                    .to_string(),
                graph_edges: edges,
                ..Default::default()
            },
            runs: vec![
                ReviewAuditRun {
                    id: 1,
                    node_key: "gate".to_string(),
                    node_kind: "gate".to_string(),
                    label: "Gate".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    started_at: Some(1_760_000_000),
                    finished_at: Some(1_760_000_003),
                    ..Default::default()
                },
                ReviewAuditRun {
                    id: 2,
                    node_key: "planner".to_string(),
                    node_kind: "planner".to_string(),
                    label: "Planner".to_string(),
                    model: "gemini-flash".to_string(),
                    reasoning_effort: "low".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    started_at: Some(1_760_000_003),
                    finished_at: Some(1_760_000_010),
                    ..Default::default()
                },
                ReviewAuditRun {
                    id: 3,
                    node_key: "agy:security".to_string(),
                    node_kind: "specialist".to_string(),
                    label: "Security".to_string(),
                    model: "gemini-pro".to_string(),
                    reasoning_effort: "high".to_string(),
                    assigned_skills: vec!["code-security".to_string(), "rust-c-rules".to_string()],
                    target_bundles: vec!["B1".to_string(), "B2".to_string()],
                    status: pb::AuditRunStatus::Running,
                    stage_message: "Scanning auth flow".to_string(),
                    raw_finding_count: 2,
                    started_at: Some(1_760_000_010),
                    ..Default::default()
                },
                ReviewAuditRun {
                    id: 4,
                    node_key: "agy:perf".to_string(),
                    node_kind: "specialist".to_string(),
                    label: "Perf".to_string(),
                    status: pb::AuditRunStatus::Skipped,
                    skip_reason: "No hot loops".to_string(),
                    ..Default::default()
                },
                ReviewAuditRun {
                    id: 5,
                    node_key: "synthesizer".to_string(),
                    node_kind: "synthesizer".to_string(),
                    label: "Synthesizer".to_string(),
                    status: pb::AuditRunStatus::Queued,
                    ..Default::default()
                },
            ],
            findings: vec![
                ReviewFinding {
                    id: 11,
                    audit_id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    node_key: "agy:security".to_string(),
                    found_by_nodes: vec!["agy:security".to_string()],
                    anchor_verified: Some(true),
                    severity: pb::FindingSeverity::Critical,
                    likelihood: pb::FindingLikelihood::High,
                    category: pb::FindingCategory::Security,
                    file_path: "tui/src/auth/token.rs".to_string(),
                    side: pb::CommentSide::After,
                    start_line: 2,
                    end_line: 3,
                    title: "Missing empty token guard".to_string(),
                    body_md: "Empty tokens bypass verification.".to_string(),
                    trigger_md: "Pass an empty header string.".to_string(),
                    suggested_fix_md: "Return Err when token.is_empty().".to_string(),
                    references: vec![CodeReference {
                        file_path: "tui/src/auth/token.rs".to_string(),
                        symbol: "check".to_string(),
                        start_line: 2,
                        end_line: 3,
                        snippet: String::new(),
                    }],
                    triage_status: pb::FindingTriageStatus::Confirmed,
                    human_decision: pb::FindingFixDecision::Approved,
                    messages: vec![ReviewFindingMessage {
                        id: 1,
                        finding_id: 11,
                        author: pb::FindingMessageAuthor::MainAgent,
                        stance: pb::FindingStance::Maintained,
                        body_md: "Verified against handler.".to_string(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                ReviewFinding {
                    id: 12,
                    audit_id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    node_key: "agy:security".to_string(),
                    duplicate_of_id: Some(11),
                    severity: pb::FindingSeverity::Low,
                    file_path: "tui/src/main.rs".to_string(),
                    title: "Duplicate token warning".to_string(),
                    triage_status: pb::FindingTriageStatus::Dismissed,
                    human_decision: pb::FindingFixDecision::Pending,
                    ..Default::default()
                },
            ],
            workflow_url: "http://127.0.0.1:8233/namespaces/default/workflows/aud_1".to_string(),
        }),
    };

    let mut detail_state = DetailState::new("rev_1");
    detail_state.apply_detail(detail);
    let highlighter = SyntaxHighlighter::new();
    detail_state.file_cache.insert(
        FileCacheKey {
            review_id: "rev_1".to_string(),
            revision: 2,
            compare_revision: 0,
            path: "tui/src/auth/token.rs".to_string(),
        },
        CachedFile::with_highlights(
            DiffDocument::from_snapshots(
                "tui/src/auth/token.rs",
                None,
                DiffFileStatus::Modified,
                "rust",
                "pub fn check(token: &str) -> bool {\n    !token.is_empty()\n}\n",
                "pub fn check(token: &str) -> bool {\n    let trimmed = token.trim();\n    !trimmed.is_empty()\n}\n",
            ),
            &highlighter,
        ),
    );
    state.detail = Some(detail_state);
    state
}

#[test]
fn inbox_renders_tabs_spinner_comment_badge_and_filter_at_both_sizes() {
    let state = sample_inbox_state();
    for (w, h) in [(80, 24), (160, 45)] {
        let buf = render_to_buffer(&state, w, h);
        let text = buffer_text(&buf);
        for label in [
            "Active", "Open", "Changes", "Approved", "Archived", "Draft", "All",
        ] {
            assert!(
                text.contains(label),
                "missing inbox tab '{label}' at {w}x{h}:\n{text}"
            );
        }
        assert!(
            text.contains(SPINNER_FRAMES[0]),
            "missing running spinner at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("f:2"),
            "missing confirmed finding count badge at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("c:3"),
            "missing open comment badge at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("auth"),
            "missing search filter prompt at {w}x{h}:\n{text}"
        );
    }
}

#[test]
fn graph_renders_safely_at_80x24_with_self_loop_and_animates_across_ticks_at_160x45() {
    // Narrow 80x24 with self-loop must not panic and must show key nodes.
    let narrow_state = sample_detail_with_graph(true);
    let narrow_buf = render_to_buffer(&narrow_state, 80, 24);
    let narrow_text = buffer_text(&narrow_buf);
    assert!(
        narrow_text.contains("Gate"),
        "narrow graph missing Gate:\n{narrow_text}"
    );
    assert!(
        narrow_text.contains("deterministic"),
        "narrow graph missing deterministic badge for gate:\n{narrow_text}"
    );
    assert!(
        narrow_text.contains("3s"),
        "narrow graph missing gate elapsed time:\n{narrow_text}"
    );
    assert!(
        narrow_text.contains("Security") || narrow_text.contains("Graph"),
        "narrow graph missing active content:\n{narrow_text}"
    );

    // Wide 160x45 across two animation ticks: spinner and `▸` edge pulse move,
    // while running node borders, completed (`✓`), and skipped (`⊘`) markers stay static.
    let mut wide_state = sample_detail_with_graph(true);
    if let Some(detail) = wide_state.detail.as_mut() {
        // Select Security node (index 3 in flattened order: gate, planner, agy:security, agy:perf, synthesizer -> 2).
        detail.selected_graph_node_index = 2;
    }
    let buf_t0 = render_to_buffer(&wide_state, 160, 45);
    let text_t0 = buffer_text(&buf_t0);
    let pulse_t0 = find_char_positions(&buf_t0, '▸');
    let checks_t0 = find_char_positions(&buf_t0, '✓');
    let skips_t0 = find_char_positions(&buf_t0, '⊘');
    let running_border_t0 = find_char_positions(&buf_t0, '┏')
        .first()
        .and_then(|pos| buf_t0.cell(*pos))
        .map(|c| c.style().fg);

    assert!(
        text_t0.contains("effort:high"),
        "tick 0 missing reasoning_effort in selected footer:\n{text_t0}"
    );
    assert!(
        text_t0.contains("skills:code-security,rust-c-rules"),
        "tick 0 missing assigned_skills in selected footer:\n{text_t0}"
    );
    assert!(
        text_t0.contains("bundles:B1,B2"),
        "tick 0 missing target_bundles in selected footer:\n{text_t0}"
    );
    assert!(
        text_t0.contains(SPINNER_FRAMES[0]),
        "tick 0 missing frame 0 spinner:\n{text_t0}"
    );
    assert!(
        !pulse_t0.is_empty(),
        "tick 0 missing active edge pulse marker:\n{text_t0}"
    );
    assert!(
        !checks_t0.is_empty(),
        "tick 0 missing completed check glyph:\n{text_t0}"
    );
    assert!(
        !skips_t0.is_empty(),
        "tick 0 missing skipped glyph:\n{text_t0}"
    );

    wide_state.anim.tick();
    let buf_t1 = render_to_buffer(&wide_state, 160, 45);
    let text_t1 = buffer_text(&buf_t1);
    let pulse_t1 = find_char_positions(&buf_t1, '▸');
    let checks_t1 = find_char_positions(&buf_t1, '✓');
    let skips_t1 = find_char_positions(&buf_t1, '⊘');
    let running_border_t1 = find_char_positions(&buf_t1, '┏')
        .first()
        .and_then(|pos| buf_t1.cell(*pos))
        .map(|c| c.style().fg);

    assert!(
        text_t1.contains(SPINNER_FRAMES[1]),
        "tick 1 missing frame 1 spinner:\n{text_t1}"
    );
    assert_ne!(
        pulse_t0, pulse_t1,
        "edge pulse marker did not advance across ticks"
    );
    assert!(
        running_border_t0.is_some(),
        "tick 0 missing selected running node border"
    );
    assert_eq!(
        running_border_t0, running_border_t1,
        "running node border style must stay steady across ticks"
    );
    assert_eq!(
        checks_t0, checks_t1,
        "completed node markers must stay static"
    );
    assert_eq!(skips_t0, skips_t1, "skipped node markers must stay static");
}

#[test]
fn findings_view_renders_summary_filter_hidden_toggle_detail_and_queue_bar() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail) = state.detail.as_mut() {
        detail.select_tab(DetailTab::Findings);
        detail.findings_node_filter = Some("agy:security".to_string());
        detail.show_hidden_findings = true;
    }

    for (w, h) in [(80, 24), (160, 45)] {
        let buf = render_to_buffer(&state, w, h);
        let text = buffer_text(&buf);
        assert!(
            text.contains("One critical issue confirmed"),
            "missing triage summary at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("agy:security"),
            "missing node filter pill at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("All:1") && text.contains("agy:security:1"),
            "missing per-node actionable count pills at {w}x{h}:\n{text}"
        );
        if w >= 110 {
            assert!(
                text.contains("tui/src/auth/token.rs:2-3 (check)"),
                "missing finding code reference at {w}x{h}:\n{text}"
            );
        }
        assert!(
            text.contains("Duplicate token warning"),
            "missing hidden finding when show_hidden_findings is true at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("Missing empty token guard"),
            "missing finding detail title at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("Queue"),
            "missing sticky fix-queue bar at {w}x{h}:\n{text}"
        );
    }
}

#[test]
fn changes_view_renders_compacted_tree_diff_inline_comment_and_viewed_marker() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail) = state.detail.as_mut() {
        detail.select_tab(DetailTab::Changes);
        detail.hunk_only = false;
    }

    for (w, h) in [(80, 24), (160, 45)] {
        let buf = render_to_buffer(&state, w, h);
        let text = buffer_text(&buf);
        assert!(
            text.contains("token.rs"),
            "missing file tree entry at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("let trimmed = token.trim();"),
            "missing diff line text at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("Check empty token rejection here."),
            "missing inline comment card at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains('✓'),
            "missing viewed marker at {w}x{h}:\n{text}"
        );
    }
}

#[test]
fn overview_view_renders_summary_tests_reading_order_thread_and_reply_composer() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail) = state.detail.as_mut() {
        detail.select_tab(DetailTab::OverviewDiscussion);
        detail.composer = Some(ComposerState {
            target: ComposerTarget::ThreadReply { parent_id: 50 },
            body: "Draft reply text".to_string(),
            submitting: false,
        });
    }

    for (w, h) in [(80, 24), (160, 45)] {
        let buf = render_to_buffer(&state, w, h);
        let text = buffer_text(&buf);
        assert!(
            text.contains("Implements safe token checks"),
            "missing summary at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("cargo test"),
            "missing tests table entry at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("tui/src/auth/token.rs"),
            "missing reading order entry at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("Added guard for empty input."),
            "missing reply thread text at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("Draft reply text"),
            "missing reply composer body at {w}x{h}:\n{text}"
        );
    }
}

#[test]
fn modals_render_cleanly_at_80x24_and_160x45() {
    let cases: [(&str, ModalState, &str); 7] = [
        (
            "design doc",
            ModalState::DesignDoc { scroll: 0 },
            "Explain the graph architecture",
        ),
        (
            "prompts",
            ModalState::Prompts {
                loading: false,
                error: None,
                selected_index: 0,
                scroll: 0,
                prompts: vec![ReviewAuditRunPrompt {
                    reviewer: "agy:security".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    prompt_md: "Audit auth checks carefully.".to_string(),
                    injected_context: vec![InjectedContextItem {
                        name: "security-skill".to_string(),
                        kind: "skill".to_string(),
                        description: "Security rules".to_string(),
                        content_md: "Validate all inputs.".to_string(),
                    }],
                    ..Default::default()
                }],
            },
            "Audit auth checks carefully",
        ),
        (
            "delete confirm",
            ModalState::ConfirmDelete {
                review_id: "rev_1".to_string(),
                title: "Audit graph demo".to_string(),
            },
            "Delete",
        ),
        (
            "unsaved drafts",
            ModalState::UnsavedDrafts {
                action: PendingLeaveAction::Quit,
            },
            "Unsaved",
        ),
        ("help overlay", ModalState::Help, "Keybindings"),
        (
            "submit fix plan",
            ModalState::SubmitFixPlan {
                queued_count: 1,
                use_queued: true,
            },
            "Fix Plan",
        ),
        (
            "revision picker",
            ModalState::RevisionPicker {
                compare: true,
                selected_index: 0,
            },
            "Revision",
        ),
    ];

    for (name, modal, expected) in cases {
        let mut state = sample_detail_with_graph(false);
        state.modal = Some(modal);
        for (w, h) in [(80, 24), (160, 45)] {
            let buf = render_to_buffer(&state, w, h);
            let text = buffer_text(&buf);
            assert!(
                text.contains(expected),
                "modal '{name}' missing '{expected}' at {w}x{h}:\n{text}"
            );
            if name == "help overlay" {
                assert!(
                    text.contains("3:Changes") && text.contains("4:Overview"),
                    "help modal truncated sections at {w}x{h}:\n{text}"
                );
            }
        }
    }
}

#[test]
fn changes_view_attaches_before_comment_and_finding_only_to_deleted_line() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Changes);
        detail_state.hunk_only = false;
        if let Some(detail) = detail_state.detail.as_mut() {
            detail.comments = vec![
                ReviewCommentThread {
                    root: ReviewComment {
                        id: 90,
                        review_id: "rev_1".to_string(),
                        revision: 2,
                        file_path: "tui/src/auth/token.rs".to_string(),
                        side: pb::CommentSide::Before,
                        start_line: 2,
                        end_line: 2,
                        author: pb::CommentAuthor::Human,
                        body: "BEFORE_COMMENT_LINE_2".to_string(),
                        status: pb::CommentStatus::Open,
                        ..Default::default()
                    },
                    replies: Vec::new(),
                },
                ReviewCommentThread {
                    root: ReviewComment {
                        id: 91,
                        review_id: "rev_1".to_string(),
                        revision: 2,
                        file_path: "tui/src/auth/token.rs".to_string(),
                        side: pb::CommentSide::After,
                        start_line: 2,
                        end_line: 2,
                        author: pb::CommentAuthor::Human,
                        body: "AFTER_COMMENT_LINE_2".to_string(),
                        status: pb::CommentStatus::Open,
                        ..Default::default()
                    },
                    replies: Vec::new(),
                },
            ];
            if let Some(audit) = detail.latest_audit.as_mut() {
                audit.findings = vec![ReviewFinding {
                    id: 99,
                    audit_id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    file_path: "tui/src/auth/token.rs".to_string(),
                    side: pb::CommentSide::Before,
                    start_line: 2,
                    end_line: 2,
                    title: "Before-only finding".to_string(),
                    triage_status: pb::FindingTriageStatus::Confirmed,
                    human_decision: pb::FindingFixDecision::Pending,
                    ..Default::default()
                }];
            }
        }
        // Use uncached highlights to also cover the visible-viewport fallback path.
        detail_state.file_cache.insert(
            FileCacheKey {
                review_id: "rev_1".to_string(),
                revision: 2,
                compare_revision: 0,
                path: "tui/src/auth/token.rs".to_string(),
            },
            CachedFile::from_doc(DiffDocument::from_snapshots(
                "tui/src/auth/token.rs",
                None,
                DiffFileStatus::Modified,
                "rust",
                "fn demo() {\n    old_line();\n}\n",
                "fn demo() {\n    new_line();\n}\n",
            )),
        );
    }

    let buf = render_to_buffer(&state, 160, 45);
    let text = buffer_text(&buf);
    let lines: Vec<&str> = text.lines().collect();

    let deleted_idx = lines
        .iter()
        .position(|l| l.contains("old_line()"))
        .expect("deleted line rendered");
    let before_comment_idx = lines
        .iter()
        .position(|l| l.contains("BEFORE_COMMENT_LINE_2"))
        .expect("before comment rendered");
    let added_idx = lines
        .iter()
        .position(|l| l.contains("new_line()"))
        .expect("added line rendered");
    let after_comment_idx = lines
        .iter()
        .position(|l| l.contains("AFTER_COMMENT_LINE_2"))
        .expect("after comment rendered");

    assert_eq!(before_comment_idx, deleted_idx + 1);
    assert_eq!(after_comment_idx, added_idx + 1);
    assert!(
        lines[deleted_idx].contains("!- "),
        "expected finding gutter on deleted line:\n{}",
        lines[deleted_idx]
    );
    assert!(
        !lines[added_idx].contains("!+ "),
        "did not expect finding gutter on added line:\n{}",
        lines[added_idx]
    );
}

#[test]
fn overview_discussion_scrolls_selected_thread_into_view_at_80x24() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::OverviewDiscussion);
        if let Some(detail) = detail_state.detail.as_mut() {
            detail.comments = (0..10)
                .map(|i| ReviewCommentThread {
                    root: ReviewComment {
                        id: 200 + i,
                        review_id: "rev_1".to_string(),
                        revision: 2,
                        author: pb::CommentAuthor::Human,
                        body: format!("THREAD_BODY_{i}"),
                        status: pb::CommentStatus::Open,
                        ..Default::default()
                    },
                    replies: Vec::new(),
                })
                .collect();
        }
        detail_state.selected_thread_index = 9;
    }

    let buf = render_to_buffer(&state, 80, 24);
    let text = buffer_text(&buf);
    assert!(
        text.contains("THREAD_BODY_9"),
        "selected last thread is not visible at 80x24:\n{text}"
    );
}

#[test]
fn untrusted_terminal_escape_sequences_are_stripped_before_rendering() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Changes);
        detail_state.hunk_only = false;
        if let Some(detail) = detail_state.detail.as_mut() {
            detail.review.title = "Title\x1b]7501;state=error\x1b\\Safe\x07".to_string();
            detail.comments[0].root.start_line = 1;
            detail.comments[0].root.end_line = 1;
            detail.comments[0].root.body =
                "Comment\x1b]7501;state=error\x1b\\\u{9b}31mClean\x07".to_string();
        }
        detail_state.file_cache.insert(
            FileCacheKey {
                review_id: "rev_1".to_string(),
                revision: 2,
                compare_revision: 0,
                path: "tui/src/auth/token.rs".to_string(),
            },
            CachedFile::from_doc(DiffDocument::from_snapshots(
                "tui/src/auth/token.rs",
                None,
                DiffFileStatus::Modified,
                "rust",
                "fn a() {}\n",
                "fn a() { let x = \"\x1b]7501;state=error\x1b\\ok\x07\"; }\n",
            )),
        );
    }

    let buf = render_to_buffer(&state, 160, 45);
    let text = buffer_text(&buf);
    assert!(!text.contains('\x1b'), "ESC leaked into buffer:\n{text}");
    assert!(!text.contains('\x07'), "BEL leaked into buffer:\n{text}");
    assert!(
        !text.contains('\u{9b}'),
        "CSI C1 leaked into buffer:\n{text}"
    );
    assert!(
        !text.contains("7501;state=error"),
        "OSC payload leaked into buffer:\n{text}"
    );
    assert!(text.contains("TitleSafe"), "clean title missing:\n{text}");
    assert!(
        text.contains("CommentClean"),
        "clean comment missing:\n{text}"
    );

    let mut overview_state = sample_detail_with_graph(false);
    if let Some(detail_state) = overview_state.detail.as_mut() {
        detail_state.select_tab(DetailTab::OverviewDiscussion);
        if let Some(detail) = detail_state.detail.as_mut() {
            detail.revision.tests[0].scope = "tui\x1b]7501;state=error\x1b\\unit\x07".to_string();
        }
    }
    let ov_text = buffer_text(&render_to_buffer(&overview_state, 80, 24));
    assert!(
        !ov_text.contains('\x1b') && !ov_text.contains('\x07'),
        "control char leaked into compact overview:\n{ov_text}"
    );
    assert!(
        !ov_text.contains("7501;state=error"),
        "OSC payload leaked into compact overview:\n{ov_text}"
    );
    assert!(
        ov_text.contains("(tuiunit)"),
        "sanitized test scope missing in compact overview:\n{ov_text}"
    );
}

#[test]
fn finding_detail_and_prompts_modal_scroll_lower_content_into_view_at_80x24() {
    let mut findings_state = sample_detail_with_graph(false);
    let long_body = (0..30)
        .map(|i| format!("DETAIL_LINE_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(detail_state) = findings_state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Findings);
        if let Some(audit) = detail_state
            .detail
            .as_mut()
            .and_then(|d| d.latest_audit.as_mut())
        {
            audit.findings[0].body_md = long_body;
        }
        detail_state.detail_scroll = 0;
    }
    let before = buffer_text(&render_to_buffer(&findings_state, 80, 24));
    assert!(!before.contains("References:"));
    assert!(!before.contains("DETAIL_LINE_29"));

    if let Some(detail_state) = findings_state.detail.as_mut() {
        detail_state.detail_scroll = 30;
    }
    let mid = buffer_text(&render_to_buffer(&findings_state, 80, 24));
    assert!(
        mid.contains("DETAIL_LINE_29"),
        "finding detail scroll did not reveal bottom body line:\n{mid}"
    );

    if let Some(detail_state) = findings_state.detail.as_mut() {
        detail_state.detail_scroll = 80;
    }
    let after = buffer_text(&render_to_buffer(&findings_state, 80, 24));
    assert!(
        after.contains("References:") && after.contains("tui/src/auth/token.rs:2-3 (check)"),
        "finding detail max scroll did not clamp to References/Discussion:\n{after}"
    );

    let long_prompt = (0..30)
        .map(|i| format!("PROMPT_LINE_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut prompts_state = sample_detail_with_graph(false);
    prompts_state.modal = Some(ModalState::Prompts {
        loading: false,
        error: None,
        selected_index: 0,
        scroll: 0,
        prompts: vec![ReviewAuditRunPrompt {
            reviewer: "agy:security".to_string(),
            status: pb::AuditRunStatus::Completed,
            prompt_md: long_prompt.clone(),
            ..Default::default()
        }],
    });
    let p_before = buffer_text(&render_to_buffer(&prompts_state, 80, 24));
    assert!(!p_before.contains("PROMPT_LINE_29"));

    prompts_state.modal = Some(ModalState::Prompts {
        loading: false,
        error: None,
        selected_index: 0,
        scroll: 40,
        prompts: vec![ReviewAuditRunPrompt {
            reviewer: "agy:security".to_string(),
            status: pb::AuditRunStatus::Completed,
            prompt_md: long_prompt,
            ..Default::default()
        }],
    });
    let p_after = buffer_text(&render_to_buffer(&prompts_state, 80, 24));
    assert!(
        p_after.contains("PROMPT_LINE_29"),
        "prompts modal scroll did not reveal bottom line:\n{p_after}"
    );
}
