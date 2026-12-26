use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditDetailResponse, ReviewAuditNodeKind, ReviewAuditRun,
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewAuditSummary,
};
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision, ReviewFindingLikelihood,
    ReviewFindingReference, ReviewFindingSeverity, ReviewFindingTriageStatus,
};
use krakozhia_protocol::review::{
    Review, ReviewDetail, ReviewRevision, ReviewStatus, ReviewSummary,
};
use ktui::state::{
    AppState, ConfirmSendConfirmedModal, DetailState, DetailTab, FindingsPane, InboxStatusFilter,
    ModalState, Route, SPINNER_FRAMES,
};
use ktui::ui::{UiLayout, render};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

fn ts(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(secs, 0).expect("valid timestamp")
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

fn sample_inbox_state() -> AppState {
    let mut state = AppState::new();
    state.connected = true;
    state.inbox.has_snapshot = true;
    state.inbox.status_filter = InboxStatusFilter::Active;
    state.inbox.search_query = "auth".to_string();
    state.inbox.reviews = vec![
        ReviewSummary {
            review: Review {
                id: "rev_1".to_string(),
                project: "krakozhia".to_string(),
                title: "Add auth token check".to_string(),
                branch: "feat/auth".to_string(),
                status: ReviewStatus::Open,
                current_revision: 2,
                updated_at: ts(1_760_000_000),
                ..Default::default()
            },
            added_lines: 42,
            deleted_lines: 7,
            audit_summary: Some(ReviewAuditSummary {
                audit_id: "aud_1".to_string(),
                revision: 2,
                status: ReviewAuditStatus::Reviewing,
                total_reviewers: 3,
                done_reviewers: 1,
                confirmed_count: 2,
                ..Default::default()
            }),
            ..Default::default()
        },
        ReviewSummary {
            review: Review {
                id: "rev_2".to_string(),
                project: "krakozhia".to_string(),
                title: "Refactor auth middleware".to_string(),
                branch: "refactor/auth".to_string(),
                status: ReviewStatus::ChangesRequested,
                current_revision: 1,
                updated_at: ts(1_759_999_000),
                ..Default::default()
            },
            added_lines: 10,
            deleted_lines: 5,
            ..Default::default()
        },
    ];
    state
}

fn sample_detail_state() -> AppState {
    let mut state = AppState::new();
    state.connected = true;
    state.route = Route::Detail {
        review_id: "rev_1".to_string(),
    };

    let detail = ReviewDetail {
        review: Review {
            id: "rev_1".to_string(),
            project: "krakozhia".to_string(),
            title: "Audit graph demo".to_string(),
            branch: "feat/graph".to_string(),
            status: ReviewStatus::Open,
            current_revision: 2,
            ..Default::default()
        },
        revision: ReviewRevision {
            review_id: "rev_1".to_string(),
            revision: 2,
            summary_md: "Implements safe token checks across handlers.".to_string(),
            step_summary_md: "Added unit tests and fixed edge case.".to_string(),
            ..Default::default()
        },
        latest_audit: Some(ReviewAuditDetailResponse {
            audit: ReviewAudit {
                id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 2,
                status: ReviewAuditStatus::Reviewing,
                triage_summary_md: "One critical issue confirmed; one duplicate hidden."
                    .to_string(),
                ..Default::default()
            },
            runs: vec![
                ReviewAuditRun {
                    node_key: "planner".to_string(),
                    node_kind: ReviewAuditNodeKind::Planner,
                    label: "Planner".to_string(),
                    model: "gemini-flash".to_string(),
                    status: ReviewAuditRunStatus::Completed,
                    started_at: Some(ts(1_760_000_003)),
                    finished_at: Some(ts(1_760_000_010)),
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "correctness-security".to_string(),
                    node_kind: ReviewAuditNodeKind::Specialist,
                    label: "Security".to_string(),
                    model: "gemini-neon-high".to_string(),
                    assigned_skills: vec!["code-security".to_string(), "rust-c-rules".to_string()],
                    raw_finding_count: 2,
                    status: ReviewAuditRunStatus::Running,
                    stage_message: "Scanning auth flow".to_string(),
                    started_at: Some(ts(1_760_000_010)),
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "performance-systems".to_string(),
                    node_kind: ReviewAuditNodeKind::Specialist,
                    label: "Perf".to_string(),
                    status: ReviewAuditRunStatus::Skipped,
                    skip_reason: "No hot loops".to_string(),
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "synthesizer".to_string(),
                    node_kind: ReviewAuditNodeKind::Synthesizer,
                    label: "Synthesizer".to_string(),
                    status: ReviewAuditRunStatus::Queued,
                    ..Default::default()
                },
            ],
            findings: vec![
                ReviewFinding {
                    id: 11,
                    audit_id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    node_key: "correctness-security".to_string(),
                    found_by_nodes: vec!["correctness-security".to_string()],
                    anchor_verified: Some(true),
                    severity: ReviewFindingSeverity::Critical,
                    likelihood: ReviewFindingLikelihood::High,
                    category: ReviewFindingCategory::Security,
                    file_path: "crates/ktui/src/auth/token.rs".to_string(),
                    start_line: 2,
                    end_line: 3,
                    code_snippet: "if token.is_empty() {\n    return Err(err);\n}".to_string(),
                    title: "Missing empty token guard".to_string(),
                    body_md: "### Root Cause\nUses **unchecked** `token`.".to_string(),
                    trigger_md: "Pass an empty header string.".to_string(),
                    suggested_fix_md: "Return Err when token.is_empty().".to_string(),
                    references: vec![ReviewFindingReference {
                        file_path: "crates/ktui/src/auth/token.rs".to_string(),
                        symbol: "check".to_string(),
                        start_line: 2,
                        end_line: 3,
                        snippet: String::new(),
                    }],
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    human_decision: ReviewFindingHumanDecision::Approved,
                    ..Default::default()
                },
                ReviewFinding {
                    id: 12,
                    audit_id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    node_key: "correctness-security".to_string(),
                    duplicate_of_id: Some(11),
                    title: "Duplicate token warning".to_string(),
                    triage_status: ReviewFindingTriageStatus::Dismissed,
                    ..Default::default()
                },
            ],
        }),
        ..Default::default()
    };

    let mut detail_state = DetailState::new("rev_1");
    detail_state.apply_detail(detail);
    state.detail = Some(detail_state);
    state
}

#[test]
fn inbox_renders_six_tabs_and_full_table_without_projects_or_activity() {
    let state = sample_inbox_state();
    for (w, h) in [(80, 24), (160, 45)] {
        let text = buffer_text(&render_to_buffer_and_layout(&state, w, h).0);
        for label in ["Active", "Open", "Changes", "Approved", "Archived", "All"] {
            assert!(text.contains(label), "missing tab '{label}' at {w}x{h}");
        }
        assert!(text.contains(SPINNER_FRAMES[0]));
        assert!(text.contains("f:2"));
        assert!(text.contains("auth"));
        for removed in ["Draft", "Projects", "Activity"] {
            assert!(
                !text.contains(removed),
                "removed '{removed}' rendered at {w}x{h}:\n{text}"
            );
        }
    }

    let mut offline = AppState::new();
    offline.connected = false;
    offline.last_error = Some("Temporal connect failed".to_string());
    let offline_text = buffer_text(&render_to_buffer_and_layout(&offline, 100, 24).0);
    assert!(offline_text.contains("offline"));
    assert!(offline_text.contains("Disconnected from Temporal"));
}

#[test]
fn graph_renders_three_stages_and_surfaces_failed_audit_error() {
    let mut state = sample_detail_state();
    if let Some(detail) = state.detail.as_mut() {
        detail.selected_graph_node_index = 1;
    }
    let text = buffer_text(&render_to_buffer_and_layout(&state, 160, 45).0);
    assert!(text.contains("Planner"));
    assert!(text.contains("Specialists"));
    assert!(text.contains("Synthesizer"));
    assert!(text.contains("7s"));
    assert!(text.contains("skills:code-security,rust-c-rules"));
    assert!(text.contains(SPINNER_FRAMES[0]));
    for removed in ["effort:", "[legacy]", "[cycle]"] {
        assert!(!text.contains(removed), "unexpected '{removed}':\n{text}");
    }

    // Failed audit surfaces audit.error_message even when no runs exist.
    let mut failed = sample_detail_state();
    if let Some(audit) = failed
        .detail
        .as_mut()
        .and_then(|d| d.detail.as_mut())
        .and_then(|d| d.latest_audit.as_mut())
    {
        audit.audit.status = ReviewAuditStatus::Failed;
        audit.audit.error_message = "AuthExpired: agy token revoked".to_string();
        audit.runs.clear();
    }
    let failed_text = buffer_text(&render_to_buffer_and_layout(&failed, 120, 24).0);
    assert!(failed_text.contains("FAILED"));
    assert!(
        failed_text.contains("AuthExpired: agy token revoked"),
        "missing audit error message:\n{failed_text}"
    );
}

#[test]
fn findings_and_overview_render_markdown_scroll_and_hidden_toggle() {
    let mut state = sample_detail_state();
    if let Some(detail) = state.detail.as_mut() {
        detail.select_tab(DetailTab::Findings);
        detail.findings_pane = FindingsPane::Detail;
        detail.show_hidden_findings = true;
    }
    let (buf, layout) = render_to_buffer_and_layout(&state, 140, 40);
    let text = buffer_text(&buf);
    assert!(layout.findings_detail_max_scroll.is_some());
    for expected in [
        "All:2",
        "correctness-security:2",
        "Missing empty token guard",
        "Duplicate token warning",
        "Root Cause",
        "── ▍ Trigger ─",
        "── ▍ Suggested Fix ─",
        "crates/ktui/src/auth/token.rs:2-3 (check)",
        "S:Send Confirmed",
    ] {
        assert!(text.contains(expected), "missing '{expected}':\n{text}");
    }

    // Overview renders summary and step summary without Design Doc or Wheel hints.
    if let Some(detail) = state.detail.as_mut() {
        detail.select_tab(DetailTab::Overview);
        if let Some(d) = detail.detail.as_mut() {
            d.revision.summary_md = (0..30)
                .map(|i| format!("OVERVIEW_ROW_{i}"))
                .collect::<Vec<_>>()
                .join("\n");
        }
        detail.overview_scroll = 0;
    }
    let (top_buf, top_layout) = render_to_buffer_and_layout(&state, 100, 20);
    let top_text = buffer_text(&top_buf);
    assert!(top_layout.overview_max_scroll.is_some_and(|m| m > 0));
    assert!(top_text.contains("Added unit tests"));
    assert!(top_text.contains("[0%]"));
    assert!(!top_text.contains("Design Doc"));
    assert!(!top_text.contains("Wheel"));

    if let Some(detail) = state.detail.as_mut() {
        detail.overview_scroll = usize::MAX;
    }
    let ov_text = buffer_text(&render_to_buffer_and_layout(&state, 100, 20).0);
    assert!(ov_text.contains("OVERVIEW_ROW_29"));
    assert!(ov_text.contains("[100%]"));
}

#[test]
fn modals_and_escape_sanitization_render_cleanly() {
    let mut state = sample_detail_state();
    let cases = [
        ("help", ModalState::Help, "Keybindings"),
        (
            "delete",
            ModalState::ConfirmDelete {
                review_id: "rev_1".to_string(),
                title: "Audit graph demo".to_string(),
            },
            "expire automatically after 14 days",
        ),
        (
            "send confirmed",
            ModalState::ConfirmSendConfirmed(Box::new(ConfirmSendConfirmedModal {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![1, 2],
                pending_count: 1,
            })),
            "Send 2 confirmed finding(s) to the agent?",
        ),
    ];
    for (name, modal, expected) in cases {
        state.modal = Some(modal);
        let text = buffer_text(&render_to_buffer_and_layout(&state, 90, 24).0);
        assert!(
            text.contains(expected),
            "modal '{name}' missing '{expected}':\n{text}"
        );
        if name == "delete" {
            assert!(!text.contains("krakozhia review delete"));
        }
        if name == "help" {
            assert!(!text.contains("Design doc"));
            assert!(!text.contains("Wheel"));
        }
    }

    // Untrusted ANSI/OSC escapes are stripped before reaching the terminal buffer.
    state.modal = None;
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Overview);
        if let Some(detail) = detail_state.detail.as_mut() {
            detail.review.title = "Title\x1b]7501;state=error\x1b\\Safe\x07".to_string();
            detail.revision.summary_md = "Body\u{9b}31mClean\x07".to_string();
        }
    }
    let clean_text = buffer_text(&render_to_buffer_and_layout(&state, 100, 24).0);
    assert!(!clean_text.contains('\x1b'));
    assert!(!clean_text.contains('\x07'));
    assert!(!clean_text.contains('\u{9b}'));
    assert!(clean_text.contains("TitleSafe"));
    assert!(clean_text.contains("BodyClean"));
}
