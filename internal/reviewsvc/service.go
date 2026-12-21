// Package reviewsvc implements the krakozhia code review, Temporal multi-agent audit, and live event service.
package reviewsvc

import (
	"context"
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
	RequestRetryNode(ctx context.Context, workflowID, firstExecutionRunID, nodeKey string, reviewer reviewwf.Reviewer) error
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

// Service manages code reviews, Temporal review audits, MCP review tools, and live review event streams.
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

// New constructs a review Service with its event hub and background task lifecycle.
func New(cfg Config) *Service {
	bgCtx, bgCancel := context.WithCancel(context.Background())
	hub := newReviewEventHub()
	hub.bus = cfg.EventBus
	return &Service{
		store:        cfg.Store,
		branchSyncer: cfg.BranchSyncer,
		auditWF:      cfg.AuditWF,
		publicURL:    httpx.NormalizePublicURL(cfg.PublicURL),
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

// ReviewURL returns the canonical web link for reviewID using the service public URL configuration.
func (s *Service) ReviewURL(reviewID string) string {
	return httpx.EntityURL(s.publicURL, "/reviews/", reviewID)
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
