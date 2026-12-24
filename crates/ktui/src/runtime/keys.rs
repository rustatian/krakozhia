use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ktui::api::{
    ReviewAuditMode, ReviewFindingHumanDecision, ReviewStatus, run_effective_node_key,
};
use ktui::state::{
    AppState, DetailState, DetailTab, FindingsPane, FocusPane, InboxStatusFilter, ModalState,
    PromptsPane, Route, ToastLevel, approve_disabled_reason, build_review_graph_layout,
    can_approve_summary, can_interact_with_fix_queue, is_blocking_audit_status,
};
use ktui::ui::findings::{queue_counts, visible_findings};
use ktui::ui::graph::flattened_nodes;

use super::{ExternalUrlKind, RuntimeEffect};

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
fn step_scroll_offset(current: usize, key: KeyEvent, allow_ctrl_du: bool) -> Option<usize> {
    let next = match key.code {
        KeyCode::Down | KeyCode::Char('j') => current.saturating_add(1),
        KeyCode::Up | KeyCode::Char('k') => current.saturating_sub(1),
        KeyCode::PageDown => current.saturating_add(PAGE_STEP),
        KeyCode::PageUp => current.saturating_sub(PAGE_STEP),
        KeyCode::Char('d') if allow_ctrl_du && key.modifiers.contains(KeyModifiers::CONTROL) => {
            current.saturating_add(PAGE_STEP)
        }
        KeyCode::Char('u') if allow_ctrl_du && key.modifiers.contains(KeyModifiers::CONTROL) => {
            current.saturating_sub(PAGE_STEP)
        }
        KeyCode::Home => 0,
        KeyCode::End => usize::MAX,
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
        ModalState::Prompts {
            loading,
            error,
            mut pane,
            mut selected_index,
            mut scroll,
            prompts,
        } => {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => {
                    close_focus(state);
                    return;
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    pane = pane.toggle();
                }
                _ => match pane {
                    PromptsPane::List => {
                        if let Some(next) = step_list_index(selected_index, prompts.len(), key)
                            && next != selected_index
                        {
                            selected_index = next;
                            scroll = 0;
                        }
                    }
                    PromptsPane::Body => {
                        if let Some(next) = step_scroll_offset(scroll, key, true) {
                            scroll = next;
                        }
                    }
                },
            }
            state.modal = Some(ModalState::Prompts {
                loading,
                error,
                pane,
                selected_index,
                scroll,
                prompts,
            });
        }
        ModalState::ConfirmDelete { review_id, title } => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                close_focus(state);
                effects.push(RuntimeEffect::DeleteReview { review_id });
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => close_focus(state),
            _ => state.modal = Some(ModalState::ConfirmDelete { review_id, title }),
        },
        ModalState::ConfirmApprove { review_id, title } => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                let expected_revision = state
                    .detail
                    .as_ref()
                    .and_then(|d| d.detail.as_ref())
                    .filter(|d| d.review.id == review_id)
                    .map_or(0, |d| d.review.current_revision);
                close_focus(state);
                effects.push(RuntimeEffect::ApproveReview {
                    review_id,
                    expected_revision,
                });
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => close_focus(state),
            _ => state.modal = Some(ModalState::ConfirmApprove { review_id, title }),
        },
        ModalState::StartAudit {
            mut mode,
            mut base_revision,
        } => match key.code {
            KeyCode::Esc => close_focus(state),
            KeyCode::Tab | KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') => {
                mode = if mode == ReviewAuditMode::Delta {
                    ReviewAuditMode::Full
                } else {
                    ReviewAuditMode::Delta
                };
                state.modal = Some(ModalState::StartAudit {
                    mode,
                    base_revision,
                });
            }
            KeyCode::Char('+') | KeyCode::Up | KeyCode::Char('k') => {
                base_revision = base_revision.saturating_add(1);
                state.modal = Some(ModalState::StartAudit {
                    mode,
                    base_revision,
                });
            }
            KeyCode::Char('-') | KeyCode::Down | KeyCode::Char('j') => {
                base_revision = base_revision.saturating_sub(1).max(0);
                state.modal = Some(ModalState::StartAudit {
                    mode,
                    base_revision,
                });
            }
            KeyCode::Enter => {
                close_focus(state);
                if let Some(detail_state) = state.detail.as_ref()
                    && let Some(detail) = detail_state.detail.as_ref()
                {
                    effects.push(RuntimeEffect::StartAudit {
                        review_id: detail.review.id.clone(),
                        revision: detail.revision.revision,
                        mode,
                        base_revision,
                    });
                } else if let Some(summary) = state.inbox.selected_review() {
                    effects.push(RuntimeEffect::StartAudit {
                        review_id: summary.review.id.clone(),
                        revision: summary.review.current_revision,
                        mode,
                        base_revision,
                    });
                }
            }
            _ => {
                state.modal = Some(ModalState::StartAudit {
                    mode,
                    base_revision,
                });
            }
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
        ModalState::DesignDoc { mut scroll } => match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'd') => close_focus(state),
            KeyCode::Down | KeyCode::Char('j') => {
                scroll = scroll.saturating_add(1);
                state.modal = Some(ModalState::DesignDoc { scroll });
            }
            KeyCode::Up | KeyCode::Char('k') => {
                scroll = scroll.saturating_sub(1);
                state.modal = Some(ModalState::DesignDoc { scroll });
            }
            KeyCode::PageDown => {
                scroll = scroll.saturating_add(10);
                state.modal = Some(ModalState::DesignDoc { scroll });
            }
            KeyCode::PageUp => {
                scroll = scroll.saturating_sub(10);
                state.modal = Some(ModalState::DesignDoc { scroll });
            }
            _ => state.modal = Some(ModalState::DesignDoc { scroll }),
        },
        ModalState::SubmitFixPlan {
            queued_count,
            mut use_queued,
        } => match key.code {
            KeyCode::Esc => close_focus(state),
            KeyCode::Tab | KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k') => {
                use_queued = !use_queued;
                state.modal = Some(ModalState::SubmitFixPlan {
                    queued_count,
                    use_queued,
                });
            }
            KeyCode::Enter => {
                close_focus(state);
                if let Some(detail) = state.detail.as_ref().and_then(|d| d.detail.as_ref())
                    && let Some(audit) = detail.latest_audit.as_ref()
                {
                    effects.push(RuntimeEffect::SubmitFixPlan {
                        review_id: detail.review.id.clone(),
                        audit_id: audit.audit.id.clone(),
                        use_queued,
                    });
                }
            }
            _ => {
                state.modal = Some(ModalState::SubmitFixPlan {
                    queued_count,
                    use_queued,
                });
            }
        },
        ModalState::RevisionPicker { mut selected_index } => {
            let max_entries = state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map_or(0, |d| d.revisions.len());
            match key.code {
                KeyCode::Esc => close_focus(state),
                KeyCode::Down | KeyCode::Char('j') => {
                    if max_entries > 0 {
                        selected_index = (selected_index + 1).min(max_entries - 1);
                    }
                    state.modal = Some(ModalState::RevisionPicker { selected_index });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    selected_index = selected_index.saturating_sub(1);
                    state.modal = Some(ModalState::RevisionPicker { selected_index });
                }
                KeyCode::Enter => {
                    close_focus(state);
                    confirm_revision_picker(state, selected_index, effects);
                }
                _ => {
                    state.modal = Some(ModalState::RevisionPicker { selected_index });
                }
            }
        }
    }
}

