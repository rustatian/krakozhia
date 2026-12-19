package server_test

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/reviewsvc"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func openReviewWatch(t *testing.T, ctx context.Context, svc *reviewsvc.Service, opts reviewsvc.WatchOptions) (<-chan api.ReviewEvent, reviewsvc.WatchInitialState) {
	t.Helper()
	initCh := make(chan reviewsvc.WatchInitialState, 1)
	evCh := make(chan api.ReviewEvent, 64)
	errCh := make(chan error, 1)

	go func() {
		defer close(evCh)
		err := svc.Watch(ctx, opts, func(init reviewsvc.WatchInitialState) error {
			initCh <- init
			return nil
		}, func(ev api.ReviewEvent) error {
			select {
			case evCh <- ev:
				return nil
			case <-ctx.Done():
				return ctx.Err()
			}
		})
		errCh <- err
	}()

	select {
	case init := <-initCh:
		return evCh, init
	case err := <-errCh:
		select {
		case init := <-initCh:
			return evCh, init
		default:
			t.Fatalf("Watch(%q) failed before initial state: %v", opts.ReviewID, err)
			return nil, reviewsvc.WatchInitialState{}
		}
	}
}

func waitReviewEvent(t *testing.T, ch <-chan api.ReviewEvent, pred func(api.ReviewEvent) bool, desc string) api.ReviewEvent {
	t.Helper()
	deadline := time.After(4 * time.Second)
	for {
		select {
		case ev, ok := <-ch:
			if !ok {
				t.Fatalf("review watch channel closed before receiving %s", desc)
			}
			if pred(ev) {
				return ev
			}
		case <-deadline:
			t.Fatalf("timed out waiting for review event: %s", desc)
		}
	}
}

func TestServerReviewsAndMCPLifecycle(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
	ctx := t.Context()

	// 1. Create review snapshot via service.
	created, err := srv.Reviews().Create(ctx, &store.CreateReviewInput{
		Project:     "krakozhia",
		Title:       "feat: add endpoint",
		Branch:      "feat/endpoint",
		BaseRef:     "main",
		BaseSHA:     "111",
		HeadSHA:     "222",
		SourceAgent: "cli",
		Files: []store.ReviewFileInput{
			{
				Path:         "api.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   3,
				AfterContent: "package api\n\nfunc Ping() {}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/api.go\n@@ -0,0 +1,3 @@\n+package api\n+\n+func Ping() {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("Create review: %v", err)
	}
	wantURL := "https://kb.example.com/reviews/" + created.ReviewID
	if created.URL != wantURL || created.Revision != 1 || len(created.Files) != 1 {
		t.Fatalf("unexpected create response: %+v", created)
	}

	// 2. Connect MCP client and attach WHY notes via save_review_notes.
	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
		HTTPClient: &http.Client{
			Transport: bearerTransport{token: "secret-token-123"},
		},
	}, nil)
	if err != nil {
		t.Fatalf("connect MCP: %v", err)
	}
	t.Cleanup(func() { _ = session.Close() })

	notesRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: api.SaveReviewNotesRequest{
			ReviewID:     created.ReviewID,
			SummaryMD:    "Adds health ping handler.",
			Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
			ReadingOrder: []string{"api.go"},
			Diagram: &store.ReviewDiagram{
				Title:     "Ping flow",
				Direction: "lr",
				Groups:    []store.ReviewDiagramGroup{{ID: "api", Title: "HTTP API", Tone: "blue"}},
				Nodes: []store.ReviewDiagramNode{
					{
						ID:     "ping",
						Group:  "api",
						Label:  "Ping()",
						Detail: "uses EngineSettings",
						Role:   "entry",
						References: []store.ReviewCodeReference{
							{
								FilePath:  "config/engine.go",
								Symbol:    "EngineSettings",
								StartLine: 10,
								EndLine:   12,
								Snippet:   "type EngineSettings struct {\n\tTimeoutSeconds int\n}",
							},
						},
					},
					{ID: "ok", Group: "api", Label: "200 OK"},
				},
				Edges: []store.ReviewDiagramEdge{{From: "ping", To: "ok", Style: "solid"}},
			},
			WhyNotes: []store.ReviewWhyNoteInput{
				{
					FilePath:  "api.go",
					Side:      store.SideAfter,
					StartLine: 3,
					EndLine:   3,
					Category:  "api",
					BodyMD:    "Expose Ping helper matching EngineSettings.",
					References: []store.ReviewCodeReference{
						{
							FilePath:  "config/engine.go",
							Symbol:    "EngineSettings",
							StartLine: 10,
							EndLine:   12,
							Snippet:   "type EngineSettings struct {\n\tTimeoutSeconds int\n}",
						},
					},
				},
			},
		},
	})
	if err != nil || notesRes.IsError {
		t.Fatalf("save_review_notes failed: err=%v res=%+v", err, notesRes)
	}
	var notesOut api.SaveReviewNotesResponse
	rawNotes, _ := json.Marshal(notesRes.StructuredContent)
	if err := json.Unmarshal(rawNotes, &notesOut); err != nil {
		t.Fatalf("decode save_review_notes output: %v", err)
	}
	if notesOut.ReviewID != created.ReviewID || notesOut.URL != wantURL || notesOut.Coverage.CoveredHunks != 1 || notesOut.Coverage.TotalHunks != 1 {
		t.Fatalf("unexpected save_review_notes output: %+v", notesOut)
	}

	// 3. Create an inline human comment via service.
	if _, err := srv.Reviews().CreateComment(ctx, &store.AddReviewCommentInput{
		ReviewID:  created.ReviewID,
		FilePath:  "api.go",
		Side:      store.SideAfter,
		StartLine: 3,
		EndLine:   3,
		Body:      "Rename Ping to Healthz?",
	}); err != nil {
		t.Fatalf("CreateComment: %v", err)
	}

	// 4. Agent pulls open comments via MCP get_review_comments and replies.
	commentsRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_review_comments",
		Arguments: map[string]any{"review_id": created.ReviewID},
	})
	if err != nil || commentsRes.IsError {
		t.Fatalf("get_review_comments failed: err=%v res=%+v", err, commentsRes)
	}
	var commentsOut struct {
		Threads []store.ReviewCommentThread `json:"threads"`
	}
	rawThreads, _ := json.Marshal(commentsRes.StructuredContent)
	if err := json.Unmarshal(rawThreads, &commentsOut); err != nil {
		t.Fatalf("decode get_review_comments: %v", err)
	}
	if len(commentsOut.Threads) != 1 {
		t.Fatalf("unexpected threads: %+v", commentsOut.Threads)
	}
	postedComment := commentsOut.Threads[0].Root
	if postedComment.Author != store.CommentAuthorHuman || postedComment.CodeSnippet != "func Ping() {}" {
		t.Fatalf("unexpected human comment: %+v", postedComment)
	}

	replyRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "reply_review_comment",
		Arguments: map[string]any{
			"review_id":  created.ReviewID,
			"comment_id": postedComment.ID,
			"body":       "Renamed in rev 2.",
		},
	})
	if err != nil || replyRes.IsError {
		t.Fatalf("reply_review_comment failed: err=%v res=%+v", err, replyRes)
	}

	// 5. Resolve comment, mark file viewed, list reviews with URL, and approve review.
	resolved, err := srv.Reviews().UpdateCommentStatus(ctx, created.ReviewID, postedComment.ID, store.CommentStatusResolved)
	if err != nil || resolved.Status != store.CommentStatusResolved {
		t.Fatalf("UpdateCommentStatus: resolved=%+v err=%v", resolved, err)
	}

	viewed, err := srv.Reviews().SetFileViewed(ctx, created.ReviewID, created.Files[0].ID, true)
	if err != nil || !viewed {
		t.Fatalf("SetFileViewed: viewed=%v err=%v", viewed, err)
	}

	reviews, err := srv.Reviews().List(ctx, &store.ReviewFilter{})
	if err != nil || len(reviews) != 1 || reviews[0].URL != wantURL {
		t.Fatalf("unexpected list: %+v, err=%v", reviews, err)
	}

	approved, err := srv.Reviews().UpdateStatus(ctx, created.ReviewID, store.ReviewStatusApproved, 1)
	if err != nil || approved.Status != store.ReviewStatusApproved {
		t.Fatalf("UpdateStatus approved: got=%+v err=%v", approved, err)
	}

	// 6. Verify Prometheus gauge includes reviews and MCP get_review returns file stats + hunks without raw source blobs.
	metricsReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/metrics", http.NoBody)
	metricsResp, err := http.DefaultClient.Do(metricsReq)
	if err != nil {
		t.Fatalf("GET /metrics: %v", err)
	}
	var metricsBuf bytes.Buffer
	_, _ = metricsBuf.ReadFrom(metricsResp.Body)
	_ = metricsResp.Body.Close()
	if !strings.Contains(metricsBuf.String(), `krakozhia_records_total{kind="reviews"} 1`) {
		t.Fatalf("expected reviews metric gauge, got:\n%s", metricsBuf.String())
	}

	getRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_review",
		Arguments: map[string]any{"review_id": created.ReviewID},
	})
	if err != nil || getRes.IsError {
		t.Fatalf("get_review failed: err=%v res=%+v", err, getRes)
	}
	rawGet, _ := json.Marshal(getRes.StructuredContent)
	if strings.Contains(string(rawGet), "after_content") || strings.Contains(string(rawGet), "unified_diff") {
		t.Fatalf("expected MCP get_review to omit raw file contents, got %s", rawGet)
	}
	var getOut api.MCPGetReviewResponse
	if err := json.Unmarshal(rawGet, &getOut); err != nil {
		t.Fatalf("decode MCP get_review: %v", err)
	}
	if getOut.URL != wantURL || len(getOut.Files) != 1 || len(getOut.Files[0].Hunks) != 1 || len(getOut.WhyNotes) != 1 || len(getOut.WhyNotes[0].References) != 1 || getOut.WhyNotes[0].References[0].Symbol != "EngineSettings" {
		t.Fatalf("unexpected MCP get_review output: %+v", getOut)
	}
	if getOut.Revision.Diagram == nil || len(getOut.Revision.Diagram.Nodes) != 2 || len(getOut.Revision.Diagram.Nodes[0].References) != 1 || getOut.Revision.Diagram.Nodes[0].References[0].Symbol != "EngineSettings" {
		t.Fatalf("expected structured diagram in MCP get_review output, got %+v", getOut.Revision.Diagram)
	}

	detailPayload, err := srv.Reviews().GetDetail(ctx, created.ReviewID, 0, 0)
	if err != nil {
		t.Fatalf("GetDetail failed: %v", err)
	}
	reviewDetail := detailPayload.Detail
	if len(reviewDetail.WhyNotes) != 1 || len(reviewDetail.WhyNotes[0].References) != 1 || reviewDetail.WhyNotes[0].References[0].FilePath != "config/engine.go" {
		t.Fatalf("expected persisted WHY reference in review detail, got %+v", reviewDetail.WhyNotes)
	}
	if reviewDetail.Revision.Diagram == nil || len(reviewDetail.Revision.Diagram.Groups) != 1 || len(reviewDetail.Revision.Diagram.Nodes) != 2 {
		t.Fatalf("expected structured diagram in review detail, got %+v", reviewDetail.Revision.Diagram)
	}
}

