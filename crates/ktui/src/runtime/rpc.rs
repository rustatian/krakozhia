use std::time::Instant;

use krakozhia_client::{
    GetReviewParams, ReviewStreamItem, StreamEvent, StreamSubscription, SubmitFixPlanParams,
};
use krakozhia_protocol::events::{WorkspaceDelta, WorkspaceDeltaChange};
use krakozhia_protocol::review::ReviewStatus;
use ktui::rex::format_osc_7501;
use ktui::state::{
    AppState, DetailState, DetailTab, FocusPane, Route, SendConfirmedBlock, ToastLevel,
    is_positive_timestamp, send_confirmed_block_reason, sorted_confirmed_finding_ids,
};
use ktui::ui::theme::sanitize_terminal_text;

use super::terminal::{current_unix_secs, emit_raw_sequences, emit_route_resume_record};
use super::{ActionResult, DEFAULT_LIST_LIMIT, RuntimeContext, RuntimeEffect, TOAST_DURATION};

const FINDINGS_CHANGED_MSG: &str =
    "Findings changed while dialog was open. Review and press S again.";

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
    let sub = ctx.client.watch_review_events(&review_id);
    ctx.review_stream = Some(ReviewStreamHandle { review_id, sub });
}

pub(super) fn spawn_get_review(ctx: &mut RuntimeContext, review_id: String) {
    ctx.review_fetch_seq = ctx.review_fetch_seq.wrapping_add(1);
    let seq = ctx.review_fetch_seq;
    let client = ctx.client.clone();
    let tx = ctx.action_tx.clone();
    tokio::spawn(async move {
        let result = client
            .get_review(&GetReviewParams::metadata(review_id, 0))
            .await
            .map(Box::new)
            .map_err(|e| e.to_string());
        let _ = tx.send(ActionResult::LoadedReview { seq, result }).await;
    });
}