pub(super) fn switch_inbox_tab(
    state: &mut AppState,
    next: InboxStatusFilter,
    effects: &mut Vec<RuntimeEffect>,
) {
    state.inbox.set_status_filter(next);
    if !state.inbox.can_project_from_workspace(next) {
        state.inbox.loading = true;
        effects.push(RuntimeEffect::FetchListReviews { filter: next });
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

pub(super) fn confirm_revision_picker(
    state: &mut AppState,
    selected_index: usize,
    effects: &mut Vec<RuntimeEffect>,
) {
    if let Some(detail_state) = state.detail.as_mut()
        && let Some(detail) = detail_state.detail.as_ref()
        && let Some(rev) = detail.revisions.get(selected_index)
    {
        let review_id = detail.review.id.clone();
        detail_state.viewed_revision = rev.revision;
        detail_state.follow_latest = rev.revision >= detail.review.current_revision;
        detail_state.pending_revision_notice = None;
        effects.push(RuntimeEffect::FetchReview {
            review_id,
            revision: rev.revision,
        });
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
        KeyCode::Char('/') => {
            state.modal = Some(ModalState::Search {
                query: state.inbox.search_query.clone(),
            });
            state.focus = FocusPane::Modal;
        }
        KeyCode::Enter => open_selected_inbox_review(state, effects),
        KeyCode::Char('a') => {
            if let Some(summary) = state.inbox.selected_review() {
                if can_approve_summary(summary) {
                    effects.push(RuntimeEffect::ApproveReview {
                        review_id: summary.review.id.clone(),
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
                effects.push(RuntimeEffect::UpdateReviewStatus {
                    review_id: summary.review.id.clone(),
                    status: ReviewStatus::Archived,
                    expected_revision: summary.review.current_revision,
                });
            }
        }
        KeyCode::Char('x') => {
            if let Some(summary) = state.inbox.selected_review() {
                if let Some(audit) = summary.audit_summary.as_ref()
                    && is_blocking_audit_status(audit.status)
                    && !audit.audit_id.trim().is_empty()
                {
                    effects.push(RuntimeEffect::CancelAudit {
                        audit_id: audit.audit_id.clone(),
                    });
                } else {
                    state.set_toast(ToastLevel::Info, "No running audit to cancel.");
                }
            }
        }
        KeyCode::Char('D') => {
            if let Some(summary) = state.inbox.selected_review() {
                state.modal = Some(ModalState::ConfirmDelete {
                    review_id: summary.review.id.clone(),
                    title: summary.review.title.clone(),
                });
                state.focus = FocusPane::Modal;
            }
        }
        _ => {}
    }
}

fn handle_detail_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    match key.code {
        KeyCode::Esc => {
            state.route = Route::Inbox;
            state.detail = None;
            state.focus = FocusPane::Main;
            effects.push(RuntimeEffect::BackToInbox);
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
        KeyCode::Char('v') => {
            if let Some(detail_state) = state.detail.as_ref()
                && let Some(detail) = detail_state.detail.as_ref()
            {
                let selected_index = detail
                    .revisions
                    .iter()
                    .position(|r| r.revision == detail_state.viewed_revision)
                    .unwrap_or_else(|| detail.revisions.len().saturating_sub(1));
                state.modal = Some(ModalState::RevisionPicker { selected_index });
                state.focus = FocusPane::Modal;
            }
            return;
        }
        KeyCode::Char('a') => {
            if let Some(detail) = state.detail.as_ref().and_then(|d| d.detail.as_ref()) {
                if let Some(reason) = approve_disabled_reason(detail) {
                    state.set_toast(ToastLevel::Warning, reason);
                } else {
                    state.modal = Some(ModalState::ConfirmApprove {
                        review_id: detail.review.id.clone(),
                        title: detail.review.title.clone(),
                    });
                    state.focus = FocusPane::Modal;
                }
            }
            return;
        }
        KeyCode::Char('R') => {
            if let Some(detail) = state.detail.as_ref().and_then(|d| d.detail.as_ref()) {
                effects.push(RuntimeEffect::UpdateReviewStatus {
                    review_id: detail.review.id.clone(),
                    status: ReviewStatus::Open,
                    expected_revision: detail.review.current_revision,
                });
            }
            return;
        }
        KeyCode::Char('A') => {
            if let Some(detail) = state.detail.as_ref().and_then(|d| d.detail.as_ref()) {
                effects.push(RuntimeEffect::UpdateReviewStatus {
                    review_id: detail.review.id.clone(),
                    status: ReviewStatus::Archived,
                    expected_revision: detail.review.current_revision,
                });
            }
            return;
        }
        KeyCode::Char('D') => {
            if let Some(detail) = state.detail.as_ref().and_then(|d| d.detail.as_ref()) {
                state.modal = Some(ModalState::ConfirmDelete {
                    review_id: detail.review.id.clone(),
                    title: detail.review.title.clone(),
                });
                state.focus = FocusPane::Modal;
            }
            return;
        }
        KeyCode::Char('u') => {
            let base_revision = state
                .detail
                .as_ref()
                .map_or(0, |d| d.viewed_revision.saturating_sub(1));
            state.modal = Some(ModalState::StartAudit {
                mode: ReviewAuditMode::Full,
                base_revision,
            });
            state.focus = FocusPane::Modal;
            return;
        }
        KeyCode::Char('x') => {
            if let Some(detail) = state.detail.as_ref().and_then(|d| d.detail.as_ref())
                && let Some(audit) = detail.latest_audit.as_ref()
            {
                if is_blocking_audit_status(audit.audit.status) {
                    effects.push(RuntimeEffect::CancelAudit {
                        audit_id: audit.audit.id.clone(),
                    });
                } else {
                    state.set_toast(ToastLevel::Info, "No running audit to cancel.");
                }
            }
            return;
        }
        KeyCode::Char('o') => {
            let (url, kind) = state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map_or((None, ExternalUrlKind::Temporal), |detail| {
                    if !detail.audit_workflow_url.is_empty() {
                        (
                            Some(detail.audit_workflow_url.clone()),
                            ExternalUrlKind::Temporal,
                        )
                    } else if let Some(audit) = detail.latest_audit.as_ref()
                        && !audit.workflow_url.is_empty()
                    {
                        (Some(audit.workflow_url.clone()), ExternalUrlKind::Temporal)
                    } else if !detail.url.is_empty() {
                        (Some(detail.url.clone()), ExternalUrlKind::Review)
                    } else {
                        (None, ExternalUrlKind::Temporal)
                    }
                });
            effects.push(RuntimeEffect::OpenExternalUrl { url, kind });
            return;
        }
        KeyCode::Char('p') => {
            if let Some(detail) = state.detail.as_ref().and_then(|d| d.detail.as_ref())
                && let Some(audit) = detail.latest_audit.as_ref()
            {
                state.modal = Some(ModalState::Prompts {
                    loading: true,
                    error: None,
                    pane: PromptsPane::List,
                    selected_index: 0,
                    scroll: 0,
                    prompts: Vec::new(),
                });
                state.focus = FocusPane::Modal;
                effects.push(RuntimeEffect::FetchPrompts {
                    audit_id: audit.audit.id.clone(),
                });
            } else {
                state.set_toast(ToastLevel::Info, "No audit prompts yet.");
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
        DetailTab::Graph => handle_graph_key(state, key, effects),
        DetailTab::Findings => handle_findings_key(state, key, effects),
        DetailTab::Overview => handle_overview_key(state, key),
    }
}

fn handle_graph_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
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
        KeyCode::Char('r') => {
            if current.can_retry {
                let node_key = current.node_key.clone();
                let audit_id = audit.audit.id.clone();
                let reviewer = audit
                    .runs
                    .iter()
                    .find(|run| run_effective_node_key(run) == node_key)
                    .map_or_else(|| node_key.clone(), |run| run.reviewer.clone());
                effects.push(RuntimeEffect::RetryAuditRun {
                    audit_id,
                    node_key,
                    reviewer,
                });
            } else {
                state.set_toast(ToastLevel::Info, "Selected node cannot be retried.");
            }
        }
        _ => {}
    }
}

fn require_fix_queue_writable(state: &mut AppState) -> Option<String> {
    let detail_state = state.detail.as_ref()?;
    let detail = detail_state.detail.as_ref()?;
    let Some(audit) = detail.latest_audit.as_ref() else {
        state.set_toast(ToastLevel::Info, "No audit available for fix queue.");
        return None;
    };
    let counts = queue_counts(detail_state);
    if !can_interact_with_fix_queue(
        detail.review.status,
        audit.audit.status,
        counts.eligible,
        detail.agent_online,
    ) {
        state.set_toast(ToastLevel::Warning, "Fix queue is read-only.");
        return None;
    }
    Some(audit.audit.id.clone())
}

fn handle_findings_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    let Some(detail_state) = state.detail.as_ref() else {
        return;
    };
    let findings = visible_findings(detail_state);
    let selected_id = findings
        .get(
            detail_state
                .selected_finding_index
                .min(findings.len().saturating_sub(1)),
        )
        .map(|f| f.id);
    let review_id = detail_state.review_id.clone();
    let finding_count = findings.len();

    match key.code {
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
        KeyCode::Char('f') | KeyCode::Char('s') | KeyCode::Char('0') => {
            if require_fix_queue_writable(state).is_none() {
                return;
            }
            let decision = match key.code {
                KeyCode::Char('f') => ReviewFindingHumanDecision::Approved,
                KeyCode::Char('s') => ReviewFindingHumanDecision::Rejected,
                _ => ReviewFindingHumanDecision::Pending,
            };
            if let Some(finding_id) = selected_id {
                effects.push(RuntimeEffect::SetFindingDecision {
                    finding_id,
                    decision,
                });
            }
        }
        KeyCode::Char('S') => {
            let Some(audit_id) = require_fix_queue_writable(state) else {
                return;
            };
            effects.push(RuntimeEffect::StageConfirmed {
                review_id,
                audit_id,
            });
        }
        KeyCode::Char('F') => {
            if require_fix_queue_writable(state).is_none() {
                return;
            }
            if let Some(detail_state) = state.detail.as_ref() {
                let counts = queue_counts(detail_state);
                state.modal = Some(ModalState::SubmitFixPlan {
                    queued_count: counts.approved,
                    use_queued: counts.approved > 0,
                });
                state.focus = FocusPane::Modal;
            }
        }
        _ => {
            if let Some(detail_state) = state.detail.as_mut() {
                match detail_state.findings_pane {
                    FindingsPane::List => {
                        if let Some(next) =
                            step_list_index(detail_state.selected_finding_index, finding_count, key)
                            && next != detail_state.selected_finding_index
                        {
                            detail_state.selected_finding_index = next;
                            detail_state.detail_scroll = 0;
                        }
                    }
                    FindingsPane::Detail => {
                        if let Some(next) =
                            step_scroll_offset(detail_state.detail_scroll, key, false)
                        {
                            detail_state.detail_scroll = next;
                        }
                    }
                }
            }
        }
    }
}

fn handle_overview_key(state: &mut AppState, key: KeyEvent) {
    if key.code == KeyCode::Char('d') {
        state.modal = Some(ModalState::DesignDoc { scroll: 0 });
        state.focus = FocusPane::Modal;
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use ktui::api::{
        AuditPromptRecord, Review, ReviewAudit, ReviewAuditDetailResponse, ReviewAuditPromptPhase,
        ReviewAuditStatus, ReviewDetail, ReviewFinding, ReviewFindingCategory,
        ReviewFindingLikelihood, ReviewFindingSeverity, ReviewFindingSide,
        ReviewFindingTriageStatus, ReviewRevision, ReviewRevisionInfo, RevisionStatus,
        SnapshotOrigin,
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
        agent_online: bool,
    ) -> AppState {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = DetailState::new("rev_1");
        detail.select_tab(DetailTab::Findings);
        detail.apply_detail(ReviewDetail {
            url: String::new(),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online,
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
                impact_md: String::new(),
                tests: Vec::new(),
                diagram: None,
                diagram_mermaid: String::new(),
                guidance_from_revision: 0,
                snapshot_origin: SnapshotOrigin::Commit,
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(),
            },
            files: Vec::new(),
            files_meta: Vec::new(),
            latest_audit: audit_status.map(|status| ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    mode: ReviewAuditMode::Full,
                    base_revision: 0,
                    workflow_id: String::new(),
                    workflow_run_id: String::new(),
                    status,
                    triage_summary_md: String::new(),
                    error_message: String::new(),
                    graph_edges: Vec::new(),
                    created_at: ts(),
                    updated_at: ts(),
                },
                runs: Vec::new(),
                findings: vec![make_finding(77, 8)],
                workflow_url: String::new(),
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
    fn revision_picker_sets_follow_latest_false_for_older_and_true_for_latest() {
        let mut state = state_with_findings(ReviewStatus::Open, None, false);
        let _ = handle_key_event(&mut state, key(KeyCode::Char('v')));
        assert_eq!(
            state.modal,
            Some(ModalState::RevisionPicker { selected_index: 1 })
        );
        assert_eq!(state.focus, FocusPane::Modal);

        let _ = handle_key_event(&mut state, key(KeyCode::Char('k')));
        let old_effects = handle_key_event(&mut state, key(KeyCode::Enter));
        assert_eq!(
            old_effects,
            vec![RuntimeEffect::FetchReview {
                review_id: "rev_1".to_string(),
                revision: 1,
            }]
        );
        assert!(state.detail.as_ref().is_some_and(|d| !d.follow_latest));
        assert_eq!(state.detail.as_ref().map(|d| d.viewed_revision), Some(1));

        let _ = handle_key_event(&mut state, key(KeyCode::Char('v')));
        let _ = handle_key_event(&mut state, key(KeyCode::Char('j')));
        let latest_effects = handle_key_event(&mut state, key(KeyCode::Enter));
        assert_eq!(
            latest_effects,
            vec![RuntimeEffect::FetchReview {
                review_id: "rev_1".to_string(),
                revision: 2,
            }]
        );
        assert!(state.detail.as_ref().is_some_and(|d| d.follow_latest));
    }

    #[test]
    fn findings_f_queues_fix_without_quitting_and_q_quits() {
        let mut state = state_with_findings(
            ReviewStatus::Open,
            Some(ReviewAuditStatus::AwaitingHuman),
            true,
        );
        let queue_effects = handle_key_event(&mut state, key(KeyCode::Char('f')));
        assert_eq!(
            queue_effects,
            vec![RuntimeEffect::SetFindingDecision {
                finding_id: 77,
                decision: ReviewFindingHumanDecision::Approved,
            }]
        );

        let quit_effects = handle_key_event(&mut state, key(KeyCode::Char('q')));
        assert_eq!(quit_effects, vec![RuntimeEffect::Quit]);
    }

    #[test]
    fn fix_queue_keys_are_blocked_when_read_only_or_without_audit() {
        let cases = [
            (
                "awaiting triage while agent online",
                ReviewStatus::Open,
                Some(ReviewAuditStatus::AwaitingTriage),
                true,
            ),
            (
                "approved review",
                ReviewStatus::Approved,
                Some(ReviewAuditStatus::AwaitingHuman),
                false,
            ),
            ("no audit loaded", ReviewStatus::Open, None, false),
        ];

        for (name, review_status, audit_status, agent_online) in cases {
            for code in [
                KeyCode::Char('f'),
                KeyCode::Char('s'),
                KeyCode::Char('0'),
                KeyCode::Char('S'),
                KeyCode::Char('F'),
            ] {
                let mut state = state_with_findings(review_status, audit_status, agent_online);
                let effects = handle_key_event(&mut state, key(code));
                assert!(
                    effects.is_empty(),
                    "case '{name}' key '{code:?}' emitted {effects:?}"
                );
                assert!(
                    state.modal.is_none(),
                    "case '{name}' key '{code:?}' opened modal"
                );
                assert!(
                    state.toast.is_some(),
                    "case '{name}' key '{code:?}' missing warning toast"
                );
            }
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

        let fx_queue = handle_key_event(&mut state, key(KeyCode::Char('f')));
        assert_eq!(
            fx_queue,
            vec![RuntimeEffect::SetFindingDecision {
                finding_id: 101,
                decision: ReviewFindingHumanDecision::Approved,
            }]
        );
        let fx_skip = handle_key_event(&mut state, key(KeyCode::Char('s')));
        assert_eq!(
            fx_skip,
            vec![RuntimeEffect::SetFindingDecision {
                finding_id: 101,
                decision: ReviewFindingHumanDecision::Rejected,
            }]
        );
        let fx_reset = handle_key_event(&mut state, key(KeyCode::Char('0')));
        assert_eq!(
            fx_reset,
            vec![RuntimeEffect::SetFindingDecision {
                finding_id: 101,
                decision: ReviewFindingHumanDecision::Pending,
            }]
        );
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
    fn prompts_modal_tab_switches_pane_and_routes_navigation_keys() {
        let mut state = AppState::new();
        state.modal = Some(ModalState::Prompts {
            loading: false,
            error: None,
            pane: PromptsPane::List,
            selected_index: 0,
            scroll: 0,
            prompts: (0..10)
                .map(|i| AuditPromptRecord {
                    id: i,
                    audit_id: "aud_1".to_string(),
                    node_key: format!("r{i}"),
                    attempt: 1,
                    phase: ReviewAuditPromptPhase::Pass1,
                    prompt_md: String::new(),
                    injected_context: Vec::new(),
                    created_at: ts(),
                })
                .collect(),
        });
        state.focus = FocusPane::Modal;

        let _ = handle_key_event(&mut state, key(KeyCode::Tab));
        let body_cases = [
            (KeyCode::Char('j'), 1),
            (KeyCode::Down, 2),
            (KeyCode::Char('k'), 1),
            (KeyCode::Up, 0),
            (KeyCode::PageDown, PAGE_STEP),
            (KeyCode::PageUp, 0),
            (KeyCode::End, usize::MAX),
            (KeyCode::Home, 0),
        ];
        for (code, expected_scroll) in body_cases {
            let _ = handle_key_event(&mut state, key(code));
            assert!(
                matches!(
                    state.modal,
                    Some(ModalState::Prompts {
                        pane: PromptsPane::Body,
                        selected_index: 0,
                        scroll,
                        ..
                    }) if scroll == expected_scroll
                ),
                "body key {code:?} produced wrong state: {:?}",
                state.modal
            );
        }

        let _ = handle_key_event(
            &mut state,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        );
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts { scroll, .. }) if scroll == PAGE_STEP
        ));
        let _ = handle_key_event(
            &mut state,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts { scroll: 0, .. })
        ));
        let _ = handle_key_event(&mut state, key(KeyCode::Char('J')));
        let _ = handle_key_event(&mut state, key(KeyCode::Char('K')));
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts { scroll: 0, .. })
        ));

        let _ = handle_key_event(&mut state, key(KeyCode::PageDown));
        let _ = handle_key_event(&mut state, key(KeyCode::BackTab));
        let _ = handle_key_event(&mut state, key(KeyCode::Char('j')));
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts {
                pane: PromptsPane::List,
                selected_index: 1,
                scroll: 0,
                ..
            })
        ));
        let _ = handle_key_event(&mut state, key(KeyCode::PageDown));
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts {
                selected_index: 9,
                scroll: 0,
                ..
            })
        ));
        let _ = handle_key_event(&mut state, key(KeyCode::Home));
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts {
                selected_index: 0,
                scroll: 0,
                ..
            })
        ));
        let _ = handle_key_event(&mut state, key(KeyCode::End));
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts {
                selected_index: 9,
                scroll: 0,
                ..
            })
        ));
    }

    #[test]
    fn handle_inbox_x_d_r_and_u_enforce_control_plane_rules() {
        use ktui::api::{ReviewAuditSummary, ReviewSummary};

        let make_inbox = |audit_summary: Option<ReviewAuditSummary>| {
            let mut state = AppState::new();
            state.inbox.reviews = vec![ReviewSummary {
                url: String::new(),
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
    }
}
