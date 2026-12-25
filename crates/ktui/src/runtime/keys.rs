use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use krakozhia_protocol::review::ReviewStatus;
use ktui::state::{
    AppState, ConfirmSendConfirmedModal, DetailState, DetailTab, FindingsPane, FocusPane,
    InboxStatusFilter, ModalState, Route, SendConfirmedBlock, ToastLevel,
    build_review_graph_layout, can_approve_summary, is_blocking_audit_status, is_review_closed,
    send_confirmed_block_reason, sorted_confirmed_finding_ids,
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
        ModalState::DesignDoc { scroll } => match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'd') => close_focus(state),
            _ => {
                let next = step_scroll_offset(scroll, key).unwrap_or(scroll);
                state.modal = Some(ModalState::DesignDoc { scroll: next });
            }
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

pub(super) fn switch_inbox_tab(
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

pub(super) fn open_selected_inbox_review(state: &mut AppState, effects: &mut Vec<RuntimeEffect>) {
    if let Some(summary) = state.inbox.selected_review() {
        let review_id = summary.review.id.clone();
        state.route = Route::Detail {
            review_id: review_id.clone(),
        };
        state.detail = Some(DetailState::new(review_id.clone()));
        effects.push(RuntimeEffect::OpenDetail { review_id });
    }
}

pub(super) fn activate_selected_graph_node(state: &mut AppState) {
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
                if is_review_closed(summary.review.status) {
                    state.set_toast(ToastLevel::Info, "Review is already closed.");
                } else if can_approve_summary(summary) {
                    effects.push(RuntimeEffect::UpdateReviewStatus {
                        review_id: summary.review.id.clone(),
                        status: ReviewStatus::Approved,
                        expected_revision: summary.review.current_revision,
                    });
                } else {
                    state.set_toast(
                        ToastLevel::Warning,
                        "Wait for the running audit or draft revision before approving.",
                    );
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
                        "Workflow is already completed. Run krakozhia review delete <id> to remove snapshots.",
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

pub(super) fn return_to_inbox(state: &mut AppState, effects: &mut Vec<RuntimeEffect>) {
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
    if key.code == KeyCode::Char('d') {
        state.modal = Some(ModalState::DesignDoc { scroll: 0 });
        state.focus = FocusPane::Modal;
        return;
    }
    if let Some(detail_state) = state.detail.as_mut()
        && let Some(next) = step_scroll_offset(detail_state.overview_scroll, key)
    {
        detail_state.overview_scroll = next;
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use krakozhia_protocol::audit::{
        ReviewAudit, ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditStatus,
    };
    use krakozhia_protocol::finding::{
        ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision, ReviewFindingLikelihood,
        ReviewFindingSeverity, ReviewFindingSide, ReviewFindingTriageStatus,
    };
    use krakozhia_protocol::review::{
        Review, ReviewDetail, ReviewRevision, ReviewRevisionInfo, RevisionStatus, SnapshotOrigin,
    };

    use super::*;

    fn ts() -> DateTime<Utc> {
        DateTime::from_timestamp(1_000, 0).expect("ts")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn make_finding(id: i64, start_line: i32) -> ReviewFinding {
        ReviewFinding {
            id,
            audit_id: "aud_1".to_string(),
            review_id: "rev_1".to_string(),
            revision: 2,
            reviewer: "agy".to_string(),
            node_key: "agy".to_string(),
            found_by_nodes: Vec::new(),
            anchor_verified: None,
            duplicate_of_id: None,
            severity: ReviewFindingSeverity::Medium,
            likelihood: ReviewFindingLikelihood::Medium,
            category: ReviewFindingCategory::Other,
            file_path: "src/lib.rs".to_string(),
            side: ReviewFindingSide::After,
            start_line,
            end_line: start_line,
            code_snippet: String::new(),
            title: String::new(),
            body_md: String::new(),
            trigger_md: String::new(),
            suggested_fix_md: String::new(),
            references: Vec::new(),
            triage_status: ReviewFindingTriageStatus::Confirmed,
            main_agent_note: String::new(),
            human_decision: ReviewFindingHumanDecision::Pending,
            fixed_in_revision: 0,
            created_at: ts(),
            updated_at: ts(),
        }
    }

    fn state_with_findings(
        review_status: ReviewStatus,
        audit_status: Option<ReviewAuditStatus>,
        _agent_online: bool,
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
                project: "krakozhia".to_string(),
                repo_full_name: String::new(),
                title: "Test review".to_string(),
                branch: String::new(),
                base_ref: String::new(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status: review_status,
                current_revision: 2,
                created_at: ts(),
                updated_at: ts(),
            },
            revisions: vec![
                ReviewRevisionInfo {
                    revision: 1,
                    head_sha: String::new(),
                    step_summary_md: String::new(),
                    status: RevisionStatus::Ready,
                    source_agent: String::new(),
                    created_at: ts(),
                },
                ReviewRevisionInfo {
                    revision: 2,
                    head_sha: String::new(),
                    step_summary_md: String::new(),
                    status: RevisionStatus::Ready,
                    source_agent: String::new(),
                    created_at: ts(),
                },
            ],
            revision: ReviewRevision {
                review_id: "rev_1".to_string(),
                revision: 2,
                base_sha: String::new(),
                head_sha: String::new(),
                summary_md: String::new(),
                step_summary_md: String::new(),
                snapshot_origin: SnapshotOrigin::Commit,
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(),
            },
            latest_audit: audit_status.map(|status| ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    mode: ReviewAuditMode::Full,
                    base_revision: 0,
                    workflow_id: String::new(),
                    status,
                    triage_summary_md: String::new(),
                    error_message: String::new(),
                    graph_edges: Vec::new(),
                    created_at: ts(),
                    updated_at: ts(),
                },
                runs: Vec::new(),
                findings: vec![make_finding(77, 8)],
            }),
        });
        state.detail = Some(detail);
        state
    }

    #[test]
    fn detail_tabs_bind_1_2_3_and_ignore_4() {
        let mut state = state_with_findings(ReviewStatus::Open, None, false);
        let _ = handle_key_event(&mut state, key(KeyCode::Char('1')));
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Graph)
        );
        let _ = handle_key_event(&mut state, key(KeyCode::Char('2')));
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Findings)
        );
        let _ = handle_key_event(&mut state, key(KeyCode::Char('3')));
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Overview)
        );
        let _ = handle_key_event(&mut state, key(KeyCode::Char('4')));
        assert_eq!(
            state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Overview)
        );
    }

    #[test]
    fn findings_send_confirmed_opens_modal_and_blocks_invalid_states() {
        let mut ready = state_with_findings(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::AwaitingHuman),
            true,
        );
        if let Some(audit) = ready
            .detail
            .as_mut()
            .and_then(|d| d.detail.as_mut())
            .and_then(|d| d.latest_audit.as_mut())
        {
            let mut pending = make_finding(78, 9);
            pending.triage_status = ReviewFindingTriageStatus::Pending;
            audit.findings.push(pending);
        }
        let fx = handle_key_event(&mut ready, key(KeyCode::Char('S')));
        assert!(fx.is_empty());
        assert_eq!(ready.focus, FocusPane::Modal);
        assert_eq!(
            ready.modal,
            Some(ModalState::ConfirmSendConfirmed(Box::new(
                ConfirmSendConfirmedModal {
                    review_id: "rev_1".to_string(),
                    audit_id: "aud_1".to_string(),
                    finding_ids: vec![77],
                    pending_count: 1,
                }
            )))
        );
        let confirm_fx = handle_key_event(&mut ready, key(KeyCode::Enter));
        assert_eq!(
            confirm_fx,
            vec![RuntimeEffect::SendConfirmed {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![77],
            }]
        );
        assert!(ready.modal.is_none());
        assert_eq!(ready.focus, FocusPane::Main);

        for code in [
            KeyCode::Char('f'),
            KeyCode::Char('s'),
            KeyCode::Char('0'),
            KeyCode::Char('F'),
        ] {
            let mut state = state_with_findings(
                ReviewStatus::Open,
                Some(ReviewAuditStatus::AwaitingHuman),
                true,
            );
            let effects = handle_key_event(&mut state, key(code));
            assert!(
                effects.is_empty(),
                "removed key {code:?} emitted {effects:?}"
            );
            assert!(state.modal.is_none(), "removed key {code:?} opened modal");
        }

        let cases = [
            (
                "awaiting triage blocks send",
                ReviewStatus::Open,
                Some(ReviewAuditStatus::AwaitingTriage),
                true,
                true,
                "Wait for audit triage before sending.",
            ),
            (
                "already sent",
                ReviewStatus::Open,
                Some(ReviewAuditStatus::FixesApproved),
                false,
                true,
                "Fix plan already sent.",
            ),
            (
                "no confirmed findings",
                ReviewStatus::Open,
                Some(ReviewAuditStatus::AwaitingHuman),
                false,
                false,
                "No confirmed findings to send.",
            ),
            (
                "failed audit not ready",
                ReviewStatus::Open,
                Some(ReviewAuditStatus::Failed),
                false,
                true,
                "Audit is not ready to send findings.",
            ),
            (
                "closed review",
                ReviewStatus::Approved,
                Some(ReviewAuditStatus::AwaitingHuman),
                false,
                true,
                "Cannot send findings for a closed review.",
            ),
            (
                "no audit loaded",
                ReviewStatus::Open,
                None,
                false,
                true,
                "No audit available.",
            ),
        ];

        for (name, review_status, audit_status, agent_online, keep_confirmed, expected_msg) in cases
        {
            let mut state = state_with_findings(review_status, audit_status, agent_online);
            if !keep_confirmed
                && let Some(audit) = state
                    .detail
                    .as_mut()
                    .and_then(|d| d.detail.as_mut())
                    .and_then(|d| d.latest_audit.as_mut())
            {
                audit.findings[0].triage_status = ReviewFindingTriageStatus::Pending;
            }
            let effects = handle_key_event(&mut state, key(KeyCode::Char('S')));
            assert!(effects.is_empty(), "{name}: emitted {effects:?}");
            assert!(state.modal.is_none(), "{name}: opened modal");
            assert_eq!(
                state.toast.as_ref().map(|t| t.message.as_str()),
                Some(expected_msg),
                "{name}"
            );
        }
    }

    #[test]
    fn help_modal_stays_open_on_navigation_keys_and_closes_on_dismiss_keys() {
        for keep_key in [
            KeyCode::Char('j'),
            KeyCode::Char('k'),
            KeyCode::Up,
            KeyCode::Down,
        ] {
            let mut state = AppState::new();
            state.modal = Some(ModalState::Help);
            state.focus = FocusPane::Modal;
            let _ = handle_key_event(&mut state, key(keep_key));
            assert_eq!(
                state.modal,
                Some(ModalState::Help),
                "Help modal closed on {keep_key:?}"
            );
        }

        for close_key in [KeyCode::Esc, KeyCode::Char('q'), KeyCode::Char('?')] {
            let mut state = AppState::new();
            state.modal = Some(ModalState::Help);
            state.focus = FocusPane::Modal;
            let _ = handle_key_event(&mut state, key(close_key));
            assert!(
                state.modal.is_none(),
                "Help modal stayed open on {close_key:?}"
            );
            assert_eq!(state.focus, FocusPane::Main);
        }
    }

    #[test]
    fn findings_tab_switches_pane_and_routes_navigation_keys() {
        let mut state = state_with_findings(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::AwaitingHuman),
            true,
        );
        if let Some(audit) = state
            .detail
            .as_mut()
            .and_then(|d| d.detail.as_mut())
            .and_then(|d| d.latest_audit.as_mut())
        {
            audit.findings = (0..12)
                .map(|idx| make_finding(100 + idx, idx as i32 + 1))
                .collect();
        }

        let list_cases = [
            (KeyCode::Char('j'), 1),
            (KeyCode::Down, 2),
            (KeyCode::Char('k'), 1),
            (KeyCode::Up, 0),
            (KeyCode::PageDown, PAGE_STEP),
            (KeyCode::End, 11),
            (KeyCode::PageUp, 3),
            (KeyCode::Home, 0),
        ];
        for (code, expected_idx) in list_cases {
            if let Some(d) = state.detail.as_mut() {
                d.detail_scroll = 9;
            }
            let _ = handle_key_event(&mut state, key(code));
            let d = state.detail.as_ref().expect("detail");
            assert_eq!(d.findings_pane, FindingsPane::List);
            assert_eq!(
                d.selected_finding_index, expected_idx,
                "list key {code:?} produced wrong index"
            );
        }
        if let Some(d) = state.detail.as_mut() {
            d.selected_finding_index = 0;
            d.detail_scroll = 7;
        }
        let _ = handle_key_event(&mut state, key(KeyCode::Char('j')));
        assert_eq!(state.detail.as_ref().map(|d| d.detail_scroll), Some(0));

        let _ = handle_key_event(&mut state, key(KeyCode::Char('J')));
        assert_eq!(state.detail.as_ref().map(|d| d.detail_scroll), Some(0));
        let _ = handle_key_event(&mut state, key(KeyCode::Char('K')));
        assert_eq!(state.detail.as_ref().map(|d| d.detail_scroll), Some(0));

        let _ = handle_key_event(&mut state, key(KeyCode::Tab));
        assert_eq!(
            state.detail.as_ref().map(|d| d.findings_pane),
            Some(FindingsPane::Detail)
        );
        let detail_cases = [
            (KeyCode::Char('j'), 1),
            (KeyCode::Down, 2),
            (KeyCode::Char('k'), 1),
            (KeyCode::Up, 0),
            (KeyCode::PageDown, PAGE_STEP),
            (KeyCode::PageUp, 0),
            (KeyCode::End, usize::MAX),
            (KeyCode::Home, 0),
        ];
        for (code, expected_scroll) in detail_cases {
            let _ = handle_key_event(&mut state, key(code));
            let d = state.detail.as_ref().expect("detail");
            assert_eq!(d.selected_finding_index, 1, "detail key moved selection");
            assert_eq!(
                d.detail_scroll, expected_scroll,
                "detail key {code:?} produced wrong scroll"
            );
        }

        let _ = handle_key_event(&mut state, key(KeyCode::Char('J')));
        assert_eq!(state.detail.as_ref().map(|d| d.detail_scroll), Some(0));
        let _ = handle_key_event(&mut state, key(KeyCode::Char('K')));
        assert_eq!(state.detail.as_ref().map(|d| d.detail_scroll), Some(0));

        let _ = handle_key_event(&mut state, key(KeyCode::Char('h')));
        assert!(
            state
                .detail
                .as_ref()
                .is_some_and(|d| d.show_hidden_findings)
        );
        if let Some(d) = state.detail.as_mut() {
            d.findings_node_filter = Some("node_a".to_string());
        }
        let _ = handle_key_event(&mut state, key(KeyCode::Char('c')));
        assert!(
            state
                .detail
                .as_ref()
                .is_some_and(|d| d.findings_node_filter.is_none())
        );

        let _ = handle_key_event(&mut state, key(KeyCode::BackTab));
        assert_eq!(
            state.detail.as_ref().map(|d| d.findings_pane),
            Some(FindingsPane::List)
        );
    }

    #[test]
    fn handle_inbox_x_d_r_and_u_enforce_control_plane_rules() {
        use krakozhia_protocol::audit::ReviewAuditSummary;
        use krakozhia_protocol::review::ReviewSummary;

        let make_inbox = |audit_summary: Option<ReviewAuditSummary>| {
            let mut state = AppState::new();
            state.inbox.reviews = vec![ReviewSummary {
                review: Review {
                    id: "rev_1".to_string(),
                    project: "krakozhia".to_string(),
                    repo_full_name: String::new(),
                    title: "Fix parser".to_string(),
                    branch: "fix/parser".to_string(),
                    base_ref: String::new(),
                    base_sha: String::new(),
                    design_doc_md: String::new(),
                    status: ReviewStatus::Open,
                    current_revision: 1,
                    created_at: ts(),
                    updated_at: ts(),
                },
                file_count: 0,
                added_lines: 0,
                deleted_lines: 0,
                latest_revision_status: RevisionStatus::Ready,
                audit_summary,
            }];
            state
        };

        let mut blocking = make_inbox(Some(ReviewAuditSummary {
            audit_id: "aud_9".to_string(),
            status: ReviewAuditStatus::Reviewing,
            ..Default::default()
        }));
        assert_eq!(
            handle_key_event(&mut blocking, key(KeyCode::Char('x'))),
            vec![RuntimeEffect::CancelAudit {
                review_id: "rev_1".to_string(),
                audit_id: "aud_9".to_string(),
            }]
        );

        let blocked_cases = [
            ("no audit", None),
            (
                "non-blocking audit",
                Some(ReviewAuditSummary {
                    audit_id: "aud_9".to_string(),
                    status: ReviewAuditStatus::AwaitingHuman,
                    ..Default::default()
                }),
            ),
            (
                "empty audit id",
                Some(ReviewAuditSummary {
                    audit_id: "   ".to_string(),
                    status: ReviewAuditStatus::Queued,
                    ..Default::default()
                }),
            ),
        ];
        for (name, summary) in blocked_cases {
            let mut state = make_inbox(summary);
            let effects = handle_key_event(&mut state, key(KeyCode::Char('x')));
            assert!(effects.is_empty(), "{name}: {effects:?}");
            assert_eq!(
                state.toast.as_ref().map(|t| (t.level, t.message.as_str())),
                Some((ToastLevel::Info, "No running audit to cancel.")),
                "{name}"
            );
        }

        let mut del_state = make_inbox(None);
        let del_effects = handle_key_event(&mut del_state, key(KeyCode::Char('D')));
        assert!(del_effects.is_empty());
        assert_eq!(del_state.focus, FocusPane::Modal);
        assert_eq!(
            del_state.modal,
            Some(ModalState::ConfirmDelete {
                review_id: "rev_1".to_string(),
                title: "Fix parser".to_string(),
            })
        );

        let mut removed_keys = make_inbox(None);
        for code in [KeyCode::Char('R'), KeyCode::Char('u')] {
            let fx = handle_key_event(&mut removed_keys, key(code));
            assert!(fx.is_empty(), "key {code:?}: {fx:?}");
            assert!(removed_keys.modal.is_none(), "key {code:?} opened modal");
        }

        // Closed reviews (Approved/Archived) block a, A, x (even with stale AwaitingTriage), and D with info toasts.
        let closed_cases = [
            (
                "approved review blocks a",
                ReviewStatus::Approved,
                InboxStatusFilter::Approved,
                KeyCode::Char('a'),
                None,
                "Review is already closed.",
            ),
            (
                "approved review blocks A",
                ReviewStatus::Approved,
                InboxStatusFilter::Approved,
                KeyCode::Char('A'),
                None,
                "Review is already closed.",
            ),
            (
                "archived review blocks A",
                ReviewStatus::Archived,
                InboxStatusFilter::Archived,
                KeyCode::Char('A'),
                None,
                "Review is already closed.",
            ),
            (
                "archived review with stale AwaitingTriage blocks x",
                ReviewStatus::Archived,
                InboxStatusFilter::Archived,
                KeyCode::Char('x'),
                Some(ReviewAuditSummary {
                    audit_id: "aud_9".to_string(),
                    status: ReviewAuditStatus::AwaitingTriage,
                    ..Default::default()
                }),
                "Cannot cancel an audit on a closed review.",
            ),
            (
                "approved review blocks D",
                ReviewStatus::Approved,
                InboxStatusFilter::Approved,
                KeyCode::Char('D'),
                None,
                "Workflow is already completed. Run krakozhia review delete <id> to remove snapshots.",
            ),
            (
                "archived review blocks D",
                ReviewStatus::Archived,
                InboxStatusFilter::Archived,
                KeyCode::Char('D'),
                None,
                "Workflow is already completed. Run krakozhia review delete <id> to remove snapshots.",
            ),
        ];
        for (name, status, tab, code, audit_summary, expected_msg) in closed_cases {
            let mut state = make_inbox(audit_summary);
            state.inbox.reviews[0].review.status = status;
            state.inbox.set_status_filter(tab);
            let effects = handle_key_event(&mut state, key(code));
            assert!(effects.is_empty(), "{name}: {effects:?}");
            assert!(state.modal.is_none(), "{name}: opened modal");
            assert_eq!(
                state.toast.as_ref().map(|t| (t.level, t.message.as_str())),
                Some((ToastLevel::Info, expected_msg)),
                "{name}"
            );
        }

        // Switching into a completed-capable tab emits RefreshCompleted; switching into Open does not.
        let mut tab_state = make_inbox(None);
        assert!(handle_key_event(&mut tab_state, key(KeyCode::Tab)).is_empty());
        assert_eq!(tab_state.inbox.status_filter, InboxStatusFilter::Open);
        assert!(handle_key_event(&mut tab_state, key(KeyCode::Tab)).is_empty());
        assert_eq!(tab_state.inbox.status_filter, InboxStatusFilter::Changes);
        assert_eq!(
            handle_key_event(&mut tab_state, key(KeyCode::Tab)),
            vec![RuntimeEffect::RefreshCompleted]
        );
        assert_eq!(tab_state.inbox.status_filter, InboxStatusFilter::Approved);
    }

    #[test]
    fn detail_and_graph_ignore_removed_action_keys() {
        let mut state =
            state_with_findings(ReviewStatus::Open, Some(ReviewAuditStatus::Reviewing), true);
        if let Some(d) = state.detail.as_mut() {
            d.select_tab(DetailTab::Graph);
        }
        for code in [
            KeyCode::Char('a'),
            KeyCode::Char('A'),
            KeyCode::Char('R'),
            KeyCode::Char('D'),
            KeyCode::Char('v'),
            KeyCode::Char('u'),
            KeyCode::Char('x'),
            KeyCode::Char('o'),
            KeyCode::Char('p'),
        ] {
            let effects = handle_key_event(&mut state, key(code));
            assert!(
                effects.is_empty(),
                "detail key {code:?} emitted {effects:?}"
            );
            assert!(
                state.modal.is_none(),
                "detail key {code:?} opened modal {:?}",
                state.modal
            );
        }
    }

    #[test]
    fn overview_keys_scroll_and_open_design_doc() {
        let mut state = state_with_findings(ReviewStatus::Open, None, false);
        if let Some(d) = state.detail.as_mut() {
            d.select_tab(DetailTab::Overview);
        }
        let cases = [
            (KeyCode::Char('j'), 1),
            (KeyCode::Down, 2),
            (KeyCode::Char('k'), 1),
            (KeyCode::Up, 0),
            (KeyCode::PageDown, PAGE_STEP),
            (KeyCode::PageUp, 0),
            (KeyCode::Char('G'), usize::MAX),
            (KeyCode::Char('g'), 0),
            (KeyCode::End, usize::MAX),
            (KeyCode::Home, 0),
        ];
        for (code, expected) in cases {
            let _ = handle_key_event(&mut state, key(code));
            assert_eq!(
                state.detail.as_ref().map(|d| d.overview_scroll),
                Some(expected),
                "overview key {code:?}"
            );
        }

        let _ = handle_key_event(&mut state, key(KeyCode::Char('d')));
        assert_eq!(state.modal, Some(ModalState::DesignDoc { scroll: 0 }));
        assert_eq!(state.focus, FocusPane::Modal);
    }
}
