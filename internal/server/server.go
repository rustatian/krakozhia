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
}

// Server serves REST, MCP, and unified Web UI endpoints.
type Server struct {
	store       *store.Store
	inf         InferenceClient
	ghSyncer    *githubsync.Syncer
	reviews     *reviewsvc.Service
	tutorials   *tutorialsvc.Service
	globalRules *store.GlobalRuleCache
	token       string
	version     string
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
	s := &Server{
		store:    cfg.Store,
		inf:      cfg.Inference,
		ghSyncer: cfg.GitHubSyncer,
		reviews: reviewsvc.New(reviewsvc.Config{
			Store:        cfg.Store,
			BranchSyncer: cfg.ReviewBranchSyncer,
			AuditWF:      cfg.AuditWorkflow,
			PublicURL:    publicURL,
		}),
		tutorials: tutorialsvc.New(tutorialsvc.Config{
			Store:     cfg.Store,
			PublicURL: publicURL,
			Keepalive: cfg.TutorialKeepalive,
		}),
		globalRules: globalRules,
		token:       cfg.Token,
		version:     cmp.Or(cfg.Version, "dev"),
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

// Close closes active long-lived SSE review and tutorial streams and drains background sync tasks on server shutdown.
func (s *Server) Close() {
	if s == nil {
		return
	}
	if s.reviews != nil {
		s.reviews.Close()
	}
	if s.tutorials != nil {
		s.tutorials.Close()
	}
	s.bgMu.Lock()
	if s.bgClosed {
		s.bgMu.Unlock()
		s.bgWG.Wait()
		return
	}
	s.bgClosed = true
	cancel := s.bgCancel
	s.bgMu.Unlock()
	if cancel != nil {
		cancel()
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
	if s.store == nil {
		httpx.WriteJSON(w, http.StatusServiceUnavailable, map[string]string{"status": "unavailable", "database": "unconfigured"})
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 3*time.Second)
	defer cancel()
	if err := s.store.Ping(ctx); err != nil {
		httpx.WriteJSON(w, http.StatusServiceUnavailable, map[string]string{"status": "unavailable", "database": err.Error()})
		return
	}
	infStatus := "unconfigured"
	if s.inf != nil {
		if err := s.inf.Health(ctx); err != nil {
			infStatus = "degraded"
		} else {
			infStatus = "ok"
		}
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"status": "ok", "database": "ok", "inference": infStatus})
}

func msSince(start time.Time) float64 {
	return float64(time.Since(start).Microseconds()) / 1000.0
}
