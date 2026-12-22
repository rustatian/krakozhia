package server_test

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"slices"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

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
	"get_review",
	"get_review_comments",
	"get_review_findings",
	"mark_findings_fixed",
	"reply_review_comment",
	"save_review_notes",
	"triage_review_findings",
}

func TestBearerAuth(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Token:   "secret-token-123",
		Version: "test",
	})
	emptyTokenSrv := server.New(server.Config{
		Token:   "",
		Version: "test",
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
		Token:   "test-token",
		Version: "test",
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
	}{
		{
			name:         "empty_defaults_to_krakozhia_scheme",
			cfgPublicURL: "",
			wantPublic:   "",
			wantReview:   "krakozhia://reviews/rev_1",
		},
		{
			name:         "explicit_krakozhia_scheme_preserved",
			cfgPublicURL: "krakozhia://",
			wantPublic:   "krakozhia://",
			wantReview:   "krakozhia://reviews/rev_1",
		},
		{
			name:         "uppercase_krakozhia_scheme_normalized",
			cfgPublicURL: "  KRAKOZHIA:// ",
			wantPublic:   "krakozhia://",
			wantReview:   "krakozhia://reviews/rev_1",
		},
		{
			name:         "https_trailing_slash_trimmed",
			cfgPublicURL: "https://kb.example.com/",
			wantPublic:   "https://kb.example.com",
			wantReview:   "https://kb.example.com/reviews/rev_1",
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
		})
	}
}

func TestMCPRegisteredReviewTools(t *testing.T) {
	t.Parallel()
	ctx := t.Context()
	const token = "mcp-tools-token"

	srv := server.New(server.Config{
		Token:   token,
		Version: "test",
	})
	t.Cleanup(srv.Close)
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "0.1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint:             ts.URL + "/mcp",
		HTTPClient:           &http.Client{Transport: bearerTransport{token: token}},
		DisableStandaloneSSE: true,
	}, nil)
	if err != nil {
		t.Fatalf("MCP Connect: %v", err)
	}
	t.Cleanup(func() { _ = session.Close() })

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
}

func TestHealthzWithStore(t *testing.T) {
	st := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:   st,
		Token:   "integration-bearer-token",
		Version: "test",
	})
	t.Cleanup(srv.Close)
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)

	resp, err := http.Get(ts.URL + "/healthz")
	if err != nil || resp.StatusCode != http.StatusOK {
		t.Fatalf("GET /healthz = %v, %v", resp, err)
	}
	_ = resp.Body.Close()

	dbStatus, healthy := srv.CheckHealth(t.Context())
	if !healthy || dbStatus != "ok" {
		t.Fatalf("CheckHealth() = (%q, %v), want (%q, true)", dbStatus, healthy, "ok")
	}
}
