use std::collections::HashSet;
use std::io::{self, Write as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use clap::Parser;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use krakozhia_tui::api::{
    ApiClient, CompareReviewFileParams, CreateReviewCommentParams, GetReviewParams,
    ReviewAuditDetail, ReviewAuditRunPrompt, ReviewComment, ReviewDetail, ReviewInfo,
    ReviewStreamItem, ReviewSummary, StartReviewAuditParams, StreamEvent, StreamSubscription,
    SubmitFixPlanParams, WorkspaceStreamItem, resolve_grpc_url,
};
use krakozhia_tui::diff::{
    DiffDocument, DiffLineKind, DisplayRow, SyntaxHighlighter, build_diff_from_compare,
    build_diff_from_review, build_folded_rows,
};
use krakozhia_tui::pb;
use krakozhia_tui::rex::{
    RexResumeToken, RexStatusReport, RexStatusState, format_osc_7501, open_external_url,
};
use krakozhia_tui::state::{
    AnimClock, AppState, ComposerState, ComposerTarget, DetailState, DetailTab, FileCacheKey,
    FocusPane, InboxStatusFilter, ModalState, PendingLeaveAction, Route, StreamEffect, ToastLevel,
    ToastState, approve_disabled_reason, build_review_graph_layout, can_approve_summary,
    is_actionable_finding, is_blocking_audit_status,
};
use krakozhia_tui::ui::changes::{TreeRow, build_tree_rows, selected_file_meta};
use krakozhia_tui::ui::findings::{queue_counts, visible_findings};
use krakozhia_tui::ui::graph::flattened_nodes;
use krakozhia_tui::ui::render;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

const TOAST_DURATION: Duration = Duration::from_secs(4);
const INPUT_POLL_TIMEOUT: Duration = Duration::from_millis(50);
const ACTION_CHANNEL_CAPACITY: usize = 64;
const INPUT_CHANNEL_CAPACITY: usize = 64;
const DEFAULT_LIST_LIMIT: i32 = 100;

#[derive(Debug, Parser)]
#[command(
    name = "krakozhia-tui",
    about = "Terminal workbench for Krakozhia reviews"
)]
struct Cli {
    /// Optional gRPC server URL override.
    #[arg(long)]
    grpc_url: Option<String>,

    /// Optional review ID to open directly on startup.
    review_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitReason {
    CleanQuit,
    SignalTerminate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RuntimeEffect {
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
        compare_revision: i32,
    },
    EnsureSelectedFileLoaded,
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
    AskFinding {
        review_id: String,
        audit_id: String,
        finding_id: i64,
        body_md: String,
    },
    ToggleFileViewed {
        review_id: String,
        file_id: i64,
        viewed: bool,
    },
    CreateComment {
        params: CreateReviewCommentParams,
    },
    UpdateCommentStatus {
        review_id: String,
        comment_id: i64,
        status: pb::CommentStatus,
    },
}

enum ActionResult {
    ListedReviews {
        filter: InboxStatusFilter,
        result: Result<Vec<ReviewSummary>, String>,
    },
    LoadedReview {
        result: Result<Box<ReviewDetail>, String>,
    },
    LoadedFile {
        key: FileCacheKey,
        result: Result<Option<DiffDocument>, String>,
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
    ToggledFileViewed {
        file_id: i64,
        result: Result<bool, String>,
    },
    CreatedComment {
        result: Result<ReviewComment, String>,
    },
    UpdatedCommentStatus {
        result: Result<ReviewComment, String>,
    },
    LoadedTemporalFallback {
        url: String,
    },
}

struct ReviewStreamHandle {
    review_id: String,
    sub: StreamSubscription<ReviewStreamItem>,
}

struct RuntimeContext {
    client: ApiClient,
    action_tx: mpsc::Sender<ActionResult>,
    in_flight_files: HashSet<FileCacheKey>,
    review_stream: Option<ReviewStreamHandle>,
    temporal_ui_fallback: Option<String>,
    toast_expires_at: Option<Instant>,
    last_rex_status: Option<RexStatusReport>,
    last_route: Option<Route>,
    resume_token: Option<RexResumeToken>,
}

struct TerminalGuard {
    active: bool,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode().context("failed to enable terminal raw mode")?;
        if let Err(err) = execute!(io::stdout(), EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err).context("failed to enter alternate screen");
        }
        Ok(Self { active: true })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            restore_terminal();
            self.active = false;
        }
    }
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::sink)
        .try_init();
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn emit_raw_sequences(seqs: &[String]) {
    if seqs.is_empty() {
        return;
    }
    let mut out = io::stdout().lock();
    for seq in seqs {
        let _ = out.write_all(seq.as_bytes());
    }
    let _ = out.flush();
}

