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

	// 2. Connect MCP client and attach notes via save_review_notes.
	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
	}, nil)
	if err != nil {
		t.Fatalf("connect MCP: %v", err)
	}
	t.Cleanup(func() { _ = session.Close() })

	notesRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: api.SaveReviewNotesRequest{
			ReviewID:  created.ReviewID,
			SummaryMD: "Adds health ping handler.",
			Tests:     []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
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
	if notesOut.ReviewID != created.ReviewID || notesOut.URL != wantURL || notesOut.Revision != 1 || notesOut.Status != store.ReviewStatusOpen {
		t.Fatalf("unexpected save_review_notes output: %+v", notesOut)
	}

	// 3. List reviews with URL and approve review.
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
	if getOut.URL != wantURL || len(getOut.Files) != 1 || len(getOut.Files[0].Hunks) != 1 {
		t.Fatalf("unexpected MCP get_review output: %+v", getOut)
	}
	if getOut.Revision.Diagram == nil || len(getOut.Revision.Diagram.Nodes) != 2 || len(getOut.Revision.Diagram.Nodes[0].References) != 1 || getOut.Revision.Diagram.Nodes[0].References[0].Symbol != "EngineSettings" {
		t.Fatalf("expected structured diagram in MCP get_review output, got %+v", getOut.Revision.Diagram)
	}

	detailPayload, err := srv.Reviews().GetDetail(ctx, created.ReviewID, 0)
	if err != nil {
		t.Fatalf("GetDetail failed: %v", err)
	}
	reviewDetail := detailPayload.Detail
	if reviewDetail.Revision.Diagram == nil || len(reviewDetail.Revision.Diagram.Groups) != 1 || len(reviewDetail.Revision.Diagram.Nodes) != 2 {
		t.Fatalf("expected structured diagram in review detail, got %+v", reviewDetail.Revision.Diagram)
	}
}

func TestReviewURLDefaultDeepLink(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:   s,
		Version: "test",
	})
	ctx := t.Context()

	created, err := srv.Reviews().Create(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "default deep link",
		Files:   []store.ReviewFileInput{{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "package a\n"}},
	})
	if err != nil {
		t.Fatalf("Create review: %v", err)
	}
	wantURL := "http://127.0.0.1:8080/reviews/" + created.ReviewID
	if created.URL != wantURL {
		t.Fatalf("service URL = %q, want %q", created.URL, wantURL)
	}

	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "deeplink-client", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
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
	if out.URL != wantURL {
		t.Fatalf("MCP URL = %q, want %q", out.URL, wantURL)
	}

	explicitSrv := server.New(server.Config{
		Store:     s,
		PublicURL: "krakozhia://",
		Version:   "test",
	})
	t.Cleanup(explicitSrv.Close)
	wantExplicitURL := "krakozhia://reviews/" + created.ReviewID
	if got := explicitSrv.Reviews().ReviewURL(created.ReviewID); got != wantExplicitURL {
		t.Fatalf("explicit krakozhia:// ReviewURL = %q, want %q", got, wantExplicitURL)
	}
}

func TestServerReviewsLiveWatch(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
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
		ReviewID:  rev.ID,
		Revision:  1,
		SummaryMD: "Summary",
		Tests:     []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}

	postStatus := func(status string, expectedRev int) {
		t.Helper()
		if _, err := srv.Reviews().UpdateStatus(ctx, rev.ID, status, expectedRev); err != nil {
			t.Fatalf("UpdateStatus %q failed: %v", status, err)
		}
	}

	// Open viewer watch, then agent watch.
	browserCtx, cancelBrowser := context.WithCancel(ctx)
	defer cancelBrowser()
	browserCh, browserInit := openReviewWatch(t, browserCtx, srv.Reviews(), reviewsvc.WatchOptions{ReviewID: rev.ID})
	if browserInit.AgentStatus != api.AgentStatusOffline {
		t.Fatalf("initial viewer AgentStatus = %q, want %q", browserInit.AgentStatus, api.AgentStatusOffline)
	}

	agentCtx, cancelAgent := context.WithCancel(ctx)
	agentCh, _ := openReviewWatch(t, agentCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID: rev.ID,
		IsAgent:  true,
	})
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusListening
	}, "viewer listening presence")

	// Human requests changes -> agent wakes with review.status=changes_requested.
	postStatus(store.ReviewStatusChangesRequested, 0)

	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusChangesRequested
	}, "agent changes_requested wakeup")
	cancelAgent()

	// Agent pushes Rev 2 and saves notes -> viewer receives revision.created then revision.ready.
	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "watch-agent", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
	}, nil)
	if err != nil {
		t.Fatalf("connect MCP: %v", err)
	}
	t.Cleanup(func() { _ = session.Close() })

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
		},
	})
	if err != nil || notesRev2Res.IsError {
		t.Fatalf("MCP save_review_notes rev 2 failed: err=%v res=%+v", err, notesRev2Res)
	}
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "revision.ready" && ev.Revision == 2
	}, "viewer revision.ready event")

	// Human approves review -> new watcher immediately receives review.status=approved.
	postStatus(store.ReviewStatusApproved, 2)

	doneCtx, cancelDone := context.WithCancel(ctx)
	defer cancelDone()
	doneCh, doneInit := openReviewWatch(t, doneCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID: rev.ID,
		IsAgent:  true,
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

	// Watching approved review with IgnoreApproved=true stays open, skips approved events, and wakes on archive.
	archLiveCtx, cancelArchLive := context.WithCancel(ctx)
	defer cancelArchLive()
	archLiveCh, _ := openReviewWatch(t, archLiveCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:       rev.ID,
		IsAgent:        true,
		IgnoreApproved: true,
	})
	waitReviewEvent(t, browserCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == api.AgentStatusListening
	}, "viewer listening before archive status")

	postStatus(store.ReviewStatusApproved, 2)
	postStatus(store.ReviewStatusArchived, 0)

	waitReviewEvent(t, archLiveCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusArchived
	}, "live archived event with IgnoreApproved=true")
	cancelArchLive()

	archReconnectCtx, cancelArchReconnect := context.WithCancel(ctx)
	defer cancelArchReconnect()
	archReconnectCh, archReconnectInit := openReviewWatch(t, archReconnectCtx, srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID:       rev.ID,
		IsAgent:        true,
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

func TestServerReviewStepSummary(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
	ctx := t.Context()

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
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
		Title:   "feat: step summary",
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
			ReviewID:  created.ReviewID,
			SummaryMD: "Initial PR summary for Base -> Rev 1.",
			Tests:     []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
		},
	})
	if err != nil || rev1Notes.IsError {
		t.Fatalf("save_review_notes rev1 failed: err=%v res=%+v", err, rev1Notes)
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
			ReviewID:  created.ReviewID,
			Revision:  2,
			SummaryMD: "Updated summary.",
			Tests:     []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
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
		},
	})
	if err != nil || okStepRes.IsError {
		t.Fatalf("save_review_notes rev2 failed: err=%v res=%+v", err, okStepRes)
	}

	// GetDetail exposes step_summary_md.
	detailPayload, err := srv.Reviews().GetDetail(ctx, created.ReviewID, 0)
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

	// MCP get_review also exposes step_summary_md.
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
}

func TestReviewRevisionRevokesApprovalAndResetsIgnoreApproved(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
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
		ReviewID:  rev.ID,
		Revision:  1,
		SummaryMD: "Initial summary.",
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

	detailOut, err := srv.Reviews().GetDetail(ctx, rev.ID, 0)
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
		ReviewID:  rev.ID,
		Revision:  1,
		SummaryMD: "Rev 1 summary.",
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
