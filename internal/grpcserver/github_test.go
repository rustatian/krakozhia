package grpcserver

import (
	"context"
	"errors"
	"io"
	"slices"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/types/known/timestamppb"

	"github.com/rustatian/krakozhia/internal/eventbus"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type blockingGitHubStream struct {
	grpc.ServerStream
	ctx    context.Context
	onSend func(*pb.WatchGitHubEventsResponse) error
	sent   []*pb.WatchGitHubEventsResponse
}

func (b *blockingGitHubStream) Context() context.Context { return b.ctx }

func (b *blockingGitHubStream) Send(msg *pb.WatchGitHubEventsResponse) error {
	b.sent = append(b.sent, msg)
	if b.onSend != nil {
		return b.onSend(msg)
	}
	return nil
}

func TestGitHubServiceCRUDAndWatchStream(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{Store: st}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	now := time.Now().UTC().Truncate(time.Second)
	instID := int64(77)
	if err := st.UpsertGitHubInstallation(ctx, store.GitHubInstallation{
		ID:           instID,
		AccountLogin: "rustatian",
		AccountType:  "User",
	}); err != nil {
		t.Fatalf("UpsertGitHubInstallation: %v", err)
	}
	if err := st.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:         "rustatian/krakozhia",
		Project:          "krakozhia",
		Description:      "Knowledge base and review hub",
		DefaultBranch:    "main",
		HTMLURL:          "https://github.com/rustatian/krakozhia",
		Visibility:       "public",
		Topics:           []string{"go", "grpc"},
		PrimaryLanguage:  "Go",
		StargazersCount:  42,
		ForksCount:       5,
		LatestReleaseTag: "v0.4.0",
		LatestReleaseAt:  &now,
		LastWebhookAt:    &now,
		InstallationID:   &instID,
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive main: %v", err)
	}
	if err := st.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:    "rustatian/old-repo",
		Project:     "old-repo",
		Description: "Archived repo",
		IsArchived:  true,
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive archived: %v", err)
	}
	if err := st.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:    "otherorg/widget",
		Project:     "widget",
		Description: "External repo",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive other: %v", err)
	}

	parentNum := 10
	if _, err := st.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:       "rustatian/krakozhia",
		Project:            "krakozhia",
		Kind:               "pr",
		Number:             42,
		State:              "open",
		Title:              "Add live GitHubService",
		Body:               "Implements gRPC endpoints.",
		Labels:             []string{"api"},
		AuthorLogin:        "alice",
		Assignees:          []string{"bob"},
		RequestedReviewers: []string{"carol"},
		HeadRef:            "feat/github",
		HeadSHA:            "sha42",
		BaseRef:            "main",
		BaseSHA:            "shamain",
		Additions:          120,
		Deletions:          15,
		ChangedFiles:       4,
		MergeableState:     "clean",
		ReviewDecision:     "approved",
		ParentNumber:       &parentNum,
		GitHubCreatedAt:    now.Add(-2 * time.Hour),
		GitHubUpdatedAt:    now.Add(-10 * time.Minute),
	}, false); err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook PR 42: %v", err)
	}
	if _, err := st.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Project:         "krakozhia",
		Kind:            "issue",
		Number:          10,
		State:           "open",
		Title:           "Track live GitHub sync",
		Body:            "Parent tracking issue.",
		GitHubCreatedAt: now.Add(-4 * time.Hour),
		GitHubUpdatedAt: now.Add(-1 * time.Hour),
	}, false); err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook issue 10: %v", err)
	}
	if _, err := st.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "otherorg/widget",
		Project:         "widget",
		Kind:            "issue",
		Number:          1,
		State:           "closed",
		Title:           "Closed widget bug",
		Body:            "Already fixed.",
		GitHubCreatedAt: now.Add(-5 * time.Hour),
		GitHubUpdatedAt: now.Add(-3 * time.Hour),
	}, false); err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook other: %v", err)
	}

	replyID := int64(500)
	line := 18
	if _, _, _, err := st.UpsertGitHubComment(ctx, store.GitHubComment{
		ItemID:            "rustatian/krakozhia#pr:42",
		RepoFullName:      "rustatian/krakozhia",
		CommentKind:       "review_inline",
		GitHubID:          501,
		ThreadID:          "thread-1",
		InReplyToID:       &replyID,
		AuthorLogin:       "carol",
		AuthorAssociation: "MEMBER",
		Body:              "Check zephyrbackpressure handling here.",
		Path:              "internal/grpcserver/github.go",
		Line:              &line,
		Side:              "RIGHT",
		DiffHunk:          "@@ -1,2 +1,3 @@\n+watch",
		CommitSHA:         "sha42",
		IsResolved:        true,
		URL:               "https://github.com/rustatian/krakozhia/pull/42#discussion_r501",
		GitHubCreatedAt:   now.Add(-5 * time.Minute),
		GitHubUpdatedAt:   now.Add(-5 * time.Minute),
	}); err != nil {
		t.Fatalf("UpsertGitHubComment: %v", err)
	}
	if _, err := st.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		ID:           "rustatian/krakozhia#check:901",
		RepoFullName: "rustatian/krakozhia",
		HeadSHA:      "sha42",
		SourceKind:   "check_run",
		Name:         "go test",
		AppName:      "GitHub Actions",
		Status:       "completed",
		Conclusion:   "success",
		DetailsURL:   "https://github.com/rustatian/krakozhia/actions/runs/1",
		Summary:      "Passed",
		StartedAt:    &now,
		CompletedAt:  &now,
		UpdatedAt:    now,
	}); err != nil {
		t.Fatalf("UpsertGitHubCheckRun: %v", err)
	}

	// ListGitHubRepos filters archived, owner (case-insensitive), and query.
	reposResp, err := env.github.ListGitHubRepos(ctx, &pb.ListGitHubReposRequest{Owner: "RUSTATIAN"})
	if err != nil {
		t.Fatalf("ListGitHubRepos: %v", err)
	}
	if len(reposResp.GetRepos()) != 1 || reposResp.GetRepos()[0].GetFullName() != "rustatian/krakozhia" {
		t.Fatalf("ListGitHubRepos(owner=RUSTATIAN) = %+v", reposResp.GetRepos())
	}
	repo := reposResp.GetRepos()[0]
	if repo.GetInstallationId() != instID ||
		repo.GetDefaultBranch() != "main" ||
		repo.GetPrimaryLanguage() != "Go" ||
		repo.GetStargazersCount() != 42 ||
		repo.GetForksCount() != 5 ||
		repo.GetOpenIssuesCount() != 1 ||
		repo.GetOpenPrsCount() != 1 ||
		repo.GetLatestReleaseTag() != "v0.4.0" ||
		!slices.Equal(repo.GetTopics(), []string{"go", "grpc"}) {
		t.Fatalf("unexpected live GitHubRepo fields: %+v", repo)
	}
	withArchived, err := env.github.ListGitHubRepos(ctx, &pb.ListGitHubReposRequest{
		Owner:           "rustatian",
		IncludeArchived: true,
		Query:           "old-repo",
	})
	if err != nil || len(withArchived.GetRepos()) != 1 || !withArchived.GetRepos()[0].GetIsArchived() {
		t.Fatalf("ListGitHubRepos(include_archived) = (%+v, %v)", withArchived, err)
	}

	// ListGitHubItems validates negative limit, filters by state/owner/query, and paginates with cursor.
	if _, err := env.github.ListGitHubItems(ctx, &pb.ListGitHubItemsRequest{Limit: -1}); status.Code(err) != codes.InvalidArgument {
		t.Fatalf("ListGitHubItems(limit=-1) code = %s, want InvalidArgument", status.Code(err))
	}
	page1, err := env.github.ListGitHubItems(ctx, &pb.ListGitHubItemsRequest{
		Owner: "RUSTATIAN",
		State: "open",
		Limit: 1,
	})
	if err != nil || len(page1.GetItems()) != 1 || page1.GetNextCursor() == "" {
		t.Fatalf("ListGitHubItems page1 = (%+v, %v)", page1, err)
	}
	if page1.GetItems()[0].GetId() != "rustatian/krakozhia#pr:42" {
		t.Fatalf("page1 item = %q, want rustatian/krakozhia#pr:42", page1.GetItems()[0].GetId())
	}
	page2, err := env.github.ListGitHubItems(ctx, &pb.ListGitHubItemsRequest{
		Owner:  "RUSTATIAN",
		State:  "open",
		Limit:  1,
		Cursor: page1.GetNextCursor(),
	})
	if err != nil || len(page2.GetItems()) != 1 || page2.GetItems()[0].GetId() != "rustatian/krakozhia#issue:10" || page2.GetNextCursor() != "" {
		t.Fatalf("ListGitHubItems page2 = (%+v, %v)", page2, err)
	}
	ftsResp, err := env.github.ListGitHubItems(ctx, &pb.ListGitHubItemsRequest{
		Query: "zephyrbackpressure",
	})
	if err != nil || len(ftsResp.GetItems()) != 1 || ftsResp.GetItems()[0].GetId() != "rustatian/krakozhia#pr:42" {
		t.Fatalf("ListGitHubItems comment FTS = (%+v, %v)", ftsResp, err)
	}

	// GetGitHubItem validates id and returns item, repo, comments, and check runs.
	if _, err := env.github.GetGitHubItem(ctx, &pb.GetGitHubItemRequest{Id: "  "}); status.Code(err) != codes.InvalidArgument {
		t.Fatalf("GetGitHubItem(empty) code = %s, want InvalidArgument", status.Code(err))
	}
	if _, err := env.github.GetGitHubItem(ctx, &pb.GetGitHubItemRequest{Id: "rustatian/krakozhia#pr:999"}); status.Code(err) != codes.NotFound {
		t.Fatalf("GetGitHubItem(missing) code = %s, want NotFound", status.Code(err))
	}
	detail, err := env.github.GetGitHubItem(ctx, &pb.GetGitHubItemRequest{Id: "rustatian/krakozhia#pr:42"})
	if err != nil {
		t.Fatalf("GetGitHubItem: %v", err)
	}
	if detail.GetItem().GetHeadSha() != "sha42" ||
		detail.GetItem().GetChecksState() != "success" ||
		detail.GetItem().GetChecksPassed() != 1 ||
		detail.GetItem().GetCommentCount() != 1 ||
		detail.GetItem().GetAdditions() != 120 ||
		detail.GetItem().GetParentNumber() != 10 {
		t.Fatalf("unexpected GetGitHubItem item fields: %+v", detail.GetItem())
	}
	if detail.GetRepo().GetFullName() != "rustatian/krakozhia" {
		t.Fatalf("unexpected repo: %+v", detail.GetRepo())
	}
	if len(detail.GetComments()) != 1 ||
		detail.GetComments()[0].GetInReplyToId() != replyID ||
		detail.GetComments()[0].GetLine() != int32(line) ||
		!detail.GetComments()[0].GetIsResolved() {
		t.Fatalf("unexpected comments: %+v", detail.GetComments())
	}
	if len(detail.GetCheckRuns()) != 1 || detail.GetCheckRuns()[0].GetConclusion() != "success" {
		t.Fatalf("unexpected check runs: %+v", detail.GetCheckRuns())
	}

	// WatchGitHubEvents: CONNECTED, filtered event delivery, ignores non-matching repo/item, exits on Shutdown.
	watchCtx, cancelWatch := context.WithTimeout(ctx, 10*time.Second)
	defer cancelWatch()
	stream, err := env.github.WatchGitHubEvents(watchCtx, &pb.WatchGitHubEventsRequest{
		Owner:        "RUSTATIAN",
		RepoFullName: "RUSTATIAN/KRAKOZHIA",
		ItemId:       "rustatian/krakozhia#pr:42",
	})
	if err != nil {
		t.Fatalf("WatchGitHubEvents: %v", err)
	}
	connMsg, err := stream.Recv()
	if err != nil {
		t.Fatalf("WatchGitHubEvents connected Recv: %v", err)
	}
	if connMsg.GetEvent().GetKind() != pb.GitHubEventKind_GIT_HUB_EVENT_KIND_CONNECTED {
		t.Fatalf("initial event kind = %v, want CONNECTED", connMsg.GetEvent().GetKind())
	}
}