type headerOverrideTransport struct {
	base  http.RoundTripper
	host  string
	proto string
}

func (t headerOverrideTransport) RoundTrip(r *http.Request) (*http.Response, error) {
	cloned := r.Clone(r.Context())
	cloned.Host = t.host
	cloned.Header.Set("X-Forwarded-Proto", t.proto)
	return t.base.RoundTrip(cloned)
}

func TestReviewURLHeaderFallback(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		Version:   "test",
	})
	ctx := t.Context()

	created, err := srv.Reviews().Create(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "header url fallback",
		Files:   []store.ReviewFileInput{{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "package a\n"}},
	})
	if err != nil {
		t.Fatalf("Create review: %v", err)
	}
	if created.URL != "/reviews/"+created.ReviewID {
		t.Fatalf("service URL = %q, want /reviews/%s", created.URL, created.ReviewID)
	}

	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)

	forwardedClient := mcp.NewClient(&mcp.Implementation{Name: "hdr-forwarded-client", Version: "1.0"}, nil)
	forwardedSession, err := forwardedClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
		HTTPClient: &http.Client{
			Transport: headerOverrideTransport{
				base:  bearerTransport{token: "secret-token-123"},
				host:  "kb.internal:8443",
				proto: "https, http",
			},
		},
	}, nil)
	if err != nil {
		t.Fatalf("connect forwarded MCP: %v", err)
	}
	t.Cleanup(func() { _ = forwardedSession.Close() })

	fwdRes, err := forwardedSession.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_review",
		Arguments: map[string]any{"review_id": created.ReviewID},
	})
	if err != nil || fwdRes.IsError {
		t.Fatalf("forwarded get_review failed: err=%v res=%+v", err, fwdRes)
	}
	var fwdOut api.MCPGetReviewResponse
	rawFwd, _ := json.Marshal(fwdRes.StructuredContent)
	if err := json.Unmarshal(rawFwd, &fwdOut); err != nil {
		t.Fatalf("unmarshal forwarded: %v", err)
	}
	if fwdOut.URL != "https://kb.internal:8443/reviews/"+created.ReviewID {
		t.Fatalf("forwarded MCP URL = %q, want https://kb.internal:8443/reviews/%s", fwdOut.URL, created.ReviewID)
	}

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "hdr-client", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
		HTTPClient: &http.Client{
			Transport: bearerTransport{token: "secret-token-123"},
		},
	}, nil)
	if err != nil {
		t.Fatalf("connect MCP: %v", err)
	}
	t.Cleanup(func() { _ = session.Close() })

	res, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_review",
		Arguments: map[string]any{"review_id": created.ReviewID},
	})
	if err != nil || res.IsError {
		t.Fatalf("get_review failed: err=%v res=%+v", err, res)
	}
	var out api.MCPGetReviewResponse
	raw, _ := json.Marshal(res.StructuredContent)
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if out.URL != ts.URL+"/reviews/"+created.ReviewID {
		t.Fatalf("MCP URL = %q, want %s/reviews/%s", out.URL, ts.URL, created.ReviewID)
	}
}

