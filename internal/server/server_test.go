package server_test

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"hash/fnv"
	"io"
	"log/slog"
	"math"
	"net/http"
	"net/http/httptest"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/inference"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type fakeInference struct {
	healthErr      error
	embedErr       error
	embedFn        func(text string) []float32
	chatJSONErr    error
	chatJSONFn     func(systemPrompt, userPrompt string, maxTokens int) (string, error)
	rerankErr      error
	rerankCalls    int
	lastRerankDocs []string
	rerankFn       func(query string, docs []string) ([]inference.RerankResult, error)
}

func (f *fakeInference) Health(context.Context) error { return f.healthErr }

func (f *fakeInference) EmbedQuery(_ context.Context, text string) ([]float32, error) {
	if f.embedErr != nil {
		return nil, f.embedErr
	}
	return f.vecFor(text), nil
}

func (f *fakeInference) EmbedDocument(_ context.Context, text string) ([]float32, error) {
	if f.embedErr != nil {
		return nil, f.embedErr
	}
	return f.vecFor(text), nil
}

func (f *fakeInference) EmbedDocuments(ctx context.Context, texts []string) ([][]float32, error) {
	out := make([][]float32, len(texts))
	for i, text := range texts {
		vec, err := f.EmbedDocument(ctx, text)
		if err != nil {
			return nil, err
		}
		out[i] = vec
	}
	return out, nil
}

func (f *fakeInference) ChatJSON(_ context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error) {
	if f.chatJSONErr != nil {
		return "", f.chatJSONErr
	}
	if f.chatJSONFn != nil {
		return f.chatJSONFn(systemPrompt, userPrompt, maxTokens)
	}
	return `{}`, nil
}

func (f *fakeInference) Rerank(_ context.Context, query string, docs []string) ([]inference.RerankResult, error) {
	f.rerankCalls++
	f.lastRerankDocs = slices.Clone(docs)
	if f.rerankErr != nil {
		return nil, f.rerankErr
	}
	if f.rerankFn != nil {
		return f.rerankFn(query, docs)
	}
	out := make([]inference.RerankResult, 0, len(docs))
	for i := len(docs) - 1; i >= 0; i-- {
		out = append(out, inference.RerankResult{Index: i, Score: float64(i + 1)})
	}
	return out, nil
}

func (f *fakeInference) vecFor(text string) []float32 {
	if f.embedFn != nil {
		return f.embedFn(text)
	}
	v := make([]float32, 1024)
	lower := strings.ToLower(text)
	if strings.Contains(lower, "pgvector") {
		v[0] = 1.0
		return v
	}
	var normSq float64
	for tok := range strings.FieldsSeq(lower) {
		h := fnv.New32a()
		_, _ = h.Write([]byte(tok))
		idx := 1 + int(h.Sum32()%1023)
		v[idx] += 1.0
	}
	for _, x := range v {
		normSq += float64(x) * float64(x)
	}
	if normSq == 0 {
		v[1] = 1.0
		return v
	}
	inv := float32(1.0 / math.Sqrt(normSq))
	for i := range v {
		v[i] *= inv
	}
	return v
}

type bearerTransport struct {
	base  http.RoundTripper
	token string
}

func (b bearerTransport) RoundTrip(r *http.Request) (*http.Response, error) {
	cloned := r.Clone(r.Context())
	cloned.Header.Set("Authorization", "Bearer "+b.token)
	rt := b.base
	if rt == nil {
		rt = http.DefaultTransport
	}
	return rt.RoundTrip(cloned)
}

func openServerTestStore(t *testing.T) *store.Store {
	t.Helper()
	dsn := os.Getenv("KRAKOZHIA_TEST_DSN")
	if dsn == "" {
		t.Skip("KRAKOZHIA_TEST_DSN is not set")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	var raw [6]byte
	if _, err := rand.Read(raw[:]); err != nil {
		t.Fatalf("rand: %v", err)
	}
	schema := "krakozhia_srv_" + hex.EncodeToString(raw[:])

	adminStore, err := store.Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		adminStore.Close()
		t.Fatalf("create schema: %v", err)
	}
	t.Cleanup(func() {
		cleanCtx, cleanCancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cleanCancel()
		_ = adminStore.Exec(cleanCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
	})

	s, err := store.OpenWithSearchPath(ctx, dsn, schema+",public")
	if err != nil {
		t.Fatalf("OpenWithSearchPath: %v", err)
	}
	t.Cleanup(s.Close)

	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	return s
}

var expectedMCPTools = []string{
	"challenge_review_finding",
	"compare_benchmarks",
	"delete_resource",
	"find_related",
	"get_document",
	"get_global_instructions",
	"get_learnings",
	"get_note",
	"get_project_brief",
	"get_resources",
	"get_review",
	"get_review_comments",
	"get_review_findings",
	"get_tutorial",
	"get_tutorial_comments",
	"list_documents",
	"mark_findings_fixed",
	"query_benchmarks",
	"record_benchmark",
	"reply_review_comment",
	"reply_tutorial_comment",
	"save_document",
	"save_learning",
	"save_note",
	"save_resource",
	"save_review_notes",
	"save_tutorial_notes",
	"search_knowledge",
	"triage_review_findings",
	"update_tutorial_status",
}

func TestBearerAuth(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		Version:   "test",
	})
	h := srv.Handler()

	cases := []struct {
		name       string
		method     string
		path       string
		authHeader string
		wantStatus int
	}{
		{
			name:       "healthz requires no auth",
			method:     http.MethodGet,
			path:       "/healthz",
			wantStatus: http.StatusServiceUnavailable, // store is nil, proves auth did not block
		},
		{
			name:       "missing authorization header rejected",
			method:     http.MethodGet,
			path:       "/api/v1/documents",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "wrong token rejected",
			method:     http.MethodGet,
			path:       "/api/v1/documents",
			authHeader: "Bearer wrong",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "basic scheme rejected",
			method:     http.MethodPost,
			path:       "/mcp",
			authHeader: "Basic dXNlcjpwYXNz",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "instructions GET requires bearer auth",
			method:     http.MethodGet,
			path:       "/api/v1/instructions",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "instructions POST requires bearer auth",
			method:     http.MethodPost,
			path:       "/api/v1/instructions",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "learnings GET requires bearer auth",
			method:     http.MethodGet,
			path:       "/api/v1/learnings",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "learnings POST requires bearer auth",
			method:     http.MethodPost,
			path:       "/api/v1/learnings",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "learnings status POST requires bearer auth",
			method:     http.MethodPost,
			path:       "/api/v1/learnings/status",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "learnings project POST requires bearer auth",
			method:     http.MethodPost,
			path:       "/api/v1/learnings/project",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "learnings languages POST requires bearer auth",
			method:     http.MethodPost,
			path:       "/api/v1/learnings/languages",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "related GET requires bearer auth",
			method:     http.MethodGet,
			path:       "/api/v1/related?kind=doc&id=krakozhia/arch",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "learnings DELETE requires bearer auth",
			method:     http.MethodDelete,
			path:       "/api/v1/learnings?id=test",
			wantStatus: http.StatusUnauthorized,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(tc.method, tc.path, nil)
			if tc.authHeader != "" {
				req.Header.Set("Authorization", tc.authHeader)
			}
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("%s %s status = %d, want %d (body=%s)", tc.method, tc.path, rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantStatus == http.StatusUnauthorized && rec.Header().Get("WWW-Authenticate") == "" {
				t.Fatalf("expected WWW-Authenticate header on 401")
			}
		})
	}
}

func doAuthedJSON(t *testing.T, baseURL, token, method, path string, body any) (int, []byte) {
	t.Helper()
	var buf bytes.Buffer
	if body != nil {
		if err := json.NewEncoder(&buf).Encode(body); err != nil {
			t.Fatalf("encode request: %v", err)
		}
	}
	req, err := http.NewRequest(method, baseURL+path, &buf)
	if err != nil {
		t.Fatalf("new request: %v", err)
	}
	req.Header.Set("Authorization", "Bearer "+token)
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("do %s %s: %v", method, path, err)
	}
	defer func() { _ = resp.Body.Close() }()
	var raw bytes.Buffer
	_, _ = raw.ReadFrom(resp.Body)
	return resp.StatusCode, raw.Bytes()
}

