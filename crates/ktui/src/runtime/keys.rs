use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use krakozhia_protocol::audit::ReviewAuditStatus;
use krakozhia_protocol::review::ReviewStatus;
use ktui::state::{
    AppState, ConfirmDismissFindingModal, ConfirmSendQueueModal, DetailState, DetailTab,
    FindingsPane, InboxStatusFilter, ModalState, Route, SendQueueBlock, ToastLevel,
    approve_summary_disabled_reason, build_review_phase_list, dismiss_finding_disabled_reason,
    is_blocking_audit_status, send_queue_block_reason, sorted_actionable_finding_ids,
};
use ktui::ui::UiLayout;

use super::RuntimeEffect;

const PAGE_STEP: usize = 8;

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

pub(super) fn handle_key_event(
    state: &mut AppState,
    key: KeyEvent,
    layout: &UiLayout,
) -> Vec<RuntimeEffect> {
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
        state.modal = Some(ModalState::Help { scroll: 0 });
        return effects;
    }

    match &state.route {
        Route::Inbox => handle_inbox_key(state, key, &mut effects),
        Route::Detail { .. } => handle_detail_key(state, key, &mut effects, layout),
    }
    effects
}

fn handle_modal_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    let Some(modal) = state.modal.take() else {
        return;
    };

    match modal {
        ModalState::Help { scroll } => match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => {}
            _ => {
                let next_scroll = step_scroll_offset(scroll, key).unwrap_or(scroll);
                state.modal = Some(ModalState::Help {
                    scroll: next_scroll,
                });
            }
        },
        ModalState::Search { mut query } => match key.code {
            KeyCode::Esc => {
                state.inbox.search_query.clear();
                state.inbox.clamp_selection();
            }
            KeyCode::Enter => {
                state.inbox.search_query = query;
                state.inbox.clamp_selection();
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
        ModalState::ConfirmSendQueue(payload) => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                effects.push(RuntimeEffect::SendQueue {
                    review_id: payload.review_id,
                    audit_id: payload.audit_id,
                    finding_ids: payload.finding_ids,
                });
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
            _ => state.modal = Some(ModalState::ConfirmSendQueue(payload)),
        },
        ModalState::ConfirmDismissFinding(payload) => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                effects.push(RuntimeEffect::DismissFinding {
                    review_id: payload.review_id,
                    audit_id: payload.audit_id,
                    finding_id: payload.finding_id,
                });
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
            _ => state.modal = Some(ModalState::ConfirmDismissFinding(payload)),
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

fn handle_inbox_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    match key.code {
        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
            switch_inbox_tab(state, state.inbox.status_filter.next(), effects);
            return;
        }
        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
            switch_inbox_tab(state, state.inbox.status_filter.prev(), effects);
            return;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let len = state.inbox.filtered_review_count();
            if len > 0 {
                state.inbox.selected_index = (state.inbox.selected_index + 1).min(len - 1);
            }
            return;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            state.inbox.selected_index = state.inbox.selected_index.saturating_sub(1);
            return;
        }
        KeyCode::Char('r') => {
            effects.push(RuntimeEffect::RefreshNow);
            return;
        }
        KeyCode::Char('/') => {
            state.modal = Some(ModalState::Search {
                query: state.inbox.search_query.clone(),
            });
            return;
        }
        _ => {}
    }

    let Some(summary) = state.inbox.selected_review() else {
        return;
    };
    let closed = summary.review.status.is_closed();
    match key.code {
        KeyCode::Enter => {
            let review_id = summary.review.id.clone();
            state.route = Route::Detail {
                review_id: review_id.clone(),
            };
            state.detail = Some(DetailState::new(review_id.clone()));
            effects.push(RuntimeEffect::OpenDetail { review_id });
        }
        KeyCode::Char('a') => {
            if let Some(reason) = approve_summary_disabled_reason(summary) {
                let level = if closed {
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
        KeyCode::Char('x') => {
            if closed {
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
    effects.push(RuntimeEffect::BackToInbox);
}

fn handle_detail_key(
    state: &mut AppState,
    key: KeyEvent,
    effects: &mut Vec<RuntimeEffect>,
    layout: &UiLayout,
) {
    match key.code {
        KeyCode::Char('r') => {
            effects.push(RuntimeEffect::RefreshNow);
            return;
        }
        KeyCode::Esc => {
            if layout.findings_single_pane
                && let Some(d) = state.detail.as_mut()
                && d.active_tab == DetailTab::Findings
                && d.findings_pane == FindingsPane::Detail
            {
                d.findings_pane = FindingsPane::List;
                return;
            }
            return_to_inbox(state, effects);
            return;
        }
        KeyCode::Char('1') => {
            if let Some(d) = state.detail.as_mut() {
                d.select_tab(DetailTab::Phases);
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
        .map_or(DetailTab::Phases, |d| d.active_tab);
    match tab {
        DetailTab::Phases => handle_phases_key(state, key),
        DetailTab::Findings => handle_findings_key(state, key),
        DetailTab::Overview => handle_overview_key(state, key),
    }
}

fn handle_phases_key(state: &mut AppState, key: KeyEvent) {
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
    let layout = build_review_phase_list(audit);
    let nodes = layout.flattened_nodes();
    if nodes.is_empty() {
        return;
    }
    let idx = detail_state.selected_phase_node_index.min(nodes.len() - 1);
    let current = nodes[idx];

    if key.code == KeyCode::Enter {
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
        return;
    }

    let next_idx = match key.code {
        KeyCode::Char('g') => Some(0),
        KeyCode::Char('G') => Some(nodes.len() - 1),
        _ => step_list_index(idx, nodes.len(), key),
    };
    if let Some(next_idx) = next_idx {
        detail_state.selected_phase_node_index = next_idx;
    }
}

fn open_send_queue_modal(state: &mut AppState) {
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
    let counts = detail_state.actionable_send_counts();
    if let Some(block) =
        send_queue_block_reason(detail.review.status, audit.audit.status, counts.total)
    {
        match block {
            SendQueueBlock::Info(msg) => state.set_toast(ToastLevel::Info, msg),
            SendQueueBlock::Warning(msg) => state.set_toast(ToastLevel::Warning, msg),
        }
        return;
    }
    let finding_ids = sorted_actionable_finding_ids(&audit.findings);
    state.modal = Some(ModalState::ConfirmSendQueue(Box::new(
        ConfirmSendQueueModal {
            review_id: detail.review.id.clone(),
            audit_id: audit.audit.id.clone(),
            finding_ids,
            unverified_count: counts.unverified,
        },
    )));
}

fn open_dismiss_finding_modal(state: &mut AppState) {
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
    if detail.review.status.is_closed() {
        state.set_toast(
            ToastLevel::Warning,
            "Cannot dismiss findings on a closed review.",
        );
        return;
    }
    if audit.audit.status != ReviewAuditStatus::AwaitingHuman {
        state.set_toast(
            ToastLevel::Info,
            "Findings can only be dismissed while awaiting human review.",
        );
        return;
    }
    let Some(finding) = detail_state.selected_visible_finding() else {
        state.set_toast(ToastLevel::Info, "No finding selected.");
        return;
    };
    if let Some(reason) = dismiss_finding_disabled_reason(finding) {
        state.set_toast(ToastLevel::Info, reason);
        return;
    }
    state.modal = Some(ModalState::ConfirmDismissFinding(Box::new(
        ConfirmDismissFindingModal {
            review_id: detail.review.id.clone(),
            audit_id: audit.audit.id.clone(),
            finding_id: finding.id,
            finding_title: finding.title.clone(),
        },
    )));
}

fn handle_findings_key(state: &mut AppState, key: KeyEvent) {
    match key.code {
        KeyCode::Char('S') => open_send_queue_modal(state),
        KeyCode::Char('d') => open_dismiss_finding_modal(state),
        KeyCode::Tab | KeyCode::BackTab => {
            if let Some(detail_state) = state.detail.as_mut() {
                detail_state.findings_pane = detail_state.findings_pane.toggle();
            }
        }
        KeyCode::Char('h') => {
            if let Some(detail_state) = state.detail.as_mut() {
                detail_state.show_hidden_findings = !detail_state.show_hidden_findings;
                detail_state.selected_finding_index = 0;
                detail_state.detail_scroll = 0;
            }
        }
        KeyCode::Char('c') => {
            if let Some(detail_state) = state.detail.as_mut() {
                detail_state.findings_node_filter = None;
                detail_state.selected_finding_index = 0;
                detail_state.detail_scroll = 0;
            }
        }
        _ => {
            let Some(detail_state) = state.detail.as_mut() else {
                return;
            };
            match detail_state.findings_pane {
                FindingsPane::List => {
                    if key.code == KeyCode::Enter {
                        if detail_state.selected_visible_finding().is_some() {
                            detail_state.findings_pane = FindingsPane::Detail;
                            detail_state.detail_scroll = 0;
                        }
                        return;
                    }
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
            }
        }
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
        ReviewAudit, ReviewAuditDetailResponse, ReviewAuditNodeKind, ReviewAuditRun,
        ReviewAuditRunStatus, ReviewAuditStatus, ReviewAuditSummary,
    };
    use krakozhia_protocol::finding::{FindingVerificationStatus, ReviewFinding};
    use krakozhia_protocol::review::{Review, ReviewDetail, ReviewSummary};

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn press(state: &mut AppState, code: KeyCode) -> Vec<RuntimeEffect> {
        handle_key_event(state, key(code), &UiLayout::default())
    }

    fn press_with_layout(
        state: &mut AppState,
        code: KeyCode,
        layout: &UiLayout,
    ) -> Vec<RuntimeEffect> {
        handle_key_event(state, key(code), layout)
    }

    fn make_finding(id: i64, verification_status: FindingVerificationStatus) -> ReviewFinding {
        ReviewFinding {
            id,
            node_key: "general".to_string(),
            verification_status,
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
                findings: vec![make_finding(77, FindingVerificationStatus::Verified)],
            }),
            ..Default::default()
        });
        state.detail = Some(detail);
        state
    }

    #[test]
    fn findings_send_queue_and_dismiss_dispatch_expected_effects() {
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
                .push(make_finding(78, FindingVerificationStatus::Unverified));
        }

        assert!(press(&mut state, KeyCode::Char('S')).is_empty());
        assert_eq!(
            state.modal,
            Some(ModalState::ConfirmSendQueue(Box::new(
                ConfirmSendQueueModal {
                    review_id: "rev_1".to_string(),
                    audit_id: "aud_1".to_string(),
                    finding_ids: vec![77, 78],
                    unverified_count: 1,
                }
            )))
        );
        assert_eq!(
            press(&mut state, KeyCode::Enter),
            vec![RuntimeEffect::SendQueue {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![77, 78],
            }]
        );
        assert!(state.modal.is_none());

        assert!(press(&mut state, KeyCode::Char('d')).is_empty());
        assert_eq!(
            state.modal,
            Some(ModalState::ConfirmDismissFinding(Box::new(
                ConfirmDismissFindingModal {
                    review_id: "rev_1".to_string(),
                    audit_id: "aud_1".to_string(),
                    finding_id: 77,
                    finding_title: String::new(),
                }
            )))
        );
        assert_eq!(
            press(&mut state, KeyCode::Char('y')),
            vec![RuntimeEffect::DismissFinding {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_id: 77,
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
            press(&mut running, KeyCode::Char('x')),
            vec![RuntimeEffect::CancelAudit {
                review_id: "rev_1".to_string(),
                audit_id: "aud_9".to_string(),
            }]
        );

        assert!(press(&mut running, KeyCode::Char('A')).is_empty());
        assert!(press(&mut running, KeyCode::Char('D')).is_empty());
        assert!(running.modal.is_none());
        assert!(running.toast.is_none());

        let mut fixes = make_inbox(
            ReviewStatus::Open,
            Some(ReviewAuditSummary {
                audit_id: "aud_10".to_string(),
                revision: 1,
                status: ReviewAuditStatus::FixesApproved,
                ..Default::default()
            }),
        );
        assert_eq!(
            press(&mut fixes, KeyCode::Char('a')),
            vec![RuntimeEffect::UpdateReviewStatus {
                review_id: "rev_1".to_string(),
                status: ReviewStatus::Approved,
                expected_revision: 1,
            }]
        );

        let mut closed = make_inbox(ReviewStatus::Approved, None);
        closed.inbox.set_status_filter(InboxStatusFilter::Approved);
        assert!(press(&mut closed, KeyCode::Char('A')).is_empty());
        assert!(press(&mut closed, KeyCode::Char('D')).is_empty());
        assert!(closed.modal.is_none());
        assert!(closed.toast.is_none());
        assert!(press(&mut closed, KeyCode::Char('a')).is_empty());
        assert!(
            closed
                .toast
                .as_ref()
                .is_some_and(|t| t.message == "Review is already closed.")
        );

        let mut tabs = make_inbox(ReviewStatus::Open, None);
        assert_eq!(
            press(&mut tabs, KeyCode::Tab),
            vec![RuntimeEffect::RefreshCompleted]
        );
        assert_eq!(tabs.inbox.status_filter, InboxStatusFilter::Approved);
        assert_eq!(
            press(&mut tabs, KeyCode::Tab),
            vec![RuntimeEffect::RefreshCompleted]
        );
        assert_eq!(tabs.inbox.status_filter, InboxStatusFilter::All);
        assert!(press(&mut tabs, KeyCode::Tab).is_empty());
        assert_eq!(tabs.inbox.status_filter, InboxStatusFilter::Active);
    }

    #[test]
    fn detail_tabs_and_overview_scroll_work_without_removed_design_doc_key() {
        let mut state = state_with_findings(ReviewStatus::Open, None);
        let _ = press(&mut state, KeyCode::Char('1'));
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Phases)
        );
        let _ = press(&mut state, KeyCode::Char('3'));
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Overview)
        );
        let _ = press(&mut state, KeyCode::Char('d'));
        assert!(state.modal.is_none());

        let _ = press(&mut state, KeyCode::Char('j'));
        assert_eq!(state.detail.as_ref().map(|d| d.overview_scroll), Some(1));
        let _ = press(&mut state, KeyCode::Char('G'));
        assert_eq!(
            state.detail.as_ref().map(|d| d.overview_scroll),
            Some(usize::MAX)
        );
        let _ = press(&mut state, KeyCode::Char('g'));
        assert_eq!(state.detail.as_ref().map(|d| d.overview_scroll), Some(0));
    }

    #[test]
    fn phases_list_navigation_and_enter_filter_findings() {
        let mut state =
            state_with_findings(ReviewStatus::Open, Some(ReviewAuditStatus::AwaitingHuman));
        if let Some(audit) = state
            .detail
            .as_mut()
            .and_then(|d| d.detail.as_mut())
            .and_then(|d| d.latest_audit.as_mut())
        {
            audit.runs = vec![
                ReviewAuditRun {
                    node_key: "planner".to_string(),
                    node_kind: ReviewAuditNodeKind::Planner,
                    status: ReviewAuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "general".to_string(),
                    node_kind: ReviewAuditNodeKind::Reviewer,
                    status: ReviewAuditRunStatus::Completed,
                    ..Default::default()
                },
                ReviewAuditRun {
                    node_key: "verifier-1".to_string(),
                    node_kind: ReviewAuditNodeKind::Verifier,
                    status: ReviewAuditRunStatus::Completed,
                    ..Default::default()
                },
            ];
        }
        let _ = press(&mut state, KeyCode::Char('1'));
        let _ = press(&mut state, KeyCode::Char('j'));
        assert_eq!(
            state.detail.as_ref().map(|d| d.selected_phase_node_index),
            Some(1)
        );
        let _ = press(&mut state, KeyCode::Char('G'));
        assert_eq!(
            state.detail.as_ref().map(|d| d.selected_phase_node_index),
            Some(2)
        );
        let _ = press(&mut state, KeyCode::Char('g'));
        assert_eq!(
            state.detail.as_ref().map(|d| d.selected_phase_node_index),
            Some(0)
        );
        let _ = press(&mut state, KeyCode::Char('j'));
        let _ = press(&mut state, KeyCode::Enter);
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Findings)
        );
        assert_eq!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.findings_node_filter.as_deref()),
            Some("general")
        );
    }

    #[test]
    fn findings_single_pane_enter_and_esc_navigation_and_help_scroll() {
        let single_layout = UiLayout {
            findings_single_pane: true,
            ..Default::default()
        };
        let mut state =
            state_with_findings(ReviewStatus::Open, Some(ReviewAuditStatus::AwaitingHuman));
        assert!(press_with_layout(&mut state, KeyCode::Enter, &single_layout).is_empty());
        assert_eq!(
            state.detail.as_ref().map(|d| d.findings_pane),
            Some(FindingsPane::Detail)
        );
        assert!(press_with_layout(&mut state, KeyCode::Esc, &single_layout).is_empty());
        assert_eq!(
            state.detail.as_ref().map(|d| d.findings_pane),
            Some(FindingsPane::List)
        );
        assert!(matches!(state.route, Route::Detail { .. }));
        assert_eq!(
            press_with_layout(&mut state, KeyCode::Esc, &single_layout),
            vec![RuntimeEffect::BackToInbox]
        );
        assert_eq!(state.route, Route::Inbox);

        let mut split_state =
            state_with_findings(ReviewStatus::Open, Some(ReviewAuditStatus::AwaitingHuman));
        let _ = press(&mut split_state, KeyCode::Enter);
        assert_eq!(
            split_state.detail.as_ref().map(|d| d.findings_pane),
            Some(FindingsPane::Detail)
        );
        assert_eq!(
            press(&mut split_state, KeyCode::Esc),
            vec![RuntimeEffect::BackToInbox]
        );

        let mut help_state = AppState::new();
        let _ = press(&mut help_state, KeyCode::Char('?'));
        assert_eq!(help_state.modal, Some(ModalState::Help { scroll: 0 }));
        let _ = press(&mut help_state, KeyCode::Char('j'));
        assert_eq!(help_state.modal, Some(ModalState::Help { scroll: 1 }));
        let _ = press(&mut help_state, KeyCode::Char('G'));
        assert_eq!(
            help_state.modal,
            Some(ModalState::Help { scroll: usize::MAX })
        );
        let _ = press(&mut help_state, KeyCode::Char('g'));
        assert_eq!(help_state.modal, Some(ModalState::Help { scroll: 0 }));
        let _ = press(&mut help_state, KeyCode::Esc);
        assert!(help_state.modal.is_none());
    }
}
