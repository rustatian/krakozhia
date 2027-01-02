use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditDetailResponse, ReviewAuditNodeKind, ReviewAuditRun,
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewAuditSummary,
};
use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision,
    ReviewFindingLikelihood, ReviewFindingReference, ReviewFindingSeverity,
};
use krakozhia_protocol::review::{
    Review, ReviewDetail, ReviewRevision, ReviewStatus, ReviewSummary,
};
use ktui::state::{
    AppState, ConfirmDismissFindingModal, ConfirmSendQueueModal, DetailState, DetailTab,
    FindingsPane, InboxStatusFilter, ModalState, Route, SPINNER_FRAMES,
};
use ktui::ui::{UiLayout, render};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

fn ts(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(secs, 0).expect("valid timestamp")
}

struct RenderedFrame {
    buf: Buffer,
    layout: UiLayout,
}

fn render_frame(state: &AppState, width: u16, height: u16) -> RenderedFrame {
    let mut layout = UiLayout::default();
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("create test terminal");
    terminal
        .draw(|frame| {
            layout = render(frame, state);
        })
        .expect("draw frame");
    RenderedFrame {
        buf: terminal.backend().buffer().clone(),
        layout,
    }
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
                project: "rapira".to_string(),
                title: "Refactor auth middleware".to_string(),
                branch: "refactor/auth".to_string(),
                status: ReviewStatus::Open,
                current_revision: 1,
                updated_at: ts(1_759_999_000),
                ..Default::default()
            },
            added_lines: 10,
            deleted_lines: 5,
            ..Default::default()
        },
        ReviewSummary {
            review: Review {
                id: "rev_3".to_string(),
                project: "velox".to_string(),
                title: "Ship auth audit logs".to_string(),
                branch: "feat/auth-logs".to_string(),
                status: ReviewStatus::Approved,
                current_revision: 1,
                updated_at: ts(1_759_998_000),
                ..Default::default()
            },
            added_lines: 18,
            deleted_lines: 4,
            audit_summary: Some(ReviewAuditSummary {
                audit_id: "aud_3".to_string(),
                revision: 1,
                status: ReviewAuditStatus::Completed,
                ..Default::default()
            }),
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
                summary_md: "One critical issue confirmed; one duplicate hidden.".to_string(),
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
                    node_key: "deduplicator".to_string(),
                    node_kind: ReviewAuditNodeKind::Deduplicator,
                    label: "Deduplicator".to_string(),
                    status: ReviewAuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "verifier-1".to_string(),
                    node_kind: ReviewAuditNodeKind::Verifier,
                    label: "Verifier #1".to_string(),
                    raw_finding_count: 1,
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
                    severity: ReviewFindingSeverity::High,
                    original_severity: Some(ReviewFindingSeverity::Critical),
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
                    verification_status: FindingVerificationStatus::Verified,
                    verifier_note: "Confirmed unchecked empty token at token.rs:2.".to_string(),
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
                    verification_status: FindingVerificationStatus::VerifierDismissed,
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

#[derive(Clone, Copy)]
struct TextPos {
    x: u16,
    y: u16,
}

fn find_text_pos_on_row(buf: &Buffer, y: u16, needle: &str) -> Option<TextPos> {
    let mut line = String::new();
    for x in 0..buf.area.width {
        if let Some(cell) = buf.cell((x, y)) {
            line.push_str(cell.symbol());
        }
    }
    line.find(needle).map(|byte_col| TextPos {
        x: line[..byte_col].chars().count() as u16,
        y,
    })
}

fn find_text_pos(buf: &Buffer, needle: &str) -> Option<TextPos> {
    (0..buf.area.height).find_map(|y| find_text_pos_on_row(buf, y, needle))
}

#[test]
fn inbox_renders_three_tabs_and_separates_in_work_from_approved() {
    let state = sample_inbox_state();
    for (w, h) in [(80, 24), (160, 45)] {
        let text = buffer_text(&render_frame(&state, w, h).buf);
        for label in ["Active", "Approved", "All"] {
            assert!(text.contains(label), "missing tab '{label}' at {w}x{h}");
        }
        assert!(!text.contains("Changes"), "unexpected Changes tab:\n{text}");
        assert!(
            text.contains("(2 in work, 1 approved)"),
            "at {w}x{h}:\n{text}"
        );
        assert!(text.contains("In Work (2)"), "at {w}x{h}:\n{text}");
        assert!(
            text.contains("Project"),
            "missing Project header at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("krakozhia"),
            "missing krakozhia project at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("rapira"),
            "missing rapira project at {w}x{h}:\n{text}"
        );
        assert!(text.contains("Add auth token check"), "at {w}x{h}:\n{text}");
        assert!(
            text.contains("Refactor auth middleware"),
            "at {w}x{h}:\n{text}"
        );
        assert!(text.contains(SPINNER_FRAMES[0]));
        assert!(text.contains("f:2"));
        assert!(text.contains("auth"));
        for removed in [
            "Archived",
            "A:Archive",
            "D:Del",
            "Ship auth audit logs",
            "velox",
            "Draft",
            "Projects",
            "Activity",
        ] {
            assert!(
                !text.contains(removed),
                "unexpected '{removed}' rendered in Active tab at {w}x{h}:\n{text}"
            );
        }
    }

    let mut approved_tab = sample_inbox_state();
    approved_tab
        .inbox
        .set_status_filter(InboxStatusFilter::Approved);
    let approved_text = buffer_text(&render_frame(&approved_tab, 120, 24).buf);
    assert!(approved_text.contains("Approved (1)"), "\n{approved_text}");
    assert!(approved_text.contains("Project"), "\n{approved_text}");
    assert!(approved_text.contains("velox"), "\n{approved_text}");
    assert!(
        approved_text.contains("Ship auth audit logs"),
        "\n{approved_text}"
    );
    assert!(!approved_text.contains("Add auth token check"));
    assert!(!approved_text.contains("Refactor auth middleware"));

    let mut all_tab = sample_inbox_state();
    all_tab.inbox.set_status_filter(InboxStatusFilter::All);
    all_tab.inbox.selected_index = 0;
    for (w, h) in [(80, 24), (120, 24)] {
        let all_rendered = render_frame(&all_tab, w, h);
        let all_text = buffer_text(&all_rendered.buf);
        let st_hdr = find_text_pos(&all_rendered.buf, "St")
            .unwrap_or_else(|| panic!("St header missing in All tab at {w}x{h}:\n{all_text}"));
        let proj_hdr = find_text_pos(&all_rendered.buf, "Project")
            .unwrap_or_else(|| panic!("Project header missing in All tab at {w}x{h}:\n{all_text}"));
        let title_hdr = find_text_pos(&all_rendered.buf, "Title")
            .unwrap_or_else(|| panic!("Title header missing in All tab at {w}x{h}:\n{all_text}"));
        let branch_hdr = find_text_pos(&all_rendered.buf, "Branch")
            .unwrap_or_else(|| panic!("Branch header missing in All tab at {w}x{h}:\n{all_text}"));
        assert_eq!(st_hdr.y, proj_hdr.y);
        assert_eq!(proj_hdr.y, title_hdr.y);
        assert_eq!(title_hdr.y, branch_hdr.y);
        assert!(
            st_hdr.x < proj_hdr.x && proj_hdr.x < title_hdr.x && title_hdr.x < branch_hdr.x,
            "unexpected column order in All tab at {w}x{h}:\n{all_text}"
        );
        let in_work_hdr = find_text_pos(&all_rendered.buf, "In Work (2)")
            .unwrap_or_else(|| panic!("In Work section header missing in All tab at {w}x{h}"));
        let open_pos = find_text_pos(&all_rendered.buf, "Add auth token check")
            .unwrap_or_else(|| panic!("in-work row missing in All tab at {w}x{h}"));
        let approved_hdr = find_text_pos(&all_rendered.buf, "Approved (1)")
            .unwrap_or_else(|| panic!("Approved section header missing in All tab at {w}x{h}"));
        let appr_pos = find_text_pos(&all_rendered.buf, "Ship auth audit logs")
            .unwrap_or_else(|| panic!("approved row missing in All tab at {w}x{h}"));
        let appr_proj_pos = find_text_pos(&all_rendered.buf, "velox").unwrap_or_else(|| {
            panic!("approved project missing in All tab at {w}x{h}:\n{all_text}")
        });
        assert_eq!(appr_proj_pos.y, appr_pos.y);
        assert!(
            in_work_hdr.y < open_pos.y
                && open_pos.y < approved_hdr.y
                && approved_hdr.y < appr_pos.y,
            "unexpected section order in All tab at {w}x{h}:\n{all_text}"
        );
        let unselected_appr_cell = all_rendered
            .buf
            .cell((appr_pos.x, appr_pos.y))
            .expect("approved cell");
        assert!(
            unselected_appr_cell.modifier.contains(Modifier::DIM),
            "unselected approved row must render dimmed at {w}x{h}"
        );
        let unselected_proj_cell = all_rendered
            .buf
            .cell((appr_proj_pos.x, appr_proj_pos.y))
            .expect("approved project cell");
        assert!(
            unselected_proj_cell.modifier.contains(Modifier::DIM),
            "unselected approved project must render dimmed at {w}x{h}"
        );
        if w < 96 {
            let narrow_added = find_text_pos(&all_rendered.buf, "+18")
                .unwrap_or_else(|| panic!("missing narrow +18 diff info at {w}x{h}:\n{all_text}"));
            assert_eq!(narrow_added.y, appr_pos.y);
            assert!(
                all_rendered
                    .buf
                    .cell((narrow_added.x, narrow_added.y))
                    .expect("narrow +18 cell")
                    .modifier
                    .contains(Modifier::DIM),
                "narrow approved +18 info must render dimmed at {w}x{h}"
            );
        } else {
            assert!(
                all_text.contains("+18/-4"),
                "missing wide diff column at {w}x{h}:\n{all_text}"
            );
        }
    }

    all_tab.inbox.selected_index = 2;
    let selected_rendered = render_frame(&all_tab, 120, 10);
    let sel_pos = find_text_pos(&selected_rendered.buf, "Ship auth audit logs")
        .expect("selected approved row must stay visible when scrolled in short viewport");
    let sel_proj_pos = find_text_pos(&selected_rendered.buf, "velox")
        .expect("selected approved project must stay visible");
    assert_eq!(sel_proj_pos.y, sel_pos.y);
    let selected_appr_cell = selected_rendered
        .buf
        .cell((sel_pos.x, sel_pos.y))
        .expect("selected approved cell");
    assert!(
        !selected_appr_cell.modifier.contains(Modifier::DIM),
        "selected approved row must not be dimmed"
    );
    let selected_proj_cell = selected_rendered
        .buf
        .cell((sel_proj_pos.x, sel_proj_pos.y))
        .expect("selected approved project cell");
    assert!(
        !selected_proj_cell.modifier.contains(Modifier::DIM),
        "selected approved project must not be dimmed"
    );

    let mut offline = AppState::new();
    offline.connected = false;
    offline.last_error = Some("Temporal connect failed".to_string());
    let offline_text = buffer_text(&render_frame(&offline, 100, 24).buf);
    assert!(offline_text.contains("offline"));
    assert!(offline_text.contains("Disconnected from Temporal"));
}

#[test]
fn inbox_project_column_edge_cases() {
    struct Case {
        name: &'static str,
        project: &'static str,
        expected_snippet: &'static str,
        expect_truncated: bool,
    }

    let cases = [
        Case {
            name: "empty project falls back to dash",
            project: "",
            expected_snippet: "-",
            expect_truncated: false,
        },
        Case {
            name: "whitespace project falls back to dash",
            project: "   \t  ",
            expected_snippet: "-",
            expect_truncated: false,
        },
        Case {
            name: "escape sequences stripped from project",
            project: "proj\x1b]7501;state=error\x1b\\ok\x07",
            expected_snippet: "projok",
            expect_truncated: false,
        },
        Case {
            name: "long project truncates without hiding title or branch",
            project: "very-long-organization-project-slug",
            expected_snippet: "very-long",
            expect_truncated: true,
        },
    ];

    for case in cases {
        let mut state = AppState::new();
        state.connected = true;
        state.inbox.has_snapshot = true;
        state.inbox.status_filter = InboxStatusFilter::Active;
        state.inbox.reviews = vec![ReviewSummary {
            review: Review {
                id: "rev_edge".to_string(),
                project: case.project.to_string(),
                title: "Fix auth check".to_string(),
                branch: "feat/auth".to_string(),
                status: ReviewStatus::Open,
                current_revision: 1,
                updated_at: ts(1_760_000_000),
                ..Default::default()
            },
            added_lines: 5,
            deleted_lines: 2,
            ..Default::default()
        }];

        for (w, h) in [(80, 24), (120, 24)] {
            let rendered = render_frame(&state, w, h);
            let text = buffer_text(&rendered.buf);
            assert!(
                !text.contains('\x1b') && !text.contains('\x07') && !text.contains('\u{9b}'),
                "{} leaked control characters at {w}x{h}:\n{text}",
                case.name
            );
            let proj_hdr = find_text_pos(&rendered.buf, "Project").unwrap_or_else(|| {
                panic!("{} missing Project header at {w}x{h}:\n{text}", case.name)
            });
            let title_hdr = find_text_pos(&rendered.buf, "Title").unwrap_or_else(|| {
                panic!("{} missing Title header at {w}x{h}:\n{text}", case.name)
            });
            assert_eq!(proj_hdr.y, title_hdr.y);
            assert!(proj_hdr.x < title_hdr.x);
            let title_pos = find_text_pos(&rendered.buf, "Fix auth check")
                .unwrap_or_else(|| panic!("{} hid title at {w}x{h}:\n{text}", case.name));
            let branch_pos = find_text_pos(&rendered.buf, "feat/auth")
                .unwrap_or_else(|| panic!("{} hid branch at {w}x{h}:\n{text}", case.name));
            assert_eq!(title_pos.y, branch_pos.y);

            let mut row_project = String::new();
            for x in proj_hdr.x..title_hdr.x {
                if let Some(cell) = rendered.buf.cell((x, title_pos.y)) {
                    row_project.push_str(cell.symbol());
                }
            }
            let row_project = row_project.trim();
            if case.expect_truncated {
                assert!(
                    row_project.starts_with(case.expected_snippet) && row_project.ends_with("..."),
                    "{} expected truncated '{}' in project cell '{}', at {w}x{h}:\n{text}",
                    case.name,
                    case.expected_snippet,
                    row_project
                );
            } else {
                assert_eq!(
                    row_project, case.expected_snippet,
                    "{} project cell mismatch at {w}x{h}:\n{text}",
                    case.name
                );
            }
        }
    }
}

#[test]
fn phases_render_four_stages_and_surface_failed_audit_error() {
    let mut state = sample_detail_state();
    if let Some(detail) = state.detail.as_mut() {
        detail.selected_phase_node_index = 1;
    }
    let text = buffer_text(&render_frame(&state, 160, 45).buf);
    assert!(text.contains("Planner"));
    assert!(text.contains("Specialists"));
    assert!(text.contains("Deduplicator"));
    assert!(text.contains("Verifiers"));
    assert!(text.contains("7s"));
    assert!(text.contains("skills:code-security,rust-c-rules"));
    assert!(text.contains(SPINNER_FRAMES[0]));
    for removed in ["effort:", "[legacy]", "[cycle]", "┏", "┓", "┗", "┛"] {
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
    let failed_text = buffer_text(&render_frame(&failed, 120, 24).buf);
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
    let rendered = render_frame(&state, 140, 40);
    let text = buffer_text(&rendered.buf);
    assert!(rendered.layout.findings_detail_max_scroll.is_some());
    for expected in [
        "All:2",
        "correctness-security:2",
        "Missing empty token guard",
        "Duplicate token warning",
        "HIGH (was CRIT)",
        "VERIFIED",
        "Root Cause",
        "── ▍ Trigger ─",
        "── ▍ Suggested Fix ─",
        "── ▍ Verifier Note ─",
        "crates/ktui/src/auth/token.rs:2-3 (check)",
        "S:Send Queue",
        "d:Dismiss",
    ] {
        assert!(text.contains(expected), "missing '{expected}':\n{text}");
    }

    let top_detail = render_frame(&state, 140, 20);
    assert!(
        top_detail
            .layout
            .findings_detail_max_scroll
            .is_some_and(|m| m > 0)
    );
    if let Some(detail) = state.detail.as_mut() {
        detail.detail_scroll = usize::MAX;
    }
    let scrolled_detail = buffer_text(&render_frame(&state, 140, 20).buf);
    assert!(
        scrolled_detail.contains("── ▍ Verifier Note ─"),
        "missing Verifier Note when scrolled:\n{scrolled_detail}"
    );
    assert!(!scrolled_detail.contains("Dispute Proof"));
    assert!(scrolled_detail.contains("[100%]"));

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
    let top = render_frame(&state, 100, 20);
    let top_text = buffer_text(&top.buf);
    assert!(top.layout.overview_max_scroll.is_some_and(|m| m > 0));
    assert!(top_text.contains("Added unit tests"));
    assert!(top_text.contains("[0%]"));
    assert!(!top_text.contains("Design Doc"));
    assert!(!top_text.contains("Wheel"));

    if let Some(detail) = state.detail.as_mut() {
        detail.overview_scroll = usize::MAX;
    }
    let ov_text = buffer_text(&render_frame(&state, 100, 20).buf);
    assert!(ov_text.contains("OVERVIEW_ROW_29"));
    assert!(ov_text.contains("[100%]"));
}

#[test]
fn modals_and_escape_sanitization_render_cleanly() {
    let mut state = sample_detail_state();
    let cases = [
        ("help", ModalState::Help { scroll: 0 }, "Keybindings"),
        (
            "send queue",
            ModalState::ConfirmSendQueue(Box::new(ConfirmSendQueueModal {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![1, 2],
                unverified_count: 1,
            })),
            "Send 2 finding(s) to the agent?",
        ),
        (
            "dismiss finding",
            ModalState::ConfirmDismissFinding(Box::new(ConfirmDismissFindingModal {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_id: 11,
                finding_title: "Missing empty token guard".to_string(),
            })),
            "Dismiss finding #11?",
        ),
    ];
    for (name, modal, expected) in cases {
        state.modal = Some(modal);
        let text = buffer_text(&render_frame(&state, 90, 24).buf);
        assert!(
            text.contains(expected),
            "modal '{name}' missing '{expected}':\n{text}"
        );
        if name == "help" {
            assert!(!text.contains("Archive"));
            assert!(!text.contains("D: Del"));
            assert!(!text.contains("Design doc"));
            assert!(!text.contains("Wheel"));
        }
    }

    // Strip untrusted ANSI and OSC escape sequences before rendering.
    state.modal = None;
    if let Some(detail_state) = state.detail.as_mut() {
        detail_state.select_tab(DetailTab::Overview);
        if let Some(detail) = detail_state.detail.as_mut() {
            detail.review.title = "Title\x1b]7501;state=error\x1b\\Safe\x07".to_string();
            detail.revision.summary_md = "Body\u{9b}31mClean\x07".to_string();
        }
    }
    let clean_text = buffer_text(&render_frame(&state, 100, 24).buf);
    assert!(!clean_text.contains('\x1b'));
    assert!(!clean_text.contains('\x07'));
    assert!(!clean_text.contains('\u{9b}'));
    assert!(clean_text.contains("TitleSafe"));
    assert!(clean_text.contains("BodyClean"));
}

#[test]
fn payload_gate_warnings_render_in_inbox_detail_banner_and_overview() {
    let mut inbox = sample_inbox_state();
    inbox.inbox.status_filter = InboxStatusFilter::All;
    inbox.inbox.reviews[0].has_warnings = true;
    inbox.inbox.reviews[2].has_warnings = true;
    let inbox_text = buffer_text(&render_frame(&inbox, 120, 24).buf);
    assert!(
        inbox_text.contains("WARN"),
        "expected WARN badge in inbox:\n{inbox_text}"
    );
    assert_eq!(
        inbox_text.matches("WARN").count(),
        2,
        "expected WARN badge for both open and approved warned reviews:\n{inbox_text}"
    );

    let mut state = sample_detail_state();
    if let Some(detail) = state.detail.as_mut() {
        detail.warnings = vec![
            "KB sync skipped: payload 1.62 MiB exceeds 1.50 MiB gate.\x1b[31m".to_string(),
            "Workflow state (1.62 MiB) approaches the 2.00 MiB Temporal limit.".to_string(),
        ];
    }

    // Persistent banner renders on Graph tab with (+1 more in 3:Overview) and stripped ANSI escapes.
    let graph_text = buffer_text(&render_frame(&state, 120, 24).buf);
    assert!(!graph_text.contains('\x1b'));
    assert!(
        graph_text.contains("WARN: KB sync skipped: payload 1.62 MiB exceeds 1.50 MiB gate."),
        "missing warning banner on Graph tab:\n{graph_text}"
    );
    assert!(
        graph_text.contains("(+1 more in 3:Overview)"),
        "missing multi-warning suffix:\n{graph_text}"
    );

    // Narrow 30-col terminal drops suffix so warning text remains visible.
    let narrow_graph = buffer_text(&render_frame(&state, 30, 16).buf);
    assert!(
        narrow_graph.contains("WARN: KB sync skipped"),
        "narrow warning banner must preserve warning text:\n{narrow_graph}"
    );
    assert!(!narrow_graph.contains("3:Overview"));

    // Overview renders the full Warnings section above Revision Summary.
    if let Some(detail) = state.detail.as_mut() {
        detail.select_tab(DetailTab::Overview);
    }
    let overview_text = buffer_text(&render_frame(&state, 120, 24).buf);
    assert!(overview_text.contains("Warnings"));
    assert!(overview_text.contains("KB sync skipped: payload 1.62 MiB exceeds 1.50 MiB gate."));
    assert!(
        overview_text.contains("Workflow state (1.62 MiB) approaches the 2.00 MiB Temporal limit.")
    );
}

#[test]
fn phone_viewports_render_readable_inbox_phases_findings_and_modals() {
    let mut inbox = sample_inbox_state();
    inbox.inbox.reviews[0].has_warnings = true;
    let inbox_text = buffer_text(&render_frame(&inbox, 36, 18).buf);
    for expected in [
        "Act",
        "Appr",
        "All",
        "Add auth token check",
        "krakozhia",
        "WARN",
    ] {
        assert!(
            inbox_text.contains(expected),
            "phone inbox missing '{expected}':\n{inbox_text}"
        );
    }

    let mut phases = sample_detail_state();
    if let Some(detail) = phases.detail.as_mut() {
        detail.selected_phase_node_index = 1;
    }
    let phases_text = buffer_text(&render_frame(&phases, 36, 18).buf);
    for expected in [
        "1:Phases",
        "2:Find",
        "3:Info",
        "Planner",
        "Specialists",
        "Deduplicator",
        "Verifiers",
        "Security",
        "skills:code-security,rust-c-rules",
    ] {
        assert!(
            phases_text.contains(expected),
            "phone phases missing '{expected}':\n{phases_text}"
        );
    }
    for box_corner in ['┏', '┓', '┗', '┛'] {
        assert!(
            !phases_text.contains(box_corner),
            "unexpected box corner '{box_corner}':\n{phases_text}"
        );
    }

    let mut findings = sample_detail_state();
    if let Some(detail) = findings.detail.as_mut() {
        detail.select_tab(DetailTab::Findings);
    }
    let list_rendered = render_frame(&findings, 36, 18);
    let list_text = buffer_text(&list_rendered.buf);
    assert!(list_rendered.layout.findings_single_pane);
    assert_eq!(list_rendered.layout.findings_detail_max_scroll, None);
    for expected in ["HVF", "Missing empty token guard", "[h:"] {
        assert!(
            list_text.contains(expected),
            "phone findings list missing '{expected}':\n{list_text}"
        );
    }

    if let Some(detail) = findings.detail.as_mut() {
        detail.findings_pane = FindingsPane::Detail;
    }
    let detail_rendered = render_frame(&findings, 36, 18);
    let detail_text = buffer_text(&detail_rendered.buf);
    assert!(detail_rendered.layout.findings_single_pane);
    assert!(detail_rendered.layout.findings_detail_max_scroll.is_some());
    for expected in ["HIGH (was CRIT)", "Esc:List"] {
        assert!(
            detail_text.contains(expected),
            "phone findings detail missing '{expected}':\n{detail_text}"
        );
    }

    let mut help = sample_detail_state();
    help.modal = Some(ModalState::Help { scroll: 0 });
    let help_top = render_frame(&help, 36, 18);
    assert!(help_top.layout.help_max_scroll.is_some_and(|m| m > 0));
    help.modal = Some(ModalState::Help { scroll: usize::MAX });
    let help_bottom_text = buffer_text(&render_frame(&help, 36, 18).buf);
    assert!(
        help_bottom_text.contains("Esc: Close"),
        "scrolled help missing 'Esc: Close':\n{help_bottom_text}"
    );

    let mut search = sample_inbox_state();
    search.modal = Some(ModalState::Search {
        query: "auth".to_string(),
    });
    let search_text = buffer_text(&render_frame(&search, 36, 15).buf);
    for expected in ["/auth_", "[Enter", "[Esc"] {
        assert!(
            search_text.contains(expected),
            "phone search modal missing '{expected}':\n{search_text}"
        );
    }
}

#[test]
fn ipad_viewport_renders_table_phases_and_split_findings() {
    let inbox = sample_inbox_state();
    let inbox_text = buffer_text(&render_frame(&inbox, 76, 30).buf);
    for header in ["Project", "Title", "Branch"] {
        assert!(
            inbox_text.contains(header),
            "ipad inbox missing '{header}':\n{inbox_text}"
        );
    }

    let mut detail = sample_detail_state();
    let phases_text = buffer_text(&render_frame(&detail, 76, 30).buf);
    for stage in ["Planner", "Specialists", "Deduplicator", "Verifiers"] {
        assert!(
            phases_text.contains(stage),
            "ipad phases missing '{stage}':\n{phases_text}"
        );
    }

    if let Some(d) = detail.detail.as_mut() {
        d.select_tab(DetailTab::Findings);
    }
    let findings_rendered = render_frame(&detail, 76, 30);
    let findings_text = buffer_text(&findings_rendered.buf);
    assert!(!findings_rendered.layout.findings_single_pane);
    for expected in [
        "[h:",
        "Missing empty token guard",
        "HIGH (was CRIT)",
        "Root Cause",
    ] {
        assert!(
            findings_text.contains(expected),
            "ipad findings missing '{expected}':\n{findings_text}"
        );
    }
}

#[test]
fn tiny_viewport_renders_resize_notice() {
    let state = sample_inbox_state();
    let text_16x6 = buffer_text(&render_frame(&state, 16, 6).buf);
    assert!(
        text_16x6.contains("20x8"),
        "expected resize notice at 16x6:\n{text_16x6}"
    );
    let text_16x1 = buffer_text(&render_frame(&state, 16, 1).buf);
    assert!(
        text_16x1.contains("Too small"),
        "expected compact resize notice at 16x1:\n{text_16x1}"
    );
}

fn assert_default_bg_and_ansi_only(label: &str, buf: &Buffer) {
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let cell = buf.cell((x, y)).expect("cell in bounds");
            assert_eq!(
                cell.bg,
                Color::Reset,
                "{label}: cell ({x},{y}) {:?} has non-default bg {:?}",
                cell.symbol(),
                cell.bg
            );
            assert!(
                !matches!(cell.fg, Color::Rgb(..) | Color::Indexed(..)),
                "{label}: cell ({x},{y}) {:?} uses non-ANSI fg {:?}",
                cell.symbol(),
                cell.fg
            );
        }
    }
}