func TestServerReviewsLiveWatch(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
	ctx := t.Context()

	// Missing reviews return store.ErrNotFound on both agent and viewer watches.
	missingTests := []struct {
		name    string
		isAgent bool
	}{
		{name: "agent_missing_review", isAgent: true},
		{name: "viewer_missing_review", isAgent: false},
	}
	for _, tc := range missingTests {
		t.Run(tc.name, func(t *testing.T) {
			err := srv.Reviews().Watch(ctx, reviewsvc.WatchOptions{
				ReviewID: "rev_missing",
				IsAgent:  tc.isAgent,
			}, nil, nil)
			if !errors.Is(err, store.ErrNotFound) {
				t.Fatalf("Watch(rev_missing, isAgent=%v) err = %v, want ErrNotFound", tc.isAgent, err)
			}
		})
	}

	// Create a review and publish Rev 1.
	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Live watch test",
		Branch:  "feat/watch",
		Files: []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   3,
				AfterContent: "package main\n\nfunc main() {}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1,3 @@\n+package main\n+\n+func main() {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     rev.ID,
		Revision:     1,
		SummaryMD:    "Summary",
		Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
		ReadingOrder: []string{"main.go"},
		WhyNotes:     []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 3, BodyMD: "entry"}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}

	postComment := func(revNum, line int, body string) {
		t.Helper()
		if _, err := srv.Reviews().CreateComment(ctx, &store.AddReviewCommentInput{
			ReviewID:  rev.ID,
			Revision:  revNum,
			FilePath:  "main.go",
			Side:      store.SideAfter,
			StartLine: line,
			EndLine:   line,
			Body:      body,
		}); err != nil {
			t.Fatalf("CreateComment %q failed: %v", body, err)
		}
	}
	postStatus := func(status string, expectedRev int) {
		t.Helper()
		if _, err := srv.Reviews().UpdateStatus(ctx, rev.ID, status, expectedRev); err != nil {
			t.Fatalf("UpdateStatus %q failed: %v", status, err)
		}
	}

	// Post c1 before any agent connects -> replay with AfterComment=0 catches it.
	postComment(1, 3, "First question before watch")

	replayCtx, cancelReplay := context.WithCancel(ctx)
	replayCh, _ := openReviewWatch(t, replayCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:     rev.ID,
		IsAgent:      true,
		AfterComment: 0,
	})
	replayed := waitReviewEvent(t, replayCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "comment.created" && ev.Comment != nil && ev.Comment.Body == "First question before watch"
	}, "replayed c1 comment")
	cancelReplay()
	c1 := *replayed.Comment
	if replayed.AfterComment != c1.ID {
		t.Fatalf("replayed AfterComment = %d, want %d", replayed.AfterComment, c1.ID)
	}

	// Open viewer watch, then agent watch with AfterComment=c1.ID.
	browserCtx, cancelBrowser := context.WithCancel(ctx)
	defer cancelBrowser()
	browserCh, browserInit := openReviewWatch(t, browserCtx, srv.Reviews(), reviewsvc.WatchOptions{ReviewID: rev.ID})
	if browserInit.AgentStatus != api.AgentStatusOffline {
		t.Fatalf("initial viewer AgentStatus = %q, want %q", browserInit.AgentStatus, api.AgentStatusOffline)
	}

	agentCtx, cancelAgent := context.WithCancel(ctx)
	agentCh, _ := openReviewWatch(t, agentCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:     rev.ID,
		IsAgent:      true,
		AfterComment: c1.ID,
	})
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusListening
	}, "viewer listening presence")

	// Human posts c2 -> agent wakes with comment.created, viewer sees comment.created.
	postComment(1, 1, "Live question while watching")

	agentWake := waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "comment.created" && ev.Comment != nil && ev.Comment.Body == "Live question while watching"
	}, "agent live c2 wakeup")
	c2 := *agentWake.Comment
	if agentWake.AfterComment != c2.ID {
		t.Fatalf("agentWake.AfterComment = %d, want %d", agentWake.AfterComment, c2.ID)
	}
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "comment.created" && ev.Comment != nil && ev.Comment.ID == c2.ID
	}, "viewer live c2 event")

	// Agent exits watch -> viewer switches to replying grace state on c2.ID.
	cancelAgent()
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusReplying && ev.ReplyingCommentID == c2.ID
	}, "viewer replying presence after watch exit")

	// Agent replies via MCP with an inline code reference -> viewer sees live comment.replied and clears replying_comment_id.
	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "watch-agent", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint:   ts.URL + "/mcp",
		HTTPClient: &http.Client{Transport: bearerTransport{token: "secret-token-123"}},
	}, nil)
	if err != nil {
		t.Fatalf("connect MCP: %v", err)
	}
	t.Cleanup(func() { _ = session.Close() })

	replyRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "reply_review_comment",
		Arguments: map[string]any{
			"review_id":  rev.ID,
			"comment_id": c2.ID,
			"body":       "Because stack overflow in ZTS fibers requires at least 8 MiB.",
			"references": []map[string]any{
				{
					"file_path":  "crates/config/src/pool.rs",
					"symbol":     "PoolSettings",
					"start_line": 12,
					"end_line":   14,
					"snippet":    "pub struct PoolSettings {\n    pub stack_size: usize,\n}",
				},
			},
		},
	})
	if err != nil || replyRes.IsError {
		t.Fatalf("MCP reply_review_comment failed: err=%v res=%+v", err, replyRes)
	}
	repliedEv := waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "comment.replied" && ev.Comment != nil && ev.Comment.Author == store.CommentAuthorAgent
	}, "viewer live agent reply")
	if len(repliedEv.Comment.References) != 1 || repliedEv.Comment.References[0].Symbol != "PoolSettings" {
		t.Fatalf("expected live reference on agent reply, got %+v", repliedEv.Comment.References)
	}
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusReplying && ev.ReplyingCommentID == 0
	}, "viewer clears replying_comment_id after agent reply")

	// GetDetail returns persisted reply references cleanly.
	detailOut, err := srv.Reviews().GetDetail(ctx, rev.ID, 0, 0)
	if err != nil {
		t.Fatalf("GetDetail failed: %v", err)
	}
	if len(detailOut.Detail.Comments) != 2 || len(detailOut.Detail.Comments[1].Replies) != 1 || len(detailOut.Detail.Comments[1].Replies[0].References) != 1 {
		t.Fatalf("expected persisted reference in review detail, got %+v", detailOut.Detail.Comments)
	}

	// Agent reconnects after c2; human requests changes -> live review.status preserves AfterComment = c2.ID.
	agentCtx2, cancelAgent2 := context.WithCancel(ctx)
	agentCh2, _ := openReviewWatch(t, agentCtx2, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:     rev.ID,
		IsAgent:      true,
		AfterComment: c2.ID,
	})
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusListening
	}, "viewer listening presence on second watch")

	postStatus(store.ReviewStatusChangesRequested, 0)

	crWake := waitReviewEvent(t, agentCh2, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusChangesRequested
	}, "agent changes_requested wakeup")
	if crWake.AfterComment != c2.ID {
		t.Fatalf("crWake.AfterComment = %d, want %d", crWake.AfterComment, c2.ID)
	}
	cancelAgent2()

	// Agent pushes Rev 2 and saves notes -> viewer receives revision.created then revision.ready.
	if _, err := srv.Reviews().AddRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: rev.ID,
		Title:    "Live watch test rev 2",
		Files: []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   4,
				AfterContent: "package main\n\nfunc main() { _ = 1 }\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1,3 @@\n+package main\n+\n+func main() { _ = 1 }\n",
			},
		},
	}); err != nil {
		t.Fatalf("AddRevision rev 2 failed: %v", err)
	}

	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "revision.created" && ev.Revision == 2
	}, "viewer revision.created event")

	notesRev2Res, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: api.SaveReviewNotesRequest{
			ReviewID:      rev.ID,
			Revision:      2,
			SummaryMD:     "Rev 2 summary",
			StepSummaryMD: "Rev 2 step summary.",
			Tests:         []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
			ReadingOrder:  []string{"main.go"},
			WhyNotes:      []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 3, BodyMD: "entry v2"}},
		},
	})
	if err != nil || notesRev2Res.IsError {
		t.Fatalf("MCP save_review_notes rev 2 failed: err=%v res=%+v", err, notesRev2Res)
	}
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "revision.ready" && ev.Revision == 2
	}, "viewer revision.ready event")

	// Human approves review -> new watcher connecting after c2 immediately receives review.status=approved.
	postStatus(store.ReviewStatusApproved, 2)

	doneCtx, cancelDone := context.WithCancel(ctx)
	defer cancelDone()
	doneCh, doneInit := openReviewWatch(t, doneCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:     rev.ID,
		IsAgent:      true,
		AfterComment: c2.ID,
	})
	if doneInit.ReviewStatus != store.ReviewStatusApproved || doneInit.CurrentRevision != 2 {
		t.Fatalf("doneInit = %+v, want status=approved revision=2", doneInit)
	}
	waitReviewEvent(t, doneCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "terminal approved status on watch reconnect")
	cancelDone()
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus != api.AgentStatusListening
	}, "viewer leaves listening after approved reconnect closes")

	// Watching approved review with IgnoreApproved=true stays open, skips approved events, and wakes on c3.
	postApproveCtx, cancelPostApprove := context.WithCancel(ctx)
	defer cancelPostApprove()
	postApproveCh, _ := openReviewWatch(t, postApproveCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:       rev.ID,
		IsAgent:        true,
		AfterComment:   c2.ID,
		IgnoreApproved: true,
	})
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusListening
	}, "viewer listening while IgnoreApproved watches approved review")

	postStatus(store.ReviewStatusApproved, 2)

	postComment(2, 1, "Post-approval follow-up")

	var c3 store.ReviewComment
	select {
	case ev, ok := <-postApproveCh:
		if !ok {
			t.Fatal("postApproveCh closed unexpectedly before c3")
		}
		if ev.Event != "comment.created" || ev.Comment == nil || ev.Comment.Body != "Post-approval follow-up" || ev.AfterComment != ev.Comment.ID {
			t.Fatalf("first event after IgnoreApproved connect = %+v, want c3", ev)
		}
		c3 = *ev.Comment
	case <-time.After(4 * time.Second):
		t.Fatal("timed out waiting for post-approval c3 event")
	}
	cancelPostApprove()
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus != api.AgentStatusListening
	}, "viewer leaves listening after postApproveCh closes")

	// Archiving review still wakes live IgnoreApproved watcher and remains terminal on reconnect.
	archLiveCtx, cancelArchLive := context.WithCancel(ctx)
	defer cancelArchLive()
	archLiveCh, _ := openReviewWatch(t, archLiveCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:       rev.ID,
		IsAgent:        true,
		AfterComment:   c3.ID,
		IgnoreApproved: true,
	})
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusListening
	}, "viewer listening before archive status")

	postStatus(store.ReviewStatusArchived, 0)

	archEv := waitReviewEvent(t, archLiveCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusArchived
	}, "live archived event with IgnoreApproved=true")
	if archEv.AfterComment != c3.ID {
		t.Fatalf("archEv.AfterComment = %d, want %d", archEv.AfterComment, c3.ID)
	}
	cancelArchLive()

	archReconnectCtx, cancelArchReconnect := context.WithCancel(ctx)
	defer cancelArchReconnect()
	archReconnectCh, archReconnectInit := openReviewWatch(t, archReconnectCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:       rev.ID,
		IsAgent:        true,
		AfterComment:   c3.ID,
		IgnoreApproved: true,
	})
	if archReconnectInit.ReviewStatus != store.ReviewStatusArchived {
		t.Fatalf("archReconnectInit.ReviewStatus = %q, want %q", archReconnectInit.ReviewStatus, store.ReviewStatusArchived)
	}
	waitReviewEvent(t, archReconnectCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusArchived
	}, "terminal archived status on reconnect even with IgnoreApproved=true")
	cancelArchReconnect()

	// Deleting review notifies open viewer stream and closes it cleanly.
	if err := srv.Reviews().Delete(ctx, rev.ID); err != nil {
		t.Fatalf("Delete review failed: %v", err)
	}

	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.deleted"
	}, "viewer review.deleted event")
	select {
	case _, ok := <-browserCh:
		if ok {
			t.Fatal("expected viewer watch channel to close after review.deleted")
		}
	case <-time.After(4 * time.Second):
		t.Fatal("timed out waiting for viewer watch channel close after review.deleted")
	}

	// srv.Close closes active open watch streams promptly so shutdown does not block.
	revClose, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Shutdown close watch test",
		Branch:  "feat/close",
		Files: []store.ReviewFileInput{
			{Path: "close.go", ChangeType: store.FileChangeAdded, AfterContent: "package c\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview close test: %v", err)
	}
	closeCtx, cancelClose := context.WithCancel(ctx)
	defer cancelClose()
	closeCh, closeInit := openReviewWatch(t, closeCtx, srv.Reviews(), reviewsvc.WatchOptions{ReviewID: revClose.ID})
	if closeInit.AgentStatus != api.AgentStatusOffline {
		t.Fatalf("closeInit.AgentStatus = %q, want %q", closeInit.AgentStatus, api.AgentStatusOffline)
	}
	srv.Close()
	select {
	case _, ok := <-closeCh:
		if ok {
			t.Fatal("expected watch channel to close after srv.Close")
		}
	case <-time.After(4 * time.Second):
		t.Fatal("timed out waiting for watch stream exit after srv.Close")
	}
}

