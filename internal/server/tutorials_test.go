package server_test

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"slices"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/tutorialsvc"
)

func TestTutorialsMCPToolsRegistered(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	t.Cleanup(srv.Close)

	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)

	ctx := t.Context()
	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "tut-test-client", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
		HTTPClient: &http.Client{
			Transport: bearerTransport{token: "secret-token-123"},
		},
	}, nil)
	if err != nil {
		t.Fatalf("mcp Connect: %v", err)
	}
	defer func() { _ = session.Close() }()

	toolsRes, err := session.ListTools(ctx, nil)
	if err != nil {
		t.Fatalf("ListTools: %v", err)
	}
	names := make([]string, 0, len(toolsRes.Tools))
	for _, tool := range toolsRes.Tools {
		names = append(names, tool.Name)
	}
	slices.Sort(names)
	if !slices.Equal(names, expectedMCPTools) {
		t.Fatalf("MCP tools = %v, want %v", names, expectedMCPTools)
	}
}

func TestTutorialsEndToEndServiceAndMCP(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	t.Cleanup(srv.Close)

	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
	ctx := t.Context()

	// Create and ready a review first.
	revOut, err := srv.Reviews().Create(ctx, &store.CreateReviewInput{
		Project: "rapira",
		Title:   "Add VFS",
		Branch:  "feat/vfs",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{Path: "src/vfs.rs", ChangeType: store.FileChangeAdded, Language: "rust", AddedLines: 2, AfterContent: "pub fn init() {}\npub fn read() {}\n"},
		},
	})
	if err != nil {
		t.Fatalf("Reviews().Create: %v", err)
	}

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "tut-e2e-client", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
		HTTPClient: &http.Client{
			Transport: bearerTransport{token: "secret-token-123"},
		},
	}, nil)
	if err != nil {
		t.Fatalf("mcp Connect: %v", err)
	}
	defer func() { _ = session.Close() }()

	if _, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: api.SaveReviewNotesRequest{
			ReviewID:     revOut.ReviewID,
			SummaryMD:    "VFS",
			ReadingOrder: []string{"src/vfs.rs"},
			WhyNotes:     []store.ReviewWhyNoteInput{{FilePath: "src/vfs.rs", Side: store.SideAfter, StartLine: 1, EndLine: 2, BodyMD: "Init."}},
		},
	}); err != nil {
		t.Fatalf("save_review_notes: %v", err)
	}

	// Request tutorial from the ready review.
	tut, err := srv.Tutorials().RequestFromReview(ctx, revOut.ReviewID, "focus on init")
	if err != nil || tut.ID == "" {
		t.Fatalf("RequestFromReview = (%+v, %v)", tut, err)
	}
	tutID := tut.ID

	// Worker claims and uploads steps.
	claimed, err := srv.Tutorials().Claim(ctx, tutID, "w1", 60)
	if err != nil || !claimed.Claimed || claimed.Tutorial.ClaimToken == "" {
		t.Fatalf("Claim = (%+v, %v)", claimed, err)
	}

	if _, err := srv.Tutorials().PushSteps(ctx, tutID, claimed.Tutorial.ClaimToken, []store.TutorialStepUploadInput{
		{
			StepIndex: 0,
			Title:     "Step 0",
			CommitSHA: "deadbeef",
			Files: []store.TutorialStepFileInput{
				{Path: "main.rs", ChangeType: store.FileChangeAdded, Language: "rust", AddedLines: 2, AfterContent: "fn main() {\n    println!(\"ok\");\n}\n"},
			},
		},
	}); err != nil {
		t.Fatalf("PushSteps: %v", err)
	}

	// MCP save_tutorial_notes promotes tutorial to ready.
	saveNotesRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_tutorial_notes",
		Arguments: store.SaveTutorialNotesInput{
			TutorialID: tutID,
			ClaimToken: claimed.Tutorial.ClaimToken,
			OverviewMD: "Standalone demo",
			Steps: []store.SaveTutorialNotesStepInput{
				{
					StepIndex: 0,
					Title:     "Step 0: Entry",
					Sections: []store.TutorialSection{
						{ID: "0.1", Title: "Main", FilePath: "main.rs", StartLine: 1, EndLine: 3},
					},
				},
			},
		},
	})
	if err != nil || saveNotesRes.IsError {
		t.Fatalf("save_tutorial_notes failed: err=%v res=%+v", err, saveNotesRes)
	}

	// Fetch step files directly from service.
	stepFiles, _, err := srv.Tutorials().GetStepFiles(ctx, tutID, 0)
	if err != nil {
		t.Fatalf("GetStepFiles: %v", err)
	}
	wantContent := "fn main() {\n    println!(\"ok\");\n}\n"
	if stepFiles.TutorialID != tutID || stepFiles.StepIndex != 0 || len(stepFiles.Files) != 1 || stepFiles.Files[0].Path != "main.rs" || stepFiles.Files[0].AfterContent != wantContent {
		t.Fatalf("unexpected step files response: %+v", stepFiles)
	}

	// Build archive.tar.gz directly from service.
	archiveName, archiveData, err := srv.Tutorials().BuildArchive(ctx, tutID, nil)
	if err != nil || archiveName == "" || len(archiveData) == 0 {
		t.Fatalf("BuildArchive = (%q, %d bytes, %v)", archiveName, len(archiveData), err)
	}
}