fn spawn_update_status(
    ctx: &RuntimeContext,
    review_id: String,
    status: ReviewStatus,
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
    delta: WorkspaceDelta,
    state: &mut AppState,
    ctx: &mut RuntimeContext,
) {
    let candidate = match &delta.change {
        WorkspaceDeltaChange::ReviewUpserted(summary)
            if state.inbox.has_snapshot
                && (delta.seq == 0 || delta.seq >= state.inbox.last_seq) =>
        {
            let review = &summary.review;
            let is_archived = review.status == ReviewStatus::Archived;
            let is_strictly_newer = is_positive_timestamp(review.created_at)
                && state
                    .inbox
                    .max_seen_created_at
                    .is_none_or(|max| review.created_at > max);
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
        state.inbox.select_review_by_id(&notice.id);
        state.route = Route::Detail {
            review_id: notice.id.clone(),
        };
        state.detail = Some(DetailState::new(notice.id.clone()));
        state.modal = None;
        state.focus = FocusPane::Main;
        start_review_stream(ctx, notice.id.clone());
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
                spawn_get_review(ctx, review_id);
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
                        .list_reviews(&req_filter)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::ListedReviews { filter, result })
                        .await;
                });
            }
            RuntimeEffect::ApproveReview {
                review_id,
                expected_revision,
            } => {
                spawn_update_status(ctx, review_id, ReviewStatus::Approved, expected_revision);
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
            RuntimeEffect::CancelAudit {
                review_id,
                audit_id,
            } => {
                let client = ctx.client.clone();
                let tx = ctx.action_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .cancel_review_audit(&review_id, &audit_id, "cancelled from ktui")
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
                    detail.agent_online,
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
                        .submit_review_fix_plan(&SubmitFixPlanParams {
                            review_id,
                            audit_id,
                            approved_finding_ids: live_confirmed_ids,
                            use_queued: false,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx
                        .send(ActionResult::UpdatedAudit {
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
        ActionResult::LoadedReview { seq, result } => {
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
    use chrono::{DateTime, Utc};
    use krakozhia_client::{KrakozhiaClient, ReviewStreamItem};
    use krakozhia_protocol::audit::{
        ReviewAudit, ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditStatus,
        ReviewAuditSummary,
    };
    use krakozhia_protocol::events::{ReviewEvent, WorkspaceSnapshot};
    use krakozhia_protocol::review::{
        Review, ReviewDetail, ReviewRevision, ReviewRevisionInfo, ReviewSummary, RevisionStatus,
        SnapshotOrigin,
    };
    use ktui::state::{ModalState, StreamEffect};
    use tokio::sync::mpsc;

    use super::*;

    fn ts(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).expect("ts")
    }

    fn test_ctx() -> RuntimeContext {
        let client = KrakozhiaClient::connect("http://127.0.0.1:8080").expect("client");
        let (action_tx, _rx) = mpsc::channel(4);
        RuntimeContext {
            client,
            action_tx,
            review_stream: None,
            review_fetch_seq: 0,
            toast_expires_at: None,
            last_toast_seq: 0,
            last_rex_status: None,
            last_route: None,
            resume_token: None,
        }
    }

    fn make_detail(
        id: &str,
        title: &str,
        rev: i32,
        audit: Option<ReviewAuditStatus>,
    ) -> ReviewDetail {
        ReviewDetail {
            url: String::new(),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online: false,
            review: Review {
                id: id.to_string(),
                project: "krakozhia".to_string(),
                repo_full_name: String::new(),
                title: title.to_string(),
                branch: String::new(),
                base_ref: String::new(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status: ReviewStatus::Open,
                current_revision: rev,
                created_at: ts(1_000),
                updated_at: ts(1_000),
            },
            revisions: vec![ReviewRevisionInfo {
                revision: rev,
                head_sha: String::new(),
                step_summary_md: String::new(),
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(1_000),
            }],
            revision: ReviewRevision {
                review_id: id.to_string(),
                revision: rev,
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
                created_at: ts(1_000),
            },
            files: Vec::new(),
            files_meta: Vec::new(),
            latest_audit: audit.map(|status| ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: id.to_string(),
                    revision: rev,
                    mode: ReviewAuditMode::Full,
                    base_revision: 0,
                    reviewer_scope: krakozhia_protocol::audit::ReviewerScope::Both,
                    workflow_id: String::new(),
                    workflow_run_id: String::new(),
                    status,
                    triage_summary_md: String::new(),
                    error_message: String::new(),
                    graph_edges: Vec::new(),
                    created_at: ts(1_000),
                    updated_at: ts(1_000),
                },
                runs: Vec::new(),
                findings: Vec::new(),
                workflow_url: String::new(),
            }),
        }
    }

    fn detail_state_on(
        review_id: &str,
        rev: i32,
        tab: DetailTab,
        audit: Option<ReviewAuditStatus>,
    ) -> AppState {
        let mut state = AppState::new();
        state.route = Route::Detail {
            review_id: review_id.to_string(),
        };
        let mut detail = DetailState::new(review_id);
        detail.select_tab(tab);
        detail.apply_detail(make_detail(review_id, "Active", rev, audit));
        state.detail = Some(detail);
        state
    }

    fn make_summary(
        id: &str,
        project: &str,
        title: &str,
        status: ReviewStatus,
        created_secs: i64,
        audit_status: Option<ReviewAuditStatus>,
    ) -> ReviewSummary {
        ReviewSummary {
            url: String::new(),
            review: Review {
                id: id.to_string(),
                project: project.to_string(),
                repo_full_name: String::new(),
                title: title.to_string(),
                branch: String::new(),
                base_ref: String::new(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status,
                current_revision: 1,
                created_at: ts(created_secs),
                updated_at: ts(created_secs),
            },
            file_count: 0,
            added_lines: 0,
            deleted_lines: 0,
            latest_revision_status: RevisionStatus::Ready,
            audit_summary: audit_status.map(|st| ReviewAuditSummary {
                status: st,
                ..Default::default()
            }),
        }
    }

    fn upsert_delta(
        seq: u64,
        id: &str,
        project: &str,
        title: &str,
        status: ReviewStatus,
        created_secs: i64,
    ) -> WorkspaceDelta {
        WorkspaceDelta {
            seq,
            change: WorkspaceDeltaChange::ReviewUpserted(Box::new(make_summary(
                id,
                project,
                title,
                status,
                created_secs,
                None,
            ))),
        }
    }

    fn snapshot_with_review(seq: u64, id: &str, created_secs: i64) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            seq,
            reviews: vec![make_summary(
                id,
                "krakozhia",
                "Existing",
                ReviewStatus::Open,
                created_secs,
                None,
            )],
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
                result: Ok(Box::new(make_detail("rev_stale", "Stale", 1, None))),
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
    async fn out_of_order_loaded_review_seq_mismatch_is_ignored_for_ok_and_err() {
        let mut state = detail_state_on("rev_1", 3, DetailTab::Graph, None);
        let mut ctx = test_ctx();
        ctx.review_fetch_seq = 5;

        apply_action_result(
            ActionResult::LoadedReview {
                seq: 4,
                result: Ok(Box::new(make_detail("rev_1", "Stale r2", 2, None))),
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
            Some("Active")
        );

        apply_action_result(
            ActionResult::LoadedReview {
                seq: 4,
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
                result: Ok(()),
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

        let mut snap_state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        snap_state.apply_workspace_snapshot(snapshot_with_review(10, "rev_snap", 1_000));
        assert_eq!(
            snap_state.route,
            Route::Detail {
                review_id: "rev_1".to_string()
            }
        );
        assert!(snap_state.toast.is_none());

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
                ReviewStatus::Open,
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
            graph_state
                .inbox
                .selected_review()
                .map(|r| r.review.id.as_str()),
            Some("rev_new")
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

        graph_state.toast = None;
        apply_workspace_delta_and_react(
            upsert_delta(
                12,
                "rev_new",
                "krakozhia",
                "Updated",
                ReviewStatus::Open,
                1_010,
            ),
            &mut graph_state,
            &mut ctx,
        );
        assert!(graph_state.toast.is_none());

        let mut findings_state = detail_state_on("rev_1", 1, DetailTab::Findings, None);
        findings_state.apply_workspace_snapshot(snapshot_with_review(12, "rev_1", 1_000));
        apply_workspace_delta_and_react(
            upsert_delta(
                13,
                "rev_2",
                "krakozhia",
                "Second",
                ReviewStatus::Open,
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

        let mut active_state = detail_state_on(
            "rev_1",
            1,
            DetailTab::Graph,
            Some(ReviewAuditStatus::Reviewing),
        );
        active_state.apply_workspace_snapshot(snapshot_with_review(13, "rev_1", 1_000));
        apply_workspace_delta_and_react(
            upsert_delta(14, "rev_3", "krakozhia", "Third", ReviewStatus::Open, 1_030),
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

        let mut arch_state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        arch_state.apply_workspace_snapshot(snapshot_with_review(14, "rev_1", 1_000));
        apply_workspace_delta_and_react(
            upsert_delta(
                15,
                "rev_arch",
                "krakozhia",
                "Old",
                ReviewStatus::Archived,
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

        let mut idle_state = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        idle_state.apply_workspace_snapshot(snapshot_with_review(15, "rev_1", 1_000));
        let new_with_active_audit = WorkspaceDelta {
            seq: 16,
            change: WorkspaceDeltaChange::ReviewUpserted(Box::new(make_summary(
                "rev_4",
                "krakozhia",
                "Queued Audit",
                ReviewStatus::Open,
                1_050,
                Some(ReviewAuditStatus::Queued),
            ))),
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
        state.apply_workspace_snapshot(WorkspaceSnapshot {
            seq: 10,
            reviews: vec![make_summary(
                "rev_other",
                "krakozhia",
                "Other active",
                ReviewStatus::Open,
                1_000,
                Some(ReviewAuditStatus::Reviewing),
            )],
            ..Default::default()
        });

        apply_workspace_delta_and_react(
            upsert_delta(
                11,
                "rev_fresh",
                "krakozhia",
                "Fresh",
                ReviewStatus::Open,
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

        let mut no_snap = detail_state_on("rev_1", 1, DetailTab::Graph, None);
        apply_workspace_delta_and_react(
            upsert_delta(
                1,
                "rev_unseen",
                "krakozhia",
                "Early",
                ReviewStatus::Open,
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
                    ReviewStatus::Open,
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
                ReviewStatus::Open,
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
                ReviewStatus::Open,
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
    async fn returning_to_inbox_selects_auto_switched_review_after_status_change() {
        let mut ctx = test_ctx();
        let mut state = detail_state_on("rev_a", 1, DetailTab::Graph, None);
        state
            .inbox
            .set_status_filter(ktui::state::InboxStatusFilter::Open);
        state.apply_workspace_snapshot(snapshot_with_review(10, "rev_a", 1_000));
        state.inbox.reviews[0].review.updated_at = ts(2_000);

        apply_workspace_delta_and_react(
            upsert_delta(
                11,
                "rev_b",
                "krakozhia",
                "Draft B",
                ReviewStatus::Draft,
                1_010,
            ),
            &mut state,
            &mut ctx,
        );
        assert_eq!(
            state.route,
            Route::Detail {
                review_id: "rev_b".to_string()
            }
        );
        assert_eq!(
            state.inbox.selected_review().map(|r| r.review.id.as_str()),
            Some("rev_a")
        );

        // Before returning to Inbox, rev_b transitions to Open and appears at index 1.
        apply_workspace_delta_and_react(
            upsert_delta(
                12,
                "rev_b",
                "krakozhia",
                "Open B",
                ReviewStatus::Open,
                1_010,
            ),
            &mut state,
            &mut ctx,
        );
        let effects = super::super::keys::handle_key_event(
            &mut state,
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Esc,
                crossterm::event::KeyModifiers::NONE,
            ),
        );
        assert_eq!(state.route, Route::Inbox);
        assert!(state.detail.is_none());
        assert_eq!(effects, vec![RuntimeEffect::BackToInbox]);
        assert_eq!(
            state.inbox.selected_review().map(|r| r.review.id.as_str()),
            Some("rev_b")
        );
    }

    #[tokio::test]
    async fn sync_toast_expiry_arms_for_stream_and_key_toasts_and_clears_when_none() {
        let mut state = detail_state_on("rev_1", 2, DetailTab::Graph, None);
        let mut ctx = test_ctx();

        state.set_toast(ToastLevel::Warning, "key warning");
        sync_toast_expiry(&state, &mut ctx);
        let first_expiry = ctx.toast_expires_at.expect("first toast expiry");

        state.set_toast(ToastLevel::Warning, "key warning");
        sync_toast_expiry(&state, &mut ctx);
        assert!(ctx.toast_expires_at.is_some_and(|t| t >= first_expiry));

        state.toast = None;
        sync_toast_expiry(&state, &mut ctx);
        assert!(ctx.toast_expires_at.is_none());

        let effect =
            state.apply_review_stream_item(ReviewStreamItem::Event(Box::new(ReviewEvent {
                event: "review.deleted".to_string(),
                review_id: "rev_1".to_string(),
                revision: 0,
                status: String::new(),
                audit_id: String::new(),
                audit_status: String::new(),
                finding_id: 0,
                agent_status: None,
                watchers: 0,
                audit_detail: None,
                review_summary: None,
            })));
        assert_eq!(effect, StreamEffect::Deleted);
        sync_toast_expiry(&state, &mut ctx);
        assert!(state.toast.is_some());
        assert!(ctx.toast_expires_at.is_some());
    }

    #[tokio::test]
    async fn send_confirmed_posts_only_confirmed_ids_with_use_queued_false_and_aborts_when_empty() {
        use krakozhia_protocol::finding::{
            ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision,
            ReviewFindingLikelihood, ReviewFindingSeverity, ReviewFindingSide,
            ReviewFindingTriageStatus,
        };
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;

        let make_finding =
            |id: i64, triage_status, duplicate_of_id, fixed_in_revision| ReviewFinding {
                id,
                audit_id: "aud_1".to_string(),
                review_id: "rev_1".to_string(),
                revision: 1,
                reviewer: "agy".to_string(),
                node_key: "agy".to_string(),
                found_by_nodes: Vec::new(),
                anchor_verified: None,
                duplicate_of_id,
                severity: ReviewFindingSeverity::High,
                likelihood: ReviewFindingLikelihood::High,
                category: ReviewFindingCategory::Bug,
                file_path: "src/lib.rs".to_string(),
                side: ReviewFindingSide::After,
                start_line: 1,
                end_line: 1,
                code_snippet: String::new(),
                title: format!("f{id}"),
                body_md: String::new(),
                trigger_md: String::new(),
                suggested_fix_md: String::new(),
                references: Vec::new(),
                triage_status,
                main_agent_note: String::new(),
                human_decision: ReviewFindingHumanDecision::Pending,
                fixed_in_revision,
                created_at: ts(1_000),
                updated_at: ts(1_000),
            };

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let resp_body = serde_json::to_string(
            &make_detail("rev_1", "Active", 1, Some(ReviewAuditStatus::FixesApproved))
                .latest_audit
                .expect("audit"),
        )
        .expect("json");
        use std::time::Duration;
        let server = tokio::spawn(async move {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("accept timeout")
                .expect("accept");
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 1024];
            let header_end = loop {
                let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                    .await
                    .expect("header read timeout")
                    .expect("read");
                assert!(n > 0, "unexpected EOF before headers");
                bytes.extend_from_slice(&chunk[..n]);
                if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let headers = String::from_utf8_lossy(&bytes[..header_end]);
            let content_len = headers
                .lines()
                .find_map(|line| {
                    let (name, val) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| val.trim().parse::<usize>().expect("content-length"))
                })
                .unwrap_or(0);
            while bytes.len() < header_end + content_len {
                let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                    .await
                    .expect("body read timeout")
                    .expect("read body");
                assert!(n > 0, "unexpected EOF before full body");
                bytes.extend_from_slice(&chunk[..n]);
            }
            let req = String::from_utf8_lossy(&bytes[..header_end + content_len]).to_string();
            let raw = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            stream.write_all(raw.as_bytes()).await.expect("write");
            let _ = stream.shutdown().await;
            req
        });

        let client = KrakozhiaClient::connect(&format!("http://{addr}")).expect("client");
        let (action_tx, mut rx) = mpsc::channel(4);
        let mut ctx = RuntimeContext {
            client,
            action_tx,
            review_stream: None,
            review_fetch_seq: 0,
            toast_expires_at: None,
            last_toast_seq: 0,
            last_rex_status: None,
            last_route: None,
            resume_token: None,
        };
        let mut state = detail_state_on(
            "rev_1",
            1,
            DetailTab::Findings,
            Some(ReviewAuditStatus::AwaitingHuman),
        );
        if let Some(audit) = state
            .detail
            .as_mut()
            .and_then(|d| d.detail.as_mut())
            .and_then(|d| d.latest_audit.as_mut())
        {
            audit.findings = vec![
                make_finding(15, ReviewFindingTriageStatus::Confirmed, None, 0),
                make_finding(11, ReviewFindingTriageStatus::Pending, None, 0),
                make_finding(12, ReviewFindingTriageStatus::Dismissed, None, 0),
                make_finding(13, ReviewFindingTriageStatus::Confirmed, Some(10), 0),
                make_finding(14, ReviewFindingTriageStatus::Confirmed, None, 1),
                make_finding(10, ReviewFindingTriageStatus::Confirmed, None, 0),
            ];
        }

        let _ = dispatch_effects(
            vec![RuntimeEffect::SendConfirmed {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![15, 10],
            }],
            &mut state,
            &mut ctx,
        );
        let raw_req = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server timeout")
            .expect("server join");
        assert!(
            raw_req.starts_with("POST /api/v1/reviews/rev_1/fix-plan "),
            "unexpected request line: {raw_req}"
        );
        let body = raw_req.split("\r\n\r\n").nth(1).expect("http body");
        let payload: serde_json::Value = serde_json::from_str(body).expect("json body");
        assert_eq!(payload["audit_id"], "aud_1");
        assert_eq!(payload["use_queued"], false);
        assert_eq!(payload["approved_finding_ids"], serde_json::json!([10, 15]));
        let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("recv timeout")
            .expect("action result");
        assert!(matches!(
            msg,
            ActionResult::UpdatedAudit {
                message: "Confirmed findings sent.",
                result: Ok(_)
            }
        ));

        async fn assert_send_aborted(
            client: &KrakozhiaClient,
            state: &mut AppState,
            effect: RuntimeEffect,
            expected_msg: &str,
        ) {
            let (abort_tx, mut abort_rx) = mpsc::channel(4);
            let mut abort_ctx = RuntimeContext {
                client: client.clone(),
                action_tx: abort_tx,
                review_stream: None,
                review_fetch_seq: 0,
                toast_expires_at: None,
                last_toast_seq: 0,
                last_rex_status: None,
                last_route: None,
                resume_token: None,
            };
            let _ = dispatch_effects(vec![effect], state, &mut abort_ctx);
            drop(abort_ctx);
            assert_eq!(
                state.toast.as_ref().map(|t| (t.level, t.message.as_str())),
                Some((ToastLevel::Warning, expected_msg))
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(50), abort_rx.recv())
                    .await
                    .expect("abort channel close timeout")
                    .is_none(),
                "expected no RPC spawned on aborted SendConfirmed"
            );
        }

        let mut drifted_state = detail_state_on(
            "rev_1",
            1,
            DetailTab::Findings,
            Some(ReviewAuditStatus::AwaitingHuman),
        );
        if let Some(audit) = drifted_state
            .detail
            .as_mut()
            .and_then(|d| d.detail.as_mut())
            .and_then(|d| d.latest_audit.as_mut())
        {
            audit.findings = vec![
                make_finding(10, ReviewFindingTriageStatus::Confirmed, None, 0),
                make_finding(11, ReviewFindingTriageStatus::Confirmed, None, 0),
            ];
        }
        assert_send_aborted(
            &ctx.client,
            &mut drifted_state,
            RuntimeEffect::SendConfirmed {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![10],
            },
            FINDINGS_CHANGED_MSG,
        )
        .await;

        let mut wrong_audit_state = detail_state_on(
            "rev_1",
            1,
            DetailTab::Findings,
            Some(ReviewAuditStatus::AwaitingHuman),
        );
        assert_send_aborted(
            &ctx.client,
            &mut wrong_audit_state,
            RuntimeEffect::SendConfirmed {
                review_id: "rev_1".to_string(),
                audit_id: "aud_other".to_string(),
                finding_ids: vec![10],
            },
            FINDINGS_CHANGED_MSG,
        )
        .await;

        let mut wrong_review_state = detail_state_on(
            "rev_1",
            1,
            DetailTab::Findings,
            Some(ReviewAuditStatus::AwaitingHuman),
        );
        assert_send_aborted(
            &ctx.client,
            &mut wrong_review_state,
            RuntimeEffect::SendConfirmed {
                review_id: "rev_other".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![10],
            },
            FINDINGS_CHANGED_MSG,
        )
        .await;

        let mut approved_state = detail_state_on(
            "rev_1",
            1,
            DetailTab::Findings,
            Some(ReviewAuditStatus::AwaitingHuman),
        );
        if let Some(detail) = approved_state
            .detail
            .as_mut()
            .and_then(|d| d.detail.as_mut())
        {
            detail.review.status = ReviewStatus::Approved;
            if let Some(audit) = detail.latest_audit.as_mut() {
                audit.findings = vec![make_finding(
                    10,
                    ReviewFindingTriageStatus::Confirmed,
                    None,
                    0,
                )];
            }
        }
        assert_send_aborted(
            &ctx.client,
            &mut approved_state,
            RuntimeEffect::SendConfirmed {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![10],
            },
            "Cannot send findings for a closed review.",
        )
        .await;

        let mut empty_state = detail_state_on(
            "rev_1",
            1,
            DetailTab::Findings,
            Some(ReviewAuditStatus::AwaitingHuman),
        );
        assert_send_aborted(
            &ctx.client,
            &mut empty_state,
            RuntimeEffect::SendConfirmed {
                review_id: "rev_1".to_string(),
                audit_id: "aud_1".to_string(),
                finding_ids: vec![],
            },
            "No confirmed findings to send.",
        )
        .await;
    }
}
