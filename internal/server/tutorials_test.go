package server_test

import (
	"bytes"
	"context"
	json "encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"net/url"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestTutorialsHTTPAuthAndOriginProtection(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com/",
		Version:   "test",
	})
	t.Cleanup(srv.Close)
	h := srv.Handler()

	cases := []struct {
		name        string
		method      string
		path        string
		authHeader  string
		contentEnc  string
		secFetch    string
		body        []byte
		wantStatus  int
		wantContain string
	}{
		{
			name:       "create tutorial requires bearer auth",
			method:     http.MethodPost,
			path:       "/api/v1/tutorials",
			body:       []byte(`{}`),
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "global tutorial SSE requires bearer auth",
			method:     http.MethodGet,
			path:       "/api/v1/tutorials/events",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:        "unsupported content encoding rejected",
			method:      http.MethodPost,
			path:        "/api/v1/tutorials",
			authHeader:  "Bearer secret-token-123",
			contentEnc:  "br",
			body:        []byte(`{}`),
			wantStatus:  http.StatusBadRequest,
			wantContain: "unsupported Content-Encoding",
		},
		{
			name:        "invalid gzip payload returns 400",
			method:      http.MethodPost,
			path:        "/api/v1/tutorials",
			authHeader:  "Bearer secret-token-123",
			contentEnc:  "gzip",
			body:        []byte("not-gzip"),
			wantStatus:  http.StatusBadRequest,
			wantContain: "invalid gzip body",
		},
		{
			name:        "trailing json tokens rejected by json/v2",
			method:      http.MethodPost,
			path:        "/api/v1/tutorials",
			authHeader:  "Bearer secret-token-123",
			body:        []byte(`{}{}`),
			wantStatus:  http.StatusBadRequest,
			wantContain: "invalid json",
		},
		{
			name:       "cross-site browser request tutorial POST rejected with 403",
			method:     http.MethodPost,
			path:       "/reviews/rev_abc/htmx/learn-pr",
			secFetch:   "cross-site",
			body:       []byte("focus_prompt=init"),
			wantStatus: http.StatusForbidden,
		},
		{
			name:       "cross-site browser tutorial comment POST rejected with 403",
			method:     http.MethodPost,
			path:       "/tutorials/tut_abc/htmx/comments",
			secFetch:   "cross-site",
			body:       []byte("body=hi"),
			wantStatus: http.StatusForbidden,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			req := httptest.NewRequest(tc.method, tc.path, bytes.NewReader(tc.body))
			if tc.authHeader != "" {
				req.Header.Set("Authorization", tc.authHeader)
			}
			if tc.contentEnc != "" {
				req.Header.Set("Content-Encoding", tc.contentEnc)
			}
			if tc.secFetch != "" {
				req.Header.Set("Sec-Fetch-Site", tc.secFetch)
			}
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)

			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%q)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantContain != "" && !strings.Contains(rec.Body.String(), tc.wantContain) {
				t.Fatalf("body = %q, want substring %q", rec.Body.String(), tc.wantContain)
			}
		})
	}
}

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

