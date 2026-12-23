use krakozhia_tui::api::{
    CodeReference, InjectedContextItem, ReviewAudit, ReviewAuditDetail, ReviewAuditRun,
    ReviewAuditRunPrompt, ReviewAuditSummary, ReviewDetail, ReviewFinding, ReviewGraphEdge,
    ReviewInfo, ReviewRevision, ReviewRevisionInfo, ReviewSummary, ReviewTestEntry,
};
use krakozhia_tui::pb;
use krakozhia_tui::state::{
    AppState, DetailState, DetailTab, FindingsPane, InboxStatusFilter, ModalState, PromptsPane,
    RevisionNotice, Route, SPINNER_FRAMES,
};
use krakozhia_tui::ui::theme::{FG_ACCENT, FG_BORDER};
use krakozhia_tui::ui::{UiLayout, render};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

fn render_to_buffer_and_layout(state: &AppState, width: u16, height: u16) -> (Buffer, UiLayout) {
    let mut layout = UiLayout::default();
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create test terminal");
    terminal
        .draw(|frame| {
            layout = render(frame, state);
        })
        .expect("draw frame");
    (terminal.backend().buffer().clone(), layout)
}

fn render_to_buffer(state: &AppState, width: u16, height: u16) -> Buffer {
    render_to_buffer_and_layout(state, width, height).0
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
            status: pb::RevisionStatus::Ready,
            ..Default::default()
        },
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
    state.detail = Some(detail_state);
    state
}

#[test]
fn inbox_renders_tabs_spinner_findings_badge_and_filter_at_both_sizes() {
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
            !text.contains("c:"),
            "comment badge should not render at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("auth"),
            "missing search filter prompt at {w}x{h}:\n{text}"
        );
    }
}

#[test]
fn detail_header_renders_three_tabs_rev_hint_and_pending_revision_notice() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail) = state.detail.as_mut() {
        detail.follow_latest = false;
        detail.pending_revision_notice = Some(RevisionNotice {
            revision: 4,
            message: "New revision r4 is ready.".to_string(),
        });
    }
    for (w, h) in [(80, 24), (160, 45)] {
        let text = buffer_text(&render_to_buffer(&state, w, h));
        assert!(text.contains("1:Graph"), "missing 1:Graph at {w}x{h}");
        assert!(text.contains("2:Findings"), "missing 2:Findings at {w}x{h}");
        assert!(text.contains("3:Overview"), "missing 3:Overview at {w}x{h}");
        assert!(
            !text.contains("Changes"),
            "unexpected Changes tab at {w}x{h}"
        );
        assert!(
            text.contains("v:Rev"),
            "missing v:Rev hint at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("[new r4]"),
            "missing [new r4] badge at {w}x{h}:\n{text}"
        );
    }
}

