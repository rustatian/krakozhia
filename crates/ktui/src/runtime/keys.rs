use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use krakozhia_protocol::review::ReviewStatus;
use ktui::state::{
    AppState, ConfirmSendConfirmedModal, DetailState, DetailTab, FindingsPane, FocusPane,
    InboxStatusFilter, ModalState, Route, SendConfirmedBlock, ToastLevel,
    approve_summary_disabled_reason, build_review_graph_layout, is_blocking_audit_status,
    is_review_closed, send_confirmed_block_reason, sorted_confirmed_finding_ids,
};
use ktui::ui::findings::confirmed_send_counts;
use ktui::ui::graph::flattened_nodes;

use super::RuntimeEffect;

const PAGE_STEP: usize = 8;

/// Computes the next list index for movement keys, or `None` for non-movement keys.
fn step_list_index(current: usize, len: usize, key: KeyEvent) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let last = len - 1;
    let next = match key.code {
        KeyCode::Down | KeyCode::Char('j') => current.saturating_add(1).min(last),
        KeyCode::Up | KeyCode::Char('k') => current.saturating_sub(1),
        KeyCode::PageDown => current.saturating_add(PAGE_STEP).min(last),
        KeyCode::PageUp => current.saturating_sub(PAGE_STEP),
        KeyCode::Home => 0,
        KeyCode::End => last,
        _ => return None,
    };
    Some(next)
}

/// Computes the next scroll offset for scroll keys, or `None` for non-scroll keys.
fn step_scroll_offset(current: usize, key: KeyEvent) -> Option<usize> {
    let next = match key.code {
        KeyCode::Down | KeyCode::Char('j') => current.saturating_add(1),
        KeyCode::Up | KeyCode::Char('k') => current.saturating_sub(1),
        KeyCode::PageDown => current.saturating_add(PAGE_STEP),
        KeyCode::PageUp => current.saturating_sub(PAGE_STEP),
        KeyCode::Home | KeyCode::Char('g') => 0,
        KeyCode::End | KeyCode::Char('G') => usize::MAX,
        _ => return None,
    };
    Some(next)
}

pub(super) fn handle_key_event(state: &mut AppState, key: KeyEvent) -> Vec<RuntimeEffect> {
    let mut effects = Vec::new();
    if key.kind == KeyEventKind::Release {
        return effects;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        effects.push(RuntimeEffect::Quit);
        return effects;
    }

    if state.modal.is_some() {
        handle_modal_key(state, key, &mut effects);
        return effects;
    }

    if key.code == KeyCode::Char('q') {
        effects.push(RuntimeEffect::Quit);
        return effects;
    }
    if key.code == KeyCode::Char('?') {
        state.modal = Some(ModalState::Help);
        state.focus = FocusPane::Modal;
        return effects;
    }

    match &state.route {
        Route::Inbox => handle_inbox_key(state, key, &mut effects),
        Route::Detail { .. } => handle_detail_key(state, key, &mut effects),
    }
    effects
}

fn handle_modal_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    let Some(modal) = state.modal.take() else {
        return;
    };
    let close_focus = |s: &mut AppState| {
        s.focus = FocusPane::Main;
    };

    match modal {
        ModalState::Help => match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => close_focus(state),
            _ => state.modal = Some(ModalState::Help),
        },
        ModalState::ConfirmDelete { review_id, title } => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                close_focus(state);
                effects.push(RuntimeEffect::DeleteReview { review_id });
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => close_focus(state),
            _ => state.modal = Some(ModalState::ConfirmDelete { review_id, title }),
        },
        ModalState::Search { mut query } => match key.code {
            KeyCode::Esc => {
                state.inbox.search_query.clear();
                state.inbox.clamp_selection();
                close_focus(state);
            }
            KeyCode::Enter => {
                state.inbox.search_query = query;
                state.inbox.clamp_selection();
                close_focus(state);
            }
            KeyCode::Backspace => {
                query.pop();
                state.inbox.search_query = query.clone();
                state.inbox.clamp_selection();
                state.modal = Some(ModalState::Search { query });
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                query.push(ch);
                state.inbox.search_query = query.clone();
                state.inbox.clamp_selection();
                state.modal = Some(ModalState::Search { query });
            }
            _ => state.modal = Some(ModalState::Search { query }),
        },
        ModalState::ConfirmSendConfirmed(payload) => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                close_focus(state);
                effects.push(RuntimeEffect::SendConfirmed {
                    review_id: payload.review_id,
                    audit_id: payload.audit_id,
                    finding_ids: payload.finding_ids,
                });
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => close_focus(state),
            _ => {
                state.modal = Some(ModalState::ConfirmSendConfirmed(payload));
            }
        },
    }
}

