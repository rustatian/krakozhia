use std::sync::Arc;
use std::time::Instant;

use krakozhia_tui::api::{
    CompareReviewFileParams, GetReviewParams, ReviewStreamItem, StartReviewAuditParams,
    StreamEvent, StreamSubscription, SubmitFixPlanParams,
};
use krakozhia_tui::diff::{build_diff_from_compare, build_diff_from_review};
use krakozhia_tui::pb;
use krakozhia_tui::rex::{format_osc_7501, open_external_url};
use krakozhia_tui::state::{
    AppState, CachedFile, ComposerTarget, FileCacheKey, FocusPane, ModalState, Route, ToastLevel,
    is_actionable_finding,
};
use krakozhia_tui::ui::changes::{resolve_line_row, selected_file_meta};

use super::terminal::{current_unix_secs, emit_raw_sequences, emit_route_resume_record};
use super::{
    ActionResult, DEFAULT_LIST_LIMIT, ExternalUrlKind, RuntimeContext, RuntimeEffect,
    TOAST_DURATION,
};

pub(in crate::runtime) struct ReviewStreamHandle {
    pub(super) review_id: String,
    pub(super) sub: StreamSubscription<ReviewStreamItem>,
}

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

pub(super) fn start_review_stream(ctx: &mut RuntimeContext, review_id: String) {
    let sub = ctx.client.watch_review_events(review_id.clone());
    ctx.review_stream = Some(ReviewStreamHandle { review_id, sub });
}

pub(super) fn spawn_get_review(
    ctx: &RuntimeContext,
    review_id: String,
    revision: i32,
    compare_revision: i32,
) {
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
        let _ = tx
            .send(ActionResult::LoadedReview {
                revision,
                compare_revision,
                result,
            })
            .await;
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

pub(super) fn ensure_selected_file_loaded(state: &AppState, ctx: &mut RuntimeContext) {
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
        review_id: detail_state.review_id.clone(),
        revision: detail_state.viewed_revision,
        compare_revision: detail_state.compare_revision,
        path: meta.path.clone(),
    };
    if detail_state.file_cache.contains_key(&key) || ctx.in_flight_files.contains(&key) {
        return;
    }
    ctx.in_flight_files.insert(key.clone());
    let client = ctx.client.clone();
    let highlighter = Arc::clone(&ctx.highlighter);
    let tx = ctx.action_tx.clone();
    let review_id = detail_state.review_id.clone();
    let file_id = meta.id;
    let compare_rev = detail_state.compare_revision;
    let viewed_rev = detail_state.viewed_revision;
    let path = meta.path.clone();

    tokio::spawn(async move {
        let raw_doc = if compare_rev > 0 {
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
        let result = match raw_doc {
            Ok(Some(doc)) => {
                tokio::task::spawn_blocking(move || CachedFile::with_highlights(doc, &highlighter))
                    .await
                    .map(Some)
                    .map_err(|e| e.to_string())
            }
            Ok(None) => Ok(None),
            Err(err) => Err(err),
        };
        let _ = tx.send(ActionResult::LoadedFile { key, result }).await;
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
            RuntimeEffect::OpenExternalUrl { url, kind } => {
                let target = match kind {
                    ExternalUrlKind::Temporal => url.or_else(|| ctx.temporal_ui_fallback.clone()),
                    ExternalUrlKind::Review => url,
                };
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
                            let message = match kind {
                                ExternalUrlKind::Temporal => "Opened Temporal UI.",
                                ExternalUrlKind::Review => "Opened review link.",
                            };
                            push_timed_toast(state, ctx, ToastLevel::Info, message);
                        }
                    }
                    None => {
                        let message = match kind {
                            ExternalUrlKind::Temporal => "No Temporal UI URL available.",
                            ExternalUrlKind::Review => "No review link available.",
                        };
                        push_timed_toast(state, ctx, ToastLevel::Warning, message);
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
                        .send(ActionResult::AskedFinding {
                            review_id,
                            audit_id,
                            finding_id,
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
                        .send(ActionResult::ToggledFileViewed {
                            review_id,
                            file_id,
                            result,
                        })
                        .await;
                });
            }
            RuntimeEffect::CreateComment { target, params } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                let review_id = params.review_id.clone();
                tokio::spawn(async move {
                    let result = client
                        .create_review_comment(params)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::CreatedComment {
                            review_id,
                            target,
                            result,
                        })
                        .await;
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
                    let _ = tx
                        .send(ActionResult::UpdatedCommentStatus { review_id, result })
                        .await;
                });
            }
        }
    }
    should_quit
}

