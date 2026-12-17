package webui

import (
	"context"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"

	"github.com/a-h/templ"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

// ErrServiceUnavailable marks an optional backend dependency (LLM, Temporal, GitHub sync) as unconfigured.
var ErrServiceUnavailable = errors.New("service unavailable")

// LearningSaveOutcome summarizes the result of saving a learning from the web UI.
type LearningSaveOutcome struct {
	Learning store.Learning
	Warnings []string
}

// LearningMergeDraft holds an AI-generated consolidated learning draft.
type LearningMergeDraft struct {
	SourceIDs []string
	ID        string
	Project   string
	Languages []string
	Category  string
	Title     string
	Content   string
	Evidence  string
	Status    store.LearningStatus
	Warnings  []string
}

// Actions connects webui handlers to server-orchestrated workflows without circular imports.
type Actions struct {
	Store *store.Store

	SearchKnowledge        func(ctx context.Context, query, kind, project string, limit int) ([]store.SearchHit, error)
	SaveGlobalInstructions func(ctx context.Context, contentMD string) (store.SaveGlobalInstructionsResult, error)
	SaveLearning           func(ctx context.Context, in store.SaveLearningInput) (LearningSaveOutcome, error)
	UpdateLearningStatus   func(ctx context.Context, id string, status store.LearningStatus) (store.Learning, error)
	UpdateLearningScope    func(ctx context.Context, id, project string, languages []string) (store.Learning, error)
	DeleteLearning         func(ctx context.Context, id string) error
	DraftLearningMerge     func(ctx context.Context, sourceIDs []string) (LearningMergeDraft, error)
	ApplyLearningMerge     func(ctx context.Context, in store.ConsolidateLearningsInput) (store.ConsolidateLearningsResult, error)
	SaveResource           func(ctx context.Context, in store.SaveResourceInput) (store.Resource, error)
	DeleteResource         func(ctx context.Context, id string) error

	StartReviewAudit          func(ctx context.Context, reviewID string, revision int, mode string, reviewers []string) (store.ReviewAuditDetail, error)
	RetryReviewAuditRun       func(ctx context.Context, reviewID, auditID, reviewer string) (store.ReviewAuditDetail, error)
	CancelReviewAudit         func(ctx context.Context, reviewID, auditID, reason string) (store.ReviewAuditDetail, error)
	AskReviewFinding          func(ctx context.Context, reviewID, auditID string, findingID int64, bodyMD string) (store.ReviewAuditDetail, error)
	SetReviewFindingDecision  func(ctx context.Context, reviewID, auditID string, findingID int64, decision string) (store.ReviewAuditDetail, error)
	StageConfirmedFindings    func(ctx context.Context, reviewID, auditID string) (store.ReviewAuditDetail, error)
	SubmitReviewFixPlan       func(ctx context.Context, reviewID, auditID string, approvedIDs []int64, useQueued bool) (store.ReviewAuditDetail, error)
	UpdateReviewStatus        func(ctx context.Context, reviewID, status string, expectedRev int) (store.Review, error)
	DeleteReview              func(ctx context.Context, reviewID string) error
	CreateReviewComment       func(ctx context.Context, in *store.AddReviewCommentInput) (store.ReviewComment, error)
	UpdateReviewCommentStatus func(ctx context.Context, reviewID string, commentID int64, status string) (store.ReviewComment, error)
	SyncReviewBranch          func(ctx context.Context, reviewID string) (int, error)
	ReviewPresence            func(reviewID string) bool

	RequestTutorial             func(ctx context.Context, reviewID, focusPrompt string) (store.Tutorial, error)
	RetryTutorial               func(ctx context.Context, tutorialID string) (store.Tutorial, error)
	CancelTutorial              func(ctx context.Context, tutorialID string) (store.Tutorial, error)
	SetTutorialStepCompleted    func(ctx context.Context, tutorialID string, stepIndex int, completed bool) (store.TutorialStep, error)
	CreateTutorialComment       func(ctx context.Context, in *store.AddTutorialCommentInput) (store.TutorialComment, error)
	UpdateTutorialCommentStatus func(ctx context.Context, tutorialID string, commentID int64, status string) (store.TutorialComment, error)
	TutorialPresence            func(tutorialID string) bool
}

// Handler serves all server-rendered HTML pages, HTMX fragments, and static web assets.
type Handler struct {
	actions       Actions
	assets        AssetManifest
	assetsHandler http.Handler
	mux           *http.ServeMux
	handler       http.Handler
}

// New builds a Handler serving all browser pages and HTMX endpoints.
func New(actions Actions) *Handler {
	manifest, assetsHandler := newAssetsHandler()
	h := &Handler{
		actions:       actions,
		assets:        manifest,
		assetsHandler: assetsHandler,
		mux:           http.NewServeMux(),
	}
	h.registerRoutes()
	csrf := http.NewCrossOriginProtection()
	h.handler = csrf.Handler(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if h.actions.Store == nil {
			http.Error(w, "knowledge store is not initialized", http.StatusServiceUnavailable)
			return
		}
		h.mux.ServeHTTP(w, r)
	}))
	return h
}

