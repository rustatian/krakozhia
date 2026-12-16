package server_test

import (
	"bufio"
	"bytes"
	"compress/gzip"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"regexp"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func gzipBytes(t *testing.T, raw []byte) []byte {
	t.Helper()
	var buf bytes.Buffer
	gz := gzip.NewWriter(&buf)
	if _, err := gz.Write(raw); err != nil {
		t.Fatalf("gzip write: %v", err)
	}
	if err := gz.Close(); err != nil {
		t.Fatalf("gzip close: %v", err)
	}
	return buf.Bytes()
}

func TestReviewsHTTPAuthValidationAndOrigin(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com/",
		Version:   "test",
	})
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
			name:       "create review requires bearer auth",
			method:     http.MethodPost,
			path:       "/api/v1/reviews",
			body:       []byte(`{}`),
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:        "unsupported content encoding rejected",
			method:      http.MethodPost,
			path:        "/api/v1/reviews",
			authHeader:  "Bearer secret-token-123",
			contentEnc:  "br",
			body:        []byte(`{}`),
			wantStatus:  http.StatusBadRequest,
			wantContain: "unsupported Content-Encoding",
		},
		{
			name:        "invalid gzip payload returns 400",
			method:      http.MethodPost,
			path:        "/api/v1/reviews",
			authHeader:  "Bearer secret-token-123",
			contentEnc:  "gzip",
			body:        []byte("not-gzip"),
			wantStatus:  http.StatusBadRequest,
			wantContain: "invalid gzip body",
		},
		{
			name:        "gzip bomb exceeding 32 MiB returns 413",
			method:      http.MethodPost,
			path:        "/api/v1/reviews",
			authHeader:  "Bearer secret-token-123",
			contentEnc:  "gzip",
			body:        gzipBytes(t, bytes.Repeat([]byte("a"), (32<<20)+128)),
			wantStatus:  http.StatusRequestEntityTooLarge,
			wantContain: "decompressed request body too large",
		},
		{
			name:        "trailing json tokens rejected",
			method:      http.MethodPost,
			path:        "/api/v1/reviews",
			authHeader:  "Bearer secret-token-123",
			body:        []byte(`{}{}`),
			wantStatus:  http.StatusBadRequest,
			wantContain: "trailing data",
		},
		{
			name:       "cross-site browser comment POST rejected with 403",
			method:     http.MethodPost,
			path:       "/reviews/api/reviews/rev_abc/comments",
			secFetch:   "cross-site",
			body:       []byte(`{"body":"hi"}`),
			wantStatus: http.StatusForbidden,
		},
		{
			name:       "cross-site browser review status POST rejected with 403",
			method:     http.MethodPost,
			path:       "/reviews/api/reviews/rev_abc/status",
			secFetch:   "cross-site",
			body:       []byte(`{"status":"approved"}`),
			wantStatus: http.StatusForbidden,
		},
		{
			name:       "agent sync POST requires bearer auth",
			method:     http.MethodPost,
			path:       "/api/v1/reviews/rev_abc/sync",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "cross-site browser sync POST rejected with 403",
			method:     http.MethodPost,
			path:       "/reviews/api/reviews/rev_abc/sync",
			secFetch:   "cross-site",
			wantStatus: http.StatusForbidden,
		},
		{
			name:        "browser sync POST returns 503 when syncer is not configured",
			method:      http.MethodPost,
			path:        "/reviews/api/reviews/rev_abc/sync",
			wantStatus:  http.StatusServiceUnavailable,
			wantContain: "branch sync is not configured",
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
				t.Fatalf("status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantContain != "" && !strings.Contains(rec.Body.String(), tc.wantContain) {
				t.Fatalf("body = %q, want substring %q", rec.Body.String(), tc.wantContain)
			}
		})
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

	// 1. Upload gzipped review snapshot via Bearer-authed endpoint.
	createPayload, err := json.Marshal(server.CreateReviewRequest{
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
		t.Fatalf("marshal create: %v", err)
	}
	createReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/v1/reviews", bytes.NewReader(gzipBytes(t, createPayload)))
	createReq.Header.Set("Authorization", "Bearer secret-token-123")
	createReq.Header.Set("Content-Type", "application/json")
	createReq.Header.Set("Content-Encoding", "gzip")
	createResp, err := http.DefaultClient.Do(createReq)
	if err != nil {
		t.Fatalf("POST /api/v1/reviews: %v", err)
	}
	defer func() { _ = createResp.Body.Close() }()
	if createResp.StatusCode != http.StatusOK {
		t.Fatalf("create status = %d", createResp.StatusCode)
	}
	var created server.CreateReviewResponse
	if err := json.NewDecoder(createResp.Body).Decode(&created); err != nil {
		t.Fatalf("decode create response: %v", err)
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
		Arguments: server.SaveReviewNotesRequest{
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
	var notesOut server.SaveReviewNotesResponse
	rawNotes, _ := json.Marshal(notesRes.StructuredContent)
	if err := json.Unmarshal(rawNotes, &notesOut); err != nil {
		t.Fatalf("decode save_review_notes output: %v", err)
	}
	if notesOut.ReviewID != created.ReviewID || notesOut.URL != wantURL || notesOut.Coverage.CoveredHunks != 1 || notesOut.Coverage.TotalHunks != 1 {
		t.Fatalf("unexpected save_review_notes output: %+v", notesOut)
	}

	// 3. Browser posts an inline comment without Bearer token (same-origin).
	commentBody := `{"file_path":"api.go","side":"after","start_line":3,"end_line":3,"body":"Rename Ping to Healthz?"}`
	commentReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+created.ReviewID+"/comments", strings.NewReader(commentBody))
	commentReq.Header.Set("Content-Type", "application/json")
	commentResp, err := http.DefaultClient.Do(commentReq)
	if err != nil {
		t.Fatalf("POST browser comment: %v", err)
	}
	defer func() { _ = commentResp.Body.Close() }()
	if commentResp.StatusCode != http.StatusOK {
		t.Fatalf("browser comment status = %d", commentResp.StatusCode)
	}
	var postedComment store.ReviewComment
	if err := json.NewDecoder(commentResp.Body).Decode(&postedComment); err != nil {
		t.Fatalf("decode browser comment: %v", err)
	}
	if postedComment.Author != store.CommentAuthorHuman || postedComment.CodeSnippet != "func Ping() {}" {
		t.Fatalf("unexpected browser comment: %+v", postedComment)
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
	if len(commentsOut.Threads) != 1 || commentsOut.Threads[0].Root.ID != postedComment.ID {
		t.Fatalf("unexpected threads: %+v", commentsOut.Threads)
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

	// 5. Browser resolves comment, marks file viewed, lists reviews with URL, and approves review.
	resolveReq, _ := http.NewRequestWithContext(ctx, http.MethodPost,
		ts.URL+"/reviews/api/reviews/"+created.ReviewID+"/comments/"+strconv.FormatInt(postedComment.ID, 10)+"/status",
		strings.NewReader(`{"status":"resolved"}`))
	resolveReq.Header.Set("Content-Type", "application/json")
	resolveResp, err := http.DefaultClient.Do(resolveReq)
	if err != nil {
		t.Fatalf("resolve comment: %v", err)
	}
	_ = resolveResp.Body.Close()
	if resolveResp.StatusCode != http.StatusOK {
		t.Fatalf("resolve status = %d", resolveResp.StatusCode)
	}

	viewedReq, _ := http.NewRequestWithContext(ctx, http.MethodPost,
		ts.URL+"/reviews/api/reviews/"+created.ReviewID+"/files/"+strconv.FormatInt(created.Files[0].ID, 10)+"/viewed",
		strings.NewReader(`{"viewed":true}`))
	viewedReq.Header.Set("Content-Type", "application/json")
	viewedResp, err := http.DefaultClient.Do(viewedReq)
	if err != nil {
		t.Fatalf("set viewed: %v", err)
	}
	_ = viewedResp.Body.Close()
	if viewedResp.StatusCode != http.StatusOK {
		t.Fatalf("viewed status = %d", viewedResp.StatusCode)
	}

	listReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/reviews/api/reviews", http.NoBody)
	listResp, err := http.DefaultClient.Do(listReq)
	if err != nil {
		t.Fatalf("GET browser list reviews: %v", err)
	}
	var listOut struct {
		Reviews []server.ReviewSummaryResponse `json:"reviews"`
	}
	err = json.NewDecoder(listResp.Body).Decode(&listOut)
	_ = listResp.Body.Close()
	if err != nil || len(listOut.Reviews) != 1 || listOut.Reviews[0].URL != wantURL {
		t.Fatalf("unexpected browser list: %+v, err=%v", listOut, err)
	}

	statusReq, _ := http.NewRequestWithContext(ctx, http.MethodPost,
		ts.URL+"/reviews/api/reviews/"+created.ReviewID+"/status",
		strings.NewReader(`{"status":"approved","expected_revision":1}`))
	statusReq.Header.Set("Content-Type", "application/json")
	statusResp, err := http.DefaultClient.Do(statusReq)
	if err != nil {
		t.Fatalf("update status: %v", err)
	}
	_ = statusResp.Body.Close()
	if statusResp.StatusCode != http.StatusOK {
		t.Fatalf("update status code = %d", statusResp.StatusCode)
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
	var getOut server.MCPGetReviewResponse
	if err := json.Unmarshal(rawGet, &getOut); err != nil {
		t.Fatalf("decode MCP get_review: %v", err)
	}
	if getOut.URL != wantURL || len(getOut.Files) != 1 || len(getOut.Files[0].Hunks) != 1 || len(getOut.WhyNotes) != 1 || len(getOut.WhyNotes[0].References) != 1 || getOut.WhyNotes[0].References[0].Symbol != "EngineSettings" {
		t.Fatalf("unexpected MCP get_review output: %+v", getOut)
	}
	if getOut.Revision.Diagram == nil || len(getOut.Revision.Diagram.Nodes) != 2 || len(getOut.Revision.Diagram.Nodes[0].References) != 1 || getOut.Revision.Diagram.Nodes[0].References[0].Symbol != "EngineSettings" {
		t.Fatalf("expected structured diagram in MCP get_review output, got %+v", getOut.Revision.Diagram)
	}
	browserReq, err := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/reviews/api/reviews/"+created.ReviewID, http.NoBody)
	if err != nil {
		t.Fatalf("NewRequestWithContext browser review detail: %v", err)
	}
	browserResp, err := http.DefaultClient.Do(browserReq)
	if err != nil {
		t.Fatalf("GET browser review detail failed: %v", err)
	}
	defer func() { _ = browserResp.Body.Close() }()
	if browserResp.StatusCode != http.StatusOK {
		t.Fatalf("GET browser review detail status = %d", browserResp.StatusCode)
	}
	var browserDetail server.ReviewDetailResponse
	if err := json.NewDecoder(browserResp.Body).Decode(&browserDetail); err != nil {
		t.Fatalf("decode browser review detail: %v", err)
	}
	if len(browserDetail.WhyNotes) != 1 || len(browserDetail.WhyNotes[0].References) != 1 || browserDetail.WhyNotes[0].References[0].FilePath != "config/engine.go" {
		t.Fatalf("expected persisted WHY reference in browser detail, got %+v", browserDetail.WhyNotes)
	}
	if browserDetail.Revision.Diagram == nil || len(browserDetail.Revision.Diagram.Groups) != 1 || len(browserDetail.Revision.Diagram.Nodes) != 2 {
		t.Fatalf("expected structured diagram in browser detail, got %+v", browserDetail.Revision.Diagram)
	}
}

func TestReviewURLHeaderFallback(t *testing.T) {
	s := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     s,
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		Version:   "test",
	})
	h := srv.Handler()
	ctx := t.Context()

	body, _ := json.Marshal(server.CreateReviewRequest{
		Project: "krakozhia",
		Title:   "header url fallback",
		Files:   []store.ReviewFileInput{{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "package a\n"}},
	})
	req := httptest.NewRequest(http.MethodPost, "/api/v1/reviews", bytes.NewReader(body))
	req.Header.Set("Authorization", "Bearer secret-token-123")
	req.Header.Set("Content-Type", "application/json")
	req.Host = "kb.internal:8443"
	req.Header.Set("X-Forwarded-Proto", "https, http")
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("status = %d (%s)", rec.Code, rec.Body.String())
	}
	var created server.CreateReviewResponse
	if err := json.NewDecoder(rec.Body).Decode(&created); err != nil {
		t.Fatalf("decode: %v", err)
	}
	if created.URL != "https://kb.internal:8443/reviews/"+created.ReviewID {
		t.Fatalf("URL = %q, want https://kb.internal:8443/reviews/%s", created.URL, created.ReviewID)
	}

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "hdr-client", Version: "1.0"}, nil)
	ts := httptest.NewServer(h)
	t.Cleanup(ts.Close)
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
	var out server.MCPGetReviewResponse
	raw, _ := json.Marshal(res.StructuredContent)
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatalf("unmarshal: %v", err)
	}
	if out.URL != ts.URL+"/reviews/"+created.ReviewID {
		t.Fatalf("MCP URL = %q, want %s/reviews/%s", out.URL, ts.URL, created.ReviewID)
	}
}