fn finish_composer(state: &mut AppState, review_id: &str, target: &ComposerTarget, clear: bool) {
    let Some(detail_state) = state.detail.as_mut() else {
        return;
    };
    if detail_state.review_id != review_id {
        return;
    }
    let matches_target = detail_state
        .composer
        .as_ref()
        .is_some_and(|c| c.submitting && &c.target == target);
    if !matches_target {
        return;
    }
    if clear {
        detail_state.composer = None;
        state.focus = FocusPane::Main;
    } else if let Some(composer) = detail_state.composer.as_mut() {
        composer.submitting = false;
    }
}

pub(super) fn apply_action_result(
    msg: ActionResult,
    state: &mut AppState,
    ctx: &mut RuntimeContext,
) {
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
        ActionResult::LoadedReview {
            revision,
            compare_revision,
            result,
        } => match result {
            Ok(detail) => {
                let matches_route = matches!(
                    &state.route,
                    Route::Detail { review_id } if review_id == &detail.review.id
                );
                if !matches_route {
                    return;
                }
                let matches_request = state.detail.as_ref().is_none_or(|d| {
                    let rev_ok =
                        (revision == 0 && d.viewed_revision == 0) || d.viewed_revision == revision;
                    let cmp_ok = d.compare_revision == compare_revision;
                    rev_ok && cmp_ok
                });
                if !matches_request {
                    return;
                }
                state.apply_review_detail(*detail);
                ensure_selected_file_loaded(state, ctx);
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::LoadedFile { key, result } => {
            ctx.in_flight_files.remove(&key);
            match result {
                Ok(Some(cached)) => {
                    let Some(detail_state) = state
                        .detail
                        .as_mut()
                        .filter(|d| d.review_id == key.review_id)
                    else {
                        return;
                    };
                    if let Some(jump) = detail_state.pending_jump.as_ref()
                        && jump.key == key
                    {
                        let active_path_matches = selected_file_meta(detail_state)
                            .is_some_and(|meta| meta.path == key.path);
                        let is_active_target = active_path_matches
                            && detail_state.viewed_revision == key.revision
                            && detail_state.compare_revision == key.compare_revision;
                        if is_active_target {
                            detail_state.diff_scroll = resolve_line_row(
                                &cached.doc,
                                detail_state.hunk_only,
                                &mut detail_state.expanded_folds,
                                jump.side,
                                jump.line,
                            );
                        }
                        detail_state.pending_jump = None;
                    }
                    detail_state.file_cache.insert(key, cached);
                }
                Ok(None) => {
                    if let Some(detail_state) = state
                        .detail
                        .as_mut()
                        .filter(|d| d.review_id == key.review_id)
                        && detail_state
                            .pending_jump
                            .as_ref()
                            .is_some_and(|jump| jump.key == key)
                    {
                        detail_state.pending_jump = None;
                    }
                }
                Err(err) => {
                    if let Some(detail_state) = state
                        .detail
                        .as_mut()
                        .filter(|d| d.review_id == key.review_id)
                        && detail_state
                            .pending_jump
                            .as_ref()
                            .is_some_and(|jump| jump.key == key)
                    {
                        detail_state.pending_jump = None;
                    }
                    push_timed_toast(state, ctx, ToastLevel::Error, err);
                }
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
                if state.clear_deleted_review(&review_id) {
                    ctx.review_stream = None;
                    ctx.in_flight_files.clear();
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
        ActionResult::AskedFinding {
            review_id,
            audit_id,
            finding_id,
            result,
        } => {
            let target = ComposerTarget::AskFinding {
                finding_id,
                audit_id,
            };
            match result {
                Ok(audit) => {
                    if let Some(detail_state) = state.detail.as_mut() {
                        detail_state.apply_audit_detail(audit);
                    }
                    finish_composer(state, &review_id, &target, true);
                    push_timed_toast(
                        state,
                        ctx,
                        ToastLevel::Success,
                        "Question sent to reviewer.",
                    );
                }
                Err(err) => {
                    finish_composer(state, &review_id, &target, false);
                    push_timed_toast(state, ctx, ToastLevel::Error, err);
                }
            }
        }
        ActionResult::LoadedPrompts { result } => {
            if let Some(ModalState::Prompts { .. }) = state.modal {
                state.modal = Some(match result {
                    Ok(prompts) => ModalState::Prompts {
                        loading: false,
                        error: None,
                        selected_index: 0,
                        scroll: 0,
                        prompts,
                    },
                    Err(err) => ModalState::Prompts {
                        loading: false,
                        error: Some(err),
                        selected_index: 0,
                        scroll: 0,
                        prompts: Vec::new(),
                    },
                });
            }
        }
        ActionResult::ToggledFileViewed {
            review_id,
            file_id,
            result,
        } => match result {
            Ok(viewed) => {
                if let Some(detail_state) =
                    state.detail.as_mut().filter(|d| d.review_id == review_id)
                {
                    detail_state.apply_file_viewed(file_id, viewed);
                }
            }
            Err(err) => push_timed_toast(state, ctx, ToastLevel::Error, err),
        },
        ActionResult::CreatedComment {
            review_id,
            target,
            result,
        } => match result {
            Ok(comment) => {
                if let Some(detail_state) =
                    state.detail.as_mut().filter(|d| d.review_id == review_id)
                {
                    detail_state.apply_comment_delta(comment, None);
                }
                finish_composer(state, &review_id, &target, true);
                push_timed_toast(state, ctx, ToastLevel::Success, "Comment posted.");
            }
            Err(err) => {
                finish_composer(state, &review_id, &target, false);
                push_timed_toast(state, ctx, ToastLevel::Error, err);
            }
        },
        ActionResult::UpdatedCommentStatus { review_id, result } => match result {
            Ok(comment) => {
                if let Some(detail_state) =
                    state.detail.as_mut().filter(|d| d.review_id == review_id)
                {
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

pub(super) async fn recv_review_event(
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

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use krakozhia_tui::api::{ApiClient, ReviewComment, ReviewDetail, ReviewInfo, ReviewRevision};
    use krakozhia_tui::diff::{DiffDocument, SyntaxHighlighter};
    use krakozhia_tui::state::{ComposerState, DetailState};
    use tokio::sync::mpsc;

    use super::*;

    fn test_ctx() -> RuntimeContext {
        let client = ApiClient::connect("http://127.0.0.1:9090").expect("lazy client");
        let (action_tx, _rx) = mpsc::channel(4);
        RuntimeContext {
            client,
            highlighter: Arc::new(SyntaxHighlighter::new()),
            action_tx,
            in_flight_files: HashSet::new(),
            review_stream: None,
            temporal_ui_fallback: None,
            toast_expires_at: None,
            last_toast_seq: 0,
            last_rex_status: None,
            last_route: None,
            resume_token: None,
        }
    }

    #[tokio::test]
    async fn stale_loaded_review_does_not_overwrite_active_review() {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: "rev_active".to_string(),
        };
        let mut active = DetailState::new("rev_active");
        active.apply_detail(ReviewDetail {
            review: ReviewInfo {
                id: "rev_active".to_string(),
                title: "Active".to_string(),
                current_revision: 1,
                ..Default::default()
            },
            revision: ReviewRevision {
                revision: 1,
                ..Default::default()
            },
            ..Default::default()
        });
        state.detail = Some(active);

        let mut ctx = test_ctx();
        apply_action_result(
            ActionResult::LoadedReview {
                revision: 1,
                compare_revision: 0,
                result: Ok(Box::new(ReviewDetail {
                    review: ReviewInfo {
                        id: "rev_stale".to_string(),
                        title: "Stale".to_string(),
                        current_revision: 1,
                        ..Default::default()
                    },
                    revision: ReviewRevision {
                        revision: 1,
                        ..Default::default()
                    },
                    ..Default::default()
                })),
            },
            &mut state,
            &mut ctx,
        );

        assert_eq!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map(|d| d.review.id.as_str()),
            Some("rev_active")
        );
    }

    #[tokio::test]
    async fn loaded_file_ignores_cross_review_cache_entry() {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: "rev_active".to_string(),
        };
        state.detail = Some(DetailState::new("rev_active"));

        let mut ctx = test_ctx();
        let stale_key = FileCacheKey {
            review_id: "rev_other".to_string(),
            revision: 1,
            compare_revision: 0,
            path: "src/lib.rs".to_string(),
        };
        ctx.in_flight_files.insert(stale_key.clone());

        apply_action_result(
            ActionResult::LoadedFile {
                key: stale_key.clone(),
                result: Ok(Some(CachedFile::from_doc(DiffDocument::unchanged(
                    "src/lib.rs",
                    "rust",
                    "pub fn x() {}\n",
                )))),
            },
            &mut state,
            &mut ctx,
        );

        assert!(!ctx.in_flight_files.contains(&stale_key));
        assert!(
            state
                .detail
                .as_ref()
                .is_some_and(|d| d.file_cache.is_empty())
        );
    }

    #[tokio::test]
    async fn comment_rpc_failure_preserves_draft_and_success_clears_it() {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = DetailState::new("rev_1");
        detail.apply_detail(ReviewDetail {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                current_revision: 1,
                ..Default::default()
            },
            revision: ReviewRevision {
                revision: 1,
                ..Default::default()
            },
            ..Default::default()
        });
        detail.composer = Some(ComposerState {
            target: ComposerTarget::GeneralComment,
            body: "Important draft".to_string(),
            submitting: true,
        });
        state.detail = Some(detail);
        state.focus = FocusPane::Composer;

        let mut ctx = test_ctx();
        apply_action_result(
            ActionResult::CreatedComment {
                review_id: "rev_1".to_string(),
                target: ComposerTarget::GeneralComment,
                result: Err("server unavailable".to_string()),
            },
            &mut state,
            &mut ctx,
        );

        let after_err = state
            .detail
            .as_ref()
            .and_then(|d| d.composer.as_ref())
            .expect("draft preserved on error");
        assert_eq!(after_err.body, "Important draft");
        assert!(!after_err.submitting);

        if let Some(composer) = state.detail.as_mut().and_then(|d| d.composer.as_mut()) {
            composer.submitting = true;
        }
        apply_action_result(
            ActionResult::CreatedComment {
                review_id: "rev_1".to_string(),
                target: ComposerTarget::GeneralComment,
                result: Ok(ReviewComment {
                    id: 10,
                    review_id: "rev_1".to_string(),
                    revision: 1,
                    body: "Important draft".to_string(),
                    ..Default::default()
                }),
            },
            &mut state,
            &mut ctx,
        );

        assert!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.composer.as_ref())
                .is_none()
        );
        assert_eq!(state.focus, FocusPane::Main);
    }

    fn folded_doc(path: &str) -> DiffDocument {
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
        DiffDocument::from_snapshots(
            path,
            None,
            krakozhia_tui::diff::DiffFileStatus::Modified,
            "rust",
            &before,
            &after,
        )
    }

    fn state_with_two_files() -> AppState {
        use krakozhia_tui::api::{ReviewFileMeta, ReviewRevisionInfo};
        use krakozhia_tui::state::DetailTab;

        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: "rev_1".to_string(),
        };
        let mut detail = DetailState::new("rev_1");
        detail.select_tab(DetailTab::Changes);
        detail.apply_detail(ReviewDetail {
            review: ReviewInfo {
                id: "rev_1".to_string(),
                current_revision: 2,
                ..Default::default()
            },
            revisions: vec![
                ReviewRevisionInfo {
                    revision: 1,
                    ..Default::default()
                },
                ReviewRevisionInfo {
                    revision: 2,
                    ..Default::default()
                },
            ],
            revision: ReviewRevision {
                revision: 2,
                reading_order: vec!["src/b.rs".to_string()],
                ..Default::default()
            },
            files_meta: vec![
                ReviewFileMeta {
                    id: 1,
                    path: "src/a.rs".to_string(),
                    ..Default::default()
                },
                ReviewFileMeta {
                    id: 2,
                    path: "src/b.rs".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        state.detail = Some(detail);
        state
    }

    #[tokio::test]
    async fn stale_pending_jump_after_file_selection_does_not_clobber_scroll_or_folds() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use krakozhia_tui::state::PendingJump;

        use crate::runtime::keys::handle_key_event;

        let mut state = state_with_two_files();
        let stale_key = FileCacheKey {
            review_id: "rev_1".to_string(),
            revision: 2,
            compare_revision: 0,
            path: "src/a.rs".to_string(),
        };
        if let Some(detail) = state.detail.as_mut() {
            detail.pending_jump = Some(PendingJump {
                key: stale_key.clone(),
                side: pb::CommentSide::After,
                line: 8,
            });
            detail.changes_focus_tree = true;
            // Tree rows: 0 = Dir("src"), 1 = File("a.rs"), 2 = File("b.rs").
            detail.tree_cursor = 2;
        }
        let _ = handle_key_event(
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(
            state.detail.as_ref().map(|d| d.selected_file_index),
            Some(1)
        );
        assert!(
            state
                .detail
                .as_ref()
                .is_some_and(|d| d.pending_jump.is_none())
        );

        // Even if pending_jump remained set, LoadedFile ignores stale file targets.
        if let Some(detail) = state.detail.as_mut() {
            detail.diff_scroll = 3;
            detail.pending_jump = Some(PendingJump {
                key: stale_key.clone(),
                side: pb::CommentSide::After,
                line: 8,
            });
        }
        let mut ctx = test_ctx();
        apply_action_result(
            ActionResult::LoadedFile {
                key: stale_key,
                result: Ok(Some(CachedFile::from_doc(folded_doc("src/a.rs")))),
            },
            &mut state,
            &mut ctx,
        );

        let detail = state.detail.as_ref().expect("detail");
        assert_eq!(detail.diff_scroll, 3);
        assert!(detail.expanded_folds.is_empty());
        assert!(detail.pending_jump.is_none());
    }

    #[tokio::test]
    async fn stale_pending_jump_after_revision_switch_does_not_clobber_scroll_or_folds() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use krakozhia_tui::state::PendingJump;

        use crate::runtime::keys::handle_key_event;

        let mut state = state_with_two_files();
        let stale_key = FileCacheKey {
            review_id: "rev_1".to_string(),
            revision: 2,
            compare_revision: 0,
            path: "src/a.rs".to_string(),
        };
        if let Some(detail) = state.detail.as_mut() {
            detail.pending_jump = Some(PendingJump {
                key: stale_key.clone(),
                side: pb::CommentSide::After,
                line: 8,
            });
        }
        state.modal = Some(ModalState::RevisionPicker {
            compare: false,
            selected_index: 0,
        });
        let _ = handle_key_event(
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(state.detail.as_ref().map(|d| d.viewed_revision), Some(1));
        assert!(
            state
                .detail
                .as_ref()
                .is_some_and(|d| d.pending_jump.is_none())
        );

        // Even if pending_jump remained set, LoadedFile ignores stale revision targets.
        if let Some(detail) = state.detail.as_mut() {
            detail.diff_scroll = 4;
            detail.pending_jump = Some(PendingJump {
                key: stale_key.clone(),
                side: pb::CommentSide::After,
                line: 8,
            });
        }
        let mut ctx = test_ctx();
        apply_action_result(
            ActionResult::LoadedFile {
                key: stale_key,
                result: Ok(Some(CachedFile::from_doc(folded_doc("src/a.rs")))),
            },
            &mut state,
            &mut ctx,
        );

        let detail = state.detail.as_ref().expect("detail");
        assert_eq!(detail.diff_scroll, 4);
        assert!(detail.expanded_folds.is_empty());
        assert!(detail.pending_jump.is_none());
    }

    #[tokio::test]
    async fn stale_loaded_review_revision_and_compare_are_discarded() {
        let mut state = state_with_two_files();
        let mut ctx = test_ctx();

        apply_action_result(
            ActionResult::LoadedReview {
                revision: 1,
                compare_revision: 0,
                result: Ok(Box::new(ReviewDetail {
                    review: ReviewInfo {
                        id: "rev_1".to_string(),
                        title: "Old revision".to_string(),
                        current_revision: 2,
                        ..Default::default()
                    },
                    revision: ReviewRevision {
                        revision: 1,
                        ..Default::default()
                    },
                    ..Default::default()
                })),
            },
            &mut state,
            &mut ctx,
        );
        assert_eq!(state.detail.as_ref().map(|d| d.viewed_revision), Some(2));
        assert_eq!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map(|d| d.review.title.as_str()),
            Some("")
        );

        apply_action_result(
            ActionResult::LoadedReview {
                revision: 2,
                compare_revision: 1,
                result: Ok(Box::new(ReviewDetail {
                    review: ReviewInfo {
                        id: "rev_1".to_string(),
                        title: "Wrong compare".to_string(),
                        current_revision: 2,
                        ..Default::default()
                    },
                    revision: ReviewRevision {
                        revision: 2,
                        ..Default::default()
                    },
                    ..Default::default()
                })),
            },
            &mut state,
            &mut ctx,
        );
        assert_eq!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map(|d| d.review.title.as_str()),
            Some("")
        );
    }

    #[tokio::test]
    async fn loaded_file_clears_pending_jump_on_ok_none_and_err() {
        use krakozhia_tui::state::PendingJump;

        for is_err in [false, true] {
            let mut state = state_with_two_files();
            let key = FileCacheKey {
                review_id: "rev_1".to_string(),
                revision: 2,
                compare_revision: 0,
                path: "src/a.rs".to_string(),
            };
            if let Some(detail) = state.detail.as_mut() {
                detail.pending_jump = Some(PendingJump {
                    key: key.clone(),
                    side: pb::CommentSide::After,
                    line: 5,
                });
            }
            let mut ctx = test_ctx();
            let result = if is_err {
                Err("rpc failed".to_string())
            } else {
                Ok(None)
            };
            apply_action_result(
                ActionResult::LoadedFile { key, result },
                &mut state,
                &mut ctx,
            );
            assert!(
                state
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.pending_jump.is_none()),
                "pending_jump not cleared when is_err={is_err}"
            );
        }
    }

    #[tokio::test]
    async fn deleted_review_clears_in_flight_files_focus_and_modal() {
        let mut state = state_with_two_files();
        state.focus = FocusPane::Modal;
        state.modal = Some(ModalState::ConfirmDelete {
            review_id: "rev_1".to_string(),
            title: "Test".to_string(),
        });
        let mut ctx = test_ctx();
        ctx.in_flight_files.insert(FileCacheKey {
            review_id: "rev_1".to_string(),
            revision: 2,
            compare_revision: 0,
            path: "src/a.rs".to_string(),
        });

        apply_action_result(
            ActionResult::DeletedReview {
                review_id: "rev_1".to_string(),
                result: Ok("rev_1".to_string()),
            },
            &mut state,
            &mut ctx,
        );

        assert_eq!(state.route, Route::Inbox);
        assert!(state.detail.is_none());
        assert_eq!(state.focus, FocusPane::Main);
        assert!(state.modal.is_none());
        assert!(ctx.in_flight_files.is_empty());
        assert!(ctx.toast_expires_at.is_some());
    }

    #[tokio::test]
    async fn stale_toggle_file_viewed_and_comment_status_are_ignored() {
        use krakozhia_tui::api::ReviewCommentThread;

        let mut state = state_with_two_files();
        if let Some(detail) = state.detail.as_mut().and_then(|d| d.detail.as_mut()) {
            detail.comments.push(ReviewCommentThread {
                root: ReviewComment {
                    id: 1,
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    body: "orig".to_string(),
                    status: pb::CommentStatus::Open,
                    ..Default::default()
                },
                replies: Vec::new(),
            });
        }
        let mut ctx = test_ctx();

        apply_action_result(
            ActionResult::ToggledFileViewed {
                review_id: "rev_other".to_string(),
                file_id: 1,
                result: Ok(true),
            },
            &mut state,
            &mut ctx,
        );
        assert!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .is_some_and(|d| !d.files_meta[0].viewed)
        );

        apply_action_result(
            ActionResult::UpdatedCommentStatus {
                review_id: "rev_other".to_string(),
                result: Ok(ReviewComment {
                    id: 1,
                    review_id: "rev_1".to_string(),
                    revision: 2,
                    body: "corrupted".to_string(),
                    status: pb::CommentStatus::Resolved,
                    ..Default::default()
                }),
            },
            &mut state,
            &mut ctx,
        );
        assert_eq!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map(|d| d.comments[0].root.status),
            Some(pb::CommentStatus::Open)
        );
    }

    #[tokio::test]
    async fn sync_toast_expiry_arms_for_stream_and_key_toasts_and_clears_when_none() {
        use krakozhia_tui::api::{ReviewStreamEvent, ReviewStreamItem};

        let mut state = state_with_two_files();
        let mut ctx = test_ctx();

        // Key-triggered toast arms expiry.
        state.set_toast(ToastLevel::Warning, "key warning");
        sync_toast_expiry(&state, &mut ctx);
        let first_expiry = ctx.toast_expires_at.expect("first toast expiry");

        // Repeated identical toast still bumps toast_seq and re-arms expiry.
        state.set_toast(ToastLevel::Warning, "key warning");
        sync_toast_expiry(&state, &mut ctx);
        assert!(ctx.toast_expires_at.is_some_and(|t| t >= first_expiry));

        // Clearing toast clears expiry.
        state.toast = None;
        sync_toast_expiry(&state, &mut ctx);
        assert!(ctx.toast_expires_at.is_none());

        // Stream review.deleted toast arms expiry.
        let _ =
            state.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewStreamEvent {
                event: "review.deleted".to_string(),
                review_id: "rev_1".to_string(),
                ..Default::default()
            })));
        sync_toast_expiry(&state, &mut ctx);
        assert!(state.toast.is_some());
        assert!(ctx.toast_expires_at.is_some());
    }
}
