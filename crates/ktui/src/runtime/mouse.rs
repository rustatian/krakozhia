use std::time::{Duration, Instant};

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ktui::state::{
    AppState, DetailTab, FindingsPane, ModalState, Route, build_review_graph_layout,
};
use ktui::ui::UiLayout;
use ktui::ui::graph::flattened_nodes;
use ktui::ui::layout::{FindingsPillAction, rect_contains};

use super::RuntimeEffect;
use super::keys::{
    activate_selected_graph_node, open_selected_inbox_review, return_to_inbox, switch_inbox_tab,
};

pub(super) const MOUSE_SCROLL_LINES: usize = 3;
pub(super) const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClickTarget {
    InboxReview(String),
    GraphNode(String),
}

struct PendingClick {
    target: ClickTarget,
    at: Instant,
}

/// Tracks the last left-click target so double-clicks match stable entity IDs.
#[derive(Default)]
pub(super) struct ClickTracker {
    last: Option<PendingClick>,
}

impl ClickTracker {
    /// Returns true when `target` matches the previous click within `DOUBLE_CLICK_WINDOW`.
    fn register(&mut self, target: ClickTarget, now: Instant) -> bool {
        if let Some(prev) = self.last.as_ref()
            && prev.target == target
            && now.saturating_duration_since(prev.at) <= DOUBLE_CLICK_WINDOW
        {
            self.last = None;
            return true;
        }
        self.last = Some(PendingClick { target, at: now });
        false
    }

