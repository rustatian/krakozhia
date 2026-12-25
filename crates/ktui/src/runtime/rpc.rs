use std::time::Instant;

use krakozhia_protocol::temporal::{CancelAuditInput, SubmitFixPlanInput, UpdateReviewStatusInput};
use krakozhia_protocol::temporal_client::ReviewListScope;
use ktui::rex::format_osc_7501;
use ktui::state::{
    AppState, DetailState, DetailTab, FocusPane, Route, SendConfirmedBlock, ToastLevel,
    send_confirmed_block_reason, sorted_confirmed_finding_ids,
};
use ktui::ui::theme::sanitize_terminal_text;

use super::terminal::{current_unix_secs, emit_raw_sequences, emit_route_resume_record};
use super::{ActionResult, DEFAULT_LIST_LIMIT, RuntimeContext, RuntimeEffect, TOAST_DURATION};

const FINDINGS_CHANGED_MSG: &str =
    "Findings changed while dialog was open. Review and press S again.";

pub(super) fn sync_toast_expiry(state: &AppState, ctx: &mut RuntimeContext) {
    if state.toast.is_none() {
        ctx.toast_expires_at = None;
        ctx.last_toast_seq = state.toast_seq;
        return;
    }
    if ctx.toast_expires_at.is_none() || ctx.last_toast_seq != state.toast_seq {
        ctx.toast_expires_at = Some(Instant::now() + TOAST_DURATION);
        ctx.last_toast_seq = state.toast_seq;
    }
}

pub(super) fn push_timed_toast(
    state: &mut AppState,
    ctx: &mut RuntimeContext,
    level: ToastLevel,
    message: impl Into<String>,
) {
    state.set_toast(level, message);
    sync_toast_expiry(state, ctx);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InboxRefreshTrigger {
    Startup,
    PollTimer,
    ManualRefresh,
    BackToInbox,
    StateChanged,
    CompletedTab,
}

const RUNNING_ONLY: &[ReviewListScope] = &[ReviewListScope::RunningOnly];
const COMPLETED_ONLY: &[ReviewListScope] = &[ReviewListScope::CompletedOnly];
const RUNNING_AND_COMPLETED_SPLIT: &[ReviewListScope] =
    &[ReviewListScope::RunningOnly, ReviewListScope::CompletedOnly];

pub(super) const fn scopes_for_inbox_refresh(
    trigger: InboxRefreshTrigger,
) -> &'static [ReviewListScope] {
    match trigger {
        InboxRefreshTrigger::PollTimer | InboxRefreshTrigger::BackToInbox => RUNNING_ONLY,
        InboxRefreshTrigger::CompletedTab => COMPLETED_ONLY,
        InboxRefreshTrigger::Startup
        | InboxRefreshTrigger::ManualRefresh
        | InboxRefreshTrigger::StateChanged => RUNNING_AND_COMPLETED_SPLIT,
    }
}

pub(super) fn spawn_inbox_refresh(
    ctx: &mut RuntimeContext,
    trigger: InboxRefreshTrigger,
    limit: usize,
) {
    let force = matches!(
        trigger,
        InboxRefreshTrigger::Startup | InboxRefreshTrigger::StateChanged
    );
    for &scope in scopes_for_inbox_refresh(trigger) {
        let in_flight = match scope {
            ReviewListScope::CompletedOnly => ctx.completed_poll_in_flight,
            ReviewListScope::RunningOnly | ReviewListScope::RunningAndCompleted => {
                ctx.running_poll_in_flight
            }
        };
        if force || !in_flight {
            spawn_list_reviews(ctx, scope, limit);
        }
    }
}

