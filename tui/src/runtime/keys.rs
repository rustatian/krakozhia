use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use krakozhia_tui::api::CreateReviewCommentParams;
use krakozhia_tui::diff::{DiffDocument, DiffLineKind, DisplayRow, build_folded_rows};
use krakozhia_tui::pb;
use krakozhia_tui::state::{
    AppState, ComposerState, ComposerTarget, DetailState, DetailTab, FileCacheKey, FocusPane,
    InboxStatusFilter, ModalState, PendingJump, PendingLeaveAction, Route, ToastLevel,
    approve_disabled_reason, build_review_graph_layout, can_approve_summary,
    can_interact_with_fix_queue, is_blocking_audit_status,
};
use krakozhia_tui::ui::changes::{
    TreeRow, active_files_meta, build_tree_rows, resolve_line_row, selected_file_meta,
};
use krakozhia_tui::ui::findings::{queue_counts, visible_findings};
use krakozhia_tui::ui::graph::flattened_nodes;

use super::{ExternalUrlKind, RuntimeEffect};

fn request_quit(state: &mut AppState, effects: &mut Vec<RuntimeEffect>) {
    if state.has_unsaved_drafts() {
        state.modal = Some(ModalState::UnsavedDrafts {
            action: PendingLeaveAction::Quit,
        });
        state.focus = FocusPane::Modal;
    } else {
        effects.push(RuntimeEffect::Quit);
    }
}

fn request_back_to_inbox(state: &mut AppState, effects: &mut Vec<RuntimeEffect>) {
    if state.has_unsaved_drafts() {
        state.modal = Some(ModalState::UnsavedDrafts {
            action: PendingLeaveAction::BackToInbox,
        });
        state.focus = FocusPane::Modal;
    } else {
        state.route = Route::Inbox;
        state.detail = None;
        state.focus = FocusPane::Main;
        effects.push(RuntimeEffect::BackToInbox);
    }
}

pub(super) fn handle_key_event(state: &mut AppState, key: KeyEvent) -> Vec<RuntimeEffect> {
    let mut effects = Vec::new();
    if key.kind == KeyEventKind::Release {
        return effects;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        request_quit(state, &mut effects);
        return effects;
    }

    if state.modal.is_some() {
        handle_modal_key(state, key, &mut effects);
        return effects;
    }

    if matches!(&state.route, Route::Detail { .. })
        && state.detail.as_ref().is_some_and(|d| d.composer.is_some())
    {
        handle_composer_key(state, key, &mut effects);
        return effects;
    }

    if matches!(&state.route, Route::Detail { .. })
        && state
            .detail
            .as_ref()
            .is_some_and(|d| d.file_filter_active && d.active_tab == DetailTab::Changes)
    {
        handle_file_filter_key(state, key, &mut effects);
        return effects;
    }

    if key.code == KeyCode::Char('q') {
        request_quit(state, &mut effects);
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
            mut selected_index,
            mut scroll,
            prompts,
        } => match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => close_focus(state),
            KeyCode::Down | KeyCode::Char('j') => {
                if !prompts.is_empty() {
                    let next = (selected_index + 1).min(prompts.len() - 1);
                    if next != selected_index {
                        selected_index = next;
                        scroll = 0;
                    }
                }
                state.modal = Some(ModalState::Prompts {
                    loading,
                    error,
                    selected_index,
                    scroll,
                    prompts,
                });
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let next = selected_index.saturating_sub(1);
                if next != selected_index {
                    selected_index = next;
                    scroll = 0;
                }
                state.modal = Some(ModalState::Prompts {
                    loading,
                    error,
                    selected_index,
                    scroll,
                    prompts,
                });
            }
            KeyCode::PageDown | KeyCode::Char('J') => {
                scroll = scroll.saturating_add(8);
                state.modal = Some(ModalState::Prompts {
                    loading,
                    error,
                    selected_index,
                    scroll,
                    prompts,
                });
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                scroll = scroll.saturating_add(8);
                state.modal = Some(ModalState::Prompts {
                    loading,
                    error,
                    selected_index,
                    scroll,
                    prompts,
                });
            }
            KeyCode::PageUp | KeyCode::Char('K') => {
                scroll = scroll.saturating_sub(8);
                state.modal = Some(ModalState::Prompts {
                    loading,
                    error,
                    selected_index,
                    scroll,
                    prompts,
                });
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                scroll = scroll.saturating_sub(8);
                state.modal = Some(ModalState::Prompts {
                    loading,
                    error,
                    selected_index,
                    scroll,
                    prompts,
                });
            }
            _ => {
                state.modal = Some(ModalState::Prompts {
                    loading,
                    error,
                    selected_index,
                    scroll,
                    prompts,
                });
            }
        },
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
                mode = if mode == pb::AuditMode::Delta {
                    pb::AuditMode::Full
                } else {
                    pb::AuditMode::Delta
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
        ModalState::UnsavedDrafts { action } => match key.code {
            KeyCode::Char('d' | 'D') | KeyCode::Enter => {
                close_focus(state);
                if let Some(detail) = state.detail.as_mut() {
                    detail.composer = None;
                }
                match action {
                    PendingLeaveAction::Quit => effects.push(RuntimeEffect::Quit),
                    PendingLeaveAction::BackToInbox => {
                        state.route = Route::Inbox;
                        state.detail = None;
                        effects.push(RuntimeEffect::BackToInbox);
                    }
                    PendingLeaveAction::DiscardComposer => {}
                }
            }
            KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                state.focus = if state.detail.as_ref().is_some_and(|d| d.composer.is_some()) {
                    FocusPane::Composer
                } else {
                    FocusPane::Main
                };
            }
            _ => state.modal = Some(ModalState::UnsavedDrafts { action }),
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
        ModalState::RevisionPicker {
            compare,
            mut selected_index,
        } => {
            let max_entries = state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map_or(0, |d| d.revisions.len() + usize::from(compare));
            match key.code {
                KeyCode::Esc => close_focus(state),
                KeyCode::Down | KeyCode::Char('j') => {
                    if max_entries > 0 {
                        selected_index = (selected_index + 1).min(max_entries - 1);
                    }
                    state.modal = Some(ModalState::RevisionPicker {
                        compare,
                        selected_index,
                    });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    selected_index = selected_index.saturating_sub(1);
                    state.modal = Some(ModalState::RevisionPicker {
                        compare,
                        selected_index,
                    });
                }
                KeyCode::Enter => {
                    close_focus(state);
                    if let Some(detail_state) = state.detail.as_mut()
                        && let Some(detail) = detail_state.detail.as_ref()
                    {
                        let review_id = detail.review.id.clone();
                        if compare {
                            let next_compare = if selected_index == 0 {
                                0
                            } else {
                                detail
                                    .revisions
                                    .get(selected_index - 1)
                                    .map_or(0, |r| r.revision)
                            };
                            detail_state.compare_revision = next_compare;
                            detail_state.selected_file_index = 0;
                            detail_state.diff_scroll = 0;
                            detail_state.pending_jump = None;
                            effects.push(RuntimeEffect::FetchReview {
                                review_id,
                                revision: detail_state.viewed_revision,
                                compare_revision: next_compare,
                            });
                        } else if let Some(rev) = detail.revisions.get(selected_index) {
                            detail_state.viewed_revision = rev.revision;
                            detail_state.selected_file_index = 0;
                            detail_state.diff_scroll = 0;
                            detail_state.pending_jump = None;
                            detail_state.pending_revision_notice = None;
                            effects.push(RuntimeEffect::FetchReview {
                                review_id,
                                revision: rev.revision,
                                compare_revision: detail_state.compare_revision,
                            });
                        }
                    }
                }
                _ => {
                    state.modal = Some(ModalState::RevisionPicker {
                        compare,
                        selected_index,
                    });
                }
            }
        }
    }
}

