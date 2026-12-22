use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::Root;

use super::GitHubItemDetailView;
use super::detail::{CheckGroupKind, classify_check_run, group_checks};
use crate::api::{
    ApiError, ConnectionConfig, ConnectionState, GitHubCheckRunRecord, GitHubEventKind,
    GitHubEventRecord, GrpcClient, StreamEvent,
};
use crate::pb;
use crate::state::{AppRoute, DesktopSettings, WorkspaceStore, WorkspaceStoreGlobal};
use crate::test_support::{
    MockGrpcServer, MockServerConfig, TEST_BEARER_TOKEN, draw_frames, pump_until,
};
use crate::theme::{ThemePreference, apply_theme, register_bundled_fonts};
use crate::ui::{AppShell, bind_keys};

fn ts(seconds: i64) -> Option<prost_types::Timestamp> {
    Some(prost_types::Timestamp { seconds, nanos: 0 })
}

fn sample_repo() -> pb::GitHubRepo {
    pb::GitHubRepo {
        full_name: "rustatian/krakozhia".to_string(),
        owner: "rustatian".to_string(),
        name: "krakozhia".to_string(),
        project: "krakozhia".to_string(),
        default_branch: "main".to_string(),
        html_url: "https://github.com/rustatian/krakozhia".to_string(),
        ..Default::default()
    }
}

fn sample_pr(id: &str, number: i32, head_sha: &str) -> pb::GitHubItem {
    pb::GitHubItem {
        id: id.to_string(),
        repo_full_name: "rustatian/krakozhia".to_string(),
        owner: "rustatian".to_string(),
        project: "krakozhia".to_string(),
        kind: "pr".to_string(),
        number,
        state: "open".to_string(),
        title: format!("Pull request #{number}"),
        body: "Summary body with **markdown** support.".to_string(),
        author_login: "rustatian".to_string(),
        head_ref: "feat/detail-view".to_string(),
        head_sha: head_sha.to_string(),
        base_ref: "main".to_string(),
        base_sha: "0123456789abcdef".to_string(),
        additions: 120,
        deletions: 34,
        changed_files: 5,
        review_decision: "review_required".to_string(),
        url: format!("https://github.com/rustatian/krakozhia/pull/{number}"),
        github_created_at: ts(1_760_000_000),
        github_updated_at: ts(1_760_000_500),
        ..Default::default()
    }
}

fn sample_check(
    id: &str,
    head_sha: &str,
    name: &str,
    status: &str,
    conclusion: &str,
    details_url: &str,
) -> pb::GitHubCheckRun {
    pb::GitHubCheckRun {
        id: id.to_string(),
        repo_full_name: "rustatian/krakozhia".to_string(),
        head_sha: head_sha.to_string(),
        source_kind: "check_run".to_string(),
        name: name.to_string(),
        app_name: "GitHub Actions".to_string(),
        status: status.to_string(),
        conclusion: conclusion.to_string(),
        details_url: details_url.to_string(),
        summary: format!("{name} summary"),
        started_at: ts(1_760_000_100),
        completed_at: (status == "completed").then(|| ts(1_760_000_160)).flatten(),
        updated_at: ts(1_760_000_160),
    }
}