    /// Clears pending double-click state.
    pub(super) fn clear(&mut self) {
        self.last = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollDirection {
    Up,
    Down,
}

fn scroll_offset(current: usize, dir: ScrollDirection, max_scroll: usize) -> usize {
    match dir {
        ScrollDirection::Up => current.saturating_sub(MOUSE_SCROLL_LINES),
        ScrollDirection::Down => current.saturating_add(MOUSE_SCROLL_LINES).min(max_scroll),
    }
}

fn step_index(current: usize, dir: ScrollDirection, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    match dir {
        ScrollDirection::Up => current.saturating_sub(1),
        ScrollDirection::Down => current.saturating_add(1).min(len - 1),
    }
}

/// Routes left-clicks and scroll-wheel events against the latest rendered `UiLayout`.
pub(super) fn handle_mouse_event(
    state: &mut AppState,
    layout: &UiLayout,
    clicks: &mut ClickTracker,
    mouse: MouseEvent,
    now: Instant,
) -> Vec<RuntimeEffect> {
    let mut effects = Vec::new();
    let dir = match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => None,
        MouseEventKind::ScrollUp => Some(ScrollDirection::Up),
        MouseEventKind::ScrollDown => Some(ScrollDirection::Down),
        _ => return effects,
    };

    if state.modal.is_some() {
        handle_modal_mouse(state, layout, clicks, mouse.column, mouse.row, dir);
        return effects;
    }

    match &state.route {
        Route::Inbox => handle_inbox_mouse(
            state,
            layout,
            clicks,
            mouse.column,
            mouse.row,
            dir,
            now,
            &mut effects,
        ),
        Route::Detail { .. } => handle_detail_mouse(
            state,
            layout,
            clicks,
            mouse.column,
            mouse.row,
            dir,
            now,
            &mut effects,
        ),
    }
    effects
}

fn handle_modal_mouse(
    state: &mut AppState,
    layout: &UiLayout,
    clicks: &mut ClickTracker,
    col: u16,
    row: u16,
    scroll_dir: Option<ScrollDirection>,
) {
    match state.modal.as_mut() {
        Some(ModalState::DesignDoc { scroll }) => {
            if let Some(dir) = scroll_dir {
                if let Some(region) = layout.modal.design_doc
                    && rect_contains(region.area, col, row)
                {
                    *scroll = scroll_offset(*scroll, dir, region.max_scroll);
                }
            } else {
                clicks.clear();
            }
        }
        Some(_) if scroll_dir.is_none() => {
            clicks.clear();
        }
        Some(_) | None => {}
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "inbox mouse routing passes event coordinates, hit map, and double-click tracker"
)]
fn handle_inbox_mouse(
    state: &mut AppState,
    layout: &UiLayout,
    clicks: &mut ClickTracker,
    col: u16,
    row: u16,
    scroll_dir: Option<ScrollDirection>,
    now: Instant,
    effects: &mut Vec<RuntimeEffect>,
) {
    if let Some(dir) = scroll_dir {
        if let Some(list) = layout.inbox.reviews_list
            && rect_contains(list.area, col, row)
        {
            let len = state.inbox.filtered_reviews().len();
            state.inbox.selected_index = step_index(state.inbox.selected_index, dir, len);
        } else if let Some(activity) = layout.inbox.activity
            && rect_contains(activity.area, col, row)
        {
            state.inbox.activity_scroll =
                scroll_offset(state.inbox.activity_scroll, dir, activity.max_scroll);
        }
        return;
    }

    if let Some(hit) = layout
        .inbox
        .status_tabs
        .iter()
        .find(|hit| rect_contains(hit.area, col, row))
    {
        clicks.clear();
        switch_inbox_tab(state, hit.filter, effects);
        return;
    }

    if let Some(list) = layout.inbox.reviews_list
        && let Some(idx) = list.item_at(col, row)
    {
        state.inbox.selected_index = idx;
        let review_id = state
            .inbox
            .filtered_reviews()
            .get(idx)
            .map(|summary| summary.review.id.clone());
        if let Some(id) = review_id
            && clicks.register(ClickTarget::InboxReview(id), now)
        {
            open_selected_inbox_review(state, effects);
        }
        return;
    }

    clicks.clear();
}

#[expect(
    clippy::too_many_arguments,
    reason = "detail mouse routing passes event coordinates, hit map, and double-click tracker"
)]
fn handle_detail_mouse(
    state: &mut AppState,
    layout: &UiLayout,
    clicks: &mut ClickTracker,
    col: u16,
    row: u16,
    scroll_dir: Option<ScrollDirection>,
    now: Instant,
    effects: &mut Vec<RuntimeEffect>,
) {
    if scroll_dir.is_none() {
        if let Some(back_rect) = layout.detail_header.back_to_inbox
            && rect_contains(back_rect, col, row)
        {
            clicks.clear();
            return_to_inbox(state, effects);
            return;
        }
        if let Some(hit) = layout
            .detail_header
            .tabs
            .iter()
            .find(|hit| rect_contains(hit.area, col, row))
        {
            clicks.clear();
            if let Some(detail_state) = state.detail.as_mut() {
                detail_state.select_tab(hit.tab);
            }
            return;
        }
    }

    let tab = state
        .detail
        .as_ref()
        .map_or(DetailTab::Graph, |d| d.active_tab);
    match tab {
        DetailTab::Findings => handle_findings_mouse(state, layout, clicks, col, row, scroll_dir),
        DetailTab::Graph => handle_graph_mouse(state, layout, clicks, col, row, scroll_dir, now),
        DetailTab::Overview => {
            if let Some(dir) = scroll_dir {
                if let Some(region) = layout.overview
                    && rect_contains(region.area, col, row)
                    && let Some(detail_state) = state.detail.as_mut()
                {
                    detail_state.overview_scroll =
                        scroll_offset(detail_state.overview_scroll, dir, region.max_scroll);
                }
            } else {
                clicks.clear();
            }
        }
    }
}

