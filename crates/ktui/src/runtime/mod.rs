mod keys;
mod rpc;
mod terminal;

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use crossterm::event::Event;
use krakozhia_protocol::review::{ReviewStatus, ReviewSummary};
use krakozhia_protocol::temporal::ReviewWorkflowState;
use krakozhia_protocol::temporal_client::{ReviewListScope, ReviewTemporalClient};
use ktui::rex::{RexResumeToken, RexStatusReport};
use ktui::state::{AnimClock, AppState, DetailState, Route};
use ktui::ui::{RenderCache, UiLayout, render_with_cache};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use self::keys::handle_key_event;
use self::rpc::{
    InboxRefreshTrigger, apply_action_result, dispatch_effects, spawn_connect, spawn_get_review,
    spawn_inbox_refresh, sync_rex_reports, sync_toast_expiry,
};
use self::terminal::{
    ExitReason, TerminalGuard, build_exit_sequences, current_unix_secs, emit_raw_sequences,
    install_panic_hook, spawn_input_reader,
};

pub(super) const TOAST_DURATION: Duration = Duration::from_secs(4);
const ACTION_CHANNEL_CAPACITY: usize = 64;
const INBOX_POLL_INTERVAL: Duration = Duration::from_secs(3);
const DETAIL_INBOX_POLL_INTERVAL: Duration = Duration::from_secs(10);
const DETAIL_ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const DETAIL_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_LIST_LIMIT: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RuntimeEffect {
    Quit,
    OpenDetail {
        review_id: String,
    },
    BackToInbox,
    RefreshNow,
    RefreshCompleted,
    UpdateReviewStatus {
        review_id: String,
        status: ReviewStatus,
        expected_revision: i32,
    },
    DeleteReview {
        review_id: String,
    },
    CancelAudit {
        review_id: String,
        audit_id: String,
    },
    SendConfirmed {
        review_id: String,
        audit_id: String,
        finding_ids: Vec<i64>,
    },
}

pub(super) struct LoadedReviewError {
    pub(super) message: String,
    pub(super) is_not_found: bool,
}

pub(super) enum ActionResult {
    Connected(Result<ReviewTemporalClient, String>),
    PolledInbox {
        scope: ReviewListScope,
        seq: u64,
        result: Result<Vec<ReviewSummary>, String>,
    },
    LoadedReview {
        seq: u64,
        result: Result<Box<ReviewWorkflowState>, LoadedReviewError>,
    },
    UpdatedState {
        message: &'static str,
        result: Result<Box<ReviewWorkflowState>, String>,
    },
    DeletedReview {
        review_id: String,
        result: Result<(), String>,
    },
}

struct RuntimeContext {
    temporal_address: String,
    temporal_namespace: String,
    client: Option<ReviewTemporalClient>,
    connecting: bool,
    action_tx: mpsc::Sender<ActionResult>,
    running_poll_seq: u64,
    completed_poll_seq: u64,
    review_fetch_seq: u64,
    running_poll_in_flight: bool,
    completed_poll_in_flight: bool,
    detail_poll_in_flight: bool,
    toast_expires_at: Option<Instant>,
    last_toast_seq: u64,
    last_rex_status: Option<RexStatusReport>,
    last_route: Option<Route>,
    resume_token: Option<RexResumeToken>,
}

/// Clamps active scroll offsets against the latest rendered viewport bounds.
pub(super) fn clamp_state_scrolls(state: &mut AppState, layout: &UiLayout) {
    if let Some(detail_state) = state.detail.as_mut() {
        if let Some(max_scroll) = layout.findings_detail_max_scroll {
            detail_state.detail_scroll = detail_state.detail_scroll.min(max_scroll);
        }
        if let Some(max_scroll) = layout.overview_max_scroll {
            detail_state.overview_scroll = detail_state.overview_scroll.min(max_scroll);
        }
    }
}

/// Maps `input_rx` closure to `SignalTerminate` so the `OSC 7577` resume record stays intact.
fn exit_reason_on_input_close() -> ExitReason {
    ExitReason::SignalTerminate
}

fn detail_poll_interval(state: &AppState) -> Duration {
    if state.has_active_audit_for_current_review() {
        DETAIL_ACTIVE_POLL_INTERVAL
    } else {
        DETAIL_IDLE_POLL_INTERVAL
    }
}