pub(super) fn spawn_list_reviews(ctx: &mut RuntimeContext, scope: ReviewListScope, limit: usize) {
    let seq = match scope {
        ReviewListScope::CompletedOnly => {
            ctx.completed_poll_seq = ctx.completed_poll_seq.wrapping_add(1);
            ctx.completed_poll_in_flight = true;
            ctx.completed_poll_seq
        }
        ReviewListScope::RunningOnly | ReviewListScope::RunningAndCompleted => {
            ctx.running_poll_seq = ctx.running_poll_seq.wrapping_add(1);
            ctx.running_poll_in_flight = true;
            ctx.running_poll_seq
        }
    };
    let client = ctx.client.clone();
    let tx = ctx.action_tx.clone();
    tokio::spawn(async move {
        let result = client
            .list_reviews_with_scope(limit, scope)
            .await
            .map_err(|e| e.to_string());
        let _ = tx
            .send(ActionResult::PolledInbox { scope, seq, result })
            .await;
    });
}

pub(super) fn spawn_get_review(ctx: &mut RuntimeContext, review_id: String) {
    ctx.review_fetch_seq = ctx.review_fetch_seq.wrapping_add(1);
    ctx.detail_poll_in_flight = true;
    let seq = ctx.review_fetch_seq;
    let client = ctx.client.clone();
    let tx = ctx.action_tx.clone();
    tokio::spawn(async move {
        let result = client
            .get_state(&review_id)
            .await
            .map(Box::new)
            .map_err(|e| e.to_string());
        let _ = tx.send(ActionResult::LoadedReview { seq, result }).await;
    });
}

pub(super) fn dispatch_effects(
    effects: Vec<RuntimeEffect>,
    state: &mut AppState,
    ctx: &mut RuntimeContext,
) -> bool {
    let mut should_quit = false;
    for effect in effects {
        match effect {
            RuntimeEffect::Quit => should_quit = true,
            RuntimeEffect::OpenDetail { review_id } => {
                spawn_get_review(ctx, review_id);
            }
            RuntimeEffect::BackToInbox => {
                ctx.review_fetch_seq = ctx.review_fetch_seq.wrapping_add(1);
                ctx.detail_poll_in_flight = false;
                spawn_inbox_refresh(ctx, InboxRefreshTrigger::BackToInbox, DEFAULT_LIST_LIMIT);
            }
            RuntimeEffect::RefreshNow => {
                spawn_inbox_refresh(ctx, InboxRefreshTrigger::ManualRefresh, DEFAULT_LIST_LIMIT);
                if let Route::Detail { review_id } = &state.route
                    && !ctx.detail_poll_in_flight
                {
                    spawn_get_review(ctx, review_id.clone());
                }
            }
            RuntimeEffect::RefreshCompleted => {
                spawn_inbox_refresh(ctx, InboxRefreshTrigger::CompletedTab, DEFAULT_LIST_LIMIT);
            }
            RuntimeEffect::UpdateReviewStatus {
                review_id,
                status,
                expected_revision,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .update_status(
                            &review_id,
                            &UpdateReviewStatusInput {
                                status,
                                expected_revision: Some(expected_revision),
                            },
                        )
                        .await
                        .map(Box::new)
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedState {
                            message: "Review status updated.",
                            result,
                        })
                        .await;
                });
            }
            RuntimeEffect::DeleteReview { review_id } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .terminate_review(&review_id, "deleted from ktui")
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::DeletedReview { review_id, result })
                        .await;
                });
            }
            RuntimeEffect::CancelAudit {
                review_id,
                audit_id,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .cancel_audit(
                            &review_id,
                            &CancelAuditInput {
                                audit_id,
                                reason: "cancelled from ktui".to_string(),
                            },
                        )
                        .await
                        .map(Box::new)
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedState {
                            message: "Audit cancelled.",
                            result,
                        })
                        .await;
                });
            }
            RuntimeEffect::SendConfirmed {
                review_id,
                audit_id,
                mut finding_ids,
            } => {
                finding_ids.sort_unstable();
                let Some((detail, audit)) = state
                    .detail
                    .as_ref()
                    .and_then(|d| d.detail.as_ref())
                    .and_then(|d| d.latest_audit.as_ref().map(|a| (d, a)))
                    .filter(|(d, a)| {
                        d.review.id == review_id
                            && a.audit.id == audit_id
                            && a.audit.review_id == review_id
                    })
                else {
                    push_timed_toast(state, ctx, ToastLevel::Warning, FINDINGS_CHANGED_MSG);
                    continue;
                };
                let live_confirmed_ids = sorted_confirmed_finding_ids(&audit.findings);
                if let Some(block) = send_confirmed_block_reason(
                    detail.review.status,
                    audit.audit.status,
                    live_confirmed_ids.len(),
                ) {
                    let (SendConfirmedBlock::Info(message) | SendConfirmedBlock::Warning(message)) =
                        block;
                    push_timed_toast(state, ctx, ToastLevel::Warning, message);
                    continue;
                }
                if live_confirmed_ids != finding_ids {
                    push_timed_toast(state, ctx, ToastLevel::Warning, FINDINGS_CHANGED_MSG);
                    continue;
                }
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .submit_fix_plan(
                            &review_id,
                            &SubmitFixPlanInput {
                                audit_id,
                                approved_finding_ids: live_confirmed_ids,
                            },
                        )
                        .await
                        .map(Box::new)
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedState {
                            message: "Confirmed findings sent.",
                            result,
                        })
                        .await;
                });
            }
        }
    }
    should_quit
}