/// Builds terminal escape sequences emitted during shutdown.
fn build_exit_sequences(
    reason: ExitReason,
    resume_token: Option<&RexResumeToken>,
    pid: u32,
    unix_secs: u64,
) -> Vec<String> {
    match reason {
        ExitReason::CleanQuit => {
            let mut seqs = Vec::with_capacity(2);
            if let Some(token) = resume_token {
                seqs.push(token.format_clear(pid, unix_secs));
            }
            seqs.push(format_osc_7501(&RexStatusReport {
                state: RexStatusState::Clear,
                app: None,
                title: None,
                msg: None,
            }));
            seqs
        }
        ExitReason::SignalTerminate => Vec::new(),
    }
}

fn emit_route_resume_record(
    token: Option<&RexResumeToken>,
    route: &Route,
    pid: u32,
    unix_secs: u64,
) {
    let Some(token) = token else {
        return;
    };
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|p| p.to_str().map(str::to_string));
    let seq = match route {
        Route::Inbox => token.format_osc_7577(pid, unix_secs, &["krakozhia-tui"], cwd.as_deref()),
        Route::Detail { review_id } => token.format_osc_7577(
            pid,
            unix_secs,
            &["krakozhia-tui", review_id.as_str()],
            cwd.as_deref(),
        ),
    };
    emit_raw_sequences(&[seq]);
}

fn spawn_input_reader(stop: Arc<AtomicBool>) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(INPUT_CHANNEL_CAPACITY);
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match event::poll(INPUT_POLL_TIMEOUT) {
                Ok(true) => match event::read() {
                    Ok(ev) => {
                        if tx.blocking_send(ev).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                },
                Ok(false) => {}
                Err(_) => break,
            }
        }
    });
    rx
}

fn set_toast(state: &mut AppState, level: ToastLevel, message: impl Into<String>) {
    state.toast = Some(ToastState {
        level,
        message: message.into(),
        remaining_ticks: 10,
    });
}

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

fn handle_key_event(state: &mut AppState, key: KeyEvent) -> Vec<RuntimeEffect> {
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
        ModalState::Help | ModalState::Prompts { .. } => match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => close_focus(state),
            KeyCode::Down | KeyCode::Char('j') => {
                if let ModalState::Prompts {
                    loading,
                    error,
                    mut selected_index,
                    prompts,
                } = modal
                {
                    if !prompts.is_empty() {
                        selected_index = (selected_index + 1).min(prompts.len() - 1);
                    }
                    state.modal = Some(ModalState::Prompts {
                        loading,
                        error,
                        selected_index,
                        prompts,
                    });
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let ModalState::Prompts {
                    loading,
                    error,
                    mut selected_index,
                    prompts,
                } = modal
                {
                    selected_index = selected_index.saturating_sub(1);
                    state.modal = Some(ModalState::Prompts {
                        loading,
                        error,
                        selected_index,
                        prompts,
                    });
                }
            }
            _ => state.modal = Some(modal),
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
            KeyCode::Esc | KeyCode::Char('n' | 'N') => close_focus(state),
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
                            effects.push(RuntimeEffect::FetchReview {
                                review_id,
                                revision: detail_state.viewed_revision,
                                compare_revision: next_compare,
                            });
                        } else if let Some(rev) = detail.revisions.get(selected_index) {
                            detail_state.viewed_revision = rev.revision;
                            detail_state.selected_file_index = 0;
                            detail_state.diff_scroll = 0;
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

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
        let body = composer.body.trim().to_string();
        if body.is_empty() {
            set_toast(
                state,
                ToastLevel::Warning,
                "Cannot submit an empty message.",
            );
            return;
        }
        let target = composer.target.clone();
        let review_id = detail_state.review_id.clone();
        let revision = detail_state.viewed_revision;
        detail_state.composer = None;
        state.focus = FocusPane::Main;

        match target {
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
                    set_toast(
                        state,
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
                    set_toast(state, ToastLevel::Warning, reason);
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
                    set_toast(state, ToastLevel::Info, "No running audit to cancel.");
                }
            }
            return;
        }
        KeyCode::Char('o') => {
            let url = state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .and_then(|detail| {
                    if !detail.audit_workflow_url.is_empty() {
                        Some(detail.audit_workflow_url.clone())
                    } else if let Some(audit) = detail.latest_audit.as_ref()
                        && !audit.workflow_url.is_empty()
                    {
                        Some(audit.workflow_url.clone())
                    } else if !detail.url.is_empty() {
                        Some(detail.url.clone())
                    } else {
                        None
                    }
                });
            effects.push(RuntimeEffect::OpenExternalUrl { url });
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
                    prompts: Vec::new(),
                });
                state.focus = FocusPane::Modal;
                effects.push(RuntimeEffect::FetchPrompts {
                    review_id: detail.review.id.clone(),
                    audit_id: audit.audit.id.clone(),
                });
            } else {
                set_toast(state, ToastLevel::Info, "No audit prompts yet.");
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
                detail_state.select_tab(DetailTab::Findings);
            } else {
                set_toast(
                    state,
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
                set_toast(state, ToastLevel::Info, "Selected node cannot be retried.");
            }
        }
        _ => {}
    }
}

