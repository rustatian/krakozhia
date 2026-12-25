use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditDetailResponse, ReviewAuditGraphEdge, ReviewAuditMode,
    ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus,
    ReviewAuditSummary,
};
use krakozhia_protocol::events::{WorkspaceActivityItem, WorkspaceActivityKind};
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision, ReviewFindingLikelihood,
    ReviewFindingReference, ReviewFindingSeverity, ReviewFindingSide, ReviewFindingTriageStatus,
};
use krakozhia_protocol::review::{
    Review, ReviewDetail, ReviewRevision, ReviewRevisionInfo, ReviewStatus, ReviewSummary,
    ReviewTestEntry, RevisionStatus, SnapshotOrigin,
};
use ktui::state::{
    AppState, ConfirmSendConfirmedModal, DetailState, DetailTab, FindingsPane, InboxStatusFilter,
    ModalState, Route, SPINNER_FRAMES,
};
use ktui::ui::theme::{FG_ACCENT, FG_BORDER};
use ktui::ui::{UiLayout, render};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

fn ts(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(secs, 0).expect("valid timestamp")
}

fn make_review(id: &str, title: &str, branch: &str, status: ReviewStatus, rev: i32) -> Review {
    Review {
        id: id.to_string(),
        project: "krakozhia".to_string(),
        repo_full_name: String::new(),
        title: title.to_string(),
        branch: branch.to_string(),
        base_ref: "main".to_string(),
        base_sha: String::new(),
        design_doc_md: String::new(),
        status,
        current_revision: rev,
        created_at: ts(1_759_999_000),
        updated_at: ts(1_760_000_000),
    }
}

fn make_revision(review_id: &str, revision: i32, status: RevisionStatus) -> ReviewRevision {
    ReviewRevision {
        review_id: review_id.to_string(),
        revision,
        base_sha: String::new(),
        head_sha: "bbbb2222".to_string(),
        summary_md: String::new(),
        step_summary_md: String::new(),
        impact_md: String::new(),
        tests: Vec::new(),
        diagram: None,
        diagram_mermaid: String::new(),
        guidance_from_revision: 0,
        snapshot_origin: SnapshotOrigin::Commit,
        status,
        source_agent: String::new(),
        created_at: ts(1_760_000_000),
    }
}

fn make_audit(
    id: &str,
    review_id: &str,
    revision: i32,
    status: ReviewAuditStatus,
    edges: Vec<ReviewAuditGraphEdge>,
) -> ReviewAudit {
    ReviewAudit {
        id: id.to_string(),
        review_id: review_id.to_string(),
        revision,
        mode: ReviewAuditMode::Full,
        base_revision: 0,
        reviewer_scope: krakozhia_protocol::audit::ReviewerScope::Both,
        workflow_id: String::new(),
        workflow_run_id: String::new(),
        status,
        triage_summary_md: String::new(),
        error_message: String::new(),
        graph_edges: edges,
        created_at: ts(1_760_000_000),
        updated_at: ts(1_760_000_000),
    }
}

fn make_run(
    id: i64,
    node_key: &str,
    node_kind: ReviewAuditNodeKind,
    label: &str,
    status: ReviewAuditRunStatus,
) -> ReviewAuditRun {
    ReviewAuditRun {
        id,
        audit_id: "aud_1".to_string(),
        reviewer: node_key.to_string(),
        node_key: node_key.to_string(),
        node_kind,
        label: label.to_string(),
        model: String::new(),
        reasoning_effort: String::new(),
        focus_md: String::new(),
        target_bundles: Vec::new(),
        assigned_skills: Vec::new(),
        raw_finding_count: 0,
        skip_reason: String::new(),
        status,
        stage_message: String::new(),
        session_id: String::new(),
        summary_md: String::new(),
        error_message: String::new(),
        has_prompt: false,
        started_at: None,
        finished_at: None,
        updated_at: ts(1_760_000_000),
    }
}

fn make_finding(id: i64, node_key: &str, title: &str) -> ReviewFinding {
    ReviewFinding {
        id,
        audit_id: "aud_1".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        reviewer: node_key.to_string(),
        node_key: node_key.to_string(),
        found_by_nodes: Vec::new(),
        anchor_verified: None,
        duplicate_of_id: None,
        severity: ReviewFindingSeverity::Low,
        likelihood: ReviewFindingLikelihood::Medium,
        category: ReviewFindingCategory::Other,
        file_path: String::new(),
        side: ReviewFindingSide::After,
        start_line: 0,
        end_line: 0,
        code_snippet: String::new(),
        title: title.to_string(),
        body_md: String::new(),
        trigger_md: String::new(),
        suggested_fix_md: String::new(),
        references: Vec::new(),
        triage_status: ReviewFindingTriageStatus::Confirmed,
        main_agent_note: String::new(),
        human_decision: ReviewFindingHumanDecision::Pending,
        fixed_in_revision: 0,
        created_at: ts(1_760_000_000),
        updated_at: ts(1_760_000_000),
    }
}