fn open_detail_view<'a>(
    cx: &'a mut TestAppContext,
    grpc_url: &str,
    item_id: &str,
) -> (Entity<GitHubItemDetailView>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        register_bundled_fonts(cx).expect("register fonts");
        gpui_component::init(cx);
        bind_keys(cx);
        apply_theme(ThemePreference::Dark, None, cx).expect("apply theme");
        let client = GrpcClient::new().expect("create GrpcClient");
        client
            .configure(&ConnectionConfig {
                grpc_url: grpc_url.to_string(),
                token: TEST_BEARER_TOKEN.to_string(),
            })
            .expect("configure GrpcClient");
        cx.set_global(client);
        let store = cx.new(|_| WorkspaceStore::new());
        cx.set_global(WorkspaceStoreGlobal(store));
    });

    let item_id_owned = item_id.to_string();
    let captured: Rc<RefCell<Option<Entity<GitHubItemDetailView>>>> = Rc::new(RefCell::new(None));
    let captured_ref = Rc::clone(&captured);
    let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| GitHubItemDetailView::new(item_id_owned.clone(), window, cx));
        *captured_ref.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = captured
        .borrow_mut()
        .take()
        .expect("captured GitHubItemDetailView");
    visual_cx.update(|window, cx| {
        view.update(cx, |this, cx| {
            this.set_connected(true, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    (view, visual_cx)
}

fn open_shell(
    cx: &mut TestAppContext,
    settings_path: std::path::PathBuf,
) -> (Entity<AppShell>, &mut VisualTestContext) {
    cx.update(|cx| {
        register_bundled_fonts(cx).expect("register fonts");
        gpui_component::init(cx);
        bind_keys(cx);
        apply_theme(ThemePreference::Dark, None, cx).expect("apply theme");
        cx.set_global(GrpcClient::new().expect("create GrpcClient global"));
    });

    let captured: Rc<RefCell<Option<Entity<AppShell>>>> = Rc::new(RefCell::new(None));
    let captured_ref = Rc::clone(&captured);
    let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
        let shell =
            cx.new(|cx| AppShell::new(DesktopSettings::default(), settings_path, None, window, cx));
        *captured_ref.borrow_mut() = Some(shell.clone());
        Root::new(shell, window, cx)
    });
    let shell = captured.borrow_mut().take().expect("captured AppShell");
    draw_frames(visual_cx, 2);
    (shell, visual_cx)
}

#[gpui::test]
fn github_item_detail_auto_expands_failing_checks_and_collapses_passing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fail_id = "rustatian/krakozhia#pr:101";
    let pending_id = "rustatian/krakozhia#pr:102";
    let pass_id = "rustatian/krakozhia#pr:103";

    let mut fail_pr = sample_pr(fail_id, 101, "sha-fail-1234567");
    fail_pr.checks_state = "failure".to_string();
    fail_pr.checks_failed = 1;
    fail_pr.checks_passed = 1;

    let mut pending_pr = sample_pr(pending_id, 102, "sha-pend-1234567");
    pending_pr.checks_state = "pending".to_string();
    pending_pr.checks_pending = 1;

    let mut pass_pr = sample_pr(pass_id, 103, "sha-pass-1234567");
    pass_pr.checks_state = "success".to_string();
    pass_pr.checks_passed = 2;

    let server = MockGrpcServer::start_with(MockServerConfig {
        github_repos: vec![sample_repo()],
        github_items: vec![fail_pr, pending_pr, pass_pr],
        github_check_runs: vec![
            sample_check(
                "chk-fail",
                "sha-fail-1234567",
                "cargo test",
                "completed",
                "failure",
                "https://github.com/rustatian/krakozhia/actions/runs/1",
            ),
            sample_check(
                "chk-unsafe",
                "sha-fail-1234567",
                "lint",
                "completed",
                "success",
                "javascript:alert(1)",
            ),
            sample_check(
                "chk-pend",
                "sha-pend-1234567",
                "clippy",
                "in_progress",
                "",
                "https://github.com/rustatian/krakozhia/actions/runs/2",
            ),
            sample_check(
                "chk-pass-1",
                "sha-pass-1234567",
                "fmt",
                "completed",
                "success",
                "https://github.com/rustatian/krakozhia/actions/runs/3",
            ),
            sample_check(
                "chk-pass-2",
                "sha-pass-1234567",
                "build",
                "completed",
                "success",
                "https://github.com/rustatian/krakozhia/actions/runs/4",
            ),
        ],
        ..Default::default()
    });

    // Failing checks start expanded; unsafe details_url omits external link icon.
    let (fail_view, visual_cx) = open_detail_view(cx, &server.grpc_url, fail_id);
    pump_until(visual_cx, "failing PR detail loaded", || {
        visual_cx.read_entity(&fail_view, |this, _| this.detail().is_some())
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&fail_view, |this, _| {
        assert!(this.checks_expanded());
    });
    assert!(visual_cx.debug_bounds("github-detail-vbar").is_some());
    assert!(
        visual_cx
            .debug_bounds("github-detail-checks-body")
            .is_some()
    );
    assert!(
        visual_cx
            .debug_bounds("github-check-ext-chk-fail")
            .is_some()
    );
    assert!(
        visual_cx
            .debug_bounds("github-check-ext-chk-unsafe")
            .is_none()
    );

    let toggle = visual_cx
        .debug_bounds("github-detail-checks-toggle")
        .expect("checks toggle bounds");
    visual_cx.simulate_click(toggle.center(), Modifiers::none());
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&fail_view, |this, _| {
        assert!(!this.checks_expanded());
    });
    assert!(
        visual_cx
            .debug_bounds("github-detail-checks-body")
            .is_none()
    );

    // Pending checks start expanded.
    let (pending_view, visual_cx) = open_detail_view(cx, &server.grpc_url, pending_id);
    pump_until(visual_cx, "pending PR detail loaded", || {
        visual_cx.read_entity(&pending_view, |this, _| this.detail().is_some())
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&pending_view, |this, _| {
        assert!(this.checks_expanded());
    });
    assert!(
        visual_cx
            .debug_bounds("github-detail-checks-body")
            .is_some()
    );

    // Passing checks start collapsed and expand on toggle click.
    let (pass_view, visual_cx) = open_detail_view(cx, &server.grpc_url, pass_id);
    pump_until(visual_cx, "passing PR detail loaded", || {
        visual_cx.read_entity(&pass_view, |this, _| this.detail().is_some())
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&pass_view, |this, _| {
        assert!(!this.checks_expanded());
    });
    assert!(
        visual_cx
            .debug_bounds("github-detail-checks-body")
            .is_none()
    );

    let pass_toggle = visual_cx
        .debug_bounds("github-detail-checks-toggle")
        .expect("passing checks toggle bounds");
    visual_cx.simulate_click(pass_toggle.center(), Modifiers::none());
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&pass_view, |this, _| {
        assert!(this.checks_expanded());
    });
    assert!(
        visual_cx
            .debug_bounds("github-detail-checks-body")
            .is_some()
    );
}

#[gpui::test]
fn github_item_detail_folds_resolved_inline_threads_with_toggle(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let item_id = "rustatian/krakozhia#pr:202";
    let pr = sample_pr(item_id, 202, "sha-thread-1234");
    let server = MockGrpcServer::start_with(MockServerConfig {
        github_repos: vec![sample_repo()],
        github_items: vec![pr],
        github_comments: vec![
            pb::GitHubComment {
                id: "c-issue".to_string(),
                item_id: item_id.to_string(),
                repo_full_name: "rustatian/krakozhia".to_string(),
                comment_kind: "issue".to_string(),
                github_id: 1,
                author_login: "alice".to_string(),
                body: "Top-level issue comment.".to_string(),
                url: "https://github.com/rustatian/krakozhia/pull/202#issuecomment-1".to_string(),
                github_created_at: ts(1_760_000_100),
                ..Default::default()
            },
            pb::GitHubComment {
                id: "c-review".to_string(),
                item_id: item_id.to_string(),
                repo_full_name: "rustatian/krakozhia".to_string(),
                comment_kind: "review".to_string(),
                github_id: 2,
                author_login: "bob".to_string(),
                review_state: "CHANGES_REQUESTED".to_string(),
                body: "Please inspect the inline notes.".to_string(),
                url: "https://github.com/rustatian/krakozhia/pull/202#pullrequestreview-2"
                    .to_string(),
                github_created_at: ts(1_760_000_200),
                ..Default::default()
            },
            pb::GitHubComment {
                id: "c-res-root".to_string(),
                item_id: item_id.to_string(),
                repo_full_name: "rustatian/krakozhia".to_string(),
                comment_kind: "review_inline".to_string(),
                github_id: 10,
                thread_id: "thread-resolved".to_string(),
                author_login: "bob".to_string(),
                body: "Resolved root note.".to_string(),
                path: "src/lib.rs".to_string(),
                line: Some(42),
                side: "RIGHT".to_string(),
                diff_hunk: "@@ -40,4 +40,6 @@\n-old_line()\n+new_line()".to_string(),
                commit_sha: "sha-thread-1234".to_string(),
                is_resolved: true,
                url: "javascript:alert(2)".to_string(),
                github_created_at: ts(1_760_000_250),
                ..Default::default()
            },
            pb::GitHubComment {
                id: "c-res-reply".to_string(),
                item_id: item_id.to_string(),
                repo_full_name: "rustatian/krakozhia".to_string(),
                comment_kind: "review_inline".to_string(),
                github_id: 11,
                thread_id: "thread-resolved".to_string(),
                in_reply_to_id: Some(10),
                author_login: "rustatian".to_string(),
                body: "Fixed in latest commit.".to_string(),
                path: "src/lib.rs".to_string(),
                line: Some(42),
                is_resolved: true,
                github_created_at: ts(1_760_000_260),
                ..Default::default()
            },
            pb::GitHubComment {
                id: "c-open-root".to_string(),
                item_id: item_id.to_string(),
                repo_full_name: "rustatian/krakozhia".to_string(),
                comment_kind: "review_inline".to_string(),
                github_id: 20,
                thread_id: "thread-open".to_string(),
                author_login: "carol".to_string(),
                body: "Unresolved note.".to_string(),
                path: "src/main.rs".to_string(),
                line: Some(12),
                side: "RIGHT".to_string(),
                diff_hunk: "@@ -10,2 +10,3 @@\n+added_line()".to_string(),
                commit_sha: "sha-thread-1234".to_string(),
                is_resolved: false,
                github_created_at: ts(1_760_000_300),
                ..Default::default()
            },
            pb::GitHubComment {
                id: "c-disc".to_string(),
                item_id: item_id.to_string(),
                repo_full_name: "rustatian/krakozhia".to_string(),
                comment_kind: "discussion".to_string(),
                github_id: 30,
                author_login: "dave".to_string(),
                body: "Discussion follow-up.".to_string(),
                github_created_at: ts(1_760_000_400),
                ..Default::default()
            },
        ],
        ..Default::default()
    });

    let (view, visual_cx) = open_detail_view(cx, &server.grpc_url, item_id);
    pump_until(visual_cx, "PR with timeline loaded", || {
        visual_cx.read_entity(&view, |this, _| this.detail().is_some())
    });
    draw_frames(visual_cx, 2);

    assert!(visual_cx.debug_bounds("github-comment-c-issue").is_some());
    assert!(visual_cx.debug_bounds("github-comment-c-review").is_some());
    assert!(visual_cx.debug_bounds("github-comment-c-disc").is_some());

    // Resolved thread starts folded (body and diff_hunk hidden).
    visual_cx.read_entity(&view, |this, _| {
        assert!(!this.is_thread_expanded("thread-resolved"));
        assert!(this.is_thread_expanded("thread-open"));
    });
    assert!(
        visual_cx
            .debug_bounds("github-thread-toggle-thread-resolved")
            .is_some()
    );
    assert!(
        visual_cx
            .debug_bounds("github-thread-body-thread-resolved")
            .is_none()
    );
    assert!(
        visual_cx
            .debug_bounds("github-thread-hunk-thread-resolved")
            .is_none()
    );

    // Unresolved thread starts expanded with diff hunk in horizontal viewport.
    assert!(
        visual_cx
            .debug_bounds("github-thread-body-thread-open")
            .is_some()
    );
    assert!(
        visual_cx
            .debug_bounds("github-thread-hunk-thread-open")
            .is_some()
    );
    assert!(
        visual_cx
            .debug_bounds("github-thread-hunk-scroll-thread-open")
            .is_some()
    );

    // Clicking resolved thread toggle reveals replies and diff_hunk.
    let toggle = visual_cx
        .debug_bounds("github-thread-toggle-thread-resolved")
        .expect("resolved thread toggle bounds");
    visual_cx.simulate_click(toggle.center(), Modifiers::none());
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&view, |this, _| {
        assert!(this.is_thread_expanded("thread-resolved"));
    });
    assert!(
        visual_cx
            .debug_bounds("github-thread-body-thread-resolved")
            .is_some()
    );
    assert!(
        visual_cx
            .debug_bounds("github-thread-hunk-thread-resolved")
            .is_some()
    );
    assert!(
        visual_cx
            .debug_bounds("github-comment-c-res-reply")
            .is_some()
    );
    assert!(
        visual_cx
            .debug_bounds("github-comment-ext-c-res-root")
            .is_none(),
        "unsafe javascript URL on comment must not render external link button"
    );

    // Clicking again folds it back.
    let toggle_again = visual_cx
        .debug_bounds("github-thread-toggle-thread-resolved")
        .expect("resolved thread toggle bounds after expand");
    visual_cx.simulate_click(toggle_again.center(), Modifiers::none());
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&view, |this, _| {
        assert!(!this.is_thread_expanded("thread-resolved"));
    });
    assert!(
        visual_cx
            .debug_bounds("github-thread-body-thread-resolved")
            .is_none()
    );
}

