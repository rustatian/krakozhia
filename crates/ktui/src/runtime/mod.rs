mod keys;
mod mouse;
mod rpc;
mod terminal;

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use crossterm::event::Event;
use krakozhia_client::{KrakozhiaClient, StreamEvent, WorkspaceRequest, WorkspaceStreamItem};
use krakozhia_protocol::audit::ReviewAuditDetailResponse;
use krakozhia_protocol::review::{Review, ReviewDetail, ReviewStatus, ReviewSummary};
use krakozhia_protocol::url::resolve_server_url;
use ktui::rex::{RexResumeToken, RexStatusReport};
use ktui::state::{
    AnimClock, AppState, DetailState, InboxStatusFilter, ModalState, Route, StreamEffect,
};
use ktui::ui::{RenderCache, UiLayout, render_with_cache};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use self::keys::handle_key_event;
use self::mouse::{ClickTracker, handle_mouse_event};
use self::rpc::{
    ReviewStreamHandle, apply_action_result, apply_workspace_delta_and_react, dispatch_effects,
    recv_review_event, spawn_get_review, start_review_stream, sync_rex_reports, sync_toast_expiry,
};
use self::terminal::{
    ExitReason, TerminalGuard, build_exit_sequences, current_unix_secs, emit_raw_sequences,
    install_panic_hook, spawn_input_reader,
};