func TestTutorialsEndToEndStoreAndHTTP(t *testing.T) {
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
	revReqBody, _ := json.Marshal(api.CreateReviewRequest{
		Project: "rapira",
		Title:   "Add VFS",
		Branch:  "feat/vfs",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{Path: "src/vfs.rs", ChangeType: store.FileChangeAdded, Language: "rust", AddedLines: 2, AfterContent: "pub fn init() {}\npub fn read() {}\n"},
		},
	})
	revReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/v1/reviews", bytes.NewReader(revReqBody))
	revReq.Header.Set("Authorization", "Bearer secret-token-123")
	revReq.Header.Set("Content-Type", "application/json")
	revResp, err := http.DefaultClient.Do(revReq)
	if err != nil {
		t.Fatalf("create review: %v", err)
	}
	var revOut api.CreateReviewResponse
	_ = json.UnmarshalRead(revResp.Body, &revOut)
	_ = revResp.Body.Close()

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

	// Browser requests tutorial from ready review via HTMX route.
	form := url.Values{"focus_prompt": {"focus on init"}}
	trigReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/"+revOut.ReviewID+"/htmx/learn-pr", strings.NewReader(form.Encode()))
	trigReq.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	trigResp, err := http.DefaultClient.Do(trigReq)
	if err != nil {
		t.Fatalf("request tutorial: %v", err)
	}
	hxRedirect := trigResp.Header.Get("Hx-Redirect")
	_ = trigResp.Body.Close()
	tutID, ok := strings.CutPrefix(hxRedirect, "/tutorials/")
	if trigResp.StatusCode != http.StatusOK || !ok || tutID == "" {
		t.Fatalf("unexpected trigger response: status=%d Hx-Redirect=%q", trigResp.StatusCode, hxRedirect)
	}

	// Worker claims and uploads gzip steps.
	claimBody, _ := json.Marshal(api.ClaimTutorialRequest{WorkerID: "w1", StaleAfterSeconds: 60})
	claimReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/v1/tutorials/"+tutID+"/claim", bytes.NewReader(claimBody))
	claimReq.Header.Set("Authorization", "Bearer secret-token-123")
	claimResp, err := http.DefaultClient.Do(claimReq)
	if err != nil || claimResp.StatusCode != http.StatusOK {
		t.Fatalf("claim failed: status=%v err=%v", claimResp, err)
	}
	var claimed api.ClaimTutorialResponse
	err = json.UnmarshalRead(claimResp.Body, &claimed)
	_ = claimResp.Body.Close()
	if err != nil || !claimed.Claimed || claimed.Tutorial.ClaimToken == "" {
		t.Fatalf("unexpected claim response: err=%v out=%+v", err, claimed)
	}

	stepsPayload, _ := json.Marshal(api.PushTutorialStepsRequest{
		ClaimToken: claimed.Tutorial.ClaimToken,
		Steps: []store.TutorialStepUploadInput{
			{
				StepIndex: 0,
				Title:     "Step 0",
				CommitSHA: "deadbeef",
				Files: []store.TutorialStepFileInput{
					{Path: "main.rs", ChangeType: store.FileChangeAdded, Language: "rust", AddedLines: 2, AfterContent: "fn main() {\n    println!(\"ok\");\n}\n"},
				},
			},
		},
	})
	pushReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/v1/tutorials/"+tutID+"/steps", bytes.NewReader(gzipBytes(t, stepsPayload)))
	pushReq.Header.Set("Authorization", "Bearer secret-token-123")
	pushReq.Header.Set("Content-Encoding", "gzip")
	pushResp, err := http.DefaultClient.Do(pushReq)
	if err != nil || pushResp.StatusCode != http.StatusOK {
		t.Fatalf("push steps failed: err=%v resp=%+v", err, pushResp)
	}
	_ = pushResp.Body.Close()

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

	// Fetch step files via active diff-island endpoint.
	stepFilesReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/tutorials/api/tutorials/"+tutID+"/steps/0/files", http.NoBody)
	stepFilesResp, err := http.DefaultClient.Do(stepFilesReq)
	if err != nil || stepFilesResp.StatusCode != http.StatusOK {
		t.Fatalf("step files fetch failed: err=%v resp=%+v", err, stepFilesResp)
	}
	var stepFiles api.TutorialStepFilesResponse
	err = json.UnmarshalRead(stepFilesResp.Body, &stepFiles)
	_ = stepFilesResp.Body.Close()
	if err != nil {
		t.Fatalf("decode step files response: %v", err)
	}
	wantContent := "fn main() {\n    println!(\"ok\");\n}\n"
	if stepFiles.TutorialID != tutID || stepFiles.StepIndex != 0 || len(stepFiles.Files) != 1 || stepFiles.Files[0].Path != "main.rs" || stepFiles.Files[0].AfterContent != wantContent {
		t.Fatalf("unexpected step files response: %+v", stepFiles)
	}

	// Download archive.tar.gz.
	dlReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/tutorials/api/tutorials/"+tutID+"/archive.tar.gz", http.NoBody)
	dlResp, err := http.DefaultClient.Do(dlReq)
	if err != nil || dlResp.StatusCode != http.StatusOK {
		t.Fatalf("archive download failed: err=%v resp=%+v", err, dlResp)
	}
	_ = dlResp.Body.Close()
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
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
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
	req, _ := http.NewRequestWithContext(watchCtx, http.MethodGet, ts.URL+"/api/v1/tutorials/events?stale_after_seconds=60", http.NoBody)
	req.Header.Set("Authorization", "Bearer secret-token-123")
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("GET /api/v1/tutorials/events: %v", err)
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("events status = %d, want 200", resp.StatusCode)
	}

	// Age heartbeat past the 60s window after subscriber B is already connected.
	if err := s.Exec(ctx, `UPDATE tutorials SET heartbeat_at = NOW() - INTERVAL '120 seconds' WHERE id = $1`, tut.ID); err != nil {
		t.Fatalf("age heartbeat: %v", err)
	}

	buf := make([]byte, 4096)
	var seen strings.Builder
	for {
		n, readErr := resp.Body.Read(buf)
		if n > 0 {
			seen.Write(buf[:n])
			if strings.Contains(seen.String(), "event: tutorial.requested") && strings.Contains(seen.String(), tut.ID) {
				break
			}
		}
		if readErr != nil {
			t.Fatalf("did not receive stale tutorial.requested before stream ended (%v); got:\n%s", readErr, seen.String())
		}
	}
}