func TestRESTAndMCPIntegration(t *testing.T) {
	st := openServerTestStore(t)
	inf := &fakeInference{}
	const token = "integration-bearer-token"

	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     token,
		Version:   "test",
	})
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	// Health check healthy & degraded inference.
	resp, err := http.Get(ts.URL + "/healthz")
	if err != nil || resp.StatusCode != http.StatusOK {
		t.Fatalf("GET /healthz = %v, %v", resp, err)
	}
	_ = resp.Body.Close()

	inf.healthErr = errors.New("gpu offline")
	resp, err = http.Get(ts.URL + "/healthz")
	if err != nil || resp.StatusCode != http.StatusOK {
		t.Fatalf("GET /healthz degraded = %v, %v", resp, err)
	}
	var healthPayload map[string]string
	_ = json.NewDecoder(resp.Body).Decode(&healthPayload)
	_ = resp.Body.Close()
	if healthPayload["inference"] != "degraded" {
		t.Fatalf("health inference = %q, want degraded", healthPayload["inference"])
	}
	inf.healthErr = nil

	// Secret detection returns 422.
	code, _ := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/documents", map[string]any{
		"project":  "krakozhia",
		"name":     "bad-doc",
		"doc_type": "spec",
		"content":  "# Bad\n\n" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\n",
	})
	if code != http.StatusUnprocessableEntity {
		t.Fatalf("secret doc status = %d, want 422", code)
	}

	// Save document, list, get full & chunk, verify optimistic revision check (409), and verify missing is 404.
	code, body := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/documents", map[string]any{
		"project":           "krakozhia",
		"name":              "arch",
		"doc_type":          "spec",
		"content":           "# Architecture\n\n## Database\nUses PostgreSQL with pgvector 0.8.7.\n\n## GPU\nUses RX 9070 XT.\n",
		"source_agent":      "claude",
		"expected_revision": 0,
	})
	if code != http.StatusOK {
		t.Fatalf("POST /api/v1/documents = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/documents", map[string]any{
		"project":           "krakozhia",
		"name":              "arch",
		"doc_type":          "spec",
		"content":           "# Architecture\n\nConflicting write.\n",
		"expected_revision": 0,
	})
	if code != http.StatusConflict {
		t.Fatalf("POST /api/v1/documents stale expected_revision = %d, want 409", code)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/documents/get?id=krakozhia/arch%230", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "pgvector 0.8.7") {
		t.Fatalf("GET chunk = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/documents/get?id=krakozhia/missing", nil)
	if code != http.StatusNotFound {
		t.Fatalf("GET missing doc = %d, want 404", code)
	}

	// Sync notes and verify hashes.
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/notes/sync", map[string]any{
		"notes": []map[string]any{
			{
				"id":           "infra/gpu-note",
				"project":      "infra",
				"note_type":    "reference",
				"name":         "RX 9070 XT",
				"description":  "Vulkan router mode on wodka-3",
				"content":      "Runs llama-server with pgvector embeddings.",
				"source_agent": "claude",
			},
		},
	})
	if code != http.StatusOK {
		t.Fatalf("POST /api/v1/notes/sync = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/notes/hashes", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "infra/gpu-note") {
		t.Fatalf("GET /api/v1/notes/hashes = %d (%s)", code, body)
	}

	// Chat session ingest and hashes.
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/chats/ingest", map[string]any{
		"chats": []map[string]any{
			{
				"source_agent": "claude",
				"external_id":  "sess-42",
				"project":      "krakozhia",
				"title":        "Architecture discussion",
				"raw_excerpt":  "User: Design chat sync.\nAssistant: Use async GPU distillation.",
			},
		},
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"queued":1`) {
		t.Fatalf("POST /api/v1/chats/ingest = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/chats/hashes", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "claude:sess-42") {
		t.Fatalf("GET /api/v1/chats/hashes = %d (%s)", code, body)
	}

	// Search hybrid + graceful fallback when inference fails.
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":        "hybrid",
		"query":       "pgvector",
		"dedupe_docs": true,
		"limit":       5,
	})
	if code != http.StatusOK || !strings.Contains(string(body), "krakozhia/arch#0") {
		t.Fatalf("POST /api/v1/search = %d (%s)", code, body)
	}

	inf.embedErr = errors.New("inference down")
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":  "hybrid",
		"query": "pgvector",
		"limit": 5,
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"degraded":true`) {
		t.Fatalf("degraded POST /api/v1/search = %d (%s)", code, body)
	}
	inf.embedErr = nil

	// Benchmarks REST + validation + JSON round-trip.
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/benchmarks", map[string]any{
		"project": "krakozhia",
	})
	if code != http.StatusBadRequest {
		t.Fatalf("invalid benchmark = %d, want 400", code)
	}

	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/benchmarks", map[string]any{
		"project":      "krakozhia",
		"suite":        "recall",
		"metric":       "p95_ms",
		"value":        200.0,
		"unit":         "ms",
		"git_commit":   "abc1234",
		"branch":       "main",
		"environment":  "wodka",
		"status":       "baseline",
		"notes":        "initial run",
		"document_id":  "krakozhia/arch",
		"source_agent": "claude",
	})
	if code != http.StatusOK {
		t.Fatalf("POST baseline benchmark = %d (%s)", code, body)
	}
	var baseBench store.Benchmark
	if err := json.Unmarshal(body, &baseBench); err != nil {
		t.Fatalf("unmarshal baseline benchmark: %v", err)
	}
	if baseBench.GitCommit != "abc1234" || baseBench.Branch != "main" || baseBench.Environment != "wodka" ||
		baseBench.Status != "baseline" || baseBench.Notes != "initial run" ||
		baseBench.DocumentID == nil || *baseBench.DocumentID != "krakozhia/arch" ||
		baseBench.SourceAgent != "claude" {
		t.Fatalf("baseline benchmark fields lost: %+v", baseBench)
	}

	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/benchmarks", map[string]any{
		"project":      "krakozhia",
		"suite":        "recall",
		"metric":       "p95_ms",
		"value":        150.0,
		"unit":         "ms",
		"baseline_id":  baseBench.ID,
		"git_commit":   "def5678",
		"branch":       "main",
		"environment":  "wodka",
		"status":       "kept",
		"notes":        "tuned query",
		"source_agent": "claude",
	})
	if code != http.StatusOK {
		t.Fatalf("POST improved benchmark = %d (%s)", code, body)
	}
	var impBench store.Benchmark
	if err := json.Unmarshal(body, &impBench); err != nil {
		t.Fatalf("unmarshal improved benchmark: %v", err)
	}
	if impBench.BaselineID == nil || *impBench.BaselineID != baseBench.ID {
		t.Fatalf("baseline_id = %v, want %d", impBench.BaselineID, baseBench.ID)
	}
	if impBench.DeltaPct == nil || *impBench.DeltaPct != -25.0 {
		t.Fatalf("delta_pct = %v, want -25", impBench.DeltaPct)
	}

	// Global instructions REST lifecycle: 404 before upload, 422 on secret, revisions, unchanged.
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/instructions", nil)
	if code != http.StatusNotFound {
		t.Fatalf("GET empty instructions = %d, want 404", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/instructions", map[string]any{
		"content_md": "token=" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\n",
	})
	if code != http.StatusUnprocessableEntity {
		t.Fatalf("POST secret instructions = %d, want 422", code)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/instructions", map[string]any{
		"content_md":   "## Global Rules\n- Use short sentences.\n",
		"source_agent": "antigravity",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"revision":1`) {
		t.Fatalf("POST instructions rev1 = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/instructions", map[string]any{
		"content_md":   "## Global Rules\n- Use short sentences.\n",
		"source_agent": "antigravity",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"unchanged":true`) {
		t.Fatalf("POST unchanged instructions = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/instructions", map[string]any{
		"content_md":   "## Global Rules\n- Use short sentences.\n- Prove answers.\n",
		"source_agent": "antigravity",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"revision":2`) {
		t.Fatalf("POST instructions rev2 = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/instructions?revision=1", nil)
	if code != http.StatusOK || !strings.Contains(string(body), `"revision":1`) || strings.Contains(string(body), "Prove answers") {
		t.Fatalf("GET instructions rev1 = %d (%s)", code, body)
	}

	// Learnings REST lifecycle: validation, secret scan, default active filter, status=all, delete.
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":       "bad status",
		"category": "style",
		"title":    "Bad",
		"content":  "Invalid id",
	})
	if code != http.StatusBadRequest {
		t.Fatalf("POST invalid learning = %d, want 400", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":       "secret-learning",
		"category": "style",
		"title":    "Secret",
		"content":  "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
	})
	if code != http.StatusUnprocessableEntity {
		t.Fatalf("POST secret learning = %d, want 422", code)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":           "prefer-proven-answers",
		"category":     "discussion",
		"title":        "Prefer proven answers",
		"content":      "Verify answers against code, docs, or measurements.",
		"evidence":     "User feedback",
		"source_agent": "antigravity",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"status":"active"`) || strings.Contains(string(body), `"warning"`) {
		t.Fatalf("POST learning 1 = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":       "long-rest-rule",
		"category": "workflow",
		"title":    "Long REST rule",
		"content":  strings.Repeat("x", store.MaxRecommendedLearningRunes+1),
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"warning"`) || !strings.Contains(string(body), "601 chars") {
		t.Fatalf("POST over-limit learning = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "long-rest-rule") || !strings.Contains(string(body), `"evidence":"User feedback"`) {
		t.Fatalf("GET active learnings after over-limit POST = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodDelete, "/api/v1/learnings?id=long-rest-rule", nil)
	if code != http.StatusOK {
		t.Fatalf("DELETE long-rest-rule = %d, want 200", code)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":       "old-rule",
		"category": "workflow",
		"title":    "Old rule",
		"content":  "Promoted into global instructions.",
		"status":   "promoted",
	})
	if code != http.StatusOK {
		t.Fatalf("POST learning 2 = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "prefer-proven-answers") || strings.Contains(string(body), "old-rule") {
		t.Fatalf("GET active learnings = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?status=all", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "prefer-proven-answers") || !strings.Contains(string(body), "old-rule") {
		t.Fatalf("GET all learnings = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?status=bogus", nil)
	if code != http.StatusBadRequest {
		t.Fatalf("GET invalid status learnings = %d, want 400", code)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":       "candidate-rule",
		"category": "workflow",
		"title":    "Candidate rule",
		"content":  "Wait for approval before activating.",
		"status":   "candidate",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"status":"candidate"`) {
		t.Fatalf("POST candidate learning = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings", nil)
	if code != http.StatusOK || strings.Contains(string(body), "candidate-rule") {
		t.Fatalf("GET default active learnings unexpectedly included candidate = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?status=candidate", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "candidate-rule") {
		t.Fatalf("GET candidate learnings = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/status", map[string]any{
		"id":     "candidate-rule",
		"status": "active",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"status":"active"`) {
		t.Fatalf("POST approve learning status = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/status", map[string]any{
		"id":     "candidate-rule",
		"status": "rejected",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"status":"rejected"`) {
		t.Fatalf("POST reject learning status = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/status", map[string]any{
		"id":     "candidate-rule",
		"status": "bogus",
	})
	if code != http.StatusBadRequest {
		t.Fatalf("POST invalid learning status = %d, want 400", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/status", map[string]any{
		"id":     "missing-rule",
		"status": "active",
	})
	if code != http.StatusNotFound {
		t.Fatalf("POST missing learning status = %d, want 404", code)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/project", map[string]any{
		"id":      "candidate-rule",
		"project": "krakozhia",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"project":"krakozhia"`) {
		t.Fatalf("POST update learning project = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?status=rejected&project=krakozhia", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "candidate-rule") {
		t.Fatalf("GET project-scoped learnings = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?status=rejected&project=general", nil)
	if code != http.StatusOK || strings.Contains(string(body), "candidate-rule") {
		t.Fatalf("GET general-only learnings unexpectedly included project learning = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/project", map[string]any{
		"id":      "candidate-rule",
		"project": "bad/project",
	})
	if code != http.StatusBadRequest {
		t.Fatalf("POST invalid learning project = %d, want 400", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/project", map[string]any{
		"id":      "missing-rule",
		"project": "krakozhia",
	})
	if code != http.StatusNotFound {
		t.Fatalf("POST missing learning project = %d, want 404", code)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/languages", map[string]any{
		"id":        "candidate-rule",
		"languages": []string{"Golang", "c"},
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"languages":["c","go"]`) {
		t.Fatalf("POST update learning languages = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?status=rejected&languages=go", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "candidate-rule") {
		t.Fatalf("GET language-scoped learnings (go) = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?status=rejected&languages=rust", nil)
	if code != http.StatusOK || strings.Contains(string(body), "candidate-rule") {
		t.Fatalf("GET language-scoped learnings (rust) unexpectedly matched = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?status=all&languages=go&include_agnostic=true", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "candidate-rule") || !strings.Contains(string(body), "prefer-proven-answers") {
		t.Fatalf("GET language-scoped learnings with include_agnostic = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?status=rejected&languages=none", nil)
	if code != http.StatusOK || strings.Contains(string(body), "candidate-rule") {
		t.Fatalf("GET language-agnostic learnings unexpectedly matched = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/learnings?languages=bad/lang", nil)
	if code != http.StatusBadRequest {
		t.Fatalf("GET invalid languages query = %d, want 400", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/languages", map[string]any{
		"id":        "candidate-rule",
		"languages": []string{"bad/lang"},
	})
	if code != http.StatusBadRequest {
		t.Fatalf("POST invalid learning languages = %d, want 400", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/languages", map[string]any{
		"id":        "missing-rule",
		"languages": []string{"go"},
	})
	if code != http.StatusNotFound {
		t.Fatalf("POST missing learning languages = %d, want 404", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodDelete, "/api/v1/learnings?id=candidate-rule", nil)
	if code != http.StatusOK {
		t.Fatalf("DELETE candidate-rule = %d, want 200", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodDelete, "/api/v1/learnings?id=old-rule", nil)
	if code != http.StatusOK {
		t.Fatalf("DELETE learning = %d, want 200", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodDelete, "/api/v1/learnings?id=old-rule", nil)
	if code != http.StatusNotFound {
		t.Fatalf("DELETE missing learning = %d, want 404", code)
	}

	// MCP Streamable HTTP client end-to-end.
	ctx := t.Context()
	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "0.1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint:             ts.URL + "/mcp",
		HTTPClient:           &http.Client{Transport: bearerTransport{token: token}},
		DisableStandaloneSSE: true,
	}, nil)
	if err != nil {
		t.Fatalf("MCP Connect: %v", err)
	}
	defer func() { _ = session.Close() }()

	initRes := session.InitializeResult()
	if initRes == nil ||
		!strings.Contains(initRes.Instructions, "get_global_instructions") ||
		!strings.Contains(initRes.Instructions, "get_learnings") ||
		!strings.Contains(initRes.Instructions, "long-lived") ||
		!strings.Contains(initRes.Instructions, "candidate") {
		t.Fatalf("MCP InitializeResult.Instructions = %+v", initRes)
	}

	toolsRes, err := session.ListTools(ctx, &mcp.ListToolsParams{})
	if err != nil {
		t.Fatalf("MCP ListTools: %v", err)
	}
	gotTools := make([]string, 0, len(toolsRes.Tools))
	for _, tool := range toolsRes.Tools {
		gotTools = append(gotTools, tool.Name)
	}
	slices.Sort(gotTools)
	if !slices.Equal(gotTools, expectedMCPTools) {
		t.Fatalf("MCP tools = %v, want %v", gotTools, expectedMCPTools)
	}

	instRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_global_instructions",
		Arguments: map[string]any{},
	})
	if err != nil || instRes.IsError {
		t.Fatalf("MCP get_global_instructions = %+v, err=%v", instRes, err)
	}
	rawInst, _ := json.Marshal(instRes.StructuredContent)
	if !strings.Contains(string(rawInst), "Prove answers.") || !strings.Contains(string(rawInst), `"revision":2`) {
		t.Fatalf("MCP get_global_instructions payload = %s", rawInst)
	}

	saveLearnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_learning",
		Arguments: map[string]any{
			"id":           "discuss-proposals-critically",
			"category":     "discussion",
			"title":        "Discuss proposals critically",
			"content":      "Evaluate trade-offs and push back on weak parts instead of blindly following.",
			"source_agent": "antigravity",
		},
	})
	if err != nil || saveLearnRes.IsError {
		t.Fatalf("MCP save_learning = %+v, err=%v", saveLearnRes, err)
	}
	rawConciseSave, _ := json.Marshal(saveLearnRes.StructuredContent)
	if !strings.Contains(string(rawConciseSave), `"status":"candidate"`) {
		t.Fatalf("MCP save_learning must save as candidate: %s", rawConciseSave)
	}
	if strings.Contains(string(rawConciseSave), `"warning"`) {
		t.Fatalf("MCP save_learning concise unexpectedly warned: %s", rawConciseSave)
	}

	saveProjLearnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_learning",
		Arguments: map[string]any{
			"id":           "krakozhia-only-rule",
			"project":      "krakozhia",
			"category":     "discussion",
			"title":        "Krakozhia only rule",
			"content":      "Applies only to krakozhia.",
			"source_agent": "antigravity",
		},
	})
	if err != nil || saveProjLearnRes.IsError {
		t.Fatalf("MCP save_learning project = %+v, err=%v", saveProjLearnRes, err)
	}

	// Unapproved MCP candidates must not appear in default active get_learnings until approved.
	preApproveRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"project": "krakozhia", "category": "discussion"},
	})
	if err != nil || preApproveRes.IsError {
		t.Fatalf("MCP get_learnings pre-approve = %+v, err=%v", preApproveRes, err)
	}
	rawPreApprove, _ := json.Marshal(preApproveRes.StructuredContent)
	if strings.Contains(string(rawPreApprove), "discuss-proposals-critically") || strings.Contains(string(rawPreApprove), "krakozhia-only-rule") {
		t.Fatalf("MCP get_learnings unexpectedly exposed unapproved candidates: %s", rawPreApprove)
	}

	// Approve both candidates via REST so subsequent get_learnings checks verify active filtering.
	for _, approveID := range []string{"discuss-proposals-critically", "krakozhia-only-rule"} {
		code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/status", map[string]any{
			"id":     approveID,
			"status": "active",
		})
		if code != http.StatusOK {
			t.Fatalf("approve %s = %d (%s)", approveID, code, body)
		}
	}

	// Omitting project in MCP get_learnings returns general learnings only.
	learnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"category": "discussion"},
	})
	if err != nil || learnRes.IsError {
		t.Fatalf("MCP get_learnings = %+v, err=%v", learnRes, err)
	}
	rawLearn, _ := json.Marshal(learnRes.StructuredContent)
	if !strings.Contains(string(rawLearn), "prefer-proven-answers") || !strings.Contains(string(rawLearn), "discuss-proposals-critically") ||
		strings.Contains(string(rawLearn), "krakozhia-only-rule") {
		t.Fatalf("MCP get_learnings (general only) payload = %s", rawLearn)
	}

	// Passing project in MCP get_learnings omits evidence by default while returning matching learnings.
	projLearnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"project": "krakozhia", "category": "discussion"},
	})
	if err != nil || projLearnRes.IsError {
		t.Fatalf("MCP get_learnings project = %+v, err=%v", projLearnRes, err)
	}
	rawProjLearn, _ := json.Marshal(projLearnRes.StructuredContent)
	if !strings.Contains(string(rawProjLearn), "prefer-proven-answers") || !strings.Contains(string(rawProjLearn), "krakozhia-only-rule") {
		t.Fatalf("MCP get_learnings (project+general) payload = %s", rawProjLearn)
	}
	if strings.Contains(string(rawProjLearn), `"evidence"`) {
		t.Fatalf("MCP get_learnings unexpectedly included evidence when omitted: %s", rawProjLearn)
	}
	var projLearnOut struct {
		Learnings []store.Learning `json:"learnings"`
	}
	if err := json.Unmarshal(rawProjLearn, &projLearnOut); err != nil {
		t.Fatalf("decode compact get_learnings: %v", err)
	}
	for _, l := range projLearnOut.Learnings {
		if l.Evidence != "" {
			t.Fatalf("compact get_learnings item %q Evidence = %q, want empty", l.ID, l.Evidence)
		}
	}

	// Passing include_evidence=true returns stored evidence provenance notes.
	evLearnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"project": "krakozhia", "category": "discussion", "include_evidence": true},
	})
	if err != nil || evLearnRes.IsError {
		t.Fatalf("MCP get_learnings include_evidence = %+v, err=%v", evLearnRes, err)
	}
	rawEvLearn, _ := json.Marshal(evLearnRes.StructuredContent)
	var evLearnOut struct {
		Learnings []store.Learning `json:"learnings"`
	}
	if err := json.Unmarshal(rawEvLearn, &evLearnOut); err != nil {
		t.Fatalf("decode include_evidence get_learnings: %v", err)
	}
	var gotProvenEvidence string
	for _, l := range evLearnOut.Learnings {
		if l.ID == "prefer-proven-answers" {
			gotProvenEvidence = l.Evidence
			break
		}
	}
	if gotProvenEvidence != "User feedback" {
		t.Fatalf("include_evidence prefer-proven-answers Evidence = %q, want %q", gotProvenEvidence, "User feedback")
	}

	// Passing another project excludes krakozhia-only-rule while keeping general learnings.
	otherProjLearnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"project": "rapira", "category": "discussion"},
	})
	if err != nil || otherProjLearnRes.IsError {
		t.Fatalf("MCP get_learnings other project = %+v, err=%v", otherProjLearnRes, err)
	}
	rawOtherProjLearn, _ := json.Marshal(otherProjLearnRes.StructuredContent)
	if !strings.Contains(string(rawOtherProjLearn), "prefer-proven-answers") || strings.Contains(string(rawOtherProjLearn), "krakozhia-only-rule") {
		t.Fatalf("MCP get_learnings (other project) payload = %s", rawOtherProjLearn)
	}

	// Passing project="all" returns learnings across every project.
	allProjLearnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"project": "all", "category": "discussion"},
	})
	if err != nil || allProjLearnRes.IsError {
		t.Fatalf("MCP get_learnings all = %+v, err=%v", allProjLearnRes, err)
	}
	rawAllProjLearn, _ := json.Marshal(allProjLearnRes.StructuredContent)
	if !strings.Contains(string(rawAllProjLearn), "prefer-proven-answers") || !strings.Contains(string(rawAllProjLearn), "krakozhia-only-rule") {
		t.Fatalf("MCP get_learnings (all) payload = %s", rawAllProjLearn)
	}

	// Language-scoped engineering learnings via MCP save_learning and get_learnings.
	saveGoLearnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_learning",
		Arguments: map[string]any{
			"id":           "go-named-structs-mcp",
			"category":     "engineering",
			"languages":    []string{"Golang"},
			"title":        "Return named structs in Go",
			"content":      "Return a named struct instead of opaque callbacks.",
			"source_agent": "antigravity",
		},
	})
	if err != nil || saveGoLearnRes.IsError {
		t.Fatalf("MCP save_learning go = %+v, err=%v", saveGoLearnRes, err)
	}
	saveRustLearnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_learning",
		Arguments: map[string]any{
			"id":           "rust-no-unwrap-mcp",
			"category":     "engineering",
			"languages":    []string{"rs"},
			"title":        "Avoid unwrap in Rust production code",
			"content":      "Propagate errors instead of calling unwrap.",
			"source_agent": "antigravity",
		},
	})
	if err != nil || saveRustLearnRes.IsError {
		t.Fatalf("MCP save_learning rust = %+v, err=%v", saveRustLearnRes, err)
	}
	for _, approveID := range []string{"go-named-structs-mcp", "rust-no-unwrap-mcp"} {
		code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/status", map[string]any{
			"id":     approveID,
			"status": "active",
		})
		if code != http.StatusOK {
			t.Fatalf("approve %s = %d (%s)", approveID, code, body)
		}
	}

	goLangRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"project": "krakozhia", "languages": []string{"go"}},
	})
	if err != nil || goLangRes.IsError {
		t.Fatalf("MCP get_learnings (go) = %+v, err=%v", goLangRes, err)
	}
	rawGoLang, _ := json.Marshal(goLangRes.StructuredContent)
	if !strings.Contains(string(rawGoLang), "go-named-structs-mcp") ||
		!strings.Contains(string(rawGoLang), "prefer-proven-answers") ||
		strings.Contains(string(rawGoLang), "rust-no-unwrap-mcp") {
		t.Fatalf("MCP get_learnings (go) payload = %s", rawGoLang)
	}

	rustLangRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"project": "krakozhia", "languages": []string{"rust"}},
	})
	if err != nil || rustLangRes.IsError {
		t.Fatalf("MCP get_learnings (rust) = %+v, err=%v", rustLangRes, err)
	}
	rawRustLang, _ := json.Marshal(rustLangRes.StructuredContent)
	if !strings.Contains(string(rawRustLang), "rust-no-unwrap-mcp") ||
		!strings.Contains(string(rawRustLang), "prefer-proven-answers") ||
		strings.Contains(string(rawRustLang), "go-named-structs-mcp") {
		t.Fatalf("MCP get_learnings (rust) payload = %s", rawRustLang)
	}

	// Omitting languages fails open and includes language-scoped learnings.
	allLangRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"project": "krakozhia"},
	})
	if err != nil || allLangRes.IsError {
		t.Fatalf("MCP get_learnings (omitted languages) = %+v, err=%v", allLangRes, err)
	}
	rawAllLang, _ := json.Marshal(allLangRes.StructuredContent)
	if !strings.Contains(string(rawAllLang), "go-named-structs-mcp") || !strings.Contains(string(rawAllLang), "rust-no-unwrap-mcp") {
		t.Fatalf("MCP get_learnings (omitted languages) payload = %s", rawAllLang)
	}

	badLangRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"project": "krakozhia", "languages": []string{"bad/lang"}},
	})
	if err == nil && (badLangRes == nil || !badLangRes.IsError) {
		t.Fatalf("MCP get_learnings invalid language unexpectedly succeeded: %+v", badLangRes)
	}

	// Over-limit save_learning persists the candidate learning and returns an advisory warning.
	longMCPLearnRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_learning",
		Arguments: map[string]any{
			"id":           "long-mcp-rule",
			"category":     "workflow",
			"title":        "Long MCP rule",
			"content":      strings.Repeat("y", store.MaxRecommendedLearningRunes+1),
			"source_agent": "antigravity",
		},
	})
	if err != nil || longMCPLearnRes.IsError {
		t.Fatalf("MCP save_learning long = %+v, err=%v", longMCPLearnRes, err)
	}
	rawLongSave, _ := json.Marshal(longMCPLearnRes.StructuredContent)
	if !strings.Contains(string(rawLongSave), `"status":"candidate"`) || !strings.Contains(string(rawLongSave), `"warning"`) || !strings.Contains(string(rawLongSave), "601 chars") {
		t.Fatalf("MCP save_learning long payload missing candidate status or warning: %s", rawLongSave)
	}
	longCheckRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_learnings",
		Arguments: map[string]any{"category": "workflow", "status": "candidate"},
	})
	if err != nil || longCheckRes.IsError {
		t.Fatalf("MCP get_learnings after long save = %+v, err=%v", longCheckRes, err)
	}
	rawLongCheck, _ := json.Marshal(longCheckRes.StructuredContent)
	if !strings.Contains(string(rawLongCheck), "long-mcp-rule") {
		t.Fatalf("MCP get_learnings candidate missing persisted long-mcp-rule: %s", rawLongCheck)
	}

	callRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_document",
		Arguments: map[string]any{
			"project":      "krakozhia",
			"name":         "mcp-doc",
			"doc_type":     "plan",
			"content":      "# MCP Plan\n\n## Tools\nExpose ten tools over Streamable HTTP.\n",
			"source_agent": "antigravity",
		},
	})
	if err != nil || callRes.IsError {
		t.Fatalf("MCP save_document = %+v, err=%v", callRes, err)
	}

	searchRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "search_knowledge",
		Arguments: map[string]any{
			"query": "Streamable HTTP",
			"limit": 5,
		},
	})
	if err != nil || searchRes.IsError {
		t.Fatalf("MCP search_knowledge = %+v, err=%v", searchRes, err)
	}

	benchRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "record_benchmark",
		Arguments: map[string]any{
			"project":      "krakozhia",
			"suite":        "inference",
			"metric":       "embed_ms",
			"value":        119.0,
			"unit":         "ms",
			"status":       "baseline",
			"source_agent": "antigravity",
		},
	})
	if err != nil || benchRes.IsError {
		t.Fatalf("MCP record_benchmark = %+v, err=%v", benchRes, err)
	}

	if err := st.UpsertProjectBrief(ctx, "krakozhia", "# Krakozhia\nReady.", "h1"); err != nil {
		t.Fatalf("UpsertProjectBrief: %v", err)
	}
	briefRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_project_brief",
		Arguments: map[string]any{"project": "krakozhia"},
	})
	if err != nil || briefRes.IsError {
		t.Fatalf("MCP get_project_brief = %+v, err=%v", briefRes, err)
	}

	// REST and MCP find_related end-to-end (including linked benchmark and semantic neighbor).
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/related?kind=doc&id=krakozhia/arch&depth=2&limit=5", nil)
	if code != http.StatusOK || !strings.Contains(string(body), `"evidenced_by"`) || !strings.Contains(string(body), "infra/gpu-note") {
		t.Fatalf("GET /api/v1/related = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/related?kind=bogus&id=krakozhia/arch", nil)
	if code != http.StatusBadRequest {
		t.Fatalf("GET /api/v1/related invalid kind = %d, want 400", code)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/related?kind=doc&id=krakozhia/missing", nil)
	if code != http.StatusNotFound {
		t.Fatalf("GET /api/v1/related missing = %d, want 404", code)
	}
	relRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "find_related",
		Arguments: map[string]any{
			"kind":  "doc",
			"id":    "krakozhia/arch",
			"depth": 2,
			"limit": 5,
		},
	})
	if err != nil || relRes.IsError {
		t.Fatalf("MCP find_related = %+v, err=%v", relRes, err)
	}
	rawRel, _ := json.Marshal(relRes.StructuredContent)
	if !strings.Contains(string(rawRel), `"evidenced_by"`) || !strings.Contains(string(rawRel), "infra/gpu-note") {
		t.Fatalf("MCP find_related payload = %s", rawRel)
	}
}