fn assert_reversed_not_dark_gray_at(label: &str, buf: &Buffer, pos: TextPos, target: &str) {
    let width = target.chars().count() as u16;
    for offset in 0..width {
        let cell = buf.cell((pos.x + offset, pos.y)).expect("target cell");
        assert!(
            cell.modifier.contains(Modifier::REVERSED),
            "{label}: target {target:?} cell ({},{}) {:?} is not REVERSED",
            pos.x + offset,
            pos.y,
            cell.symbol()
        );
        assert_ne!(
            cell.fg,
            Color::DarkGray,
            "{label}: target {target:?} cell ({},{}) {:?} uses reversed DarkGray",
            pos.x + offset,
            pos.y,
            cell.symbol()
        );
    }
}

fn assert_no_reversed_dark_gray(label: &str, buf: &Buffer, row_y: u16, targets: &[&str]) {
    for target in targets {
        let pos = find_text_pos_on_row(buf, row_y, target).unwrap_or_else(|| {
            panic!(
                "{label}: missing target {target:?} on row {row_y}:\n{}",
                buffer_text(buf)
            )
        });
        assert_reversed_not_dark_gray_at(label, buf, pos, target);
    }
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let cell = buf.cell((x, y)).expect("cell in bounds");
            if cell.modifier.contains(Modifier::REVERSED) {
                assert_ne!(
                    cell.fg,
                    Color::DarkGray,
                    "{label}: cell ({x},{y}) {:?} uses reversed DarkGray",
                    cell.symbol()
                );
            }
        }
    }
}

