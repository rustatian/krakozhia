// Package server exposes the krakozhia HTTP REST API and Streamable HTTP MCP server.
package server

import (
	"cmp"
	"context"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"math"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/inference"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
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

// ReviewBranchFetcher fetches updated branch snapshots from GitHub for existing reviews.
type ReviewBranchFetcher interface {
	FetchBranchSnapshot(ctx context.Context, req *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error)
}

// Config configures a krakozhia Server.
type Config struct {
	Store              *store.Store
	Inference          InferenceClient
	GitHubSyncer       *githubsync.Syncer
	ReviewBranchSyncer ReviewBranchFetcher
	AuditWorkflow      AuditWorkflowClient
	GlobalRules        *store.GlobalRuleCache
	Token              string
	Version            string
	PublicURL          string
	TutorialKeepalive  time.Duration
}

// Server serves REST, MCP, and unified Web UI endpoints.
type Server struct {
	store              *store.Store
	inf                InferenceClient
	ghSyncer           *githubsync.Syncer
	reviewBranchSyncer ReviewBranchFetcher
	auditWF            AuditWorkflowClient
	globalRules        *store.GlobalRuleCache
	token              string
	version            string
	publicURL          string
	mcpServer          *mcp.Server
	metrics            *metricsRegistry
	reviewHub          *reviewEventHub
	tutorialHub        *tutorialEventHub

	bgMu     sync.Mutex
	bgClosed bool
	bgCtx    context.Context
	bgCancel context.CancelFunc
	bgWG     sync.WaitGroup
}

type badRequestError struct {
	msg string
}

func (e badRequestError) Error() string { return e.msg }

type serviceUnavailableError struct {
	msg string
}

func (e serviceUnavailableError) Error() string { return e.msg }

type payloadTooLargeError struct {
	msg string
}

func (e payloadTooLargeError) Error() string { return e.msg }

// New constructs a Server with its MCP tool registry.
func New(cfg Config) *Server {
	bgCtx, bgCancel := context.WithCancel(context.Background())
	globalRules := cfg.GlobalRules
	if globalRules == nil {
		globalRules = store.NewGlobalRuleCache()
	}
	s := &Server{
		store:              cfg.Store,
		inf:                cfg.Inference,
		ghSyncer:           cfg.GitHubSyncer,
		reviewBranchSyncer: cfg.ReviewBranchSyncer,
		auditWF:            cfg.AuditWorkflow,
		globalRules:        globalRules,
		token:              cfg.Token,
		version:            cmp.Or(cfg.Version, "dev"),
		publicURL:          strings.TrimRight(strings.TrimSpace(cfg.PublicURL), "/"),
		metrics:            newMetricsRegistry(),
		reviewHub:          newReviewEventHub(),
		tutorialHub:        newTutorialEventHub(cfg.TutorialKeepalive),
		bgCtx:              bgCtx,
		bgCancel:           bgCancel,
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

// Close closes active long-lived SSE review streams and drains background sync tasks on server shutdown.
func (s *Server) Close() {
	if s == nil {
		return
	}
	if s.reviewHub != nil {
		s.reviewHub.close()
	}
	if s.tutorialHub != nil {
		s.tutorialHub.close()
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
	mux.Handle("/mcp", s.wrapRoute("/mcp", s.requireAuth(withRequestBaseURL(mcpHandler))))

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
	s.handleAuthed(mux, "GET /api/v1/briefs", s.handleGetBrief)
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
	s.handleAuthed(mux, "POST /api/v1/reviews", s.handleCreateReview)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/revisions", s.handleAddReviewRevision)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/sync", s.handleSyncReviewBranch)
	s.handleAuthed(mux, "GET /api/v1/reviews", s.handleListReviews)
	s.handleAuthed(mux, "GET /api/v1/reviews/{id}", s.handleGetReview)
	s.handleAuthed(mux, "GET /api/v1/reviews/{id}/audit-context", s.handleGetReviewAuditContext)
	s.handleAuthed(mux, "GET /api/v1/reviews/{id}/events", s.handleWatchReviewEvents)
	s.handleAuthed(mux, "DELETE /api/v1/reviews/{id}", s.handleDeleteReview)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits", s.handleStartReviewAudit)
	s.handleAuthed(mux, "GET /api/v1/reviews/{id}/audits", s.handleListReviewAudits)
	s.handleAuthed(mux, "GET /api/v1/reviews/{id}/audits/{auditID}", s.handleGetReviewAudit)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/cancel", s.handleCancelReviewAudit)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/status", s.handleUpdateReviewAuditRunStatus)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/complete", s.handleCompleteReviewAuditRun)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/fail", s.handleFailReviewAuditRun)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/retry", s.handleRetryReviewAuditRun)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/finalize", s.handleFinalizeReviewAudit)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/findings/{findingID}/ask", s.handleAskReviewFinding)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/findings/{findingID}/decision", s.handleSetReviewFindingDecision)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/findings/{findingID}/reply", s.handleReplyReviewFinding)
	s.handleAuthed(mux, "POST /api/v1/reviews/{id}/audits/{auditID}/fix-plan", s.handleSubmitReviewFixPlan)
	s.handleAuthed(mux, "POST /api/v1/tutorials", s.handleCreateTutorial)
	s.handleAuthed(mux, "GET /api/v1/tutorials", s.handleListTutorials)
	s.handleAuthed(mux, "GET /api/v1/tutorials/events", s.handleWatchGlobalTutorialEvents)
	s.handleAuthed(mux, "GET /api/v1/tutorials/{id}", s.handleGetTutorial)
	s.handleAuthed(mux, "DELETE /api/v1/tutorials/{id}", s.handleDeleteTutorial)
	s.handleAuthed(mux, "POST /api/v1/tutorials/{id}/steps", s.handlePushTutorialSteps)
	s.handleAuthed(mux, "POST /api/v1/tutorials/{id}/claim", s.handleClaimTutorial)
	s.handleAuthed(mux, "POST /api/v1/tutorials/{id}/heartbeat", s.handleHeartbeatTutorial)
	s.handleAuthed(mux, "POST /api/v1/tutorials/{id}/status", s.handleUpdateTutorialStatus)
	s.handleAuthed(mux, "GET /api/v1/tutorials/{id}/events", s.handleWatchSingleTutorialEvents)

	crossOrigin := http.NewCrossOriginProtection()
	handleBrowser := func(pattern string, fn http.HandlerFunc) {
		mux.Handle(pattern, s.wrapRoute(pattern, crossOrigin.Handler(fn)))
	}
	handleBrowser("GET /reviews/api/reviews", s.handleListReviews)
	handleBrowser("GET /reviews/api/reviews/{id}", s.handleGetReview)
	handleBrowser("GET /reviews/api/reviews/{id}/files/{fileID}", s.handleGetReviewFile)
	handleBrowser("GET /reviews/api/reviews/{id}/compare-file", s.handleGetReviewCompareFile)
	handleBrowser("DELETE /reviews/api/reviews/{id}", s.handleDeleteReview)
	handleBrowser("GET /reviews/api/reviews/{id}/events", s.handleBrowserReviewEvents)
	handleBrowser("POST /reviews/api/reviews/{id}/comments", s.handleBrowserCreateComment)
	handleBrowser("POST /reviews/api/reviews/{id}/comments/{commentID}/status", s.handleBrowserUpdateCommentStatus)
	handleBrowser("POST /reviews/api/reviews/{id}/files/{fileID}/viewed", s.handleBrowserSetFileViewed)
	handleBrowser("POST /reviews/api/reviews/{id}/status", s.handleBrowserUpdateReviewStatus)
	handleBrowser("POST /reviews/api/reviews/{id}/sync", s.handleSyncReviewBranch)
	handleBrowser("POST /reviews/api/reviews/{id}/audits", s.handleStartReviewAudit)
	handleBrowser("GET /reviews/api/reviews/{id}/audits", s.handleListReviewAudits)
	handleBrowser("GET /reviews/api/reviews/{id}/audits/{auditID}", s.handleGetReviewAudit)
	handleBrowser("POST /reviews/api/reviews/{id}/audits/{auditID}/cancel", s.handleCancelReviewAudit)
	handleBrowser("POST /reviews/api/reviews/{id}/audits/{auditID}/runs/{reviewer}/retry", s.handleRetryReviewAuditRun)
	handleBrowser("POST /reviews/api/reviews/{id}/audits/{auditID}/findings/{findingID}/ask", s.handleAskReviewFinding)
	handleBrowser("POST /reviews/api/reviews/{id}/audits/{auditID}/findings/{findingID}/decision", s.handleSetReviewFindingDecision)
	handleBrowser("POST /reviews/api/reviews/{id}/audits/{auditID}/fix-plan", s.handleSubmitReviewFixPlan)
	handleBrowser("GET /tutorials/api/tutorials", s.handleListTutorials)
	handleBrowser("GET /tutorials/api/tutorials/{id}", s.handleGetTutorial)
	handleBrowser("GET /tutorials/api/tutorials/{id}/steps/{stepIndex}/files", s.handleGetTutorialStepFiles)
	handleBrowser("POST /tutorials/api/reviews/{reviewID}/tutorials", s.handleBrowserRequestTutorialFromReview)
	handleBrowser("POST /tutorials/api/tutorials/{id}/retry", s.handleBrowserRetryTutorial)
	handleBrowser("POST /tutorials/api/tutorials/{id}/cancel", s.handleBrowserCancelTutorial)
	handleBrowser("POST /tutorials/api/tutorials/{id}/steps/{stepIndex}/completed", s.handleBrowserSetTutorialStepCompleted)
	handleBrowser("POST /tutorials/api/tutorials/{id}/comments", s.handleBrowserCreateTutorialComment)
	handleBrowser("POST /tutorials/api/tutorials/{id}/comments/{commentID}/status", s.handleBrowserUpdateTutorialCommentStatus)
	handleBrowser("GET /tutorials/api/tutorials/{id}/events", s.handleBrowserTutorialEvents)
	handleBrowser("GET /tutorials/api/tutorials/{id}/archive.tar.gz", s.handleDownloadTutorialArchive)

	if s.store != nil {
		handleBrowser("POST /ui/api/search", s.handleSearch)
		handleBrowser("POST /ui/api/instructions", s.handleSaveGlobalInstructions)
		handleBrowser("POST /ui/api/learnings", s.handleBrowserSaveLearning)
		handleBrowser("DELETE /ui/api/learnings/{id}", s.handleBrowserDeleteLearning)
		mux.Handle("/ui/api/", s.wrapRoute("/ui/api/", newUIAPI(s.store, s.inf)))
	}
	mux.Handle("/", s.wrapRoute("UI", s.rootSPAHandler()))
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
			writeJSON(w, http.StatusUnauthorized, map[string]string{"error": "unauthorized"})
			return
		}
		next.ServeHTTP(w, r)
	})
}

