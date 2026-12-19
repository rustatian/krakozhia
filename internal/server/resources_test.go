package server_test

import (
	json "encoding/json/v2"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestServerResourcesAndMCP(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()
	token := "test-secret-token"
	inf := &fakeInference{}
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     token,
		Version:   "0.1.0",
	})
	defer srv.Close()
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	// Validation errors return BadRequestError.
	if _, err := srv.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "bad-url",
		Title:      "Bad URL",
		URL:        "javascript:alert(1)",
		WhenToRead: "Never",
	}); err == nil {
		t.Fatalf("SaveResource invalid URL succeeded, want BadRequestError")
	} else if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
		t.Fatalf("SaveResource invalid URL err = %v, want BadRequestError", err)
	}

	// Secret scanning returns FindingsError.
	if _, err := srv.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "secret-res",
		Title:      "Secret",
		URL:        "https://example.com",
		WhenToRead: "Read with ghp_1234567890abcdef1234567890abcdef1234",
	}); err == nil {
		t.Fatalf("SaveResource with secret succeeded, want FindingsError")
	} else if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("SaveResource with secret err = %v, want FindingsError", err)
	}

	// Save general Rust benchmarking resource (triggers embedding).
	saved, err := srv.SaveResource(ctx, &store.SaveResourceInput{
		ID:          "rust-perf-book-benchmarking",
		Languages:   []string{"rs"},
		Topics:      []string{"benchmarking", "Performance"},
		Title:       "The Rust Performance Book: Benchmarking",
		URL:         "https://nnethercote.github.io/perf-book/benchmarking.html",
		WhenToRead:  "Read before writing or interpreting Rust benchmarks.",
		Notes:       "Prefer instruction counts and stable hardware over noisy wall time.",
		SourceAgent: "antigravity",
	})
	if err != nil {
		t.Fatalf("SaveResource rust-perf-book-benchmarking: %v", err)
	}
	if saved.ID != "rust-perf-book-benchmarking" || len(saved.Languages) != 1 || saved.Languages[0] != "rust" {
		t.Fatalf("saved resource = %+v", saved)
	}

	// Save project-specific Go resource.
	if _, err := srv.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "pg-textsearch-bm25",
		Project:    "krakozhia",
		Languages:  []string{"go", "sql"},
		Topics:     []string{"bm25", "search"},
		Title:      "Timescale pg_textsearch BM25",
		URL:        "https://github.com/timescale/pg_textsearch",
		WhenToRead: "Read before changing BM25 index definitions or scoring.",
	}); err != nil {
		t.Fatalf("SaveResource pg-textsearch-bm25: %v", err)
	}

	// Get single resource and missing resource.
	got, err := srv.GetResource(ctx, "rust-perf-book-benchmarking")
	if err != nil || !strings.Contains(got.URL, "nnethercote.github.io") {
		t.Fatalf("GetResource = (%+v, %v)", got, err)
	}
	if _, err := srv.GetResource(ctx, "missing"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("GetResource missing err = %v, want ErrNotFound", err)
	}

	// Filter listing by project, language, topic, and query.
	hasID := func(rows []store.Resource, id string) bool {
		return slices.ContainsFunc(rows, func(r store.Resource) bool { return r.ID == id })
	}
	filtered, err := srv.ListResources(ctx, &store.ResourceFilter{
		Project:                 "krakozhia",
		IncludeGeneral:          true,
		Languages:               []string{"go"},
		IncludeLanguageAgnostic: true,
	})
	if err != nil || !hasID(filtered, "pg-textsearch-bm25") || hasID(filtered, "rust-perf-book-benchmarking") {
		t.Fatalf("ListResources project+lang = (%+v, %v)", filtered, err)
	}
	topicRows, err := srv.ListResources(ctx, &store.ResourceFilter{
		Topics: []string{"benchmarking"},
		Query:  "instruction",
	})
	if err != nil || !hasID(topicRows, "rust-perf-book-benchmarking") || hasID(topicRows, "pg-textsearch-bm25") {
		t.Fatalf("ListResources topic+query = (%+v, %v)", topicRows, err)
	}
	if _, err := srv.ListResources(ctx, &store.ResourceFilter{
		Topics: []string{"bad/topic"},
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("ListResources invalid topics err = %v, want ErrInvalidInput", err)
	}

	// Metrics include krakozhia_records_total{kind="resources"} 2.
	resp, err := http.Get(ts.URL + "/metrics")
	if err != nil {
		t.Fatalf("GET /metrics: %v", err)
	}
	metricsBody, _ := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK || !strings.Contains(string(metricsBody), `krakozhia_records_total{kind="resources"} 2`) {
		t.Fatalf("GET /metrics status=%d body=%s", resp.StatusCode, metricsBody)
	}

	// MCP client tests: save_resource, get_resources, search_knowledge(kind=resource), delete_resource.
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

	saveRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "save_resource",
		Arguments: map[string]any{
			"id":           "rfc-9110-http",
			"topics":       []string{"http", "rfc"},
			"title":        "RFC 9110 HTTP Semantics",
			"url":          "https://www.rfc-editor.org/rfc/rfc9110.html",
			"when_to_read": "Read before changing HTTP status codes or caching headers.",
		},
	})
	if err != nil || saveRes.IsError {
		t.Fatalf("MCP save_resource = %+v, err=%v", saveRes, err)
	}

	// MCP get_resources with project + languages returns project + general and matching + language-agnostic.
	getRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "get_resources",
		Arguments: map[string]any{
			"project":   "krakozhia",
			"languages": []string{"go"},
		},
	})
	if err != nil || getRes.IsError {
		t.Fatalf("MCP get_resources = %+v, err=%v", getRes, err)
	}
	rawGet, _ := json.Marshal(getRes.StructuredContent)
	if !strings.Contains(string(rawGet), "pg-textsearch-bm25") ||
		!strings.Contains(string(rawGet), "rfc-9110-http") ||
		strings.Contains(string(rawGet), "rust-perf-book-benchmarking") {
		t.Fatalf("MCP get_resources payload = %s", rawGet)
	}

	// MCP search_knowledge with kind="resource" finds rust benchmarking resource.
	searchRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "search_knowledge",
		Arguments: map[string]any{
			"query": "rust benchmarking",
			"kind":  "resource",
		},
	})
	if err != nil || searchRes.IsError {
		t.Fatalf("MCP search_knowledge resource = %+v, err=%v", searchRes, err)
	}
	rawSearch, _ := json.Marshal(searchRes.StructuredContent)
	if !strings.Contains(string(rawSearch), "rust-perf-book-benchmarking") ||
		!strings.Contains(string(rawSearch), "https://nnethercote.github.io/perf-book/benchmarking.html") {
		t.Fatalf("MCP search_knowledge resource payload = %s", rawSearch)
	}

	// MCP delete_resource deletes and deleting again returns ErrNotFound.
	delRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "delete_resource",
		Arguments: map[string]any{
			"id": "rfc-9110-http",
		},
	})
	if err != nil || delRes.IsError {
		t.Fatalf("MCP delete_resource = %+v, err=%v", delRes, err)
	}
	if err := srv.DeleteResource(ctx, "rfc-9110-http"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("DeleteResource already-deleted err = %v, want ErrNotFound", err)
	}
}
