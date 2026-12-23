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
use krakozhia_tui::api::{
    ApiClient, ReviewAuditDetail, ReviewAuditRunPrompt, ReviewDetail, ReviewInfo, ReviewSummary,
    StreamEvent, WorkspaceStreamItem, resolve_grpc_url,
};
use krakozhia_tui::pb;
use krakozhia_tui::rex::{RexResumeToken, RexStatusReport};
use krakozhia_tui::state::{
    AnimClock, AppState, DetailState, InboxStatusFilter, ModalState, Route, StreamEffect,
};
use krakozhia_tui::ui::{UiLayout, render};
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
const DEFAULT_LIST_LIMIT: i32 = 100;
const DEFAULT_WATCH_LIMIT: i32 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExternalUrlKind {
    Temporal,
    Review,
}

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
    FetchReview {
        review_id: String,
        revision: i32,
    },
    ApproveReview {
        review_id: String,
        expected_revision: i32,
    },
    UpdateReviewStatus {
        review_id: String,
        status: pb::ReviewStatus,
        expected_revision: i32,
    },
    DeleteReview {
        review_id: String,
    },
    StartAudit {
        review_id: String,
        revision: i32,
        mode: pb::AuditMode,
        base_revision: i32,
    },
    CancelAudit {
        review_id: String,
        audit_id: String,
    },
    RetryAuditRun {
        review_id: String,
        audit_id: String,
        node_key: String,
        reviewer: String,
    },
    FetchPrompts {
        review_id: String,
        audit_id: String,
    },
    OpenExternalUrl {
        url: Option<String>,
        kind: ExternalUrlKind,
    },
    SetFindingDecision {
        review_id: String,
        audit_id: String,
        finding_id: i64,
        decision: pb::FindingFixDecision,
    },
    StageConfirmed {
        review_id: String,
        audit_id: String,
    },
    SubmitFixPlan {
        review_id: String,
        audit_id: String,
        use_queued: bool,
    },
}

pub(super) enum ActionResult {
    ListedReviews {
        filter: InboxStatusFilter,
        result: Result<Vec<ReviewSummary>, String>,
    },
    LoadedReview {
        seq: u64,
        revision: i32,
        result: Result<Box<ReviewDetail>, String>,
    },
    UpdatedReviewStatus {
        result: Result<ReviewInfo, String>,
    },
    DeletedReview {
        review_id: String,
        result: Result<String, String>,
    },
    UpdatedAudit {
        message: &'static str,
        result: Result<ReviewAuditDetail, String>,
    },
    LoadedPrompts {
        result: Result<Vec<ReviewAuditRunPrompt>, String>,
    },
    LoadedTemporalFallback {
        url: String,
    },
}

struct RuntimeContext {
    client: ApiClient,
    action_tx: mpsc::Sender<ActionResult>,
    review_stream: Option<ReviewStreamHandle>,
    review_fetch_seq: u64,
    temporal_ui_fallback: Option<String>,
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
    if let Some(detail_state) = state.detail.as_mut()
        && let Some(region) = layout.findings.detail
    {
        detail_state.detail_scroll = detail_state.detail_scroll.min(region.max_scroll);
    }
    match state.modal.as_mut() {
        Some(ModalState::Prompts { scroll, .. }) => {
            if let Some(region) = layout.modal.prompts_body {
                *scroll = (*scroll).min(region.max_scroll);
            }
        }
        Some(ModalState::DesignDoc { scroll }) => {
            if let Some(region) = layout.modal.design_doc {
                *scroll = (*scroll).min(region.max_scroll);
            }
        }
        _ => {}
    }
}

/// Maps `input_rx` closure to `SignalTerminate` so the `OSC 7577` resume record stays intact.
fn exit_reason_on_input_close() -> ExitReason {
    ExitReason::SignalTerminate
}