pub(super) fn apply_action_result(
    msg: ActionResult,
    state: &mut AppState,
    ctx: &mut RuntimeContext,
) {
    match msg {
        ActionResult::PolledInbox { scope, seq, result } => match scope {
            ReviewListScope::CompletedOnly => {
                if seq != ctx.completed_poll_seq {
                    return;
                }
                ctx.completed_poll_in_flight = false;
                match result {
                    Ok(reviews) => state.apply_completed_inbox_reviews(reviews),
                    Err(err) => {
                        state.connected = false;
                        state.last_error = Some(err);
                    }
                }
            }
            ReviewListScope::RunningOnly | ReviewListScope::RunningAndCompleted => {
                if seq != ctx.running_poll_seq {
                    return;
                }
                ctx.running_poll_in_flight = false;
                state.inbox.loading = false;
                match result {
                    Ok(reviews) => {
                        let update = state.apply_running_inbox_reviews(reviews);
                        if update.running_closed && !ctx.completed_poll_in_flight {
                            spawn_list_reviews(
                                ctx,
                                ReviewListScope::CompletedOnly,
                                DEFAULT_LIST_LIMIT,
                            );
                        }
                        if let Some(notice) = update.new_reviews.into_iter().next() {
                            react_to_new_review(notice, state, ctx);
                        }
                    }
                    Err(err) => {
                        state.connected = false;
                        state.last_error = Some(err);
                    }
                }
            }
        },
        ActionResult::LoadedReview { seq, result } => {
            if seq != ctx.review_fetch_seq {
                return;
            }
            ctx.detail_poll_in_flight = false;
            match result {
                Ok(wf_state) => {
                    state.connected = true;
                    state.last_error = None;
                    let matches_route = matches!(
                        &state.route,
                        Route::Detail { review_id } if review_id == &wf_state.detail.review.id
                    );
                    if !matches_route {
                        return;
                    }
                    state.apply_review_detail(wf_state.detail);
                }
                Err(err) => {
                    state.last_error = Some(err.clone());
                    push_timed_toast(state, ctx, ToastLevel::Error, err);
                }
            }
        }
        ActionResult::UpdatedState { message, result } => match result {
            Ok(wf_state) => {
                state.connected = true;
                state.last_error = None;
                let matches_active = state
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.review_id == wf_state.detail.review.id);
                if matches_active {
                    ctx.review_fetch_seq = ctx.review_fetch_seq.wrapping_add(1);
                    ctx.detail_poll_in_flight = false;
                    state.apply_review_detail(wf_state.detail);
                }
                push_timed_toast(state, ctx, ToastLevel::Success, message);
                spawn_inbox_refresh(ctx, InboxRefreshTrigger::StateChanged, DEFAULT_LIST_LIMIT);
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::DeletedReview { review_id, result } => match result {
            Ok(()) => {
                if state.clear_deleted_review(&review_id) {
                    ctx.review_fetch_seq = ctx.review_fetch_seq.wrapping_add(1);
                    ctx.detail_poll_in_flight = false;
                }
                push_timed_toast(state, ctx, ToastLevel::Info, "Review deleted.");
                spawn_inbox_refresh(ctx, InboxRefreshTrigger::StateChanged, DEFAULT_LIST_LIMIT);
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
    }
}

fn react_to_new_review(
    notice: ktui::state::NewReviewNotice,
    state: &mut AppState,
    ctx: &mut RuntimeContext,
) {
    let on_detail_other = matches!(
        &state.route,
        Route::Detail { review_id } if review_id != &notice.id
    );
    let should_auto_switch = on_detail_other
        && state
            .detail
            .as_ref()
            .is_some_and(|d| d.active_tab == DetailTab::Graph)
        && !state.has_active_audit_for_current_review();

    if should_auto_switch {
        state.inbox.select_review_by_id(&notice.id);
        state.route = Route::Detail {
            review_id: notice.id.clone(),
        };
        state.detail = Some(DetailState::new(notice.id.clone()));
        state.modal = None;
        state.focus = FocusPane::Main;
        spawn_get_review(ctx, notice.id);
        push_timed_toast(
            state,
            ctx,
            ToastLevel::Info,
            format!(
                "Switched to new review {}: {}",
                sanitize_terminal_text(&notice.project),
                sanitize_terminal_text(&notice.title)
            ),
        );
    } else if on_detail_other {
        push_timed_toast(
            state,
            ctx,
            ToastLevel::Info,
            format!(
                "New review pushed: {} ({})",
                sanitize_terminal_text(&notice.project),
                sanitize_terminal_text(&notice.id)
            ),
        );
    }
}

pub(super) fn sync_rex_reports(state: &AppState, ctx: &mut RuntimeContext) {
    let status = state.derive_rex_status();
    if ctx.last_rex_status.as_ref() != Some(&status) {
        emit_raw_sequences(&[format_osc_7501(&status)]);
        ctx.last_rex_status = Some(status);
    }
    if ctx.last_route.as_ref() != Some(&state.route) {
        emit_route_resume_record(
            ctx.resume_token.as_ref(),
            &state.route,
            std::process::id(),
            current_unix_secs(),
        );
        ctx.last_route = Some(state.route.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_refresh_triggers_poll_running_on_timer_and_split_completed_on_demand() {
        let cases = [
            (
                InboxRefreshTrigger::PollTimer,
                &[ReviewListScope::RunningOnly][..],
            ),
            (
                InboxRefreshTrigger::BackToInbox,
                &[ReviewListScope::RunningOnly][..],
            ),
            (
                InboxRefreshTrigger::CompletedTab,
                &[ReviewListScope::CompletedOnly][..],
            ),
            (
                InboxRefreshTrigger::Startup,
                &[ReviewListScope::RunningOnly, ReviewListScope::CompletedOnly][..],
            ),
            (
                InboxRefreshTrigger::ManualRefresh,
                &[ReviewListScope::RunningOnly, ReviewListScope::CompletedOnly][..],
            ),
            (
                InboxRefreshTrigger::StateChanged,
                &[ReviewListScope::RunningOnly, ReviewListScope::CompletedOnly][..],
            ),
        ];
        for (trigger, expected) in cases {
            assert_eq!(scopes_for_inbox_refresh(trigger), expected, "{trigger:?}");
        }
    }
}