// ServeHTTP dispatches incoming browser page, HTMX, and asset requests.
func (h *Handler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if hasDotSegment(strings.TrimPrefix(r.URL.Path, "/")) {
		http.NotFound(w, r)
		return
	}
	if strings.HasPrefix(r.URL.Path, "/assets/") || r.URL.Path == "/assets" {
		h.assetsHandler.ServeHTTP(w, r)
		return
	}
	// Never hijack unknown API or MCP endpoints with HTML responses.
	if r.URL.Path == "/mcp" || strings.HasPrefix(r.URL.Path, "/mcp/") ||
		r.URL.Path == "/api" || strings.HasPrefix(r.URL.Path, "/api/") ||
		r.URL.Path == "/ui/api" || strings.HasPrefix(r.URL.Path, "/ui/api/") ||
		r.URL.Path == "/reviews/api" || strings.HasPrefix(r.URL.Path, "/reviews/api/") ||
		r.URL.Path == "/tutorials/api" || strings.HasPrefix(r.URL.Path, "/tutorials/api/") {
		http.NotFound(w, r)
		return
	}
	h.handler.ServeHTTP(w, r)
}

func (h *Handler) registerRoutes() {
	h.registerKBRoutes()
	h.registerReviewRoutes()
	h.registerTutorialRoutes()
}

func renderOK(w http.ResponseWriter, r *http.Request, c templ.Component) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)
	_ = c.Render(r.Context(), w)
}

func writeHTMXError(w http.ResponseWriter, err error) {
	status := http.StatusInternalServerError
	switch {
	case errors.Is(err, store.ErrNotFound):
		status = http.StatusNotFound
	case errors.Is(err, store.ErrInvalidInput):
		status = http.StatusBadRequest
	case errors.Is(err, store.ErrConflict):
		status = http.StatusConflict
	case errors.Is(err, ErrServiceUnavailable):
		status = http.StatusServiceUnavailable
	default:
		if _, ok := errors.AsType[*store.LearningConflictError](err); ok {
			status = http.StatusConflict
		} else if _, ok := errors.AsType[*secrets.FindingsError](err); ok {
			status = http.StatusUnprocessableEntity
		}
	}
	http.Error(w, err.Error(), status)
}

func writeJSON(w http.ResponseWriter, v any) {
	raw, err := json.Marshal(v, jsontext.EscapeForHTML(true))
	if err != nil {
		http.Error(w, "failed to encode response", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write(raw)
}

func setHXTrigger(w http.ResponseWriter, payload any) {
	raw, err := json.Marshal(payload)
	if err != nil {
		return
	}
	w.Header().Set("Hx-Trigger", string(raw))
}

func parseIntQuery(r *http.Request, key string) int {
	raw := strings.TrimSpace(r.URL.Query().Get(key))
	if raw == "" {
		return 0
	}
	v, err := strconv.Atoi(raw)
	if err != nil {
		return 0
	}
	return v
}

func parseIntForm(r *http.Request, key string) int {
	raw := strings.TrimSpace(r.FormValue(key))
	if raw == "" {
		return 0
	}
	v, err := strconv.Atoi(raw)
	if err != nil {
		return 0
	}
	return v
}

func parseInt64Path(r *http.Request, key string) (int64, error) {
	raw := strings.TrimSpace(r.PathValue(key))
	v, err := strconv.ParseInt(raw, 10, 64)
	if err != nil {
		return 0, fmt.Errorf("%w: invalid %s", store.ErrInvalidInput, key)
	}
	return v, nil
}