func TestProjectAliasesAndMergeEndpoints(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()

	srv := server.New(server.Config{
		Store:     st,
		Inference: &fakeInference{},
		Token:     "tok",
		Version:   "test",
	})
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	doReq := func(method, path, body string) *http.Response {
		t.Helper()
		req, err := http.NewRequestWithContext(ctx, method, ts.URL+path, strings.NewReader(body))
		if err != nil {
			t.Fatalf("new request: %v", err)
		}
		req.Header.Set("Authorization", "Bearer tok")
		if body != "" {
			req.Header.Set("Content-Type", "application/json")
		}
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatalf("%s %s: %v", method, path, err)
		}
		return resp
	}

	// Unauthenticated request rejected.
	unauthResp, err := http.Get(ts.URL + "/api/v1/projects/aliases")
	if err != nil {
		t.Fatalf("unauth GET aliases: %v", err)
	}
	_ = unauthResp.Body.Close()
	if unauthResp.StatusCode != http.StatusUnauthorized {
		t.Fatalf("unauth status = %d, want 401", unauthResp.StatusCode)
	}

	// Invalid alias and merge payloads return 400 or 404.
	invalidCases := []struct {
		name       string
		method     string
		path       string
		body       string
		wantStatus int
	}{
		{
			name:       "set alias self rejected",
			method:     http.MethodPost,
			path:       "/api/v1/projects/aliases",
			body:       `{"alias":"rapira","canonical":"rapira"}`,
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "set alias slash rejected",
			method:     http.MethodPost,
			path:       "/api/v1/projects/aliases",
			body:       `{"alias":"rapira/core","canonical":"rapira"}`,
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "delete alias missing param",
			method:     http.MethodDelete,
			path:       "/api/v1/projects/aliases",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "delete unknown alias returns 404",
			method:     http.MethodDelete,
			path:       "/api/v1/projects/aliases?alias=nonexistent",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "merge self rejected",
			method:     http.MethodPost,
			path:       "/api/v1/projects/merge",
			body:       `{"from":"rapira","to":"rapira"}`,
			wantStatus: http.StatusBadRequest,
		},
	}
	for _, tc := range invalidCases {
		t.Run(tc.name, func(t *testing.T) {
			resp := doReq(tc.method, tc.path, tc.body)
			defer func() { _ = resp.Body.Close() }()
			if resp.StatusCode != tc.wantStatus {
				t.Fatalf("%s %s status = %d, want %d", tc.method, tc.path, resp.StatusCode, tc.wantStatus)
			}
		})
	}

	// Seed documents under core and rapira before merging via HTTP.
	resp := doReq(http.MethodPost, "/api/v1/documents", `{"project":"core","name":"engine","doc_type":"spec","content":"# Engine\n\npgvector notes."}`)
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("seed core doc status = %d, want 200", resp.StatusCode)
	}
	resp = doReq(http.MethodPost, "/api/v1/documents", `{"project":"rapira","name":"intro","doc_type":"spec","content":"# Intro\n\nOverview."}`)
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("seed rapira doc status = %d, want 200", resp.StatusCode)
	}

	mergeResp := doReq(http.MethodPost, "/api/v1/projects/merge", `{"from":"core","to":"rapira"}`)
	defer func() { _ = mergeResp.Body.Close() }()
	if mergeResp.StatusCode != http.StatusOK {
		t.Fatalf("merge status = %d, want 200", mergeResp.StatusCode)
	}
	var mergeOut store.MergeProjectResult
	if err := json.NewDecoder(mergeResp.Body).Decode(&mergeOut); err != nil {
		t.Fatalf("decode merge result: %v", err)
	}
	if mergeOut.From != "core" || mergeOut.To != "rapira" || mergeOut.DocumentsMoved != 1 {
		t.Fatalf("mergeOut = %+v, want core->rapira docs=1", mergeOut)
	}

	// Set a second alias and list both.
	setResp := doReq(http.MethodPost, "/api/v1/projects/aliases", `{"alias":"rapira-core","canonical":"rapira"}`)
	defer func() { _ = setResp.Body.Close() }()
	if setResp.StatusCode != http.StatusOK {
		t.Fatalf("set alias status = %d, want 200", setResp.StatusCode)
	}

	listResp := doReq(http.MethodGet, "/api/v1/projects/aliases", "")
	defer func() { _ = listResp.Body.Close() }()
	if listResp.StatusCode != http.StatusOK {
		t.Fatalf("list aliases status = %d, want 200", listResp.StatusCode)
	}
	var listOut struct {
		Aliases []store.ProjectAlias `json:"aliases"`
	}
	if err := json.NewDecoder(listResp.Body).Decode(&listOut); err != nil {
		t.Fatalf("decode aliases: %v", err)
	}
	if len(listOut.Aliases) != 2 || listOut.Aliases[0].Alias != "core" || listOut.Aliases[1].Alias != "rapira-core" {
		t.Fatalf("aliases = %+v, want [core, rapira-core]", listOut.Aliases)
	}

	// Saving a document through the alias writes to the canonical project.
	saveViaAlias := doReq(http.MethodPost, "/api/v1/documents", `{"project":"rapira-core","name":"from-alias","doc_type":"decision","content":"# Decision\n\nSaved via alias."}`)
	defer func() { _ = saveViaAlias.Body.Close() }()
	if saveViaAlias.StatusCode != http.StatusOK {
		t.Fatalf("save via alias status = %d, want 200", saveViaAlias.StatusCode)
	}
	var saveRes store.SaveDocumentResult
	if err := json.NewDecoder(saveViaAlias.Body).Decode(&saveRes); err != nil {
		t.Fatalf("decode save result: %v", err)
	}
	if saveRes.ID != "rapira/from-alias" {
		t.Fatalf("save via alias ID = %q, want rapira/from-alias", saveRes.ID)
	}

	// Deleting one alias returns 200 and removes it.
	delResp := doReq(http.MethodDelete, "/api/v1/projects/aliases?alias=rapira-core", "")
	_ = delResp.Body.Close()
	if delResp.StatusCode != http.StatusOK {
		t.Fatalf("delete alias status = %d, want 200", delResp.StatusCode)
	}
}