fn handle_findings_mouse(
    state: &mut AppState,
    layout: &UiLayout,
    clicks: &mut ClickTracker,
    col: u16,
    row: u16,
    scroll_dir: Option<ScrollDirection>,
) {
    if let Some(dir) = scroll_dir {
        let Some(detail_state) = state.detail.as_mut() else {
            return;
        };
        if let Some(detail) = layout.findings.detail
            && rect_contains(detail.area, col, row)
        {
            detail_state.detail_scroll =
                scroll_offset(detail_state.detail_scroll, dir, detail.max_scroll);
        } else if let Some(list) = layout.findings.list
            && rect_contains(list.area, col, row)
        {
            let list_len = detail_state.visible_findings_iter().count();
            let next = step_index(detail_state.selected_finding_index, dir, list_len);
            if next != detail_state.selected_finding_index {
                detail_state.selected_finding_index = next;
                detail_state.detail_scroll = 0;
            }
        }
        return;
    }

    clicks.clear();
    let Some(detail_state) = state.detail.as_mut() else {
        return;
    };

    if let Some(pill) = layout
        .findings
        .pills
        .iter()
        .find(|pill| rect_contains(pill.area, col, row))
    {
        match &pill.action {
            FindingsPillAction::ClearNodeFilter => {
                detail_state.findings_node_filter = None;
            }
            FindingsPillAction::SelectNode(key) => {
                if detail_state.findings_node_filter.as_deref() == Some(key.as_str()) {
                    detail_state.findings_node_filter = None;
                } else {
                    detail_state.findings_node_filter = Some(key.clone());
                }
            }
            FindingsPillAction::ToggleHidden => {
                detail_state.show_hidden_findings = !detail_state.show_hidden_findings;
            }
        }
        detail_state.selected_finding_index = 0;
        detail_state.detail_scroll = 0;
        return;
    }

    if let Some(list) = layout.findings.list
        && rect_contains(list.area, col, row)
    {
        detail_state.findings_pane = FindingsPane::List;
        if let Some(idx) = list.item_at(col, row)
            && idx != detail_state.selected_finding_index
        {
            detail_state.selected_finding_index = idx;
            detail_state.detail_scroll = 0;
        }
        return;
    }

    if let Some(detail) = layout.findings.detail
        && rect_contains(detail.area, col, row)
    {
        detail_state.findings_pane = FindingsPane::Detail;
    }
}