func (s *Server) handleHealthz(w http.ResponseWriter, r *http.Request) {
	if s.store == nil {
		writeJSON(w, http.StatusServiceUnavailable, map[string]string{"status": "unavailable", "database": "unconfigured"})
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 3*time.Second)
	defer cancel()
	if err := s.store.Ping(ctx); err != nil {
		writeJSON(w, http.StatusServiceUnavailable, map[string]string{"status": "unavailable", "database": err.Error()})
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
	writeJSON(w, http.StatusOK, map[string]string{"status": "ok", "database": "ok", "inference": infStatus})
}

const (
	minRerankPoolSize     = 25
	rerankPoolMultiplier  = 3
	maxRerankPassageRunes = 2000
)

// SearchRequest configures a hybrid search over documents, notes, GitHub items, and learnings.
type SearchRequest struct {
	Form               string `json:"form,omitempty"`
	Query              string `json:"query"`
	Kind               string `json:"kind,omitempty"`
	Project            string `json:"project,omitempty"`
	ExcludeNoteProject string `json:"exclude_note_project,omitempty"`
	Type               string `json:"type,omitempty"`
	Tag                string `json:"tag,omitempty"`
	State              string `json:"state,omitempty"`
	Limit              int    `json:"limit,omitzero"`
	DedupeDocs         bool   `json:"dedupe_docs,omitzero"`
	Rerank             bool   `json:"rerank,omitzero"`
}

// SearchResponse returns ranked hits and step latencies.
type SearchResponse struct {
	Hits     []store.SearchHit `json:"hits"`
	EmbedMs  float64           `json:"embed_ms"`
	QueryMs  float64           `json:"query_ms"`
	RerankMs float64           `json:"rerank_ms"`
	Degraded bool              `json:"degraded"`
}

func (s *Server) searchKnowledge(ctx context.Context, req SearchRequest) (SearchResponse, error) {
	if strings.TrimSpace(req.Query) == "" {
		return SearchResponse{}, badRequestError{msg: "query is required"}
	}
	requestedForm := cmp.Or(strings.ToLower(strings.TrimSpace(req.Form)), store.FormHybrid)
	switch requestedForm {
	case store.FormHybrid, store.FormVector, store.FormText:
	default:
		return SearchResponse{}, badRequestError{msg: fmt.Sprintf("invalid search form %q", req.Form)}
	}
	limit := req.Limit
	if limit <= 0 {
		limit = 10
	}

	emb, err := s.embedSearchQuery(ctx, requestedForm, req.Query)
	if err != nil {
		return SearchResponse{}, err
	}
	form := emb.form
	degraded := emb.degraded

	willRerank := req.Rerank && s.inf != nil
	searchLimit := limit
	if willRerank {
		searchLimit = max(limit*rerankPoolMultiplier, minRerankPoolSize)
	}

	start := time.Now()
	hits, err := s.store.SearchKnowledge(ctx, store.SearchQuery{
		Form:               form,
		Text:               req.Query,
		QueryVector:        emb.vec,
		Kind:               req.Kind,
		Project:            req.Project,
		ExcludeNoteProject: req.ExcludeNoteProject,
		Type:               req.Type,
		Tag:                req.Tag,
		State:              req.State,
		Limit:              searchLimit,
		DedupeDocs:         req.DedupeDocs && !willRerank,
	})
	queryMs := msSince(start)
	if err != nil {
		return SearchResponse{}, err
	}

	var rerankMs float64
	if willRerank && len(hits) > 0 {
		passages := make([]string, len(hits))
		for i := range hits {
			passages[i] = buildRerankPassage(&hits[i])
		}
		rStart := time.Now()
		ranked, err := s.inf.Rerank(ctx, req.Query, passages)
		rerankMs = msSince(rStart)
		if err != nil {
			degraded = true
		} else {
			hits = applyRerankScores(hits, ranked, strings.TrimSpace(req.State) == "", time.Now().UTC())
		}
	}
	if req.DedupeDocs && willRerank {
		hits = store.DedupeDocHits(hits)
	}
	if len(hits) > limit {
		hits = hits[:limit]
	}
	if hits == nil {
		hits = []store.SearchHit{}
	}
	if s.metrics != nil {
		s.metrics.incSearch(requestedForm, degraded)
	}
	return SearchResponse{
		Hits:     hits,
		EmbedMs:  emb.embedMs,
		QueryMs:  queryMs,
		RerankMs: rerankMs,
		Degraded: degraded,
	}, nil
}

type embeddedSearchQuery struct {
	form     string
	vec      []float32
	embedMs  float64
	degraded bool
}

func (s *Server) embedSearchQuery(ctx context.Context, form, query string) (embeddedSearchQuery, error) {
	if form == store.FormText {
		return embeddedSearchQuery{form: form}, nil
	}
	if s.inf == nil {
		if form == store.FormVector {
			return embeddedSearchQuery{}, serviceUnavailableError{msg: "embed query: inference client is not configured"}
		}
		return embeddedSearchQuery{form: store.FormText, degraded: true}, nil
	}
	start := time.Now()
	vec, err := s.inf.EmbedQuery(ctx, query)
	embedMs := msSince(start)
	if err != nil {
		if form == store.FormVector {
			return embeddedSearchQuery{}, serviceUnavailableError{msg: fmt.Sprintf("embed query: %v", err)}
		}
		return embeddedSearchQuery{form: store.FormText, embedMs: embedMs, degraded: true}, nil
	}
	return embeddedSearchQuery{form: form, vec: vec, embedMs: embedMs}, nil
}

func buildRerankPassage(h *store.SearchHit) string {
	var parts []string
	if header := strings.TrimSpace(h.Title + " " + h.HeadingPath); header != "" {
		parts = append(parts, header)
	}
	if prefix := strings.TrimSpace(h.ContextPrefix); prefix != "" {
		parts = append(parts, prefix)
	}
	if snippet := strings.TrimSpace(h.Snippet); snippet != "" {
		parts = append(parts, snippet)
	}
	joined := strings.Join(parts, "\n")
	if utf8.RuneCountInString(joined) <= maxRerankPassageRunes {
		return joined
	}
	return string([]rune(joined)[:maxRerankPassageRunes])
}

func applyRerankScores(hits []store.SearchHit, ranked []inference.RerankResult, applyClosedPenalty bool, now time.Time) []store.SearchHit {
	type scoredEntry struct {
		idx           int
		adjustedLogit float64
		rerankScore   float64
	}
	scored := make([]scoredEntry, 0, len(hits))
	seen := make([]bool, len(hits))
	for _, item := range ranked {
		if item.Index < 0 || item.Index >= len(hits) || seen[item.Index] {
			continue
		}
		seen[item.Index] = true
		h := &hits[item.Index]
		prior := store.ComputeRecencyWeight(h.UpdatedAt, now)
		if h.Kind == "doc" && h.SupersededBy != "" {
			if h.SupersededConfirmed {
				prior *= store.SupersededPenalty
			} else {
				prior *= store.PossibleSupersededPenalty
			}
		}
		if applyClosedPenalty && h.Kind == "github" && store.IsClosedGitHubState(h.State) {
			prior *= store.ClosedGitHubPenalty
		}
		if h.GraphBoosted && h.SupersededBy == "" {
			prior *= store.GraphLinkBoost
		}
		scored = append(scored, scoredEntry{
			idx:           item.Index,
			adjustedLogit: item.Score + math.Log(prior),
			rerankScore:   item.Score,
		})
	}
	if len(scored) == 0 {
		return hits
	}
	slices.SortFunc(scored, func(a, b scoredEntry) int {
		return cmp.Or(
			cmp.Compare(b.adjustedLogit, a.adjustedLogit),
			cmp.Compare(b.rerankScore, a.rerankScore),
			strings.Compare(hits[a.idx].ID, hits[b.idx].ID),
		)
	})
	reordered := make([]store.SearchHit, len(scored))
	for i, s := range scored {
		h := hits[s.idx]
		h.RerankScore = new(s.rerankScore)
		h.Score = sigmoid(s.adjustedLogit)
		reordered[i] = h
	}
	return reordered
}

func sigmoid(x float64) float64 {
	if x >= 0 {
		return 1.0 / (1.0 + math.Exp(-x))
	}
	e := math.Exp(x)
	return e / (1.0 + e)
}

// SaveDocumentRequest specifies a document save payload.
type SaveDocumentRequest struct {
	Project          string `json:"project"`
	Name             string `json:"name"`
	DocType          string `json:"doc_type"`
	Title            string `json:"title,omitempty"`
	Content          string `json:"content"`
	SourceAgent      string `json:"source_agent,omitempty"`
	ExpectedRevision *int   `json:"expected_revision,omitempty" jsonschema:"Optional optimistic concurrency check: 0 requires a new document, N requires current_revision == N"`
}

func (s *Server) saveDocument(ctx context.Context, req SaveDocumentRequest) (store.SaveDocumentResult, error) {
	project, err := store.ValidateProjectName(req.Project)
	if err != nil {
		return store.SaveDocumentResult{}, badRequestError{msg: err.Error()}
	}
	name := strings.TrimSpace(req.Name)
	docType := strings.TrimSpace(req.DocType)
	if name == "" || docType == "" {
		return store.SaveDocumentResult{}, badRequestError{msg: "project, name, and doc_type are required"}
	}
	if strings.Contains(name, "#") {
		return store.SaveDocumentResult{}, badRequestError{msg: "document name cannot contain #"}
	}
	if strings.TrimSpace(req.Content) == "" {
		return store.SaveDocumentResult{}, badRequestError{msg: "content is required"}
	}
	if findings := secrets.Scan(req.Title + "\n" + name + "\n" + req.Content); len(findings) > 0 {
		return store.SaveDocumentResult{}, &secrets.FindingsError{Findings: findings}
	}
	title := cmp.Or(strings.TrimSpace(req.Title), chunk.Title(req.Content), name)

	sections := chunk.Split(req.Content, title)
	chunkInputs := make([]store.ChunkInput, len(sections))
	texts := make([]string, len(sections))
	for i, sec := range sections {
		chunkInputs[i] = store.ChunkInput{Section: sec}
		texts[i] = sec.EmbedText()
	}

	skipEmbed := false
	if state, err := s.store.GetDocumentWriteState(ctx, project, name, req.Content); err == nil {
		if req.ExpectedRevision != nil && *req.ExpectedRevision != state.CurrentRevision {
			skipEmbed = true
		} else if state.Exists && state.ContentMatch && state.ChunkCount > 0 && state.MissingEmbeddings == 0 {
			skipEmbed = true
		}
	}
	if !skipEmbed && s.inf != nil && len(texts) > 0 {
		if vecs, err := s.inf.EmbedDocuments(ctx, texts); err == nil && len(vecs) == len(sections) {
			for i, vec := range vecs {
				chunkInputs[i].Embedding = vec
			}
		}
	}
	return s.store.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          project,
		Name:             name,
		DocType:          docType,
		Title:            title,
		Content:          req.Content,
		SourceAgent:      req.SourceAgent,
		ExpectedRevision: req.ExpectedRevision,
		Chunks:           chunkInputs,
	})
}

