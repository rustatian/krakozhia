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
	"strings"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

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

func TestMCPAndReviewLinkWithoutAuth(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Version: "test",
	})
	t.Cleanup(srv.Close)
	h := srv.Handler()

	cases := []struct {
		name            string
		method          string
		path            string
		wantStatus      int
		wantNotStatus   int
		wantContentType string
		wantNoSniff     bool
		wantBody        string
	}{
		{
			name:       "healthz requires no auth",
			method:     http.MethodGet,
			path:       "/healthz",
			wantStatus: http.StatusServiceUnavailable, // store is nil, proves auth did not block
		},
		{
			name:            "review link returns plain text rex instruction with nosniff",
			method:          http.MethodGet,
			path:            "/reviews/rev_1",
			wantStatus:      http.StatusOK,
			wantContentType: "text/plain; charset=utf-8",
			wantNoSniff:     true,
			wantBody:        "Open this review in Rex: krakozhia-tui rev_1\n",
		},
		{
			name:            "review link accepts generated hex id",
			method:          http.MethodGet,
			path:            "/reviews/rev_0123456789abcdef",
			wantStatus:      http.StatusOK,
			wantContentType: "text/plain; charset=utf-8",
			wantNoSniff:     true,
			wantBody:        "Open this review in Rex: krakozhia-tui rev_0123456789abcdef\n",
		},
		{
			name:            "review link accepts hyphenated id",
			method:          http.MethodGet,
			path:            "/reviews/rev-1",
			wantStatus:      http.StatusOK,
			wantContentType: "text/plain; charset=utf-8",
			wantNoSniff:     true,
			wantBody:        "Open this review in Rex: krakozhia-tui rev-1\n",
		},
		{
			name:       "review link rejects whitespace id",
			method:     http.MethodGet,
			path:       "/reviews/%20%20",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "review link rejects leading whitespace id",
			method:     http.MethodGet,
			path:       "/reviews/%20rev_1",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "review link rejects embedded space id",
			method:     http.MethodGet,
			path:       "/reviews/rev_1%20cmd",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "review link rejects newline injection id",
			method:     http.MethodGet,
			path:       "/reviews/rev_1%0Aevil",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "review link rejects crlf injection id",
			method:     http.MethodGet,
			path:       "/reviews/rev_1%0D%0Aevil",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "review link rejects semicolon shell metacharacter",
			method:     http.MethodGet,
			path:       "/reviews/rev_1;cmd",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "review link rejects command substitution characters",
			method:     http.MethodGet,
			path:       "/reviews/rev_1$(id)",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "review link rejects leading hyphen id",
			method:     http.MethodGet,
			path:       "/reviews/-rev_1",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "review link rejects overlong id",
			method:     http.MethodGet,
			path:       "/reviews/" + strings.Repeat("a", 129),
			wantStatus: http.StatusBadRequest,
		},
		{
			name:          "mcp accepts requests without authorization",
			method:        http.MethodPost,
			path:          "/mcp",
			wantNotStatus: http.StatusUnauthorized,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequestWithContext(t.Context(), tc.method, tc.path, http.NoBody)
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if tc.wantNotStatus != 0 {
				if rec.Code == tc.wantNotStatus {
					t.Fatalf("%s %s unexpectedly returned %d (body=%s)", tc.method, tc.path, rec.Code, rec.Body.String())
				}
				if got := rec.Header().Get("WWW-Authenticate"); got != "" {
					t.Fatalf("unexpected WWW-Authenticate header %q", got)
				}
				return
			}
			if rec.Code != tc.wantStatus {
				t.Fatalf("%s %s status = %d, want %d (body=%s)", tc.method, tc.path, rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantContentType != "" && rec.Header().Get("Content-Type") != tc.wantContentType {
				t.Fatalf("%s %s Content-Type = %q, want %q", tc.method, tc.path, rec.Header().Get("Content-Type"), tc.wantContentType)
			}
			if tc.wantNoSniff && rec.Header().Get("X-Content-Type-Options") != "nosniff" {
				t.Fatalf("%s %s X-Content-Type-Options = %q, want nosniff", tc.method, tc.path, rec.Header().Get("X-Content-Type-Options"))
			}
			if tc.wantBody != "" && rec.Body.String() != tc.wantBody {
				t.Fatalf("%s %s body = %q, want %q", tc.method, tc.path, rec.Body.String(), tc.wantBody)
			}
		})
	}
}

func TestRemovedHTTPRoutesReturnNotFound(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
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
			name:         "empty_defaults_to_localhost_http",
			cfgPublicURL: "",
			wantPublic:   "",
			wantReview:   "http://127.0.0.1:8080/reviews/rev_1",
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

	srv := server.New(server.Config{
		Version: "test",
	})
	t.Cleanup(srv.Close)
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "0.1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint:             ts.URL + "/mcp",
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