func TestServerReviewViewedPersistenceAndStepSummary(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
	ctx := t.Context()

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
		HTTPClient: &http.Client{
			Transport: bearerTransport{token: "secret-token-123"},
		},
	}, nil)
	if err != nil {
		t.Fatalf("connect MCP: %v", err)
	}
	t.Cleanup(func() { _ = session.Close() })

	keepFile := store.ReviewFileInput{
		Path:          "keep.go",
		ChangeType:    store.FileChangeModified,
		Language:      "go",
		AddedLines:    1,
		BeforeContent: "package a\n",
		AfterContent:  "package a\nvar keep = 1\n",
		BeforeSHA:     "k000",
		AfterSHA:      "k111",
		UnifiedDiff:   "--- a/keep.go\n+++ b/keep.go\n@@ -1 +1,2 @@\n package a\n+var keep = 1\n",
	}

	created, err := srv.Reviews().Create(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "feat: viewed and step summary",
		Branch:  "feat/ui-update",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			keepFile,
			{
				Path:          "edit.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    1,
				BeforeContent: "package a\n",
				AfterContent:  "package a\nvar edit = 1\n",
				BeforeSHA:     "e000",
				AfterSHA:      "e111",
				UnifiedDiff:   "--- a/edit.go\n+++ b/edit.go\n@@ -1 +1,2 @@\n package a\n+var edit = 1\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("Create review failed: %v", err)
	}

	rev1Notes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: api.SaveReviewNotesRequest{
			ReviewID:     created.ReviewID,
			SummaryMD:    "Initial PR summary for Base -> Rev 1.",
			Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
			ReadingOrder: []string{"keep.go", "edit.go"},
			WhyNotes: []store.ReviewWhyNoteInput{
				{FilePath: "keep.go", Side: store.SideAfter, StartLine: 2, EndLine: 2, BodyMD: "Keep value."},
				{FilePath: "edit.go", Side: store.SideAfter, StartLine: 2, EndLine: 2, BodyMD: "Edit value."},
			},
		},
	})
	if err != nil || rev1Notes.IsError {
		t.Fatalf("save_review_notes rev1 failed: err=%v res=%+v", err, rev1Notes)
	}

	// Mark both files viewed on Rev 1.
	for _, f := range created.Files {
		viewed, err := srv.Reviews().SetFileViewed(ctx, created.ReviewID, f.ID, true)
		if err != nil || !viewed {
			t.Fatalf("SetFileViewed for %s failed: viewed=%v err=%v", f.Path, viewed, err)
		}
	}

	// Push Rev 2: keep.go is unchanged, edit.go changes.
	if _, err := srv.Reviews().AddRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ReviewID,
		HeadSHA:  "headrev2",
		Files: []store.ReviewFileInput{
			keepFile,
			{
				Path:          "edit.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    1,
				BeforeContent: "package a\n",
				AfterContent:  "package a\nvar edit = 2\n",
				BeforeSHA:     "e000",
				AfterSHA:      "e222",
				UnifiedDiff:   "--- a/edit.go\n+++ b/edit.go\n@@ -1 +1,2 @@\n package a\n+var edit = 2\n",
			},
		},
	}); err != nil {
		t.Fatalf("AddRevision rev2 failed: %v", err)
	}

	// Rev 2 save_review_notes without step_summary_md must fail.
	missingStepRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: api.SaveReviewNotesRequest{
			ReviewID:     created.ReviewID,
			Revision:     2,
			SummaryMD:    "Updated summary.",
			Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
			ReadingOrder: []string{"keep.go", "edit.go"},
			WhyNotes:     []store.ReviewWhyNoteInput{},
		},
	})
	if err == nil && (missingStepRes == nil || !missingStepRes.IsError) {
		t.Fatalf("expected error when step_summary_md is omitted on rev 2, got %+v", missingStepRes)
	}

	// Rev 2 save_review_notes with step_summary_md succeeds.
	okStepRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: api.SaveReviewNotesRequest{
			ReviewID:      created.ReviewID,
			Revision:      2,
			SummaryMD:     "Updated overall PR summary for Base -> Rev 2.",
			StepSummaryMD: "Updated `edit` value from 1 to 2.",
			Tests:         []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
			ReadingOrder:  []string{"edit.go", "keep.go"},
			WhyNotes: []store.ReviewWhyNoteInput{
				{FilePath: "keep.go", Side: store.SideAfter, StartLine: 2, EndLine: 2, BodyMD: "Keep value."},
				{FilePath: "edit.go", Side: store.SideAfter, StartLine: 2, EndLine: 2, BodyMD: "Edit value to 2."},
			},
		},
	})
	if err != nil || okStepRes.IsError {
		t.Fatalf("save_review_notes rev2 failed: err=%v res=%+v", err, okStepRes)
	}

	// GetDetail exposes step_summary_md and carried-over viewed flags.
	detailPayload, err := srv.Reviews().GetDetail(ctx, created.ReviewID, 0, 0)
	if err != nil {
		t.Fatalf("GetDetail failed: %v", err)
	}
	bDetail := detailPayload.Detail
	if bDetail.Revision.StepSummaryMD != "Updated `edit` value from 1 to 2." {
		t.Fatalf("detail Revision.StepSummaryMD = %q", bDetail.Revision.StepSummaryMD)
	}
	if len(bDetail.Revisions) != 2 || bDetail.Revisions[1].StepSummaryMD != "Updated `edit` value from 1 to 2." {
		t.Fatalf("detail Revisions = %+v", bDetail.Revisions)
	}
	viewedByPath := make(map[string]bool, len(bDetail.Files))
	for _, f := range bDetail.Files {
		viewedByPath[f.Path] = f.Viewed
	}
	if !viewedByPath["keep.go"] || viewedByPath["edit.go"] {
		t.Fatalf("detail viewed flags = %+v, want keep.go=true edit.go=false", viewedByPath)
	}

	// MCP get_review also exposes step_summary_md and viewed flags.
	getRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_review",
		Arguments: map[string]any{"review_id": created.ReviewID, "revision": 2},
	})
	if err != nil || getRes.IsError {
		t.Fatalf("get_review rev2 failed: err=%v res=%+v", err, getRes)
	}
	var mcpDetail api.MCPGetReviewResponse
	rawMCP, _ := json.Marshal(getRes.StructuredContent)
	if err := json.Unmarshal(rawMCP, &mcpDetail); err != nil {
		t.Fatalf("decode get_review: %v", err)
	}
	if mcpDetail.Revision.StepSummaryMD != "Updated `edit` value from 1 to 2." || len(mcpDetail.Revisions) != 2 || mcpDetail.Revisions[1].StepSummaryMD != "Updated `edit` value from 1 to 2." {
		t.Fatalf("MCP step summary mismatch: %+v", mcpDetail)
	}
	mcpViewed := make(map[string]bool, len(mcpDetail.Files))
	for _, f := range mcpDetail.Files {
		mcpViewed[f.Path] = f.Viewed
	}
	if !mcpViewed["keep.go"] || mcpViewed["edit.go"] {
		t.Fatalf("MCP viewed flags = %+v, want keep.go=true edit.go=false", mcpViewed)
	}
}