fn switch_inbox_tab(
    state: &mut AppState,
    next: InboxStatusFilter,
    effects: &mut Vec<RuntimeEffect>,
) {
    let changed = state.inbox.status_filter != next;
    state.inbox.set_status_filter(next);
    if changed && next.includes_completed() {
        effects.push(RuntimeEffect::RefreshCompleted);
    }
}

fn open_selected_inbox_review(state: &mut AppState, effects: &mut Vec<RuntimeEffect>) {
    if let Some(summary) = state.inbox.selected_review() {
        let review_id = summary.review.id.clone();
        state.route = Route::Detail {
            review_id: review_id.clone(),
        };
        state.detail = Some(DetailState::new(review_id.clone()));
        effects.push(RuntimeEffect::OpenDetail { review_id });
    }
}

fn activate_selected_graph_node(state: &mut AppState) {
    let Some(detail_state) = state.detail.as_mut() else {
        return;
    };
    let Some(audit) = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
    else {
        return;
    };
    let layout = build_review_graph_layout(audit);
    let nodes = flattened_nodes(&layout);
    if nodes.is_empty() {
        return;
    }
    let idx = detail_state.selected_graph_node_index.min(nodes.len() - 1);
    let current = nodes[idx];
    if current.can_filter_findings {
        let node_key = current.node_key.clone();
        detail_state.findings_node_filter = Some(node_key);
        detail_state.selected_finding_index = 0;
        detail_state.detail_scroll = 0;
        detail_state.findings_pane = FindingsPane::List;
        detail_state.select_tab(DetailTab::Findings);
    } else {
        state.set_toast(
            ToastLevel::Info,
            "Only completed reviewer or specialist nodes filter Findings.",
        );
    }
}

fn handle_inbox_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    match key.code {
        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
            switch_inbox_tab(state, state.inbox.status_filter.next(), effects);
        }
        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
            switch_inbox_tab(state, state.inbox.status_filter.prev(), effects);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let len = state.inbox.filtered_reviews().len();
            if len > 0 {
                state.inbox.selected_index = (state.inbox.selected_index + 1).min(len - 1);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            state.inbox.selected_index = state.inbox.selected_index.saturating_sub(1);
        }
        KeyCode::Char('r') => {
            effects.push(RuntimeEffect::RefreshNow);
        }
        KeyCode::Char('/') => {
            state.modal = Some(ModalState::Search {
                query: state.inbox.search_query.clone(),
            });
            state.focus = FocusPane::Modal;
        }
        KeyCode::Enter => open_selected_inbox_review(state, effects),
        KeyCode::Char('a') => {
            if let Some(summary) = state.inbox.selected_review() {
                if let Some(reason) = approve_summary_disabled_reason(summary) {
                    let level = if is_review_closed(summary.review.status) {
                        ToastLevel::Info
                    } else {
                        ToastLevel::Warning
                    };
                    state.set_toast(level, reason);
                } else {
                    effects.push(RuntimeEffect::UpdateReviewStatus {
                        review_id: summary.review.id.clone(),
                        status: ReviewStatus::Approved,
                        expected_revision: summary.review.current_revision,
                    });
                }
            }
        }
        KeyCode::Char('A') => {
            if let Some(summary) = state.inbox.selected_review() {
                if is_review_closed(summary.review.status) {
                    state.set_toast(ToastLevel::Info, "Review is already closed.");
                } else {
                    effects.push(RuntimeEffect::UpdateReviewStatus {
                        review_id: summary.review.id.clone(),
                        status: ReviewStatus::Archived,
                        expected_revision: summary.review.current_revision,
                    });
                }
            }
        }
        KeyCode::Char('x') => {
            if let Some(summary) = state.inbox.selected_review() {
                if is_review_closed(summary.review.status) {
                    state.set_toast(
                        ToastLevel::Info,
                        "Cannot cancel an audit on a closed review.",
                    );
                } else if let Some(audit) = summary.audit_summary.as_ref()
                    && is_blocking_audit_status(audit.status)
                    && !audit.audit_id.trim().is_empty()
                {
                    effects.push(RuntimeEffect::CancelAudit {
                        review_id: summary.review.id.clone(),
                        audit_id: audit.audit_id.clone(),
                    });
                } else {
                    state.set_toast(ToastLevel::Info, "No running audit to cancel.");
                }
            }
        }
        KeyCode::Char('D') => {
            if let Some(summary) = state.inbox.selected_review() {
                if is_review_closed(summary.review.status) {
                    state.set_toast(
                        ToastLevel::Info,
                        "Workflow is already completed. RustFS snapshots expire automatically after 14 days.",
                    );
                } else {
                    state.modal = Some(ModalState::ConfirmDelete {
                        review_id: summary.review.id.clone(),
                        title: summary.review.title.clone(),
                    });
                    state.focus = FocusPane::Modal;
                }
            }
        }
        _ => {}
    }
}

