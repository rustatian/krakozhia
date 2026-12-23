use std::time::Instant;

use krakozhia_tui::api::{
    GetReviewParams, ReviewStreamItem, StartReviewAuditParams, StreamEvent, StreamSubscription,
    SubmitFixPlanParams,
};
use krakozhia_tui::pb;
use krakozhia_tui::rex::{format_osc_7501, open_external_url};
use krakozhia_tui::state::{
    AppState, DetailState, DetailTab, FocusPane, ModalState, PromptsPane, Route, TimestampKey,
    ToastLevel, is_actionable_finding,
};
use krakozhia_tui::ui::theme::sanitize_terminal_text;

use super::terminal::{current_unix_secs, emit_raw_sequences, emit_route_resume_record};
use super::{
    ActionResult, DEFAULT_LIST_LIMIT, ExternalUrlKind, RuntimeContext, RuntimeEffect,
    TOAST_DURATION,
};

pub(in crate::runtime) struct ReviewStreamHandle {
    pub(super) review_id: String,
    pub(super) sub: StreamSubscription<ReviewStreamItem>,
}

struct NewReviewNotice {
    id: String,
    project: String,
    title: String,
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

pub(super) fn spawn_get_review(ctx: &mut RuntimeContext, review_id: String, revision: i32) {
    ctx.review_fetch_seq = ctx.review_fetch_seq.wrapping_add(1);
    let seq = ctx.review_fetch_seq;
    let client = ctx.client.clone();
    let tx = ctx.action_tx.clone();
    tokio::spawn(async move {
        let result = client
            .get_review(GetReviewParams::metadata(review_id, revision))
            .await
            .map(Box::new)
            .map_err(|e| e.to_string());
        let _ = tx
            .send(ActionResult::LoadedReview {
                seq,
                revision,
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

pub(super) fn apply_workspace_delta_and_react(
    delta: pb::WorkspaceDelta,
    state: &mut AppState,
    ctx: &mut RuntimeContext,
) {
    let candidate = match delta.change.as_ref() {
        Some(pb::workspace_delta::Change::ReviewUpserted(pb_rev))
            if state.inbox.has_snapshot
                && (delta.seq == 0 || delta.seq >= state.inbox.last_seq) =>
        {
            pb_rev.review.as_ref().and_then(|review| {
                let is_archived = review.status == pb::ReviewStatus::Archived as i32;
                let created_at = TimestampKey::from_proto(review.created_at.as_ref());
                let is_strictly_newer = created_at
                    .is_some_and(|ts| state.inbox.max_seen_created_at.is_none_or(|max| ts > max));
                let is_unseen = !review.id.is_empty()
                    && !state
                        .inbox
                        .reviews
                        .iter()
                        .any(|existing| existing.review.id == review.id)
                    && !state.inbox.listed_reviews.as_deref().is_some_and(|listed| {
                        listed
                            .iter()
                            .any(|existing| existing.review.id == review.id)
                    });
                (!is_archived && is_unseen && is_strictly_newer).then(|| NewReviewNotice {
                    id: review.id.clone(),
                    project: review.project.clone(),
                    title: review.title.clone(),
                })
            })
        }
        _ => None,
    };
    let on_detail_other = candidate.as_ref().is_some_and(|notice| {
        matches!(
            &state.route,
            Route::Detail { review_id } if review_id != &notice.id
        )
    });
    let should_auto_switch = on_detail_other
        && state
            .detail
            .as_ref()
            .is_some_and(|d| d.active_tab == DetailTab::Graph)
        && !state.has_active_audit_for_current_review();

    state.apply_workspace_delta(delta);

    let Some(notice) = candidate else {
        return;
    };
    if should_auto_switch {
        state.route = Route::Detail {
            review_id: notice.id.clone(),
        };
        state.detail = Some(DetailState::new(notice.id.clone()));
        state.modal = None;
        state.focus = FocusPane::Main;
        start_review_stream(ctx, notice.id.clone());
        spawn_get_review(ctx, notice.id, 0);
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
                spawn_get_review(ctx, review_id, 0);
            }
            RuntimeEffect::BackToInbox => {
                ctx.review_stream = None;
                ctx.review_fetch_seq = ctx.review_fetch_seq.wrapping_add(1);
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
            } => {
                spawn_get_review(ctx, review_id, revision);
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
            seq,
            revision,
            result,
        } => {
            if seq != ctx.review_fetch_seq {
                return;
            }
            match result {
                Ok(detail) => {
                    let matches_route = matches!(
                        &state.route,
                        Route::Detail { review_id } if review_id == &detail.review.id
                    );
                    if !matches_route {
                        return;
                    }
                    let matches_request = state.detail.as_ref().is_none_or(|d| {
                        (revision == 0 && d.follow_latest) || d.viewed_revision == revision
                    });
                    if !matches_request {
                        return;
                    }
                    state.apply_review_detail(*detail);
                }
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
                if state.clear_deleted_review(&review_id) {
                    ctx.review_stream = None;
                    ctx.review_fetch_seq = ctx.review_fetch_seq.wrapping_add(1);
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
                        pane: PromptsPane::List,
                        selected_index: 0,
                        scroll: 0,
                        prompts,
                    },
                    Err(err) => ModalState::Prompts {
                        loading: false,
                        error: Some(err),
                        pane: PromptsPane::List,
                        selected_index: 0,
                        scroll: 0,
                        prompts: Vec::new(),
                    },
                });
            }
        }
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
    use krakozhia_tui::api::{
        ApiClient, ReviewAudit, ReviewAuditDetail, ReviewDetail, ReviewInfo, ReviewRevision,
        ReviewRevisionInfo, ReviewStreamEvent, ReviewStreamItem,
    };
    use krakozhia_tui::state::{RevisionNotice, StreamEffect};
    use tokio::sync::mpsc;

    use super::*;

    fn test_ctx() -> RuntimeContext {
        let client = ApiClient::connect("http://127.0.0.1:9090").expect("lazy client");
        let (action_tx, _rx) = mpsc::channel(4);
        RuntimeContext {
            client,
            action_tx,
            review_stream: None,
            review_fetch_seq: 0,
            temporal_ui_fallback: None,
            toast_expires_at: None,
            last_toast_seq: 0,
            last_rex_status: None,
            last_route: None,
            resume_token: None,
        }
    }

    fn detail_state_on(
        review_id: &str,
        rev: i32,
        tab: DetailTab,
        audit: Option<pb::AuditStatus>,
    ) -> AppState {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: review_id.to_string(),
        };
        let mut detail = DetailState::new(review_id);
        detail.select_tab(tab);
        detail.apply_detail(ReviewDetail {
            review: ReviewInfo {
                id: review_id.to_string(),
                title: "Active".to_string(),
                current_revision: rev,
                ..Default::default()
            },
            revisions: vec![ReviewRevisionInfo {
                revision: rev,
                ..Default::default()
            }],
            revision: ReviewRevision {
                revision: rev,
                ..Default::default()
            },
            latest_audit: audit.map(|status| ReviewAuditDetail {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: review_id.to_string(),
                    revision: rev,
                    status,
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        });
        state.detail = Some(detail);
        state
    }

    fn upsert_delta(
        seq: u64,
        id: &str,
        project: &str,
        title: &str,
        status: pb::ReviewStatus,
        created_secs: i64,
    ) -> pb::WorkspaceDelta {
        pb::WorkspaceDelta {
            seq,
            change: Some(pb::workspace_delta::Change::ReviewUpserted(
                pb::ReviewSummary {
                    review: Some(pb::Review {
                        id: id.to_string(),
                        project: project.to_string(),
                        title: title.to_string(),
                        status: status as i32,
                        current_revision: 1,
                        created_at: (created_secs > 0).then_some(prost_types::Timestamp {
                            seconds: created_secs,
                            nanos: 0,
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
    }

    fn snapshot_with_review(seq: u64, id: &str, created_secs: i64) -> pb::WorkspaceSnapshot {
        pb::WorkspaceSnapshot {
            seq,
            reviews: vec![pb::ReviewSummary {
                review: Some(pb::Review {
                    id: id.to_string(),
                    project: "krakozhia".to_string(),
                    title: "Existing".to_string(),
                    status: pb::ReviewStatus::Open as i32,
                    current_revision: 1,
                    created_at: Some(prost_types::Timestamp {
                        seconds: created_secs,
                        nanos: 0,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn stale_loaded_review_does_not_overwrite_active_review() {
        let mut state = detail_state_on("rev_active", 1, DetailTab::Graph, None);
        let mut ctx = test_ctx();
        apply_action_result(
            ActionResult::LoadedReview {
                seq: 0,
                revision: 1,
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
    async fn loaded_review_accepts_latest_zero_when_following_and_rejects_when_pinned() {
        let mut state = detail_state_on("rev_1", 2, DetailTab::Graph, None);
        if let Some(d) = state.detail.as_mut() {
            d.pending_revision_notice = Some(RevisionNotice {
                revision: 3,
                message: "ready".to_string(),
            });
        }
        let mut ctx = test_ctx();

        apply_action_result(
            ActionResult::LoadedReview {
                seq: 0,
                revision: 0,
                result: Ok(Box::new(ReviewDetail {
                    review: ReviewInfo {
                        id: "rev_1".to_string(),
                        title: "Rev 3".to_string(),
                        current_revision: 3,
                        ..Default::default()
                    },
                    revision: ReviewRevision {
                        revision: 3,
                        ..Default::default()
                    },
                    ..Default::default()
                })),
            },
            &mut state,
            &mut ctx,
        );
        let detail = state.detail.as_ref().expect("detail");
        assert_eq!(detail.viewed_revision, 3);
        assert!(detail.pending_revision_notice.is_none());

        // When pinned to older revision, revision == 0 responses must be ignored.
        if let Some(d) = state.detail.as_mut() {
            d.viewed_revision = 1;
            d.follow_latest = false;
        }
        apply_action_result(
            ActionResult::LoadedReview {
                seq: 0,
                revision: 0,
                result: Ok(Box::new(ReviewDetail {
                    review: ReviewInfo {
                        id: "rev_1".to_string(),
                        title: "Rev 4".to_string(),
                        current_revision: 4,
                        ..Default::default()
                    },
                    revision: ReviewRevision {
                        revision: 4,
                        ..Default::default()
                    },
                    ..Default::default()
                })),
            },
            &mut state,
            &mut ctx,
        );
        assert_eq!(state.detail.as_ref().map(|d| d.viewed_revision), Some(1));
    }

    #[tokio::test]
    async fn stale_loaded_review_revision_is_discarded() {
        let mut state = detail_state_on("rev_1", 2, DetailTab::Graph, None);
        let mut ctx = test_ctx();

        apply_action_result(
            ActionResult::LoadedReview {
                seq: 0,
                revision: 1,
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
            Some("Active")
        );
    }

    #[tokio::test]
    async fn out_of_order_loaded_review_seq_mismatch_is_ignored_for_ok_and_err() {
        let mut state = detail_state_on("rev_1", 3, DetailTab::Graph, None);
        let mut ctx = test_ctx();
        ctx.review_fetch_seq = 5;

        apply_action_result(
            ActionResult::LoadedReview {
                seq: 4,
                revision: 0,
                result: Ok(Box::new(ReviewDetail {
                    review: ReviewInfo {
                        id: "rev_1".to_string(),
                        title: "Stale r2".to_string(),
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
        assert_eq!(state.detail.as_ref().map(|d| d.viewed_revision), Some(3));
        assert_eq!(
            state
                .detail
                .as_ref()
                .and_then(|d| d.detail.as_ref())
                .map(|d| d.review.title.as_str()),
            Some("Active")
        );

        apply_action_result(
            ActionResult::LoadedReview {
                seq: 4,
                revision: 0,
                result: Err("stale network error".to_string()),
            },
            &mut state,
            &mut ctx,
        );
        assert!(state.toast.is_none());
    }

    #[tokio::test]
    async fn deleted_review_clears_focus_and_modal() {
        let mut state = detail_state_on("rev_1", 2, DetailTab::Graph, None);
        state.focus = FocusPane::Modal;
        state.modal = Some(ModalState::ConfirmDelete {
            review_id: "rev_1".to_string(),
            title: "Test".to_string(),
        });
        let mut ctx = test_ctx();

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
        assert!(ctx.toast_expires_at.is_some());
    }

    #[tokio::test]
    async fn workspace_delta_auto_switches_on_idle_graph_and_toasts_otherwise() {
        let mut ctx = test_ctx();

        // Snapshot must never auto-switch or emit toast.
        let mut snap_state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        snap_state.apply_workspace_snapshot(snapshot_with_review(10, "rev_snap", 1_000));
        assert_eq!(
            snap_state.route,
            Route::Detail {
                review_id: "rev_1".to_string()
            }
        );
        assert!(snap_state.toast.is_none());

        // Brand-new review on idle Graph switches automatically and clears stale modal.
        let mut graph_state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        graph_state.apply_workspace_snapshot(snapshot_with_review(10, "rev_1", 1_000));
        graph_state.modal = Some(ModalState::ConfirmDelete {
            review_id: "rev_1".to_string(),
            title: "Active".to_string(),
        });
        graph_state.focus = FocusPane::Modal;
        apply_workspace_delta_and_react(
            upsert_delta(
                11,
                "rev_new",
                "krakozhia",
                "New Push",
                pb::ReviewStatus::Open,
                1_010,
            ),
            &mut graph_state,
            &mut ctx,
        );
        assert_eq!(
            graph_state.route,
            Route::Detail {
                review_id: "rev_new".to_string()
            }
        );
        assert_eq!(
            graph_state.detail.as_ref().map(|d| d.active_tab),
            Some(DetailTab::Graph)
        );
        assert!(graph_state.modal.is_none());
        assert_eq!(graph_state.focus, FocusPane::Main);
        assert!(
            ctx.review_stream
                .as_ref()
                .is_some_and(|s| s.review_id == "rev_new")
        );
        assert_eq!(
            graph_state.toast.as_ref().map(|t| t.message.as_str()),
            Some("Switched to new review krakozhia: New Push")
        );

        // Existing review upsert does not re-switch or toast.
        graph_state.toast = None;
        apply_workspace_delta_and_react(
            upsert_delta(
                12,
                "rev_new",
                "krakozhia",
                "Updated",
                pb::ReviewStatus::Open,
                1_010,
            ),
            &mut graph_state,
            &mut ctx,
        );
        assert!(graph_state.toast.is_none());

        // On Findings tab, brand-new review stays put and emits toast.
        let mut findings_state = detail_state_on("rev_1", 1, DetailTab::Findings, None);
        findings_state.apply_workspace_snapshot(snapshot_with_review(12, "rev_1", 1_000));
        apply_workspace_delta_and_react(
            upsert_delta(
                13,
                "rev_2",
                "krakozhia",
                "Second",
                pb::ReviewStatus::Open,
                1_020,
            ),
            &mut findings_state,
            &mut ctx,
        );
        assert_eq!(
            findings_state.route,
            Route::Detail {
                review_id: "rev_1".to_string()
            }
        );
        assert_eq!(
            findings_state.toast.as_ref().map(|t| t.message.as_str()),
            Some("New review pushed: krakozhia (rev_2)")
        );

        // On Graph with an active audit, brand-new review stays put and emits toast.
        let mut active_state = detail_state_on(
            "rev_1",
            1,
            DetailTab::Graph,
            Some(pb::AuditStatus::Reviewing),
        );
        active_state.apply_workspace_snapshot(snapshot_with_review(13, "rev_1", 1_000));
        apply_workspace_delta_and_react(
            upsert_delta(
                14,
                "rev_3",
                "krakozhia",
                "Third",
                pb::ReviewStatus::Open,
                1_030,
            ),
            &mut active_state,
            &mut ctx,
        );
        assert_eq!(
            active_state.route,
            Route::Detail {
                review_id: "rev_1".to_string()
            }
        );
        assert_eq!(
            active_state.toast.as_ref().map(|t| t.message.as_str()),
            Some("New review pushed: krakozhia (rev_3)")
        );

        // Archived review upsert does not auto-switch or toast.
        let mut arch_state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        arch_state.apply_workspace_snapshot(snapshot_with_review(14, "rev_1", 1_000));
        apply_workspace_delta_and_react(
            upsert_delta(
                15,
                "rev_arch",
                "krakozhia",
                "Old",
                pb::ReviewStatus::Archived,
                1_040,
            ),
            &mut arch_state,
            &mut ctx,
        );
        assert_eq!(
            arch_state.route,
            Route::Detail {
                review_id: "rev_1".to_string()
            }
        );
        assert!(arch_state.toast.is_none());

        // Brand-new review that itself carries an active audit still switches idle Graph.
        let mut idle_state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        idle_state.apply_workspace_snapshot(snapshot_with_review(15, "rev_1", 1_000));
        let new_with_active_audit = pb::WorkspaceDelta {
            seq: 16,
            change: Some(pb::workspace_delta::Change::ReviewUpserted(
                pb::ReviewSummary {
                    review: Some(pb::Review {
                        id: "rev_4".to_string(),
                        project: "krakozhia".to_string(),
                        title: "Queued Audit".to_string(),
                        status: pb::ReviewStatus::Open as i32,
                        current_revision: 1,
                        created_at: Some(prost_types::Timestamp {
                            seconds: 1_050,
                            nanos: 0,
                        }),
                        ..Default::default()
                    }),
                    audit_summary: Some(pb::ReviewAuditSummary {
                        status: pb::AuditStatus::Queued as i32,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        };
        apply_workspace_delta_and_react(new_with_active_audit, &mut idle_state, &mut ctx);
        assert_eq!(
            idle_state.route,
            Route::Detail {
                review_id: "rev_4".to_string()
            }
        );
    }

    #[tokio::test]
    async fn unrelated_inbox_audit_does_not_block_auto_switch_on_idle_graph() {
        let mut ctx = test_ctx();
        let mut state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        state.apply_workspace_snapshot(pb::WorkspaceSnapshot {
            seq: 10,
            reviews: vec![pb::ReviewSummary {
                review: Some(pb::Review {
                    id: "rev_other".to_string(),
                    project: "krakozhia".to_string(),
                    title: "Other active".to_string(),
                    status: pb::ReviewStatus::Open as i32,
                    current_revision: 1,
                    created_at: Some(prost_types::Timestamp {
                        seconds: 1_000,
                        nanos: 0,
                    }),
                    ..Default::default()
                }),
                audit_summary: Some(pb::ReviewAuditSummary {
                    status: pb::AuditStatus::Reviewing as i32,
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        });

        apply_workspace_delta_and_react(
            upsert_delta(
                11,
                "rev_fresh",
                "krakozhia",
                "Fresh",
                pb::ReviewStatus::Open,
                1_010,
            ),
            &mut state,
            &mut ctx,
        );
        assert_eq!(
            state.route,
            Route::Detail {
                review_id: "rev_fresh".to_string()
            }
        );
    }

    #[tokio::test]
    async fn delta_without_snapshot_or_older_created_at_does_not_switch_or_toast() {
        let mut ctx = test_ctx();

        // Missing snapshot blocks auto-switch and toast.
        let mut no_snap = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        apply_workspace_delta_and_react(
            upsert_delta(
                1,
                "rev_unseen",
                "krakozhia",
                "Early",
                pb::ReviewStatus::Open,
                2_000,
            ),
            &mut no_snap,
            &mut ctx,
        );
        assert_eq!(
            no_snap.route,
            Route::Detail {
                review_id: "rev_1".to_string()
            }
        );
        assert!(no_snap.toast.is_none());

        // Reopened archived review or capped-snapshot update (created_at <= watermark) is ignored.
        let mut snap_state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        snap_state.apply_workspace_snapshot(snapshot_with_review(10, "rev_1", 1_000));
        for (seq, id, created_secs) in [
            (11, "rev_reopened", 900),
            (12, "rev_capped_equal", 1_000),
            (13, "rev_zero_ts", 0),
        ] {
            apply_workspace_delta_and_react(
                upsert_delta(
                    seq,
                    id,
                    "krakozhia",
                    "Old",
                    pb::ReviewStatus::Open,
                    created_secs,
                ),
                &mut snap_state,
                &mut ctx,
            );
        }
        assert_eq!(
            snap_state.route,
            Route::Detail {
                review_id: "rev_1".to_string()
            }
        );
        assert!(snap_state.toast.is_none());
    }

    #[tokio::test]
    async fn new_review_toasts_sanitize_untrusted_fields_individually() {
        let mut ctx = test_ctx();

        let mut graph_state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        graph_state.apply_workspace_snapshot(snapshot_with_review(10, "rev_1", 1_000));
        apply_workspace_delta_and_react(
            upsert_delta(
                11,
                "rev_safe",
                "proj\x1b]7501;state=error",
                "Visible Title\x1b[31m",
                pb::ReviewStatus::Open,
                1_010,
            ),
            &mut graph_state,
            &mut ctx,
        );
        assert_eq!(
            graph_state.toast.as_ref().map(|t| t.message.as_str()),
            Some("Switched to new review proj: Visible Title")
        );

        let mut findings_state = detail_state_on("rev_1", 1, DetailTab::Findings, None);
        findings_state.apply_workspace_snapshot(snapshot_with_review(10, "rev_1", 1_000));
        apply_workspace_delta_and_react(
            upsert_delta(
                11,
                "rev_2\x1b[2J",
                "proj\x1b]0;spoof",
                "Title",
                pb::ReviewStatus::Open,
                1_010,
            ),
            &mut findings_state,
            &mut ctx,
        );
        assert_eq!(
            findings_state.toast.as_ref().map(|t| t.message.as_str()),
            Some("New review pushed: proj (rev_2)")
        );
    }

    #[tokio::test]
    async fn sync_toast_expiry_arms_for_stream_and_key_toasts_and_clears_when_none() {
        let mut state = detail_state_on("rev_1", 2, DetailTab::Graph, None);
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
        let effect =
            state.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewStreamEvent {
                event: "review.deleted".to_string(),
                review_id: "rev_1".to_string(),
                ..Default::default()
            })));
        assert_eq!(effect, StreamEffect::Deleted);
        sync_toast_expiry(&state, &mut ctx);
        assert!(state.toast.is_some());
        assert!(ctx.toast_expires_at.is_some());
    }
}