func TestReviewRevisionRevokesApprovalAndResetsIgnoreApproved(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Revision revokes approval test",
		Branch:  "feat/reapprove",
		Files: []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   1,
				AfterContent: "package main\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1 @@\n+package main\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     rev.ID,
		Revision:     1,
		SummaryMD:    "Initial summary.",
		ReadingOrder: []string{"main.go"},
		WhyNotes:     []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "Package declaration."}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev1: %v", err)
	}

	postDecision := func(status string, expectedRev int) {
		t.Helper()
		if _, err := srv.Reviews().UpdateStatus(ctx, rev.ID, status, expectedRev); err != nil {
			t.Fatalf("UpdateStatus %s (rev %d) failed: %v", status, expectedRev, err)
		}
	}

	pushRevision := func(revNum int) api.CreateReviewResponse {
		t.Helper()
		out, err := srv.Reviews().AddRevision(ctx, &store.AddReviewRevisionInput{
			ReviewID:    rev.ID,
			Title:       "Revision " + strconv.Itoa(revNum),
			HeadSHA:     "sha" + strconv.Itoa(revNum),
			SourceAgent: "cli",
			Files: []store.ReviewFileInput{
				{
					Path:         "main.go",
					ChangeType:   store.FileChangeAdded,
					Language:     "go",
					AddedLines:   1,
					AfterContent: "package v" + strconv.Itoa(revNum) + "\n",
					UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1 @@\n+package v" + strconv.Itoa(revNum) + "\n",
				},
			},
		})
		if err != nil {
			t.Fatalf("AddRevision %d failed: %v", revNum, err)
		}
		return out
	}

	// Approve Rev 1, attach viewer watch + agent IgnoreApproved watch.
	postDecision(store.ReviewStatusApproved, 1)

	browserCtx, cancelBrowser := context.WithCancel(ctx)
	defer cancelBrowser()
	browserCh, browserInit := openReviewWatch(t, browserCtx, srv.Reviews(), reviewsvc.WatchOptions{ReviewID: rev.ID})
	if browserInit.AgentStatus != api.AgentStatusOffline {
		t.Fatalf("browserInit.AgentStatus = %q, want %q", browserInit.AgentStatus, api.AgentStatusOffline)
	}

	agentCtx, cancelAgent := context.WithCancel(ctx)
	defer cancelAgent()
	agentCh, _ := openReviewWatch(t, agentCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:       rev.ID,
		IsAgent:        true,
		IgnoreApproved: true,
	})
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusListening
	}, "viewer listening presence for agent watch")

	// Re-posting approved on Rev 1 is skipped by IgnoreApproved.
	postDecision(store.ReviewStatusApproved, 1)
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "viewer receives duplicate Rev 1 approve")
	select {
	case ev := <-agentCh:
		if ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved {
			t.Fatalf("agent IgnoreApproved should skip duplicate approve on Rev 1, got %+v", ev)
		}
	case <-time.After(150 * time.Millisecond):
	}

	// Pushing Rev 2 revokes approval -> status becomes open everywhere.
	rev2Resp := pushRevision(2)
	if rev2Resp.Status != store.ReviewStatusOpen {
		t.Fatalf("AddRevision rev 2 status = %q, want %q", rev2Resp.Status, store.ReviewStatusOpen)
	}
	revCreatedEv := waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "revision.created" && ev.Revision == 2
	}, "viewer revision.created for rev 2")
	if revCreatedEv.Status != store.ReviewStatusOpen {
		t.Fatalf("revision.created status = %q, want %q", revCreatedEv.Status, store.ReviewStatusOpen)
	}

	detailOut, err := srv.Reviews().GetDetail(ctx, rev.ID, 0, 0)
	if err != nil {
		t.Fatalf("GetDetail failed: %v", err)
	}
	if detailOut.Detail.Review.Status != store.ReviewStatusOpen {
		t.Fatalf("GetDetail status after rev 2 = %q, want %q", detailOut.Detail.Review.Status, store.ReviewStatusOpen)
	}

	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      rev.ID,
		Revision:      2,
		SummaryMD:     "Rev 2 summary.",
		StepSummaryMD: "Promote rev 2 to ready.",
		ReadingOrder:  []string{"main.go"},
		WhyNotes:      []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "Rev 2."}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev2: %v", err)
	}

	// Approving Rev 2 now wakes the still-connected agent watch stream.
	postDecision(store.ReviewStatusApproved, 2)
	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "still-connected agent wakes on Rev 2 approval")
	cancelAgent()

	// Pushing Rev 3 resets to open again; a new stream even with IgnoreApproved reports ReviewStatus=open and wakes on Rev 3 approval.
	rev3Resp := pushRevision(3)
	if rev3Resp.Status != store.ReviewStatusOpen {
		t.Fatalf("AddRevision rev 3 status = %q, want %q", rev3Resp.Status, store.ReviewStatusOpen)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      rev.ID,
		Revision:      3,
		SummaryMD:     "Rev 3 summary.",
		StepSummaryMD: "Promote rev 3 to ready.",
		ReadingOrder:  []string{"main.go"},
		WhyNotes:      []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "Rev 3."}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev3: %v", err)
	}

	reconnectCtx, cancelReconnect := context.WithCancel(ctx)
	defer cancelReconnect()
	reconnCh, reconnInit := openReviewWatch(t, reconnectCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:       rev.ID,
		IsAgent:        true,
		IgnoreApproved: true,
	})
	if reconnInit.ReviewStatus != store.ReviewStatusOpen {
		t.Fatalf("reconnInit.ReviewStatus = %q, want %q", reconnInit.ReviewStatus, store.ReviewStatusOpen)
	}

	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusListening
	}, "viewer listening presence for Rev 3 reconnect")

	postDecision(store.ReviewStatusApproved, 3)
	waitReviewEvent(t, reconnCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "reconnect IgnoreApproved stream wakes on Rev 3 approval when initial status is open")
	cancelReconnect()
}