fn return_to_inbox(state: &mut AppState, effects: &mut Vec<RuntimeEffect>) {
    if let Some(detail) = state.detail.take() {
        state.inbox.select_review_by_id(&detail.review_id);
    } else if let Route::Detail { review_id } = &state.route {
        state.inbox.select_review_by_id(review_id);
    }
    state.route = Route::Inbox;
    state.focus = FocusPane::Main;
    effects.push(RuntimeEffect::BackToInbox);
}

fn handle_detail_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    match key.code {
        KeyCode::Char('r') => {
            effects.push(RuntimeEffect::RefreshNow);
            return;
        }
        KeyCode::Esc => {
            return_to_inbox(state, effects);
            return;
        }
        KeyCode::Char('1') => {
            if let Some(d) = state.detail.as_mut() {
                d.select_tab(DetailTab::Graph);
            }
            return;
        }
        KeyCode::Char('2') => {
            if let Some(d) = state.detail.as_mut() {
                d.select_tab(DetailTab::Findings);
            }
            return;
        }
        KeyCode::Char('3') => {
            if let Some(d) = state.detail.as_mut() {
                d.select_tab(DetailTab::Overview);
            }
            return;
        }
        _ => {}
    }

    let tab = state
        .detail
        .as_ref()
        .map_or(DetailTab::Graph, |d| d.active_tab);
    match tab {
        DetailTab::Graph => handle_graph_key(state, key),
        DetailTab::Findings => handle_findings_key(state, key),
        DetailTab::Overview => handle_overview_key(state, key),
    }
}

fn handle_graph_key(state: &mut AppState, key: KeyEvent) {
    let Some(detail_state) = state.detail.as_mut() else {
        return;
    };
    let Some(detail) = detail_state.detail.as_ref() else {
        return;
    };
    let Some(audit) = detail.latest_audit.as_ref() else {
        return;
    };
    let layout = build_review_graph_layout(audit);
    let nodes = flattened_nodes(&layout);
    if nodes.is_empty() {
        return;
    }
    let idx = detail_state.selected_graph_node_index.min(nodes.len() - 1);
    let current = nodes[idx];

    match key.code {
        KeyCode::Down | KeyCode::Char('j') => {
            if let Some((next_idx, _)) = nodes
                .iter()
                .enumerate()
                .find(|(_, n)| n.column == current.column && n.row == current.row + 1)
            {
                detail_state.selected_graph_node_index = next_idx;
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if current.row > 0
                && let Some((next_idx, _)) = nodes
                    .iter()
                    .enumerate()
                    .find(|(_, n)| n.column == current.column && n.row == current.row - 1)
            {
                detail_state.selected_graph_node_index = next_idx;
            }
        }
        KeyCode::Right | KeyCode::Char('l') => {
            if let Some((next_idx, _)) = nodes
                .iter()
                .enumerate()
                .find(|(_, n)| n.column > current.column && n.row == current.row)
                .or_else(|| {
                    nodes
                        .iter()
                        .enumerate()
                        .find(|(_, n)| n.column > current.column)
                })
            {
                detail_state.selected_graph_node_index = next_idx;
            }
        }
        KeyCode::Left | KeyCode::Char('h') => {
            if let Some((next_idx, _)) = nodes
                .iter()
                .enumerate()
                .rev()
                .find(|(_, n)| n.column < current.column && n.row == current.row)
                .or_else(|| {
                    nodes
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, n)| n.column < current.column)
                })
            {
                detail_state.selected_graph_node_index = next_idx;
            }
        }
        KeyCode::Enter => activate_selected_graph_node(state),
        _ => {}
    }
}

