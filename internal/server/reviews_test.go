package server_test

import (
	"bytes"
	"compress/gzip"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"regexp"
	"strconv"
	"strings"
	"testing"

	"github.com/modelcontextprotocol/go-sdk/mcp"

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
			WhyNotes: []store.ReviewWhyNoteInput{
				{FilePath: "api.go", Side: store.SideAfter, StartLine: 3, EndLine: 3, Category: "api", BodyMD: "Expose Ping helper."},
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

	listReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/reviews/api/reviews", nil)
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
		strings.NewReader(`{"status":"approved"}`))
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
	metricsReq, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/metrics", nil)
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
	if getOut.URL != wantURL || len(getOut.Files) != 1 || len(getOut.Files[0].Hunks) != 1 {
		t.Fatalf("unexpected MCP get_review output: %+v", getOut)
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
	indexReq := httptest.NewRequest(http.MethodGet, "/reviews", nil)
	indexRec := httptest.NewRecorder()
	h.ServeHTTP(indexRec, indexReq)
	var builtAssetPath string
	switch indexRec.Code {
	case http.StatusOK:
		assetMatch := regexp.MustCompile(`src="(/reviews/assets/[^"]+)"`).FindStringSubmatch(indexRec.Body.String())
		if len(assetMatch) != 2 {
			t.Fatalf("expected built script asset in /reviews HTML, got %q", indexRec.Body.String())
		}
		builtAssetPath = assetMatch[1]
	case http.StatusServiceUnavailable:
		// Plain `go test ./...` passes on clean checkouts where Vite build has not populated web/dist.
	default:
		t.Fatalf("GET /reviews status = %d (%s)", indexRec.Code, indexRec.Body.String())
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
			wantCTPrefix: "text/html",
		},
		{
			name:       "missing asset returns 404 instead of html",
			method:     http.MethodGet,
			target:     "/reviews/assets/nonexistent.js",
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

			req := httptest.NewRequest(tc.method, tc.target, nil)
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