pub(super) const TOAST_DURATION: Duration = Duration::from_secs(4);
const ACTION_CHANNEL_CAPACITY: usize = 64;
const DEFAULT_LIST_LIMIT: i64 = 100;
const DEFAULT_WATCH_LIMIT: i64 = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RuntimeEffect {
    Quit,
    OpenDetail {
        review_id: String,
    },
    BackToInbox,
    FetchListReviews {
        filter: InboxStatusFilter,
    },
    ApproveReview {
        review_id: String,
        expected_revision: i32,
    },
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

pub(super) enum ActionResult {
    ListedReviews {
        filter: InboxStatusFilter,
        result: Result<Vec<ReviewSummary>, String>,
    },
    LoadedReview {
        seq: u64,
        result: Result<Box<ReviewDetail>, String>,
    },
    UpdatedReviewStatus {
        result: Result<Review, String>,
    },
    DeletedReview {
        review_id: String,
        result: Result<(), String>,
    },
    UpdatedAudit {
        message: &'static str,
        result: Result<ReviewAuditDetailResponse, String>,
    },
}

struct RuntimeContext {
    client: KrakozhiaClient,
    action_tx: mpsc::Sender<ActionResult>,
    review_stream: Option<ReviewStreamHandle>,
    review_fetch_seq: u64,
    toast_expires_at: Option<Instant>,
    last_toast_seq: u64,
    last_rex_status: Option<RexStatusReport>,
    last_route: Option<Route>,
    resume_token: Option<RexResumeToken>,
}

/// Clamps active scroll offsets against the latest rendered viewport bounds.
pub(super) fn clamp_state_scrolls(state: &mut AppState, layout: &UiLayout) {
    if let Some(activity) = layout.inbox.activity {
        state.inbox.activity_scroll = state.inbox.activity_scroll.min(activity.max_scroll);
    }
    if let Some(detail_state) = state.detail.as_mut() {
        if let Some(region) = layout.findings.detail {
            detail_state.detail_scroll = detail_state.detail_scroll.min(region.max_scroll);
        }
        if let Some(region) = layout.overview {
            detail_state.overview_scroll = detail_state.overview_scroll.min(region.max_scroll);
        }
    }
    if let Some(ModalState::DesignDoc { scroll }) = state.modal.as_mut()
        && let Some(region) = layout.modal.design_doc
    {
        *scroll = (*scroll).min(region.max_scroll);
    }
}

/// Maps `input_rx` closure to `SignalTerminate` so the `OSC 7577` resume record stays intact.
fn exit_reason_on_input_close() -> ExitReason {
    ExitReason::SignalTerminate
}

pub async fn run(
    url_arg: Option<String>,
    initial_review_id: Option<String>,
    resume_token: Option<RexResumeToken>,
) -> Result<()> {
    let env_url = std::env::var("KRAKOZHIA_URL").ok();
    let server_url = resolve_server_url(url_arg.as_deref(), env_url.as_deref(), None)
        .context("failed to resolve Krakozhia server URL")?;
    let client = KrakozhiaClient::connect(&server_url).context("failed to create HTTP client")?;
    tokio::task::spawn_blocking(ktui::ui::highlight::warm_engine);

    install_panic_hook();
    let _terminal_guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).context("failed to create ratatui terminal")?;

    let stop_input = Arc::new(AtomicBool::new(false));
    let mut input_rx = spawn_input_reader(Arc::clone(&stop_input));
    let (action_tx, mut action_rx) = mpsc::channel(ACTION_CHANNEL_CAPACITY);

    let mut state = AppState::new();
    let mut ctx = RuntimeContext {
        client: client.clone(),
        action_tx,
        review_stream: None,
        review_fetch_seq: 0,
        toast_expires_at: None,
        last_toast_seq: 0,
        last_rex_status: None,
        last_route: None,
        resume_token,
    };

    let mut workspace_sub = ctx.client.watch_workspace(WorkspaceRequest {
        reviews_limit: DEFAULT_WATCH_LIMIT,
        activity_limit: DEFAULT_WATCH_LIMIT,
    });

    if let Some(review_id) = initial_review_id.filter(|id| !id.trim().is_empty()) {
        state.route = Route::Detail {
            review_id: review_id.clone(),
        };
        state.detail = Some(DetailState::new(review_id.clone()));
        start_review_stream(&mut ctx, review_id.clone());
        spawn_get_review(&mut ctx, review_id);
    }

    let mut sigterm = signal(SignalKind::terminate()).context("failed to listen for SIGTERM")?;
    let mut sighup = signal(SignalKind::hangup()).context("failed to listen for SIGHUP")?;

    let mut current_interval = AnimClock::tick_interval(state.has_active_audit());
    let mut tick_timer = tokio::time::interval(current_interval);
    tick_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    sync_rex_reports(&state, &mut ctx);
    let mut last_layout = UiLayout::default();
    let mut render_cache = RenderCache::default();
    let mut click_tracker = ClickTracker::default();
    let exit_reason = loop {
        terminal
            .draw(|frame| {
                last_layout = render_with_cache(frame, &state, &mut render_cache);
            })
            .context("failed to render TUI frame")?;
        clamp_state_scrolls(&mut state, &last_layout);

        let desired_interval = AnimClock::tick_interval(state.has_active_audit());
        if desired_interval != current_interval {
            current_interval = desired_interval;
            tick_timer = tokio::time::interval(current_interval);
            tick_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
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
            maybe_ev = input_rx.recv() => {
                match maybe_ev {
                    Some(Event::Key(key)) => {
                        click_tracker.clear();
                        let effects = handle_key_event(&mut state, key);
                        if dispatch_effects(effects, &mut state, &mut ctx) {
                            break ExitReason::CleanQuit;
                        }
                    }
                    Some(Event::Mouse(mouse)) => {
                        let effects = handle_mouse_event(
                            &mut state,
                            &last_layout,
                            &mut click_tracker,
                            mouse,
                            Instant::now(),
                        );
                        if dispatch_effects(effects, &mut state, &mut ctx) {
                            break ExitReason::CleanQuit;
                        }
                    }
                    Some(Event::Resize(_, _)) | Some(_) => {}
                    None => break exit_reason_on_input_close(),
                }
            }
            maybe_ws = workspace_sub.receiver.recv() => {
                match maybe_ws {
                    Some(StreamEvent::Connected) => {
                        state.connected = true;
                        state.last_error = None;
                    }
                    Some(StreamEvent::Item(WorkspaceStreamItem::Snapshot(snap))) => {
                        state.apply_workspace_snapshot(*snap);
                    }
                    Some(StreamEvent::Item(WorkspaceStreamItem::Delta(delta))) => {
                        apply_workspace_delta_and_react(*delta, &mut state, &mut ctx);
                    }
                    Some(StreamEvent::Reconnecting { error, .. }) => {
                        state.connected = false;
                        state.last_error = Some(error);
                    }
                    Some(StreamEvent::Failed(err)) => {
                        state.connected = false;
                        state.last_error = Some(err.to_string());
                    }
                    None => {
                        state.connected = false;
                    }
                }
            }
            maybe_rv = recv_review_event(&mut ctx.review_stream) => {
                if let Some((stream_review_id, event)) = maybe_rv {
                    match event {
                        StreamEvent::Connected => {
                            state.connected = true;
                        }
                        StreamEvent::Item(item) => {
                            let effect = state.apply_review_stream_item(item);
                            match effect {
                                StreamEffect::RefreshDetail => {
                                    spawn_get_review(&mut ctx, stream_review_id);
                                }
                                StreamEffect::Deleted => {
                                    ctx.review_stream = None;
                                    ctx.review_fetch_seq = ctx.review_fetch_seq.wrapping_add(1);
                                }
                                StreamEffect::None => {}
                            }
                        }
                        StreamEvent::Reconnecting { error, .. } => {
                            state.last_error = Some(error);
                            state.mark_review_stream_reconnecting(&stream_review_id);
                        }
                        StreamEvent::Failed(err) => {
                            state.last_error = Some(err.to_string());
                        }
                    }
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
    fn clamp_state_scrolls_caps_findings_and_design_doc() {
        use ktui::ui::layout::ScrollRegion;
        use ratatui::layout::Rect;

        let mut layout = UiLayout::default();
        layout.findings.detail = Some(ScrollRegion {
            area: Rect::new(0, 0, 40, 10),
            max_scroll: 12,
        });
        layout.overview = Some(ScrollRegion {
            area: Rect::new(0, 0, 40, 10),
            max_scroll: 6,
        });
        layout.modal.design_doc = Some(ScrollRegion {
            area: Rect::new(0, 0, 40, 10),
            max_scroll: 5,
        });

        let mut state = AppState::new();
        let mut detail = DetailState::new("rev_1");
        detail.detail_scroll = usize::MAX;
        detail.overview_scroll = usize::MAX;
        state.detail = Some(detail);
        state.modal = Some(ModalState::DesignDoc { scroll: usize::MAX });
        clamp_state_scrolls(&mut state, &layout);
        assert_eq!(state.detail.as_ref().map(|d| d.detail_scroll), Some(12));
        assert_eq!(state.detail.as_ref().map(|d| d.overview_scroll), Some(6));
        assert!(matches!(
            state.modal,
            Some(ModalState::DesignDoc { scroll: 5 })
        ));
    }
}