pub async fn run(
    temporal_address: String,
    temporal_namespace: String,
    initial_review_id: Option<String>,
    resume_token: Option<RexResumeToken>,
) -> Result<()> {
    tokio::task::spawn_blocking(ktui::ui::highlight::warm_engine);

    install_panic_hook();
    let _terminal_guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).context("failed to create ratatui terminal")?;

    let stop_input = Arc::new(AtomicBool::new(false));
    let mut input_rx = spawn_input_reader(Arc::clone(&stop_input));
    let (action_tx, mut action_rx) = mpsc::channel(ACTION_CHANNEL_CAPACITY);

    let mut state = AppState::new();
    state.inbox.loading = true;
    if let Some(review_id) = initial_review_id.filter(|id| !id.trim().is_empty()) {
        state.route = Route::Detail {
            review_id: review_id.clone(),
        };
        state.detail = Some(DetailState::new(review_id));
    }

    let mut ctx = RuntimeContext {
        temporal_address,
        temporal_namespace,
        client: None,
        connecting: false,
        action_tx,
        running_poll_seq: 0,
        completed_poll_seq: 0,
        review_fetch_seq: 0,
        running_poll_in_flight: false,
        completed_poll_in_flight: false,
        detail_poll_in_flight: false,
        toast_expires_at: None,
        last_toast_seq: 0,
        last_rex_status: None,
        last_route: None,
        resume_token,
    };

    spawn_connect(&mut ctx);

    let mut sigterm = signal(SignalKind::terminate()).context("failed to listen for SIGTERM")?;
    let mut sighup = signal(SignalKind::hangup()).context("failed to listen for SIGHUP")?;

    let mut current_anim_interval = AnimClock::tick_interval(state.has_active_audit());
    let mut tick_timer = tokio::time::interval(current_anim_interval);
    tick_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut inbox_timer = tokio::time::interval(INBOX_POLL_INTERVAL);
    inbox_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    inbox_timer.tick().await;

    let mut detail_inbox_timer = tokio::time::interval(DETAIL_INBOX_POLL_INTERVAL);
    detail_inbox_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    detail_inbox_timer.tick().await;

    let mut current_detail_interval = detail_poll_interval(&state);
    let mut detail_timer = tokio::time::interval(current_detail_interval);
    detail_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    detail_timer.tick().await;

    sync_rex_reports(&state, &mut ctx);
    let mut last_layout = UiLayout::default();
    let mut render_cache = RenderCache::default();
    let exit_reason = loop {
        terminal
            .draw(|frame| {
                last_layout = render_with_cache(frame, &state, &mut render_cache);
            })
            .context("failed to render TUI frame")?;
        clamp_state_scrolls(&mut state, &last_layout);

        let desired_anim = AnimClock::tick_interval(state.has_active_audit());
        if desired_anim != current_anim_interval {
            current_anim_interval = desired_anim;
            tick_timer = tokio::time::interval_at(
                tokio::time::Instant::now() + current_anim_interval,
                current_anim_interval,
            );
            tick_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        }

        let desired_detail = detail_poll_interval(&state);
        if desired_detail != current_detail_interval {
            current_detail_interval = desired_detail;
            detail_timer = tokio::time::interval_at(
                tokio::time::Instant::now() + current_detail_interval,
                current_detail_interval,
            );
            detail_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        }

        tokio::select! {
            _ = sigterm.recv() => break ExitReason::SignalTerminate,
            _ = sighup.recv() => break ExitReason::SignalTerminate,
            _ = tick_timer.tick() => {
                state.anim.tick();
                if let Some(expires) = ctx.toast_expires_at
                    && Instant::now() >= expires
                {
                    state.toast = None;
                    ctx.toast_expires_at = None;
                }
            }
            _ = inbox_timer.tick() => {
                if matches!(state.route, Route::Inbox) {
                    spawn_inbox_refresh(
                        &mut ctx,
                        InboxRefreshTrigger::PollTimer,
                        DEFAULT_LIST_LIMIT,
                    );
                }
            }
            _ = detail_inbox_timer.tick() => {
                if matches!(state.route, Route::Detail { .. }) {
                    spawn_inbox_refresh(
                        &mut ctx,
                        InboxRefreshTrigger::PollTimer,
                        DEFAULT_LIST_LIMIT,
                    );
                }
            }
            _ = detail_timer.tick() => {
                if let Route::Detail { review_id } = &state.route
                    && !ctx.detail_poll_in_flight
                {
                    spawn_get_review(&mut ctx, review_id.clone());
                }
            }
            maybe_ev = input_rx.recv() => {
                match maybe_ev {
                    Some(Event::Key(key)) => {
                        let effects = handle_key_event(&mut state, key);
                        if dispatch_effects(effects, &mut state, &mut ctx) {
                            break ExitReason::CleanQuit;
                        }
                    }
                    Some(_) => {}
                    None => break exit_reason_on_input_close(),
                }
            }
            maybe_action = action_rx.recv() => {
                if let Some(action) = maybe_action {
                    apply_action_result(action, &mut state, &mut ctx);
                }
            }
        }

        sync_toast_expiry(&state, &mut ctx);
        sync_rex_reports(&state, &mut ctx);
    };

    stop_input.store(true, Ordering::Relaxed);
    let seqs = build_exit_sequences(
        exit_reason,
        ctx.resume_token.as_ref(),
        std::process::id(),
        current_unix_secs(),
    );
    emit_raw_sequences(&seqs);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_channel_eof_preserves_resume_record() {
        let reason = exit_reason_on_input_close();
        assert_eq!(reason, ExitReason::SignalTerminate);
        let token = RexResumeToken::from_raw("tok-eof").expect("token");
        let seqs = build_exit_sequences(reason, Some(&token), 42, 1_760_000_000);
        assert!(seqs.is_empty());
    }

    #[test]
    fn clamp_state_scrolls_caps_findings_and_overview() {
        let layout = UiLayout {
            findings_detail_max_scroll: Some(12),
            overview_max_scroll: Some(6),
        };
        let mut state = AppState::new();
        let mut detail = DetailState::new("rev_1");
        detail.detail_scroll = usize::MAX;
        detail.overview_scroll = usize::MAX;
        state.detail = Some(detail);
        clamp_state_scrolls(&mut state, &layout);
        assert_eq!(state.detail.as_ref().map(|d| d.detail_scroll), Some(12));
        assert_eq!(state.detail.as_ref().map(|d| d.overview_scroll), Some(6));
    }
}