pub async fn run(
    grpc_url_arg: Option<String>,
    initial_review_id: Option<String>,
    resume_token: Option<RexResumeToken>,
) -> Result<()> {
    let grpc_url = resolve_grpc_url(grpc_url_arg.as_deref())
        .context("failed to resolve Krakozhia gRPC URL")?;
    let client = ApiClient::connect(&grpc_url).context("failed to create gRPC client")?;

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
        action_tx: action_tx.clone(),
        review_stream: None,
        review_fetch_seq: 0,
        temporal_ui_fallback: None,
        toast_expires_at: None,
        last_toast_seq: 0,
        last_rex_status: None,
        last_route: None,
        resume_token,
    };

    tokio::spawn(async move {
        if let Ok(meta) = client.get_meta().await {
            let _ = action_tx
                .send(ActionResult::LoadedTemporalFallback {
                    url: meta.temporal_ui_url,
                })
                .await;
        }
    });

    let mut workspace_sub = ctx.client.watch_workspace(pb::WatchWorkspaceRequest {
        reviews_limit: DEFAULT_WATCH_LIMIT,
        activity_limit: DEFAULT_WATCH_LIMIT,
    });

    if let Some(review_id) = initial_review_id.filter(|id| !id.trim().is_empty()) {
        state.route = Route::Detail {
            review_id: review_id.clone(),
        };
        state.detail = Some(DetailState::new(review_id.clone()));
        start_review_stream(&mut ctx, review_id.clone());
        spawn_get_review(&mut ctx, review_id, 0);
    }

    let mut sigterm = signal(SignalKind::terminate()).context("failed to listen for SIGTERM")?;
    let mut sighup = signal(SignalKind::hangup()).context("failed to listen for SIGHUP")?;

    let mut current_interval = AnimClock::tick_interval(state.has_active_audit());
    let mut tick_timer = tokio::time::interval(current_interval);
    tick_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    sync_rex_reports(&state, &mut ctx);
    let mut last_layout = UiLayout::default();
    let mut click_tracker = ClickTracker::default();
    let exit_reason = loop {
        terminal
            .draw(|frame| {
                last_layout = render(frame, &state);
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
                                    let rev = state
                                        .detail
                                        .as_ref()
                                        .filter(|d| !d.follow_latest)
                                        .map_or(0, |d| d.viewed_revision);
                                    spawn_get_review(&mut ctx, stream_review_id, rev);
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
    fn clamp_state_scrolls_caps_findings_prompts_and_design_doc() {
        use krakozhia_tui::state::PromptsPane;
        use krakozhia_tui::ui::layout::ScrollRegion;
        use ratatui::layout::Rect;

        let mut layout = UiLayout::default();
        layout.findings.detail = Some(ScrollRegion {
            area: Rect::new(0, 0, 40, 10),
            max_scroll: 12,
        });
        layout.modal.prompts_body = Some(ScrollRegion {
            area: Rect::new(0, 0, 40, 10),
            max_scroll: 7,
        });
        layout.modal.design_doc = Some(ScrollRegion {
            area: Rect::new(0, 0, 40, 10),
            max_scroll: 5,
        });

        let mut state = AppState::new();
        let mut detail = DetailState::new("rev_1");
        detail.detail_scroll = usize::MAX;
        state.detail = Some(detail);
        state.modal = Some(ModalState::Prompts {
            loading: false,
            error: None,
            pane: PromptsPane::Body,
            selected_index: 0,
            scroll: 99,
            prompts: Vec::new(),
        });
        clamp_state_scrolls(&mut state, &layout);
        assert_eq!(state.detail.as_ref().map(|d| d.detail_scroll), Some(12));
        assert!(matches!(
            state.modal,
            Some(ModalState::Prompts { scroll: 7, .. })
        ));

        state.modal = Some(ModalState::DesignDoc { scroll: usize::MAX });
        clamp_state_scrolls(&mut state, &layout);
        assert!(matches!(
            state.modal,
            Some(ModalState::DesignDoc { scroll: 5 })
        ));
    }
}