fn handle_composer_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    let Some(detail_state) = state.detail.as_mut() else {
        return;
    };
    let Some(composer) = detail_state.composer.as_mut() else {
        return;
    };

    if composer.submitting {
        return;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
        let body = composer.body.trim().to_string();
        if body.is_empty() {
            state.set_toast(ToastLevel::Warning, "Cannot submit an empty message.");
            return;
        }
        composer.submitting = true;
        let target = composer.target.clone();
        let review_id = detail_state.review_id.clone();
        let revision = detail_state.viewed_revision;

        match target.clone() {
            ComposerTarget::AskFinding {
                finding_id,
                audit_id,
            } => effects.push(RuntimeEffect::AskFinding {
                review_id,
                audit_id,
                finding_id,
                body_md: body,
            }),
            ComposerTarget::GeneralComment => effects.push(RuntimeEffect::CreateComment {
                target,
                params: CreateReviewCommentParams {
                    review_id,
                    revision,
                    parent_id: None,
                    file_path: String::new(),
                    side: pb::CommentSide::General,
                    start_line: 0,
                    end_line: 0,
                    code_snippet: String::new(),
                    body,
                    references: Vec::new(),
                },
            }),
            ComposerTarget::ThreadReply { parent_id } => {
                effects.push(RuntimeEffect::CreateComment {
                    target,
                    params: CreateReviewCommentParams {
                        review_id,
                        revision,
                        parent_id: Some(parent_id),
                        file_path: String::new(),
                        side: pb::CommentSide::General,
                        start_line: 0,
                        end_line: 0,
                        code_snippet: String::new(),
                        body,
                        references: Vec::new(),
                    },
                });
            }
            ComposerTarget::InlineComment {
                file_path,
                side,
                start_line,
                end_line,
                code_snippet,
            } => effects.push(RuntimeEffect::CreateComment {
                target,
                params: CreateReviewCommentParams {
                    review_id,
                    revision,
                    parent_id: None,
                    file_path,
                    side,
                    start_line,
                    end_line,
                    code_snippet,
                    body,
                    references: Vec::new(),
                },
            }),
        }
        return;
    }

    match key.code {
        KeyCode::Esc => {
            if composer.has_text() {
                state.modal = Some(ModalState::UnsavedDrafts {
                    action: PendingLeaveAction::DiscardComposer,
                });
                state.focus = FocusPane::Modal;
            } else {
                detail_state.composer = None;
                state.focus = FocusPane::Main;
            }
        }
        KeyCode::Enter => composer.body.push('\n'),
        KeyCode::Backspace => {
            composer.body.pop();
        }
        KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            composer.body.push(ch);
        }
        _ => {}
    }
}