#[test]
fn selected_muted_rows_clear_dark_gray_under_reversed() {
    let mut inbox = sample_inbox_state();
    inbox.inbox.selected_index = 1;
    let inbox_no_audit = render_frame(&inbox, 120, 24).buf;
    let rev2_row = find_text_pos(&inbox_no_audit, "Refactor auth middleware")
        .expect("missing rev_2 row")
        .y;
    let audit_col = find_text_pos(&inbox_no_audit, "Audit")
        .expect("missing Audit header")
        .x;
    let dash_cell = inbox_no_audit
        .cell((audit_col, rev2_row))
        .expect("audit cell");
    assert_eq!(dash_cell.symbol(), "-", "expected '-' in Audit column");
    assert_reversed_not_dark_gray_at(
        "inbox no audit",
        &inbox_no_audit,
        TextPos {
            x: audit_col,
            y: rev2_row,
        },
        "-",
    );
    assert_no_reversed_dark_gray("inbox no audit", &inbox_no_audit, rev2_row, &[]);

    inbox.inbox.reviews[1].audit_summary = Some(ReviewAuditSummary {
        audit_id: "aud_2".to_string(),
        revision: 1,
        status: ReviewAuditStatus::Cancelled,
        ..Default::default()
    });
    let inbox_cancelled = render_frame(&inbox, 120, 24).buf;
    let cancelled_row = find_text_pos(&inbox_cancelled, "Refactor auth middleware")
        .expect("missing cancelled rev_2 row")
        .y;
    assert_no_reversed_dark_gray(
        "inbox cancelled",
        &inbox_cancelled,
        cancelled_row,
        &["CANCEL"],
    );

    let inbox_compact = render_frame(&inbox, 36, 18).buf;
    let compact_line1 = find_text_pos(&inbox_compact, "Refactor auth middleware")
        .expect("missing compact rev_2 row")
        .y;
    assert_no_reversed_dark_gray(
        "inbox compact cancelled",
        &inbox_compact,
        compact_line1 + 1,
        &["CANCEL"],
    );

    let mut phases = sample_detail_state();
    phases
        .detail
        .as_mut()
        .expect("phases detail")
        .selected_phase_node_index = 2;
    let phases_buf = render_frame(&phases, 120, 24).buf;
    let perf_row = find_text_pos(&phases_buf, "Perf")
        .expect("missing skipped Perf row")
        .y;
    assert_no_reversed_dark_gray("phases skipped", &phases_buf, perf_row, &["⊘", "Perf"]);

    phases
        .detail
        .as_mut()
        .expect("phases detail")
        .selected_phase_node_index = 0;
    for (label, w, h, targets) in [
        ("phases planner wide", 120, 24, &["gemini-flash", "7s"][..]),
        ("phases planner medium", 76, 24, &["7s", "gemini-flash"][..]),
        ("phases planner narrow", 36, 18, &["7s"][..]),
    ] {
        let buf = render_frame(&phases, w, h).buf;
        let planner_row = find_text_pos(&buf, "✓ Planner")
            .unwrap_or_else(|| panic!("{label}: missing Planner row:\n{}", buffer_text(&buf)))
            .y;
        assert_no_reversed_dark_gray(label, &buf, planner_row, targets);
    }

    let mut findings = sample_detail_state();
    let detail = findings.detail.as_mut().expect("findings detail");
    detail.select_tab(DetailTab::Findings);
    detail.show_hidden_findings = true;
    detail.selected_finding_index = 1;
    let audit = detail
        .detail
        .as_mut()
        .expect("review detail")
        .latest_audit
        .as_mut()
        .expect("latest audit");
    audit.findings[1].severity = ReviewFindingSeverity::Low;
    audit.findings[1].human_decision = ReviewFindingHumanDecision::Rejected;

    let findings_buf = render_frame(&findings, 140, 24).buf;
    let dup_row = find_text_pos(&findings_buf, "Duplicate token warning [DUP]")
        .expect("missing finding #12 list row")
        .y;
    assert_no_reversed_dark_gray(
        "findings low dismissed",
        &findings_buf,
        dup_row,
        &["LOW", "DISM", "[SKIP]"],
    );

    let findings_compact = render_frame(&findings, 36, 18).buf;
    let compact_dup_row = find_text_pos(&findings_compact, "Duplicate token warning")
        .expect("missing compact finding #12 row")
        .y;
    assert_no_reversed_dark_gray(
        "findings compact low dismissed",
        &findings_compact,
        compact_dup_row,
        &["L×S"],
    );
}