func TestSearchRerankPipelineAndVectorNilInference(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()

	// Seed three matching docs plus one oversized body to test pre-limit promotion, truncation, context prefix, and supersede weighting.
	longTail := strings.Repeat("detail ", 500)
	for _, item := range []struct {
		name   string
		title  string
		body   string
		prefix string
	}{
		{name: "doc-a", title: "Alpha Rerank", body: "pgvector rerank alpha " + longTail, prefix: "Prefix alpha context."},
		{name: "doc-b", title: "Beta Rerank", body: "pgvector rerank beta target", prefix: "Prefix beta context."},
		{name: "doc-c", title: "Gamma Rerank", body: "pgvector rerank gamma target", prefix: "Prefix gamma context."},
	} {
		vec := make([]float32, 1024)
		vec[0] = 1.0
		if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    item.name,
			DocType: "spec",
			Title:   item.title,
			Content: "# " + item.title + "\n\n" + item.body + "\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: item.title, Content: item.body}, Embedding: vec},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", item.name, err)
		}
		if ok, err := st.UpdateChunkEnrichment(ctx, "krakozhia/"+item.name+"#0", 0, item.prefix, vec); err != nil || !ok {
			t.Fatalf("UpdateChunkEnrichment %s: ok=%v err=%v", item.name, ok, err)
		}
	}
	if err := st.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc",
		SourceID:   "krakozhia/doc-c",
		TargetKind: "doc",
		TargetID:   "krakozhia/doc-b",
		Relation:   "supersedes",
		Note:       "doc-c replaces doc-b",
	}); err != nil {
		t.Fatalf("AddRecordLink: %v", err)
	}

	inf := &fakeInference{}
	const token = "rerank-tok"
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     token,
		Version:   "test",
	})
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	// 1. Pre-limit pool: request limit=1 with rerank=true and score doc-c highest.
	inf.rerankFn = func(_ string, docs []string) ([]inference.RerankResult, error) {
		out := make([]inference.RerankResult, len(docs))
		for i, d := range docs {
			score := -1.0
			if strings.Contains(d, "Gamma Rerank") {
				score = 4.0
			}
			out[i] = inference.RerankResult{Index: i, Score: score}
		}
		slices.SortFunc(out, func(a, b inference.RerankResult) int {
			if a.Score > b.Score {
				return -1
			}
			if a.Score < b.Score {
				return 1
			}
			return a.Index - b.Index
		})
		return out, nil
	}
	code, body := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":        "hybrid",
		"query":       "pgvector rerank",
		"kind":        "doc",
		"limit":       1,
		"dedupe_docs": true,
		"rerank":      true,
	})
	if code != http.StatusOK {
		t.Fatalf("rerank search = %d (%s)", code, body)
	}
	var res server.SearchResponse
	if err := json.Unmarshal(body, &res); err != nil {
		t.Fatalf("decode search: %v", err)
	}
	if len(res.Hits) != 1 || res.Hits[0].DocumentID != "krakozhia/doc-c" {
		t.Fatalf("promoted hit = %+v, want 1 hit krakozhia/doc-c", res.Hits)
	}
	if res.Hits[0].RerankScore == nil || *res.Hits[0].RerankScore != 4.0 {
		t.Fatalf("RerankScore = %v, want 4.0", res.Hits[0].RerankScore)
	}
	if len(inf.lastRerankDocs) != 3 {
		t.Fatalf("rerank saw %d candidates, want 3 (pre-limit overfetch)", len(inf.lastRerankDocs))
	}
	for _, p := range inf.lastRerankDocs {
		if len([]rune(p)) > 2000 {
			t.Fatalf("rerank passage rune length = %d, want <= 2000", len([]rune(p)))
		}
		if strings.Contains(p, "Alpha Rerank") && !strings.Contains(p, "Prefix alpha context.") {
			t.Fatalf("rerank passage missing context prefix: %q", p)
		}
	}

	// 2. Equal cross-encoder logits preserve supersede penalty (doc-c outranks superseded doc-b).
	inf.rerankFn = func(_ string, docs []string) ([]inference.RerankResult, error) {
		out := make([]inference.RerankResult, len(docs))
		for i, d := range docs {
			score := 1.0
			if strings.Contains(d, "Beta Rerank") || strings.Contains(d, "Gamma Rerank") {
				score = 3.0
			}
			out[i] = inference.RerankResult{Index: i, Score: score}
		}
		return out, nil
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":        "hybrid",
		"query":       "pgvector rerank",
		"kind":        "doc",
		"limit":       3,
		"dedupe_docs": true,
		"rerank":      true,
	})
	if code != http.StatusOK {
		t.Fatalf("equal logit rerank = %d (%s)", code, body)
	}
	if err := json.Unmarshal(body, &res); err != nil {
		t.Fatalf("decode equal logit rerank: %v", err)
	}
	if len(res.Hits) < 2 || res.Hits[0].DocumentID != "krakozhia/doc-c" {
		t.Fatalf("expected non-superseded doc-c ranked first, got %+v", res.Hits)
	}
	var docBScore float64
	for _, h := range res.Hits {
		if h.DocumentID == "krakozhia/doc-b" {
			docBScore = h.Score
		}
	}
	if docBScore >= res.Hits[0].Score {
		t.Fatalf("expected superseded doc-b score (%f) < doc-c score (%f)", docBScore, res.Hits[0].Score)
	}

	// 3. Rerank failure degrades gracefully and still caps output at limit.
	inf.rerankErr = errors.New("reranker timeout")
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":   "hybrid",
		"query":  "pgvector rerank",
		"kind":   "doc",
		"limit":  1,
		"rerank": true,
	})
	inf.rerankErr = nil
	if code != http.StatusOK {
		t.Fatalf("degraded rerank = %d (%s)", code, body)
	}
	if err := json.Unmarshal(body, &res); err != nil {
		t.Fatalf("decode degraded rerank: %v", err)
	}
	if !res.Degraded || len(res.Hits) != 1 {
		t.Fatalf("degraded rerank got degraded=%v len=%d, want true and 1", res.Degraded, len(res.Hits))
	}

	// 4. MCP search_knowledge defaults rerank to true when omitted and honors rerank=false.
	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "0.1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint:             ts.URL + "/mcp",
		HTTPClient:           &http.Client{Transport: bearerTransport{token: token}},
		DisableStandaloneSSE: true,
	}, nil)
	if err != nil {
		t.Fatalf("MCP Connect: %v", err)
	}
	defer func() { _ = session.Close() }()

	callsBefore := inf.rerankCalls
	if _, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "search_knowledge",
		Arguments: map[string]any{"query": "pgvector rerank", "kind": "doc", "limit": 2},
	}); err != nil {
		t.Fatalf("MCP search default rerank: %v", err)
	}
	if inf.rerankCalls != callsBefore+1 {
		t.Fatalf("MCP search omitted rerank called Rerank %d times, want 1", inf.rerankCalls-callsBefore)
	}
	if _, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "search_knowledge",
		Arguments: map[string]any{"query": "pgvector rerank", "kind": "doc", "limit": 2, "rerank": false},
	}); err != nil {
		t.Fatalf("MCP search rerank=false: %v", err)
	}
	if inf.rerankCalls != callsBefore+1 {
		t.Fatalf("MCP search rerank=false unexpectedly called Rerank")
	}

	// Verify search_knowledge documents and enforces kind="learning" opt-in for active learnings.
	toolsResp, err := session.ListTools(ctx, &mcp.ListToolsParams{})
	if err != nil {
		t.Fatalf("MCP ListTools: %v", err)
	}
	foundSearchDesc := ""
	for _, tool := range toolsResp.Tools {
		if tool.Name == "search_knowledge" {
			foundSearchDesc = tool.Description
			break
		}
	}
	if !strings.Contains(foundSearchDesc, `kind="learning"`) {
		t.Fatalf("search_knowledge description = %q, want kind=\"learning\" opt-in documented", foundSearchDesc)
	}
	if _, err := st.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "mcp-search-optin-learning",
		Project:  "krakozhia",
		Category: "workflow",
		Title:    "UniqueZephyrRule",
		Content:  "Always verify UniqueZephyrRule via explicit learning search.",
		Status:   "active",
	}); err != nil {
		t.Fatalf("SaveLearning opt-in fixture: %v", err)
	}
	defaultLearningRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "search_knowledge",
		Arguments: map[string]any{"query": "UniqueZephyrRule", "rerank": false},
	})
	if err != nil {
		t.Fatalf("MCP search default kind: %v", err)
	}
	if raw, _ := json.Marshal(defaultLearningRes.StructuredContent); strings.Contains(string(raw), "mcp-search-optin-learning") {
		t.Fatalf("default MCP search_knowledge unexpectedly returned learning: %s", string(raw))
	}
	explicitLearningRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "search_knowledge",
		Arguments: map[string]any{"query": "UniqueZephyrRule", "kind": "learning", "rerank": false},
	})
	if err != nil {
		t.Fatalf("MCP search kind=learning: %v", err)
	}
	if raw, _ := json.Marshal(explicitLearningRes.StructuredContent); !strings.Contains(string(raw), "mcp-search-optin-learning") {
		t.Fatalf("explicit kind=learning MCP search missed active learning: %s", string(raw))
	}

	// 5. form="vector" with nil or failing inference returns 503, and invalid search form returns 400.
	nilInfSrv := server.New(server.Config{Store: st, Token: token, Version: "test"})
	nilTS := httptest.NewServer(nilInfSrv.Handler())
	defer nilTS.Close()
	code, _ = doAuthedJSON(t, nilTS.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":  "vector",
		"query": "pgvector",
	})
	if code != http.StatusServiceUnavailable {
		t.Fatalf("vector search with nil inference = %d, want 503", code)
	}

	inf.embedErr = errors.New("gpu offline")
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":  "vector",
		"query": "pgvector",
	})
	inf.embedErr = nil
	if code != http.StatusServiceUnavailable {
		t.Fatalf("vector search with failing inference = %d, want 503", code)
	}

	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":  "bogus",
		"query": "pgvector",
	})
	if code != http.StatusBadRequest {
		t.Fatalf("invalid search form = %d, want 400", code)
	}

	// 6. Secret in document title returns 422 before embedding, and trailing JSON returns 400.
	inf.embedErr = errors.New("embedder must not run before secret scan")
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/documents", map[string]any{
		"project":  "krakozhia",
		"name":     "secret-title-doc",
		"doc_type": "spec",
		"title":    "Token " + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
		"content":  "# Clean\n\nBody.\n",
	})
	inf.embedErr = nil
	if code != http.StatusUnprocessableEntity {
		t.Fatalf("secret in document title = %d, want 422", code)
	}

	req, err := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/v1/search", strings.NewReader(`{"query":"pgvector"}{"extra":true}`))
	if err != nil {
		t.Fatalf("new trailing json request: %v", err)
	}
	req.Header.Set("Authorization", "Bearer "+token)
	req.Header.Set("Content-Type", "application/json")
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("do trailing json request: %v", err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusBadRequest {
		t.Fatalf("trailing JSON status = %d, want 400", resp.StatusCode)
	}
}