fn make_edge(from_node: &str, to_node: &str, label: &str, style: &str) -> ReviewAuditGraphEdge {
    ReviewAuditGraphEdge {
        from_node: from_node.to_string(),
        to_node: to_node.to_string(),
        label: label.to_string(),
        style: style.to_string(),
    }
}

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
            url: String::new(),
            review: make_review(
                "rev_1",
                "Add auth token check",
                "feat/auth",
                ReviewStatus::Open,
                2,
            ),
            file_count: 4,
            added_lines: 42,
            deleted_lines: 7,
            latest_revision_status: RevisionStatus::Ready,
            audit_summary: Some(ReviewAuditSummary {
                audit_id: "aud_1".to_string(),
                revision: 2,
                status: ReviewAuditStatus::Reviewing,
                total_reviewers: 3,
                done_reviewers: 1,
                failed_reviewers: 0,
                confirmed_count: 2,
                ..Default::default()
            }),
        },
        ReviewSummary {
            url: String::new(),
            review: {
                let mut rev = make_review(
                    "rev_2",
                    "Refactor auth middleware",
                    "refactor/auth",
                    ReviewStatus::ChangesRequested,
                    1,
                );
                rev.updated_at = ts(1_759_999_000);
                rev
            },
            file_count: 2,
            added_lines: 10,
            deleted_lines: 5,
            latest_revision_status: RevisionStatus::Ready,
            audit_summary: None,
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
        make_edge("gate", "planner", "", "solid"),
        make_edge("planner", "agy:security", "risk", "solid"),
        make_edge("planner", "agy:perf", "", "dashed"),
        make_edge("agy:security", "synthesizer", "", "solid"),
        make_edge("agy:perf", "synthesizer", "", "solid"),
    ];
    if include_self_loop {
        edges.push(make_edge("agy:security", "agy:security", "retry", "dashed"));
    }

    let mut review = make_review(
        "rev_1",
        "Audit graph demo",
        "feat/graph",
        ReviewStatus::Open,
        2,
    );
    review.design_doc_md = "# Design Doc\n\nExplain the graph architecture.".to_string();

    let mut revision = make_revision("rev_1", 2, RevisionStatus::Ready);
    revision.summary_md = "Implements safe token checks across handlers.".to_string();
    revision.step_summary_md = "Added unit tests and fixed edge case.".to_string();
    revision.tests = vec![ReviewTestEntry {
        command: "cargo test".to_string(),
        scope: "ktui".to_string(),
        passed: true,
        summary: "24 passed".to_string(),
    }];

    let mut audit = make_audit("aud_1", "rev_1", 2, ReviewAuditStatus::Reviewing, edges);
    audit.triage_summary_md = "One critical issue confirmed; one duplicate hidden.".to_string();

    let mut gate = make_run(
        1,
        "gate",
        ReviewAuditNodeKind::Gate,
        "Gate",
        ReviewAuditRunStatus::Completed,
    );
    gate.started_at = Some(ts(1_760_000_000));
    gate.finished_at = Some(ts(1_760_000_003));

    let mut planner = make_run(
        2,
        "planner",
        ReviewAuditNodeKind::Planner,
        "Planner",
        ReviewAuditRunStatus::Completed,
    );
    planner.model = "gemini-flash".to_string();
    planner.reasoning_effort = "low".to_string();
    planner.started_at = Some(ts(1_760_000_003));
    planner.finished_at = Some(ts(1_760_000_010));

    let mut security = make_run(
        3,
        "agy:security",
        ReviewAuditNodeKind::Specialist,
        "Security",
        ReviewAuditRunStatus::Running,
    );
    security.model = "gemini-pro".to_string();
    security.reasoning_effort = "high".to_string();
    security.assigned_skills = vec!["code-security".to_string(), "rust-c-rules".to_string()];
    security.target_bundles = vec!["B1".to_string(), "B2".to_string()];
    security.stage_message = "Scanning auth flow".to_string();
    security.raw_finding_count = 2;
    security.started_at = Some(ts(1_760_000_010));

    let mut perf = make_run(
        4,
        "agy:perf",
        ReviewAuditNodeKind::Specialist,
        "Perf",
        ReviewAuditRunStatus::Skipped,
    );
    perf.skip_reason = "No hot loops".to_string();

    let synth = make_run(
        5,
        "synthesizer",
        ReviewAuditNodeKind::Synthesizer,
        "Synthesizer",
        ReviewAuditRunStatus::Queued,
    );

    let mut f1 = make_finding(11, "agy:security", "Missing empty token guard");
    f1.found_by_nodes = vec!["agy:security".to_string()];
    f1.anchor_verified = Some(true);
    f1.severity = ReviewFindingSeverity::Critical;
    f1.likelihood = ReviewFindingLikelihood::High;
    f1.category = ReviewFindingCategory::Security;
    f1.file_path = "crates/ktui/src/auth/token.rs".to_string();
    f1.start_line = 2;
    f1.end_line = 3;
    f1.body_md = "Empty tokens bypass verification.".to_string();
    f1.trigger_md = "Pass an empty header string.".to_string();
    f1.suggested_fix_md = "Return Err when token.is_empty().".to_string();
    f1.references = vec![ReviewFindingReference {
        file_path: "crates/ktui/src/auth/token.rs".to_string(),
        symbol: "check".to_string(),
        start_line: 2,
        end_line: 3,
        snippet: String::new(),
    }];
    f1.human_decision = ReviewFindingHumanDecision::Approved;

    let mut f2 = make_finding(12, "agy:security", "Duplicate token warning");
    f2.duplicate_of_id = Some(11);
    f2.file_path = "crates/ktui/src/main.rs".to_string();
    f2.triage_status = ReviewFindingTriageStatus::Dismissed;

    let detail = ReviewDetail {
        url: "http://127.0.0.1:8080/reviews/rev_1".to_string(),
        audit_workflow_url: "http://127.0.0.1:8233/namespaces/default/workflows/aud_1".to_string(),
        temporal_ui_url: String::new(),
        agent_online: true,
        review,
        revisions: vec![
            ReviewRevisionInfo {
                revision: 1,
                head_sha: "aaaa1111".to_string(),
                step_summary_md: "Initial draft".to_string(),
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(1_759_999_000),
            },
            ReviewRevisionInfo {
                revision: 2,
                head_sha: "bbbb2222".to_string(),
                step_summary_md: "Address audit notes".to_string(),
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(1_760_000_000),
            },
        ],
        revision,
        files: Vec::new(),
        files_meta: Vec::new(),
        latest_audit: Some(ReviewAuditDetailResponse {
            audit,
            runs: vec![gate, planner, security, perf, synth],
            findings: vec![f1, f2],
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
fn detail_header_renders_only_three_tabs_without_action_hints() {
    let state = sample_detail_with_graph(false);
    for (w, h) in [(80, 24), (160, 45)] {
        let text = buffer_text(&render_to_buffer(&state, w, h));
        assert!(text.contains("1:Graph"), "missing 1:Graph at {w}x{h}");
        assert!(text.contains("2:Findings"), "missing 2:Findings at {w}x{h}");
        assert!(text.contains("3:Overview"), "missing 3:Overview at {w}x{h}");
        for forbidden in [
            "Changes",
            "a:Approve",
            "v:Rev",
            "R:Reopen",
            "A:Archive",
            "D:Del",
            "u:Audit",
            "x:Cancel",
            "o:Temporal",
            "p:Prompts",
            "[new r",
        ] {
            assert!(
                !text.contains(forbidden),
                "unexpected '{forbidden}' at {w}x{h}:\n{text}"
            );
        }
    }
}

#[test]
fn graph_renders_cards_without_edges_or_arrows_and_keeps_spinners() {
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
    for forbidden in ['▸', '▶', '→', '↻', '↩', '╌'] {
        assert!(
            find_char_positions(&narrow_buf, forbidden).is_empty(),
            "narrow graph must not render edge glyph '{forbidden}':\n{narrow_text}"
        );
    }

    let gap_state = sample_detail_with_graph(false);
    for (w, h, expected_gap) in [(160, 45, 3), (120, 30, 3), (96, 30, 3), (80, 24, 2)] {
        let (_, gap_layout) = render_to_buffer_and_layout(&gap_state, w, h);
        let col0 = gap_layout.graph.nodes[0].area;
        let col1 = gap_layout.graph.nodes[1].area;
        assert!(
            col1.x >= col0.x + col0.width,
            "columns overlap at {w}x{h}: col0={col0:?} col1={col1:?}"
        );
        assert_eq!(
            col1.x - (col0.x + col0.width),
            expected_gap,
            "unexpected column gap at {w}x{h}: col0={col0:?} col1={col1:?}"
        );
    }

    let mut wide_state = sample_detail_with_graph(true);
    if let Some(detail) = wide_state.detail.as_mut() {
        detail.selected_graph_node_index = 2;
    }
    let buf_t0 = render_to_buffer(&wide_state, 160, 45);
    let text_t0 = buffer_text(&buf_t0);
    let checks_t0 = find_char_positions(&buf_t0, '✓');
    let skips_t0 = find_char_positions(&buf_t0, '⊘');
    let arrows_t0 = find_char_positions(&buf_t0, '→');
    let self_loops_t0 = find_char_positions(&buf_t0, '↻');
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
        find_char_positions(&buf_t0, '▸').is_empty()
            && find_char_positions(&buf_t0, '▶').is_empty(),
        "tick 0 must not render pulse arrow glyphs on running edges:\n{text_t0}"
    );
    assert!(
        arrows_t0.is_empty(),
        "tick 0 must not render arrow '→':\n{text_t0}"
    );
    assert!(
        self_loops_t0.is_empty(),
        "tick 0 must not render self-loop glyph '↻':\n{text_t0}"
    );
    assert!(
        find_char_positions(&buf_t0, '↩').is_empty(),
        "tick 0 must not render back-edge glyph '↩':\n{text_t0}"
    );
    assert!(
        find_char_positions(&buf_t0, '╌').is_empty(),
        "tick 0 must not render dashed connector '╌':\n{text_t0}"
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
    let checks_t1 = find_char_positions(&buf_t1, '✓');
    let skips_t1 = find_char_positions(&buf_t1, '⊘');
    let arrows_t1 = find_char_positions(&buf_t1, '→');
    let self_loops_t1 = find_char_positions(&buf_t1, '↻');
    let running_border_t1 = find_char_positions(&buf_t1, '┏')
        .first()
        .and_then(|pos| buf_t1.cell(*pos))
        .map(|c| c.style().fg);

    assert!(
        text_t1.contains(SPINNER_FRAMES[1]),
        "tick 1 missing frame 1 spinner:\n{text_t1}"
    );
    assert!(
        find_char_positions(&buf_t1, '▸').is_empty()
            && find_char_positions(&buf_t1, '▶').is_empty(),
        "tick 1 must not render pulse arrow glyphs on running edges:\n{text_t1}"
    );
    assert!(arrows_t1.is_empty(), "tick 1 must not render arrows");
    assert!(
        self_loops_t1.is_empty(),
        "tick 1 must not render self-loop glyphs"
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
        detail.show_hidden_findings = false;
    }
    let default_text = buffer_text(&render_to_buffer(&state, 80, 24));
    assert!(
        default_text.contains("All:1") && default_text.contains("agy:security:1"),
        "missing default actionable pill counts at 80x24:\n{default_text}"
    );
    if let Some(detail) = state.detail.as_mut() {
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
            text.contains("All:2") && text.contains("agy:security:2"),
            "missing per-node revealed count pills at {w}x{h}:\n{text}"
        );
        if w >= 110 {
            assert!(
                text.contains("crates/ktui/src/auth/token.rs:2-3 (check)"),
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
            text.contains("Confirmed:"),
            "missing sticky confirmed bar at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("S:Send Confirmed"),
            "missing S:Send Confirmed hint at {w}x{h}:\n{text}"
        );
        assert!(
            !text.contains("f:Queue") && !text.contains("s:Skip") && !text.contains("F:Submit"),
            "removed fix-queue shortcuts leaked into findings bar at {w}x{h}:\n{text}"
        );
        assert!(
            !text.contains("m:Ask") && !text.contains("g:Jump"),
            "removed shortcuts leaked into findings bar at {w}x{h}:\n{text}"
        );
    }
}

#[test]
fn findings_clear_on_send_and_reveal_with_matching_pills_on_hidden_toggle() {
    for (audit_status, expected_msg) in [
        (
            ReviewAuditStatus::FixesApproved,
            "Fix plan sent to agent. Press h to view sent findings.",
        ),
        (
            ReviewAuditStatus::Completed,
            "Audit complete. Press h to view findings.",
        ),
    ] {
        let mut state = sample_detail_with_graph(false);
        if let Some(detail) = state.detail.as_mut() {
            detail.select_tab(DetailTab::Findings);
            detail.show_hidden_findings = false;
            detail.findings_node_filter = None;
            detail.selected_finding_index = 1;
            detail.detail_scroll = 9;
            if let Some(audit) = detail.detail.as_mut().and_then(|d| d.latest_audit.as_mut()) {
                audit.audit.status = audit_status;
                audit.findings[0].human_decision = ReviewFindingHumanDecision::Approved;
            }
        }
        let (hidden_buf, hidden_layout) = render_to_buffer_and_layout(&state, 120, 30);
        let hidden_text = buffer_text(&hidden_buf);
        let list_area = hidden_layout.findings.list.expect("list area").area;
        let list_text: String = (list_area.y + 1..list_area.y + list_area.height - 1)
            .map(|y| {
                (list_area.x + 1..list_area.x + list_area.width - 1)
                    .map(|x| hidden_buf.cell((x, y)).expect("cell").symbol())
                    .collect::<String>()
            })
            .map(|row| row.trim().to_string())
            .filter(|row| !row.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            hidden_text.contains("Findings (0)") && hidden_text.contains("All:0"),
            "expected cleared counts for {audit_status:?}:\n{hidden_text}"
        );
        assert!(
            list_text.contains(expected_msg),
            "missing empty message for {audit_status:?}: got '{list_text}'"
        );
        assert!(
            hidden_text.contains("(sent)"),
            "missing sent indicator for {audit_status:?}:\n{hidden_text}"
        );
        let expected_pill = match audit_status {
            ReviewAuditStatus::FixesApproved => "[h: show sent]",
            ReviewAuditStatus::Completed => "[h: show hidden]",
            _ => "[h: show dismissed/dup]",
        };
        assert!(
            hidden_text.contains(expected_pill),
            "missing hidden toggle pill '{expected_pill}' for {audit_status:?}:\n{hidden_text}"
        );

        if let Some(detail) = state.detail.as_mut() {
            detail.show_hidden_findings = true;
        }
        let shown_text = buffer_text(&render_to_buffer(&state, 120, 30));
        assert!(
            shown_text.contains("Findings (2)") && shown_text.contains("All:2"),
            "expected revealed counts and pills for {audit_status:?}:\n{shown_text}"
        );
        assert!(
            shown_text.contains("[FIX]"),
            "expected [FIX] badge for approved finding:\n{shown_text}"
        );
        assert!(
            !shown_text.contains("[PEND]"),
            "unexpected [PEND] badge in list:\n{shown_text}"
        );
    }
}

#[test]
fn overview_view_renders_full_width_summary_and_design_doc_hint() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail) = state.detail.as_mut() {
        detail.select_tab(DetailTab::Overview);
    }

    for (w, h) in [(80, 12), (80, 24), (160, 45)] {
        let buf = render_to_buffer(&state, w, h);
        let text = buffer_text(&buf);
        if h >= 24 {
            assert!(
                text.contains("Implements safe token checks"),
                "missing summary at {w}x{h}:\n{text}"
            );
        }
        assert!(
            text.contains("Added unit tests"),
            "missing step summary at {w}x{h}:\n{text}"
        );
        assert!(
            !text.contains("Overview / Tests") && !text.contains("Tests"),
            "Tests pane should be removed at {w}x{h}:\n{text}"
        );
        assert!(
            !text.contains("cargo test"),
            "test entries should not appear in overview at {w}x{h}:\n{text}"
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

    let with_doc_text = buffer_text(&render_to_buffer(&state, 160, 45));
    assert!(
        with_doc_text.contains("Design Doc: available (press d to open)"),
        "missing available design doc body hint:\n{with_doc_text}"
    );
    if let Some(detail) = state.detail.as_mut().and_then(|d| d.detail.as_mut()) {
        detail.review.design_doc_md.clear();
    }
    let no_doc_text = buffer_text(&render_to_buffer(&state, 160, 45));
    assert!(
        no_doc_text.contains("Design Doc: none (press d to view)"),
        "missing empty design doc body hint:\n{no_doc_text}"
    );
}

#[test]
fn overview_scrolls_and_renders_percent_and_scrollbar_at_narrow_and_standard_heights() {
    let mut state = sample_detail_with_graph(false);
    let long_summary = (0..35)
        .map(|i| format!("OVERVIEW_ROW_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Overview);
        if let Some(detail) = detail_state.detail.as_mut() {
            detail.revision.summary_md = long_summary;
        }
    }

    for (w, h) in [(80, 12), (100, 24)] {
        if let Some(d) = state.detail.as_mut() {
            d.overview_scroll = 0;
        }
        let (top_buf, top_layout) = render_to_buffer_and_layout(&state, w, h);
        let top_text = buffer_text(&top_buf);
        let region = top_layout.overview.expect("overview scroll region");
        assert!(region.max_scroll > 0, "expected overflow at {w}x{h}");
        assert!(
            top_text.contains("[0%]"),
            "missing [0%] title indicator at {w}x{h}:\n{top_text}"
        );
        assert!(
            top_text.contains("j/k/Wheel:Scroll"),
            "missing scroll hint at {w}x{h}:\n{top_text}"
        );
        let right_x = region.area.x + region.area.width - 1;
        let has_thumb = (region.area.y + 1..region.area.y + region.area.height - 1).any(|y| {
            let sym = top_buf.cell((right_x, y)).expect("border cell").symbol();
            sym != "│"
        });
        assert!(
            has_thumb,
            "missing scrollbar glyph on right border at {w}x{h}"
        );

        if let Some(d) = state.detail.as_mut() {
            d.overview_scroll = usize::MAX;
        }
        let bottom_text = buffer_text(&render_to_buffer(&state, w, h));
        assert!(
            bottom_text.contains("[100%]"),
            "missing [100%] indicator at {w}x{h}:\n{bottom_text}"
        );
        assert!(
            bottom_text.contains("OVERVIEW_ROW_34"),
            "scroll did not reveal last overview line at {w}x{h}:\n{bottom_text}"
        );
    }
}

#[test]
fn modals_render_cleanly_at_80x24_and_160x45() {
    let cases: [(&str, ModalState, &str); 5] = [
        (
            "design doc",
            ModalState::DesignDoc { scroll: 0 },
            "Explain the graph architecture",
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
            "confirm send confirmed without pending",
            ModalState::ConfirmSendConfirmed(Box::new(ConfirmSendConfirmedModal {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![1, 2],
                pending_count: 0,
            })),
            "Send 2 confirmed finding(s) to the agent?",
        ),
        (
            "confirm send confirmed with pending warning",
            ModalState::ConfirmSendConfirmed(Box::new(ConfirmSendConfirmedModal {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![1],
                pending_count: 3,
            })),
            "Note: 3 untriaged finding(s) will be skipped.",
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
            if name == "confirm send confirmed without pending" {
                assert!(
                    !text.contains("untriaged finding(s) will be skipped"),
                    "unexpected pending warning at {w}x{h}:\n{text}"
                );
            }
            if name == "help overlay" {
                assert!(
                    text.contains("1-3: Tab")
                        && text.contains("a: Approve")
                        && text.contains("x: Cancel")
                        && text.contains("D: Del")
                        && text.contains("3:Overview")
                        && !text.contains("v: Rev")
                        && !text.contains("R: Reopen")
                        && !text.contains("u: Audit")
                        && !text.contains("o: Temporal")
                        && !text.contains("p: Prompts")
                        && !text.contains("r: Retry")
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
    }
}

#[test]
fn finding_detail_scrolls_lower_content_into_view_at_80x24() {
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
        after.contains("References")
            && !after.contains("References:")
            && after.contains("crates/ktui/src/auth/token.rs:2-3 (check)"),
        "finding detail max scroll did not clamp to References:\n{after}"
    );
    assert!(
        after.contains("[100%]"),
        "finding detail missing [100%] indicator:\n{after}"
    );
}

#[test]
fn findings_swap_focus_borders_on_pane_toggle() {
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
    let mut state = AppState::new();
    state.inbox.has_snapshot = true;
    state.inbox.reviews = vec![ReviewSummary {
        url: String::new(),
        review: {
            let mut r = make_review(
                "rev_1",
                "feat(ios): add SwiftData V7 migration",
                "feat/road-to-swiftdata-v7-e2ee",
                ReviewStatus::Open,
                2,
            );
            r.updated_at = ts(200);
            r
        },
        file_count: 0,
        added_lines: 40,
        deleted_lines: 7,
        latest_revision_status: RevisionStatus::Ready,
        audit_summary: None,
    }];
    state.inbox.recent_activity = vec![WorkspaceActivityItem {
        seq: 1,
        kind: WorkspaceActivityKind::Audit,
        action: "completed".to_string(),
        project: "krakozhia".to_string(),
        target_id: "rev_1".to_string(),
        title: "feat(ios): add SwiftData V7 migration and clickable reflections".to_string(),
        detail: "audit rev 2 - fixes verified".to_string(),
        occurred_at: Some(ts(200)),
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
    let edges = vec![
        make_edge("gate", "planner", "", "solid"),
        make_edge("planner", "rev:a", "", "solid"),
        make_edge("planner", "rev:b", "", "solid"),
        make_edge("rev:a", "synthesizer", "", "solid"),
        make_edge("rev:b", "synthesizer", "", "solid"),
    ];
    let mut rev_a = make_run(
        3,
        "rev:a",
        ReviewAuditNodeKind::Reviewer,
        "Rev A",
        ReviewAuditRunStatus::Completed,
    );
    rev_a.model = "gpt-5".to_string();
    rev_a.raw_finding_count = 3;

    let mut rev_b = make_run(
        4,
        "rev:b",
        ReviewAuditNodeKind::Reviewer,
        "Rev B",
        ReviewAuditRunStatus::Completed,
    );
    rev_b.model = "gpt-5".to_string();

    let mut synth = make_run(
        5,
        "synthesizer",
        ReviewAuditNodeKind::Synthesizer,
        "Synthesizer",
        ReviewAuditRunStatus::Completed,
    );
    synth.model = "gemini".to_string();

    let mut dup = make_finding(3, "rev:a", "Dup");
    dup.duplicate_of_id = Some(1);

    detail.apply_detail(ReviewDetail {
        url: String::new(),
        audit_workflow_url: String::new(),
        temporal_ui_url: String::new(),
        agent_online: false,
        review: make_review("rev_counts", "Counts test", "main", ReviewStatus::Open, 1),
        revisions: Vec::new(),
        revision: make_revision("rev_counts", 1, RevisionStatus::Ready),
        files: Vec::new(),
        files_meta: Vec::new(),
        latest_audit: Some(ReviewAuditDetailResponse {
            audit: make_audit(
                "aud_1",
                "rev_counts",
                1,
                ReviewAuditStatus::Completed,
                edges,
            ),
            runs: vec![
                make_run(
                    1,
                    "gate",
                    ReviewAuditNodeKind::Gate,
                    "Gate",
                    ReviewAuditRunStatus::Completed,
                ),
                make_run(
                    2,
                    "planner",
                    ReviewAuditNodeKind::Planner,
                    "Planner",
                    ReviewAuditRunStatus::Completed,
                ),
                rev_a,
                rev_b,
                synth,
            ],
            findings: vec![
                make_finding(1, "rev:a", "One"),
                make_finding(2, "rev:a", "Two"),
                dup,
            ],
            workflow_url: String::new(),
        }),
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
    assert!(
        wide_text.contains("deterministic") && wide_text.contains("planner"),
        "gate/planner metadata missing:\n{wide_text}"
    );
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
    use ratatui::style::Color;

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
            finding.category = ReviewFindingCategory::Security;
            finding.likelihood = ReviewFindingLikelihood::High;
            finding.triage_status = ReviewFindingTriageStatus::Pending;
            finding.human_decision = ReviewFindingHumanDecision::Pending;
            finding.anchor_verified = Some(false);
            finding.file_path = "handler/parse.go".to_string();
            finding.start_line = 82;
            finding.end_line = 89;
            finding.found_by_nodes = vec!["agy:security".to_string(), "codex:full".to_string()];
            finding.body_md = "### Root Cause\nUses **unchecked** `token`.".to_string();
            finding.code_snippet =
                "        if !isDataEmpty(existing) {\n            return nil\n        }"
                    .to_string();
            finding.trigger_md = "Pass an **empty** header.".to_string();
            finding.suggested_fix_md =
                "Return directly:\n```go\nif !isDataEmpty(existing) {\n    return err\n}\n```"
                    .to_string();
            finding.main_agent_note = long_note;
        }
    }

    let (buf, layout) = render_to_buffer_and_layout(&state, 140, 50);
    let text = buffer_text(&buf);
    for expected in [
        "triage:PENDING",
        "Root Cause",
        "unchecked",
        "token",
        "╭─ Code · handler/parse.go:82-89",
        "82 │ if !isDataEmpty(existing) {",
        "83 │     return nil",
        "── ▍ Trigger ─",
        "── ▍ Suggested Fix ─",
        "── ▍ References ─",
        "── ▍ Triage Note ─",
        "╭─ go",
        "return err",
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
    for forbidden in [
        "PENDING  PENDING",
        "FIX SENT",
        "SKIPPED",
        "References:",
        "###",
        "**",
        "`token`",
        "```go",
    ] {
        assert!(
            !text.contains(forbidden),
            "Finding Detail leaked forbidden '{forbidden}':\n{text}"
        );
    }

    let detail_area = layout.findings.detail.expect("detail area").area;
    let buf_ref = &buf;
    let rgb_code_colors: std::collections::BTreeSet<(u8, u8, u8)> = (detail_area.y + 1
        ..detail_area.y + detail_area.height - 1)
        .flat_map(|y| {
            (detail_area.x + 1..detail_area.x + detail_area.width - 1).filter_map(move |x| {
                let cell = buf_ref.cell((x, y)).expect("cell");
                match (cell.fg, cell.bg) {
                    (Color::Rgb(r, g, b), bg)
                        if bg == ktui::ui::theme::BG_PANEL
                            && !cell.symbol().trim().is_empty()
                            && cell.symbol() != "│"
                            && cell.symbol() != "─"
                            && cell.symbol() != "╭"
                            && cell.symbol() != "╮"
                            && cell.symbol() != "╰"
                            && cell.symbol() != "╯" =>
                    {
                        Some((r, g, b))
                    }
                    _ => None,
                }
            })
        })
        .collect();
    assert!(
        rgb_code_colors.len() >= 3,
        "expected distinct RGB syntax colors on BG_PANEL, got {rgb_code_colors:?}"
    );

    if let Some(detail_state) = state.detail.as_mut()
        && let Some(audit) = detail_state
            .detail
            .as_mut()
            .and_then(|d| d.latest_audit.as_mut())
    {
        audit.audit.status = ReviewAuditStatus::AwaitingHuman;
        audit.findings[0].human_decision = ReviewFindingHumanDecision::Approved;
    }
    let queued_text = buffer_text(&render_to_buffer(&state, 140, 50));
    assert!(
        queued_text.contains("FIX QUEUED"),
        "expected FIX QUEUED badge before plan is sent:\n{queued_text}"
    );
    if let Some(detail_state) = state.detail.as_mut()
        && let Some(audit) = detail_state
            .detail
            .as_mut()
            .and_then(|d| d.latest_audit.as_mut())
    {
        audit.audit.status = ReviewAuditStatus::FixesApproved;
        detail_state.show_hidden_findings = true;
    }
    let sent_text = buffer_text(&render_to_buffer(&state, 140, 50));
    assert!(
        sent_text.contains("FIX SENT"),
        "expected FIX SENT badge after fix plan is sent:\n{sent_text}"
    );

    // Narrow height triggers overflow, [N%], and scrollbar glyph on right border.
    let (short_buf, short_layout) = render_to_buffer_and_layout(&state, 120, 18);
    let short_region = short_layout.findings.detail.expect("short detail region");
    assert!(short_region.max_scroll > 0);
    let short_text = buffer_text(&short_buf);
    assert!(
        short_text.contains("[0%]"),
        "missing [0%] title indicator:\n{short_text}"
    );
    let right_x = short_region.area.x + short_region.area.width - 1;
    let has_thumb = (short_region.area.y + 1..short_region.area.y + short_region.area.height - 1)
        .any(|y| short_buf.cell((right_x, y)).expect("border cell").symbol() != "│");
    assert!(
        has_thumb,
        "missing scrollbar glyph on Finding Detail border"
    );
}

#[test]
fn findings_list_truncates_long_title_to_exact_row_width() {
    let long_ascii = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let long_cjk = "日本語タイトル".repeat(20);
    let cases = [
        (
            "approved ascii",
            ReviewFindingHumanDecision::Approved,
            None,
            long_ascii.to_string(),
            false,
            "...".to_string(),
        ),
        (
            "duplicate suffix",
            ReviewFindingHumanDecision::Pending,
            Some(99),
            long_ascii.to_string(),
            true,
            "... [DUP]".to_string(),
        ),
        (
            "pending ascii",
            ReviewFindingHumanDecision::Pending,
            None,
            long_ascii.to_string(),
            false,
            "...".to_string(),
        ),
        (
            "rejected ascii",
            ReviewFindingHumanDecision::Rejected,
            None,
            long_ascii.to_string(),
            false,
            "...".to_string(),
        ),
        (
            "wide cjk",
            ReviewFindingHumanDecision::Pending,
            None,
            long_cjk,
            false,
            "...".to_string(),
        ),
    ];

    for (name, decision, dup_of, title, show_hidden, expected_suffix) in cases {
        let mut state = sample_detail_with_graph(false);
        if let Some(detail) = state.detail.as_mut() {
            detail.select_tab(DetailTab::Findings);
            detail.show_hidden_findings = show_hidden;
            detail.findings_node_filter = None;
            if let Some(audit) = detail.detail.as_mut().and_then(|d| d.latest_audit.as_mut()) {
                audit.audit.status = ReviewAuditStatus::AwaitingHuman;
                audit.findings[0].human_decision = decision;
                audit.findings[0].duplicate_of_id = dup_of;
                audit.findings[0].title = title;
            }
        }
        let (buf, layout) = render_to_buffer_and_layout(&state, 120, 30);
        let list_region = layout.findings.list.expect("list region");
        let rows = list_region.rows_area;
        let first_row: String = (rows.x..rows.x + rows.width)
            .map(|x| buf.cell((x, rows.y)).expect("cell").symbol())
            .collect();
        if name == "wide cjk" {
            let trimmed = first_row.trim_end_matches(' ');
            let trailing_spaces = first_row.len() - trimmed.len();
            assert!(
                trimmed.ends_with(&expected_suffix),
                "{name}: expected truncated row to end with '{expected_suffix}' (rows_w={}): '{first_row}'",
                rows.width
            );
            assert!(
                trailing_spaces <= 1,
                "{name}: expected at most 1 trailing pad cell (got {trailing_spaces}): '{first_row}'"
            );
        } else {
            assert!(
                first_row.ends_with(&expected_suffix),
                "{name}: expected truncated row to end with '{expected_suffix}' (rows_w={}): '{first_row}'",
                rows.width
            );
        }
    }
}

#[test]
fn findings_list_keeps_title_visible_for_narrow_duplicate_rows() {
    let mut state = sample_detail_with_graph(false);
    if let Some(detail) = state.detail.as_mut() {
        detail.select_tab(DetailTab::Findings);
        detail.show_hidden_findings = true;
        detail.findings_node_filter = None;
        if let Some(audit) = detail.detail.as_mut().and_then(|d| d.latest_audit.as_mut()) {
            audit.audit.status = ReviewAuditStatus::AwaitingHuman;
            audit.findings[0].severity = ReviewFindingSeverity::High;
            audit.findings[0].triage_status = ReviewFindingTriageStatus::Dismissed;
            audit.findings[0].human_decision = ReviewFindingHumanDecision::Pending;
            audit.findings[0].duplicate_of_id = Some(99);
            audit.findings[0].title = "Distinctive duplicate title".to_string();
        }
    }
    let (buf, layout) = render_to_buffer_and_layout(&state, 20, 24);
    let list_region = layout.findings.list.expect("list region");
    let rows = list_region.rows_area;
    let first_row: String = (rows.x..rows.x + rows.width)
        .map(|x| buf.cell((x, rows.y)).expect("cell").symbol())
        .collect();
    assert!(
        first_row.contains("Dis"),
        "expected visible title prefix instead of full [DUP] takeover: '{first_row}'"
    );
    assert!(
        !first_row.contains("[DUP]"),
        "expected [DUP] omitted when row is too narrow: '{first_row}'"
    );
}

#[test]
fn overview_long_word_wrap_reveals_final_line_at_100_percent() {
    let mut state = sample_detail_with_graph(false);
    let w1 = "a".repeat(40);
    let w2 = "b".repeat(40);
    let w3 = "c".repeat(40);
    let mut paragraphs: Vec<String> = (0..12).map(|_| format!("{w1} {w2} {w3}")).collect();
    paragraphs.push("FINAL_VISIBLE_MARKER".to_string());
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Overview);
        detail_state.overview_scroll = usize::MAX;
        if let Some(detail) = detail_state.detail.as_mut() {
            detail.revision.summary_md = paragraphs.join("\n\n");
        }
    }
    let text = buffer_text(&render_to_buffer(&state, 80, 24));
    assert!(
        text.contains("[100%]"),
        "expected [100%] indicator:\n{text}"
    );
    assert!(
        text.contains("FINAL_VISIBLE_MARKER"),
        "expected final wrapped line visible at 100%:\n{text}"
    );
}

#[test]
fn confirm_send_modal_keeps_warning_and_controls_visible_at_80x12() {
    let mut state = sample_detail_with_graph(false);
    state.modal = Some(ModalState::ConfirmSendConfirmed(Box::new(
        ConfirmSendConfirmedModal {
            review_id: "rev_1".to_string(),
            audit_id: "aud_1".to_string(),
            finding_ids: vec![1],
            pending_count: 2,
        },
    )));
    let text = buffer_text(&render_to_buffer(&state, 80, 12));
    assert!(
        text.contains("Note: 2 untriaged finding(s) will be skipped."),
        "pending warning hidden at 80x12:\n{text}"
    );
    assert!(
        text.contains("[y / Enter: Send]"),
        "confirmation controls hidden at 80x12:\n{text}"
    );
}

#[test]
fn confirm_send_modal_compacts_blank_lines_at_44x7() {
    let mut state = sample_detail_with_graph(false);
    state.modal = Some(ModalState::ConfirmSendConfirmed(Box::new(
        ConfirmSendConfirmedModal {
            review_id: "rev_1".to_string(),
            audit_id: "aud_1".to_string(),
            finding_ids: vec![1],
            pending_count: 2,
        },
    )));
    let text = buffer_text(&render_to_buffer(&state, 44, 7));
    assert!(
        text.contains("Send 1 confirmed finding(s) to the agent?"),
        "prompt hidden at 44x7:\n{text}"
    );
    assert!(
        text.contains("Note: 2 untriaged finding(s) will be") && text.contains("skipped."),
        "pending warning hidden at 44x7:\n{text}"
    );
    assert!(
        text.contains("[y / Enter: Send]"),
        "confirmation controls hidden at 44x7:\n{text}"
    );
}