// GetDocumentResponse wraps either a full document or a single section chunk.
type GetDocumentResponse struct {
	Kind     string          `json:"kind"`
	Document *store.Document `json:"document,omitempty"`
	Chunk    *store.Chunk    `json:"chunk,omitempty"`
}

func (s *Server) getDocument(ctx context.Context, id string, revision int) (GetDocumentResponse, error) {
	if strings.TrimSpace(id) == "" {
		return GetDocumentResponse{}, badRequestError{msg: "id is required"}
	}
	if docID, rawIdx, hasSection := strings.Cut(id, "#"); hasSection {
		if revision <= 0 {
			ch, err := s.store.GetChunk(ctx, id)
			if err != nil {
				return GetDocumentResponse{}, err
			}
			return GetDocumentResponse{Kind: "chunk", Chunk: &ch}, nil
		}
		secIdx, err := strconv.Atoi(strings.TrimSpace(rawIdx))
		if err != nil || secIdx < 0 {
			return GetDocumentResponse{}, store.ErrNotFound
		}
		doc, err := s.store.GetDocument(ctx, docID, revision)
		if err != nil {
			return GetDocumentResponse{}, err
		}
		if doc.Revision == doc.CurrentRevision {
			ch, err := s.store.GetChunkForRevision(ctx, fmt.Sprintf("%s#%d", doc.ID, secIdx), doc.Revision)
			if err == nil {
				return GetDocumentResponse{Kind: "chunk", Chunk: &ch}, nil
			}
			if !errors.Is(err, store.ErrNotFound) {
				return GetDocumentResponse{}, err
			}
		}
		sections := chunk.Split(doc.ContentMD, doc.Title)
		if secIdx >= len(sections) {
			return GetDocumentResponse{}, store.ErrNotFound
		}
		sec := sections[secIdx]
		return GetDocumentResponse{
			Kind: "chunk",
			Chunk: &store.Chunk{
				ID:           fmt.Sprintf("%s#%d", doc.ID, sec.Index),
				DocumentID:   doc.ID,
				SectionIndex: sec.Index,
				HeadingPath:  sec.HeadingPath,
				Content:      sec.Content,
				UpdatedAt:    doc.UpdatedAt,
			},
		}, nil
	}
	doc, err := s.store.GetDocument(ctx, id, revision)
	if err != nil {
		return GetDocumentResponse{}, err
	}
	return GetDocumentResponse{Kind: "document", Document: &doc}, nil
}