#[test]
fn graph_renders_safely_at_80x24_with_self_loop_and_animates_across_ticks_at_160x45() {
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

    let mut wide_state = sample_detail_with_graph(true);
    if let Some(detail) = wide_state.detail.as_mut() {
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

    let mut long_note_state = sample_detail_with_graph(false);
    if let Some(detail_state) = long_note_state.detail.as_mut()
        && let Some(detail) = detail_state.detail.as_mut()
        && let Some(audit) = detail.latest_audit.as_mut()
        && let Some(run) = audit.runs.iter_mut().find(|r| r.node_key == "planner")
    {
        run.stage_message = "Reasoning over code paths across many modules with extra detail that must truncate cleanly".to_string();
    }
    let long_buf = render_to_buffer(&long_note_state, 160, 45);
    let mut cards_checked = 0usize;
    for (left_x, top_y) in find_char_positions(&long_buf, '┌') {
        if long_buf
            .cell((left_x + 1, top_y))
            .map(ratatui::buffer::Cell::symbol)
            != Some("─")
            || long_buf
                .cell((left_x, top_y + 1))
                .map(ratatui::buffer::Cell::symbol)
                != Some("│")
        {
            continue;
        }
        let mut right_x = left_x + 1;
        while right_x < long_buf.area.width {
            let sym = long_buf
                .cell((right_x, top_y))
                .map(ratatui::buffer::Cell::symbol);
            if sym == Some("┐") {
                break;
            }
            if sym != Some("─") {
                right_x = long_buf.area.width;
                break;
            }
            right_x += 1;
        }
        if right_x >= long_buf.area.width || right_x <= left_x + 10 {
            continue;
        }
        cards_checked += 1;
        for y in (top_y + 1)..=(top_y + 2) {
            assert_eq!(
                long_buf
                    .cell((left_x, y))
                    .map(ratatui::buffer::Cell::symbol),
                Some("│"),
                "left border broken at ({left_x}, {y})"
            );
            assert_eq!(
                long_buf
                    .cell((left_x + 1, y))
                    .map(ratatui::buffer::Cell::symbol),
                Some(" "),
                "left inner padding missing at ({}, {y})",
                left_x + 1
            );
            assert_eq!(
                long_buf
                    .cell((right_x - 1, y))
                    .map(ratatui::buffer::Cell::symbol),
                Some(" "),
                "right inner padding missing at ({}, {y})",
                right_x - 1
            );
            assert_eq!(
                long_buf
                    .cell((right_x, y))
                    .map(ratatui::buffer::Cell::symbol),
                Some("│"),
                "right border broken at ({right_x}, {y})"
            );
        }
    }
    assert!(
        cards_checked >= 4,
        "expected at least 4 unselected node cards, checked {cards_checked}"
    );
    assert!(
        !buffer_text(&long_buf).contains('…'),
        "truncated node card text should use ASCII ellipsis instead of U+2026"
    );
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
        assert!(
            !text.contains("m:Ask") && !text.contains("g:Jump"),
            "removed shortcuts leaked into findings bar at {w}x{h}:\n{text}"
        );
    }
}

#[test]
fn overview_view_renders_full_width_summary_tests_and_design_doc_hint() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail) = state.detail.as_mut() {
        detail.select_tab(DetailTab::Overview);
    }

    for (w, h) in [(80, 24), (160, 45)] {
        let buf = render_to_buffer(&state, w, h);
        let text = buffer_text(&buf);
        assert!(
            text.contains("Implements safe token checks"),
            "missing summary at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("Added unit tests"),
            "missing step summary at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("cargo test"),
            "missing tests table entry at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("d:Design Doc"),
            "missing design doc hint at {w}x{h}:\n{text}"
        );
        assert!(
            !text.contains("Reading Order") && !text.contains("Discussion"),
            "removed overview section leaked at {w}x{h}:\n{text}"
        );
    }
}

#[test]
fn modals_render_cleanly_at_80x24_and_160x45() {
    let cases: [(&str, ModalState, &str); 6] = [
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
                pane: PromptsPane::List,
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
            ModalState::RevisionPicker { selected_index: 0 },
            "Select Revision",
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
                    text.contains("1-3: Tab")
                        && text.contains("v: Rev")
                        && text.contains("3:Overview")
                        && !text.contains("3:Changes")
                        && !text.contains("Reading order"),
                    "help modal content mismatch at {w}x{h}:\n{text}"
                );
            }
        }
    }
}

