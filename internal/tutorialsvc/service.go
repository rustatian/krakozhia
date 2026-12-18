// Package tutorialsvc implements the krakozhia Learn the PR tutorial API, MCP tools, archive export, and live SSE service.
package tutorialsvc

import (
	"context"
	"net/http"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

// Config configures a tutorial Service.
type Config struct {
	Store     *store.Store
	PublicURL string
	Keepalive time.Duration
	EventBus  *eventbus.Bus
}

// Service manages tutorials, worker claims and heartbeats, MCP tutorial tools, and live tutorial SSE streams.
type Service struct {
	store     *store.Store
	publicURL string
	hub       *tutorialEventHub
	bus       *eventbus.Bus
}

// New constructs a tutorial Service with its SSE event hub.
func New(cfg Config) *Service {
	hub := newTutorialEventHub(cfg.Keepalive)
	hub.bus = cfg.EventBus
	return &Service{
		store:     cfg.Store,
		publicURL: strings.TrimRight(strings.TrimSpace(cfg.PublicURL), "/"),
		hub:       hub,
		bus:       cfg.EventBus,
	}
}

// Close closes all active tutorial SSE streams and stops hub timers.
func (s *Service) Close() {
	if s == nil {
		return
	}
	if s.hub != nil {
		s.hub.close()
	}
}

// IsWorkerOnline reports whether any global tutorial worker or per-tutorial watcher is connected.
func (s *Service) IsWorkerOnline(tutorialID string) bool {
	if s == nil {
		return false
	}
	return s.hub.isWorkerOnline(tutorialID)
}

// OnlineWorkerCount returns the count of connected global tutorial workers.
func (s *Service) OnlineWorkerCount() int {
	if s == nil {
		return 0
	}
	return s.hub.onlineWorkerCount()
}

func (s *Service) bestEffortTutorialSummary(ctx context.Context, tutorialID string) *store.TutorialSummary {
	if s == nil || s.store == nil || strings.TrimSpace(tutorialID) == "" || ctx == nil {
		return nil
	}
	ts, err := s.store.GetTutorialSummary(ctx, tutorialID)
	if err != nil {
		return nil
	}
	return &ts
}

// RegisterAPIRoutes registers all Bearer-authenticated /api/v1/tutorials/* endpoints using the caller's route wrapper.
func (s *Service) RegisterAPIRoutes(handle func(pattern string, fn http.HandlerFunc)) {
	handle("POST /api/v1/tutorials", s.handleCreateTutorial)
	handle("GET /api/v1/tutorials", s.handleListTutorials)
	handle("GET /api/v1/tutorials/events", s.handleWatchGlobalTutorialEvents)
	handle("GET /api/v1/tutorials/{id}", s.handleGetTutorial)
	handle("DELETE /api/v1/tutorials/{id}", s.handleDeleteTutorial)
	handle("POST /api/v1/tutorials/{id}/steps", s.handlePushTutorialSteps)
	handle("POST /api/v1/tutorials/{id}/claim", s.handleClaimTutorial)
	handle("POST /api/v1/tutorials/{id}/heartbeat", s.handleHeartbeatTutorial)
	handle("POST /api/v1/tutorials/{id}/status", s.handleUpdateTutorialStatus)
	handle("GET /api/v1/tutorials/{id}/events", s.handleWatchSingleTutorialEvents)
}

// RegisterBrowserRoutes registers same-origin browser step-file, SSE, and archive endpoints using the caller's route wrapper.
func (s *Service) RegisterBrowserRoutes(handle func(pattern string, fn http.HandlerFunc)) {
	handle("GET /tutorials/api/tutorials/{id}/steps/{stepIndex}/files", s.handleGetTutorialStepFiles)
	handle("GET /tutorials/api/tutorials/{id}/events", s.handleBrowserTutorialEvents)
	handle("GET /tutorials/api/tutorials/{id}/archive.tar.gz", s.handleDownloadTutorialArchive)
}

func (s *Service) tutorialURL(ctx context.Context, r *http.Request, tutorialID string) string {
	return httpx.EntityURL(ctx, r, s.publicURL, "/tutorials/", tutorialID)
}

// TutorialURL returns the canonical web link for tutorialID using the service public URL configuration.
func (s *Service) TutorialURL(ctx context.Context, tutorialID string) string {
	return s.tutorialURL(ctx, nil, tutorialID)
}