// SaveNoteRequest specifies one memory note upsert payload.
type SaveNoteRequest struct {
	ID          string     `json:"id"`
	Project     string     `json:"project"`
	NoteType    string     `json:"note_type"`
	Name        string     `json:"name"`
	Description string     `json:"description"`
	Content     string     `json:"content"`
	SourceAgent string     `json:"source_agent,omitempty"`
	UpdatedAt   *time.Time `json:"updated_at,omitempty"`
}

func (s *Server) saveNote(ctx context.Context, req SaveNoteRequest) error {
	if strings.TrimSpace(req.ID) == "" || strings.TrimSpace(req.Project) == "" ||
		strings.TrimSpace(req.NoteType) == "" || strings.TrimSpace(req.Name) == "" {
		return badRequestError{msg: "id, project, note_type, and name are required"}
	}
	if findings := secrets.Scan(req.ID + "\n" + req.Name + "\n" + req.Description + "\n" + req.Content); len(findings) > 0 {
		return &secrets.FindingsError{Findings: findings}
	}
	var vec []float32
	if s.inf != nil {
		embedText := store.NoteEmbedText(req.Name, req.Description, "", nil, req.Content)
		if emb, err := s.inf.EmbedDocument(ctx, embedText); err == nil {
			vec = emb
		}
	}
	return s.store.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          req.ID,
		Project:     req.Project,
		NoteType:    req.NoteType,
		Name:        req.Name,
		Description: req.Description,
		Content:     req.Content,
		SourceAgent: req.SourceAgent,
		UpdatedAt:   req.UpdatedAt,
		Embedding:   vec,
	})
}