fn handle_file_filter_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    let Some(detail_state) = state.detail.as_mut() else {
        return;
    };
    match key.code {
        KeyCode::Esc => {
            detail_state.file_filter.clear();
            detail_state.file_filter_active = false;
            detail_state.tree_cursor = 0;
        }
        KeyCode::Enter => {
            detail_state.file_filter_active = false;
            detail_state.tree_cursor = 0;
            effects.push(RuntimeEffect::EnsureSelectedFileLoaded);
        }
        KeyCode::Backspace => {
            detail_state.file_filter.pop();
            detail_state.tree_cursor = 0;
        }
        KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            detail_state.file_filter.push(ch);
            detail_state.tree_cursor = 0;
        }
        _ => {}
    }
}

fn switch_inbox_tab(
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
        KeyCode::Enter => {
            if let Some(summary) = state.inbox.selected_review() {
                let review_id = summary.review.id.clone();
                state.route = Route::Detail {
                    review_id: review_id.clone(),
                };
                state.detail = Some(DetailState::new(review_id.clone()));
                effects.push(RuntimeEffect::OpenDetail { review_id });
            }
        }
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
                        "Open review to resolve comments or wait for audit before approving.",
                    );
                }
            }
        }
        KeyCode::Char('A') => {
            if let Some(summary) = state.inbox.selected_review() {
                effects.push(RuntimeEffect::UpdateReviewStatus {
                    review_id: summary.review.id.clone(),
                    status: pb::ReviewStatus::Archived,
                    expected_revision: summary.review.current_revision,
                });
            }
        }
        KeyCode::Char('R') => {
            if let Some(summary) = state.inbox.selected_review() {
                effects.push(RuntimeEffect::UpdateReviewStatus {
                    review_id: summary.review.id.clone(),
                    status: pb::ReviewStatus::Open,
                    expected_revision: summary.review.current_revision,
                });
            }
        }
        KeyCode::Char('u') => {
            if let Some(summary) = state.inbox.selected_review() {
                let base_revision = summary.review.current_revision.saturating_sub(1);
                state.modal = Some(ModalState::StartAudit {
                    mode: pb::AuditMode::Full,
                    base_revision,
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
            request_back_to_inbox(state, effects);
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
                d.select_tab(DetailTab::Changes);
            }
            effects.push(RuntimeEffect::EnsureSelectedFileLoaded);
            return;
        }
        KeyCode::Char('4') => {
            if let Some(d) = state.detail.as_mut() {
                d.select_tab(DetailTab::OverviewDiscussion);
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
                    status: pb::ReviewStatus::Open,
                    expected_revision: detail.review.current_revision,
                });
            }
            return;
        }
        KeyCode::Char('A') => {
            if let Some(detail) = state.detail.as_ref().and_then(|d| d.detail.as_ref()) {
                effects.push(RuntimeEffect::UpdateReviewStatus {
                    review_id: detail.review.id.clone(),
                    status: pb::ReviewStatus::Archived,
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
                mode: pb::AuditMode::Full,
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
                        review_id: detail.review.id.clone(),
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
                    selected_index: 0,
                    scroll: 0,
                    prompts: Vec::new(),
                });
                state.focus = FocusPane::Modal;
                effects.push(RuntimeEffect::FetchPrompts {
                    review_id: detail.review.id.clone(),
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
        .map_or(DetailTab::Changes, |d| d.active_tab);
    match tab {
        DetailTab::Graph => handle_graph_key(state, key, effects),
        DetailTab::Findings => handle_findings_key(state, key, effects),
        DetailTab::Changes => handle_changes_key(state, key, effects),
        DetailTab::OverviewDiscussion => handle_overview_key(state, key, effects),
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
        KeyCode::Enter => {
            if current.can_filter_findings {
                let node_key = current.node_key.clone();
                detail_state.findings_node_filter = Some(node_key);
                detail_state.selected_finding_index = 0;
                detail_state.detail_scroll = 0;
                detail_state.select_tab(DetailTab::Findings);
            } else {
                state.set_toast(
                    ToastLevel::Info,
                    "Only completed reviewer or specialist nodes filter Findings.",
                );
            }
        }
        KeyCode::Char('r') => {
            if current.can_retry {
                let node_key = current.node_key.clone();
                let review_id = detail.review.id.clone();
                let audit_id = audit.audit.id.clone();
                let reviewer = audit
                    .runs
                    .iter()
                    .find(|run| run.effective_node_key() == node_key)
                    .map_or_else(|| node_key.clone(), |run| run.reviewer.clone());
                effects.push(RuntimeEffect::RetryAuditRun {
                    review_id,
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
    struct FindingTarget {
        id: i64,
        audit_id: String,
        file_path: String,
        side: pb::CommentSide,
        start_line: i32,
    }

    let Some(detail_state) = state.detail.as_ref() else {
        return;
    };
    let findings = visible_findings(detail_state);
    let selected = findings
        .get(
            detail_state
                .selected_finding_index
                .min(findings.len().saturating_sub(1)),
        )
        .copied();
    let review_id = detail_state.review_id.clone();
    let selected_info = selected.map(|f| FindingTarget {
        id: f.id,
        audit_id: f.audit_id.clone(),
        file_path: f.file_path.clone(),
        side: f.side,
        start_line: f.start_line,
    });
    let finding_count = findings.len();

    match key.code {
        KeyCode::Down | KeyCode::Char('j') => {
            if let Some(detail_state) = state.detail.as_mut()
                && finding_count > 0
            {
                let next = (detail_state.selected_finding_index + 1).min(finding_count - 1);
                if next != detail_state.selected_finding_index {
                    detail_state.selected_finding_index = next;
                    detail_state.detail_scroll = 0;
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if let Some(detail_state) = state.detail.as_mut() {
                let next = detail_state.selected_finding_index.saturating_sub(1);
                if next != detail_state.selected_finding_index {
                    detail_state.selected_finding_index = next;
                    detail_state.detail_scroll = 0;
                }
            }
        }
        KeyCode::PageDown | KeyCode::Char('J') => {
            if let Some(detail_state) = state.detail.as_mut() {
                detail_state.detail_scroll = detail_state.detail_scroll.saturating_add(5);
            }
        }
        KeyCode::PageUp | KeyCode::Char('K') => {
            if let Some(detail_state) = state.detail.as_mut() {
                detail_state.detail_scroll = detail_state.detail_scroll.saturating_sub(5);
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
            let Some(audit_id) = require_fix_queue_writable(state) else {
                return;
            };
            let decision = match key.code {
                KeyCode::Char('f') => pb::FindingFixDecision::Approved,
                KeyCode::Char('s') => pb::FindingFixDecision::Rejected,
                _ => pb::FindingFixDecision::Pending,
            };
            if let Some(target) = selected_info {
                effects.push(RuntimeEffect::SetFindingDecision {
                    review_id,
                    audit_id,
                    finding_id: target.id,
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
        KeyCode::Char('m') => {
            if let (Some(target), Some(detail_state)) = (selected_info, state.detail.as_mut()) {
                detail_state.composer = Some(ComposerState {
                    target: ComposerTarget::AskFinding {
                        finding_id: target.id,
                        audit_id: target.audit_id,
                    },
                    body: String::new(),
                    submitting: false,
                });
                state.focus = FocusPane::Composer;
            }
        }
        KeyCode::Char('g') => {
            let Some(target) = selected_info else {
                return;
            };
            let Some(detail_state) = state.detail.as_mut() else {
                return;
            };
            let target_idx = active_files_meta(detail_state)
                .iter()
                .position(|f| f.path == target.file_path);
            let Some(idx) = target_idx else {
                state.set_toast(ToastLevel::Warning, "Finding file not in revision.");
                return;
            };
            detail_state.selected_file_index = idx;
            let key = FileCacheKey {
                review_id: detail_state.review_id.clone(),
                revision: detail_state.viewed_revision,
                compare_revision: detail_state.compare_revision,
                path: target.file_path,
            };
            let target_line = target.start_line.max(1) as usize;
            if let Some(cached) = detail_state.file_cache.get(&key) {
                detail_state.diff_scroll = resolve_line_row(
                    &cached.doc,
                    detail_state.hunk_only,
                    &mut detail_state.expanded_folds,
                    target.side,
                    target_line,
                );
                detail_state.pending_jump = None;
            } else {
                detail_state.diff_scroll = 0;
                detail_state.pending_jump = Some(PendingJump {
                    key,
                    side: target.side,
                    line: target_line,
                });
            }
            detail_state.select_tab(DetailTab::Changes);
            effects.push(RuntimeEffect::EnsureSelectedFileLoaded);
        }
        _ => {}
    }
}

struct CommentAnchor {
    side: pb::CommentSide,
    line: i32,
    snippet: String,
}

fn inline_comment_anchor(detail_state: &DetailState, path: &str) -> CommentAnchor {
    let key = FileCacheKey {
        review_id: detail_state.review_id.clone(),
        revision: detail_state.viewed_revision,
        compare_revision: detail_state.compare_revision,
        path: path.to_string(),
    };
    if let Some(cached) = detail_state.file_cache.get(&key) {
        let rows = build_folded_rows(
            &cached.doc,
            detail_state.hunk_only.then_some(3),
            &detail_state.expanded_folds,
        );
        if let Some(DisplayRow::Line {
            segment_ix,
            line_ix,
        }) = rows.get(detail_state.diff_scroll)
            && let Some(line) = cached
                .doc
                .segments
                .get(*segment_ix)
                .and_then(|s| s.lines.get(*line_ix))
        {
            if let Some(new_line) = line.new_line {
                return CommentAnchor {
                    side: pb::CommentSide::After,
                    line: new_line as i32,
                    snippet: line.text.clone(),
                };
            }
            if let Some(old_line) = line.old_line {
                return CommentAnchor {
                    side: pb::CommentSide::Before,
                    line: old_line as i32,
                    snippet: line.text.clone(),
                };
            }
        }
    }
    CommentAnchor {
        side: pb::CommentSide::File,
        line: 0,
        snippet: String::new(),
    }
}

fn hunk_row_positions(doc: &DiffDocument, rows: &[DisplayRow]) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut in_change = false;
    for (row_idx, row) in rows.iter().enumerate() {
        match row {
            DisplayRow::HunkHeader { .. } => {
                positions.push(row_idx);
                in_change = true;
            }
            DisplayRow::Line {
                segment_ix,
                line_ix,
            } => {
                let is_change = doc
                    .segments
                    .get(*segment_ix)
                    .and_then(|s| s.lines.get(*line_ix))
                    .is_some_and(|l| l.kind != DiffLineKind::Context);
                if is_change && !in_change {
                    positions.push(row_idx);
                }
                in_change = is_change;
            }
            DisplayRow::Fold { .. } => in_change = false,
        }
    }
    positions
}

fn current_diff_max_scroll(detail_state: &DetailState) -> usize {
    let Some(meta) = selected_file_meta(detail_state) else {
        return 0;
    };
    let key = FileCacheKey {
        review_id: detail_state.review_id.clone(),
        revision: detail_state.viewed_revision,
        compare_revision: detail_state.compare_revision,
        path: meta.path.clone(),
    };
    let Some(cached) = detail_state.file_cache.get(&key) else {
        return 0;
    };
    let rows = build_folded_rows(
        &cached.doc,
        detail_state.hunk_only.then_some(3),
        &detail_state.expanded_folds,
    );
    rows.len().saturating_sub(1)
}

fn handle_changes_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    let Some(detail_state) = state.detail.as_mut() else {
        return;
    };
    match key.code {
        KeyCode::Tab => {
            detail_state.changes_focus_tree = !detail_state.changes_focus_tree;
        }
        KeyCode::Char('t') => {
            detail_state.findings_only = !detail_state.findings_only;
            detail_state.tree_cursor = 0;
        }
        KeyCode::Char('/') => {
            detail_state.file_filter_active = true;
        }
        KeyCode::Char('H') => {
            detail_state.hunk_only = !detail_state.hunk_only;
            detail_state.diff_scroll = 0;
        }
        KeyCode::Char('r') => {
            state.modal = Some(ModalState::RevisionPicker {
                compare: false,
                selected_index: 0,
            });
            state.focus = FocusPane::Modal;
        }
        KeyCode::Char('c') => {
            state.modal = Some(ModalState::RevisionPicker {
                compare: true,
                selected_index: 0,
            });
            state.focus = FocusPane::Modal;
        }
        KeyCode::Char('v') => {
            if let Some(meta) = selected_file_meta(detail_state) {
                effects.push(RuntimeEffect::ToggleFileViewed {
                    review_id: detail_state.review_id.clone(),
                    file_id: meta.id,
                    viewed: !meta.viewed,
                });
            }
        }
        KeyCode::Char('i') => {
            if let Some(meta) = selected_file_meta(detail_state) {
                let anchor = inline_comment_anchor(detail_state, &meta.path);
                detail_state.composer = Some(ComposerState {
                    target: ComposerTarget::InlineComment {
                        file_path: meta.path.clone(),
                        side: anchor.side,
                        start_line: anchor.line,
                        end_line: anchor.line,
                        code_snippet: anchor.snippet,
                    },
                    body: String::new(),
                    submitting: false,
                });
                state.focus = FocusPane::Composer;
            }
        }
        KeyCode::Char('n') | KeyCode::Char('N') => {
            let forward = key.code == KeyCode::Char('n');
            if let Some(meta) = selected_file_meta(detail_state) {
                let cache_key = FileCacheKey {
                    review_id: detail_state.review_id.clone(),
                    revision: detail_state.viewed_revision,
                    compare_revision: detail_state.compare_revision,
                    path: meta.path.clone(),
                };
                if let Some(cached) = detail_state.file_cache.get(&cache_key) {
                    let rows = build_folded_rows(
                        &cached.doc,
                        detail_state.hunk_only.then_some(3),
                        &detail_state.expanded_folds,
                    );
                    let hunks = hunk_row_positions(&cached.doc, &rows);
                    if forward {
                        if let Some(&next) =
                            hunks.iter().find(|&&pos| pos > detail_state.diff_scroll)
                        {
                            detail_state.diff_scroll = next;
                        }
                    } else if let Some(&prev) = hunks
                        .iter()
                        .rev()
                        .find(|&&pos| pos < detail_state.diff_scroll)
                    {
                        detail_state.diff_scroll = prev;
                    }
                }
            }
        }
        KeyCode::Char('z') => {
            if let Some(meta) = selected_file_meta(detail_state) {
                let cache_key = FileCacheKey {
                    review_id: detail_state.review_id.clone(),
                    revision: detail_state.viewed_revision,
                    compare_revision: detail_state.compare_revision,
                    path: meta.path.clone(),
                };
                if let Some(cached) = detail_state.file_cache.get(&cache_key) {
                    let rows = build_folded_rows(
                        &cached.doc,
                        detail_state.hunk_only.then_some(3),
                        &detail_state.expanded_folds,
                    );
                    if let Some(fold_key) = rows.iter().find_map(|row| match row {
                        DisplayRow::Fold { key, .. } => Some(*key),
                        _ => None,
                    }) {
                        detail_state.expanded_folds.insert(fold_key);
                    } else {
                        detail_state.expanded_folds.clear();
                        detail_state.diff_scroll = detail_state
                            .diff_scroll
                            .min(current_diff_max_scroll(detail_state));
                    }
                }
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if detail_state.changes_focus_tree {
                let rows = build_tree_rows(detail_state);
                if !rows.is_empty() {
                    detail_state.tree_cursor = (detail_state.tree_cursor + 1).min(rows.len() - 1);
                }
            } else {
                let max_scroll = current_diff_max_scroll(detail_state);
                detail_state.diff_scroll =
                    detail_state.diff_scroll.saturating_add(1).min(max_scroll);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if detail_state.changes_focus_tree {
                detail_state.tree_cursor = detail_state.tree_cursor.saturating_sub(1);
            } else {
                detail_state.diff_scroll = detail_state.diff_scroll.saturating_sub(1);
            }
        }
        KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
            if detail_state.changes_focus_tree =>
        {
            let rows = build_tree_rows(detail_state);
            if let Some(row) = rows.get(detail_state.tree_cursor) {
                match row {
                    TreeRow::Dir {
                        path, collapsed, ..
                    } => {
                        if *collapsed || key.code == KeyCode::Right {
                            detail_state.collapsed_dirs.remove(path);
                        } else {
                            detail_state.collapsed_dirs.insert(path.clone());
                        }
                    }
                    TreeRow::File {
                        meta_index, depth, ..
                    } => {
                        if key.code == KeyCode::Left {
                            if let Some(parent_idx) =
                                rows[..detail_state.tree_cursor].iter().rposition(
                                    |r| matches!(r, TreeRow::Dir { depth: d, .. } if *d < *depth),
                                )
                            {
                                detail_state.tree_cursor = parent_idx;
                            }
                        } else {
                            detail_state.selected_file_index = *meta_index;
                            detail_state.diff_scroll = 0;
                            detail_state.pending_jump = None;
                            detail_state.changes_focus_tree = false;
                            effects.push(RuntimeEffect::EnsureSelectedFileLoaded);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn handle_overview_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    let Some(detail_state) = state.detail.as_mut() else {
        return;
    };
    let Some(detail) = detail_state.detail.as_ref() else {
        return;
    };
    let thread_count = detail.comments.len();
    let reading_count = detail.revision.reading_order.len();

    match key.code {
        KeyCode::Char('d') => {
            state.modal = Some(ModalState::DesignDoc { scroll: 0 });
            state.focus = FocusPane::Modal;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if thread_count > 0 {
                detail_state.selected_thread_index =
                    (detail_state.selected_thread_index + 1).min(thread_count - 1);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            detail_state.selected_thread_index =
                detail_state.selected_thread_index.saturating_sub(1);
        }
        KeyCode::Char('J') | KeyCode::Tab => {
            if reading_count > 0 {
                detail_state.reading_order_index =
                    (detail_state.reading_order_index + 1) % reading_count;
            }
        }
        KeyCode::Char('K') => {
            if reading_count > 0 {
                detail_state.reading_order_index =
                    (detail_state.reading_order_index + reading_count - 1) % reading_count;
            }
        }
        KeyCode::Enter => {
            if let Some(path) = detail.revision.reading_order.get(
                detail_state
                    .reading_order_index
                    .min(reading_count.saturating_sub(1)),
            ) && let Some(idx) = active_files_meta(detail_state)
                .iter()
                .position(|f| f.path == *path)
            {
                detail_state.selected_file_index = idx;
                detail_state.diff_scroll = 0;
                detail_state.pending_jump = None;
                detail_state.select_tab(DetailTab::Changes);
                effects.push(RuntimeEffect::EnsureSelectedFileLoaded);
            }
        }
        KeyCode::Char('n') => {
            detail_state.composer = Some(ComposerState {
                target: ComposerTarget::GeneralComment,
                body: String::new(),
                submitting: false,
            });
            state.focus = FocusPane::Composer;
        }
        KeyCode::Char('r') => {
            if let Some(thread) = detail.comments.get(
                detail_state
                    .selected_thread_index
                    .min(thread_count.saturating_sub(1)),
            ) {
                detail_state.composer = Some(ComposerState {
                    target: ComposerTarget::ThreadReply {
                        parent_id: thread.root.id,
                    },
                    body: String::new(),
                    submitting: false,
                });
                state.focus = FocusPane::Composer;
            }
        }
        KeyCode::Char('e') => {
            if let Some(thread) = detail.comments.get(
                detail_state
                    .selected_thread_index
                    .min(thread_count.saturating_sub(1)),
            ) {
                let next_status = if thread.root.status == pb::CommentStatus::Resolved {
                    pb::CommentStatus::Open
                } else {
                    pb::CommentStatus::Resolved
                };
                effects.push(RuntimeEffect::UpdateCommentStatus {
                    review_id: detail.review.id.clone(),
                    comment_id: thread.root.id,
                    status: next_status,
                });
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use krakozhia_tui::api::{
        ReviewAudit, ReviewAuditDetail, ReviewDetail, ReviewFileMeta, ReviewFinding, ReviewInfo,
        ReviewRevision,
    };
    use krakozhia_tui::diff::DiffFileStatus;
    use krakozhia_tui::state::CachedFile;

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl_s() -> KeyEvent {
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
    }

    fn state_with_findings(
        review_status: pb::ReviewStatus,
        audit_status: Option<pb::AuditStatus>,
        agent_online: bool,
    ) -> AppState {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = DetailState::new("rev_1");
        detail.select_tab(DetailTab::Findings);
        detail.apply_detail(ReviewDetail {
            agent_online,
            review: ReviewInfo {
                id: "rev_1".to_string(),
                title: "Test review".to_string(),
                status: review_status,
                current_revision: 2,
                ..Default::default()
            },
            revision: ReviewRevision {
                revision: 2,
                status: pb::RevisionStatus::Ready,
                ..Default::default()
            },
            files_meta: vec![ReviewFileMeta {
                id: 1,
                path: "src/old.rs".to_string(),
                ..Default::default()
            }],
            compare_files_meta: vec![ReviewFileMeta {
                id: 2,
                path: "src/compare_only.rs".to_string(),
                ..Default::default()
            }],
            latest_audit: audit_status.map(|status| ReviewAuditDetail {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    status,
                    ..Default::default()
                },
                findings: vec![ReviewFinding {
                    id: 77,
                    audit_id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    file_path: "src/compare_only.rs".to_string(),
                    side: pb::CommentSide::After,
                    start_line: 8,
                    triage_status: pb::FindingTriageStatus::Confirmed,
                    human_decision: pb::FindingFixDecision::Pending,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        });
        state.detail = Some(detail);
        state
    }

    #[test]
    fn findings_f_queues_fix_without_quitting_and_q_quits() {
        let mut state = state_with_findings(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::AwaitingHuman),
            true,
        );
        let queue_effects = handle_key_event(&mut state, key(KeyCode::Char('f')));
        assert_eq!(
            queue_effects,
            vec![RuntimeEffect::SetFindingDecision {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_id: 77,
                decision: pb::FindingFixDecision::Approved,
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
                pb::ReviewStatus::Open,
                Some(pb::AuditStatus::AwaitingTriage),
                true,
            ),
            (
                "approved review",
                pb::ReviewStatus::Approved,
                Some(pb::AuditStatus::AwaitingHuman),
                false,
            ),
            ("no audit loaded", pb::ReviewStatus::Open, None, false),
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
    fn composer_keeps_draft_and_blocks_duplicate_submit_on_ctrl_s() {
        let mut state = state_with_findings(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::AwaitingHuman),
            true,
        );
        if let Some(detail) = state.detail.as_mut() {
            detail.composer = Some(ComposerState {
                target: ComposerTarget::GeneralComment,
                body: "Keep this draft".to_string(),
                submitting: false,
            });
        }
        let first = handle_key_event(&mut state, ctrl_s());
        assert_eq!(first.len(), 1);
        let composer = state
            .detail
            .as_ref()
            .and_then(|d| d.composer.as_ref())
            .expect("composer stays open");
        assert!(composer.submitting);
        assert_eq!(composer.body, "Keep this draft");

        let duplicate = handle_key_event(&mut state, ctrl_s());
        assert!(duplicate.is_empty());
    }

    #[test]
    fn findings_jump_uses_compare_files_meta_and_expands_fold_for_row_index() {
        let mut state = state_with_findings(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::AwaitingHuman),
            true,
        );
        let before = (1..=14)
            .map(|i| format!("let line_{i} = {i};"))
            .collect::<Vec<_>>()
            .join("\n");
        let after = (1..=14)
            .map(|i| {
                if i == 1 {
                    "let line_1 = 99;".to_string()
                } else {
                    format!("let line_{i} = {i};")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let doc = DiffDocument::from_snapshots(
            "src/compare_only.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            &before,
            &after,
        );
        if let Some(detail) = state.detail.as_mut() {
            detail.compare_revision = 1;
            detail.hunk_only = true;
            detail.file_cache.insert(
                FileCacheKey {
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    compare_revision: 1,
                    path: "src/compare_only.rs".to_string(),
                },
                CachedFile::from_doc(doc),
            );
        }

        let effects = handle_key_event(&mut state, key(KeyCode::Char('g')));
        assert_eq!(effects, vec![RuntimeEffect::EnsureSelectedFileLoaded]);
        let detail = state.detail.as_ref().expect("detail");
        assert_eq!(detail.active_tab, DetailTab::Changes);
        assert_eq!(detail.selected_file_index, 0);
        assert!(!detail.expanded_folds.is_empty());
        // After expanding the single fold, line 8 appears at row index 8 (0-based, after 1 deleted + 1 added + 6 context lines).
        assert_eq!(detail.diff_scroll, 8);
    }

    #[test]
    fn changes_diff_scroll_clamps_to_folded_rows_length() {
        let mut state = state_with_findings(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::AwaitingHuman),
            true,
        );
        let doc = DiffDocument::from_snapshots(
            "src/old.rs",
            None,
            DiffFileStatus::Modified,
            "rust",
            "a\nb\n",
            "a\nc\n",
        );
        if let Some(detail) = state.detail.as_mut() {
            detail.select_tab(DetailTab::Changes);
            detail.hunk_only = false;
            detail.file_cache.insert(
                FileCacheKey {
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    compare_revision: 0,
                    path: "src/old.rs".to_string(),
                },
                CachedFile::from_doc(doc),
            );
        }
        for _ in 0..10 {
            let _ = handle_key_event(&mut state, key(KeyCode::Char('j')));
        }
        assert_eq!(state.detail.as_ref().map(|d| d.diff_scroll), Some(2));
    }

    #[test]
    fn quit_and_esc_guard_unsaved_drafts() {
        let mut state = state_with_findings(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::AwaitingHuman),
            true,
        );
        if let Some(detail) = state.detail.as_mut() {
            detail.composer = Some(ComposerState {
                target: ComposerTarget::GeneralComment,
                body: "Unfinished note".to_string(),
                submitting: false,
            });
        }
        let esc_effects = handle_key_event(&mut state, key(KeyCode::Esc));
        assert!(esc_effects.is_empty());
        assert_eq!(
            state.modal,
            Some(ModalState::UnsavedDrafts {
                action: PendingLeaveAction::DiscardComposer
            })
        );

        state.modal = None;
        let mut quit_effects = Vec::new();
        request_quit(&mut state, &mut quit_effects);
        assert!(quit_effects.is_empty());
        assert_eq!(
            state.modal,
            Some(ModalState::UnsavedDrafts {
                action: PendingLeaveAction::Quit
            })
        );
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
    fn unsaved_drafts_cancel_restores_composer_focus() {
        let mut state = state_with_findings(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::AwaitingHuman),
            true,
        );
        if let Some(detail) = state.detail.as_mut() {
            detail.composer = Some(ComposerState {
                target: ComposerTarget::GeneralComment,
                body: "Keep editing".to_string(),
                submitting: false,
            });
        }
        state.modal = Some(ModalState::UnsavedDrafts {
            action: PendingLeaveAction::DiscardComposer,
        });
        state.focus = FocusPane::Modal;
        let _ = handle_key_event(&mut state, key(KeyCode::Esc));
        assert!(state.modal.is_none());
        assert_eq!(state.focus, FocusPane::Composer);
    }

    #[test]
    fn changes_z_collapse_clamps_scroll_and_left_on_file_moves_to_parent() {
        let mut state = state_with_findings(
            pb::ReviewStatus::Open,
            Some(pb::AuditStatus::AwaitingHuman),
            true,
        );
        let before = (1..=14)
            .map(|i| format!("let line_{i} = {i};"))
            .collect::<Vec<_>>()
            .join("\n");
        let after = (1..=14)
            .map(|i| {
                if i == 1 {
                    "let line_1 = 99;".to_string()
                } else {
                    format!("let line_{i} = {i};")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(detail) = state.detail.as_mut() {
            detail.select_tab(DetailTab::Changes);
            detail.hunk_only = true;
            detail.file_cache.insert(
                FileCacheKey {
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    compare_revision: 0,
                    path: "src/old.rs".to_string(),
                },
                CachedFile::from_doc(DiffDocument::from_snapshots(
                    "src/old.rs",
                    None,
                    DiffFileStatus::Modified,
                    "rust",
                    &before,
                    &after,
                )),
            );
        }
        // Expand fold then scroll to bottom, then collapse and verify clamp.
        let _ = handle_key_event(&mut state, key(KeyCode::Char('z')));
        if let Some(detail) = state.detail.as_mut() {
            detail.diff_scroll = 14;
        }
        let _ = handle_key_event(&mut state, key(KeyCode::Char('z')));
        let max_after_collapse = state.detail.as_ref().map_or(0, current_diff_max_scroll);
        assert!(
            state
                .detail
                .as_ref()
                .is_some_and(|d| d.diff_scroll <= max_after_collapse)
        );

        // Focus tree on file row 1 under dir row 0; Left moves to parent without opening.
        if let Some(detail) = state.detail.as_mut() {
            detail.changes_focus_tree = true;
            detail.tree_cursor = 1;
        }
        let effects = handle_key_event(&mut state, key(KeyCode::Left));
        assert!(effects.is_empty());
        let detail = state.detail.as_ref().expect("detail");
        assert!(detail.changes_focus_tree);
        assert_eq!(detail.tree_cursor, 0);
    }

    #[test]
    fn prompts_modal_scrolls_and_resets_on_prompt_switch() {
        use krakozhia_tui::api::ReviewAuditRunPrompt;

        let mut state = AppState::new();
        state.modal = Some(ModalState::Prompts {
            loading: false,
            error: None,
            selected_index: 0,
            scroll: 0,
            prompts: vec![
                ReviewAuditRunPrompt {
                    reviewer: "a".to_string(),
                    ..Default::default()
                },
                ReviewAuditRunPrompt {
                    reviewer: "b".to_string(),
                    ..Default::default()
                },
            ],
        });
        state.focus = FocusPane::Modal;

        let _ = handle_key_event(&mut state, key(KeyCode::PageDown));
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts {
                selected_index: 0,
                scroll: 8,
                ..
            })
        ));

        let _ = handle_key_event(&mut state, key(KeyCode::Char('j')));
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts {
                selected_index: 1,
                scroll: 0,
                ..
            })
        ));
    }
}