fn handle_findings_key(state: &mut AppState, key: KeyEvent) {
    if key.code == KeyCode::Char('S') {
        let Some(detail_state) = state.detail.as_ref() else {
            return;
        };
        let Some(detail) = detail_state.detail.as_ref() else {
            return;
        };
        let Some(audit) = detail.latest_audit.as_ref() else {
            state.set_toast(ToastLevel::Info, "No audit available.");
            return;
        };
        let counts = confirmed_send_counts(detail_state);
        if let Some(block) =
            send_confirmed_block_reason(detail.review.status, audit.audit.status, counts.confirmed)
        {
            match block {
                SendConfirmedBlock::Info(msg) => state.set_toast(ToastLevel::Info, msg),
                SendConfirmedBlock::Warning(msg) => state.set_toast(ToastLevel::Warning, msg),
            }
            return;
        }
        let finding_ids = sorted_confirmed_finding_ids(&audit.findings);
        state.modal = Some(ModalState::ConfirmSendConfirmed(Box::new(
            ConfirmSendConfirmedModal {
                review_id: detail.review.id.clone(),
                audit_id: audit.audit.id.clone(),
                finding_ids,
                pending_count: counts.pending,
            },
        )));
        state.focus = FocusPane::Modal;
        return;
    }

    let Some(detail_state) = state.detail.as_mut() else {
        return;
    };
    match key.code {
        KeyCode::Tab | KeyCode::BackTab => {
            detail_state.findings_pane = detail_state.findings_pane.toggle();
        }
        KeyCode::Char('h') => {
            detail_state.show_hidden_findings = !detail_state.show_hidden_findings;
            detail_state.selected_finding_index = 0;
            detail_state.detail_scroll = 0;
        }
        KeyCode::Char('c') => {
            detail_state.findings_node_filter = None;
            detail_state.selected_finding_index = 0;
            detail_state.detail_scroll = 0;
        }
        _ => match detail_state.findings_pane {
            FindingsPane::List => {
                let finding_count = detail_state.visible_findings_iter().count();
                if let Some(next) =
                    step_list_index(detail_state.selected_finding_index, finding_count, key)
                    && next != detail_state.selected_finding_index
                {
                    detail_state.selected_finding_index = next;
                    detail_state.detail_scroll = 0;
                }
            }
            FindingsPane::Detail => {
                if let Some(next) = step_scroll_offset(detail_state.detail_scroll, key) {
                    detail_state.detail_scroll = next;
                }
            }
        },
    }
}

fn handle_overview_key(state: &mut AppState, key: KeyEvent) {
    if let Some(detail_state) = state.detail.as_mut()
        && let Some(next) = step_scroll_offset(detail_state.overview_scroll, key)
    {
        detail_state.overview_scroll = next;
    }
}

#[cfg(test)]
mod tests {
    use krakozhia_protocol::audit::{
        ReviewAudit, ReviewAuditDetailResponse, ReviewAuditStatus, ReviewAuditSummary,
    };
    use krakozhia_protocol::finding::{ReviewFinding, ReviewFindingTriageStatus};
    use krakozhia_protocol::review::{Review, ReviewDetail, ReviewSummary};

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn make_finding(id: i64, triage_status: ReviewFindingTriageStatus) -> ReviewFinding {
        ReviewFinding {
            id,
            node_key: "general".to_string(),
            triage_status,
            ..Default::default()
        }
    }

