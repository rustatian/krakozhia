// Package reviewsvc implements the krakozhia code review, Temporal multi-agent audit, and live SSE service.
package reviewsvc

import (
	"context"
	"net/http"
	"strings"
	"sync"

	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/store"
)

// BranchFetcher fetches updated branch snapshots from GitHub for existing reviews.
type BranchFetcher interface {
	FetchBranchSnapshot(ctx context.Context, req *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error)
}

// AuditWorkflowClient abstracts Temporal workflow orchestration so review handlers stay testable without a cluster.
type AuditWorkflowClient interface {
	StartAudit(ctx context.Context, workflowID string, in reviewwf.ReviewAuditInput) (string, string, error)
	RequestFollowup(ctx context.Context, workflowID, firstExecutionRunID string, req reviewwf.FollowupRequest) error
	RequestRetryReviewer(ctx context.Context, workflowID, firstExecutionRunID string, reviewer reviewwf.Reviewer) error
	SignalComplete(ctx context.Context, workflowID, runID, reason string) error
	CancelAudit(ctx context.Context, workflowID, firstExecutionRunID string) error
	WorkflowURL(workflowID, runID string) string
}

// Config configures a review Service.
type Config struct {
	Store        *store.Store
	BranchSyncer BranchFetcher
	AuditWF      AuditWorkflowClient
	PublicURL    string
	EventBus     *eventbus.Bus
}

// Service manages code reviews, Temporal review audits, MCP review tools, and live review SSE streams.
type Service struct {
	store        *store.Store
	branchSyncer BranchFetcher
	auditWF      AuditWorkflowClient
	publicURL    string
	hub          *reviewEventHub
	bus          *eventbus.Bus

	bgMu     sync.Mutex
	bgClosed bool
	bgCtx    context.Context
	bgCancel context.CancelFunc
	bgWG     sync.WaitGroup
}

// New constructs a review Service with its SSE event hub and background task lifecycle.
func New(cfg Config) *Service {
	bgCtx, bgCancel := context.WithCancel(context.Background())
	hub := newReviewEventHub()
	hub.bus = cfg.EventBus
	return &Service{
		store:        cfg.Store,
		branchSyncer: cfg.BranchSyncer,
		auditWF:      cfg.AuditWF,
		publicURL:    strings.TrimRight(strings.TrimSpace(cfg.PublicURL), "/"),
		hub:          hub,
		bus:          cfg.EventBus,
		bgCtx:        bgCtx,
		bgCancel:     bgCancel,
	}
}