fn handle_findings_key(state: &mut AppState, key: KeyEvent, effects: &mut Vec<RuntimeEffect>) {
    struct AuditTarget {
        review_id: String,
        audit_id: String,
    }
    struct FindingTarget {
        id: i64,
        audit_id: String,
        file_path: String,
        start_line: i32,
    }

    let Some(detail_state) = state.detail.as_mut() else {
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
    let audit_info = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
        .map(|a| AuditTarget {
            review_id: a.audit.review_id.clone(),
            audit_id: a.audit.id.clone(),
        });
    let selected_info = selected.map(|f| FindingTarget {
        id: f.id,
        audit_id: f.audit_id.clone(),
        file_path: f.file_path.clone(),
        start_line: f.start_line,
    });

    match key.code {
        KeyCode::Down | KeyCode::Char('j') => {
            if !findings.is_empty() {
                detail_state.selected_finding_index =
                    (detail_state.selected_finding_index + 1).min(findings.len() - 1);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            detail_state.selected_finding_index =
                detail_state.selected_finding_index.saturating_sub(1);
        }
        KeyCode::Char('h') => {
            detail_state.show_hidden_findings = !detail_state.show_hidden_findings;
            detail_state.selected_finding_index = 0;
        }
        KeyCode::Char('c') => {
            detail_state.findings_node_filter = None;
            detail_state.selected_finding_index = 0;
        }
        KeyCode::Char('f') => {
            if let (Some(target), Some(audit)) = (selected_info, audit_info) {
                effects.push(RuntimeEffect::SetFindingDecision {
                    review_id: audit.review_id,
                    audit_id: audit.audit_id,
                    finding_id: target.id,
                    decision: pb::FindingFixDecision::Approved,
                });
            }
        }
        KeyCode::Char('s') => {
            if let (Some(target), Some(audit)) = (selected_info, audit_info) {
                effects.push(RuntimeEffect::SetFindingDecision {
                    review_id: audit.review_id,
                    audit_id: audit.audit_id,
                    finding_id: target.id,
                    decision: pb::FindingFixDecision::Rejected,
                });
            }
        }
        KeyCode::Char('0') => {
            if let (Some(target), Some(audit)) = (selected_info, audit_info) {
                effects.push(RuntimeEffect::SetFindingDecision {
                    review_id: audit.review_id,
                    audit_id: audit.audit_id,
                    finding_id: target.id,
                    decision: pb::FindingFixDecision::Pending,
                });
            }
        }
        KeyCode::Char('S') => {
            if let Some(audit) = audit_info {
                effects.push(RuntimeEffect::StageConfirmed {
                    review_id: audit.review_id,
                    audit_id: audit.audit_id,
                });
            }
        }
        KeyCode::Char('F') => {
            let counts = queue_counts(detail_state);
            state.modal = Some(ModalState::SubmitFixPlan {
                queued_count: counts.approved,
                use_queued: counts.approved > 0,
            });
            state.focus = FocusPane::Modal;
        }
        KeyCode::Char('m') => {
            if let Some(target) = selected_info {
                detail_state.composer = Some(ComposerState {
                    target: ComposerTarget::AskFinding {
                        finding_id: target.id,
                        audit_id: target.audit_id,
                    },
                    body: String::new(),
                });
                state.focus = FocusPane::Composer;
            }
        }
        KeyCode::Char('g') => {
            if let Some(target) = selected_info {
                let target_idx = detail_state
                    .detail
                    .as_ref()
                    .and_then(|d| d.files_meta.iter().position(|f| f.path == target.file_path));
                if let Some(idx) = target_idx {
                    detail_state.selected_file_index = idx;
                    detail_state.diff_scroll = (target.start_line.max(1) - 1) as usize;
                    detail_state.select_tab(DetailTab::Changes);
                    effects.push(RuntimeEffect::EnsureSelectedFileLoaded);
                } else {
                    set_toast(state, ToastLevel::Warning, "Finding file not in revision.");
                }
            }
        }
        _ => {}
    }
}

fn inline_comment_anchor(detail_state: &DetailState, path: &str) -> CommentAnchor {
    let key = FileCacheKey {
        revision: detail_state.viewed_revision,
        compare_revision: detail_state.compare_revision,
        path: path.to_string(),
    };
    if let Some(doc) = detail_state.file_cache.get(&key) {
        let rows = build_folded_rows(
            doc,
            detail_state.hunk_only.then_some(3),
            &detail_state.expanded_folds,
        );
        if let Some(DisplayRow::Line {
            segment_ix,
            line_ix,
        }) = rows.get(detail_state.diff_scroll)
            && let Some(line) = doc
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

struct CommentAnchor {
    side: pb::CommentSide,
    line: i32,
    snippet: String,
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
                });
                state.focus = FocusPane::Composer;
            }
        }
        KeyCode::Char('n') | KeyCode::Char('N') => {
            let forward = key.code == KeyCode::Char('n');
            if let Some(meta) = selected_file_meta(detail_state) {
                let cache_key = FileCacheKey {
                    revision: detail_state.viewed_revision,
                    compare_revision: detail_state.compare_revision,
                    path: meta.path.clone(),
                };
                if let Some(doc) = detail_state.file_cache.get(&cache_key) {
                    let rows = build_folded_rows(
                        doc,
                        detail_state.hunk_only.then_some(3),
                        &detail_state.expanded_folds,
                    );
                    let hunks = hunk_row_positions(doc, &rows);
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
                    revision: detail_state.viewed_revision,
                    compare_revision: detail_state.compare_revision,
                    path: meta.path.clone(),
                };
                if let Some(doc) = detail_state.file_cache.get(&cache_key) {
                    let rows = build_folded_rows(
                        doc,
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
                detail_state.diff_scroll = detail_state.diff_scroll.saturating_add(1);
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
                    TreeRow::File { meta_index, .. } => {
                        detail_state.selected_file_index = *meta_index;
                        detail_state.diff_scroll = 0;
                        detail_state.changes_focus_tree = false;
                        effects.push(RuntimeEffect::EnsureSelectedFileLoaded);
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
            ) && let Some(idx) = detail.files_meta.iter().position(|f| f.path == *path)
            {
                detail_state.selected_file_index = idx;
                detail_state.diff_scroll = 0;
                detail_state.select_tab(DetailTab::Changes);
                effects.push(RuntimeEffect::EnsureSelectedFileLoaded);
            }
        }
        KeyCode::Char('n') => {
            detail_state.composer = Some(ComposerState {
                target: ComposerTarget::GeneralComment,
                body: String::new(),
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

fn dispatch_effects(
    effects: Vec<RuntimeEffect>,
    state: &mut AppState,
    ctx: &mut RuntimeContext,
) -> bool {
    let mut should_quit = false;
    for effect in effects {
        match effect {
            RuntimeEffect::Quit => {
                should_quit = true;
            }
            RuntimeEffect::OpenDetail { review_id } => {
                start_review_stream(ctx, review_id.clone());
                spawn_get_review(ctx, review_id, 0, 0);
            }
            RuntimeEffect::BackToInbox => {
                ctx.review_stream = None;
                ctx.in_flight_files.clear();
            }
            RuntimeEffect::FetchListReviews { filter } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                let project = state.inbox.selected_project.clone().unwrap_or_default();
                let req_filter = filter.to_list_filter(&project, DEFAULT_LIST_LIMIT);
                tokio::spawn(async move {
                    let result = client
                        .list_reviews(req_filter)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::ListedReviews { filter, result })
                        .await;
                });
            }
            RuntimeEffect::FetchReview {
                review_id,
                revision,
                compare_revision,
            } => {
                spawn_get_review(ctx, review_id, revision, compare_revision);
            }
            RuntimeEffect::EnsureSelectedFileLoaded => {
                ensure_selected_file_loaded(state, ctx);
            }
            RuntimeEffect::ApproveReview {
                review_id,
                expected_revision,
            } => {
                spawn_update_status(
                    ctx,
                    review_id,
                    pb::ReviewStatus::Approved,
                    expected_revision,
                );
            }
            RuntimeEffect::UpdateReviewStatus {
                review_id,
                status,
                expected_revision,
            } => {
                spawn_update_status(ctx, review_id, status, expected_revision);
            }
            RuntimeEffect::DeleteReview { review_id } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .delete_review(&review_id)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::DeletedReview { review_id, result })
                        .await;
                });
            }
            RuntimeEffect::StartAudit {
                review_id,
                revision,
                mode,
                base_revision,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .start_review_audit(StartReviewAuditParams {
                            review_id,
                            revision,
                            mode,
                            base_revision,
                            reviewers: Vec::new(),
                        })
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedAudit {
                            message: "Audit started.",
                            result,
                        })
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
                        .cancel_review_audit(&review_id, &audit_id, "cancelled from krakozhia-tui")
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedAudit {
                            message: "Audit cancelled.",
                            result,
                        })
                        .await;
                });
            }
            RuntimeEffect::RetryAuditRun {
                review_id,
                audit_id,
                node_key,
                reviewer,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .retry_review_audit_run(&review_id, &audit_id, &node_key, &reviewer)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedAudit {
                            message: "Retry requested.",
                            result,
                        })
                        .await;
                });
            }
            RuntimeEffect::FetchPrompts {
                review_id,
                audit_id,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .get_review_audit_prompts(&review_id, &audit_id)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(ActionResult::LoadedPrompts { result }).await;
                });
            }
            RuntimeEffect::OpenExternalUrl { url } => {
                let target = url.or_else(|| ctx.temporal_ui_fallback.clone());
                match target {
                    Some(resolved) => {
                        if let Err(err) = open_external_url(&resolved) {
                            push_timed_toast(
                                state,
                                ctx,
                                ToastLevel::Error,
                                format!("Open URL failed: {err}"),
                            );
                        } else {
                            push_timed_toast(state, ctx, ToastLevel::Info, "Opened Temporal UI.");
                        }
                    }
                    None => {
                        push_timed_toast(
                            state,
                            ctx,
                            ToastLevel::Warning,
                            "No Temporal UI URL available.",
                        );
                    }
                }
            }
            RuntimeEffect::SetFindingDecision {
                review_id,
                audit_id,
                finding_id,
                decision,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .set_review_finding_decision(&review_id, &audit_id, finding_id, decision)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedAudit {
                            message: "Finding decision updated.",
                            result,
                        })
                        .await;
                });
            }
            RuntimeEffect::StageConfirmed {
                review_id,
                audit_id,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .stage_confirmed_findings(&review_id, &audit_id)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedAudit {
                            message: "Staged confirmed findings.",
                            result,
                        })
                        .await;
                });
            }
            RuntimeEffect::SubmitFixPlan {
                review_id,
                audit_id,
                use_queued,
            } => {
                let approved_finding_ids = if use_queued {
                    state
                        .detail
                        .as_ref()
                        .and_then(|d| d.detail.as_ref())
                        .and_then(|d| d.latest_audit.as_ref())
                        .map(|audit| {
                            audit
                                .findings
                                .iter()
                                .filter(|f| {
                                    is_actionable_finding(f)
                                        && f.human_decision == pb::FindingFixDecision::Approved
                                })
                                .map(|f| f.id)
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .submit_review_fix_plan(SubmitFixPlanParams {
                            review_id,
                            audit_id,
                            approved_finding_ids,
                            use_queued,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedAudit {
                            message: "Fix plan submitted.",
                            result,
                        })
                        .await;
                });
            }
            RuntimeEffect::AskFinding {
                review_id,
                audit_id,
                finding_id,
                body_md,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .ask_review_finding(&review_id, &audit_id, finding_id, &body_md)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedAudit {
                            message: "Question sent to reviewer.",
                            result,
                        })
                        .await;
                });
            }
            RuntimeEffect::ToggleFileViewed {
                review_id,
                file_id,
                viewed,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .set_review_file_viewed(&review_id, file_id, viewed)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::ToggledFileViewed { file_id, result })
                        .await;
                });
            }
            RuntimeEffect::CreateComment { params } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .create_review_comment(params)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(ActionResult::CreatedComment { result }).await;
                });
            }
            RuntimeEffect::UpdateCommentStatus {
                review_id,
                comment_id,
                status,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .update_review_comment_status(&review_id, comment_id, status)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(ActionResult::UpdatedCommentStatus { result }).await;
                });
            }
        }
    }
    should_quit
}