#[test]
fn views_use_terminal_default_background_and_ansi_colors_only() {
    let inbox_active = sample_inbox_state();
    assert_default_bg_and_ansi_only("inbox active", &render_frame(&inbox_active, 120, 24).buf);
    assert_default_bg_and_ansi_only("inbox compact", &render_frame(&inbox_active, 36, 18).buf);

    let mut inbox_all = sample_inbox_state();
    inbox_all.inbox.set_status_filter(InboxStatusFilter::All);
    assert_default_bg_and_ansi_only("inbox all", &render_frame(&inbox_all, 120, 24).buf);

    let phases = sample_detail_state();
    assert_default_bg_and_ansi_only("detail phases", &render_frame(&phases, 140, 40).buf);

    let mut findings = sample_detail_state();
    if let Some(detail) = findings.detail.as_mut() {
        detail.select_tab(DetailTab::Findings);
        detail.findings_pane = FindingsPane::Detail;
        detail.show_hidden_findings = true;
    }
    assert_default_bg_and_ansi_only("detail findings", &render_frame(&findings, 140, 40).buf);

    let mut overview = sample_detail_state();
    if let Some(detail) = overview.detail.as_mut() {
        detail.select_tab(DetailTab::Overview);
    }
    assert_default_bg_and_ansi_only("detail overview", &render_frame(&overview, 120, 24).buf);

    let modals = [
        ("modal help", ModalState::Help { scroll: 0 }),
        (
            "modal search",
            ModalState::Search {
                query: "auth".to_string(),
            },
        ),
        (
            "modal send queue",
            ModalState::ConfirmSendQueue(Box::new(ConfirmSendQueueModal {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![1, 2],
                unverified_count: 1,
            })),
        ),
        (
            "modal dismiss finding",
            ModalState::ConfirmDismissFinding(Box::new(ConfirmDismissFindingModal {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_id: 11,
                finding_title: "Missing empty token guard".to_string(),
            })),
        ),
    ];
    for (label, modal) in modals {
        let mut state = sample_detail_state();
        state.modal = Some(modal);
        assert_default_bg_and_ansi_only(label, &render_frame(&state, 90, 24).buf);
    }

    assert_default_bg_and_ansi_only("tiny notice", &render_frame(&inbox_active, 16, 6).buf);
}