// SyncNotesRequest batches note upserts and deletions.
type SyncNotesRequest struct {
	Notes     []SaveNoteRequest `json:"notes"`
	DeleteIDs []string          `json:"delete_ids"`
}

// SyncNotesResponse reports batch upsert and delete counts.
type SyncNotesResponse struct {
	Written int      `json:"written"`
	Deleted int      `json:"deleted"`
	Errors  []string `json:"errors,omitempty"`
}

func (s *Server) syncNotes(ctx context.Context, req SyncNotesRequest) SyncNotesResponse {
	var res SyncNotesResponse
	for _, n := range req.Notes {
		if err := s.saveNote(ctx, n); err != nil {
			res.Errors = append(res.Errors, fmt.Sprintf("%s: %v", n.ID, err))
			continue
		}
		res.Written++
	}
	if len(req.DeleteIDs) > 0 {
		if err := s.store.DeleteNotes(ctx, req.DeleteIDs); err != nil {
			res.Errors = append(res.Errors, fmt.Sprintf("delete: %v", err))
		} else {
			res.Deleted = len(req.DeleteIDs)
		}
	}
	return res
}

func (s *Server) recordBenchmark(ctx context.Context, in store.RecordBenchmarkInput) (store.Benchmark, error) {
	if err := store.ValidateBenchmarkInput(in); err != nil {
		return store.Benchmark{}, badRequestError{msg: err.Error()}
	}
	return s.store.RecordBenchmark(ctx, in)
}

// SaveGlobalInstructionsRequest specifies a global instructions upload payload.
type SaveGlobalInstructionsRequest struct {
	ContentMD   string `json:"content_md"`
	SourceAgent string `json:"source_agent,omitempty"`
}

func (s *Server) getGlobalInstructions(ctx context.Context, revision int) (store.GlobalInstructions, error) {
	return s.store.GetGlobalInstructions(ctx, revision)
}

func (s *Server) saveGlobalInstructions(ctx context.Context, req SaveGlobalInstructionsRequest) (store.SaveGlobalInstructionsResult, error) {
	in := store.SaveGlobalInstructionsInput{
		ContentMD:   req.ContentMD,
		SourceAgent: req.SourceAgent,
	}
	if err := store.ValidateGlobalInstructionsInput(in); err != nil {
		return store.SaveGlobalInstructionsResult{}, badRequestError{msg: err.Error()}
	}
	return s.store.SaveGlobalInstructions(ctx, in)
}

// SaveLearningRequest specifies a learning upsert payload.
type SaveLearningRequest struct {
	ID          string               `json:"id"`
	Project     string               `json:"project,omitempty"`
	Languages   []string             `json:"languages,omitempty"`
	Category    string               `json:"category"`
	Title       string               `json:"title"`
	Content     string               `json:"content"`
	Evidence    string               `json:"evidence,omitempty"`
	Status      store.LearningStatus `json:"status,omitempty"`
	SourceAgent string               `json:"source_agent,omitempty"`
	CreateOnly  bool                 `json:"create_only,omitzero"`
}

// SaveLearningResponse wraps a persisted learning with an optional length or overlap warning.
type SaveLearningResponse struct {
	store.Learning
	Warning string                     `json:"warning,omitempty"`
	Similar []store.SimilarLearningRef `json:"similar,omitempty"`
}

// UpdateLearningStatusRequest specifies a learning status transition payload.
type UpdateLearningStatusRequest struct {
	ID     string               `json:"id"`
	Status store.LearningStatus `json:"status"`
}

// UpdateLearningProjectRequest specifies a learning project reassignment payload.
type UpdateLearningProjectRequest struct {
	ID      string `json:"id"`
	Project string `json:"project"`
}

// UpdateLearningLanguagesRequest specifies a learning languages reassignment payload.
type UpdateLearningLanguagesRequest struct {
	ID        string   `json:"id"`
	Languages []string `json:"languages"`
}

// MergeLearningsRequest specifies a candidate-to-candidate learning merge payload.
type MergeLearningsRequest struct {
	SourceID string `json:"source_id"`
	TargetID string `json:"target_id"`
}

func (s *Server) listLearnings(ctx context.Context, filter store.LearningFilter) ([]store.Learning, error) {
	status := filter.Status.TrimSpace()
	switch status {
	case "":
		filter.Status = store.LearningStatusActive
	case "all":
		filter.Status = ""
	default:
		if err := store.ValidateLearningStatus(status); err != nil {
			return nil, badRequestError{msg: err.Error()}
		}
		filter.Status = status
	}
	rows, err := s.store.ListLearnings(ctx, filter)
	if err != nil {
		return nil, err
	}
	if rows == nil {
		rows = []store.Learning{}
	}
	return rows, nil
}

func (s *Server) prepareLearningWrite(ctx context.Context, in *store.SaveLearningInput) error {
	if err := store.ValidateLearningInput(*in); err != nil {
		return badRequestError{msg: err.Error()}
	}
	if findings := secrets.Scan(in.ID + "\n" + in.Title + "\n" + in.Content + "\n" + in.Evidence); len(findings) > 0 {
		return &secrets.FindingsError{Findings: findings}
	}
	if s.inf != nil {
		if vec, err := s.inf.EmbedDocument(ctx, store.LearningEmbedText(in.Title, in.Content)); err == nil {
			in.Embedding = vec
		}
	}
	return nil
}

func (s *Server) saveLearning(ctx context.Context, req SaveLearningRequest) (SaveLearningResponse, error) {
	in := store.SaveLearningInput{
		ID:          req.ID,
		Project:     req.Project,
		Languages:   req.Languages,
		Category:    req.Category,
		Title:       req.Title,
		Content:     req.Content,
		Evidence:    req.Evidence,
		Status:      req.Status,
		SourceAgent: req.SourceAgent,
		Deduplicate: true,
		CreateOnly:  req.CreateOnly,
	}
	if err := s.prepareLearningWrite(ctx, &in); err != nil {
		return SaveLearningResponse{}, err
	}
	out, err := s.store.SaveLearning(ctx, in)
	if err != nil {
		return SaveLearningResponse{}, err
	}
	return s.buildSaveLearningResponse(ctx, &out, in.Embedding), nil
}