func TestReviewSPARoutes(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		Version:   "test",
	})
	h := srv.Handler()

	// Probe /reviews so the test adapts cleanly both before and after Vite assets are built.
	indexReq := httptest.NewRequest(http.MethodGet, "/reviews", http.NoBody)
	indexRec := httptest.NewRecorder()
	h.ServeHTTP(indexRec, indexReq)
	var builtAssetPath string
	switch indexRec.Code {
	case http.StatusOK:
		assetMatch := regexp.MustCompile(`src="(/assets/[^"]+)"`).FindStringSubmatch(indexRec.Body.String())
		if len(assetMatch) != 2 {
			t.Fatalf("expected built script asset in /reviews HTML, got %q", indexRec.Body.String())
		}
		builtAssetPath = assetMatch[1]
	case http.StatusServiceUnavailable:
		// Plain `go test ./...` passes on clean checkouts where Vite build has not populated web/dist.
	default:
		t.Fatalf("GET /reviews status = %d (%s)", indexRec.Code, indexRec.Body.String())
	}

	wantDetailCT := "text/plain"
	if indexRec.Code == http.StatusOK {
		wantDetailCT = "text/html"
	}

	tests := []struct {
		name         string
		method       string
		target       string
		origin       string
		wantStatus   int
		wantCTPrefix string
		wantCache    string
		wantContains string
	}{
		{
			name:         "review detail matches spa route polarity",
			method:       http.MethodGet,
			target:       "/reviews/rev_abc123",
			wantStatus:   indexRec.Code,
			wantCTPrefix: wantDetailCT,
		},
		{
			name:       "missing asset returns 404 instead of html",
			method:     http.MethodGet,
			target:     "/assets/nonexistent.js",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "dotfile returns 404",
			method:     http.MethodGet,
			target:     "/reviews/.gitkeep",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "unknown browser api route returns 404",
			method:     http.MethodGet,
			target:     "/reviews/api/nonexistent",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "browser api route retains cross-origin guard",
			method:     http.MethodPost,
			target:     "/reviews/api/reviews/rev_abc123/status",
			origin:     "https://evil.example",
			wantStatus: http.StatusForbidden,
		},
	}
	if builtAssetPath != "" {
		tests = append(tests, struct {
			name         string
			method       string
			target       string
			origin       string
			wantStatus   int
			wantCTPrefix string
			wantCache    string
			wantContains string
		}{
			name:         "built asset served with immutable caching",
			method:       http.MethodGet,
			target:       builtAssetPath,
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/javascript",
			wantCache:    "immutable",
		})
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			req := httptest.NewRequest(tc.method, tc.target, http.NoBody)
			if tc.origin != "" {
				req.Header.Set("Origin", tc.origin)
				req.Host = "127.0.0.1:8080"
			}
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)

			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%q)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantCTPrefix != "" {
				gotCT := rec.Header().Get("Content-Type")
				if !strings.Contains(strings.ToLower(gotCT), tc.wantCTPrefix) {
					t.Fatalf("Content-Type = %q, want %q", gotCT, tc.wantCTPrefix)
				}
			}
			if tc.wantCache != "" {
				gotCC := rec.Header().Get("Cache-Control")
				if !strings.Contains(gotCC, tc.wantCache) {
					t.Fatalf("Cache-Control = %q, want %q", gotCC, tc.wantCache)
				}
			}
			if tc.wantContains != "" && !strings.Contains(rec.Body.String(), tc.wantContains) {
				t.Fatalf("body = %q, want substring %q", rec.Body.String(), tc.wantContains)
			}
		})
	}
}