func TestSearchRerankLogOddsGraphBoostAndPostDedupe(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()

	vec := make([]float32, 1024)
	vec[0] = 1.0

	// 1. Multi-chunk document: chunk #0 has stronger lexical match, chunk #1 has exact rerank answer.
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "multi-sec",
		DocType: "spec",
		Title:   "pgvector Multi Section",
		Content: "# pgvector Multi Section\n\n## Overview\npgvector overview summary.\n\n## Exact Answer\nDetailed HNSW tuning answer.\n",
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "pgvector Multi Section > Overview", Content: "pgvector pgvector overview summary."}, Embedding: vec},
			{Section: chunk.Section{Index: 1, HeadingPath: "pgvector Multi Section > Exact Answer", Content: "Detailed HNSW tuning answer."}, Embedding: vec},
		},
	}); err != nil {
		t.Fatalf("SaveDocument multi-sec: %v", err)
	}

	// 2. Two docs to test sigmoid saturation resistance (7-day-old logit 7.0 vs today logit 5.0).
	for _, item := range []struct {
		name  string
		title string
	}{
		{name: "strong-older", title: "Strong Older pgvector"},
		{name: "weaker-newer", title: "Weaker Newer pgvector"},
	} {
		if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    item.name,
			DocType: "spec",
			Title:   item.title,
			Content: "# " + item.title + "\n\npgvector calibration body.\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: item.title, Content: "pgvector calibration body."}, Embedding: vec},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", item.name, err)
		}
	}
	if err := st.Exec(ctx, `UPDATE documents SET updated_at = NOW() - INTERVAL '7 days' WHERE id = 'krakozhia/strong-older'`); err != nil {
		t.Fatalf("age strong-older: %v", err)
	}

	// 3. Graph boost survival under equal rerank logits: linked-peer vs identical unlinked-peer.
	for _, item := range []struct {
		name  string
		title string
	}{
		{name: "anchor-doc", title: "Anchor pgvector"},
		{name: "linked-peer", title: "Peer Alpha pgvector"},
		{name: "unlinked-peer", title: "Peer Beta pgvector"},
	} {
		if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    item.name,
			DocType: "spec",
			Title:   item.title,
			Content: "# " + item.title + "\n\npgvector peer body.\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: item.title, Content: "pgvector peer body."}, Embedding: vec},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", item.name, err)
		}
	}
	if err := st.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc",
		SourceID:   "krakozhia/linked-peer",
		TargetKind: "doc",
		TargetID:   "krakozhia/anchor-doc",
		Relation:   "related_to",
		Note:       "linked to anchor",
	}); err != nil {
		t.Fatalf("AddRecordLink: %v", err)
	}

	inf := &fakeInference{}
	const token = "logodds-tok"
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     token,
		Version:   "test",
	})
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	// Check 1: Post-rerank DedupeDocs lets cross-encoder promote chunk #1 of multi-sec over chunk #0.
	inf.rerankFn = func(_ string, docs []string) ([]inference.RerankResult, error) {
		out := make([]inference.RerankResult, len(docs))
		for i, d := range docs {
			score := -2.0
			if strings.Contains(d, "Detailed HNSW tuning answer") {
				score = 6.0
			} else if strings.Contains(d, "overview summary") {
				score = 1.0
			}
			out[i] = inference.RerankResult{Index: i, Score: score}
		}
		return out, nil
	}
	code, body := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":        "hybrid",
		"query":       "pgvector",
		"kind":        "doc",
		"limit":       1,
		"dedupe_docs": true,
		"rerank":      true,
	})
	if code != http.StatusOK {
		t.Fatalf("post-dedupe rerank = %d (%s)", code, body)
	}
	var res server.SearchResponse
	if err := json.Unmarshal(body, &res); err != nil {
		t.Fatalf("decode post-dedupe: %v", err)
	}
	if len(res.Hits) != 1 || res.Hits[0].ID != "krakozhia/multi-sec#1" {
		t.Fatalf("post-rerank dedupe top hit = %+v, want krakozhia/multi-sec#1", res.Hits)
	}

	// Check 2: Log-odds avoids sigmoid saturation (7d-old logit 7.0 outranks today logit 5.0)
	// AND preserves GraphLinkBoost on equal logits (linked-peer outranks unlinked-peer).
	inf.rerankFn = func(_ string, docs []string) ([]inference.RerankResult, error) {
		out := make([]inference.RerankResult, len(docs))
		for i, d := range docs {
			score := -1.0
			switch {
			case strings.Contains(d, "Strong Older"):
				score = 7.0
			case strings.Contains(d, "Weaker Newer"):
				score = 5.0
			case strings.Contains(d, "Anchor pgvector"):
				score = 4.0
			case strings.Contains(d, "Peer Alpha"), strings.Contains(d, "Peer Beta"):
				score = 3.0
			}
			out[i] = inference.RerankResult{Index: i, Score: score}
		}
		return out, nil
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":        "hybrid",
		"query":       "pgvector",
		"kind":        "doc",
		"limit":       6,
		"dedupe_docs": true,
		"rerank":      true,
	})
	if code != http.StatusOK {
		t.Fatalf("log-odds rerank = %d (%s)", code, body)
	}
	if err := json.Unmarshal(body, &res); err != nil {
		t.Fatalf("decode log-odds: %v", err)
	}
	pos := map[string]int{}
	for i, h := range res.Hits {
		pos[h.DocumentID] = i
	}
	if pos["krakozhia/strong-older"] >= pos["krakozhia/weaker-newer"] {
		t.Fatalf("strong-older (logit 7.0, 7d old) ranked behind weaker-newer (logit 5.0, today): %+v", res.Hits)
	}
	if pos["krakozhia/linked-peer"] >= pos["krakozhia/unlinked-peer"] {
		t.Fatalf("linked-peer (graph boosted) ranked behind unlinked-peer on equal logits: %+v", res.Hits)
	}

	// Check 3: Single-hit search with rerank=true still runs the cross-encoder so RerankScore is populated.
	inf.rerankFn = func(_ string, docs []string) ([]inference.RerankResult, error) {
		return []inference.RerankResult{{Index: 0, Score: -3.25}}, nil
	}
	callsBeforeSingle := inf.rerankCalls
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/search", map[string]any{
		"form":   "text",
		"query":  "Strong Older",
		"kind":   "doc",
		"limit":  5,
		"rerank": true,
	})
	if code != http.StatusOK {
		t.Fatalf("single-hit rerank = %d (%s)", code, body)
	}
	if err := json.Unmarshal(body, &res); err != nil {
		t.Fatalf("decode single-hit rerank: %v", err)
	}
	if inf.rerankCalls != callsBeforeSingle+1 {
		t.Fatalf("single-hit rerank calls = %d, want %d", inf.rerankCalls, callsBeforeSingle+1)
	}
	if len(res.Hits) != 1 || res.Hits[0].RerankScore == nil || *res.Hits[0].RerankScore != -3.25 {
		t.Fatalf("single-hit rerank Hits = %+v, want 1 hit with RerankScore -3.25", res.Hits)
	}
}