func TestServerReviewApproveRequiresCurrentReadyRevision(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	ctx := t.Context()

	filesFor := func(ver string) []store.ReviewFileInput {
		return []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   1,
				AfterContent: "package " + ver + "\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1 @@\n+package " + ver + "\n",
			},
		}
	}

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Approve guard watch test",
		Branch:  "feat/approve-guard",
		Files:   filesFor("v1"),
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     rev.ID,
		Revision:     1,
		SummaryMD:    "Rev 1 summary.",
		ReadingOrder: []string{"main.go"},
		WhyNotes:     []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "v1"}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev1: %v", err)
	}

	// Push rev 2 as draft; GetReview still displays rev 1 while current_revision is 2.
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID:    rev.ID,
		HeadSHA:     "deadbeef2",
		SourceAgent: "cli",
		Files:       filesFor("v2"),
	}); err != nil {
		t.Fatalf("AddReviewRevision rev2: %v", err)
	}

	watchCtx, cancelWatch := context.WithCancel(ctx)
	defer cancelWatch()
	agentCh, _ := openReviewWatch(t, watchCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID: rev.ID,
		IsAgent:  true,
	})

	updateStatus := func(status string, expectedRev int) error {
		_, err := srv.Reviews().UpdateStatus(ctx, rev.ID, status, expectedRev)
		return err
	}

	if err := updateStatus(store.ReviewStatusApproved, 0); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("missing expected_revision err = %v, want ErrInvalidInput", err)
	}
	if err := updateStatus(store.ReviewStatusApproved, 1); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("stale rev 1 while rev 2 draft err = %v, want ErrConflict", err)
	}
	if err := updateStatus(store.ReviewStatusApproved, 2); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("draft rev 2 err = %v, want ErrConflict", err)
	}

	select {
	case ev := <-agentCh:
		t.Fatalf("expected no watch event on rejected approvals, got %+v", ev)
	case <-time.After(150 * time.Millisecond):
	}

	// Promote rev 2 to ready and confirm review remains open.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      rev.ID,
		Revision:      2,
		SummaryMD:     "Rev 2 summary.",
		StepSummaryMD: "Promote rev 2 to ready.",
		ReadingOrder:  []string{"main.go"},
		WhyNotes:      []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "v2"}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev2: %v", err)
	}
	detailAfterRev2, err := s.GetReview(ctx, rev.ID, 0)
	if err != nil {
		t.Fatalf("GetReview after rev2 ready: %v", err)
	}
	if detailAfterRev2.Review.Status != store.ReviewStatusOpen || detailAfterRev2.Revision.Revision != 2 {
		t.Fatalf("GetReview after rev2 ready = status:%q rev:%d, want open rev 2", detailAfterRev2.Review.Status, detailAfterRev2.Revision.Revision)
	}

	if err := updateStatus(store.ReviewStatusApproved, 1); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("stale rev 1 after rev 2 ready err = %v, want ErrConflict", err)
	}
	if err := updateStatus(store.ReviewStatusApproved, 2); err != nil {
		t.Fatalf("ready rev 2 approve err = %v, want nil", err)
	}
	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "agent receives approved after rev 2 decision")

	// Archiving an approved review rejects direct approval with ErrConflict until reopened.
	if err := updateStatus(store.ReviewStatusArchived, 0); err != nil {
		t.Fatalf("archive approved review err = %v, want nil", err)
	}
	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusArchived
	}, "agent receives archived status")
	if err := updateStatus(store.ReviewStatusApproved, 2); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("approve archived review err = %v, want ErrConflict", err)
	}
	select {
	case ev := <-agentCh:
		t.Fatalf("expected no watch event on archived approval rejection, got %+v", ev)
	case <-time.After(150 * time.Millisecond):
	}
	if err := updateStatus(store.ReviewStatusOpen, 0); err != nil {
		t.Fatalf("reopen archived review err = %v, want nil", err)
	}
	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusOpen
	}, "agent receives reopened status")
	if err := updateStatus(store.ReviewStatusApproved, 2); err != nil {
		t.Fatalf("approve reopened review err = %v, want nil", err)
	}
	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "agent receives approved after reopen")
	cancelWatch()
}

