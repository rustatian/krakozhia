// Package server exposes the krakozhia HTTP REST API and Streamable HTTP MCP server.
package server

import (
	"cmp"
	"context"
	"crypto/subtle"
	"net/http"
	"strings"
	"sync"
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
	Store              *store.Store
	Inference          InferenceClient
	GitHubSyncer       *githubsync.Syncer
	ReviewBranchSyncer reviewsvc.BranchFetcher
	AuditWorkflow      reviewsvc.AuditWorkflowClient
	GlobalRules        *store.GlobalRuleCache
	Token              string
	Version            string
	PublicURL          string
	TutorialKeepalive  time.Duration
	EventBus           *eventbus.Bus
}

// Server serves REST, MCP, and unified Web UI endpoints.
type Server struct {
	store       *store.Store
	inf         InferenceClient
	ghSyncer    *githubsync.Syncer
	reviews     *reviewsvc.Service
	tutorials   *tutorialsvc.Service
	bus         *eventbus.Bus
	globalRules *store.GlobalRuleCache
	token       string
	version     string
	publicURL   string
	mcpServer   *mcp.Server
	metrics     *metricsRegistry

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
	publicURL := strings.TrimRight(strings.TrimSpace(cfg.PublicURL), "/")
	bus := cfg.EventBus
	if bus == nil {
		bus = eventbus.New()
	}
	s := &Server{
		store:    cfg.Store,
		inf:      cfg.Inference,
		ghSyncer: cfg.GitHubSyncer,
		reviews: reviewsvc.New(reviewsvc.Config{
			Store:        cfg.Store,
			BranchSyncer: cfg.ReviewBranchSyncer,
			AuditWF:      cfg.AuditWorkflow,
			PublicURL:    publicURL,
			EventBus:     bus,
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

// Close closes active long-lived SSE review and tutorial streams and drains background sync tasks on server shutdown.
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
	mux.Handle("/mcp", s.wrapRoute("/mcp", s.requireAuth(httpx.WithRequestBaseURL(mcpHandler))))

	s.handleAuthed(mux, "POST /api/v1/search", s.handleSearch)
	s.handleAuthed(mux, "GET /api/v1/related", s.handleFindRelated)
	s.handleAuthed(mux, "POST /api/v1/documents", s.handleSaveDocument)
	s.handleAuthed(mux, "GET /api/v1/documents", s.handleListDocuments)
	s.handleAuthed(mux, "GET /api/v1/documents/get", s.handleGetDocument)
	s.handleAuthed(mux, "DELETE /api/v1/documents", s.handleDeleteDocument)
	s.handleAuthed(mux, "GET /api/v1/notes/hashes", s.handleListNoteHashes)
	s.handleAuthed(mux, "POST /api/v1/notes", s.handleSaveNote)
	s.handleAuthed(mux, "POST /api/v1/notes/sync", s.handleSyncNotes)
	s.handleAuthed(mux, "GET /api/v1/notes/get", s.handleGetNote)
	s.handleAuthed(mux, "GET /api/v1/chats/hashes", s.handleListChatHashes)
	s.handleAuthed(mux, "POST /api/v1/chats/ingest", s.handleIngestChats)
	s.handleAuthed(mux, "POST /api/v1/github/sync", s.handleSyncGitHub)
	s.handleAuthed(mux, "POST /api/v1/benchmarks", s.handleRecordBenchmark)
	s.handleAuthed(mux, "GET /api/v1/benchmarks", s.handleQueryBenchmarks)
	s.handleAuthed(mux, "GET /api/v1/benchmarks/compare", s.handleCompareBenchmarks)
	s.handleAuthed(mux, "GET /api/v1/instructions", s.handleGetGlobalInstructions)
	s.handleAuthed(mux, "POST /api/v1/instructions", s.handleSaveGlobalInstructions)
	s.handleAuthed(mux, "GET /api/v1/learnings", s.handleListLearnings)
	s.handleAuthed(mux, "POST /api/v1/learnings", s.handleSaveLearning)
	s.handleAuthed(mux, "POST /api/v1/learnings/status", s.handleUpdateLearningStatus)
	s.handleAuthed(mux, "POST /api/v1/learnings/project", s.handleUpdateLearningProject)
	s.handleAuthed(mux, "POST /api/v1/learnings/languages", s.handleUpdateLearningLanguages)
	s.handleAuthed(mux, "POST /api/v1/learnings/merge", s.handleMergeLearnings)
	s.handleAuthed(mux, "DELETE /api/v1/learnings", s.handleDeleteLearning)
	s.handleAuthed(mux, "GET /api/v1/resources", s.handleListResources)
	s.handleAuthed(mux, "GET /api/v1/resources/get", s.handleGetResource)
	s.handleAuthed(mux, "POST /api/v1/resources", s.handleSaveResource)
	s.handleAuthed(mux, "DELETE /api/v1/resources", s.handleDeleteResource)
	s.handleAuthed(mux, "GET /api/v1/projects/aliases", s.handleListProjectAliases)
	s.handleAuthed(mux, "POST /api/v1/projects/aliases", s.handleSetProjectAlias)
	s.handleAuthed(mux, "DELETE /api/v1/projects/aliases", s.handleDeleteProjectAlias)
	s.handleAuthed(mux, "POST /api/v1/projects/merge", s.handleMergeProject)
	s.handleAuthed(mux, "POST /api/v1/admin/reembed", s.handleAdminReembed)
	handleAuthed := func(pattern string, fn http.HandlerFunc) {
		s.handleAuthed(mux, pattern, fn)
	}
	s.reviews.RegisterAPIRoutes(handleAuthed)
	s.tutorials.RegisterAPIRoutes(handleAuthed)

	crossOrigin := http.NewCrossOriginProtection()
	handleBrowser := func(pattern string, fn http.HandlerFunc) {
		mux.Handle(pattern, s.wrapRoute(pattern, crossOrigin.Handler(fn)))
	}
	s.reviews.RegisterBrowserRoutes(handleBrowser)
	s.tutorials.RegisterBrowserRoutes(handleBrowser)

	mux.Handle("/", s.wrapRoute("UI", s.webuiHandler()))
	return gzipMiddleware(mux)
}

func (s *Server) handleAuthed(mux *http.ServeMux, pattern string, fn http.HandlerFunc) {
	mux.Handle(pattern, s.wrapRoute(pattern, s.requireAuth(fn)))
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