func (s *Service) startBackground(fn func(context.Context)) {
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

// CloseStreams closes active live review streams without waiting on background workflow tasks.
func (s *Service) CloseStreams() {
	if s != nil && s.hub != nil {
		s.hub.close()
	}
}

// Close closes active SSE review streams and drains background audit workflow tasks.
func (s *Service) Close() {
	if s == nil {
		return
	}
	s.CloseStreams()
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

// IsAgentOnline reports whether a review watch agent is actively listening or in replying grace for reviewID.
func (s *Service) IsAgentOnline(reviewID string) bool {
	if s == nil {
		return false
	}
	return s.hub.isAgentOnline(reviewID)
}

// ActiveAgentCount returns the number of reviews with an online or actively replying review agent.
func (s *Service) ActiveAgentCount() int {
	if s == nil {
		return 0
	}
	return s.hub.activeAgentCount()
}

func (s *Service) publishBusEvent(ev eventbus.Event) {
	if s != nil && s.bus != nil {
		s.bus.Publish(ev)
	}
}

func (s *Service) bestEffortReviewSummary(ctx context.Context, reviewID string) *store.ReviewSummary {
	if s == nil || s.store == nil || strings.TrimSpace(reviewID) == "" {
		return nil
	}
	rs, err := s.store.GetReviewSummary(ctx, reviewID)
	if err != nil {
		return nil
	}
	return &rs
}

// RegisterAPIRoutes registers all Bearer-authenticated /api/v1/reviews/* endpoints using the caller's route wrapper.
func (s *Service) RegisterAPIRoutes(handle func(pattern string, fn http.HandlerFunc)) {
	handle("POST /api/v1/reviews", s.handleCreateReview)
	handle("POST /api/v1/reviews/{id}/revisions", s.handleAddReviewRevision)
	handle("POST /api/v1/reviews/{id}/sync", s.handleSyncReviewBranch)
	handle("GET /api/v1/reviews", s.handleListReviews)
	handle("GET /api/v1/reviews/{id}", s.handleGetReview)
	handle("GET /api/v1/reviews/{id}/audit-context", s.handleGetReviewAuditContext)
	handle("GET /api/v1/reviews/{id}/events", s.handleWatchReviewEvents)
	handle("DELETE /api/v1/reviews/{id}", s.handleDeleteReview)
	handle("POST /api/v1/reviews/{id}/audits", s.handleStartReviewAudit)
	handle("GET /api/v1/reviews/{id}/audits", s.handleListReviewAudits)
	handle("GET /api/v1/reviews/{id}/audits/{auditID}", s.handleGetReviewAudit)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/cancel", s.handleCancelReviewAudit)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/status", s.handleUpdateReviewAuditRunStatus)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/complete", s.handleCompleteReviewAuditRun)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/fail", s.handleFailReviewAuditRun)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/retry", s.handleRetryReviewAuditRun)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/finalize", s.handleFinalizeReviewAudit)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/findings/{findingID}/ask", s.handleAskReviewFinding)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/findings/{findingID}/decision", s.handleSetReviewFindingDecision)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/findings/{findingID}/reply", s.handleReplyReviewFinding)
	handle("POST /api/v1/reviews/{id}/audits/{auditID}/fix-plan", s.handleSubmitReviewFixPlan)
}

// RegisterBrowserRoutes registers same-origin browser diff-island and SSE endpoints using the caller's route wrapper.
func (s *Service) RegisterBrowserRoutes(handle func(pattern string, fn http.HandlerFunc)) {
	handle("GET /reviews/api/reviews/{id}/files/{fileID}", s.handleGetReviewFile)
	handle("GET /reviews/api/reviews/{id}/compare-file", s.handleGetReviewCompareFile)
	handle("GET /reviews/api/reviews/{id}/events", s.handleBrowserReviewEvents)
	handle("POST /reviews/api/reviews/{id}/files/{fileID}/viewed", s.handleBrowserSetFileViewed)
}

func (s *Service) reviewURL(ctx context.Context, r *http.Request, reviewID string) string {
	return httpx.EntityURL(ctx, r, s.publicURL, "/reviews/", reviewID)
}

// ReviewURL returns the canonical web link for reviewID using the service public URL configuration.
func (s *Service) ReviewURL(ctx context.Context, reviewID string) string {
	return s.reviewURL(ctx, nil, reviewID)
}

// AuditWorkflowURL returns the Temporal Web UI execution URL when configured.
func (s *Service) AuditWorkflowURL(workflowID, runID string) string {
	return s.auditWorkflowURL(workflowID, runID)
}

// TemporalUIURL returns the configured Temporal Web UI base URL, if available.
func (s *Service) TemporalUIURL() string {
	if s == nil || s.auditWF == nil {
		return ""
	}
	if p, ok := s.auditWF.(interface{ UIURL() string }); ok {
		return p.UIURL()
	}
	return ""
}

// HasAuditWorkflow reports whether Temporal audit workflows are configured.
func (s *Service) HasAuditWorkflow() bool {
	return s != nil && s.auditWF != nil
}

// HasBranchSyncer reports whether GitHub branch syncing is configured for reviews.
func (s *Service) HasBranchSyncer() bool {
	return s != nil && s.branchSyncer != nil
}
