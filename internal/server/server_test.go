package server_test

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"hash/fnv"
	"log/slog"
	"math"
	"net/http"
	"net/http/httptest"
	"os"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/inference"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type fakeInference struct {
	healthErr      error
	embedErr       error
	embedCalls     atomic.Int64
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
	f.embedCalls.Add(1)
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
	for i := range slices.Backward(docs) {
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
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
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
		cleanCtx, cleanCancel := context.WithTimeout(context.WithoutCancel(t.Context()), 15*time.Second)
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
	"get_github_item",
	"get_global_instructions",
	"get_learnings",
	"get_note",
	"get_resources",
	"get_review",
	"get_review_comments",
	"get_review_findings",
	"get_tutorial",
	"get_tutorial_comments",
	"list_documents",
	"list_github_items",
	"list_github_repos",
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
	emptyTokenSrv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "",
		Version:   "test",
	})
	h := srv.Handler()
	emptyTokenH := emptyTokenSrv.Handler()

	cases := []struct {
		name       string
		handler    http.Handler
		method     string
		path       string
		authHeader string
		wantStatus int
		wantAuthOK bool
	}{
		{
			name:       "healthz requires no auth",
			handler:    h,
			method:     http.MethodGet,
			path:       "/healthz",
			wantStatus: http.StatusServiceUnavailable, // store is nil, proves auth did not block
		},
		{
			name:       "missing authorization header rejected",
			handler:    h,
			method:     http.MethodPost,
			path:       "/mcp",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "wrong token rejected",
			handler:    h,
			method:     http.MethodPost,
			path:       "/mcp",
			authHeader: "Bearer wrong",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "basic scheme rejected",
			handler:    h,
			method:     http.MethodPost,
			path:       "/mcp",
			authHeader: "Basic dXNlcjpwYXNz",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "empty server token rejected",
			handler:    emptyTokenH,
			method:     http.MethodPost,
			path:       "/mcp",
			authHeader: "Bearer ",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "valid bearer token passes auth check",
			handler:    h,
			method:     http.MethodPost,
			path:       "/mcp",
			authHeader: "Bearer secret-token-123",
			wantAuthOK: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequestWithContext(t.Context(), tc.method, tc.path, http.NoBody)
			if tc.authHeader != "" {
				req.Header.Set("Authorization", tc.authHeader)
			}
			rec := httptest.NewRecorder()
			tc.handler.ServeHTTP(rec, req)
			if tc.wantAuthOK {
				if rec.Code == http.StatusUnauthorized {
					t.Fatalf("%s %s unexpectedly returned 401 (body=%s)", tc.method, tc.path, rec.Body.String())
				}
				if got := rec.Header().Get("WWW-Authenticate"); got != "" {
					t.Fatalf("unexpected WWW-Authenticate header %q when auth passed", got)
				}
				return
			}
			if rec.Code != tc.wantStatus {
				t.Fatalf("%s %s status = %d, want %d (body=%s)", tc.method, tc.path, rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantStatus == http.StatusUnauthorized && rec.Header().Get("WWW-Authenticate") == "" {
				t.Fatalf("expected WWW-Authenticate header on 401")
			}
		})
	}
}

func TestRemovedHTTPRoutesReturnNotFound(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "test-token",
		Version:   "test",
	})
	t.Cleanup(srv.Close)
	h := srv.Handler()

	cases := []struct {
		name   string
		method string
		path   string
	}{
		{name: "root_webui", method: http.MethodGet, path: "/"},
		{name: "reviews_page", method: http.MethodGet, path: "/reviews"},
		{name: "tutorials_page", method: http.MethodGet, path: "/tutorials"},
		{name: "legacy_rest_search", method: http.MethodPost, path: "/api/v1/search"},
		{name: "legacy_rest_reviews", method: http.MethodGet, path: "/api/v1/reviews"},
		{name: "legacy_htmx_jobs", method: http.MethodGet, path: "/ui/htmx/jobs"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(tc.method, tc.path, http.NoBody)
			req.Header.Set("Authorization", "Bearer test-token")
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != http.StatusNotFound {
				t.Fatalf("%s %s status = %d, want 404", tc.method, tc.path, rec.Code)
			}
		})
	}
}

func TestPublicURLPreservedThroughConstructors(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name         string
		cfgPublicURL string
		wantPublic   string
		wantReview   string
		wantTutorial string
	}{
		{
			name:         "empty_defaults_to_krakozhia_scheme",
			cfgPublicURL: "",
			wantPublic:   "",
			wantReview:   "krakozhia://reviews/rev_1",
			wantTutorial: "krakozhia://tutorials/tut_1",
		},
		{
			name:         "explicit_krakozhia_scheme_preserved",
			cfgPublicURL: "krakozhia://",
			wantPublic:   "krakozhia://",
			wantReview:   "krakozhia://reviews/rev_1",
			wantTutorial: "krakozhia://tutorials/tut_1",
		},
		{
			name:         "uppercase_krakozhia_scheme_normalized",
			cfgPublicURL: "  KRAKOZHIA:// ",
			wantPublic:   "krakozhia://",
			wantReview:   "krakozhia://reviews/rev_1",
			wantTutorial: "krakozhia://tutorials/tut_1",
		},
		{
			name:         "https_trailing_slash_trimmed",
			cfgPublicURL: "https://kb.example.com/",
			wantPublic:   "https://kb.example.com",
			wantReview:   "https://kb.example.com/reviews/rev_1",
			wantTutorial: "https://kb.example.com/tutorials/tut_1",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			srv := server.New(server.Config{
				PublicURL: tc.cfgPublicURL,
				Token:     "tok",
				Version:   "test",
			})
			t.Cleanup(srv.Close)
			if got := srv.PublicURL(); got != tc.wantPublic {
				t.Fatalf("PublicURL() = %q, want %q", got, tc.wantPublic)
			}
			if got := srv.Reviews().ReviewURL("rev_1"); got != tc.wantReview {
				t.Fatalf("ReviewURL() = %q, want %q", got, tc.wantReview)
			}
			if got := srv.Tutorials().TutorialURL("tut_1"); got != tc.wantTutorial {
				t.Fatalf("TutorialURL() = %q, want %q", got, tc.wantTutorial)
			}
		})
	}
}