func TestDocumentHistoricalSectionReadAndUnchangedEmbedSkip(t *testing.T) {
	st := openServerTestStore(t)
	embedCalls := 0
	inf := &fakeInference{
		embedFn: func(text string) []float32 {
			embedCalls++
			v := make([]float32, 1024)
			v[0] = 1.0
			return v
		},
	}
	const token = "hist-tok"
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     token,
		Version:   "test",
	})
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	// Save rev 1 and rev 2.
	code, body := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/documents", map[string]any{
		"project":  "krakozhia",
		"name":     "hist-doc",
		"doc_type": "spec",
		"content":  "# History\n\n## Alpha\nRevision one body.\n",
	})
	if code != http.StatusOK {
		t.Fatalf("save rev1 = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/documents", map[string]any{
		"project":  "krakozhia",
		"name":     "hist-doc",
		"doc_type": "spec",
		"content":  "# History\n\n## Alpha\nRevision two replacement body.\n",
	})
	if code != http.StatusOK {
		t.Fatalf("save rev2 = %d (%s)", code, body)
	}

	// Unchanged repeat save skips redundant EmbedDocuments calls.
	callsBeforeRepeat := embedCalls
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/documents", map[string]any{
		"project":  "krakozhia",
		"name":     "hist-doc",
		"doc_type": "spec",
		"content":  "# History\n\n## Alpha\nRevision two replacement body.\n",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"unchanged":true`) {
		t.Fatalf("unchanged repeat save = %d (%s)", code, body)
	}
	if embedCalls != callsBeforeRepeat {
		t.Fatalf("unchanged repeat save invoked embedder %d times, want 0", embedCalls-callsBeforeRepeat)
	}

	// Fetching section #0 at revision=1 returns rev 1 text (not rev 2).
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/documents/get?id=krakozhia/hist-doc%230&revision=1", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "Revision one body.") || strings.Contains(string(body), "Revision two") {
		t.Fatalf("historical section rev1 = %d (%s)", code, body)
	}

	// Fetching section #0 at nonexistent revision=999 returns 404.
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/documents/get?id=krakozhia/hist-doc%230&revision=999", nil)
	if code != http.StatusNotFound {
		t.Fatalf("nonexistent historical section rev999 = %d (%s), want 404", code, body)
	}

	// Conflicting expected_revision skips redundant embedding calls and returns 409.
	callsBeforeConflict := embedCalls
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/documents", map[string]any{
		"project":           "krakozhia",
		"name":              "hist-doc",
		"doc_type":          "spec",
		"content":           "# History\n\n## Alpha\nRevision three candidate.\n",
		"expected_revision": 1,
	})
	if code != http.StatusConflict {
		t.Fatalf("conflicting expected_revision = %d, want 409", code)
	}
	if embedCalls != callsBeforeConflict {
		t.Fatalf("conflicting save invoked embedder %d times, want 0", embedCalls-callsBeforeConflict)
	}

	// Unchanged repeat save repairs missing chunk embeddings after an earlier inference outage.
	if err := st.Exec(t.Context(), `UPDATE chunks SET embedding = NULL WHERE document_id = 'krakozhia/hist-doc'`); err != nil {
		t.Fatalf("clear chunk embedding: %v", err)
	}
	callsBeforeRepair := embedCalls
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/documents", map[string]any{
		"project":  "krakozhia",
		"name":     "hist-doc",
		"doc_type": "spec",
		"content":  "# History\n\n## Alpha\nRevision two replacement body.\n",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"unchanged":true`) {
		t.Fatalf("repair repeat save = %d (%s)", code, body)
	}
	if embedCalls == callsBeforeRepair {
		t.Fatalf("expected repeat save with missing embeddings to call embedder")
	}
	repairedChunks, err := st.ListChunks(t.Context(), "krakozhia/hist-doc")
	if err != nil || len(repairedChunks) != 1 || !repairedChunks[0].HasEmbedding {
		t.Fatalf("repaired chunks = %+v, err=%v", repairedChunks, err)
	}
}