func TestReviewsSSEAuthAndBadParams(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		Version:   "test",
	})
	h := srv.Handler()

	tests := []struct {
		name       string
		target     string
		token      string
		wantStatus int
	}{
		{
			name:       "agent sse requires bearer token",
			target:     "/api/v1/reviews/rev_x/events",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "agent sse rejects negative after_comment",
			target:     "/api/v1/reviews/rev_x/events?after_comment=-1",
			token:      "secret-token-123",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "agent sse rejects non-numeric after_comment",
			target:     "/api/v1/reviews/rev_x/events?after_comment=abc",
			token:      "secret-token-123",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "agent sse rejects whitespace review id",
			target:     "/api/v1/reviews/%20/events",
			token:      "secret-token-123",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "agent sse rejects invalid ignore_approved",
			target:     "/api/v1/reviews/rev_x/events?ignore_approved=nope",
			token:      "secret-token-123",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "agent sse accepts valid ignore_approved and reaches nil store check",
			target:     "/api/v1/reviews/rev_x/events?ignore_approved=1",
			token:      "secret-token-123",
			wantStatus: http.StatusServiceUnavailable,
		},
		{
			name:       "browser sse rejects whitespace review id",
			target:     "/reviews/api/reviews/%20/events",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "browser sse returns 503 when store is nil",
			target:     "/reviews/api/reviews/rev_x/events",
			wantStatus: http.StatusServiceUnavailable,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(http.MethodGet, tc.target, http.NoBody)
			if tc.token != "" {
				req.Header.Set("Authorization", "Bearer "+tc.token)
			}
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%q)", rec.Code, tc.wantStatus, rec.Body.String())
			}
		})
	}
}

func openSSEStream(t *testing.T, ctx context.Context, url, token string) <-chan server.ReviewEvent {
	t.Helper()
	ch, _ := openSSEStreamWithHeader(t, ctx, url, token)
	return ch
}

func openSSEStreamWithHeader(t *testing.T, ctx context.Context, url, token string) (<-chan server.ReviewEvent, http.Header) {
	t.Helper()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, http.NoBody)
	if err != nil {
		t.Fatalf("build SSE req: %v", err)
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	resp, err := http.DefaultClient.Do(req) //nolint:bodyclose // closed on non-200 status below or by the reader goroutine when ctx cancels.
	if err != nil {
		t.Fatalf("GET SSE %s: %v", url, err)
	}
	if resp.StatusCode != http.StatusOK {
		_ = resp.Body.Close()
		t.Fatalf("SSE %s status = %d", url, resp.StatusCode)
	}

	ch := make(chan server.ReviewEvent, 16)
	go func() {
		defer close(ch)
		defer func() { _ = resp.Body.Close() }()
		scanner := bufio.NewScanner(resp.Body)
		scanner.Buffer(make([]byte, 0, 64<<10), 1<<20)
		var dataLines []string
		for scanner.Scan() {
			line := strings.TrimRight(scanner.Text(), "\r")
			if line == "" {
				if len(dataLines) > 0 {
					var ev server.ReviewEvent
					if json.Unmarshal([]byte(strings.Join(dataLines, "\n")), &ev) == nil {
						ch <- ev
					}
					dataLines = nil
				}
				continue
			}
			if val, ok := strings.CutPrefix(line, "data:"); ok {
				dataLines = append(dataLines, strings.TrimSpace(val))
			}
		}
	}()
	return ch, resp.Header
}

func waitSSEEvent(t *testing.T, ch <-chan server.ReviewEvent, pred func(server.ReviewEvent) bool, desc string) server.ReviewEvent {
	t.Helper()
	deadline := time.After(4 * time.Second)
	for {
		select {
		case ev, ok := <-ch:
			if !ok {
				t.Fatalf("SSE channel closed before receiving %s", desc)
			}
			if pred(ev) {
				return ev
			}
		case <-deadline:
			t.Fatalf("timed out waiting for SSE event: %s", desc)
		}
	}
}