func TestServerAndMCPIntegration(t *testing.T) {
	ctx := t.Context()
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

	// Secret detection returns *secrets.FindingsError.
	_, err = srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project: "krakozhia",
		Name:    "bad-doc",
		DocType: "spec",
		Content: "# Bad\n\n" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\n",
	})
	if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("secret doc err = %v, want *secrets.FindingsError", err)
	}

	// Save document, get chunk, verify optimistic revision check (ErrConflict), and verify missing is ErrNotFound.
	if _, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project:          "krakozhia",
		Name:             "arch",
		DocType:          "spec",
		Content:          "# Architecture\n\n## Database\nUses PostgreSQL with pgvector 0.8.7.\n\n## GPU\nUses RX 9070 XT.\n",
		SourceAgent:      "claude",
		ExpectedRevision: new(0),
	}); err != nil {
		t.Fatalf("SaveDocument arch: %v", err)
	}
	if _, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project:          "krakozhia",
		Name:             "arch",
		DocType:          "spec",
		Content:          "# Architecture\n\nConflicting write.\n",
		ExpectedRevision: new(0),
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("SaveDocument stale expected_revision err = %v, want store.ErrConflict", err)
	}
	chunkResp, err := srv.GetDocument(ctx, "krakozhia/arch#0", 0)
	if err != nil || chunkResp.Chunk == nil || !strings.Contains(chunkResp.Chunk.Content, "pgvector 0.8.7") {
		t.Fatalf("GetDocument chunk = %+v, err=%v", chunkResp, err)
	}
	if _, err := srv.GetDocument(ctx, "krakozhia/missing", 0); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("GetDocument missing err = %v, want store.ErrNotFound", err)
	}

	// Sync notes and verify hashes.
	syncNotesRes := srv.SyncNotes(ctx, api.SyncNotesRequest{
		Notes: []api.SaveNoteRequest{
			{
				ID:          "infra/gpu-note",
				Project:     "infra",
				NoteType:    "reference",
				Name:        "RX 9070 XT",
				Description: "Vulkan router mode on wodka-3",
				Content:     "Runs llama-server with pgvector embeddings.",
				SourceAgent: "claude",
			},
		},
	})
	if syncNotesRes.Written != 1 || len(syncNotesRes.Errors) != 0 {
		t.Fatalf("SyncNotes = %+v, want written=1 errors=0", syncNotesRes)
	}
	noteHashes, err := st.ListNoteHashes(ctx)
	if err != nil || noteHashes["infra/gpu-note"] == "" {
		t.Fatalf("ListNoteHashes = %v, err=%v; want infra/gpu-note", noteHashes, err)
	}

	// Chat session ingest and hashes.
	ingestRes := srv.IngestChats(ctx, api.IngestChatsRequest{
		Chats: []store.IngestChatInput{
			{
				SourceAgent: "claude",
				ExternalID:  "sess-42",
				Project:     "krakozhia",
				Title:       "Architecture discussion",
				RawExcerpt:  "User: Design chat sync.\nAssistant: Use async GPU distillation.",
			},
		},
	})
	if ingestRes.Queued != 1 || len(ingestRes.Errors) != 0 {
		t.Fatalf("IngestChats = %+v, want queued=1 errors=0", ingestRes)
	}
	chatHashes, err := st.ListChatHashes(ctx)
	if err != nil || chatHashes["claude:sess-42"] == "" {
		t.Fatalf("ListChatHashes = %v, err=%v; want claude:sess-42", chatHashes, err)
	}

	// Search hybrid + graceful fallback when inference fails.
	searchOut, err := srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:       "hybrid",
		Query:      "pgvector",
		DedupeDocs: true,
		Limit:      5,
	})
	if err != nil || !slices.ContainsFunc(searchOut.Hits, func(h store.SearchHit) bool { return h.ID == "krakozhia/arch#0" }) {
		t.Fatalf("SearchKnowledge hybrid = %+v, err=%v", searchOut, err)
	}

	inf.embedErr = errors.New("inference down")
	degradedOut, err := srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:  "hybrid",
		Query: "pgvector",
		Limit: 5,
	})
	inf.embedErr = nil
	if err != nil || !degradedOut.Degraded {
		t.Fatalf("degraded SearchKnowledge = %+v, err=%v; want degraded=true", degradedOut, err)
	}

	// Benchmarks validation + round-trip.
	if _, err := srv.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project: "krakozhia",
	}); err == nil {
		t.Fatalf("invalid benchmark unexpectedly succeeded")
	} else if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
		t.Fatalf("invalid benchmark err = %v, want httpx.BadRequestError", err)
	}

	baseBench, err := srv.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project:     "krakozhia",
		Suite:       "recall",
		Metric:      "p95_ms",
		Value:       200.0,
		Unit:        "ms",
		GitCommit:   "abc1234",
		Branch:      "main",
		Environment: "wodka",
		Status:      "baseline",
		Notes:       "initial run",
		DocumentID:  new("krakozhia/arch"),
		SourceAgent: "claude",
	})
	if err != nil {
		t.Fatalf("RecordBenchmark baseline: %v", err)
	}
	if baseBench.GitCommit != "abc1234" || baseBench.Branch != "main" || baseBench.Environment != "wodka" ||
		baseBench.Status != "baseline" || baseBench.Notes != "initial run" ||
		baseBench.DocumentID == nil || *baseBench.DocumentID != "krakozhia/arch" ||
		baseBench.SourceAgent != "claude" {
		t.Fatalf("baseline benchmark fields lost: %+v", baseBench)
	}

	impBench, err := srv.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project:     "krakozhia",
		Suite:       "recall",
		Metric:      "p95_ms",
		Value:       150.0,
		Unit:        "ms",
		BaselineID:  new(baseBench.ID),
		GitCommit:   "def5678",
		Branch:      "main",
		Environment: "wodka",
		Status:      "kept",
		Notes:       "tuned query",
		SourceAgent: "claude",
	})
	if err != nil {
		t.Fatalf("RecordBenchmark improved: %v", err)
	}
	if impBench.BaselineID == nil || *impBench.BaselineID != baseBench.ID {
		t.Fatalf("baseline_id = %v, want %d", impBench.BaselineID, baseBench.ID)
	}
	if impBench.DeltaPct == nil || *impBench.DeltaPct != -25.0 {
		t.Fatalf("delta_pct = %v, want -25", impBench.DeltaPct)
	}

	// Global instructions lifecycle: ErrNotFound before upload, FindingsError on secret, revisions, unchanged.
	if _, err := st.GetGlobalInstructions(ctx, 0); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("GetGlobalInstructions empty err = %v, want store.ErrNotFound", err)
	}
	_, err = srv.SaveGlobalInstructions(ctx, api.SaveGlobalInstructionsRequest{
		ContentMD: "token=" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\n",
	})
	if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("secret instructions err = %v, want *secrets.FindingsError", err)
	}
	giRev1, err := srv.SaveGlobalInstructions(ctx, api.SaveGlobalInstructionsRequest{
		ContentMD:   "## Global Rules\n- Use short sentences.\n",
		SourceAgent: "antigravity",
	})
	if err != nil || giRev1.Revision != 1 {
		t.Fatalf("SaveGlobalInstructions rev1 = %+v, err=%v", giRev1, err)
	}
	giUnchanged, err := srv.SaveGlobalInstructions(ctx, api.SaveGlobalInstructionsRequest{
		ContentMD:   "## Global Rules\n- Use short sentences.\n",
		SourceAgent: "antigravity",
	})
	if err != nil || !giUnchanged.Unchanged {
		t.Fatalf("SaveGlobalInstructions unchanged = %+v, err=%v", giUnchanged, err)
	}
	giRev2, err := srv.SaveGlobalInstructions(ctx, api.SaveGlobalInstructionsRequest{
		ContentMD:   "## Global Rules\n- Use short sentences.\n- Prove answers.\n",
		SourceAgent: "antigravity",
	})
	if err != nil || giRev2.Revision != 2 {
		t.Fatalf("SaveGlobalInstructions rev2 = %+v, err=%v", giRev2, err)
	}
	gotGIRev1, err := st.GetGlobalInstructions(ctx, 1)
	if err != nil || gotGIRev1.Revision != 1 || strings.Contains(gotGIRev1.ContentMD, "Prove answers") {
		t.Fatalf("GetGlobalInstructions rev1 = %+v, err=%v", gotGIRev1, err)
	}

	// Learnings lifecycle: validation, secret scan, default active filter, status=all, delete.
	hasLearning := func(rows []store.Learning, id string) bool {
		return slices.ContainsFunc(rows, func(l store.Learning) bool { return l.ID == id })
	}
	_, err = srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "bad status",
		Category: "style",
		Title:    "Bad",
		Content:  "Invalid id",
	}, false)
	if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
		t.Fatalf("invalid learning err = %v, want httpx.BadRequestError", err)
	}
	_, err = srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "secret-learning",
		Category: "style",
		Title:    "Secret",
		Content:  "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
	}, false)
	if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("secret learning err = %v, want *secrets.FindingsError", err)
	}
	savedLearn, err := srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "prefer-proven-answers",
		Category:    "discussion",
		Title:       "Prefer proven answers",
		Content:     "Verify answers against code, docs, or measurements.",
		Evidence:    "User feedback",
		SourceAgent: "antigravity",
	}, false)
	if err != nil || savedLearn.Status != store.LearningStatusActive || savedLearn.Warning != "" {
		t.Fatalf("SaveLearning 1 = %+v, err=%v", savedLearn, err)
	}
	longLearn, err := srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "long-rest-rule",
		Category: "workflow",
		Title:    "Long REST rule",
		Content:  strings.Repeat("x", store.MaxRecommendedLearningRunes+1),
	}, false)
	if err != nil || longLearn.Warning == "" || !strings.Contains(longLearn.Warning, "601 chars") {
		t.Fatalf("SaveLearning over-limit = %+v, err=%v", longLearn, err)
	}
	activeLearnings, err := srv.ListLearnings(ctx, store.LearningFilter{})
	if err != nil || !hasLearning(activeLearnings, "long-rest-rule") || !slices.ContainsFunc(activeLearnings, func(l store.Learning) bool {
		return l.ID == "prefer-proven-answers" && l.Evidence == "User feedback"
	}) {
		t.Fatalf("ListLearnings active after over-limit save = %+v, err=%v", activeLearnings, err)
	}
	if err := srv.DeleteLearning(ctx, "long-rest-rule"); err != nil {
		t.Fatalf("DeleteLearning long-rest-rule: %v", err)
	}
	if _, err := srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "old-rule",
		Category: "workflow",
		Title:    "Old rule",
		Content:  "Promoted into global instructions.",
		Status:   store.LearningStatusPromoted,
	}, false); err != nil {
		t.Fatalf("SaveLearning old-rule: %v", err)
	}
	activeLearnings, err = srv.ListLearnings(ctx, store.LearningFilter{})
	if err != nil || !hasLearning(activeLearnings, "prefer-proven-answers") || hasLearning(activeLearnings, "old-rule") {
		t.Fatalf("ListLearnings active = %+v, err=%v", activeLearnings, err)
	}
	allLearnings, err := srv.ListLearnings(ctx, store.LearningFilter{Status: "all"})
	if err != nil || !hasLearning(allLearnings, "prefer-proven-answers") || !hasLearning(allLearnings, "old-rule") {
		t.Fatalf("ListLearnings all = %+v, err=%v", allLearnings, err)
	}
	_, err = srv.ListLearnings(ctx, store.LearningFilter{Status: "bogus"})
	if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
		t.Fatalf("ListLearnings invalid status err = %v, want httpx.BadRequestError", err)
	}
	candLearn, err := srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "candidate-rule",
		Category: "workflow",
		Title:    "Candidate rule",
		Content:  "Wait for approval before activating.",
		Status:   store.LearningStatusCandidate,
	}, false)
	if err != nil || candLearn.Status != store.LearningStatusCandidate {
		t.Fatalf("SaveLearning candidate = %+v, err=%v", candLearn, err)
	}
	activeLearnings, err = srv.ListLearnings(ctx, store.LearningFilter{})
	if err != nil || hasLearning(activeLearnings, "candidate-rule") {
		t.Fatalf("ListLearnings default active unexpectedly included candidate = %+v, err=%v", activeLearnings, err)
	}
	candLearnings, err := srv.ListLearnings(ctx, store.LearningFilter{Status: store.LearningStatusCandidate})
	if err != nil || !hasLearning(candLearnings, "candidate-rule") {
		t.Fatalf("ListLearnings candidate = %+v, err=%v", candLearnings, err)
	}
	updated, err := srv.UpdateLearningStatus(ctx, api.UpdateLearningStatusRequest{
		ID:     "candidate-rule",
		Status: store.LearningStatusActive,
	})
	if err != nil || updated.Status != store.LearningStatusActive {
		t.Fatalf("UpdateLearningStatus active = %+v, err=%v", updated, err)
	}
	updated, err = srv.UpdateLearningStatus(ctx, api.UpdateLearningStatusRequest{
		ID:     "candidate-rule",
		Status: store.LearningStatusRejected,
	})
	if err != nil || updated.Status != store.LearningStatusRejected {
		t.Fatalf("UpdateLearningStatus rejected = %+v, err=%v", updated, err)
	}
	_, err = srv.UpdateLearningStatus(ctx, api.UpdateLearningStatusRequest{
		ID:     "candidate-rule",
		Status: "bogus",
	})
	if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
		t.Fatalf("UpdateLearningStatus invalid err = %v, want httpx.BadRequestError", err)
	}
	if _, err := srv.UpdateLearningStatus(ctx, api.UpdateLearningStatusRequest{
		ID:     "missing-rule",
		Status: store.LearningStatusActive,
	}); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("UpdateLearningStatus missing err = %v, want store.ErrNotFound", err)
	}
	updated, err = srv.UpdateLearningProject(ctx, api.UpdateLearningProjectRequest{
		ID:      "candidate-rule",
		Project: "krakozhia",
	})
	if err != nil || updated.Project != "krakozhia" {
		t.Fatalf("UpdateLearningProject = %+v, err=%v", updated, err)
	}
	projLearnings, err := srv.ListLearnings(ctx, store.LearningFilter{Status: store.LearningStatusRejected, Project: "krakozhia"})
	if err != nil || !hasLearning(projLearnings, "candidate-rule") {
		t.Fatalf("ListLearnings project=krakozhia = %+v, err=%v", projLearnings, err)
	}
	genLearnings, err := srv.ListLearnings(ctx, store.LearningFilter{Status: store.LearningStatusRejected, Project: "general"})
	if err != nil || hasLearning(genLearnings, "candidate-rule") {
		t.Fatalf("ListLearnings project=general unexpectedly included project learning = %+v, err=%v", genLearnings, err)
	}
	_, err = srv.UpdateLearningProject(ctx, api.UpdateLearningProjectRequest{
		ID:      "candidate-rule",
		Project: "bad/project",
	})
	if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
		t.Fatalf("UpdateLearningProject invalid err = %v, want httpx.BadRequestError", err)
	}
	if _, err := srv.UpdateLearningProject(ctx, api.UpdateLearningProjectRequest{
		ID:      "missing-rule",
		Project: "krakozhia",
	}); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("UpdateLearningProject missing err = %v, want store.ErrNotFound", err)
	}
	updated, err = srv.UpdateLearningLanguages(ctx, api.UpdateLearningLanguagesRequest{
		ID:        "candidate-rule",
		Languages: []string{"Golang", "c"},
	})
	if err != nil || !slices.Equal(updated.Languages, []string{"c", "go"}) {
		t.Fatalf("UpdateLearningLanguages = %+v, err=%v", updated, err)
	}
	goLearnings, err := srv.ListLearnings(ctx, store.LearningFilter{Status: store.LearningStatusRejected, Languages: []string{"go"}})
	if err != nil || !hasLearning(goLearnings, "candidate-rule") {
		t.Fatalf("ListLearnings languages=go = %+v, err=%v", goLearnings, err)
	}
	rustLearnings, err := srv.ListLearnings(ctx, store.LearningFilter{Status: store.LearningStatusRejected, Languages: []string{"rust"}})
	if err != nil || hasLearning(rustLearnings, "candidate-rule") {
		t.Fatalf("ListLearnings languages=rust unexpectedly matched = %+v, err=%v", rustLearnings, err)
	}
	goAgnosticLearnings, err := srv.ListLearnings(ctx, store.LearningFilter{
		Status:                  "all",
		Languages:               []string{"go"},
		IncludeLanguageAgnostic: true,
	})
	if err != nil || !hasLearning(goAgnosticLearnings, "candidate-rule") || !hasLearning(goAgnosticLearnings, "prefer-proven-answers") {
		t.Fatalf("ListLearnings languages=go include_agnostic = %+v, err=%v", goAgnosticLearnings, err)
	}
	agnosticLearnings, err := srv.ListLearnings(ctx, store.LearningFilter{Status: store.LearningStatusRejected, LanguageAgnosticOnly: true})
	if err != nil || hasLearning(agnosticLearnings, "candidate-rule") {
		t.Fatalf("ListLearnings language-agnostic unexpectedly matched = %+v, err=%v", agnosticLearnings, err)
	}
	if _, err := srv.ListLearnings(ctx, store.LearningFilter{Languages: []string{"bad/lang"}}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("ListLearnings invalid languages err = %v, want store.ErrInvalidInput", err)
	}
	_, err = srv.UpdateLearningLanguages(ctx, api.UpdateLearningLanguagesRequest{
		ID:        "candidate-rule",
		Languages: []string{"bad/lang"},
	})
	if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
		t.Fatalf("UpdateLearningLanguages invalid err = %v, want httpx.BadRequestError", err)
	}
	if _, err := srv.UpdateLearningLanguages(ctx, api.UpdateLearningLanguagesRequest{
		ID:        "missing-rule",
		Languages: []string{"go"},
	}); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("UpdateLearningLanguages missing err = %v, want store.ErrNotFound", err)
	}
	if err := srv.DeleteLearning(ctx, "candidate-rule"); err != nil {
		t.Fatalf("DeleteLearning candidate-rule: %v", err)
	}
	if err := srv.DeleteLearning(ctx, "old-rule"); err != nil {
		t.Fatalf("DeleteLearning old-rule: %v", err)
	}
	if err := srv.DeleteLearning(ctx, "old-rule"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("DeleteLearning missing err = %v, want store.ErrNotFound", err)
	}

	// MCP Streamable HTTP client end-to-end.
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

	// Approve both candidates via server method so subsequent get_learnings checks verify active filtering.
	for _, approveID := range []string{"discuss-proposals-critically", "krakozhia-only-rule"} {
		if _, err := srv.UpdateLearningStatus(ctx, api.UpdateLearningStatusRequest{
			ID:     approveID,
			Status: store.LearningStatusActive,
		}); err != nil {
			t.Fatalf("approve %s: %v", approveID, err)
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
		if _, err := srv.UpdateLearningStatus(ctx, api.UpdateLearningStatusRequest{
			ID:     approveID,
			Status: store.LearningStatusActive,
		}); err != nil {
			t.Fatalf("approve %s: %v", approveID, err)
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

	// Store and MCP find_related end-to-end (including linked benchmark and semantic neighbor).
	rel, err := st.FindRelated(ctx, "doc", "krakozhia/arch", 2, 5)
	if err != nil {
		t.Fatalf("FindRelated: %v", err)
	}
	hasEvidencedBy := slices.ContainsFunc(rel.GraphLinks, func(r store.RelatedRecord) bool {
		return r.Relation == "evidenced_by"
	})
	hasGPUNote := slices.ContainsFunc(rel.GraphLinks, func(r store.RelatedRecord) bool {
		return r.ID == "infra/gpu-note"
	}) || slices.ContainsFunc(rel.SemanticNeighbors, func(r store.RelatedRecord) bool {
		return r.ID == "infra/gpu-note"
	})
	if !hasEvidencedBy || !hasGPUNote {
		t.Fatalf("FindRelated = %+v, want evidenced_by link and infra/gpu-note", rel)
	}
	if _, err := st.FindRelated(ctx, "bogus", "krakozhia/arch", 2, 5); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("FindRelated invalid kind err = %v, want store.ErrInvalidInput", err)
	}
	if _, err := st.FindRelated(ctx, "doc", "krakozhia/missing", 2, 5); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("FindRelated missing err = %v, want store.ErrNotFound", err)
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

func TestProjectAliasesAndMerge(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()

	srv := server.New(server.Config{
		Store:     st,
		Inference: &fakeInference{},
		Token:     "tok",
		Version:   "test",
	})

	// Invalid alias and merge operations return ErrInvalidInput, BadRequestError, or ErrNotFound.
	invalidCases := []struct {
		name  string
		run   func() error
		check func(error) bool
		want  string
	}{
		{
			name:  "set alias self rejected",
			run:   func() error { _, err := srv.SetProjectAlias(ctx, "rapira", "rapira"); return err },
			check: func(err error) bool { return errors.Is(err, store.ErrInvalidInput) },
			want:  "store.ErrInvalidInput",
		},
		{
			name:  "set alias slash rejected",
			run:   func() error { _, err := srv.SetProjectAlias(ctx, "rapira/core", "rapira"); return err },
			check: func(err error) bool { return errors.Is(err, store.ErrInvalidInput) },
			want:  "store.ErrInvalidInput",
		},
		{
			name: "delete alias missing param",
			run:  func() error { return srv.DeleteProjectAlias(ctx, "") },
			check: func(err error) bool {
				_, ok := errors.AsType[httpx.BadRequestError](err)
				return ok
			},
			want: "httpx.BadRequestError",
		},
		{
			name:  "delete unknown alias returns not found",
			run:   func() error { return srv.DeleteProjectAlias(ctx, "nonexistent") },
			check: func(err error) bool { return errors.Is(err, store.ErrNotFound) },
			want:  "store.ErrNotFound",
		},
		{
			name:  "merge self rejected",
			run:   func() error { _, err := srv.MergeProject(ctx, "rapira", "rapira"); return err },
			check: func(err error) bool { return errors.Is(err, store.ErrInvalidInput) },
			want:  "store.ErrInvalidInput",
		},
	}
	for _, tc := range invalidCases {
		t.Run(tc.name, func(t *testing.T) {
			if err := tc.run(); !tc.check(err) {
				t.Fatalf("%s err = %v, want %s", tc.name, err, tc.want)
			}
		})
	}

	// Seed documents under core and rapira before merging.
	if _, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project: "core",
		Name:    "engine",
		DocType: "spec",
		Content: "# Engine\n\npgvector notes.",
	}); err != nil {
		t.Fatalf("seed core doc: %v", err)
	}
	if _, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project: "rapira",
		Name:    "intro",
		DocType: "spec",
		Content: "# Intro\n\nOverview.",
	}); err != nil {
		t.Fatalf("seed rapira doc: %v", err)
	}

	mergeOut, err := srv.MergeProject(ctx, "core", "rapira")
	if err != nil {
		t.Fatalf("MergeProject: %v", err)
	}
	if mergeOut.From != "core" || mergeOut.To != "rapira" || mergeOut.DocumentsMoved != 1 {
		t.Fatalf("mergeOut = %+v, want core->rapira docs=1", mergeOut)
	}

	// Set a second alias and list both.
	if _, err := srv.SetProjectAlias(ctx, "rapira-core", "rapira"); err != nil {
		t.Fatalf("SetProjectAlias rapira-core: %v", err)
	}

	aliases, err := st.ListProjectAliases(ctx)
	if err != nil {
		t.Fatalf("ListProjectAliases: %v", err)
	}
	if len(aliases) != 2 || aliases[0].Alias != "core" || aliases[1].Alias != "rapira-core" {
		t.Fatalf("aliases = %+v, want [core, rapira-core]", aliases)
	}

	// Saving a document through the alias writes to the canonical project.
	saveRes, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project: "rapira-core",
		Name:    "from-alias",
		DocType: "decision",
		Content: "# Decision\n\nSaved via alias.",
	})
	if err != nil {
		t.Fatalf("SaveDocument via alias: %v", err)
	}
	if saveRes.ID != "rapira/from-alias" {
		t.Fatalf("save via alias ID = %q, want rapira/from-alias", saveRes.ID)
	}

	// Deleting one alias removes it.
	if err := srv.DeleteProjectAlias(ctx, "rapira-core"); err != nil {
		t.Fatalf("DeleteProjectAlias rapira-core: %v", err)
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
	res, err := srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:       "hybrid",
		Query:      "pgvector rerank",
		Kind:       "doc",
		Limit:      1,
		DedupeDocs: true,
		Rerank:     true,
	})
	if err != nil {
		t.Fatalf("rerank search: %v", err)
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
	res, err = srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:       "hybrid",
		Query:      "pgvector rerank",
		Kind:       "doc",
		Limit:      3,
		DedupeDocs: true,
		Rerank:     true,
	})
	if err != nil {
		t.Fatalf("equal logit rerank: %v", err)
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
	res, err = srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:   "hybrid",
		Query:  "pgvector rerank",
		Kind:   "doc",
		Limit:  1,
		Rerank: true,
	})
	inf.rerankErr = nil
	if err != nil {
		t.Fatalf("degraded rerank: %v", err)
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

	// 5. form="vector" with nil or failing inference returns ServiceUnavailableError, and invalid search form returns BadRequestError.
	nilInfSrv := server.New(server.Config{Store: st, Token: token, Version: "test"})
	_, err = nilInfSrv.SearchKnowledge(ctx, api.SearchRequest{
		Form:  "vector",
		Query: "pgvector",
	})
	if _, ok := errors.AsType[httpx.ServiceUnavailableError](err); !ok {
		t.Fatalf("vector search with nil inference err = %v, want httpx.ServiceUnavailableError", err)
	}

	inf.embedErr = errors.New("gpu offline")
	_, err = srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:  "vector",
		Query: "pgvector",
	})
	inf.embedErr = nil
	if _, ok := errors.AsType[httpx.ServiceUnavailableError](err); !ok {
		t.Fatalf("vector search with failing inference err = %v, want httpx.ServiceUnavailableError", err)
	}

	_, err = srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:  "bogus",
		Query: "pgvector",
	})
	if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
		t.Fatalf("invalid search form err = %v, want httpx.BadRequestError", err)
	}

	// 6. Secret in document title returns *secrets.FindingsError before embedding.
	callsBeforeSecret := inf.embedCalls.Load()
	inf.embedErr = errors.New("embedder must not run before secret scan")
	_, err = srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project: "krakozhia",
		Name:    "secret-title-doc",
		DocType: "spec",
		Title:   "Token " + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
		Content: "# Clean\n\nBody.\n",
	})
	inf.embedErr = nil
	if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("secret in document title err = %v, want *secrets.FindingsError", err)
	}
	if inf.embedCalls.Load() != callsBeforeSecret {
		t.Fatalf("embedder ran before secret scan: before=%d after=%d", callsBeforeSecret, inf.embedCalls.Load())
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
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     "logodds-tok",
		Version:   "test",
	})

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
	res, err := srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:       "hybrid",
		Query:      "pgvector",
		Kind:       "doc",
		Limit:      1,
		DedupeDocs: true,
		Rerank:     true,
	})
	if err != nil {
		t.Fatalf("post-dedupe rerank: %v", err)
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
	res, err = srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:       "hybrid",
		Query:      "pgvector",
		Kind:       "doc",
		Limit:      6,
		DedupeDocs: true,
		Rerank:     true,
	})
	if err != nil {
		t.Fatalf("log-odds rerank: %v", err)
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
	inf.rerankFn = func(_ string, _ []string) ([]inference.RerankResult, error) {
		return []inference.RerankResult{{Index: 0, Score: -3.25}}, nil
	}
	callsBeforeSingle := inf.rerankCalls
	res, err = srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:   "text",
		Query:  "Strong Older",
		Kind:   "doc",
		Limit:  5,
		Rerank: true,
	})
	if err != nil {
		t.Fatalf("single-hit rerank: %v", err)
	}
	if inf.rerankCalls != callsBeforeSingle+1 {
		t.Fatalf("single-hit rerank calls = %d, want %d", inf.rerankCalls, callsBeforeSingle+1)
	}
	if len(res.Hits) != 1 || res.Hits[0].RerankScore == nil || *res.Hits[0].RerankScore != -3.25 {
		t.Fatalf("single-hit rerank Hits = %+v, want 1 hit with RerankScore -3.25", res.Hits)
	}
}

