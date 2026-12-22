package server_test

import (
	"bytes"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/server"
)

func TestMetricsEndpoint(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "tok",
		Version:   "test",
	})
	h := srv.Handler()

	// Trigger /healthz (503 since store is nil) and unauthorized /mcp (401).
	h.ServeHTTP(httptest.NewRecorder(), httptest.NewRequest(http.MethodGet, "/healthz", http.NoBody))
	h.ServeHTTP(httptest.NewRecorder(), httptest.NewRequest(http.MethodPost, "/mcp", bytes.NewBufferString(`{}`)))

	req := httptest.NewRequest(http.MethodGet, "/metrics", http.NoBody)
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)

	if rec.Code != http.StatusOK {
		t.Fatalf("GET /metrics status = %d, want 200", rec.Code)
	}
	if ct := rec.Header().Get("Content-Type"); !strings.Contains(ct, "text/plain") {
		t.Fatalf("Content-Type = %q, want text/plain", ct)
	}
	body := rec.Body.String()
	for _, want := range []string{
		"krakozhia_http_requests_total",
		`route="GET /healthz"`,
		`route="/mcp"`,
		"krakozhia_search_requests_total",
		"krakozhia_github_webhooks_total",
		"krakozhia_github_reconcile_total",
		"krakozhia_records_total",
		"krakozhia_enrichment_jobs",
	} {
		if !strings.Contains(body, want) {
			t.Fatalf("/metrics missing %q:\n%s", want, body)
		}
	}
}

func TestGitHubWebhookMetricsAndState(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "tok",
		Version:   "test",
	})
	if srv.GitHubWebhookEnabled() {
		t.Fatal("GitHubWebhookEnabled() = true by default, want false")
	}
	srv.SetGitHubWebhookEnabled(true)
	if !srv.GitHubWebhookEnabled() {
		t.Fatal("GitHubWebhookEnabled() = false after enable, want true")
	}
	ts, err := srv.LastGitHubWebhookAt(t.Context())
	if err != nil || ts != nil {
		t.Fatalf("LastGitHubWebhookAt with nil store = (%v, %v), want (nil, nil)", ts, err)
	}

	srv.IncGitHubWebhook("pull_request", "ok")
	srv.IncGitHubWebhook("pull_request", "ok")
	srv.IncGitHubWebhook("ping", "invalid_sig")
	srv.IncGitHubReconcile("ok")
	srv.IncGitHubReconcile("error")

	req := httptest.NewRequest(http.MethodGet, "/metrics", http.NoBody)
	rec := httptest.NewRecorder()
	srv.Handler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET /metrics status = %d, want 200", rec.Code)
	}
	body := rec.Body.String()
	for _, want := range []string{
		`krakozhia_github_webhooks_total{event="ping",result="invalid_sig"} 1`,
		`krakozhia_github_webhooks_total{event="pull_request",result="ok"} 2`,
		`krakozhia_github_reconcile_total{result="error"} 1`,
		`krakozhia_github_reconcile_total{result="ok"} 1`,
	} {
		if !strings.Contains(body, want) {
			t.Fatalf("/metrics missing %q:\n%s", want, body)
		}
	}
}