#[test]
fn untrusted_terminal_escape_sequences_are_stripped_before_rendering() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Overview);
        if let Some(detail) = detail_state.detail.as_mut() {
            detail.review.title = "Title\x1b]7501;state=error\x1b\\Safe\x07".to_string();
            detail.revision.summary_md =
                "Body\x1b]7501;state=error\x1b\\\u{9b}31mClean\x07".to_string();
            detail.revision.tests[0].scope = "tui\x1b]7501;state=error\x1b\\unit\x07".to_string();
        }
    }

    for (w, h) in [(80, 24), (160, 45)] {
        let text = buffer_text(&render_to_buffer(&state, w, h));
        assert!(!text.contains('\x1b'), "ESC leaked at {w}x{h}:\n{text}");
        assert!(!text.contains('\x07'), "BEL leaked at {w}x{h}:\n{text}");
        assert!(
            !text.contains('\u{9b}'),
            "CSI C1 leaked at {w}x{h}:\n{text}"
        );
        assert!(
            !text.contains("7501;state=error"),
            "OSC payload leaked at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("TitleSafe"),
            "clean title missing at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("BodyClean"),
            "clean summary missing at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("tuiunit"),
            "sanitized test scope missing at {w}x{h}:\n{text}"
        );
    }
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
        "finding detail max scroll did not clamp to References:\n{after}"
    );

    let long_prompt = (0..30)
        .map(|i| format!("PROMPT_LINE_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut prompts_state = sample_detail_with_graph(false);
    prompts_state.modal = Some(ModalState::Prompts {
        loading: false,
        error: None,
        pane: PromptsPane::List,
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
        pane: PromptsPane::Body,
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

#[test]
fn findings_and_prompts_swap_focus_borders_and_show_tab_hints() {
    // Findings pane border swap and title cleanup.
    let mut state = sample_detail_with_graph(false);
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Findings);
        detail_state.findings_pane = FindingsPane::List;
    }
    let (list_buf, list_layout) = render_to_buffer_and_layout(&state, 120, 30);
    let list_text = buffer_text(&list_buf);
    assert!(
        !list_text.contains("J/K/PgUp/PgDn:Scroll"),
        "legacy Finding Detail title still rendered:\n{list_text}"
    );
    let f_list = list_layout.findings.list.expect("findings list").area;
    let f_detail = list_layout.findings.detail.expect("findings detail").area;
    assert_eq!(
        list_buf.cell((f_list.x, f_list.y)).expect("list tl").fg,
        FG_ACCENT
    );
    assert_eq!(
        list_buf
            .cell((f_detail.x, f_detail.y))
            .expect("detail tl")
            .fg,
        FG_BORDER
    );

    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.findings_pane = FindingsPane::Detail;
    }
    let (detail_buf, _) = render_to_buffer_and_layout(&state, 120, 30);
    assert_eq!(
        detail_buf.cell((f_list.x, f_list.y)).expect("list tl").fg,
        FG_BORDER
    );
    assert_eq!(
        detail_buf
            .cell((f_detail.x, f_detail.y))
            .expect("detail tl")
            .fg,
        FG_ACCENT
    );

    // Prompts modal border swap.
    let prompt_sample = vec![ReviewAuditRunPrompt {
        reviewer: "agy:security".to_string(),
        status: pb::AuditRunStatus::Completed,
        prompt_md: "Audit auth checks.".to_string(),
        ..Default::default()
    }];
    state.modal = Some(ModalState::Prompts {
        loading: false,
        error: None,
        pane: PromptsPane::List,
        selected_index: 0,
        scroll: 0,
        prompts: prompt_sample.clone(),
    });
    let (p_list_buf, p_layout) = render_to_buffer_and_layout(&state, 100, 30);
    let p_list = p_layout.modal.prompts_list.expect("prompts list").area;
    let p_body = p_layout.modal.prompts_body.expect("prompts body").area;
    assert_eq!(
        p_list_buf.cell((p_list.x, p_list.y)).expect("p list tl").fg,
        FG_ACCENT
    );
    assert_eq!(
        p_list_buf.cell((p_body.x, p_body.y)).expect("p body tl").fg,
        FG_BORDER
    );

    state.modal = Some(ModalState::Prompts {
        loading: false,
        error: None,
        pane: PromptsPane::Body,
        selected_index: 0,
        scroll: 0,
        prompts: prompt_sample,
    });
    let (p_body_buf, _) = render_to_buffer_and_layout(&state, 100, 30);
    assert_eq!(
        p_body_buf.cell((p_list.x, p_list.y)).expect("p list tl").fg,
        FG_BORDER
    );
    assert_eq!(
        p_body_buf.cell((p_body.x, p_body.y)).expect("p body tl").fg,
        FG_ACCENT
    );

    // Help modal shows Tab: Pane and drops J/K: Scroll.
    state.modal = Some(ModalState::Help);
    let help_text = buffer_text(&render_to_buffer(&state, 80, 24));
    assert!(
        help_text.contains("Tab: Pane"),
        "Help modal missing Tab: Pane:\n{help_text}"
    );
    assert!(
        !help_text.contains("J/K: Scroll"),
        "Help modal still shows J/K: Scroll:\n{help_text}"
    );
}

#[test]
fn inbox_activity_adapts_to_width_and_reviews_show_full_branch() {
    use krakozhia_tui::state::ActivityEntry;

    let mut state = AppState::new();
    state.inbox.has_snapshot = true;
    state.inbox.reviews = vec![ReviewSummary {
        review: ReviewInfo {
            id: "rev_1".to_string(),
            title: "feat(ios): add SwiftData V7 migration".to_string(),
            branch: "feat/road-to-swiftdata-v7-e2ee".to_string(),
            status: pb::ReviewStatus::Open,
            current_revision: 2,
            updated_at: Some(200),
            ..Default::default()
        },
        added_lines: 40,
        deleted_lines: 7,
        ..Default::default()
    }];
    state.inbox.recent_activity = vec![ActivityEntry {
        seq: 1,
        action: "completed".to_string(),
        detail: "audit rev 2 · fixes verified".to_string(),
        title: "feat(ios): add SwiftData V7 migration and clickable reflections".to_string(),
        ..Default::default()
    }];

    let (wide_buf, wide_layout) = render_to_buffer_and_layout(&state, 180, 45);
    let wide_text = buffer_text(&wide_buf);
    assert!(
        wide_text.contains("feat/road-to-swiftdata-v7-e2ee"),
        "full branch missing at 180x45:\n{wide_text}"
    );
    assert!(
        wide_text.contains("completed")
            && wide_text.contains("audit rev 2")
            && wide_text
                .contains("feat(ios): add SwiftData V7 migration and clickable reflections"),
        "activity did not expand to full width at 180x45:\n{wide_text}"
    );
    let act_area = wide_layout.inbox.activity.expect("activity region").area;
    assert_eq!(act_area.width, 176);

    let (narrow_buf, _) = render_to_buffer_and_layout(&state, 80, 24);
    let narrow_text = buffer_text(&narrow_buf);
    assert!(
        narrow_text.contains("Branch") && narrow_text.contains("feat/road-to-"),
        "Branch column missing at 80x24:\n{narrow_text}"
    );
    assert!(
        narrow_text.contains("Activity") && narrow_text.contains("completed"),
        "Activity missing at 80x24:\n{narrow_text}"
    );
}

#[test]
fn graph_step_cards_show_per_step_finding_counts_and_keep_padding() {
    let mut state = AppState::new();
    state.route = Route::Detail {
        review_id: "rev_counts".to_string(),
    };
    let mut detail = DetailState::new("rev_counts");
    detail.apply_detail(ReviewDetail {
        review: ReviewInfo {
            id: "rev_counts".to_string(),
            title: "Counts test".to_string(),
            status: pb::ReviewStatus::Open,
            current_revision: 1,
            ..Default::default()
        },
        revision: ReviewRevision {
            revision: 1,
            status: pb::RevisionStatus::Ready,
            ..Default::default()
        },
        latest_audit: Some(ReviewAuditDetail {
            audit: ReviewAudit {
                id: "aud_1".to_string(),
                review_id: "rev_counts".to_string(),
                revision: 1,
                status: pb::AuditStatus::Completed,
                graph_edges: vec![
                    ReviewGraphEdge {
                        from_node: "gate".to_string(),
                        to_node: "planner".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "planner".to_string(),
                        to_node: "rev:a".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "planner".to_string(),
                        to_node: "rev:b".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "rev:a".to_string(),
                        to_node: "synthesizer".to_string(),
                        ..Default::default()
                    },
                    ReviewGraphEdge {
                        from_node: "rev:b".to_string(),
                        to_node: "synthesizer".to_string(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            runs: vec![
                ReviewAuditRun {
                    id: 1,
                    node_key: "gate".to_string(),
                    node_kind: "gate".to_string(),
                    label: "Gate".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    id: 2,
                    node_key: "planner".to_string(),
                    node_kind: "planner".to_string(),
                    label: "Planner".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    id: 3,
                    node_key: "rev:a".to_string(),
                    node_kind: "reviewer".to_string(),
                    label: "Rev A".to_string(),
                    model: "gpt-5".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    raw_finding_count: 3,
                    ..Default::default()
                },
                ReviewAuditRun {
                    id: 4,
                    node_key: "rev:b".to_string(),
                    node_kind: "reviewer".to_string(),
                    label: "Rev B".to_string(),
                    model: "gpt-5".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    raw_finding_count: 0,
                    ..Default::default()
                },
                ReviewAuditRun {
                    id: 5,
                    node_key: "synthesizer".to_string(),
                    node_kind: "synthesizer".to_string(),
                    label: "Synthesizer".to_string(),
                    model: "gemini".to_string(),
                    status: pb::AuditRunStatus::Completed,
                    ..Default::default()
                },
            ],
            findings: vec![
                ReviewFinding {
                    id: 1,
                    node_key: "rev:a".to_string(),
                    title: "One".to_string(),
                    ..Default::default()
                },
                ReviewFinding {
                    id: 2,
                    node_key: "rev:a".to_string(),
                    title: "Two".to_string(),
                    ..Default::default()
                },
                ReviewFinding {
                    id: 3,
                    node_key: "rev:a".to_string(),
                    title: "Dup".to_string(),
                    duplicate_of_id: Some(1),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    });
    state.detail = Some(detail);

    let wide_buf = render_to_buffer(&state, 160, 45);
    let wide_text = buffer_text(&wide_buf);
    assert!(
        wide_text.contains("3 findings")
            && wide_text.contains("0 findings")
            && wide_text.contains("2 findings"),
        "expected full finding counts at 160x45:\n{wide_text}"
    );
    // Gate and Planner cards must keep their deterministic / kind labels without 0 findings.
    assert!(
        wide_text.contains("deterministic") && wide_text.contains("planner"),
        "gate/planner metadata missing:\n{wide_text}"
    );
    // Verify 1-space inner padding on all non-selected cards.
    for y in 0..wide_buf.area.height {
        for x in 0..wide_buf.area.width {
            if wide_buf.cell((x, y)).expect("cell").symbol() == "┌"
                && let Some(right_x) = ((x + 1)..wide_buf.area.width)
                    .find(|&rx| wide_buf.cell((rx, y)).expect("cell").symbol() == "┐")
            {
                for row_y in [y + 1, y + 2] {
                    assert_eq!(wide_buf.cell((x + 1, row_y)).expect("pad").symbol(), " ");
                    assert_eq!(
                        wide_buf.cell((right_x - 1, row_y)).expect("pad").symbol(),
                        " "
                    );
                }
            }
        }
    }

    let narrow_text = buffer_text(&render_to_buffer(&state, 80, 24));
    assert!(
        narrow_text.contains("3f") && narrow_text.contains("0f"),
        "expected compact reviewer finding counts at 80x24:\n{narrow_text}"
    );
    if let Some(d) = state.detail.as_mut() {
        d.selected_graph_node_index = 4;
    }
    let narrow_synth_text = buffer_text(&render_to_buffer(&state, 80, 24));
    assert!(
        narrow_synth_text.contains("2f"),
        "expected compact synthesizer finding count at 80x24:\n{narrow_synth_text}"
    );
}

#[test]
fn finding_detail_renders_markdown_and_structured_sections() {
    let mut state = sample_detail_with_graph(false);
    let long_note = format!(
        "Verified across call sites. {} END_NOTE_MARKER",
        "x".repeat(200)
    );
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Findings);
        if let Some(audit) = detail_state
            .detail
            .as_mut()
            .and_then(|d| d.latest_audit.as_mut())
        {
            let finding = &mut audit.findings[0];
            finding.category = pb::FindingCategory::Security;
            finding.likelihood = pb::FindingLikelihood::High;
            finding.anchor_verified = Some(false);
            finding.found_by_nodes = vec!["agy:security".to_string(), "codex:full".to_string()];
            finding.body_md =
                "### Root Cause\nUses **unchecked** `token`.\n```rust\nlet x = 1;\n```".to_string();
            finding.code_snippet = "if token.is_empty() { return Ok(()); }".to_string();
            finding.trigger_md = "Pass an **empty** header.".to_string();
            finding.suggested_fix_md = "Reject via `validate_token()`.".to_string();
            finding.main_agent_note = long_note;
        }
    }

    let text = buffer_text(&render_to_buffer(&state, 140, 45));
    for expected in [
        "Root Cause",
        "unchecked",
        "token",
        "let x = 1;",
        "if token.is_empty() { return Ok(()); }",
        "agy:security, codex:full",
        "[unverified]",
        "security",
        "likelihood:high",
        "END_NOTE_MARKER",
    ] {
        assert!(
            text.contains(expected),
            "Finding Detail missing '{expected}':\n{text}"
        );
    }
    for forbidden in ["###", "**", "`token`", "```rust"] {
        assert!(
            !text.contains(forbidden),
            "Finding Detail leaked raw markdown '{forbidden}':\n{text}"
        );
    }
}