func TestDocumentHistoricalSectionReadAndUnchangedEmbedSkip(t *testing.T) {
	ctx := t.Context()
	st := openServerTestStore(t)
	embedCalls := 0
	inf := &fakeInference{
		embedFn: func(_ string) []float32 {
			embedCalls++
			v := make([]float32, 1024)
			v[0] = 1.0
			return v
		},
	}
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     "hist-tok",
		Version:   "test",
	})

	// Save rev 1 and rev 2.
	if _, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project: "krakozhia",
		Name:    "hist-doc",
		DocType: "spec",
		Content: "# History\n\n## Alpha\nRevision one body.\n",
	}); err != nil {
		t.Fatalf("save rev1: %v", err)
	}
	if _, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project: "krakozhia",
		Name:    "hist-doc",
		DocType: "spec",
		Content: "# History\n\n## Alpha\nRevision two replacement body.\n",
	}); err != nil {
		t.Fatalf("save rev2: %v", err)
	}

	// Unchanged repeat save skips redundant EmbedDocuments calls.
	callsBeforeRepeat := embedCalls
	repeatRes, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project: "krakozhia",
		Name:    "hist-doc",
		DocType: "spec",
		Content: "# History\n\n## Alpha\nRevision two replacement body.\n",
	})
	if err != nil || !repeatRes.Unchanged {
		t.Fatalf("unchanged repeat save = %+v, err=%v", repeatRes, err)
	}
	if embedCalls != callsBeforeRepeat {
		t.Fatalf("unchanged repeat save invoked embedder %d times, want 0", embedCalls-callsBeforeRepeat)
	}

	// Fetching section #0 at revision=1 returns rev 1 text (not rev 2).
	histResp, err := srv.GetDocument(ctx, "krakozhia/hist-doc#0", 1)
	if err != nil || histResp.Chunk == nil ||
		!strings.Contains(histResp.Chunk.Content, "Revision one body.") ||
		strings.Contains(histResp.Chunk.Content, "Revision two") {
		t.Fatalf("historical section rev1 = %+v, err=%v", histResp, err)
	}

	// Fetching section #0 at nonexistent revision=999 returns ErrNotFound.
	if _, err := srv.GetDocument(ctx, "krakozhia/hist-doc#0", 999); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("nonexistent historical section rev999 err = %v, want store.ErrNotFound", err)
	}

	// Conflicting expected_revision skips redundant embedding calls and returns ErrConflict.
	callsBeforeConflict := embedCalls
	if _, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project:          "krakozhia",
		Name:             "hist-doc",
		DocType:          "spec",
		Content:          "# History\n\n## Alpha\nRevision three candidate.\n",
		ExpectedRevision: new(1),
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("conflicting expected_revision err = %v, want store.ErrConflict", err)
	}
	if embedCalls != callsBeforeConflict {
		t.Fatalf("conflicting save invoked embedder %d times, want 0", embedCalls-callsBeforeConflict)
	}

	// Unchanged repeat save repairs missing chunk embeddings after an earlier inference outage.
	if err := st.Exec(ctx, `UPDATE chunks SET embedding = NULL WHERE document_id = 'krakozhia/hist-doc'`); err != nil {
		t.Fatalf("clear chunk embedding: %v", err)
	}
	callsBeforeRepair := embedCalls
	repairRes, err := srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project: "krakozhia",
		Name:    "hist-doc",
		DocType: "spec",
		Content: "# History\n\n## Alpha\nRevision two replacement body.\n",
	})
	if err != nil || !repairRes.Unchanged {
		t.Fatalf("repair repeat save = %+v, err=%v", repairRes, err)
	}
	if embedCalls == callsBeforeRepair {
		t.Fatalf("expected repeat save with missing embeddings to call embedder")
	}
	repairedChunks, err := st.ListChunks(ctx, "krakozhia/hist-doc")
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
		Logger:       slog.New(slog.DiscardHandler),
	})

	srv := server.New(server.Config{
		Store:        st,
		Inference:    &fakeInference{},
		GitHubSyncer: syncer,
		Token:        "integration-bearer-token",
		Version:      "test",
	})
	defer srv.Close()

	ingestRes := srv.IngestChats(t.Context(), api.IngestChatsRequest{
		Chats: []store.IngestChatInput{
			{
				SourceAgent:  "claude",
				ExternalID:   "sync-1",
				Project:      "krakozhia",
				RepoFullName: "rustatian/krakozhia",
				Title:        "Tracked repo chat",
				RawExcerpt:   "User: Track krakozhia repo.\nAssistant: Syncing now.",
			},
			{
				SourceAgent:  "claude",
				ExternalID:   "sync-2",
				Project:      "untracked",
				RepoFullName: "other/untracked",
				Title:        "Untracked repo chat",
				RawExcerpt:   "User: Track other repo.\nAssistant: Ignored by allowlist.",
			},
		},
	})
	if ingestRes.Queued != 2 || len(ingestRes.Errors) != 0 {
		t.Fatalf("IngestChats = %+v, want queued=2 errors=0", ingestRes)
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

	// Second ingest with Chats and ProjectRepos for an already-synced repo skips SyncRepo and queues extract_learnings.
	reqsBefore := len(reqs)
	ingestRes = srv.IngestChats(ctx, api.IngestChatsRequest{
		ProjectRepos: []store.ProjectRepoInput{
			{
				Project:      "core",
				RepoFullName: "rustatian/krakozhia",
			},
		},
		Chats: []store.IngestChatInput{
			{
				SourceAgent:  "claude",
				ExternalID:   "sync-3",
				Project:      "core",
				RepoFullName: "rustatian/krakozhia",
				Title:        "Map synced repo to new chat project",
				RawExcerpt:   "User: Link core to synced repo.\nAssistant: Linked.",
			},
		},
	})
	if ingestRes.Queued != 1 || len(ingestRes.Errors) != 0 {
		t.Fatalf("second IngestChats = %+v, want queued=1 errors=0", ingestRes)
	}
	jobs, err := st.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Project: "core", Limit: 20})
	if err != nil {
		t.Fatalf("ListEnrichmentJobs(core): %v", err)
	}
	if !slices.ContainsFunc(jobs, func(j store.EnrichmentJob) bool {
		return j.JobType == "extract_learnings" && j.TargetID == "claude:sync-3"
	}) {
		t.Fatalf("expected extract_learnings job for core chat ingest, got %+v", jobs)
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

	// Seed one active learning and one rejected learning via srv.SaveLearning so embeddings are populated on write.
	savedActive, err := srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "prefer-named-structs-rust",
		Languages:   []string{"rust"},
		Category:    "engineering",
		Title:       "Prefer private named structs over tuples",
		Content:     "Use private named structs for multi-field results in Rust.",
		SourceAgent: "cli",
	}, false)
	if err != nil || savedActive.Status != store.LearningStatusActive {
		t.Fatalf("SaveLearning seed active = %+v, err=%v", savedActive, err)
	}
	savedRejected, err := srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "dismissed-task-rule",
		Project:     "roadrunner",
		Category:    "workflow",
		Title:       "Hold compression docs PR until release",
		Content:     "Do not merge this dismissed task PR before v3.5.0.",
		Status:      store.LearningStatusRejected,
		SourceAgent: "cli",
	}, false)
	if err != nil || savedRejected.Status != store.LearningStatusRejected {
		t.Fatalf("SaveLearning seed rejected = %+v, err=%v", savedRejected, err)
	}

	// Both saved learnings must already be embedded immediately on write.
	unembedded, err := st.ListUnembeddedLearnings(ctx, 20)
	if err != nil || len(unembedded) != 0 {
		t.Fatalf("ListUnembeddedLearnings after SaveLearning = %+v, err=%v; want 0", unembedded, err)
	}

	// Secret scan must happen BEFORE calling EmbedDocument.
	embedMu.Lock()
	callsBeforeSecret := embedCalls
	embedMu.Unlock()
	_, err = srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "secret-before-embed",
		Category: "style",
		Title:    "Secret check",
		Content:  "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
	}, false)
	if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("secret learning err = %v, want *secrets.FindingsError", err)
	}
	embedMu.Lock()
	callsAfterSecret := embedCalls
	embedMu.Unlock()
	if callsAfterSecret != callsBeforeSecret {
		t.Fatalf("EmbedDocument called on secret learning: before=%d after=%d", callsBeforeSecret, callsAfterSecret)
	}

	// Updating existing learning by its own ID succeeds (no self-conflict).
	if _, err := srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "prefer-named-structs-rust",
		Languages:   []string{"rust"},
		Category:    "engineering",
		Title:       "Prefer private named structs over tuples",
		Content:     "Use private named structs for multi-field results in Rust; avoid opaque tuples.",
		SourceAgent: "cli",
	}, false); err != nil {
		t.Fatalf("self-update SaveLearning: %v", err)
	}

	// Duplicate under a different ID returns ErrConflict (exact normalized title and semantic near-duplicate).
	_, err = srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "rapira-named-structs-dup",
		Project:  "rapira",
		Category: "engineering",
		Title:    "  PREFER   private named structs over tuples \n",
		Content:  "Different body text but identical normalized title.",
	}, false)
	if !errors.Is(err, store.ErrConflict) || !strings.Contains(err.Error(), "prefer-named-structs-rust") {
		t.Fatalf("duplicate title err = %v, want store.ErrConflict naming existing ID", err)
	}
	_, err = srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "rapira-rest-semantic-dup",
		Project:  "rapira",
		Category: "engineering",
		Title:    "Avoid anonymous tuples in Rust",
		Content:  "REST semantic near duplicate of named structs rule.",
	}, false)
	if !errors.Is(err, store.ErrConflict) || !strings.Contains(err.Error(), "prefer-named-structs-rust") || !strings.Contains(err.Error(), "cosine_distance=0.010") {
		t.Fatalf("semantic duplicate err = %v, want store.ErrConflict with cosine_distance=0.010", err)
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

	// MergeAndDeleteCandidateLearning consolidates two candidates and blocks non-candidate merges.
	merged, err := srv.MergeAndDeleteCandidateLearning(ctx, "offline-unique-rule", "rust-distinct-rule")
	if err != nil || merged.ID != "rust-distinct-rule" {
		t.Fatalf("MergeAndDeleteCandidateLearning = %+v, err=%v; want target id rust-distinct-rule", merged, err)
	}
	if _, err := st.GetLearning(ctx, "offline-unique-rule"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("merged source learning should be deleted, got err=%v", err)
	}
	if _, err := srv.MergeAndDeleteCandidateLearning(ctx, "rust-distinct-rule", "prefer-named-structs-rust"); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("merge into active err = %v, want store.ErrConflict", err)
	}
}