func TestIngestChatsTriggersAsyncGitHubSyncForNewTrackedRepo(t *testing.T) {
	st := openServerTestStore(t)
	now := time.Now().UTC().Truncate(time.Second)
	recentOpen := now.Add(-1 * time.Hour).Format(time.RFC3339)

	var mu sync.Mutex
	var requestedRepos []string

	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Query     string         `json:"query"`
			Variables map[string]any `json:"variables"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		owner, _ := req.Variables["owner"].(string)
		name, _ := req.Variables["name"].(string)
		if owner != "" && name != "" {
			mu.Lock()
			requestedRepos = append(requestedRepos, owner+"/"+name)
			mu.Unlock()
		}

		w.Header().Set("Content-Type", "application/json")
		switch {
		case strings.Contains(req.Query, "hasDiscussionsEnabled"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"name":                  name,
						"nameWithOwner":         owner + "/" + name,
						"description":           "Tracked project repo",
						"isPrivate":             false,
						"isArchived":            false,
						"hasDiscussionsEnabled": false,
						"pushedAt":              recentOpen,
						"issues":                map[string]any{"totalCount": 1},
						"pullRequests":          map[string]any{"totalCount": 0},
					},
				},
			})
		case strings.Contains(req.Query, "milestones("):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"milestones": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{},
						},
					},
				},
			})
		case strings.Contains(req.Query, "pullRequests(states:"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [OPEN]"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{
								{
									"number":           40,
									"state":            "OPEN",
									"title":            "Async chat-triggered repo sync",
									"body":             "Sync repo immediately when first chat arrives.",
									"url":              "https://github.com/" + owner + "/" + name + "/issues/40",
									"createdAt":        recentOpen,
									"updatedAt":        recentOpen,
									"labels":           map[string]any{"nodes": []map[string]any{}},
									"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
								},
							},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [CLOSED]"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{"nodes": []map[string]any{}},
					},
				},
			})
		}
	}))
	defer gqlSrv.Close()

	syncer := githubsync.New(githubsync.Config{
		Store:        st,
		Owners:       []string{"rapira-rs"},
		Repos:        []string{"rustatian/krakozhia"},
		DefaultToken: "tok-test",
		GraphQLURL:   gqlSrv.URL,
		Now:          func() time.Time { return now },
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	const token = "integration-bearer-token"
	srv := server.New(server.Config{
		Store:        st,
		Inference:    &fakeInference{},
		GitHubSyncer: syncer,
		Token:        token,
		Version:      "test",
	})
	defer srv.Close()
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	code, body := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/chats/ingest", map[string]any{
		"chats": []map[string]any{
			{
				"source_agent":   "claude",
				"external_id":    "sync-1",
				"project":        "krakozhia",
				"repo_full_name": "rustatian/krakozhia",
				"title":          "Tracked repo chat",
				"raw_excerpt":    "User: Track krakozhia repo.\nAssistant: Syncing now.",
			},
			{
				"source_agent":   "claude",
				"external_id":    "sync-2",
				"project":        "untracked",
				"repo_full_name": "other/untracked",
				"title":          "Untracked repo chat",
				"raw_excerpt":    "User: Track other repo.\nAssistant: Ignored by allowlist.",
			},
		},
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"queued":2`) {
		t.Fatalf("POST /api/v1/chats/ingest = %d (%s)", code, body)
	}

	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	ticker := time.NewTicker(15 * time.Millisecond)
	defer ticker.Stop()

	var syncedRepo store.GitHubRepo
	for {
		repo, err := st.GetGitHubRepo(ctx, "rustatian/krakozhia")
		if err == nil && repo.SyncHash != "" {
			syncedRepo = repo
			break
		}
		select {
		case <-ctx.Done():
			t.Fatalf("timed out waiting for async SyncRepo(rustatian/krakozhia): last=%+v err=%v", repo, err)
		case <-ticker.C:
		}
	}
	if syncedRepo.Project != "krakozhia" {
		t.Fatalf("syncedRepo = %+v", syncedRepo)
	}
	if _, err := st.GetGitHubRepo(ctx, "other/untracked"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("GetGitHubRepo(other/untracked) err = %v, want store.ErrNotFound", err)
	}

	mu.Lock()
	reqs := slices.Clone(requestedRepos)
	mu.Unlock()
	if len(reqs) == 0 {
		t.Fatalf("expected GraphQL requests for rustatian/krakozhia")
	}
	for _, r := range reqs {
		if r != "rustatian/krakozhia" {
			t.Fatalf("unexpected GraphQL request for %q in %v", r, reqs)
		}
	}

	// Second ingest with Chats + ProjectRepos for an already-synced repo skips SyncRepo and queues distill_project_roadmap.
	reqsBefore := len(reqs)
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/chats/ingest", map[string]any{
		"project_repos": []map[string]any{
			{
				"project":        "core",
				"repo_full_name": "rustatian/krakozhia",
			},
		},
		"chats": []map[string]any{
			{
				"source_agent":   "claude",
				"external_id":    "sync-3",
				"project":        "core",
				"repo_full_name": "rustatian/krakozhia",
				"title":          "Map synced repo to new chat project",
				"raw_excerpt":    "User: Link core to synced repo.\nAssistant: Roadmap queued.",
			},
		},
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"queued":1`) {
		t.Fatalf("second POST /api/v1/chats/ingest = %d (%s)", code, body)
	}
	jobs, err := st.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Project: "core", Limit: 20})
	if err != nil {
		t.Fatalf("ListEnrichmentJobs(core): %v", err)
	}
	if !slices.ContainsFunc(jobs, func(j store.EnrichmentJob) bool {
		return j.JobType == "distill_project_roadmap" && j.TargetID == "core"
	}) {
		t.Fatalf("expected distill_project_roadmap job for core after chats-before-project_repos ingest, got %+v", jobs)
	}
	mu.Lock()
	reqsAfter := len(requestedRepos)
	mu.Unlock()
	if reqsAfter != reqsBefore {
		t.Fatalf("already-synced repo triggered extra GraphQL requests: before=%d after=%d", reqsBefore, reqsAfter)
	}
}

func TestServerLearningCandidateGateAndDedup(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()

	unitBasis := func(idx int) []float32 {
		v := make([]float32, 1024)
		v[idx] = 1.0
		return v
	}
	blendBasis := func(idxA int, a float32, idxB int, b float32) []float32 {
		v := make([]float32, 1024)
		v[idxA] = a
		v[idxB] = b
		return v
	}

	var embedCalls int
	var embedMu sync.Mutex
	inf := &fakeInference{
		embedFn: func(text string) []float32 {
			embedMu.Lock()
			embedCalls++
			embedMu.Unlock()
			lower := strings.ToLower(text)
			switch {
			case strings.Contains(lower, "semantic near duplicate of named structs"):
				return blendBasis(10, 0.99, 11, 0.141) // cosine dist ~0.01 <= 0.14
			case strings.Contains(lower, "named structs"):
				return unitBasis(10)
			case strings.Contains(lower, "distinct rust rule beyond threshold"):
				return blendBasis(10, 0.80, 12, 0.60) // cosine dist = 0.20 > 0.14
			case strings.Contains(lower, "switch case"):
				return unitBasis(20)
			case strings.Contains(lower, "dismissed task"):
				return unitBasis(30)
			case strings.Contains(lower, "parallel race rule"):
				return unitBasis(40)
			case strings.Contains(lower, "gpg-sign git commits"):
				return blendBasis(50, 0.99, 51, 0.141) // cosine dist ~0.01 <= 0.14 to GI rule
			case strings.Contains(lower, "sign every git commit"):
				return unitBasis(50)
			default:
				return unitBasis(60)
			}
		},
	}

	const token = "learning-gate-tok"
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     token,
		Version:   "test",
	})
	defer srv.Close()
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	// Seed global instructions so MCP save_learning blocks proposals already covered in global instructions.
	if _, err := st.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD:   "## Git\n- Always sign every git commit with -s -S.\n",
		SourceAgent: "cli",
	}); err != nil {
		t.Fatalf("SaveGlobalInstructions: %v", err)
	}

	// Seed one active learning and one rejected learning via REST so embeddings are populated on write.
	code, body := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":           "prefer-named-structs-rust",
		"languages":    []string{"rust"},
		"category":     "engineering",
		"title":        "Prefer private named structs over tuples",
		"content":      "Use private named structs for multi-field results in Rust.",
		"source_agent": "cli",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"status":"active"`) {
		t.Fatalf("REST seed active = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":           "dismissed-task-rule",
		"project":      "roadrunner",
		"category":     "workflow",
		"title":        "Hold compression docs PR until release",
		"content":      "Do not merge this dismissed task PR before v3.5.0.",
		"status":       "rejected",
		"source_agent": "cli",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"status":"rejected"`) {
		t.Fatalf("REST seed rejected = %d (%s)", code, body)
	}

	// Both REST-saved learnings must already be embedded immediately on write.
	unembedded, err := st.ListUnembeddedLearnings(ctx, 20)
	if err != nil || len(unembedded) != 0 {
		t.Fatalf("ListUnembeddedLearnings after REST save = %+v, err=%v; want 0", unembedded, err)
	}

	// REST secret scan must happen BEFORE calling EmbedDocument.
	embedMu.Lock()
	callsBeforeSecret := embedCalls
	embedMu.Unlock()
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":       "secret-before-embed",
		"category": "style",
		"title":    "Secret check",
		"content":  "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
	})
	if code != http.StatusUnprocessableEntity {
		t.Fatalf("REST secret learning = %d, want 422", code)
	}
	embedMu.Lock()
	callsAfterSecret := embedCalls
	embedMu.Unlock()
	if callsAfterSecret != callsBeforeSecret {
		t.Fatalf("EmbedDocument called on secret learning: before=%d after=%d", callsBeforeSecret, callsAfterSecret)
	}

	// REST updating existing learning by its own ID succeeds (no self-conflict).
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":           "prefer-named-structs-rust",
		"languages":    []string{"rust"},
		"category":     "engineering",
		"title":        "Prefer private named structs over tuples",
		"content":      "Use private named structs for multi-field results in Rust; avoid opaque tuples.",
		"source_agent": "cli",
	})
	if code != http.StatusOK {
		t.Fatalf("REST self-update = %d (%s), want 200", code, body)
	}

	// REST duplicate under a different ID returns 409 Conflict (exact normalized title and semantic near-duplicate).
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":       "rapira-named-structs-dup",
		"project":  "rapira",
		"category": "engineering",
		"title":    "  PREFER   private named structs over tuples \n",
		"content":  "Different body text but identical normalized title.",
	})
	if code != http.StatusConflict || !strings.Contains(string(body), "prefer-named-structs-rust") {
		t.Fatalf("REST duplicate title = %d (%s), want 409 naming existing ID", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings", map[string]any{
		"id":       "rapira-rest-semantic-dup",
		"project":  "rapira",
		"category": "engineering",
		"title":    "Avoid anonymous tuples in Rust",
		"content":  "REST semantic near duplicate of named structs rule.",
	})
	if code != http.StatusConflict || !strings.Contains(string(body), "prefer-named-structs-rust") || !strings.Contains(string(body), "cosine_distance=0.010") {
		t.Fatalf("REST semantic duplicate = %d (%s), want 409 with cosine_distance=0.010", code, body)
	}

	// Connect MCP client and verify save_learning schema omits status and enforces candidate-only writes.
	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "0.1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint:             ts.URL + "/mcp",
		HTTPClient:           &http.Client{Transport: bearerTransport{token: token}},
		DisableStandaloneSSE: true,
	}, nil)
	if err != nil {
		t.Fatalf("MCP Connect: %v", err)
	}
	defer func() { _ = session.Close() }()

	toolsRes, err := session.ListTools(ctx, &mcp.ListToolsParams{})
	if err != nil {
		t.Fatalf("MCP ListTools: %v", err)
	}
	toolIdx := slices.IndexFunc(toolsRes.Tools, func(tool *mcp.Tool) bool {
		return tool.Name == "save_learning"
	})
	if toolIdx < 0 {
		t.Fatalf("save_learning tool missing")
	}
	rawSchema, _ := json.Marshal(toolsRes.Tools[toolIdx].InputSchema)
	if strings.Contains(string(rawSchema), `"status"`) {
		t.Fatalf("MCP save_learning schema must not expose status field: %s", rawSchema)
	}

	mcpCases := []struct {
		name        string
		args        map[string]any
		wantErr     bool
		wantContain string
	}{
		{
			name: "new MCP learning always saves as candidate",
			args: map[string]any{
				"id":           "prefer-switch-case-go",
				"languages":    []string{"go"},
				"category":     "style",
				"title":        "Prefer switch case over if-else",
				"content":      "Use switch case with default instead of long if-else chains.",
				"evidence":     "User correction",
				"source_agent": "opencode",
			},
			wantErr:     false,
			wantContain: `"status":"candidate"`,
		},
		{
			name: "updating existing candidate by same id stays candidate and merges evidence",
			args: map[string]any{
				"id":           "prefer-switch-case-go",
				"languages":    []string{"go"},
				"category":     "style",
				"title":        "Prefer switch case over if-else",
				"content":      "Use switch case with default instead of long if-else chains.",
				"evidence":     "Second confirmation",
				"source_agent": "opencode",
			},
			wantErr:     false,
			wantContain: "Second confirmation",
		},
		{
			name: "cannot overwrite existing active learning by same id",
			args: map[string]any{
				"id":       "prefer-named-structs-rust",
				"category": "engineering",
				"title":    "Overwritten active",
				"content":  "Attempted overwrite of active learning.",
			},
			wantErr:     true,
			wantContain: "prefer-named-structs-rust",
		},
		{
			name: "cannot overwrite existing rejected learning by same id",
			args: map[string]any{
				"id":       "dismissed-task-rule",
				"category": "workflow",
				"title":    "Overwritten rejected",
				"content":  "Attempted overwrite of rejected learning.",
			},
			wantErr:     true,
			wantContain: "rejected",
		},
		{
			name: "cross-project exact duplicate of rejected learning blocked",
			args: map[string]any{
				"id":       "docs-hold-compression-copy",
				"project":  "docs",
				"category": "workflow",
				"title":    "Hold compression docs PR until release",
				"content":  "Different text matching rejected title.",
			},
			wantErr:     true,
			wantContain: "dismissed-task-rule",
		},
		{
			name: "passing disallowed status field to MCP save_learning rejected by schema",
			args: map[string]any{
				"id":       "attempted-active-mcp",
				"category": "style",
				"title":    "Attempted active status via MCP",
				"content":  "Schema should reject status field.",
				"status":   "active",
			},
			wantErr:     true,
			wantContain: "status",
		},
		{
			name: "semantic near duplicate within 0.14 blocked across projects",
			args: map[string]any{
				"id":       "rapira-semantic-dup",
				"project":  "rapira",
				"category": "engineering",
				"title":    "Avoid multi-field tuples",
				"content":  "This is a semantic near duplicate of named structs rule.",
			},
			wantErr:     true,
			wantContain: "cosine_distance=0.010",
		},
		{
			name: "distinct rule beyond 0.14 threshold succeeds as candidate and reports soft similar overlap",
			args: map[string]any{
				"id":       "rust-distinct-rule",
				"category": "engineering",
				"title":    "Keep FFI boundaries minimal",
				"content":  "A distinct rust rule beyond threshold is accepted.",
			},
			wantErr:     false,
			wantContain: `"prefer-named-structs-rust"`,
		},
		{
			name: "rule already covered by global instructions within 0.14 is blocked",
			args: map[string]any{
				"id":       "gpg-sign-commits-mcp",
				"category": "workflow",
				"title":    "GPG-sign git commits",
				"content":  "Always GPG-sign git commits using -s -S.",
			},
			wantErr:     true,
			wantContain: "global instructions",
		},
	}

	for _, tc := range mcpCases {
		t.Run(tc.name, func(t *testing.T) {
			res, callErr := session.CallTool(ctx, &mcp.CallToolParams{
				Name:      "save_learning",
				Arguments: tc.args,
			})
			if tc.wantErr {
				if callErr == nil && (res == nil || !res.IsError) {
					t.Fatalf("expected MCP error, got res=%+v", res)
				}
				raw, _ := json.Marshal(res)
				errText := string(raw)
				if callErr != nil {
					errText += callErr.Error()
				}
				if tc.wantContain != "" && !strings.Contains(errText, tc.wantContain) {
					t.Fatalf("error %q missing %q", errText, tc.wantContain)
				}
				return
			}
			if callErr != nil || res.IsError {
				t.Fatalf("unexpected MCP error: res=%+v err=%v", res, callErr)
			}
			raw, _ := json.Marshal(res.StructuredContent)
			if tc.wantContain != "" && !strings.Contains(string(raw), tc.wantContain) {
				t.Fatalf("response %s missing %q", raw, tc.wantContain)
			}
		})
	}

	// Parallel MCP save_learning calls across 3 projects with identical content create exactly 1 candidate.
	projects := []string{"compression", "roadrunner", "docs"}
	var (
		wg        sync.WaitGroup
		raceMu    sync.Mutex
		succeeded int
		rejected  int
	)
	for _, proj := range projects {
		wg.Go(func() {
			res, callErr := session.CallTool(ctx, &mcp.CallToolParams{
				Name: "save_learning",
				Arguments: map[string]any{
					"id":       proj + "-parallel-race-rule",
					"project":  proj,
					"category": "engineering",
					"title":    "Parallel race rule title",
					"content":  "Parallel race rule content.",
				},
			})
			raceMu.Lock()
			defer raceMu.Unlock()
			if callErr != nil || (res != nil && res.IsError) {
				rejected++
				return
			}
			succeeded++
		})
	}
	wg.Wait()
	if succeeded != 1 || rejected != 2 {
		t.Fatalf("parallel cross-project save_learning: succeeded=%d rejected=%d, want 1 and 2", succeeded, rejected)
	}

	// When inference is offline, exact text dedup still blocks duplicates and unique writes still succeed.
	inf.embedErr = errors.New("inference offline")
	defer func() { inf.embedErr = nil }()

	offlineRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_learning",
		Arguments: map[string]any{
			"id":       "offline-unique-rule",
			"category": "workflow",
			"title":    "Offline exact dedup test",
			"content":  "Still works when embeddings are unavailable.",
		},
	})
	if err != nil || offlineRes.IsError {
		t.Fatalf("offline unique save_learning = %+v, err=%v", offlineRes, err)
	}
	offlineDupRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_learning",
		Arguments: map[string]any{
			"id":       "offline-dup-rule",
			"project":  "rapira",
			"category": "workflow",
			"title":    "Different title offline",
			"content":  "  still works when embeddings are unavailable. ",
		},
	})
	if err == nil && (offlineDupRes == nil || !offlineDupRes.IsError) {
		t.Fatalf("offline exact content duplicate unexpectedly succeeded: %+v", offlineDupRes)
	}

	// REST POST /api/v1/learnings/merge consolidates two candidates and blocks non-candidate merges.
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/merge", map[string]any{
		"source_id": "offline-unique-rule",
		"target_id": "rust-distinct-rule",
	})
	if code != http.StatusOK || !strings.Contains(string(body), `"id":"rust-distinct-rule"`) {
		t.Fatalf("REST merge candidates = %d (%s), want 200 with target id", code, body)
	}
	if _, err := st.GetLearning(ctx, "offline-unique-rule"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("merged source learning should be deleted, got err=%v", err)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/learnings/merge", map[string]any{
		"source_id": "rust-distinct-rule",
		"target_id": "prefer-named-structs-rust",
	})
	if code != http.StatusConflict {
		t.Fatalf("REST merge into active = %d, want 409", code)
	}
}