func TestServerReviewsLiveSSE(t *testing.T) {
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

	// Missing reviews return 404 on both SSE streams.
	missingTests := []struct {
		name  string
		url   string
		token string
	}{
		{name: "agent_missing_review", url: ts.URL + "/api/v1/reviews/rev_missing/events", token: "secret-token-123"},
		{name: "browser_missing_review", url: ts.URL + "/reviews/api/reviews/rev_missing/events"},
	}
	for _, tc := range missingTests {
		t.Run(tc.name, func(t *testing.T) {
			req, _ := http.NewRequestWithContext(ctx, http.MethodGet, tc.url, http.NoBody)
			if tc.token != "" {
				req.Header.Set("Authorization", "Bearer "+tc.token)
			}
			resp, err := http.DefaultClient.Do(req)
			if err != nil {
				t.Fatalf("missing SSE request: %v", err)
			}
			_ = resp.Body.Close()
			if resp.StatusCode != http.StatusNotFound {
				t.Fatalf("%s status = %d, want 404", tc.url, resp.StatusCode)
			}
		})
	}

	// Create a review and publish Rev 1.
	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Live SSE test",
		Branch:  "feat/sse",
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

	// Post c1 before any agent connects -> replay with after_comment=0 catches it.
	c1Payload, _ := json.Marshal(server.BrowserCreateCommentRequest{
		Revision:  1,
		FilePath:  "main.go",
		Side:      store.SideAfter,
		StartLine: 3,
		EndLine:   3,
		Body:      "First question before watch",
	})
	reqC1, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/comments", bytes.NewReader(c1Payload))
	reqC1.Header.Set("Content-Type", "application/json")
	reqC1.Header.Set("Origin", ts.URL)
	respC1, err := http.DefaultClient.Do(reqC1)
	if err != nil || respC1.StatusCode != http.StatusOK {
		t.Fatalf("post c1 failed: status=%v err=%v", respC1, err)
	}
	var c1 store.ReviewComment
	_ = json.NewDecoder(respC1.Body).Decode(&c1)
	_ = respC1.Body.Close()

	replayCtx, cancelReplay := context.WithCancel(ctx)
	replayCh := openSSEStream(t, replayCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?after_comment=0", "secret-token-123")
	replayed := waitSSEEvent(t, replayCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "comment.created" && ev.Comment != nil && ev.Comment.ID == c1.ID
	}, "replayed c1 comment")
	cancelReplay()
	if replayed.AfterComment != c1.ID {
		t.Fatalf("replayed AfterComment = %d, want %d", replayed.AfterComment, c1.ID)
	}

	// Open browser stream, then agent stream with after_comment=c1.ID.
	browserCtx, cancelBrowser := context.WithCancel(ctx)
	defer cancelBrowser()
	browserCh := openSSEStream(t, browserCtx, ts.URL+"/reviews/api/reviews/"+rev.ID+"/events", "")
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == server.AgentStatusOffline
	}, "initial browser offline presence")

	agentCtx, cancelAgent := context.WithCancel(ctx)
	agentCh := openSSEStream(t, agentCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?after_comment="+strconv.FormatInt(c1.ID, 10), "secret-token-123")
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == server.AgentStatusListening
	}, "browser listening presence")

	// Human posts c2 -> agent wakes with comment.created, browser sees comment.created.
	c2Payload, _ := json.Marshal(server.BrowserCreateCommentRequest{
		Revision:  1,
		FilePath:  "main.go",
		Side:      store.SideAfter,
		StartLine: 1,
		EndLine:   1,
		Body:      "Live question while watching",
	})
	reqC2, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/comments", bytes.NewReader(c2Payload))
	reqC2.Header.Set("Content-Type", "application/json")
	reqC2.Header.Set("Origin", ts.URL)
	respC2, err := http.DefaultClient.Do(reqC2)
	if err != nil || respC2.StatusCode != http.StatusOK {
		t.Fatalf("post c2 failed: status=%v err=%v", respC2, err)
	}
	var c2 store.ReviewComment
	_ = json.NewDecoder(respC2.Body).Decode(&c2)
	_ = respC2.Body.Close()

	agentWake := waitSSEEvent(t, agentCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "comment.created" && ev.Comment != nil && ev.Comment.ID == c2.ID
	}, "agent live c2 wakeup")
	if agentWake.AfterComment != c2.ID {
		t.Fatalf("agentWake.AfterComment = %d, want %d", agentWake.AfterComment, c2.ID)
	}
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "comment.created" && ev.Comment != nil && ev.Comment.ID == c2.ID
	}, "browser live c2 event")

	// Agent exits watch (simulating CLI watch exit) -> browser switches to replying grace state on c2.ID.
	cancelAgent()
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == server.AgentStatusReplying && ev.ReplyingCommentID == c2.ID
	}, "browser replying presence after watch exit")

	// Agent replies via MCP with an inline code reference -> browser sees live comment.replied and clears replying_comment_id.
	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "sse-agent", Version: "1.0"}, nil)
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
	repliedEv := waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "comment.replied" && ev.Comment != nil && ev.Comment.Author == store.CommentAuthorAgent
	}, "browser live agent reply")
	if len(repliedEv.Comment.References) != 1 || repliedEv.Comment.References[0].Symbol != "PoolSettings" {
		t.Fatalf("expected live SSE reference on agent reply, got %+v", repliedEv.Comment.References)
	}
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == server.AgentStatusReplying && ev.ReplyingCommentID == 0
	}, "browser clears replying_comment_id after agent reply")

	// Browser detail GET returns persisted reply references cleanly.
	detailReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/reviews/api/reviews/"+rev.ID, http.NoBody)
	detailResp, err := http.DefaultClient.Do(detailReq)
	if err != nil || detailResp.StatusCode != http.StatusOK {
		t.Fatalf("GET browser review detail failed: err=%v resp=%v", err, detailResp)
	}
	var detailOut server.ReviewDetailResponse
	if err := json.NewDecoder(detailResp.Body).Decode(&detailOut); err != nil {
		t.Fatalf("decode detail: %v", err)
	}
	_ = detailResp.Body.Close()
	if len(detailOut.Comments) != 2 || len(detailOut.Comments[1].Replies) != 1 || len(detailOut.Comments[1].Replies[0].References) != 1 {
		t.Fatalf("expected persisted reference in browser review detail, got %+v", detailOut.Comments)
	}

	// Agent reconnects after c2; human requests changes -> live review.status preserves next_after_comment = c2.ID.
	agentCtx2, cancelAgent2 := context.WithCancel(ctx)
	agentCh2 := openSSEStream(t, agentCtx2, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?after_comment="+strconv.FormatInt(c2.ID, 10), "secret-token-123")
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == server.AgentStatusListening
	}, "browser listening presence on second watch")

	crPayload, _ := json.Marshal(server.BrowserReviewStatusRequest{Status: store.ReviewStatusChangesRequested})
	reqCR, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/status", bytes.NewReader(crPayload))
	reqCR.Header.Set("Content-Type", "application/json")
	reqCR.Header.Set("Origin", ts.URL)
	respCR, err := http.DefaultClient.Do(reqCR)
	if err != nil || respCR.StatusCode != http.StatusOK {
		t.Fatalf("changes_requested status failed: err=%v resp=%v", err, respCR)
	}
	_ = respCR.Body.Close()

	crWake := waitSSEEvent(t, agentCh2, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusChangesRequested
	}, "agent changes_requested wakeup")
	if crWake.AfterComment != c2.ID {
		t.Fatalf("crWake.AfterComment = %d, want %d", crWake.AfterComment, c2.ID)
	}
	cancelAgent2()

	// Agent pushes Rev 2 and saves notes -> browser receives revision.created then revision.ready.
	rev2Payload, _ := json.Marshal(server.CreateReviewRequest{
		Project: "krakozhia",
		Title:   "Live SSE test rev 2",
		Branch:  "feat/sse",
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
	})
	reqRev2, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/v1/reviews/"+rev.ID+"/revisions", bytes.NewReader(rev2Payload))
	reqRev2.Header.Set("Authorization", "Bearer secret-token-123")
	reqRev2.Header.Set("Content-Type", "application/json")
	respRev2, err := http.DefaultClient.Do(reqRev2)
	if err != nil || respRev2.StatusCode != http.StatusOK {
		t.Fatalf("push rev 2 failed: err=%v resp=%v", err, respRev2)
	}
	_ = respRev2.Body.Close()

	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "revision.created" && ev.Revision == 2
	}, "browser revision.created event")

	notesRev2Res, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: server.SaveReviewNotesRequest{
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
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "revision.ready" && ev.Revision == 2
	}, "browser revision.ready event")

	// Human approves review -> new watcher connecting after c2 immediately receives review.status=approved.
	statusPayload, _ := json.Marshal(server.BrowserReviewStatusRequest{
		Status:           store.ReviewStatusApproved,
		ExpectedRevision: 2,
	})
	reqSt, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/status", bytes.NewReader(statusPayload))
	reqSt.Header.Set("Content-Type", "application/json")
	reqSt.Header.Set("Origin", ts.URL)
	respSt, err := http.DefaultClient.Do(reqSt)
	if err != nil || respSt.StatusCode != http.StatusOK {
		t.Fatalf("approve status failed: err=%v resp=%v", err, respSt)
	}
	_ = respSt.Body.Close()

	doneCtx, cancelDone := context.WithCancel(ctx)
	defer cancelDone()
	doneCh := openSSEStream(t, doneCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?after_comment="+strconv.FormatInt(c2.ID, 10), "secret-token-123")
	waitSSEEvent(t, doneCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "terminal approved status on watch reconnect")
	cancelDone()
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus != server.AgentStatusListening
	}, "browser leaves listening after approved reconnect closes")

	// Watching approved review with ignore_approved=1 stays open, skips approved events, and wakes on c3.
	postApproveCtx, cancelPostApprove := context.WithCancel(ctx)
	defer cancelPostApprove()
	postApproveCh := openSSEStream(t, postApproveCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?after_comment="+strconv.FormatInt(c2.ID, 10)+"&ignore_approved=1", "secret-token-123")
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == server.AgentStatusListening
	}, "browser listening while ignore_approved watches approved review")

	reApproveReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/status", bytes.NewReader(statusPayload))
	reApproveReq.Header.Set("Content-Type", "application/json")
	reApproveReq.Header.Set("Origin", ts.URL)
	reApproveResp, err := http.DefaultClient.Do(reApproveReq)
	if err != nil || reApproveResp.StatusCode != http.StatusOK {
		t.Fatalf("re-approve status failed: err=%v resp=%v", err, reApproveResp)
	}
	_ = reApproveResp.Body.Close()

	c3Payload, _ := json.Marshal(server.BrowserCreateCommentRequest{
		Revision:  2,
		FilePath:  "main.go",
		Side:      store.SideAfter,
		StartLine: 1,
		EndLine:   1,
		Body:      "Post-approval follow-up",
	})
	reqC3, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/comments", bytes.NewReader(c3Payload))
	reqC3.Header.Set("Content-Type", "application/json")
	reqC3.Header.Set("Origin", ts.URL)
	respC3, err := http.DefaultClient.Do(reqC3)
	if err != nil || respC3.StatusCode != http.StatusOK {
		t.Fatalf("post c3 failed: status=%v err=%v", respC3, err)
	}
	var c3 store.ReviewComment
	_ = json.NewDecoder(respC3.Body).Decode(&c3)
	_ = respC3.Body.Close()

	select {
	case ev, ok := <-postApproveCh:
		if !ok {
			t.Fatal("postApproveCh closed unexpectedly before c3")
		}
		if ev.Event != "comment.created" || ev.Comment == nil || ev.Comment.ID != c3.ID || ev.Comment.Body != "Post-approval follow-up" || ev.AfterComment != c3.ID {
			t.Fatalf("first event after ignore_approved connect = %+v, want c3 (%d)", ev, c3.ID)
		}
	case <-time.After(4 * time.Second):
		t.Fatal("timed out waiting for post-approval c3 event")
	}
	cancelPostApprove()
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus != server.AgentStatusListening
	}, "browser leaves listening after postApproveCh closes")

	// Archiving review still wakes live ignore_approved watcher and remains terminal on reconnect.
	archLiveCtx, cancelArchLive := context.WithCancel(ctx)
	defer cancelArchLive()
	archLiveCh := openSSEStream(t, archLiveCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?after_comment="+strconv.FormatInt(c3.ID, 10)+"&ignore_approved=1", "secret-token-123")
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == server.AgentStatusListening
	}, "browser listening before archive status")

	archPayload, _ := json.Marshal(server.BrowserReviewStatusRequest{Status: store.ReviewStatusArchived})
	archReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/status", bytes.NewReader(archPayload))
	archReq.Header.Set("Content-Type", "application/json")
	archReq.Header.Set("Origin", ts.URL)
	archResp, err := http.DefaultClient.Do(archReq)
	if err != nil || archResp.StatusCode != http.StatusOK {
		t.Fatalf("archive status failed: err=%v resp=%v", err, archResp)
	}
	_ = archResp.Body.Close()

	archEv := waitSSEEvent(t, archLiveCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusArchived
	}, "live archived event with ignore_approved=1")
	if archEv.AfterComment != c3.ID {
		t.Fatalf("archEv.AfterComment = %d, want %d", archEv.AfterComment, c3.ID)
	}
	cancelArchLive()

	archReconnectCtx, cancelArchReconnect := context.WithCancel(ctx)
	defer cancelArchReconnect()
	archReconnectCh := openSSEStream(t, archReconnectCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?after_comment="+strconv.FormatInt(c3.ID, 10)+"&ignore_approved=1", "secret-token-123")
	waitSSEEvent(t, archReconnectCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusArchived
	}, "terminal archived status on reconnect even with ignore_approved=1")
	cancelArchReconnect()

	// Deleting review notifies open browser stream and closes the stream handler cleanly.
	delReq, _ := http.NewRequestWithContext(ctx, http.MethodDelete, ts.URL+"/api/v1/reviews/"+rev.ID, http.NoBody)
	delReq.Header.Set("Authorization", "Bearer secret-token-123")
	delResp, err := http.DefaultClient.Do(delReq)
	if err != nil || delResp.StatusCode != http.StatusOK {
		t.Fatalf("delete review failed: err=%v resp=%v", err, delResp)
	}
	_ = delResp.Body.Close()

	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.deleted"
	}, "browser review.deleted event")
	select {
	case _, ok := <-browserCh:
		if ok {
			t.Fatal("expected browser SSE channel to close after review.deleted")
		}
	case <-time.After(4 * time.Second):
		t.Fatal("timed out waiting for browser SSE channel close after review.deleted")
	}

	// srv.Close closes active open SSE streams promptly so http.Server.Shutdown does not block.
	revClose, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Shutdown close SSE test",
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
	closeCh := openSSEStream(t, closeCtx, ts.URL+"/reviews/api/reviews/"+revClose.ID+"/events", "")
	waitSSEEvent(t, closeCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence"
	}, "initial presence before srv.Close")
	srv.Close()
	select {
	case _, ok := <-closeCh:
		if ok {
			t.Fatal("expected SSE channel to close after srv.Close")
		}
	case <-time.After(4 * time.Second):
		t.Fatal("timed out waiting for SSE stream exit after srv.Close")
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

	createPayload, err := json.Marshal(server.CreateReviewRequest{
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
		t.Fatalf("marshal create: %v", err)
	}
	createReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/v1/reviews", bytes.NewReader(gzipBytes(t, createPayload)))
	createReq.Header.Set("Authorization", "Bearer secret-token-123")
	createReq.Header.Set("Content-Type", "application/json")
	createReq.Header.Set("Content-Encoding", "gzip")
	createResp, err := http.DefaultClient.Do(createReq)
	if err != nil || createResp.StatusCode != http.StatusOK {
		t.Fatalf("create review failed: err=%v resp=%v", err, createResp)
	}
	var created server.CreateReviewResponse
	if err := json.NewDecoder(createResp.Body).Decode(&created); err != nil {
		t.Fatalf("decode create response: %v", err)
	}
	_ = createResp.Body.Close()

	rev1Notes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: server.SaveReviewNotesRequest{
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

	// Browser marks both files viewed on Rev 1.
	for _, f := range created.Files {
		vReq, _ := http.NewRequestWithContext(ctx, http.MethodPost,
			ts.URL+"/reviews/api/reviews/"+created.ReviewID+"/files/"+strconv.FormatInt(f.ID, 10)+"/viewed",
			strings.NewReader(`{"viewed":true}`))
		vReq.Header.Set("Content-Type", "application/json")
		vResp, err := http.DefaultClient.Do(vReq)
		if err != nil || vResp.StatusCode != http.StatusOK {
			t.Fatalf("set viewed for %s failed: err=%v resp=%v", f.Path, err, vResp)
		}
		_ = vResp.Body.Close()
	}

	// Push Rev 2: keep.go is unchanged, edit.go changes.
	rev2Payload, err := json.Marshal(server.AddReviewRevisionRequest{
		HeadSHA: "headrev2",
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
	})
	if err != nil {
		t.Fatalf("marshal rev2: %v", err)
	}
	rev2Req, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/v1/reviews/"+created.ReviewID+"/revisions", bytes.NewReader(gzipBytes(t, rev2Payload)))
	rev2Req.Header.Set("Authorization", "Bearer secret-token-123")
	rev2Req.Header.Set("Content-Type", "application/json")
	rev2Req.Header.Set("Content-Encoding", "gzip")
	rev2Resp, err := http.DefaultClient.Do(rev2Req)
	if err != nil || rev2Resp.StatusCode != http.StatusOK {
		t.Fatalf("add rev2 failed: err=%v resp=%v", err, rev2Resp)
	}
	_ = rev2Resp.Body.Close()

	// Rev 2 save_review_notes without step_summary_md must fail.
	missingStepRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_review_notes",
		Arguments: server.SaveReviewNotesRequest{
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
		Arguments: server.SaveReviewNotesRequest{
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

	// Browser GET /reviews/api/reviews/{id} exposes step_summary_md and carried-over viewed flags.
	bReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/reviews/api/reviews/"+created.ReviewID, http.NoBody)
	bResp, err := http.DefaultClient.Do(bReq)
	if err != nil || bResp.StatusCode != http.StatusOK {
		t.Fatalf("GET browser detail failed: err=%v resp=%v", err, bResp)
	}
	var bDetail server.ReviewDetailResponse
	if err := json.NewDecoder(bResp.Body).Decode(&bDetail); err != nil {
		t.Fatalf("decode browser detail: %v", err)
	}
	_ = bResp.Body.Close()

	if bDetail.Revision.StepSummaryMD != "Updated `edit` value from 1 to 2." {
		t.Fatalf("browser Revision.StepSummaryMD = %q", bDetail.Revision.StepSummaryMD)
	}
	if len(bDetail.Revisions) != 2 || bDetail.Revisions[1].StepSummaryMD != "Updated `edit` value from 1 to 2." {
		t.Fatalf("browser Revisions = %+v", bDetail.Revisions)
	}
	viewedByPath := make(map[string]bool, len(bDetail.Files))
	for _, f := range bDetail.Files {
		viewedByPath[f.Path] = f.Viewed
	}
	if !viewedByPath["keep.go"] || viewedByPath["edit.go"] {
		t.Fatalf("browser viewed flags = %+v, want keep.go=true edit.go=false", viewedByPath)
	}

	// MCP get_review also exposes step_summary_md and viewed flags.
	getRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_review",
		Arguments: map[string]any{"review_id": created.ReviewID, "revision": 2},
	})
	if err != nil || getRes.IsError {
		t.Fatalf("get_review rev2 failed: err=%v res=%+v", err, getRes)
	}
	var mcpDetail server.MCPGetReviewResponse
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
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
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
		payload, _ := json.Marshal(server.BrowserReviewStatusRequest{
			Status:           status,
			ExpectedRevision: expectedRev,
		})
		req, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/status", bytes.NewReader(payload))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("Origin", ts.URL)
		resp, err := http.DefaultClient.Do(req)
		if err != nil || resp.StatusCode != http.StatusOK {
			t.Fatalf("POST status %s (rev %d) failed: err=%v resp=%v", status, expectedRev, err, resp)
		}
		_ = resp.Body.Close()
	}

	pushRevision := func(revNum int) server.CreateReviewResponse {
		t.Helper()
		payload, _ := json.Marshal(server.AddReviewRevisionRequest{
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
		req, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/v1/reviews/"+rev.ID+"/revisions", bytes.NewReader(payload))
		req.Header.Set("Authorization", "Bearer secret-token-123")
		req.Header.Set("Content-Type", "application/json")
		resp, err := http.DefaultClient.Do(req)
		if err != nil || resp.StatusCode != http.StatusOK {
			t.Fatalf("POST revision %d failed: err=%v resp=%v", revNum, err, resp)
		}
		defer func() { _ = resp.Body.Close() }()
		var out server.CreateReviewResponse
		if err := json.NewDecoder(resp.Body).Decode(&out); err != nil {
			t.Fatalf("decode revision %d response: %v", revNum, err)
		}
		return out
	}

	// Approve Rev 1, attach browser SSE + agent ignore_approved=1 SSE.
	postDecision(store.ReviewStatusApproved, 1)

	browserCtx, cancelBrowser := context.WithCancel(ctx)
	defer cancelBrowser()
	browserCh := openSSEStream(t, browserCtx, ts.URL+"/reviews/api/reviews/"+rev.ID+"/events", "")
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence"
	}, "browser initial presence")

	agentCtx, cancelAgent := context.WithCancel(ctx)
	defer cancelAgent()
	agentCh := openSSEStream(t, agentCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?ignore_approved=1", "secret-token-123")
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == server.AgentStatusListening
	}, "browser listening presence for agent watch")

	// Re-posting approved on Rev 1 is skipped by ignore_approved=1.
	postDecision(store.ReviewStatusApproved, 1)
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "browser receives duplicate Rev 1 approve")
	select {
	case ev := <-agentCh:
		if ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved {
			t.Fatalf("agent ignore_approved=1 should skip duplicate approve on Rev 1, got %+v", ev)
		}
	case <-time.After(150 * time.Millisecond):
	}

	// Pushing Rev 2 revokes approval -> status becomes open everywhere.
	rev2Resp := pushRevision(2)
	if rev2Resp.Status != store.ReviewStatusOpen {
		t.Fatalf("POST /revisions rev 2 status = %q, want %q", rev2Resp.Status, store.ReviewStatusOpen)
	}
	revCreatedEv := waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "revision.created" && ev.Revision == 2
	}, "browser revision.created for rev 2")
	if revCreatedEv.Status != store.ReviewStatusOpen {
		t.Fatalf("revision.created status = %q, want %q", revCreatedEv.Status, store.ReviewStatusOpen)
	}

	detailReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/reviews/api/reviews/"+rev.ID, http.NoBody)
	detailResp, err := http.DefaultClient.Do(detailReq)
	if err != nil || detailResp.StatusCode != http.StatusOK {
		t.Fatalf("GET browser review failed: err=%v resp=%v", err, detailResp)
	}
	var detailOut server.ReviewDetailResponse
	if err := json.NewDecoder(detailResp.Body).Decode(&detailOut); err != nil {
		t.Fatalf("decode detail: %v", err)
	}
	_ = detailResp.Body.Close()
	if detailOut.Review.Status != store.ReviewStatusOpen {
		t.Fatalf("GET review status after rev 2 = %q, want %q", detailOut.Review.Status, store.ReviewStatusOpen)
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

	// Approving Rev 2 now wakes the still-connected agent SSE stream.
	postDecision(store.ReviewStatusApproved, 2)
	waitSSEEvent(t, agentCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "still-connected agent wakes on Rev 2 approval")
	cancelAgent()

	// Pushing Rev 3 resets to open again; a new stream even with ignore_approved=1 emits X-Review-Status=open and wakes on Rev 3 approval.
	rev3Resp := pushRevision(3)
	if rev3Resp.Status != store.ReviewStatusOpen {
		t.Fatalf("POST /revisions rev 3 status = %q, want %q", rev3Resp.Status, store.ReviewStatusOpen)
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
	reconnCh, reconnHdr := openSSEStreamWithHeader(t, reconnectCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?ignore_approved=1", "secret-token-123")
	if gotHdr := reconnHdr.Get("X-Review-Status"); gotHdr != store.ReviewStatusOpen {
		t.Fatalf("X-Review-Status = %q, want %q", gotHdr, store.ReviewStatusOpen)
	}

	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "presence" && ev.AgentStatus == server.AgentStatusListening
	}, "browser listening presence for Rev 3 reconnect")

	postDecision(store.ReviewStatusApproved, 3)
	waitSSEEvent(t, reconnCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "reconnect ignore_approved=1 stream wakes on Rev 3 approval when initial status is open")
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
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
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
		Title:   "Approve guard HTTP+SSE test",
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

	// Push rev 2 as draft; GET review still displays rev 1 while current_revision is 2.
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
	agentCh := openSSEStream(t, watchCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events", "secret-token-123")

	postStatus := func(reqBody server.BrowserReviewStatusRequest) int {
		t.Helper()
		payload, _ := json.Marshal(reqBody)
		req, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/status", bytes.NewReader(payload))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("Origin", ts.URL)
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatalf("POST status: %v", err)
		}
		_ = resp.Body.Close()
		return resp.StatusCode
	}

	if code := postStatus(server.BrowserReviewStatusRequest{Status: store.ReviewStatusApproved}); code != http.StatusBadRequest {
		t.Fatalf("missing expected_revision code = %d, want 400", code)
	}
	if code := postStatus(server.BrowserReviewStatusRequest{Status: store.ReviewStatusApproved, ExpectedRevision: 1}); code != http.StatusConflict {
		t.Fatalf("stale rev 1 while rev 2 draft code = %d, want 409", code)
	}
	if code := postStatus(server.BrowserReviewStatusRequest{Status: store.ReviewStatusApproved, ExpectedRevision: 2}); code != http.StatusConflict {
		t.Fatalf("draft rev 2 code = %d, want 409", code)
	}

	select {
	case ev := <-agentCh:
		t.Fatalf("expected no SSE event on rejected approvals, got %+v", ev)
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

	if code := postStatus(server.BrowserReviewStatusRequest{Status: store.ReviewStatusApproved, ExpectedRevision: 1}); code != http.StatusConflict {
		t.Fatalf("stale rev 1 after rev 2 ready code = %d, want 409", code)
	}
	if code := postStatus(server.BrowserReviewStatusRequest{Status: store.ReviewStatusApproved, ExpectedRevision: 2}); code != http.StatusOK {
		t.Fatalf("ready rev 2 approve code = %d, want 200", code)
	}
	waitSSEEvent(t, agentCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved
	}, "agent receives approved after rev 2 decision")

	// Archiving an approved review rejects direct approval with 409 until reopened.
	if code := postStatus(server.BrowserReviewStatusRequest{Status: store.ReviewStatusArchived}); code != http.StatusOK {
		t.Fatalf("archive approved review code = %d, want 200", code)
	}
	waitSSEEvent(t, agentCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusArchived
	}, "agent receives archived status")
	if code := postStatus(server.BrowserReviewStatusRequest{Status: store.ReviewStatusApproved, ExpectedRevision: 2}); code != http.StatusConflict {
		t.Fatalf("approve archived review code = %d, want 409", code)
	}
	select {
	case ev := <-agentCh:
		t.Fatalf("expected no SSE event on archived approval rejection, got %+v", ev)
	case <-time.After(150 * time.Millisecond):
	}
	if code := postStatus(server.BrowserReviewStatusRequest{Status: store.ReviewStatusOpen}); code != http.StatusOK {
		t.Fatalf("reopen archived review code = %d, want 200", code)
	}
	waitSSEEvent(t, agentCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusOpen
	}, "agent receives reopened status")
	if code := postStatus(server.BrowserReviewStatusRequest{Status: store.ReviewStatusApproved, ExpectedRevision: 2}); code != http.StatusOK {
		t.Fatalf("approve reopened review code = %d, want 200", code)
	}
	waitSSEEvent(t, agentCh, func(ev server.ReviewEvent) bool {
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
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)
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
	browserCh := openSSEStream(t, watchCtx, ts.URL+"/reviews/api/reviews/"+rev.ID+"/events", "")
	agentCh, agentHdr := openSSEStreamWithHeader(t, watchCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?ignore_approved=1", "secret-token-123")
	if gotRevHdr := agentHdr.Get("X-Review-Revision"); gotRevHdr != "1" {
		t.Fatalf("X-Review-Revision = %q, want \"1\"", gotRevHdr)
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

	postSync := func(path, token string) (int, server.SyncReviewResponse) {
		t.Helper()
		req, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+path, http.NoBody)
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		} else {
			req.Header.Set("Origin", ts.URL)
		}
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatalf("POST %s: %v", path, err)
		}
		var out server.SyncReviewResponse
		if resp.StatusCode == http.StatusOK {
			if err := json.NewDecoder(resp.Body).Decode(&out); err != nil {
				_ = resp.Body.Close()
				t.Fatalf("decode sync response: %v", err)
			}
		}
		_ = resp.Body.Close()
		return resp.StatusCode, out
	}

	status, synced := postSync("/reviews/api/reviews/"+rev.ID+"/sync", "")
	if status != http.StatusOK {
		t.Fatalf("sync status = %d, want 200", status)
	}
	if !synced.Synced || synced.UpToDate || synced.Revision != 2 || synced.Status != store.ReviewStatusOpen || synced.CommitCount != 2 {
		t.Fatalf("unexpected sync response: %+v", synced)
	}
	waitSSEEvent(t, browserCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "revision.ready" && ev.Revision == 2 && ev.Status == store.ReviewStatusOpen
	}, "browser receives revision.ready for synced Rev 2")
	waitSSEEvent(t, agentCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "revision.ready" && ev.Revision == 2 && ev.Status == store.ReviewStatusOpen
	}, "agent receives revision.ready for synced Rev 2")

	// Approving synced Rev 2 must wake the still-connected ignore_approved watcher and a reconnecting watcher scoped to Rev 1.
	approveBody, _ := json.Marshal(server.BrowserReviewStatusRequest{Status: store.ReviewStatusApproved, ExpectedRevision: 2})
	approveReq, _ := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/reviews/api/reviews/"+rev.ID+"/status", bytes.NewReader(approveBody))
	approveReq.Header.Set("Content-Type", "application/json")
	approveReq.Header.Set("Origin", ts.URL)
	approveResp, err := http.DefaultClient.Do(approveReq)
	if err != nil {
		t.Fatalf("approve Rev 2: %v", err)
	}
	_ = approveResp.Body.Close()
	if approveResp.StatusCode != http.StatusOK {
		t.Fatalf("approve Rev 2 status = %d, want 200", approveResp.StatusCode)
	}
	waitSSEEvent(t, agentCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved && ev.Revision == 2
	}, "agent ignore_approved watcher wakes on synced Rev 2 approval")

	reconnCtx, cancelReconn := context.WithCancel(ctx)
	reconnCh := openSSEStream(t, reconnCtx, ts.URL+"/api/v1/reviews/"+rev.ID+"/events?ignore_approved=1&ignore_approved_revision=1", "secret-token-123")
	waitSSEEvent(t, reconnCh, func(ev server.ReviewEvent) bool {
		return ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved && ev.Revision == 2
	}, "reconnecting watcher scoped to Rev 1 wakes on approved Rev 2")
	cancelReconn()

	// 2. Syncing again when remote tip matches returns up_to_date=true without creating a revision.
	syncer.fn = func(_ context.Context, req *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error) {
		return &githubsync.BranchSnapshot{
			RepoFullName: req.RepoFullName,
			BaseSHA:      req.BaseSHA,
			HeadSHA:      req.PrevHeadSHA,
			UpToDate:     true,
		}, nil
	}
	status, noop := postSync("/api/v1/reviews/"+rev.ID+"/sync", "secret-token-123")
	if status != http.StatusOK {
		t.Fatalf("up-to-date sync status = %d, want 200", status)
	}
	if noop.Synced || !noop.UpToDate || noop.Revision != 2 {
		t.Fatalf("unexpected up-to-date response: %+v", noop)
	}

	// 3. BranchSyncError maps cleanly to its HTTP status code.
	syncer.fn = func(_ context.Context, _ *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error) {
		return nil, &githubsync.BranchSyncError{StatusCode: http.StatusNotFound, Message: "branch missing on GitHub"}
	}
	status, _ = postSync("/reviews/api/reviews/"+rev.ID+"/sync", "")
	if status != http.StatusNotFound {
		t.Fatalf("missing branch status = %d, want 404", status)
	}

	// 4. Archived review rejects sync with 409 before hitting GitHub.
	if _, err := s.UpdateReviewStatus(ctx, rev.ID, store.ReviewStatusArchived, 0); err != nil {
		t.Fatalf("archive review: %v", err)
	}
	callsBeforeArchive := syncer.calls
	status, _ = postSync("/reviews/api/reviews/"+rev.ID+"/sync", "")
	if status != http.StatusConflict {
		t.Fatalf("archived sync status = %d, want 409", status)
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
	status, draftSynced := postSync("/reviews/api/reviews/"+draftRev.ID+"/sync", "")
	if status != http.StatusOK || !draftSynced.Synced || draftSynced.Revision != 2 || draftSynced.Status != store.ReviewStatusOpen {
		t.Fatalf("unexpected draft sync result: status=%d body=%+v", status, draftSynced)
	}
	cancelWatch()
}