func (s *Server) proposeLearning(ctx context.Context, req *mcpSaveLearningInput) (SaveLearningResponse, error) {
	in := store.SaveLearningInput{
		ID:          req.ID,
		Project:     req.Project,
		Languages:   req.Languages,
		Category:    req.Category,
		Title:       req.Title,
		Content:     req.Content,
		Evidence:    req.Evidence,
		Status:      store.LearningStatusCandidate,
		SourceAgent: req.SourceAgent,
	}
	if err := s.prepareLearningWrite(ctx, &in); err != nil {
		return SaveLearningResponse{}, err
	}
	if s.inf != nil && len(in.Embedding) > 0 {
		if matches, err := s.globalRules.Match(ctx, s.store, s.inf.EmbedDocuments, in.Embedding, store.LearningDedupMaxDistance, 1); err == nil && len(matches) > 0 {
			rule := matches[0]
			section := cmp.Or(rule.Section, "Global")
			return SaveLearningResponse{}, fmt.Errorf("%w: learning is already covered by global instructions (%s in %s, cosine_distance=%.3f): %s",
				store.ErrConflict, rule.ID, section, rule.Distance, rule.Text)
		}
	}
	out, err := s.store.ProposeLearning(ctx, &in)
	if err != nil {
		return SaveLearningResponse{}, err
	}
	return s.buildSaveLearningResponse(ctx, &out, in.Embedding), nil
}

func (s *Server) buildSaveLearningResponse(ctx context.Context, out *store.Learning, vec []float32) SaveLearningResponse {
	resp := SaveLearningResponse{
		Learning: *out,
		Warning:  store.LearningLengthWarning(out.Content),
	}
	similar := s.findSimilarLearningRefs(ctx, out.ID, vec)
	if len(similar) == 0 {
		return resp
	}
	resp.Similar = similar
	parts := make([]string, len(similar))
	for i, ref := range similar {
		parts[i] = fmt.Sprintf("%s (%s, dist %.2f)", ref.ID, ref.Status, ref.Distance)
	}
	overlapMsg := "Similar existing learnings found: " + strings.Join(parts, ", ") + ". Review for overlap or consolidate instead of creating near-duplicates."
	if resp.Warning == "" {
		resp.Warning = overlapMsg
	} else {
		resp.Warning += " " + overlapMsg
	}
	return resp
}

func (s *Server) findSimilarLearningRefs(ctx context.Context, selfID string, vec []float32) []store.SimilarLearningRef {
	if len(vec) == 0 {
		return nil
	}
	matches, err := s.store.FindSimilarLearnings(ctx, vec, store.LearningOverlapMaxDistance, 4)
	if err != nil || len(matches) == 0 {
		return nil
	}
	out := make([]store.SimilarLearningRef, 0, min(len(matches), 3))
	for i := range matches {
		m := &matches[i]
		if m.ID == selfID {
			continue
		}
		out = append(out, store.SimilarLearningRef{
			ID:       m.ID,
			Project:  m.Project,
			Status:   m.Status,
			Title:    m.Title,
			Distance: m.Distance,
		})
		if len(out) == 3 {
			break
		}
	}
	return out
}

func (s *Server) deleteLearning(ctx context.Context, id string) error {
	if strings.TrimSpace(id) == "" {
		return badRequestError{msg: "id is required"}
	}
	return s.store.DeleteLearning(ctx, id)
}

func (s *Server) updateLearningStatus(ctx context.Context, req UpdateLearningStatusRequest) (store.Learning, error) {
	id := strings.TrimSpace(req.ID)
	status := req.Status.TrimSpace()
	if id == "" || status == "" {
		return store.Learning{}, badRequestError{msg: "id and status are required"}
	}
	if err := store.ValidateLearningStatus(status); err != nil {
		return store.Learning{}, badRequestError{msg: err.Error()}
	}
	return s.store.UpdateLearningStatus(ctx, id, status)
}

func (s *Server) updateLearningProject(ctx context.Context, req UpdateLearningProjectRequest) (store.Learning, error) {
	id := strings.TrimSpace(req.ID)
	if id == "" {
		return store.Learning{}, badRequestError{msg: "id is required"}
	}
	project, err := store.NormalizeLearningProject(req.Project)
	if err != nil {
		return store.Learning{}, badRequestError{msg: err.Error()}
	}
	return s.store.UpdateLearningProject(ctx, id, project)
}

func (s *Server) updateLearningLanguages(ctx context.Context, req UpdateLearningLanguagesRequest) (store.Learning, error) {
	id := strings.TrimSpace(req.ID)
	if id == "" {
		return store.Learning{}, badRequestError{msg: "id is required"}
	}
	langs, err := store.NormalizeLearningLanguages(req.Languages)
	if err != nil {
		return store.Learning{}, badRequestError{msg: err.Error()}
	}
	return s.store.UpdateLearningLanguages(ctx, id, langs)
}

func (s *Server) handleSearch(w http.ResponseWriter, r *http.Request) {
	var req SearchRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	res, err := s.searchKnowledge(r.Context(), req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) handleFindRelated(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	kind := cmp.Or(strings.TrimSpace(q.Get("kind")), "doc")
	id := strings.TrimSpace(q.Get("id"))
	depth := parseIntQuery(q.Get("depth"), 2)
	limit := parseIntQuery(q.Get("limit"), 5)
	res, err := s.store.FindRelated(r.Context(), kind, id, depth, limit)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) handleSaveDocument(w http.ResponseWriter, r *http.Request) {
	var req SaveDocumentRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	res, err := s.saveDocument(r.Context(), req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) handleListDocuments(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	limit := parseIntQuery(q.Get("limit"), 50)
	docs, err := s.store.ListDocuments(r.Context(), q.Get("project"), q.Get("type"), limit)
	if err != nil {
		writeError(w, err)
		return
	}
	if docs == nil {
		docs = []store.Document{}
	}
	writeJSON(w, http.StatusOK, map[string]any{"documents": docs})
}

func (s *Server) handleGetDocument(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	rev := parseIntQuery(q.Get("revision"), 0)
	res, err := s.getDocument(r.Context(), q.Get("id"), rev)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) handleDeleteDocument(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if id == "" {
		writeError(w, badRequestError{msg: "id is required"})
		return
	}
	if err := s.store.DeleteDocument(r.Context(), id); err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"deleted": id})
}

func (s *Server) handleListNoteHashes(w http.ResponseWriter, r *http.Request) {
	hashes, err := s.store.ListNoteHashes(r.Context())
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"hashes": hashes})
}

func (s *Server) handleSaveNote(w http.ResponseWriter, r *http.Request) {
	var req SaveNoteRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	if err := s.saveNote(r.Context(), req); err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"id": req.ID})
}