#[gpui::test]
fn github_item_detail_live_stream_updates_and_cancels_on_leave(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let item_id = "rustatian/krakozhia#pr:303";
    let pr = sample_pr(item_id, 303, "sha-live-123456");
    let server = MockGrpcServer::start_with(MockServerConfig {
        github_repos: vec![sample_repo()],
        github_items: vec![pr.clone()],
        github_comments: vec![pb::GitHubComment {
            id: "c-live-1".to_string(),
            item_id: item_id.to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            comment_kind: "issue".to_string(),
            github_id: 1,
            author_login: "alice".to_string(),
            body: "Initial comment.".to_string(),
            github_created_at: ts(1_760_000_100),
            ..Default::default()
        }],
        ..Default::default()
    });

    let dir = tempfile::tempdir().expect("create tempdir");
    let (shell, visual_cx) = open_shell(cx, dir.path().join("settings.json"));
    visual_cx.update_entity(&shell, |this, cx| {
        assert!(this.connect_with_config(
            &ConnectionConfig {
                grpc_url: server.grpc_url.clone(),
                token: TEST_BEARER_TOKEN.to_string(),
            },
            cx,
        ));
    });
    pump_until(visual_cx, "shell connected", || {
        visual_cx.read_entity(&shell, |this, _| {
            matches!(this.connection_state(), ConnectionState::Connected(_))
        })
    });

    visual_cx.update(|window, cx| {
        shell.update(cx, |this, cx| {
            this.navigate(
                AppRoute::GitHubItem {
                    id: item_id.to_string(),
                },
                window,
                cx,
            );
        });
    });
    pump_until(
        visual_cx,
        "detail view loaded and watch subscribed for item_id",
        || {
            visual_cx.read_entity(&shell, |this, cx| {
                this.github_item_detail
                    .as_ref()
                    .is_some_and(|v| v.read(cx).detail().is_some())
            }) && server.active_github_subscribers_for_item(item_id) == 1
        },
    );
    draw_frames(visual_cx, 2);

    assert!(
        server
            .recorded_github_watch_requests()
            .iter()
            .any(|req| req.item_id == item_id),
        "WatchGitHubEvents must filter by item_id"
    );

    // Emit CommentUpdated + ChecksUpdated for matching item_id.
    let mut updated_pr = pr;
    updated_pr.checks_state = "failure".to_string();
    updated_pr.checks_failed = 1;
    updated_pr.comment_count = 2;
    server.set_github_items(vec![updated_pr]);
    server.set_github_comments(vec![
        pb::GitHubComment {
            id: "c-live-1".to_string(),
            item_id: item_id.to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            comment_kind: "issue".to_string(),
            github_id: 1,
            author_login: "alice".to_string(),
            body: "Initial comment.".to_string(),
            github_created_at: ts(1_760_000_100),
            ..Default::default()
        },
        pb::GitHubComment {
            id: "c-live-2".to_string(),
            item_id: item_id.to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            comment_kind: "issue".to_string(),
            github_id: 2,
            author_login: "bob".to_string(),
            body: "Live comment arrived.".to_string(),
            github_created_at: ts(1_760_000_200),
            ..Default::default()
        },
    ]);
    server.set_github_check_runs(vec![sample_check(
        "chk-live-fail",
        "sha-live-123456",
        "ci/test",
        "completed",
        "failure",
        "https://github.com/rustatian/krakozhia/actions/runs/9",
    )]);
    server.push_github_event(pb::GitHubEvent {
        seq: 2,
        kind: pb::GitHubEventKind::CommentUpdated as i32,
        repo_full_name: "rustatian/krakozhia".to_string(),
        item_id: item_id.to_string(),
        ..Default::default()
    });
    server.push_github_event(pb::GitHubEvent {
        seq: 3,
        kind: pb::GitHubEventKind::ChecksUpdated as i32,
        repo_full_name: "rustatian/krakozhia".to_string(),
        item_id: item_id.to_string(),
        ..Default::default()
    });

    pump_until(visual_cx, "live reload debounce armed", || {
        visual_cx.read_entity(&shell, |this, cx| {
            this.github_item_detail
                .as_ref()
                .is_some_and(|v| v.read(cx).has_pending_live_reload())
        })
    });
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(150));
    pump_until(
        visual_cx,
        "detail view refreshed with comment and check",
        || {
            visual_cx.read_entity(&shell, |this, cx| {
                this.github_item_detail.as_ref().is_some_and(|v| {
                    v.read(cx).detail().is_some_and(|d| {
                        d.comments.iter().any(|c| c.id == "c-live-2")
                            && d.check_runs.iter().any(|r| r.id == "chk-live-fail")
                            && d.item.checks_failed == 1
                    })
                })
            })
        },
    );
    draw_frames(visual_cx, 2);
    assert!(visual_cx.debug_bounds("github-comment-c-live-2").is_some());
    assert!(
        visual_cx
            .debug_bounds("github-detail-checks-body")
            .is_some()
    );

    visual_cx.read_entity(&shell, |this, cx| {
        assert!(
            this.github_item_detail
                .as_ref()
                .is_some_and(|v| v.read(cx).item_title().is_some())
        );
    });

    // ItemDeleted clears cached detail and shows unavailable notice cleanly.
    server.push_github_event(pb::GitHubEvent {
        seq: 4,
        kind: pb::GitHubEventKind::ItemDeleted as i32,
        repo_full_name: "rustatian/krakozhia".to_string(),
        item_id: item_id.to_string(),
        deleted: true,
        ..Default::default()
    });
    pump_until(visual_cx, "deleted notice shown", || {
        visual_cx.read_entity(&shell, |this, cx| {
            this.github_item_detail
                .as_ref()
                .is_some_and(|v| v.read(cx).is_deleted() && v.read(cx).item_title().is_none())
        })
    });
    draw_frames(visual_cx, 2);
    assert!(visual_cx.debug_bounds("github-detail-deleted").is_some());

    // Leaving the route drops GitHubItemDetailView and cancels the watch stream.
    visual_cx.update(|window, cx| {
        shell.update(cx, |this, cx| {
            this.navigate(AppRoute::GitHub, window, cx);
        });
    });
    draw_frames(visual_cx, 2);
    visual_cx.read_entity(&shell, |this, _| {
        assert!(this.github_item_detail.is_none());
    });
    pump_until(
        visual_cx,
        "watch stream cancelled after leaving route",
        || server.active_github_subscribers_for_item(item_id) == 0,
    );
}

