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

type metricsRegistry struct {
	mu           sync.Mutex
	httpRequests map[httpMetricKey]int64
}

func newMetricsRegistry() *metricsRegistry {
	return &metricsRegistry{
		httpRequests: map[httpMetricKey]int64{},
	}
}

func (m *metricsRegistry) incHTTP(route string, status int) {
	key := httpMetricKey{route: route, status: status}
	m.mu.Lock()
	m.httpRequests[key]++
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
		fmt.Fprintf(&b, "krakozhia_records_total{kind=\"reviews\"} %d\n", stats.Reviews)
	}

	_, _ = io.WriteString(w, b.String())
}