fn push_timed_toast(
    state: &mut AppState,
    ctx: &mut RuntimeContext,
    level: ToastLevel,
    message: impl Into<String>,
) {
    set_toast(state, level, message);
    ctx.toast_expires_at = Some(Instant::now() + TOAST_DURATION);
}

fn start_review_stream(ctx: &mut RuntimeContext, review_id: String) {
    let sub = ctx.client.watch_review_events(review_id.clone());
    ctx.review_stream = Some(ReviewStreamHandle { review_id, sub });
}

fn spawn_get_review(ctx: &RuntimeContext, review_id: String, revision: i32, compare_revision: i32) {
    let client = ctx.client.clone();
    let tx = ctx.action_tx.clone();
    tokio::spawn(async move {
        let result = client
            .get_review(GetReviewParams::metadata(
                review_id,
                revision,
                compare_revision,
            ))
            .await
            .map(Box::new)
            .map_err(|e| e.to_string());
        let _ = tx.send(ActionResult::LoadedReview { result }).await;
    });
}

fn spawn_update_status(
    ctx: &RuntimeContext,
    review_id: String,
    status: pb::ReviewStatus,
    expected_revision: i32,
) {
    let client = ctx.client.clone();
    let tx = ctx.action_tx.clone();
    tokio::spawn(async move {
        let result = client
            .update_review_status(&review_id, status, expected_revision)
            .await
            .map_err(|e| e.to_string());
        let _ = tx.send(ActionResult::UpdatedReviewStatus { result }).await;
    });
}