func TestServerGlobalTutorialEventsRedeliversExpiredLeaseWithoutReconnect(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:             s,
		Inference:         &fakeInference{},
		Token:             "secret-token-123",
		PublicURL:         "https://kb.example.com",
		Version:           "test",
		TutorialKeepalive: 30 * time.Millisecond,
	})
	t.Cleanup(srv.Close)
	ctx := t.Context()

	tut, err := s.CreateTutorial(ctx, &store.CreateTutorialInput{
		Project: "krakozhia",
		Title:   "Expired Lease",
	})
	if err != nil {
		t.Fatalf("CreateTutorial: %v", err)
	}
	if _, claimed, err := s.ClaimTutorial(ctx, tut.ID, "worker-a", time.Minute); err != nil || !claimed {
		t.Fatalf("ClaimTutorial: claimed=%v err=%v", claimed, err)
	}

	// Connect worker B while lease is fresh; it must receive tutorial.requested once the lease expires without reconnecting.
	watchCtx, cancelWatch := context.WithTimeout(ctx, 2*time.Second)
	defer cancelWatch()
	evCh := make(chan api.TutorialEvent, 16)
	watchDone := make(chan error, 1)
	go func() {
		watchDone <- srv.Tutorials().WatchGlobal(watchCtx, tutorialsvc.WatchGlobalOptions{
			StaleAfterSeconds: 60,
		}, func(ev api.TutorialEvent) error {
			select {
			case evCh <- ev:
				return nil
			case <-watchCtx.Done():
				return watchCtx.Err()
			}
		})
	}()

	deadline := time.Now().Add(time.Second)
	for srv.Tutorials().OnlineWorkerCount() == 0 {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for global tutorial worker watcher to connect")
		}
		time.Sleep(5 * time.Millisecond)
	}

	// Age heartbeat past the 60s window after subscriber B is already connected.
	if err := s.Exec(ctx, `UPDATE tutorials SET heartbeat_at = NOW() - INTERVAL '120 seconds' WHERE id = $1`, tut.ID); err != nil {
		t.Fatalf("age heartbeat: %v", err)
	}

	for {
		select {
		case ev := <-evCh:
			if ev.Event == "tutorial.requested" && ev.TutorialID == tut.ID {
				cancelWatch()
				if err := <-watchDone; err != nil && !errors.Is(err, context.Canceled) {
					t.Fatalf("WatchGlobal returned unexpected error on cancel: %v", err)
				}
				return
			}
		case err := <-watchDone:
			t.Fatalf("watch ended before receiving stale tutorial.requested: %v", err)
		case <-watchCtx.Done():
			t.Fatalf("timed out waiting for stale tutorial.requested for %s", tut.ID)
		}
	}
}