#[test]
fn github_item_detail_classifies_commit_status_neutral_and_skipped_as_passed() {
    let commit_status_ok = GitHubCheckRunRecord {
        id: "status-ok".to_string(),
        source_kind: "commit_status".to_string(),
        name: "ci/legacy".to_string(),
        status: "success".to_string(),
        conclusion: String::new(),
        ..Default::default()
    };
    let neutral_check = GitHubCheckRunRecord {
        id: "chk-neutral".to_string(),
        source_kind: "check_run".to_string(),
        name: "optional-check".to_string(),
        status: "completed".to_string(),
        conclusion: "neutral".to_string(),
        ..Default::default()
    };
    let skipped_check = GitHubCheckRunRecord {
        id: "chk-skipped".to_string(),
        source_kind: "check_run".to_string(),
        name: "docs-only".to_string(),
        status: "completed".to_string(),
        conclusion: "skipped".to_string(),
        ..Default::default()
    };
    let status_error = GitHubCheckRunRecord {
        id: "status-err".to_string(),
        source_kind: "commit_status".to_string(),
        name: "ci/error".to_string(),
        status: "error".to_string(),
        conclusion: String::new(),
        ..Default::default()
    };
    let other_check = GitHubCheckRunRecord {
        id: "chk-stale".to_string(),
        source_kind: "check_run".to_string(),
        name: "old-run".to_string(),
        status: "completed".to_string(),
        conclusion: "stale".to_string(),
        ..Default::default()
    };

    assert_eq!(
        classify_check_run(&commit_status_ok),
        CheckGroupKind::Passed
    );
    assert_eq!(classify_check_run(&neutral_check), CheckGroupKind::Passed);
    assert_eq!(classify_check_run(&skipped_check), CheckGroupKind::Passed);
    assert_eq!(classify_check_run(&status_error), CheckGroupKind::Failed);
    assert_eq!(classify_check_run(&other_check), CheckGroupKind::Neutral);

    let grouped = group_checks(&[
        commit_status_ok,
        neutral_check,
        skipped_check,
        status_error,
        other_check,
    ]);
    assert_eq!(grouped.passed.len(), 3);
    assert_eq!(grouped.failed.len(), 1);
    assert_eq!(grouped.pending.len(), 0);
    assert_eq!(grouped.neutral.len(), 1);
    assert_eq!(grouped.neutral[0].id, "chk-stale");
}