fn ensure_selected_file_loaded(state: &AppState, ctx: &mut RuntimeContext) {
    let Some(detail_state) = state.detail.as_ref() else {
        return;
    };
    let Some(meta) = selected_file_meta(detail_state) else {
        return;
    };
    if !meta.omitted_reason.is_empty() {
        return;
    }
    let key = FileCacheKey {
        revision: detail_state.viewed_revision,
        compare_revision: detail_state.compare_revision,
        path: meta.path.clone(),
    };
    if detail_state.file_cache.contains_key(&key) || ctx.in_flight_files.contains(&key) {
        return;
    }
    ctx.in_flight_files.insert(key.clone());
    let client = ctx.client.clone();
    let tx = ctx.action_tx.clone();
    let review_id = detail_state.review_id.clone();
    let file_id = meta.id;
    let compare_rev = detail_state.compare_revision;
    let viewed_rev = detail_state.viewed_revision;
    let path = meta.path.clone();

    tokio::spawn(async move {
        let result = if compare_rev > 0 {
            client
                .compare_review_file(CompareReviewFileParams {
                    review_id,
                    base_revision: compare_rev,
                    head_revision: viewed_rev,
                    path,
                })
                .await
                .map(|cmp| build_diff_from_compare(&cmp))
                .map_err(|e| e.to_string())
        } else {
            client
                .get_review_file(&review_id, file_id)
                .await
                .map(|file| build_diff_from_review(&file))
                .map_err(|e| e.to_string())
        };
        let _ = tx.send(ActionResult::LoadedFile { key, result }).await;
    });
}

