// Package server exposes the krakozhia domain services, health/metrics endpoints, and Streamable HTTP MCP server.
package server

import (
	"cmp"
	"context"
	"crypto/subtle"
	"net/http"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/inference"
	"github.com/rustatian/krakozhia/internal/reviewsvc"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/tutorialsvc"
)

// InferenceClient abstracts embedding, chat, reranking, and health checks.
type InferenceClient interface {
	Health(ctx context.Context) error
	EmbedQuery(ctx context.Context, text string) ([]float32, error)
	EmbedDocument(ctx context.Context, text string) ([]float32, error)
	EmbedDocuments(ctx context.Context, texts []string) ([][]float32, error)
	ChatJSON(ctx context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error)
	Rerank(ctx context.Context, query string, docs []string) ([]inference.RerankResult, error)
}

// Config configures a krakozhia Server.
type Config struct {
	Store             *store.Store
	Inference         InferenceClient
	GitHubSyncer      *githubsync.Syncer
	AuditWorkflow     reviewsvc.AuditWorkflowClient
	GlobalRules       *store.GlobalRuleCache
	Token             string
	Version           string
	PublicURL         string
	TutorialKeepalive time.Duration
	EventBus          *eventbus.Bus
}

// Server coordinates krakozhia domain services, health/metrics endpoints, and the Streamable HTTP MCP server.
type Server struct {
	store          *store.Store
	inf            InferenceClient
	ghSyncer       *githubsync.Syncer
	reviews        *reviewsvc.Service
	tutorials      *tutorialsvc.Service
	bus            *eventbus.Bus
	globalRules    *store.GlobalRuleCache
	token          string
	version        string
	publicURL      string
	mcpServer      *mcp.Server
	metrics        *metricsRegistry
	webhookEnabled atomic.Bool

	bgMu     sync.Mutex
	bgClosed bool
	bgCtx    context.Context
	bgCancel context.CancelFunc
	bgWG     sync.WaitGroup
}

// New constructs a Server with its MCP tool registry.
func New(cfg Config) *Server {
	bgCtx, bgCancel := context.WithCancel(context.Background())
	globalRules := cfg.GlobalRules
	if globalRules == nil {
		globalRules = store.NewGlobalRuleCache()
	}
	publicURL := httpx.NormalizePublicURL(cfg.PublicURL)
	bus := cfg.EventBus
	if bus == nil {
		bus = eventbus.New()
	}
	s := &Server{
		store:    cfg.Store,
		inf:      cfg.Inference,
		ghSyncer: cfg.GitHubSyncer,
		reviews: reviewsvc.New(reviewsvc.Config{
			Store:     cfg.Store,
			AuditWF:   cfg.AuditWorkflow,
			PublicURL: publicURL,
			EventBus:  bus,
		}),
		tutorials: tutorialsvc.New(tutorialsvc.Config{
			Store:     cfg.Store,
			PublicURL: publicURL,
			Keepalive: cfg.TutorialKeepalive,
			EventBus:  bus,
		}),
		bus:         bus,
		globalRules: globalRules,
		token:       cfg.Token,
		version:     cmp.Or(cfg.Version, "dev"),
		publicURL:   publicURL,
		metrics:     newMetricsRegistry(),
		bgCtx:       bgCtx,
		bgCancel:    bgCancel,
	}
	s.mcpServer = s.newMCPServer()
	return s
}

func (s *Server) startBackground(fn func(context.Context)) {
	s.bgMu.Lock()
	defer s.bgMu.Unlock()
	if s.bgClosed {
		return
	}
	ctx := s.bgCtx
	s.bgWG.Go(func() {
		fn(ctx)
	})
}

// CloseStreams closes active long-lived review and tutorial streams without waiting on background tasks.
func (s *Server) CloseStreams() {
	if s == nil {
		return
	}
	if s.tutorials != nil {
		s.tutorials.Close()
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

func (s *Server) publishBusEvent(ev eventbus.Event) {
	if s != nil && s.bus != nil {
		s.bus.Publish(ev)
	}
}

// Close closes active long-lived review and tutorial event streams and drains background sync tasks on server shutdown.
func (s *Server) Close() {
	if s == nil {
		return
	}
	s.CloseStreams()
	s.bgMu.Lock()
	var cancel context.CancelFunc
	if !s.bgClosed {
		s.bgClosed = true
		cancel = s.bgCancel
	}
	s.bgMu.Unlock()
	if cancel != nil {
		cancel()
	}
	if s.reviews != nil {
		s.reviews.Close()
	}
	s.bgWG.Wait()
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
	dbStatus, infStatus, healthy := s.CheckHealth(ctx)
	statusCode := http.StatusOK
	overall := "ok"
	if !healthy {
		statusCode = http.StatusServiceUnavailable
		overall = "unavailable"
	}
	httpx.WriteJSON(w, statusCode, map[string]string{
		"status":    overall,
		"database":  dbStatus,
		"inference": infStatus,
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

// Tutorials returns the Learn the PR tutorial service.
func (s *Server) Tutorials() *tutorialsvc.Service {
	return s.tutorials
}

// Version returns the configured server version string.
func (s *Server) Version() string {
	return s.version
}

// PublicURL returns the normalized canonical public URL, if configured.
func (s *Server) PublicURL() string {
	return s.publicURL
}

// HasInference reports whether Vertex AI inference is configured.
func (s *Server) HasInference() bool {
	return s.inf != nil
}

// HasGitHubSync reports whether background/manual GitHub sync is configured.
func (s *Server) HasGitHubSync() bool {
	return s.ghSyncer != nil
}

// IncGitHubWebhook increments the GitHub webhook counter for the given event and result label.
func (s *Server) IncGitHubWebhook(event, result string) {
	if s == nil || s.metrics == nil {
		return
	}
	s.metrics.incGitHubWebhook(event, result)
}

// IncGitHubReconcile increments the GitHub reconciliation counter for the given result label.
func (s *Server) IncGitHubReconcile(result string) {
	if s == nil || s.metrics == nil {
		return
	}
	s.metrics.incGitHubReconcile(result)
}

// SetGitHubWebhookEnabled updates whether the GitHub webhook listener is enabled.
func (s *Server) SetGitHubWebhookEnabled(enabled bool) {
	if s == nil {
		return
	}
	s.webhookEnabled.Store(enabled)
}

// GitHubWebhookEnabled reports whether the GitHub webhook listener is enabled.
func (s *Server) GitHubWebhookEnabled() bool {
	if s == nil {
		return false
	}
	return s.webhookEnabled.Load()
}

// LastGitHubWebhookAt returns the latest recorded GitHub webhook delivery timestamp, or nil when unavailable.
func (s *Server) LastGitHubWebhookAt(ctx context.Context) (*time.Time, error) {
	if s == nil || s.store == nil {
		return nil, nil
	}
	return s.store.LastGitHubWebhookAt(ctx)
}

// CheckHealth probes database connectivity and Vertex AI credential health.
func (s *Server) CheckHealth(ctx context.Context) (dbStatus, infStatus string, healthy bool) {
	if s.store == nil {
		return "unconfigured", "unconfigured", false
	}
	if err := s.store.Ping(ctx); err != nil {
		return err.Error(), "unconfigured", false
	}
	infStatus = "unconfigured"
	if s.inf != nil {
		if err := s.inf.Health(ctx); err != nil {
			infStatus = "degraded"
		} else {
			infStatus = "ok"
		}
	}
	return "ok", infStatus, true
}

func msSince(start time.Time) float64 {
	return float64(time.Since(start).Microseconds()) / 1000.0
}