#[gpui::test]
fn github_item_detail_disconnect_marks_stale_and_reconnect_reloads(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let item_id = "rustatian/krakozhia#pr:401";
    let mut pr = sample_pr(item_id, 401, "sha-stale-12345");
    pr.title = "Initial title".to_string();
    let server = MockGrpcServer::start_with(MockServerConfig {
        github_repos: vec![sample_repo()],
        github_items: vec![pr.clone()],
        ..Default::default()
    });

    let (view, visual_cx) = open_detail_view(cx, &server.grpc_url, item_id);
    pump_until(visual_cx, "initial item loaded", || {
        visual_cx.read_entity(&view, |this, _| {
            this.detail()
                .is_some_and(|d| d.item.title == "Initial title")
                && !this.stale
        })
    });

    // set_connected(false) -> set_connected(true) refreshes stale detail.
    visual_cx.update(|window, cx| {
        view.update(cx, |this, cx| {
            this.set_connected(false, window, cx);
            assert!(this.stale);
            assert!(this.watch_subscription.is_none());
        });
    });
    pr.title = "Updated after disconnect".to_string();
    server.set_github_items(vec![pr.clone()]);
    visual_cx.update(|window, cx| {
        view.update(cx, |this, cx| {
            this.set_connected(true, window, cx);
        });
    });
    pump_until(visual_cx, "reconnect reloaded stale item", || {
        visual_cx.read_entity(&view, |this, _| {
            this.detail()
                .is_some_and(|d| d.item.title == "Updated after disconnect")
                && !this.stale
        })
    });

    // disconnect_for_connection -> reload_if_needed_on_recovery refreshes stale detail.
    visual_cx.update(|_, cx| {
        view.update(cx, |this, cx| {
            this.disconnect_for_connection(cx);
            assert!(this.stale);
            assert!(this.watch_subscription.is_none());
        });
    });
    pr.title = "Updated after recovery".to_string();
    server.set_github_items(vec![pr]);
    visual_cx.update(|window, cx| {
        view.update(cx, |this, cx| {
            this.reload_if_needed_on_recovery(window, cx);
        });
    });
    pump_until(visual_cx, "recovery reloaded stale item", || {
        visual_cx.read_entity(&view, |this, _| {
            this.detail()
                .is_some_and(|d| d.item.title == "Updated after recovery")
                && !this.stale
        })
    });
}