fn apply_action_result(msg: ActionResult, state: &mut AppState, ctx: &mut RuntimeContext) {
    match msg {
        ActionResult::ListedReviews { filter, result } => {
            if state.inbox.status_filter != filter {
                return;
            }
            state.inbox.loading = false;
            match result {
                Ok(reviews) => state.inbox.set_listed_reviews(reviews),
                Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
            }
        }
        ActionResult::LoadedReview { result } => match result {
            Ok(detail) => {
                state.apply_review_detail(*detail);
                ensure_selected_file_loaded(state, ctx);
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::LoadedFile { key, result } => {
            ctx.in_flight_files.remove(&key);
            match result {
                Ok(Some(doc)) => {
                    if let Some(detail_state) = state.detail.as_mut() {
                        detail_state.file_cache.insert(key, doc);
                    }
                }
                Ok(None) => {}
                Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
            }
        }
        ActionResult::UpdatedReviewStatus { result } => match result {
            Ok(info) => {
                if let Some(detail_state) = state.detail.as_mut()
                    && let Some(detail) = detail_state.detail.as_mut()
                    && detail.review.id == info.id
                {
                    detail.review = info;
                }
                push_timed_toast(state, ctx, ToastLevel::Success, "Review status updated.");
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::DeletedReview { review_id, result } => match result {
            Ok(_) => {
                state.inbox.remove_review(&review_id);
                if matches!(&state.route, Route::Detail { review_id: cur } if cur == &review_id) {
                    state.route = Route::Inbox;
                    state.detail = None;
                    ctx.review_stream = None;
                }
                push_timed_toast(state, ctx, ToastLevel::Info, "Review deleted.");
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::UpdatedAudit { message, result } => match result {
            Ok(audit) => {
                if let Some(detail_state) = state.detail.as_mut() {
                    detail_state.apply_audit_detail(audit);
                }
                push_timed_toast(state, ctx, ToastLevel::Success, message);
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::LoadedPrompts { result } => {
            if let Some(ModalState::Prompts { .. }) = state.modal {
                state.modal = Some(match result {
                    Ok(prompts) => ModalState::Prompts {
                        loading: false,
                        error: None,
                        selected_index: 0,
                        prompts,
                    },
                    Err(err) => ModalState::Prompts {
                        loading: false,
                        error: Some(err),
                        selected_index: 0,
                        prompts: Vec::new(),
                    },
                });
            }
        }
        ActionResult::ToggledFileViewed { file_id, result } => match result {
            Ok(viewed) => {
                if let Some(detail_state) = state.detail.as_mut() {
                    detail_state.apply_file_viewed(file_id, viewed);
                }
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::CreatedComment { result } => match result {
            Ok(comment) => {
                if let Some(detail_state) = state.detail.as_mut() {
                    detail_state.apply_comment_delta(comment, None);
                }
                push_timed_toast(state, ctx, ToastLevel::Success, "Comment posted.");
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::UpdatedCommentStatus { result } => match result {
            Ok(comment) => {
                if let Some(detail_state) = state.detail.as_mut() {
                    detail_state.apply_comment_delta(comment, None);
                }
                push_timed_toast(state, ctx, ToastLevel::Success, "Comment updated.");
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::LoadedTemporalFallback { url } => {
            if !url.is_empty() {
                ctx.temporal_ui_fallback = Some(url);
            }
        }
    }
}

fn sync_rex_reports(state: &AppState, ctx: &mut RuntimeContext) {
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

async fn recv_review_event(
    stream: &mut Option<ReviewStreamHandle>,
) -> Option<(String, StreamEvent<ReviewStreamItem>)> {
    match stream.as_mut() {
        Some(handle) => handle
            .sub
            .receiver
            .recv()
            .await
            .map(|ev| (handle.review_id.clone(), ev)),
        None => std::future::pending().await,
    }
}

async fn run(cli: Cli, resume_token: Option<RexResumeToken>) -> Result<()> {
    let grpc_url = resolve_grpc_url(cli.grpc_url.as_deref())
        .context("failed to resolve Krakozhia gRPC URL")?;
    let client = ApiClient::connect(&grpc_url).context("failed to create gRPC client")?;
    let highlighter = SyntaxHighlighter::new();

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
        in_flight_files: HashSet::new(),
        review_stream: None,
        temporal_ui_fallback: None,
        toast_expires_at: None,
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
        reviews_limit: 50,
        activity_limit: 50,
    });

    if let Some(review_id) = cli.review_id.filter(|id| !id.trim().is_empty()) {
        state.route = Route::Detail {
            review_id: review_id.clone(),
        };
        state.detail = Some(DetailState::new(review_id.clone()));
        start_review_stream(&mut ctx, review_id.clone());
        spawn_get_review(&ctx, review_id, 0, 0);
    }

    let mut sigterm = signal(SignalKind::terminate()).context("failed to listen for SIGTERM")?;
    let mut sighup = signal(SignalKind::hangup()).context("failed to listen for SIGHUP")?;

    let mut current_interval = AnimClock::tick_interval(state.has_active_audit());
    let mut tick_timer = tokio::time::interval(current_interval);
    tick_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    sync_rex_reports(&state, &mut ctx);
    let exit_reason = loop {
        terminal
            .draw(|frame| render(frame, &state, &highlighter))
            .context("failed to render TUI frame")?;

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
                        let effects = handle_key_event(&mut state, key);
                        if dispatch_effects(effects, &mut state, &mut ctx) {
                            break ExitReason::CleanQuit;
                        }
                    }
                    Some(Event::Resize(_, _)) => {}
                    Some(_) => {}
                    None => break ExitReason::CleanQuit,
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
                        state.apply_workspace_delta(*delta);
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
                                    let rev = state.detail.as_ref().map_or(0, |d| d.viewed_revision);
                                    let cmp = state.detail.as_ref().map_or(0, |d| d.compare_revision);
                                    spawn_get_review(&ctx, stream_review_id, rev, cmp);
                                }
                                StreamEffect::Deleted => {
                                    ctx.review_stream = None;
                                    ctx.in_flight_files.clear();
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

fn main() -> Result<()> {
    // SAFETY: Invoked once during single-threaded startup before creating the
    // Tokio runtime, spawning threads, or spawning any child processes.
    let resume_token = unsafe { RexResumeToken::take_from_env() };
    let cli = Cli::parse();
    init_tracing();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build Tokio runtime")?;
    runtime.block_on(run(cli, resume_token))
}

#[cfg(test)]
mod tests {
    use krakozhia_tui::api::{ReviewAudit, ReviewFinding, ReviewRevision};

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn state_with_findings() -> AppState {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = DetailState::new("rev_1");
        detail.select_tab(DetailTab::Findings);
        detail.apply_detail(ReviewDetail {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                title: "Test review".to_string(),
                status: pb::ReviewStatus::Open,
                current_revision: 1,
                ..Default::default()
            },
            revision: ReviewRevision {
                revision: 1,
                status: pb::RevisionStatus::Ready,
                ..Default::default()
            },
            latest_audit: Some(ReviewAuditDetail {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 1,
                    status: pb::AuditStatus::AwaitingHuman,
                    ..Default::default()
                },
                findings: vec![ReviewFinding {
                    id: 77,
                    audit_id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 1,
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
    fn exit_sequences_clear_on_clean_quit_and_preserve_on_signal() {
        let token = RexResumeToken::from_raw("tok-exit").expect("token");
        let clean = build_exit_sequences(ExitReason::CleanQuit, Some(&token), 42, 1_760_000_000);
        assert_eq!(clean.len(), 2);
        assert!(clean[0].starts_with("\x1b]7577;"));
        assert!(clean[0].contains("clear=1"));
        assert_eq!(clean[1], "\x1b]7501;state=clear\x1b\\");

        let clean_no_token = build_exit_sequences(ExitReason::CleanQuit, None, 42, 1_760_000_000);
        assert_eq!(
            clean_no_token,
            vec!["\x1b]7501;state=clear\x1b\\".to_string()]
        );

        let sig =
            build_exit_sequences(ExitReason::SignalTerminate, Some(&token), 42, 1_760_000_000);
        assert!(sig.is_empty());
    }

    #[test]
    fn findings_f_queues_fix_without_quitting_and_q_quits() {
        let mut state = state_with_findings();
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
    fn quit_and_esc_guard_unsaved_drafts() {
        let mut state = state_with_findings();
        if let Some(detail) = state.detail.as_mut() {
            detail.composer = Some(ComposerState {
                target: ComposerTarget::GeneralComment,
                body: "Unfinished note".to_string(),
            });
        }
        // Close composer guard triggers on Esc while composer is open.
        let esc_effects = handle_key_event(&mut state, key(KeyCode::Esc));
        assert!(esc_effects.is_empty());
        assert_eq!(
            state.modal,
            Some(ModalState::UnsavedDrafts {
                action: PendingLeaveAction::DiscardComposer
            })
        );

        // Clearing modal allows direct quit test on unsaved draft guard via request_quit.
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
}
