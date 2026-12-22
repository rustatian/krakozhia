// Package server exposes the krakozhia review service, health/metrics endpoints, and Streamable HTTP MCP server.
package server

import (
	"cmp"
	"context"
	"crypto/subtle"
	"net/http"
	"strings"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/reviewsvc"
	"github.com/rustatian/krakozhia/internal/store"
)

// Config configures a krakozhia Server.
type Config struct {
	Store         *store.Store
	AuditWorkflow reviewsvc.AuditWorkflowClient
	Token         string
	Version       string
	PublicURL     string
	EventBus      *eventbus.Bus
}

// Server coordinates the code review service, health/metrics endpoints, and the Streamable HTTP MCP server.
type Server struct {
	store     *store.Store
	reviews   *reviewsvc.Service
	bus       *eventbus.Bus
	token     string
	version   string
	publicURL string
	mcpServer *mcp.Server
	metrics   *metricsRegistry
}

// New constructs a Server with its review MCP tool registry.
func New(cfg Config) *Server {
	publicURL := httpx.NormalizePublicURL(cfg.PublicURL)
	bus := cfg.EventBus
	if bus == nil {
		bus = eventbus.New()
	}
	s := &Server{
		store: cfg.Store,
		reviews: reviewsvc.New(reviewsvc.Config{
			Store:     cfg.Store,
			AuditWF:   cfg.AuditWorkflow,
			PublicURL: publicURL,
			EventBus:  bus,
		}),
		bus:       bus,
		token:     cfg.Token,
		version:   cmp.Or(cfg.Version, "dev"),
		publicURL: publicURL,
		metrics:   newMetricsRegistry(),
	}
	s.mcpServer = s.newMCPServer()
	return s
}

// CloseStreams closes active long-lived review streams without waiting on background tasks.
func (s *Server) CloseStreams() {
	if s == nil {
		return
	}
	if s.reviews != nil {
		s.reviews.CloseStreams()
	}
	if s.bus != nil {
		s.bus.Close()
	}
}

// EventBus returns the workspace event bus used for live stream notifications.
func (s *Server) EventBus() *eventbus.Bus {
	if s == nil {
		return nil
	}
	return s.bus
}

// Close closes active long-lived review event streams and drains background tasks on server shutdown.
func (s *Server) Close() {
	if s == nil {
		return
	}
	s.CloseStreams()
	if s.reviews != nil {
		s.reviews.Close()
	}
}

// Handler returns the configured HTTP router.
func (s *Server) Handler() http.Handler {
	mux := http.NewServeMux()
	mux.Handle("GET /healthz", s.wrapRoute("GET /healthz", http.HandlerFunc(s.handleHealthz)))
	mux.Handle("GET /metrics", s.wrapRoute("GET /metrics", http.HandlerFunc(s.handleMetrics)))

	mcpHandler := mcp.NewStreamableHTTPHandler(func(*http.Request) *mcp.Server {
		return s.mcpServer
	}, &mcp.StreamableHTTPOptions{
		Stateless: true,
	})
	mux.Handle("/mcp", s.wrapRoute("/mcp", s.requireAuth(mcpHandler)))

	return gzipMiddleware(mux)
}

func (s *Server) requireAuth(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		tok, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer ")
		if !ok || s.token == "" || subtle.ConstantTimeCompare([]byte(tok), []byte(s.token)) != 1 {
			w.Header().Set("WWW-Authenticate", `Bearer realm="krakozhia"`)
			httpx.WriteJSON(w, http.StatusUnauthorized, map[string]string{"error": "unauthorized"})
			return
		}
		next.ServeHTTP(w, r)
	})
}

func (s *Server) handleHealthz(w http.ResponseWriter, r *http.Request) {
	ctx, cancel := context.WithTimeout(r.Context(), 3*time.Second)
	defer cancel()
	dbStatus, healthy := s.CheckHealth(ctx)
	statusCode := http.StatusOK
	overall := "ok"
	if !healthy {
		statusCode = http.StatusServiceUnavailable
		overall = "unavailable"
	}
	httpx.WriteJSON(w, statusCode, map[string]string{
		"status":   overall,
		"database": dbStatus,
	})
}

// Store returns the underlying Postgres store.
func (s *Server) Store() *store.Store {
	return s.store
}

// Reviews returns the code review and audit service.
func (s *Server) Reviews() *reviewsvc.Service {
	return s.reviews
}

// Version returns the configured server version string.
func (s *Server) Version() string {
	return s.version
}

// PublicURL returns the normalized canonical public URL, if configured.
func (s *Server) PublicURL() string {
	return s.publicURL
}

// CheckHealth probes database connectivity.
func (s *Server) CheckHealth(ctx context.Context) (dbStatus string, healthy bool) {
	if s.store == nil {
		return "unconfigured", false
	}
	if err := s.store.Ping(ctx); err != nil {
		return err.Error(), false
	}
	return "ok", true
}