#[gpui::test]
fn github_item_detail_retry_after_stream_failure_restarts_watch(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let item_id = "rustatian/krakozhia#pr:402";
    let pr = sample_pr(item_id, 402, "sha-retry-12345");
    let server = MockGrpcServer::start_with(MockServerConfig {
        github_repos: vec![sample_repo()],
        github_items: vec![pr],
        ..Default::default()
    });

    let (view, visual_cx) = open_detail_view(cx, &server.grpc_url, item_id);
    pump_until(visual_cx, "initial load and watch stream active", || {
        visual_cx.read_entity(&view, |this, _| this.detail().is_some())
            && server.active_github_subscribers_for_item(item_id) == 1
    });

    // Simulate stream failure; subscription and pump task drop.
    visual_cx.update(|_, cx| {
        view.update(cx, |this, cx| {
            this.handle_watch_event(
                StreamEvent::Failed(ApiError::Transport("stream reset".to_string())),
                cx,
            );
            assert!(this.watch_subscription.is_none());
            assert!(this.error.is_some());
        });
    });
    pump_until(visual_cx, "failed watch stream dropped on server", || {
        server.active_github_subscribers_for_item(item_id) == 0
    });

    // Retry (reload) clears error and restarts the live watch stream.
    visual_cx.update(|window, cx| {
        view.update(cx, |this, cx| {
            this.reload(window, cx);
        });
    });
    pump_until(visual_cx, "watch stream restarted after retry", || {
        visual_cx.read_entity(&view, |this, _| {
            this.watch_subscription.is_some() && this.error.is_none()
        }) && server.active_github_subscribers_for_item(item_id) == 1
    });

    server.set_github_comments(vec![pb::GitHubComment {
        id: "c-after-retry".to_string(),
        item_id: item_id.to_string(),
        repo_full_name: "rustatian/krakozhia".to_string(),
        comment_kind: "issue".to_string(),
        github_id: 99,
        author_login: "alice".to_string(),
        body: "Arrived after stream restart.".to_string(),
        github_created_at: ts(1_760_000_300),
        ..Default::default()
    }]);
    server.push_github_event(pb::GitHubEvent {
        seq: 5,
        kind: pb::GitHubEventKind::CommentUpdated as i32,
        repo_full_name: "rustatian/krakozhia".to_string(),
        item_id: item_id.to_string(),
        ..Default::default()
    });
    pump_until(visual_cx, "restarted stream armed live reload", || {
        visual_cx.read_entity(&view, |this, _| this.has_pending_live_reload())
    });
    visual_cx
        .executor()
        .advance_clock(Duration::from_millis(150));
    pump_until(
        visual_cx,
        "restarted stream delivered comment update",
        || {
            visual_cx.read_entity(&view, |this, _| {
                this.detail()
                    .is_some_and(|d| d.comments.iter().any(|c| c.id == "c-after-retry"))
            })
        },
    );
}