type fakeReviewBranchSyncer struct {
	fn    func(ctx context.Context, req *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error)
	calls int
}

func (f *fakeReviewBranchSyncer) FetchBranchSnapshot(ctx context.Context, req *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error) {
	f.calls++
	return f.fn(ctx, req)
}

func TestServerSyncReviewBranch(t *testing.T) {
	s := openServerTestStore(t)
	syncer := &fakeReviewBranchSyncer{}
	srv := server.New(server.Config{
		Store:              s,
		Inference:          &fakeInference{},
		ReviewBranchSyncer: syncer,
		Token:              "secret-token-123",
		PublicURL:          "https://kb.example.com",
		Version:            "test",
	})
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project:      "krakozhia",
		RepoFullName: "rustatian/krakozhia",
		Title:        "Branch sync test",
		Branch:       "feat/sync-me",
		BaseRef:      "main",
		BaseSHA:      "1111111111111111111111111111111111111111",
		HeadSHA:      "2222222222222222222222222222222222222222",
		SourceAgent:  "cli",
		Files: []store.ReviewFileInput{
			{
				Path:         "a.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   1,
				AfterContent: "package a\n",
				AfterSHA:     "aaa1",
				UnifiedDiff:  "--- /dev/null\n+++ b/a.go\n@@ -0,0 +1 @@\n+package a\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     rev.ID,
		Revision:     1,
		SummaryMD:    "Initial summary.",
		ReadingOrder: []string{"a.go"},
		WhyNotes:     []store.ReviewWhyNoteInput{{FilePath: "a.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "Keep a.go note."}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}
	if _, err := s.UpdateReviewStatus(ctx, rev.ID, store.ReviewStatusApproved, 1); err != nil {
		t.Fatalf("approve rev 1: %v", err)
	}

	watchCtx, cancelWatch := context.WithCancel(ctx)
	defer cancelWatch()
	browserCh, _ := openReviewWatch(t, watchCtx, srv.Reviews(), reviewsvc.WatchOptions{ReviewID: rev.ID})
	agentCh, agentInit := openReviewWatch(t, watchCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:       rev.ID,
		IsAgent:        true,
		IgnoreApproved: true,
	})
	if agentInit.CurrentRevision != 1 {
		t.Fatalf("agentInit.CurrentRevision = %d, want 1", agentInit.CurrentRevision)
	}

	// 1. Syncing new commits creates Rev 2 ready, revokes approved -> open, and broadcasts revision.ready.
	syncer.fn = func(_ context.Context, req *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error) {
		if req.RepoFullName != "rustatian/krakozhia" || req.Branch != "feat/sync-me" || req.PrevHeadSHA != "2222222222222222222222222222222222222222" {
			t.Fatalf("unexpected sync request: %+v", req)
		}
		return &githubsync.BranchSnapshot{
			RepoFullName:  "rustatian/krakozhia",
			BaseSHA:       "1111111111111111111111111111111111111111",
			HeadSHA:       "3333333333333333333333333333333333333333",
			CommitCount:   2,
			StepSummaryMD: "Synced from branch `feat/sync-me`.",
			Files: []store.ReviewFileInput{
				{
					Path:         "a.go",
					ChangeType:   store.FileChangeAdded,
					Language:     "go",
					AddedLines:   1,
					AfterContent: "package a\n",
					AfterSHA:     "aaa1",
					UnifiedDiff:  "--- /dev/null\n+++ b/a.go\n@@ -0,0 +1 @@\n+package a\n",
				},
				{
					Path:         "b.go",
					ChangeType:   store.FileChangeAdded,
					Language:     "go",
					AddedLines:   1,
					AfterContent: "package b\n",
					AfterSHA:     "bbb1",
					UnifiedDiff:  "--- /dev/null\n+++ b/b.go\n@@ -0,0 +1 @@\n+package b\n",
				},
			},
		}, nil
	}

	synced, err := srv.Reviews().SyncBranch(ctx, rev.ID)
	if err != nil {
		t.Fatalf("SyncBranch rev 2 failed: %v", err)
	}
	if !synced.Synced || synced.UpToDate || synced.Revision != 2 || synced.Status != store.ReviewStatusOpen || synced.CommitCount != 2 {
		t.Fatalf("unexpected sync response: %+v", synced)
	}
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "revision.ready" && ev.Revision == 2 && ev.Status == store.ReviewStatusOpen
	}, "viewer receives revision.ready for synced Rev 2")
	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "revision.ready" && ev.Revision == 2 && ev.Status == store.ReviewStatusOpen
	}, "agent receives revision.ready for synced Rev 2")

	// Approving synced Rev 2 must wake the still-connected IgnoreApproved watcher and a reconnecting watcher scoped to Rev 1.
	if _, err := srv.Reviews().UpdateStatus(ctx, rev.ID, store.ReviewStatusApproved, 2); err != nil {
		t.Fatalf("approve Rev 2: %v", err)
	}
	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved && ev.Revision == 2
	}, "agent IgnoreApproved watcher wakes on synced Rev 2 approval")

	reconnCtx, cancelReconn := context.WithCancel(ctx)
	reconnCh, _ := openReviewWatch(t, reconnCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:               rev.ID,
		IsAgent:                true,
		IgnoreApproved:         true,
		IgnoreApprovedRevision: 1,
	})
	waitReviewEvent(t, reconnCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved && ev.Revision == 2
	}, "reconnecting watcher scoped to Rev 1 wakes on approved Rev 2")
	cancelReconn()

	// 2. Syncing again when remote tip matches returns UpToDate=true without creating a revision.
	syncer.fn = func(_ context.Context, req *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error) {
		return &githubsync.BranchSnapshot{
			RepoFullName: req.RepoFullName,
			BaseSHA:      req.BaseSHA,
			HeadSHA:      req.PrevHeadSHA,
			UpToDate:     true,
		}, nil
	}
	noop, err := srv.Reviews().SyncBranch(ctx, rev.ID)
	if err != nil {
		t.Fatalf("up-to-date SyncBranch failed: %v", err)
	}
	if noop.Synced || !noop.UpToDate || noop.Revision != 2 {
		t.Fatalf("unexpected up-to-date response: %+v", noop)
	}

	// 3. BranchSyncError preserves its status code.
	syncer.fn = func(_ context.Context, _ *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error) {
		return nil, &githubsync.BranchSyncError{StatusCode: http.StatusNotFound, Message: "branch missing on GitHub"}
	}
	if _, err := srv.Reviews().SyncBranch(ctx, rev.ID); err == nil {
		t.Fatal("missing branch SyncBranch succeeded, want BranchSyncError")
	} else if syncErr, ok := errors.AsType[*githubsync.BranchSyncError](err); !ok || syncErr.StatusCode != http.StatusNotFound {
		t.Fatalf("missing branch err = %T (%v), want *BranchSyncError with 404", err, err)
	}

	// 4. Archived review rejects sync with ErrConflict before hitting GitHub.
	if _, err := s.UpdateReviewStatus(ctx, rev.ID, store.ReviewStatusArchived, 0); err != nil {
		t.Fatalf("archive review: %v", err)
	}
	callsBeforeArchive := syncer.calls
	if _, err := srv.Reviews().SyncBranch(ctx, rev.ID); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("archived sync err = %v, want ErrConflict", err)
	}
	if syncer.calls != callsBeforeArchive {
		t.Fatalf("expected archived sync not to invoke GitHub client")
	}

	// 5. Draft-only Rev 1 review promotes status draft -> open when synced to Rev 2.
	draftRev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project:      "krakozhia",
		RepoFullName: "rustatian/krakozhia",
		Title:        "Draft sync test",
		Branch:       "feat/draft-sync",
		BaseRef:      "main",
		BaseSHA:      "1111111111111111111111111111111111111111",
		HeadSHA:      "2222222222222222222222222222222222222222",
		Files:        []store.ReviewFileInput{{Path: "d.go", ChangeType: store.FileChangeAdded, AfterContent: "package d\n", AfterSHA: "d1"}},
	})
	if err != nil {
		t.Fatalf("CreateReview draft: %v", err)
	}
	syncer.fn = func(_ context.Context, _ *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error) {
		return &githubsync.BranchSnapshot{
			RepoFullName:  "rustatian/krakozhia",
			BaseSHA:       "1111111111111111111111111111111111111111",
			HeadSHA:       "4444444444444444444444444444444444444444",
			CommitCount:   1,
			StepSummaryMD: "Synced draft branch.",
			Files:         []store.ReviewFileInput{{Path: "d.go", ChangeType: store.FileChangeAdded, AfterContent: "package d\n// v2\n", AfterSHA: "d2"}},
		}, nil
	}
	draftSynced, err := srv.Reviews().SyncBranch(ctx, draftRev.ID)
	if err != nil || !draftSynced.Synced || draftSynced.Revision != 2 || draftSynced.Status != store.ReviewStatusOpen {
		t.Fatalf("unexpected draft sync result: res=%+v err=%v", draftSynced, err)
	}
	cancelWatch()
}