fn handle_graph_mouse(
    state: &mut AppState,
    layout: &UiLayout,
    clicks: &mut ClickTracker,
    col: u16,
    row: u16,
    scroll_dir: Option<ScrollDirection>,
    now: Instant,
) {
    if scroll_dir.is_some() {
        return;
    }
    let Some(hit) = layout
        .graph
        .nodes
        .iter()
        .find(|node| rect_contains(node.area, col, row))
    else {
        clicks.clear();
        return;
    };

    let node_key = {
        let Some(detail_state) = state.detail.as_mut() else {
            clicks.clear();
            return;
        };
        detail_state.selected_graph_node_index = hit.node_index;
        detail_state
            .detail
            .as_ref()
            .and_then(|d| d.latest_audit.as_ref())
            .and_then(|audit| {
                let graph = build_review_graph_layout(audit);
                flattened_nodes(&graph)
                    .get(hit.node_index)
                    .map(|node| node.node_key.clone())
            })
    };

    if let Some(key) = node_key
        && clicks.register(ClickTarget::GraphNode(key), now)
    {
        activate_selected_graph_node(state);
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use crossterm::event::KeyModifiers;
    use krakozhia_protocol::audit::{
        ReviewAudit, ReviewAuditDetailResponse, ReviewAuditGraphEdge, ReviewAuditMode,
        ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus,
    };
    use krakozhia_protocol::events::WorkspaceActivityItem;
    use krakozhia_protocol::finding::{
        ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision, ReviewFindingLikelihood,
        ReviewFindingSeverity, ReviewFindingSide, ReviewFindingTriageStatus,
    };
    use krakozhia_protocol::review::{
        Review, ReviewDetail, ReviewRevision, ReviewRevisionInfo, ReviewStatus, ReviewSummary,
        RevisionStatus, SnapshotOrigin,
    };
    use ktui::state::{DetailState, InboxStatusFilter};
    use ktui::ui::render;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    fn ts(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).expect("ts")
    }

    fn make_review(id: &str, title: &str, current_revision: i32, updated: i64) -> Review {
        Review {
            id: id.to_string(),
            project: "krakozhia".to_string(),
            repo_full_name: String::new(),
            title: title.to_string(),
            branch: String::new(),
            base_ref: String::new(),
            base_sha: String::new(),
            design_doc_md: String::new(),
            status: ReviewStatus::Open,
            current_revision,
            created_at: ts(updated),
            updated_at: ts(updated),
        }
    }

    fn make_summary(id: &str, title: &str, updated: i64) -> ReviewSummary {
        ReviewSummary {
            url: String::new(),
            review: make_review(id, title, 1, updated),
            file_count: 0,
            added_lines: 0,
            deleted_lines: 0,
            latest_revision_status: RevisionStatus::Ready,
            audit_summary: None,
        }
    }

    fn make_run(
        id: i64,
        node_key: &str,
        node_kind: ReviewAuditNodeKind,
        status: ReviewAuditRunStatus,
    ) -> ReviewAuditRun {
        ReviewAuditRun {
            id,
            audit_id: "aud_1".to_string(),
            reviewer: node_key.to_string(),
            node_key: node_key.to_string(),
            node_kind,
            label: node_key.to_string(),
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
            updated_at: ts(100),
        }
    }

    fn make_finding(
        id: i64,
        node_key: &str,
        title: &str,
        body_md: String,
        triage_status: ReviewFindingTriageStatus,
    ) -> ReviewFinding {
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
            severity: ReviewFindingSeverity::Medium,
            likelihood: ReviewFindingLikelihood::Medium,
            category: ReviewFindingCategory::Other,
            file_path: String::new(),
            side: ReviewFindingSide::After,
            start_line: 0,
            end_line: 0,
            code_snippet: String::new(),
            title: title.to_string(),
            body_md,
            trigger_md: String::new(),
            suggested_fix_md: String::new(),
            references: Vec::new(),
            triage_status,
            main_agent_note: String::new(),
            human_decision: ReviewFindingHumanDecision::Pending,
            fixed_in_revision: 0,
            created_at: ts(100),
            updated_at: ts(100),
        }
    }

    fn left_click(col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn wheel(kind: MouseEventKind, col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn render_layout(state: &AppState, width: u16, height: u16) -> UiLayout {
        let mut layout = UiLayout::default();
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| {
                layout = render(frame, state);
            })
            .expect("draw");
        layout
    }

    fn sample_inbox_state() -> AppState {
        let mut state = AppState::new();
        state.inbox.has_snapshot = true;
        state.inbox.reviews = (0..5)
            .map(|i| make_summary(&format!("rev_{i}"), &format!("Review {i}"), 100 - i as i64))
            .collect();
        state
    }

    fn sample_detail_state(tab: DetailTab) -> AppState {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = DetailState::new("rev_1");
        detail.select_tab(tab);
        let long_body = (0..30)
            .map(|i| format!("Line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut review = make_review("rev_1", "Mouse test", 2, 100);
        review.design_doc_md = (0..40)
            .map(|i| format!("Doc line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        detail.apply_detail(ReviewDetail {
            url: String::new(),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online: false,
            review,
            revisions: vec![
                ReviewRevisionInfo {
                    revision: 1,
                    head_sha: "aaaa1111".to_string(),
                    step_summary_md: String::new(),
                    status: RevisionStatus::Ready,
                    source_agent: String::new(),
                    created_at: ts(100),
                },
                ReviewRevisionInfo {
                    revision: 2,
                    head_sha: "bbbb2222".to_string(),
                    step_summary_md: String::new(),
                    status: RevisionStatus::Ready,
                    source_agent: String::new(),
                    created_at: ts(100),
                },
            ],
            revision: ReviewRevision {
                review_id: "rev_1".to_string(),
                revision: 2,
                base_sha: String::new(),
                head_sha: String::new(),
                summary_md: String::new(),
                step_summary_md: String::new(),
                impact_md: String::new(),
                tests: Vec::new(),
                diagram: None,
                diagram_mermaid: String::new(),
                guidance_from_revision: 0,
                snapshot_origin: SnapshotOrigin::Commit,
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(100),
            },
            files: Vec::new(),
            files_meta: Vec::new(),
            latest_audit: Some(ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    mode: ReviewAuditMode::Full,
                    base_revision: 0,
                    reviewer_scope: krakozhia_protocol::audit::ReviewerScope::Both,
                    workflow_id: String::new(),
                    workflow_run_id: String::new(),
                    status: ReviewAuditStatus::AwaitingHuman,
                    triage_summary_md: String::new(),
                    error_message: String::new(),
                    graph_edges: vec![ReviewAuditGraphEdge {
                        from_node: "reviewer:a".to_string(),
                        to_node: "gate:lint".to_string(),
                        label: String::new(),
                        style: String::new(),
                    }],
                    created_at: ts(100),
                    updated_at: ts(100),
                },
                runs: vec![
                    make_run(
                        1,
                        "reviewer:a",
                        ReviewAuditNodeKind::Reviewer,
                        ReviewAuditRunStatus::Completed,
                    ),
                    make_run(
                        2,
                        "gate:lint",
                        ReviewAuditNodeKind::Gate,
                        ReviewAuditRunStatus::Queued,
                    ),
                ],
                findings: vec![
                    make_finding(
                        1,
                        "reviewer:a",
                        "First",
                        long_body.clone(),
                        ReviewFindingTriageStatus::Confirmed,
                    ),
                    make_finding(
                        2,
                        "reviewer:b",
                        "Second",
                        long_body,
                        ReviewFindingTriageStatus::Confirmed,
                    ),
                    make_finding(
                        3,
                        "reviewer:a",
                        "Dismissed",
                        String::new(),
                        ReviewFindingTriageStatus::Dismissed,
                    ),
                ],
                workflow_url: String::new(),
            }),
        });
        state.detail = Some(detail);
        state
    }

    #[test]
    fn findings_mouse_focuses_panes_selects_rows_scrolls_and_toggles_pills() {
        for (w, h) in [(80, 24), (160, 45)] {
            let mut state = sample_detail_state(DetailTab::Findings);
            let mut clicks = ClickTracker::default();
            let now = Instant::now();
            let layout = render_layout(&state, w, h);

            let detail_rect = layout.findings.detail.expect("detail region").area;
            let list_region = layout.findings.list.expect("list region");

            // Click detail pane focuses Detail without changing selection.
            let _ = handle_mouse_event(
                &mut state,
                &layout,
                &mut clicks,
                left_click(detail_rect.x + 1, detail_rect.y + 1),
                now,
            );
            assert_eq!(
                state.detail.as_ref().map(|d| d.findings_pane),
                Some(FindingsPane::Detail),
                "size {w}x{h}"
            );

            // Wheel on detail scrolls down clamped to max_scroll, then up immediately.
            let max_scroll = layout.findings.detail.expect("detail").max_scroll;
            for _ in 0..40 {
                let _ = handle_mouse_event(
                    &mut state,
                    &layout,
                    &mut clicks,
                    wheel(
                        MouseEventKind::ScrollDown,
                        detail_rect.x + 1,
                        detail_rect.y + 1,
                    ),
                    now,
                );
            }
            assert_eq!(
                state.detail.as_ref().map(|d| d.detail_scroll),
                Some(max_scroll),
                "size {w}x{h}"
            );
            let _ = handle_mouse_event(
                &mut state,
                &layout,
                &mut clicks,
                wheel(
                    MouseEventKind::ScrollUp,
                    detail_rect.x + 1,
                    detail_rect.y + 1,
                ),
                now,
            );
            assert_eq!(
                state.detail.as_ref().map(|d| d.detail_scroll),
                Some(max_scroll.saturating_sub(MOUSE_SCROLL_LINES)),
                "size {w}x{h}"
            );

            // Wheel over list steps selection without changing pane focus.
            let _ = handle_mouse_event(
                &mut state,
                &layout,
                &mut clicks,
                wheel(
                    MouseEventKind::ScrollDown,
                    list_region.rows_area.x,
                    list_region.rows_area.y,
                ),
                now,
            );
            let d = state.detail.as_ref().expect("detail");
            assert_eq!(d.findings_pane, FindingsPane::Detail, "size {w}x{h}");
            assert_eq!(d.selected_finding_index, 1, "size {w}x{h}");
            assert_eq!(d.detail_scroll, 0, "size {w}x{h}");

            // Click row 0 in list focuses List and selects row 0.
            let _ = handle_mouse_event(
                &mut state,
                &layout,
                &mut clicks,
                left_click(list_region.rows_area.x, list_region.rows_area.y),
                now,
            );
            let d = state.detail.as_ref().expect("detail");
            assert_eq!(d.findings_pane, FindingsPane::List, "size {w}x{h}");
            assert_eq!(d.selected_finding_index, 0, "size {w}x{h}");

            // Node pill selects and toggles off.
            let node_pill = layout
                .findings
                .pills
                .iter()
                .find(|p| p.action == FindingsPillAction::SelectNode("reviewer:a".to_string()))
                .expect("reviewer:a pill");
            let _ = handle_mouse_event(
                &mut state,
                &layout,
                &mut clicks,
                left_click(node_pill.area.x, node_pill.area.y),
                now,
            );
            assert_eq!(
                state
                    .detail
                    .as_ref()
                    .and_then(|d| d.findings_node_filter.as_deref()),
                Some("reviewer:a"),
                "size {w}x{h}"
            );
            let _ = handle_mouse_event(
                &mut state,
                &layout,
                &mut clicks,
                left_click(node_pill.area.x, node_pill.area.y),
                now,
            );
            assert!(
                state
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.findings_node_filter.is_none()),
                "size {w}x{h}"
            );

            // Hidden pill toggles show_hidden_findings.
            let hidden_pill = layout
                .findings
                .pills
                .iter()
                .find(|p| p.action == FindingsPillAction::ToggleHidden)
                .expect("hidden pill");
            let _ = handle_mouse_event(
                &mut state,
                &layout,
                &mut clicks,
                left_click(hidden_pill.area.x, hidden_pill.area.y),
                now,
            );
            assert!(
                state
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.show_hidden_findings),
                "size {w}x{h}"
            );

            // Clear pill resets node filter.
            if let Some(d) = state.detail.as_mut() {
                d.findings_node_filter = Some("reviewer:b".to_string());
            }
            let layout2 = render_layout(&state, w, h);
            let clear_pill = layout2
                .findings
                .pills
                .iter()
                .rfind(|p| p.action == FindingsPillAction::ClearNodeFilter)
                .expect("clear pill");
            let _ = handle_mouse_event(
                &mut state,
                &layout2,
                &mut clicks,
                left_click(clear_pill.area.x, clear_pill.area.y),
                now,
            );
            assert!(
                state
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.findings_node_filter.is_none()),
                "size {w}x{h}"
            );
        }
    }

    #[test]
    fn detail_header_clicks_switch_tabs_and_return_to_inbox() {
        let mut state = sample_detail_state(DetailTab::Graph);
        state.inbox.has_snapshot = true;
        state.inbox.reviews = (0..3)
            .map(|i| make_summary(&format!("rev_{i}"), &format!("Review {i}"), 100 - i as i64))
            .collect();
        assert_eq!(
            state.inbox.selected_review().map(|r| r.review.id.as_str()),
            Some("rev_0")
        );
        let mut clicks = ClickTracker::default();
        let now = Instant::now();
        let layout = render_layout(&state, 100, 30);

        for target in [DetailTab::Findings, DetailTab::Overview, DetailTab::Graph] {
            let tab_hit = layout
                .detail_header
                .tabs
                .iter()
                .find(|t| t.tab == target)
                .expect("tab hit");
            let _ = handle_mouse_event(
                &mut state,
                &layout,
                &mut clicks,
                left_click(tab_hit.area.x, tab_hit.area.y),
                now,
            );
            assert_eq!(state.detail.as_ref().map(|d| d.active_tab), Some(target));
        }

        let back = layout.detail_header.back_to_inbox.expect("back arrow hit");
        let effects = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(back.x, back.y),
            now,
        );
        assert_eq!(state.route, Route::Inbox);
        assert!(state.detail.is_none());
        assert_eq!(effects, vec![RuntimeEffect::BackToInbox]);
        assert_eq!(
            state.inbox.selected_review().map(|r| r.review.id.as_str()),
            Some("rev_1")
        );
    }

    #[test]
    fn inbox_mouse_switches_tabs_scrolls_and_double_clicks_by_entity_id() {
        let mut state = sample_inbox_state();
        let mut clicks = ClickTracker::default();
        let t0 = Instant::now();
        let layout = render_layout(&state, 100, 30);

        let open_tab = layout
            .inbox
            .status_tabs
            .iter()
            .find(|t| t.filter == InboxStatusFilter::Open)
            .expect("open tab");
        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(open_tab.area.x, open_tab.area.y),
            t0,
        );
        assert_eq!(state.inbox.status_filter, InboxStatusFilter::Open);

        let list = layout.inbox.reviews_list.expect("reviews list");
        let row0_x = list.rows_area.x;
        let row0_y = list.rows_area.y;

        // Wheel down moves selection.
        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            wheel(MouseEventKind::ScrollDown, row0_x, row0_y),
            t0,
        );
        assert_eq!(state.inbox.selected_index, 1);

        // Single click selects row 0.
        let fx1 = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(row0_x, row0_y),
            t0,
        );
        assert!(fx1.is_empty());
        assert_eq!(state.inbox.selected_index, 0);

        // Expired second click (>400ms) does NOT open.
        let t1 = t0 + DOUBLE_CLICK_WINDOW + Duration::from_millis(1);
        let fx2 = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(row0_x, row0_y),
            t1,
        );
        assert!(fx2.is_empty());

        // Different review shifted into row 0 does NOT open.
        state
            .inbox
            .reviews
            .insert(0, make_summary("rev_new", "Newest", 999));
        let t2 = t1 + Duration::from_millis(100);
        let fx3 = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(row0_x, row0_y),
            t2,
        );
        assert!(fx3.is_empty());

        // Matching click within 400ms opens rev_new.
        let t3 = t2 + Duration::from_millis(100);
        let fx4 = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(row0_x, row0_y),
            t3,
        );
        assert_eq!(
            fx4,
            vec![RuntimeEffect::OpenDetail {
                review_id: "rev_new".to_string()
            }]
        );

        // Third rapid click does NOT fire again.
        state.route = Route::Inbox;
        let t4 = t3 + Duration::from_millis(50);
        let fx5 = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(row0_x, row0_y),
            t4,
        );
        assert!(fx5.is_empty());
    }

    #[test]
    fn inbox_activity_wheel_scrolls_without_changing_selected_review() {
        let mut state = sample_inbox_state();
        state.inbox.recent_activity = (0..25)
            .map(|i| WorkspaceActivityItem {
                seq: i + 1,
                action: "completed".to_string(),
                detail: format!("audit rev {i}"),
                title: format!("Activity item {i}"),
                ..Default::default()
            })
            .collect();
        let mut clicks = ClickTracker::default();
        let now = Instant::now();
        let layout = render_layout(&state, 140, 30);
        let activity = layout.inbox.activity.expect("activity region");
        assert!(activity.max_scroll > 0);

        for _ in 0..20 {
            let _ = handle_mouse_event(
                &mut state,
                &layout,
                &mut clicks,
                wheel(
                    MouseEventKind::ScrollDown,
                    activity.area.x + 1,
                    activity.area.y + 1,
                ),
                now,
            );
        }
        assert_eq!(state.inbox.activity_scroll, activity.max_scroll);
        assert_eq!(state.inbox.selected_index, 0);

        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            wheel(
                MouseEventKind::ScrollUp,
                activity.area.x + 1,
                activity.area.y + 1,
            ),
            now,
        );
        assert_eq!(
            state.inbox.activity_scroll,
            activity.max_scroll.saturating_sub(MOUSE_SCROLL_LINES)
        );
        assert_eq!(state.inbox.selected_index, 0);
    }

    #[test]
    fn graph_mouse_selects_nodes_and_double_clicks_only_eligible_nodes() {
        let mut state = sample_detail_state(DetailTab::Graph);
        let mut clicks = ClickTracker::default();
        let t0 = Instant::now();
        let layout = render_layout(&state, 120, 32);

        let graph = state
            .detail
            .as_ref()
            .and_then(|d| d.detail.as_ref())
            .and_then(|d| d.latest_audit.as_ref())
            .map(build_review_graph_layout)
            .expect("graph");
        let flat = flattened_nodes(&graph);
        let gate_idx = flat
            .iter()
            .position(|n| n.node_key == "gate:lint")
            .expect("gate index");
        let rev_idx = flat
            .iter()
            .position(|n| n.node_key == "reviewer:a")
            .expect("reviewer index");

        let gate_hit = layout
            .graph
            .nodes
            .iter()
            .find(|n| n.node_index == gate_idx)
            .expect("gate hit");
        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(gate_hit.area.x + 1, gate_hit.area.y + 1),
            t0,
        );
        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(gate_hit.area.x + 1, gate_hit.area.y + 1),
            t0 + Duration::from_millis(100),
        );
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Graph)
        );
        assert!(state.toast.is_some());

        let rev_hit = layout
            .graph
            .nodes
            .iter()
            .find(|n| n.node_index == rev_idx)
            .expect("reviewer hit");
        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(rev_hit.area.x + 1, rev_hit.area.y + 1),
            t0 + Duration::from_millis(200),
        );
        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            left_click(rev_hit.area.x + 1, rev_hit.area.y + 1),
            t0 + Duration::from_millis(300),
        );
        let d = state.detail.as_ref().expect("detail");
        assert_eq!(d.active_tab, DetailTab::Findings);
        assert_eq!(d.findings_node_filter.as_deref(), Some("reviewer:a"));
        assert_eq!(d.findings_pane, FindingsPane::List);
    }

    #[test]
    fn modals_isolate_background_and_handle_clicks_and_scroll() {
        let now = Instant::now();

        // Help modal blocks clicks on detail tabs underneath.
        let mut help_state = sample_detail_state(DetailTab::Findings);
        help_state.modal = Some(ModalState::Help);
        let help_layout = render_layout(&help_state, 100, 30);
        let graph_tab = help_layout
            .detail_header
            .tabs
            .iter()
            .find(|t| t.tab == DetailTab::Graph)
            .expect("graph tab");
        let mut clicks = ClickTracker::default();
        let _ = handle_mouse_event(
            &mut help_state,
            &help_layout,
            &mut clicks,
            left_click(graph_tab.area.x, graph_tab.area.y),
            now,
        );
        assert_eq!(
            help_state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Findings)
        );

        // DesignDoc wheel scrolls.
        let mut doc_state = sample_detail_state(DetailTab::Overview);
        doc_state.modal = Some(ModalState::DesignDoc { scroll: 0 });
        let d_layout = render_layout(&doc_state, 80, 24);
        let d_area = d_layout.modal.design_doc.expect("design doc").area;
        let _ = handle_mouse_event(
            &mut doc_state,
            &d_layout,
            &mut clicks,
            wheel(MouseEventKind::ScrollDown, d_area.x + 1, d_area.y + 1),
            now,
        );
        assert!(matches!(
            doc_state.modal,
            Some(ModalState::DesignDoc {
                scroll: MOUSE_SCROLL_LINES
            })
        ));
    }

    #[test]
    fn overview_mouse_wheel_scrolls_inside_region_and_ignores_outside() {
        let mut state = sample_detail_state(DetailTab::Overview);
        if let Some(detail) = state.detail.as_mut().and_then(|d| d.detail.as_mut()) {
            detail.revision.summary_md = (0..40)
                .map(|i| format!("OVERVIEW_LINE_{i}"))
                .collect::<Vec<_>>()
                .join("\n");
        }
        let layout = render_layout(&state, 100, 24);
        let region = layout.overview.expect("overview scroll region");
        assert!(region.max_scroll > 0);
        let mut clicks = ClickTracker::default();
        let now = Instant::now();

        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            wheel(
                MouseEventKind::ScrollDown,
                region.area.x + 1,
                region.area.y + 1,
            ),
            now,
        );
        assert_eq!(
            state.detail.as_ref().map(|d| d.overview_scroll),
            Some(MOUSE_SCROLL_LINES)
        );

        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            wheel(
                MouseEventKind::ScrollUp,
                region.area.x + 1,
                region.area.y + 1,
            ),
            now,
        );
        assert_eq!(state.detail.as_ref().map(|d| d.overview_scroll), Some(0));

        let _ = handle_mouse_event(
            &mut state,
            &layout,
            &mut clicks,
            wheel(MouseEventKind::ScrollDown, 0, 0),
            now,
        );
        assert_eq!(state.detail.as_ref().map(|d| d.overview_scroll), Some(0));
    }
}
