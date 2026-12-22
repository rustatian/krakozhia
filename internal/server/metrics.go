package server

import (
	"cmp"
	"context"
	"fmt"
	"io"
	"maps"
	"net/http"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

type httpMetricKey struct {
	route  string
	status int
}

type searchMetricKey struct {
	form     string
	degraded bool
}

type githubWebhookKey struct {
	event  string
	result string
}

type metricsRegistry struct {
	mu              sync.Mutex
	httpRequests    map[httpMetricKey]int64
	searches        map[searchMetricKey]int64
	githubWebhooks  map[githubWebhookKey]int64
	githubReconcile map[string]int64
}

func newMetricsRegistry() *metricsRegistry {
	return &metricsRegistry{
		httpRequests:    map[httpMetricKey]int64{},
		searches:        map[searchMetricKey]int64{},
		githubWebhooks:  map[githubWebhookKey]int64{},
		githubReconcile: map[string]int64{},
	}
}

func (m *metricsRegistry) incHTTP(route string, status int) {
	key := httpMetricKey{route: route, status: status}
	m.mu.Lock()
	m.httpRequests[key]++
	m.mu.Unlock()
}

func (m *metricsRegistry) incSearch(form string, degraded bool) {
	key := searchMetricKey{form: form, degraded: degraded}
	m.mu.Lock()
	m.searches[key]++
	m.mu.Unlock()
}

func (m *metricsRegistry) incGitHubWebhook(event, result string) {
	key := githubWebhookKey{event: event, result: result}
	m.mu.Lock()
	m.githubWebhooks[key]++
	m.mu.Unlock()
}

func (m *metricsRegistry) incGitHubReconcile(result string) {
	m.mu.Lock()
	m.githubReconcile[result]++
	m.mu.Unlock()
}

type statusRecorder struct {
	http.ResponseWriter
	status int
}

func (w *statusRecorder) WriteHeader(code int) {
	w.status = code
	w.ResponseWriter.WriteHeader(code)
}

func (w *statusRecorder) Unwrap() http.ResponseWriter {
	return w.ResponseWriter
}

func (s *Server) wrapRoute(route string, h http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rec := &statusRecorder{ResponseWriter: w, status: http.StatusOK}
		h.ServeHTTP(rec, r)
		s.metrics.incHTTP(route, rec.status)
	})
}

func (s *Server) handleMetrics(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Content-Type", "text/plain; version=0.0.4; charset=utf-8")

	var b strings.Builder
	b.WriteString("# HELP krakozhia_http_requests_total Total HTTP requests handled by route and status code.\n")
	b.WriteString("# TYPE krakozhia_http_requests_total counter\n")
	s.metrics.mu.Lock()
	httpKeys := slices.Collect(maps.Keys(s.metrics.httpRequests))
	slices.SortFunc(httpKeys, func(a, b httpMetricKey) int {
		return cmp.Or(strings.Compare(a.route, b.route), cmp.Compare(a.status, b.status))
	})
	for _, k := range httpKeys {
		fmt.Fprintf(&b, "krakozhia_http_requests_total{route=%q,status=\"%d\"} %d\n", k.route, k.status, s.metrics.httpRequests[k])
	}

	b.WriteString("# HELP krakozhia_search_requests_total Total knowledge search operations.\n")
	b.WriteString("# TYPE krakozhia_search_requests_total counter\n")
	searchKeys := slices.Collect(maps.Keys(s.metrics.searches))
	slices.SortFunc(searchKeys, func(a, b searchMetricKey) int {
		if c := strings.Compare(a.form, b.form); c != 0 {
			return c
		}
		if a.degraded == b.degraded {
			return 0
		}
		if !a.degraded {
			return -1
		}
		return 1
	})
	for _, k := range searchKeys {
		fmt.Fprintf(&b, "krakozhia_search_requests_total{form=%q,degraded=\"%t\"} %d\n", k.form, k.degraded, s.metrics.searches[k])
	}

	b.WriteString("# HELP krakozhia_github_webhooks_total Total GitHub webhook deliveries handled by event and result.\n")
	b.WriteString("# TYPE krakozhia_github_webhooks_total counter\n")
	webhookKeys := slices.Collect(maps.Keys(s.metrics.githubWebhooks))
	slices.SortFunc(webhookKeys, func(a, b githubWebhookKey) int {
		return cmp.Or(strings.Compare(a.event, b.event), strings.Compare(a.result, b.result))
	})
	for _, k := range webhookKeys {
		fmt.Fprintf(&b, "krakozhia_github_webhooks_total{event=%q,result=%q} %d\n", k.event, k.result, s.metrics.githubWebhooks[k])
	}

	b.WriteString("# HELP krakozhia_github_reconcile_total Total GitHub reconciliation runs by result.\n")
	b.WriteString("# TYPE krakozhia_github_reconcile_total counter\n")
	for _, k := range slices.Sorted(maps.Keys(s.metrics.githubReconcile)) {
		fmt.Fprintf(&b, "krakozhia_github_reconcile_total{result=%q} %d\n", k, s.metrics.githubReconcile[k])
	}
	s.metrics.mu.Unlock()

	var (
		stats   store.StoreStats
		statsOK bool
	)
	if s.store != nil {
		ctx, cancel := context.WithTimeout(r.Context(), 3*time.Second)
		st, err := s.store.Stats(ctx)
		cancel()
		if err == nil {
			stats = st
			statsOK = true
		}
	}

	b.WriteString("# HELP krakozhia_records_total Current stored rows by kind.\n")
	b.WriteString("# TYPE krakozhia_records_total gauge\n")
	if statsOK {
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"documents\"} %d\n", stats.Documents)
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"chunks\"} %d\n", stats.Chunks)
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"notes\"} %d\n", stats.Notes)
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"benchmarks\"} %d\n", stats.Benchmarks)
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"github_repos\"} %d\n", stats.GitHubRepos)
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"github_items\"} %d\n", stats.GitHubItems)
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"learnings\"} %d\n", stats.Learnings)
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"candidate_learnings\"} %d\n", stats.CandidateLearnings)
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"resources\"} %d\n", stats.Resources)
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"reviews\"} %d\n", stats.Reviews)
	}

	b.WriteString("# HELP krakozhia_enrichment_jobs Number of background enrichment jobs by status.\n")
	b.WriteString("# TYPE krakozhia_enrichment_jobs gauge\n")
	if statsOK {
		for _, k := range slices.Sorted(maps.Keys(stats.JobsByStatus)) {
			fmt.Fprintf(&b, "krakozhia_enrichment_jobs{status=%q} %d\n", k, stats.JobsByStatus[k])
		}
	}

	_, _ = io.WriteString(w, b.String())
}