func TestGitHubServiceWatchFilterAndShutdown(t *testing.T) {
	st := openGRPCTestStore(t)
	srv := server.New(server.Config{Store: st, Version: "test-v1"})
	t.Cleanup(srv.Close)
	grpcSrv := New(Config{Server: srv, Token: testGRPCToken})

	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()

	sentCh := make(chan *pb.WatchGitHubEventsResponse, 16)
	stream := &blockingGitHubStream{
		ctx: ctx,
		onSend: func(msg *pb.WatchGitHubEventsResponse) error {
			sentCh <- msg
			return nil
		},
	}

	done := make(chan error, 1)
	go func() {
		done <- (&githubServer{srv: srv, done: grpcSrv.done}).WatchGitHubEvents(&pb.WatchGitHubEventsRequest{
			Owner:        "RUSTATIAN",
			RepoFullName: "RUSTATIAN/KRAKOZHIA",
			ItemId:       "rustatian/krakozhia#pr:42",
		}, stream)
	}()

	first := <-sentCh
	if first.GetEvent().GetKind() != pb.GitHubEventKind_GIT_HUB_EVENT_KIND_CONNECTED {
		t.Fatalf("initial event = %+v, want CONNECTED", first.GetEvent())
	}

	bus := srv.EventBus()
	// Non-matching topic, non-matching repo, non-matching item, and SHA-only check target must be ignored.
	bus.Publish(eventbus.Event{Topic: eventbus.TopicReview, Action: "created", TargetID: "rev_1"})
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "item.upserted", TargetID: "otherorg/widget#pr:42"})
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "item.upserted", TargetID: "rustatian/krakozhia#pr:99"})
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "checks.updated", TargetID: "rustatian/krakozhia#deadbeef"})
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "repo.updated", TargetID: "installation:77"})
	// Matching events.
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "item.upserted", TargetID: "rustatian/krakozhia#pr:42", Project: "krakozhia"})
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "comment.upserted", TargetID: "rustatian/krakozhia#pr:42", Project: "krakozhia"})
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "checks.updated", TargetID: "rustatian/krakozhia#pr:42", Project: "krakozhia"})
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "comment.deleted", TargetID: "rustatian/krakozhia#pr:42", Deleted: true})
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "item.deleted", TargetID: "rustatian/krakozhia#pr:42", Deleted: true})
	bus.Publish(eventbus.Event{Topic: eventbus.TopicGitHub, Action: "reconciled"})

	wantKinds := []pb.GitHubEventKind{
		pb.GitHubEventKind_GIT_HUB_EVENT_KIND_ITEM_UPDATED,
		pb.GitHubEventKind_GIT_HUB_EVENT_KIND_COMMENT_UPDATED,
		pb.GitHubEventKind_GIT_HUB_EVENT_KIND_CHECKS_UPDATED,
		pb.GitHubEventKind_GIT_HUB_EVENT_KIND_COMMENT_DELETED,
		pb.GitHubEventKind_GIT_HUB_EVENT_KIND_ITEM_DELETED,
		pb.GitHubEventKind_GIT_HUB_EVENT_KIND_RECONCILED,
	}
	for i, want := range wantKinds {
		select {
		case msg := <-sentCh:
			if msg.GetEvent().GetKind() != want {
				t.Fatalf("event[%d] kind = %v, want %v (event=%+v)", i, msg.GetEvent().GetKind(), want, msg.GetEvent())
			}
		case <-time.After(3 * time.Second):
			t.Fatalf("timed out waiting for event[%d] (%v)", i, want)
		}
	}

	shutCtx, shutCancel := context.WithTimeout(context.WithoutCancel(ctx), 3*time.Second)
	defer shutCancel()
	grpcSrv.Shutdown(shutCtx)

	select {
	case err := <-done:
		if err != nil {
			t.Fatalf("WatchGitHubEvents returned error after Shutdown: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("WatchGitHubEvents did not exit after Shutdown")
	}
}

func TestGitHubServiceWatchOverflowEmitsResync(t *testing.T) {
	st := openGRPCTestStore(t)
	srv := server.New(server.Config{Store: st, Version: "test-v1"})
	t.Cleanup(srv.Close)

	// Verify nil-store returns Unavailable.
	nilSrv := server.New(server.Config{Version: "test-v1"})
	t.Cleanup(nilSrv.Close)
	if err := (&githubServer{srv: nilSrv, done: make(chan struct{})}).WatchGitHubEvents(
		&pb.WatchGitHubEventsRequest{},
		&blockingGitHubStream{ctx: t.Context()},
	); status.Code(err) != codes.Unavailable {
		t.Fatalf("WatchGitHubEvents nil store code = %s, want Unavailable", status.Code(err))
	}

	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()

	connected := make(chan struct{})
	release := make(chan struct{})
	resyncCh := make(chan *pb.WatchGitHubEventsResponse, 4)
	stream := &blockingGitHubStream{
		ctx: ctx,
		onSend: func(msg *pb.WatchGitHubEventsResponse) error {
			if msg.GetEvent().GetKind() == pb.GitHubEventKind_GIT_HUB_EVENT_KIND_CONNECTED {
				close(connected)
				<-release
				return nil
			}
			resyncCh <- msg
			return nil
		},
	}

	done := make(chan error, 1)
	go func() {
		done <- (&githubServer{srv: srv, done: make(chan struct{})}).WatchGitHubEvents(&pb.WatchGitHubEventsRequest{}, stream)
	}()

	<-connected
	for range 70 {
		srv.EventBus().Publish(eventbus.Event{
			Topic:    eventbus.TopicGitHub,
			Action:   "checks.updated",
			TargetID: "rustatian/krakozhia#pr:1",
		})
	}
	close(release)

	select {
	case msg := <-resyncCh:
		if msg.GetEvent().GetKind() != pb.GitHubEventKind_GIT_HUB_EVENT_KIND_RESYNC_REQUIRED {
			t.Fatalf("after overflow got event kind %v, want RESYNC_REQUIRED", msg.GetEvent().GetKind())
		}
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for RESYNC_REQUIRED")
	}

	cancel()
	select {
	case err := <-done:
		if err != nil && !errors.Is(err, io.EOF) {
			t.Fatalf("WatchGitHubEvents error after cancel: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("WatchGitHubEvents did not exit on cancel")
	}
}

func TestGitHubMetaStatsAndWorkspaceConversions(t *testing.T) {
	t.Parallel()

	t1 := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	t2 := t1.Add(1 * time.Minute)

	statsProto := storeStatsToProto(&store.StoreStats{
		GitHubRepos:   2,
		GitHubItems:   9,
		OpenGitHubPRs: 3,
	})
	if statsProto.GetOpenGithubPrs() != 3 {
		t.Fatalf("OpenGithubPrs = %d, want 3", statsProto.GetOpenGithubPrs())
	}

	projProto := workspaceProjectSummaryToProto(&store.WorkspaceProjectSummary{
		Project:    "krakozhia",
		OpenPRs:    4,
		OpenIssues: 7,
	})
	if projProto.GetOpenPrs() != 4 || projProto.GetOpenIssues() != 7 {
		t.Fatalf("WorkspaceProjectSummary = (%d, %d), want (4, 7)", projProto.GetOpenPrs(), projProto.GetOpenIssues())
	}

	if got := workspaceActivityKindToProto(eventbus.TopicGitHub); got != pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_GITHUB {
		t.Fatalf("workspaceActivityKindToProto(TopicGitHub) = %v, want WORKSPACE_ACTIVITY_KIND_GITHUB", got)
	}

	baseMeta := &pb.GetMetaResponse{
		Version:              "1.0",
		DatabaseStatus:       "ok",
		InferenceStatus:      "ok",
		GithubWebhookEnabled: false,
		LastGithubWebhookAt:  timestamppb.New(t1),
	}
	h1 := workspaceHealthToProto(baseMeta, 1, 1, t1)
	if h1.GetGithubWebhookEnabled() || !proto.Equal(h1.GetLastGithubWebhookAt(), timestamppb.New(t1)) {
		t.Fatalf("workspaceHealthToProto missing webhook fields: %+v", h1)
	}
	cases := []struct {
		name string
		meta *pb.GetMetaResponse
		want bool
	}{
		{
			name: "equal webhook fields",
			meta: &pb.GetMetaResponse{
				Version:              "1.0",
				DatabaseStatus:       "ok",
				InferenceStatus:      "ok",
				GithubWebhookEnabled: false,
				LastGithubWebhookAt:  timestamppb.New(t1),
			},
			want: true,
		},
		{
			name: "github_webhook_enabled changed",
			meta: &pb.GetMetaResponse{
				Version:              "1.0",
				DatabaseStatus:       "ok",
				InferenceStatus:      "ok",
				GithubWebhookEnabled: true,
				LastGithubWebhookAt:  timestamppb.New(t1),
			},
			want: false,
		},
		{
			name: "last_github_webhook_at changed",
			meta: &pb.GetMetaResponse{
				Version:              "1.0",
				DatabaseStatus:       "ok",
				InferenceStatus:      "ok",
				GithubWebhookEnabled: false,
				LastGithubWebhookAt:  timestamppb.New(t2),
			},
			want: false,
		},
		{
			name: "last_github_webhook_at became nil",
			meta: &pb.GetMetaResponse{
				Version:              "1.0",
				DatabaseStatus:       "ok",
				InferenceStatus:      "ok",
				GithubWebhookEnabled: false,
			},
			want: false,
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			h2 := workspaceHealthToProto(tc.meta, 1, 1, t2)
			if got := workspaceHealthEqual(h1, h2); got != tc.want {
				t.Fatalf("workspaceHealthEqual = %v, want %v", got, tc.want)
			}
		})
	}

	batch := workspaceBatch{
		reviewUpserts:    map[string]struct{}{},
		reviewRemovals:   map[string]struct{}{},
		learningUpserts:  map[string]struct{}{},
		learningRemovals: map[string]struct{}{},
		tutorialUpserts:  map[string]struct{}{},
		tutorialRemovals: map[string]struct{}{},
	}
	batch.apply(&eventbus.Event{
		Seq:             12,
		Topic:           eventbus.TopicGitHub,
		Action:          "item.upserted",
		Project:         "krakozhia",
		TargetID:        "rustatian/krakozhia#pr:42",
		AffectsProjects: true,
		AffectsStats:    true,
		AffectsJobs:     true,
		Activity: &eventbus.Activity{
			Seq:      12,
			Topic:    eventbus.TopicGitHub,
			Action:   "item.upserted",
			Project:  "krakozhia",
			TargetID: "rustatian/krakozhia#pr:42",
			Title:    "PR #42",
		},
	})
	if batch.seq != 12 || !batch.projectsDirty || !batch.statsDirty || !batch.jobsDirty || len(batch.activities) != 1 || batch.activities[0].Topic != eventbus.TopicGitHub {
		t.Fatalf("unexpected workspaceBatch after TopicGitHub: %+v", batch)
	}
}

func TestProbeServerMetaIncludesWebhookFields(t *testing.T) {
	st := openGRPCTestStore(t)
	ctx := t.Context()
	now := time.Now().UTC().Truncate(time.Second)
	if _, err := st.InsertWebhookDelivery(ctx, store.GitHubWebhookDelivery{
		DeliveryID:   "del-meta-1",
		Event:        "ping",
		RepoFullName: "rustatian/krakozhia",
		ReceivedAt:   now,
	}); err != nil {
		t.Fatalf("InsertWebhookDelivery: %v", err)
	}
	srv := server.New(server.Config{Store: st, Version: "test-v1"})
	srv.SetGitHubWebhookEnabled(true)
	t.Cleanup(srv.Close)

	meta := probeServerMeta(ctx, srv)
	if !meta.GetGithubWebhookEnabled() {
		t.Fatal("expected GithubWebhookEnabled true")
	}
	if meta.GetLastGithubWebhookAt() == nil || !meta.GetLastGithubWebhookAt().AsTime().Equal(now) {
		t.Fatalf("LastGithubWebhookAt = %v, want %v", meta.GetLastGithubWebhookAt(), now)
	}
}