#[gpui::test]
fn github_item_detail_wide_diff_hunk_overflows_horizontally(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let item_id = "rustatian/krakozhia#pr:403";
    let pr = sample_pr(item_id, 403, "sha-wide-hunk-123");
    let wide_line = "very_long_diff_token_".repeat(20);
    let server = MockGrpcServer::start_with(MockServerConfig {
        github_repos: vec![sample_repo()],
        github_items: vec![pr],
        github_comments: vec![pb::GitHubComment {
            id: "c-wide-root".to_string(),
            item_id: item_id.to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            comment_kind: "review_inline".to_string(),
            github_id: 50,
            thread_id: "thread-wide".to_string(),
            author_login: "alice".to_string(),
            body: "Wide hunk comment.".to_string(),
            path: "src/wide.rs".to_string(),
            line: Some(1),
            side: "RIGHT".to_string(),
            diff_hunk: format!("@@ -1,1 +1,1 @@\n+{wide_line}"),
            commit_sha: "sha-wide-hunk-123".to_string(),
            is_resolved: false,
            github_created_at: ts(1_760_000_100),
            ..Default::default()
        }],
        ..Default::default()
    });

    let (view, visual_cx) = open_detail_view(cx, &server.grpc_url, item_id);
    pump_until(visual_cx, "wide diff hunk detail loaded", || {
        visual_cx.read_entity(&view, |this, _| this.detail().is_some())
    });
    draw_frames(visual_cx, 2);

    let hunk_bounds = visual_cx
        .debug_bounds("github-thread-hunk-thread-wide")
        .expect("wide diff hunk bounds");
    let viewport_bounds = visual_cx
        .debug_bounds("github-thread-hunk-scroll-thread-wide")
        .expect("wide diff hunk viewport bounds");
    assert!(
        hunk_bounds.size.width > viewport_bounds.size.width,
        "wide diff hunk must overflow horizontally (content={:?}, viewport={:?})",
        hunk_bounds.size.width,
        viewport_bounds.size.width
    );
}