func (s *Server) handleSyncNotes(w http.ResponseWriter, r *http.Request) {
	var req SyncNotesRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, s.syncNotes(r.Context(), req))
}

func (s *Server) handleGetNote(w http.ResponseWriter, r *http.Request) {
	id := r.URL.Query().Get("id")
	if strings.TrimSpace(id) == "" {
		writeError(w, badRequestError{msg: "id is required"})
		return
	}
	n, err := s.store.GetNote(r.Context(), id)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, n)
}

// IngestChatsRequest submits a batch of redacted chat excerpts for async distillation.
type IngestChatsRequest struct {
	Chats        []store.IngestChatInput  `json:"chats"`
	ProjectRepos []store.ProjectRepoInput `json:"project_repos,omitempty"`
}

// IngestChatsResponse reports batch chat ingestion counts.
type IngestChatsResponse struct {
	Queued    int      `json:"queued"`
	Unchanged int      `json:"unchanged"`
	Errors    []string `json:"errors,omitempty"`
}

func (s *Server) handleListChatHashes(w http.ResponseWriter, r *http.Request) {
	hashes, err := s.store.ListChatHashes(r.Context())
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"hashes": hashes})
}

func (s *Server) handleIngestChats(w http.ResponseWriter, r *http.Request) {
	var req IngestChatsRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	var res IngestChatsResponse
	candidateRepos := make([]string, 0, len(req.Chats)+len(req.ProjectRepos))
	for i := range req.Chats {
		ch := &req.Chats[i]
		queued, err := s.store.UpsertChatSession(r.Context(), *ch)
		if err != nil {
			label := cmp.Or(ch.ID, ch.SourceAgent+":"+ch.ExternalID)
			res.Errors = append(res.Errors, fmt.Sprintf("%s: %v", label, err))
			continue
		}
		if queued {
			res.Queued++
		} else {
			res.Unchanged++
		}
		if ch.RepoFullName != "" {
			candidateRepos = append(candidateRepos, ch.RepoFullName)
		}
	}
	for _, mapping := range req.ProjectRepos {
		if err := s.store.UpsertProjectRepo(r.Context(), mapping.Project, mapping.RepoFullName); err != nil {
			res.Errors = append(res.Errors, fmt.Sprintf("repo %s->%s: %v", mapping.Project, mapping.RepoFullName, err))
			continue
		}
		candidateRepos = append(candidateRepos, mapping.RepoFullName)
	}
	s.triggerNewRepoSyncs(r.Context(), candidateRepos)
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) triggerNewRepoSyncs(ctx context.Context, candidateRepos []string) {
	if s.ghSyncer == nil || len(candidateRepos) == 0 {
		return
	}
	seen := map[string]bool{}
	for _, rawRepo := range candidateRepos {
		owner, name, ok := store.ParseGitHubRepo(rawRepo)
		if !ok {
			continue
		}
		full := owner + "/" + name
		key := strings.ToLower(full)
		if seen[key] || !s.ghSyncer.TracksRepo(full) {
			continue
		}
		seen[key] = true
		if _, err := s.store.GetGitHubRepo(ctx, full); !errors.Is(err, store.ErrNotFound) {
			continue
		}
		s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // background GitHub sync intentionally detaches from request context and uses server lifecycle context.
			syncCtx, cancel := context.WithTimeout(bgCtx, 2*time.Minute)
			defer cancel()
			sum, err := s.ghSyncer.SyncRepo(syncCtx, full)
			if err != nil && bgCtx.Err() == nil {
				slog.Warn("chat-triggered github sync failed", "repo", full, "err", err)
				return
			}
			if len(sum.Errors) > 0 && bgCtx.Err() == nil {
				slog.Warn("chat-triggered github sync completed with errors", "repo", full, "errors", sum.Errors)
			}
		})
	}
}

func (s *Server) handleSyncGitHub(w http.ResponseWriter, r *http.Request) {
	if s.ghSyncer == nil {
		writeJSON(w, http.StatusServiceUnavailable, map[string]string{"error": "github sync is not configured"})
		return
	}
	sum, err := s.ghSyncer.SyncAll(r.Context())
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, sum)
}

func (s *Server) handleRecordBenchmark(w http.ResponseWriter, r *http.Request) {
	var in store.RecordBenchmarkInput
	if err := decodeJSON(w, r, &in); err != nil {
		writeError(w, err)
		return
	}
	b, err := s.recordBenchmark(r.Context(), in)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, b)
}

func (s *Server) handleQueryBenchmarks(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	rows, err := s.store.QueryBenchmarks(r.Context(), store.BenchmarkFilter{
		Project:    q.Get("project"),
		Suite:      q.Get("suite"),
		Metric:     q.Get("metric"),
		Branch:     q.Get("branch"),
		GitCommit:  q.Get("commit"),
		Status:     q.Get("status"),
		LatestOnly: q.Get("latest") == "true",
		Limit:      parseIntQuery(q.Get("limit"), 50),
	})
	if err != nil {
		writeError(w, err)
		return
	}
	if rows == nil {
		rows = []store.Benchmark{}
	}
	writeJSON(w, http.StatusOK, map[string]any{"benchmarks": rows})
}

func (s *Server) handleCompareBenchmarks(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	project := strings.TrimSpace(q.Get("project"))
	suite := strings.TrimSpace(q.Get("suite"))
	metric := strings.TrimSpace(q.Get("metric"))
	if project == "" || suite == "" || metric == "" {
		writeError(w, badRequestError{msg: "project, suite, and metric are required"})
		return
	}
	rows, err := s.store.CompareBenchmarks(r.Context(), project, suite, metric, parseIntQuery(q.Get("limit"), 50))
	if err != nil {
		writeError(w, err)
		return
	}
	if rows == nil {
		rows = []store.Benchmark{}
	}
	writeJSON(w, http.StatusOK, map[string]any{"benchmarks": rows})
}

func (s *Server) handleGetBrief(w http.ResponseWriter, r *http.Request) {
	project := r.URL.Query().Get("project")
	if strings.TrimSpace(project) == "" {
		writeError(w, badRequestError{msg: "project is required"})
		return
	}
	brief, err := s.store.GetProjectBrief(r.Context(), project)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, brief)
}

func (s *Server) handleGetGlobalInstructions(w http.ResponseWriter, r *http.Request) {
	rev := parseIntQuery(r.URL.Query().Get("revision"), 0)
	gi, err := s.getGlobalInstructions(r.Context(), rev)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, gi)
}