    fn state_with_findings(
        review_status: ReviewStatus,
        audit_status: Option<ReviewAuditStatus>,
    ) -> AppState {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = DetailState::new("rev_1");
        detail.select_tab(DetailTab::Findings);
        detail.apply_detail(ReviewDetail {
            review: Review {
                id: "rev_1".to_string(),
                title: "Test review".to_string(),
                status: review_status,
                current_revision: 2,
                ..Default::default()
            },
            latest_audit: audit_status.map(|status| ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    status,
                    ..Default::default()
                },
                runs: Vec::new(),
                findings: vec![make_finding(77, ReviewFindingTriageStatus::Confirmed)],
            }),
            ..Default::default()
        });
        state.detail = Some(detail);
        state
    }

    #[test]
    fn findings_send_confirmed_opens_modal_and_dispatches_on_confirm() {
        let mut state =
            state_with_findings(ReviewStatus::Open, Some(ReviewAuditStatus::AwaitingHuman));
        if let Some(audit) = state
            .detail
            .as_mut()
            .and_then(|d| d.detail.as_mut())
            .and_then(|d| d.latest_audit.as_mut())
        {
            audit
                .findings
                .push(make_finding(78, ReviewFindingTriageStatus::Pending));
        }

        assert!(handle_key_event(&mut state, key(KeyCode::Char('S'))).is_empty());
        assert_eq!(
            state.modal,
            Some(ModalState::ConfirmSendConfirmed(Box::new(
                ConfirmSendConfirmedModal {
                    review_id: "rev_1".to_string(),
                    audit_id: "aud_1".to_string(),
                    finding_ids: vec![77],
                    pending_count: 1,
                }
            )))
        );
        assert_eq!(
            handle_key_event(&mut state, key(KeyCode::Enter)),
            vec![RuntimeEffect::SendConfirmed {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![77],
            }]
        );
        assert!(state.modal.is_none());
    }

    #[test]
    fn inbox_keys_enforce_closed_guards_and_refresh_completed_on_tab_switch() {
        let make_inbox = |status: ReviewStatus, audit: Option<ReviewAuditSummary>| {
            let mut state = AppState::new();
            state.inbox.reviews = vec![ReviewSummary {
                review: Review {
                    id: "rev_1".to_string(),
                    title: "Fix parser".to_string(),
                    status,
                    current_revision: 1,
                    ..Default::default()
                },
                audit_summary: audit,
                ..Default::default()
            }];
            state
        };

        let mut running = make_inbox(
            ReviewStatus::Open,
            Some(ReviewAuditSummary {
                audit_id: "aud_9".to_string(),
                revision: 1,
                status: ReviewAuditStatus::Reviewing,
                ..Default::default()
            }),
        );
        assert_eq!(
            handle_key_event(&mut running, key(KeyCode::Char('x'))),
            vec![RuntimeEffect::CancelAudit {
                review_id: "rev_1".to_string(),
                audit_id: "aud_9".to_string(),
            }]
        );

        let mut closed = make_inbox(ReviewStatus::Approved, None);
        closed.inbox.set_status_filter(InboxStatusFilter::Approved);
        assert!(handle_key_event(&mut closed, key(KeyCode::Char('D'))).is_empty());
        assert!(closed.modal.is_none());
        assert!(
            closed
                .toast
                .as_ref()
                .is_some_and(|t| t.message.contains("14 days"))
        );

        let mut tabs = make_inbox(ReviewStatus::Open, None);
        assert!(handle_key_event(&mut tabs, key(KeyCode::Tab)).is_empty());
        assert_eq!(tabs.inbox.status_filter, InboxStatusFilter::Open);
        assert!(handle_key_event(&mut tabs, key(KeyCode::Tab)).is_empty());
        assert_eq!(tabs.inbox.status_filter, InboxStatusFilter::Changes);
        assert_eq!(
            handle_key_event(&mut tabs, key(KeyCode::Tab)),
            vec![RuntimeEffect::RefreshCompleted]
        );
        assert_eq!(tabs.inbox.status_filter, InboxStatusFilter::Approved);
    }

    #[test]
    fn detail_tabs_and_overview_scroll_work_without_removed_design_doc_key() {
        let mut state = state_with_findings(ReviewStatus::Open, None);
        let _ = handle_key_event(&mut state, key(KeyCode::Char('1')));
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Graph)
        );
        let _ = handle_key_event(&mut state, key(KeyCode::Char('3')));
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Overview)
        );
        let _ = handle_key_event(&mut state, key(KeyCode::Char('d')));
        assert!(state.modal.is_none());

        let _ = handle_key_event(&mut state, key(KeyCode::Char('j')));
        assert_eq!(state.detail.as_ref().map(|d| d.overview_scroll), Some(1));
        let _ = handle_key_event(&mut state, key(KeyCode::Char('G')));
        assert_eq!(
            state.detail.as_ref().map(|d| d.overview_scroll),
            Some(usize::MAX)
        );
        let _ = handle_key_event(&mut state, key(KeyCode::Char('g')));
        assert_eq!(state.detail.as_ref().map(|d| d.overview_scroll), Some(0));
    }
}
