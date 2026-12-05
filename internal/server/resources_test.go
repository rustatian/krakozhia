package server_test

import (
	json "encoding/json/v2"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestServerResourcesRESTAndMCP(t *testing.T) {
	st := openServerTestStore(t)
	token := "test-secret-token"
	inf := &fakeInference{}
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     token,
		Version:   "0.1.0",
	})
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	// Validation errors return 400.
	code, _ := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/resources", map[string]any{
		"id":           "bad-url",
		"title":        "Bad URL",
		"url":          "javascript:alert(1)",
		"when_to_read": "Never",
	})
	if code != http.StatusBadRequest {
		t.Fatalf("POST invalid URL = %d, want 400", code)
	}

	// Secret scanning returns 422.
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/resources", map[string]any{
		"id":           "secret-res",
		"title":        "Secret",
		"url":          "https://example.com",
		"when_to_read": "Read with ghp_1234567890abcdef1234567890abcdef1234",
	})
	if code != http.StatusUnprocessableEntity {
		t.Fatalf("POST resource with secret = %d, want 422", code)
	}

	// Save general Rust benchmarking resource via REST (triggers embedding).
	code, body := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/resources", map[string]any{
		"id":           "rust-perf-book-benchmarking",
		"languages":    []string{"rs"},
		"topics":       []string{"benchmarking", "Performance"},
		"title":        "The Rust Performance Book: Benchmarking",
		"url":          "https://nnethercote.github.io/perf-book/benchmarking.html",
		"when_to_read": "Read before writing or interpreting Rust benchmarks.",
		"notes":        "Prefer instruction counts and stable hardware over noisy wall time.",
		"source_agent": "antigravity",
	})
	if code != http.StatusOK {
		t.Fatalf("POST /api/v1/resources = %d (%s)", code, body)
	}
	var saved store.Resource
	if err := json.Unmarshal(body, &saved); err != nil {
		t.Fatalf("decode saved resource: %v", err)
	}
	if saved.ID != "rust-perf-book-benchmarking" || len(saved.Languages) != 1 || saved.Languages[0] != "rust" {
		t.Fatalf("saved resource = %+v", saved)
	}

	// Save project-specific Go resource via REST.
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/resources", map[string]any{
		"id":           "pg-textsearch-bm25",
		"project":      "krakozhia",
		"languages":    []string{"go", "sql"},
		"topics":       []string{"bm25", "search"},
		"title":        "Timescale pg_textsearch BM25",
		"url":          "https://github.com/timescale/pg_textsearch",
		"when_to_read": "Read before changing BM25 index definitions or scoring.",
	})
	if code != http.StatusOK {
		t.Fatalf("POST project resource = %d (%s)", code, body)
	}

	// GET single resource and missing resource.
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/resources/get?id=rust-perf-book-benchmarking", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "nnethercote.github.io") {
		t.Fatalf("GET /api/v1/resources/get = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/resources/get?id=missing", nil)
	if code != http.StatusNotFound {
		t.Fatalf("GET missing resource = %d, want 404", code)
	}

	// Filter REST listing by project, language, topic, and query.
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/resources?project=krakozhia&include_general=true&languages=go&include_agnostic=true", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "pg-textsearch-bm25") || strings.Contains(string(body), "rust-perf-book-benchmarking") {
		t.Fatalf("GET filtered resources = %d (%s)", code, body)
	}
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/resources?topics=benchmarking&q=instruction", nil)
	if code != http.StatusOK || !strings.Contains(string(body), "rust-perf-book-benchmarking") || strings.Contains(string(body), "pg-textsearch-bm25") {
		t.Fatalf("GET topic+q resources = %d (%s)", code, body)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodGet, "/api/v1/resources?topics=bad/topic", nil)
	if code != http.StatusBadRequest {
		t.Fatalf("GET invalid topics = %d, want 400", code)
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

	// MCP delete_resource deletes and REST DELETE missing returns 404.
	delRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name: "delete_resource",
		Arguments: map[string]any{
			"id": "rfc-9110-http",
		},
	})
	if err != nil || delRes.IsError {
		t.Fatalf("MCP delete_resource = %+v, err=%v", delRes, err)
	}
	code, _ = doAuthedJSON(t, ts.URL, token, http.MethodDelete, "/api/v1/resources?id=rfc-9110-http", nil)
	if code != http.StatusNotFound {
		t.Fatalf("DELETE already-deleted resource = %d, want 404", code)
	}
}