func (s *Server) handleSaveGlobalInstructions(w http.ResponseWriter, r *http.Request) {
	var req SaveGlobalInstructionsRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	res, err := s.saveGlobalInstructions(r.Context(), req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) handleListLearnings(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	scope, err := parseHTTPScopeFilter(q)
	if err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}
	filter := store.LearningFilter{
		Category:                q.Get("category"),
		Status:                  store.LearningStatus(q.Get("status")),
		Project:                 scope.project,
		GeneralOnly:             scope.generalOnly,
		IncludeGeneral:          scope.includeGeneral,
		Languages:               scope.languages,
		LanguageAgnosticOnly:    scope.languageAgnosticOnly,
		IncludeLanguageAgnostic: scope.includeLanguageAgnostic,
		Limit:                   parseIntQuery(q.Get("limit"), 100),
	}
	rows, err := s.listLearnings(r.Context(), filter)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, struct {
		Learnings []store.Learning `json:"learnings"`
	}{Learnings: rows})
}

func (s *Server) handleSaveLearning(w http.ResponseWriter, r *http.Request) {
	var req SaveLearningRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	l, err := s.saveLearning(r.Context(), req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, l)
}

func (s *Server) handleUpdateLearningStatus(w http.ResponseWriter, r *http.Request) {
	var req UpdateLearningStatusRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	l, err := s.updateLearningStatus(r.Context(), req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, l)
}

func (s *Server) handleUpdateLearningProject(w http.ResponseWriter, r *http.Request) {
	var req UpdateLearningProjectRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	l, err := s.updateLearningProject(r.Context(), req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, l)
}

func (s *Server) handleUpdateLearningLanguages(w http.ResponseWriter, r *http.Request) {
	var req UpdateLearningLanguagesRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	l, err := s.updateLearningLanguages(r.Context(), req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, l)
}

func (s *Server) handleMergeLearnings(w http.ResponseWriter, r *http.Request) {
	var req MergeLearningsRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	l, err := s.store.MergeAndDeleteCandidateLearning(r.Context(), req.SourceID, req.TargetID)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, l)
}

func (s *Server) handleDeleteLearning(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if err := s.deleteLearning(r.Context(), id); err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"deleted": id})
}

func (s *Server) handleBrowserSaveLearning(w http.ResponseWriter, r *http.Request) {
	var req SaveLearningRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	req.SourceAgent = cmp.Or(strings.TrimSpace(req.SourceAgent), "webui")
	l, err := s.saveLearning(r.Context(), req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, l)
}

func (s *Server) handleBrowserDeleteLearning(w http.ResponseWriter, r *http.Request) {
	id := cmp.Or(strings.TrimSpace(r.PathValue("id")), strings.TrimSpace(r.URL.Query().Get("id")))
	if err := s.deleteLearning(r.Context(), id); err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"deleted": id})
}

// SetProjectAliasRequest binds an alias project name to a canonical project name.
type SetProjectAliasRequest struct {
	Alias     string `json:"alias"`
	Canonical string `json:"canonical"`
}

// MergeProjectRequest merges all records from From into canonical project To.
type MergeProjectRequest struct {
	From string `json:"from"`
	To   string `json:"to"`
}

func (s *Server) handleListProjectAliases(w http.ResponseWriter, r *http.Request) {
	aliases, err := s.store.ListProjectAliases(r.Context())
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"aliases": aliases})
}

func (s *Server) handleSetProjectAlias(w http.ResponseWriter, r *http.Request) {
	var req SetProjectAliasRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	pa, err := s.store.SetProjectAlias(r.Context(), req.Alias, req.Canonical)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, pa)
}

func (s *Server) handleDeleteProjectAlias(w http.ResponseWriter, r *http.Request) {
	alias := strings.TrimSpace(r.URL.Query().Get("alias"))
	if alias == "" {
		writeError(w, badRequestError{msg: "alias query parameter is required"})
		return
	}
	if err := s.store.DeleteProjectAlias(r.Context(), alias); err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"deleted": alias})
}

func (s *Server) handleMergeProject(w http.ResponseWriter, r *http.Request) {
	var req MergeProjectRequest
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	res, err := s.store.MergeProject(r.Context(), req.From, req.To)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func decodeJSON(w http.ResponseWriter, r *http.Request, dst any) error {
	dec := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4<<20))
	if err := dec.Decode(dst); err != nil {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			return payloadTooLargeError{msg: "request body too large"}
		}
		return badRequestError{msg: fmt.Sprintf("invalid json: %v", err)}
	}
	if err := dec.Decode(&struct{}{}); !errors.Is(err, io.EOF) {
		return badRequestError{msg: "invalid json: unexpected trailing data"}
	}
	return nil
}

func parseIntQuery(raw string, def int) int {
	if raw == "" {
		return def
	}
	v, err := strconv.Atoi(raw)
	if err != nil {
		return def
	}
	return v
}

func writeError(w http.ResponseWriter, err error) {
	if secErr, ok := errors.AsType[*secrets.FindingsError](err); ok {
		writeJSON(w, http.StatusUnprocessableEntity, map[string]any{
			"error":    secErr.Error(),
			"findings": secErr.Findings,
		})
		return
	}
	if badReq, ok := errors.AsType[badRequestError](err); ok {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": badReq.Error()})
		return
	}
	if tooLarge, ok := errors.AsType[payloadTooLargeError](err); ok {
		writeJSON(w, http.StatusRequestEntityTooLarge, map[string]string{"error": tooLarge.Error()})
		return
	}
	if syncErr, ok := errors.AsType[*githubsync.BranchSyncError](err); ok {
		writeJSON(w, syncErr.StatusCode, map[string]string{"error": syncErr.Message})
		return
	}
	if unavail, ok := errors.AsType[serviceUnavailableError](err); ok {
		writeJSON(w, http.StatusServiceUnavailable, map[string]string{"error": unavail.Error()})
		return
	}
	if errors.Is(err, store.ErrInvalidInput) {
		writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
		return
	}
	if errors.Is(err, store.ErrConflict) {
		writeJSON(w, http.StatusConflict, map[string]string{"error": err.Error()})
		return
	}
	if errors.Is(err, store.ErrNotFound) {
		writeJSON(w, http.StatusNotFound, map[string]string{"error": err.Error()})
		return
	}
	writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
}

func writeJSON(w http.ResponseWriter, status int, payload any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	if err := json.NewEncoder(w).Encode(payload); err != nil {
		slog.Warn("write json response failed", "status", status, "err", err)
	}
}

func msSince(start time.Time) float64 {
	return float64(time.Since(start).Microseconds()) / 1000.0
}