#[gpui::test]
fn github_item_detail_reconciled_event_scopes_by_repo(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let item_id = "rustatian/krakozhia#pr:404";
    let server = MockGrpcServer::start_with(MockServerConfig {
        github_repos: vec![sample_repo()],
        github_items: vec![sample_pr(item_id, 404, "sha-reconcile-1")],
        ..Default::default()
    });

    let (view, visual_cx) = open_detail_view(cx, &server.grpc_url, item_id);
    pump_until(visual_cx, "detail loaded", || {
        visual_cx.read_entity(&view, |this, _| this.detail().is_some())
    });

    visual_cx.update(|_, cx| {
        view.update(cx, |this, cx| {
            this.handle_watch_event(
                StreamEvent::Item(GitHubEventRecord {
                    kind: GitHubEventKind::Reconciled,
                    repo_full_name: "other/repo".to_string(),
                    ..Default::default()
                }),
                cx,
            );
            assert!(!this.has_pending_live_reload());

            this.handle_watch_event(
                StreamEvent::Item(GitHubEventRecord {
                    kind: GitHubEventKind::Reconciled,
                    repo_full_name: "Rustatian/Krakozhia".to_string(),
                    ..Default::default()
                }),
                cx,
            );
            assert!(this.has_pending_live_reload());
        });
    });
}
