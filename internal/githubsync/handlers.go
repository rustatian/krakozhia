package githubsync

import (
	"cmp"
	"context"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	maxSummaryRunes       = 2000
	maxHydrationQueueSize = 1024
)

// EventStore abstracts persistence methods required by EventProcessor.
type EventStore interface {
	UpsertGitHubInstallation(ctx context.Context, inst store.GitHubInstallation) error
	MarkGitHubInstallationRemoved(ctx context.Context, id int64, suspendedAt, removedAt *time.Time) error
	UpsertGitHubRepoLive(ctx context.Context, repo store.GitHubRepo) error
	ClearRepoInstallation(ctx context.Context, repoFullName string, installationID int64) error
	GetGitHubRepo(ctx context.Context, fullName string) (store.GitHubRepo, error)
	GetGitHubItem(ctx context.Context, id string) (store.GitHubItem, error)
	UpsertGitHubItemFromWebhook(ctx context.Context, item store.GitHubItem, preserveGraphQLFields bool) (store.UpsertGitHubItemResult, error)
	UpsertGitHubComment(ctx context.Context, c store.GitHubComment) (created bool, commentCount int, reviewDecision string, err error)
	DeleteGitHubComment(ctx context.Context, id string) (itemID string, commentCount int, reviewDecision string, err error)
	SetReviewThreadResolved(ctx context.Context, threadID string, commentIDs []string, resolved bool) (itemID string, updated int64, err error)
	UpsertGitHubCheckRun(ctx context.Context, cr store.GitHubCheckRun) ([]string, error)
	UpsertGitHubMilestone(ctx context.Context, m store.GitHubMilestone) error
	DeleteGitHubMilestone(ctx context.Context, repoFullName string, number int) error
	ListProjectsForRepo(ctx context.Context, repoFullName string) ([]string, error)
	ResolveProjectAlias(ctx context.Context, project string) (string, error)
}

var (
	_ EventStore       = (*store.Store)(nil)
	_ WebhookProcessor = (*EventProcessor)(nil)
)

// HydrationQueue coalesces repository sync requests into at most one queued sync per repository
// and coalesces full-reconciliation requests into a single pending sweep.
type HydrationQueue struct {
	syncFn  func(context.Context, string) error
	log     *slog.Logger
	maxSize int

	mu               sync.Mutex
	reconcileFn      func(context.Context) error
	pendingReconcile bool
	pending          map[string]struct{}
	wake             chan struct{}
}

// NewHydrationQueue creates a bounded coalescing HydrationQueue that invokes syncFn sequentially.
func NewHydrationQueue(syncFn func(context.Context, string) error, logger *slog.Logger) *HydrationQueue {
	if logger == nil {
		logger = slog.Default()
	}
	return &HydrationQueue{
		syncFn:  syncFn,
		log:     logger,
		maxSize: maxHydrationQueueSize,
		pending: make(map[string]struct{}),
		wake:    make(chan struct{}, 1),
	}
}

// SetReconcileFunc configures the callback invoked for coalesced full reconciliation sweeps.
func (q *HydrationQueue) SetReconcileFunc(fn func(context.Context) error) {
	if q == nil {
		return
	}
	q.mu.Lock()
	q.reconcileFn = fn
	q.mu.Unlock()
}

// EnqueueReconcileAll schedules a coalesced full reconciliation sweep across all allowlisted installations.
func (q *HydrationQueue) EnqueueReconcileAll() {
	if q == nil {
		return
	}
	q.mu.Lock()
	q.pendingReconcile = true
	q.mu.Unlock()

	select {
	case q.wake <- struct{}{}:
	default:
	}
}

// Enqueue schedules repoFullName for asynchronous hydration, coalescing duplicate entries.
func (q *HydrationQueue) Enqueue(repoFullName string) {
	if q == nil {
		return
	}
	owner, name, ok := store.ParseGitHubRepo(repoFullName)
	if !ok {
		return
	}
	key := strings.ToLower(owner + "/" + name)

	q.mu.Lock()
	if _, exists := q.pending[key]; exists {
		q.mu.Unlock()
		return
	}
	if len(q.pending) >= q.maxSize {
		q.mu.Unlock()
		q.log.Warn("github hydration queue full, dropping repo", "repo", key)
		return
	}
	q.pending[key] = struct{}{}
	q.mu.Unlock()

	select {
	case q.wake <- struct{}{}:
	default:
	}
}

// Run drains queued reconciliations and repositories until ctx is canceled.
func (q *HydrationQueue) Run(ctx context.Context) {
	if q == nil {
		return
	}
	q.mu.Lock()
	hasWorkFn := q.syncFn != nil || q.reconcileFn != nil
	q.mu.Unlock()
	if !hasWorkFn {
		return
	}
	for {
		for {
			if ctx.Err() != nil {
				return
			}
			if reconcileFn, ok := q.popReconcile(); ok {
				if reconcileFn != nil {
					if err := reconcileFn(ctx); err != nil && ctx.Err() == nil {
						q.log.Warn("github reconciliation sweep failed", "err", err)
					}
				}
				continue
			}
			repo, ok := q.popOne()
			if !ok {
				break
			}
			if q.syncFn == nil {
				continue
			}
			if err := q.syncFn(ctx, repo); err != nil && ctx.Err() == nil {
				q.log.Warn("github hydration sync failed", "repo", repo, "err", err)
			}
		}
		select {
		case <-ctx.Done():
			return
		case <-q.wake:
		}
	}
}

func (q *HydrationQueue) popReconcile() (func(context.Context) error, bool) {
	q.mu.Lock()
	defer q.mu.Unlock()
	if !q.pendingReconcile {
		return nil, false
	}
	q.pendingReconcile = false
	clear(q.pending)
	return q.reconcileFn, true
}

func (q *HydrationQueue) popOne() (string, bool) {
	q.mu.Lock()
	defer q.mu.Unlock()
	for repo := range q.pending {
		delete(q.pending, repo)
		return repo, true
	}
	return "", false
}

// EventProcessorConfig configures EventProcessor.
type EventProcessorConfig struct {
	Store          EventStore
	Allowlist      Allowlist
	HydrationQueue *HydrationQueue
	EventBus       *eventbus.Bus
	Logger         *slog.Logger
	Now            func() time.Time
}

// EventProcessor decodes verified GitHub webhook payloads and updates live PostgreSQL state.
type EventProcessor struct {
	store     EventStore
	allowlist Allowlist
	hydration *HydrationQueue
	bus       *eventbus.Bus
	log       *slog.Logger
	now       func() time.Time
}

// NewEventProcessor returns a configured EventProcessor implementing WebhookProcessor.
func NewEventProcessor(cfg EventProcessorConfig) *EventProcessor {
	logger := cfg.Logger
	if logger == nil {
		logger = slog.Default()
	}
	nowFn := cfg.Now
	if nowFn == nil {
		nowFn = func() time.Time { return time.Now().UTC() }
	}
	return &EventProcessor{
		store:     cfg.Store,
		allowlist: cfg.Allowlist,
		hydration: cfg.HydrationQueue,
		bus:       cfg.EventBus,
		log:       logger,
		now:       nowFn,
	}
}

// Process routes one verified webhook delivery to its typed event handler.
func (p *EventProcessor) Process(ctx context.Context, event, _ string, payload []byte) (result, repoFullName string, err error) {
	switch strings.ToLower(strings.TrimSpace(event)) {
	case "installation":
		return p.handleInstallation(ctx, payload)
	case "installation_repositories":
		return p.handleInstallationRepositories(ctx, payload)
	case "repository":
		return p.handleRepository(ctx, payload)
	case "release":
		return p.handleRelease(ctx, payload)
	case "push":
		return p.handlePush(ctx, payload)
	case "pull_request":
		return p.handlePullRequest(ctx, payload)
	case "pull_request_review":
		return p.handlePullRequestReview(ctx, payload)
	case "pull_request_review_comment":
		return p.handlePullRequestReviewComment(ctx, payload)
	case "pull_request_review_thread":
		return p.handlePullRequestReviewThread(ctx, payload)
	case "issues":
		return p.handleIssues(ctx, payload)
	case "issue_comment":
		return p.handleIssueComment(ctx, payload)
	case "milestone":
		return p.handleMilestone(ctx, payload)
	case "check_run":
		return p.handleCheckRun(ctx, payload)
	case "check_suite":
		return p.handleCheckSuite(ctx, payload)
	case "status":
		return p.handleStatus(ctx, payload)
	case "discussion":
		return p.handleDiscussion(ctx, payload)
	case "discussion_comment":
		return p.handleDiscussionComment(ctx, payload)
	default:
		return "ignored", "", nil
	}
}

// Installation, repository, release, push, and milestone handlers.

func (p *EventProcessor) handleInstallation(ctx context.Context, payload []byte) (string, string, error) {
	var ev whInstallationEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode installation: %w", err)
	}
	if ev.Installation == nil || ev.Installation.ID <= 0 || ev.Installation.Account == nil {
		return "ignored", "", nil
	}
	login := strings.TrimSpace(ev.Installation.Account.Login)
	if !p.allowlist.AllowsOwner(login) {
		return "ignored", "", nil
	}
	now := p.now().UTC()
	switch strings.ToLower(strings.TrimSpace(ev.Action)) {
	case "created", "unsuspend", "new_permissions_accepted":
		instType, ok := normalizeAccountType(ev.Installation.Account.Type)
		if !ok {
			return "ignored", "", nil
		}
		if err := p.store.UpsertGitHubInstallation(ctx, store.GitHubInstallation{
			ID:           ev.Installation.ID,
			AccountLogin: login,
			AccountType:  instType,
		}); err != nil {
			return "", "", err
		}
		if p.hydration != nil {
			if strings.EqualFold(strings.TrimSpace(ev.Installation.RepositorySelection), "all") || len(ev.Repositories) == 0 {
				p.hydration.EnqueueReconcileAll()
			} else {
				for _, r := range ev.Repositories {
					if p.allowlist.AllowsRepo(r.FullName) {
						p.hydration.Enqueue(r.FullName)
					}
				}
			}
		}
	case "deleted":
		if err := p.store.MarkGitHubInstallationRemoved(ctx, ev.Installation.ID, nil, &now); err != nil {
			return "", "", err
		}
	case "suspend":
		suspendedAt := parseOptionalTimePtr(ev.Installation.SuspendedAt)
		if suspendedAt == nil {
			suspendedAt = &now
		}
		if err := p.store.MarkGitHubInstallationRemoved(ctx, ev.Installation.ID, suspendedAt, nil); err != nil {
			return "", "", err
		}
	default:
		return "ignored", "", nil
	}
	p.bus.Publish(eventbus.Event{
		Topic:      eventbus.TopicGitHub,
		Action:     "repo.updated",
		TargetID:   fmt.Sprintf("installation:%d", ev.Installation.ID),
		OccurredAt: now,
	})
	return "ok", "", nil
}

func (p *EventProcessor) handleInstallationRepositories(ctx context.Context, payload []byte) (string, string, error) {
	var ev whInstallationReposEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode installation_repositories: %w", err)
	}
	if ev.Installation == nil || ev.Installation.ID <= 0 || ev.Installation.Account == nil {
		return "ignored", "", nil
	}
	login := strings.TrimSpace(ev.Installation.Account.Login)
	if !p.allowlist.AllowsOwner(login) {
		return "ignored", "", nil
	}
	affected := 0
	switch strings.ToLower(strings.TrimSpace(ev.Action)) {
	case "added":
		instType, ok := normalizeAccountType(ev.Installation.Account.Type)
		if !ok {
			return "ignored", "", nil
		}
		if err := p.store.UpsertGitHubInstallation(ctx, store.GitHubInstallation{
			ID:           ev.Installation.ID,
			AccountLogin: login,
			AccountType:  instType,
		}); err != nil {
			return "", "", err
		}
		for _, r := range ev.RepositoriesAdded {
			if !p.allowlist.AllowsRepo(r.FullName) {
				continue
			}
			p.hydration.Enqueue(r.FullName)
			affected++
		}
	case "removed":
		for _, r := range ev.RepositoriesRemoved {
			owner, name, ok := store.ParseGitHubRepo(r.FullName)
			if !ok || !p.allowlist.AllowsRepo(r.FullName) {
				continue
			}
			if err := p.store.ClearRepoInstallation(ctx, owner+"/"+name, ev.Installation.ID); err != nil {
				return "", owner + "/" + name, err
			}
			affected++
		}
	default:
		return "ignored", "", nil
	}
	if affected == 0 {
		return "ignored", "", nil
	}
	p.bus.Publish(eventbus.Event{
		Topic:      eventbus.TopicGitHub,
		Action:     "repo.updated",
		TargetID:   fmt.Sprintf("installation:%d", ev.Installation.ID),
		OccurredAt: p.now().UTC(),
	})
	return "ok", "", nil
}

func (p *EventProcessor) handleRepository(ctx context.Context, payload []byte) (string, string, error) {
	var ev whRepositoryEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode repository: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed {
		return "ignored", full, nil
	}
	now := p.now().UTC()
	action := strings.ToLower(strings.TrimSpace(ev.Action))
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, func(r *store.GitHubRepo) {
		switch action {
		case "archived", "deleted":
			r.IsArchived = true
		case "unarchived":
			r.IsArchived = false
		}
	})
	if err != nil {
		return "", full, err
	}
	if action == "created" || action == "unarchived" {
		p.hydration.Enqueue(full)
	}
	p.bus.Publish(eventbus.Event{
		Topic:           eventbus.TopicGitHub,
		Action:          "repo.updated",
		Project:         stored.Project,
		TargetID:        full,
		AffectsProjects: true,
		OccurredAt:      now,
	})
	return "ok", full, nil
}

func (p *EventProcessor) handleRelease(ctx context.Context, payload []byte) (string, string, error) {
	var ev whReleaseEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode release: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed {
		return "ignored", full, nil
	}
	switch strings.ToLower(strings.TrimSpace(ev.Action)) {
	case "published", "released":
	default:
		return "ignored", full, nil
	}
	if ev.Release == nil || ev.Release.Draft || ev.Release.Prerelease {
		return "ignored", full, nil
	}
	tag := strings.TrimSpace(ev.Release.TagName)
	if tag == "" {
		return "ignored", full, nil
	}
	now := p.now().UTC()
	relAt := parseOptionalTimePtr(ev.Release.PublishedAt)
	if relAt == nil {
		relAt = parseOptionalTimePtr(ev.Release.CreatedAt)
	}
	if relAt == nil {
		relAt = &now
	}
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, func(r *store.GitHubRepo) {
		r.LatestReleaseTag = tag
		r.LatestReleaseAt = relAt
	})
	if err != nil {
		return "", full, err
	}
	p.bus.Publish(eventbus.Event{
		Topic:      eventbus.TopicGitHub,
		Action:     "repo.updated",
		Project:    stored.Project,
		TargetID:   full,
		OccurredAt: now,
		Activity: &eventbus.Activity{
			Topic:      eventbus.TopicGitHub,
			Action:     "repo.updated",
			Project:    stored.Project,
			TargetID:   full,
			Title:      fmt.Sprintf("%s %s", full, tag),
			Detail:     "release " + strings.ToLower(strings.TrimSpace(ev.Action)),
			OccurredAt: now,
		},
	})
	return "ok", full, nil
}

func (p *EventProcessor) handlePush(ctx context.Context, payload []byte) (string, string, error) {
	var ev whPushEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode push: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed {
		return "ignored", full, nil
	}
	now := p.now().UTC()
	pushedAt := ev.Repository.PushedAt.ptr()
	if pushedAt == nil {
		pushedAt = &now
	}
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, func(r *store.GitHubRepo) {
		r.PushedAt = pushedAt
	})
	if err != nil {
		return "", full, err
	}
	p.bus.Publish(eventbus.Event{
		Topic:      eventbus.TopicGitHub,
		Action:     "repo.updated",
		Project:    stored.Project,
		TargetID:   full,
		OccurredAt: now,
	})
	return "ok", full, nil
}

func (p *EventProcessor) handleMilestone(ctx context.Context, payload []byte) (string, string, error) {
	var ev whMilestoneEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode milestone: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.Milestone == nil || ev.Milestone.Number <= 0 {
		return "ignored", full, nil
	}
	now := p.now().UTC()
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	action := strings.ToLower(strings.TrimSpace(ev.Action))
	if action == "deleted" {
		if err := p.store.DeleteGitHubMilestone(ctx, full, ev.Milestone.Number); err != nil {
			return "", full, err
		}
	} else {
		state := strings.ToLower(strings.TrimSpace(ev.Milestone.State))
		if action == "closed" {
			state = "closed"
		} else if state == "" {
			state = "open"
		}
		title, _ := secrets.Redact(strings.TrimSpace(ev.Milestone.Title))
		if err := p.store.UpsertGitHubMilestone(ctx, store.GitHubMilestone{
			RepoFullName: full,
			Number:       ev.Milestone.Number,
			Title:        title,
			Description:  redactAndTruncate(ev.Milestone.Description, maxSummaryRunes),
			State:        state,
			DueOn:        parseOptionalTimePtr(ev.Milestone.DueOn),
			OpenIssues:   ev.Milestone.OpenIssues,
			ClosedIssues: ev.Milestone.ClosedIssues,
			UpdatedAt:    parseTimeOrNow(ev.Milestone.UpdatedAt, now),
		}); err != nil {
			return "", full, err
		}
	}
	p.bus.Publish(eventbus.Event{
		Topic:      eventbus.TopicGitHub,
		Action:     "repo.updated",
		Project:    stored.Project,
		TargetID:   full,
		OccurredAt: now,
	})
	return "ok", full, nil
}

// mergeAndUpsertRepo loads any existing stored repo first so partial webhook payloads never wipe metadata.
func (p *EventProcessor) mergeAndUpsertRepo(
	ctx context.Context,
	in *whRepository,
	installationID *int64,
	lastWebhookAt *time.Time,
	mutate func(*store.GitHubRepo),
) (store.GitHubRepo, error) {
	owner, name, ok := store.ParseGitHubRepo(in.FullName)
	if !ok {
		return store.GitHubRepo{}, fmt.Errorf("invalid repository full_name %q", in.FullName)
	}
	full := owner + "/" + name
	existing, err := p.store.GetGitHubRepo(ctx, full)
	missing := errors.Is(err, store.ErrNotFound)
	if err != nil && !missing {
		return store.GitHubRepo{}, err
	}

	var repo store.GitHubRepo
	if missing {
		project, projErr := p.resolveProject(ctx, full, name)
		if projErr != nil {
			return store.GitHubRepo{}, projErr
		}
		repo = store.GitHubRepo{
			FullName: full,
			Owner:    owner,
			Name:     name,
			Project:  project,
			Topics:   []string{},
		}
	} else {
		repo = existing
		if repo.Topics == nil {
			repo.Topics = []string{}
		}
	}

	var prevInstID *int64
	if !missing {
		prevInstID = existing.InstallationID
	}
	applyRepoFields(&repo, in, installationID, lastWebhookAt)
	if mutate != nil {
		mutate(&repo)
	}
	if err := p.store.UpsertGitHubRepoLive(ctx, repo); err != nil {
		return store.GitHubRepo{}, err
	}
	needHydration := missing && isPartialRepoPayload(in)
	if installationID != nil && (prevInstID == nil || *prevInstID != *installationID) {
		stored, getErr := p.store.GetGitHubRepo(ctx, full)
		if getErr != nil {
			return store.GitHubRepo{}, getErr
		}
		repo = stored
		if stored.InstallationID == nil || *stored.InstallationID != *installationID {
			needHydration = true
		}
	}
	if needHydration {
		p.hydration.Enqueue(full)
	}
	return repo, nil
}

func applyRepoFields(repo *store.GitHubRepo, in *whRepository, installationID *int64, lastWebhookAt *time.Time) {
	if in.Description != nil {
		desc, _ := secrets.Redact(strings.TrimSpace(*in.Description))
		repo.Description = desc
	}
	if in.Private != nil {
		repo.IsPrivate = *in.Private
	}
	if in.Archived != nil {
		repo.IsArchived = *in.Archived
	}
	if in.HasDiscussions != nil {
		repo.HasDiscussions = *in.HasDiscussions
	}
	if in.Topics != nil {
		repo.Topics = slices.Clone(*in.Topics)
	}
	if in.StargazersCount != nil {
		repo.StargazersCount = *in.StargazersCount
	}
	if in.ForksCount != nil {
		repo.ForksCount = *in.ForksCount
	}
	if in.DefaultBranch != nil && strings.TrimSpace(*in.DefaultBranch) != "" {
		repo.DefaultBranch = strings.TrimSpace(*in.DefaultBranch)
	}
	if in.HTMLURL != nil && strings.TrimSpace(*in.HTMLURL) != "" {
		repo.HTMLURL = strings.TrimSpace(*in.HTMLURL)
	}
	if in.Visibility != nil && strings.TrimSpace(*in.Visibility) != "" {
		repo.Visibility = strings.ToLower(strings.TrimSpace(*in.Visibility))
	}
	if in.Language != nil && strings.TrimSpace(*in.Language) != "" {
		repo.PrimaryLanguage = strings.TrimSpace(*in.Language)
	}
	if pushed := in.PushedAt.ptr(); pushed != nil {
		repo.PushedAt = pushed
	}
	if installationID != nil {
		repo.InstallationID = installationID
	}
	if lastWebhookAt != nil {
		repo.LastWebhookAt = lastWebhookAt
	}
}

func isPartialRepoPayload(in *whRepository) bool {
	return in.Description == nil || in.Topics == nil || in.Private == nil || in.StargazersCount == nil
}

// Item handlers (pull_request, issues, discussion).

func (p *EventProcessor) handlePullRequest(ctx context.Context, payload []byte) (string, string, error) {
	var ev whPullRequestEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode pull_request: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.PullRequest == nil || ev.PullRequest.Number <= 0 {
		return "ignored", full, nil
	}
	owner, _, _ := store.ParseGitHubRepo(full)
	now := p.now().UTC()
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	action := strings.ToLower(strings.TrimSpace(ev.Action))
	item := buildPRItem(owner, full, stored.Project, action, ev.PullRequest, now)
	return p.upsertItemAndPublish(ctx, full, action, item, now)
}

func (p *EventProcessor) handleIssues(ctx context.Context, payload []byte) (string, string, error) {
	var ev whIssuesEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode issues: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.Issue == nil || ev.Issue.Number <= 0 || ev.Issue.PullRequest != nil {
		return "ignored", full, nil
	}
	owner, _, _ := store.ParseGitHubRepo(full)
	now := p.now().UTC()
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	action := strings.ToLower(strings.TrimSpace(ev.Action))
	if action == "deleted" {
		return p.handleItemDeleted(ctx, full, "issue", ev.Issue.Number, stored.Project, ev.Issue.Title, now)
	}
	item := buildIssueItem(owner, full, stored.Project, "issue", action, ev.Issue, now)
	return p.upsertItemAndPublish(ctx, full, action, item, now)
}

func (p *EventProcessor) handleDiscussion(ctx context.Context, payload []byte) (string, string, error) {
	var ev whDiscussionEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode discussion: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.Discussion == nil || ev.Discussion.Number <= 0 {
		return "ignored", full, nil
	}
	owner, _, _ := store.ParseGitHubRepo(full)
	now := p.now().UTC()
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	action := strings.ToLower(strings.TrimSpace(ev.Action))
	if action == "deleted" {
		return p.handleItemDeleted(ctx, full, "discussion", ev.Discussion.Number, stored.Project, ev.Discussion.Title, now)
	}
	item := buildDiscussionItem(owner, full, stored.Project, action, ev.Discussion, now)
	return p.upsertItemAndPublish(ctx, full, action, item, now)
}

func (p *EventProcessor) handleItemDeleted(ctx context.Context, repoFullName, kind string, number int, project, rawTitle string, now time.Time) (string, string, error) {
	itemID := fmt.Sprintf("%s#%s:%d", repoFullName, kind, number)
	existing, err := p.store.GetGitHubItem(ctx, itemID)
	if err != nil && !errors.Is(err, store.ErrNotFound) {
		return "", repoFullName, err
	}
	var openCountsChanged bool
	if err == nil {
		existing.State = "closed"
		existing.ClosedAt = &now
		existing.GitHubUpdatedAt = now
		res, err := p.store.UpsertGitHubItemFromWebhook(ctx, existing, true)
		if err != nil {
			return "", repoFullName, err
		}
		openCountsChanged = res.OpenCountsChanged
		if existing.Project != "" {
			project = existing.Project
		}
	}
	title, _ := secrets.Redact(strings.TrimSpace(cmp.Or(rawTitle, existing.Title)))
	p.bus.Publish(eventbus.Event{
		Topic:           eventbus.TopicGitHub,
		Action:          "item.deleted",
		Project:         project,
		TargetID:        itemID,
		Deleted:         true,
		AffectsProjects: openCountsChanged,
		AffectsStats:    true,
		OccurredAt:      now,
		Activity: &eventbus.Activity{
			Topic:      eventbus.TopicGitHub,
			Action:     "item.deleted",
			Project:    project,
			TargetID:   itemID,
			Title:      fmt.Sprintf("%s #%d: %s", repoFullName, number, title),
			Detail:     kind + " deleted",
			OccurredAt: now,
		},
	})
	return "ok", repoFullName, nil
}

func (p *EventProcessor) upsertItemAndPublish(ctx context.Context, repoFullName, action string, item store.GitHubItem, now time.Time) (string, string, error) {
	if strings.TrimSpace(item.Title) == "" {
		p.hydration.Enqueue(repoFullName)
		return "ignored", repoFullName, nil
	}
	res, err := p.store.UpsertGitHubItemFromWebhook(ctx, item, true)
	if err != nil {
		return "", repoFullName, err
	}
	ev := eventbus.Event{
		Topic:           eventbus.TopicGitHub,
		Action:          "item.upserted",
		Project:         res.Item.Project,
		TargetID:        res.Item.ID,
		AffectsProjects: res.OpenCountsChanged,
		AffectsStats:    res.OpenCountsChanged,
		AffectsJobs:     res.ContentChanged,
		WakeJobs:        res.ContentChanged,
		OccurredAt:      now,
	}
	if res.Changed && isLifecycleItemAction(action) {
		ev.Activity = &eventbus.Activity{
			Topic:      eventbus.TopicGitHub,
			Action:     "item.upserted",
			Project:    res.Item.Project,
			TargetID:   res.Item.ID,
			Title:      fmt.Sprintf("%s #%d: %s", repoFullName, res.Item.Number, res.Item.Title),
			Detail:     cmp.Or(action, res.Item.State),
			OccurredAt: now,
		}
	}
	p.bus.Publish(ev)
	return "ok", repoFullName, nil
}

func isLifecycleItemAction(action string) bool {
	switch strings.ToLower(strings.TrimSpace(action)) {
	case "opened", "reopened", "closed", "created":
		return true
	default:
		return false
	}
}

func (p *EventProcessor) ensureParentItem(ctx context.Context, repoFullName string, item store.GitHubItem) (ok bool, err error) {
	_, err = p.store.GetGitHubItem(ctx, item.ID)
	if err == nil {
		return true, nil
	}
	if !errors.Is(err, store.ErrNotFound) {
		return false, err
	}
	p.hydration.Enqueue(repoFullName)
	if strings.TrimSpace(item.Title) == "" {
		return false, nil
	}
	if _, err := p.store.UpsertGitHubItemFromWebhook(ctx, item, true); err != nil {
		return false, err
	}
	return true, nil
}

// Comment, review, and thread handlers.

func (p *EventProcessor) handleIssueComment(ctx context.Context, payload []byte) (string, string, error) {
	var ev whIssueCommentEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode issue_comment: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.Issue == nil || ev.Issue.Number <= 0 || ev.Comment == nil || ev.Comment.ID <= 0 {
		return "ignored", full, nil
	}
	owner, name, _ := store.ParseGitHubRepo(full)
	now := p.now().UTC()
	commentID := fmt.Sprintf("%s#issue:%d", full, ev.Comment.ID)
	action := strings.ToLower(strings.TrimSpace(ev.Action))
	if action == "deleted" {
		return p.deleteCommentAndPublish(ctx, full, name, commentID, now)
	}

	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	parentKind := "issue"
	if ev.Issue.PullRequest != nil {
		parentKind = "pr"
	}
	parent := buildIssueItem(owner, full, stored.Project, parentKind, "", ev.Issue, now)
	ok, err := p.ensureParentItem(ctx, full, parent)
	if err != nil {
		return "", full, err
	}
	if !ok {
		return "ignored", full, nil
	}

	created, _, _, err := p.store.UpsertGitHubComment(ctx, store.GitHubComment{
		ID:                commentID,
		ItemID:            parent.ID,
		RepoFullName:      full,
		CommentKind:       "issue",
		GitHubID:          ev.Comment.ID,
		AuthorLogin:       userLogin(ev.Comment.User),
		AuthorAssociation: strings.TrimSpace(ev.Comment.AuthorAssociation),
		Body:              redactAndTruncate(ev.Comment.Body, maxItemBodyRunes),
		URL:               strings.TrimSpace(ev.Comment.HTMLURL),
		GitHubCreatedAt:   parseTimeOrNow(ev.Comment.CreatedAt, now),
		GitHubUpdatedAt:   parseTimeOrNow(ev.Comment.UpdatedAt, now),
	})
	if errors.Is(err, store.ErrNotFound) {
		p.hydration.Enqueue(full)
		return "ignored", full, nil
	}
	if err != nil {
		return "", full, err
	}
	p.publishCommentEvent(stored.Project, full, parent.ID, parent.Number, action == "created" && created, "comment", now)
	return "ok", full, nil
}

func (p *EventProcessor) handlePullRequestReview(ctx context.Context, payload []byte) (string, string, error) {
	var ev whPullRequestReviewEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode pull_request_review: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.PullRequest == nil || ev.PullRequest.Number <= 0 || ev.Review == nil || ev.Review.ID <= 0 {
		return "ignored", full, nil
	}
	owner, _, _ := store.ParseGitHubRepo(full)
	now := p.now().UTC()
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	parent := buildPRItem(owner, full, stored.Project, "", ev.PullRequest, now)
	ok, err := p.ensureParentItem(ctx, full, parent)
	if err != nil {
		return "", full, err
	}
	if !ok {
		return "ignored", full, nil
	}

	action := strings.ToLower(strings.TrimSpace(ev.Action))
	reviewState := strings.ToUpper(strings.TrimSpace(ev.Review.State))
	if action == "dismissed" {
		reviewState = "DISMISSED"
	}
	submittedAt := parseTimeOrNow(ev.Review.SubmittedAt, now)
	created, _, _, err := p.store.UpsertGitHubComment(ctx, store.GitHubComment{
		ID:                fmt.Sprintf("%s#review:%d", full, ev.Review.ID),
		ItemID:            parent.ID,
		RepoFullName:      full,
		CommentKind:       "review",
		GitHubID:          ev.Review.ID,
		AuthorLogin:       userLogin(ev.Review.User),
		AuthorAssociation: strings.TrimSpace(ev.Review.AuthorAssociation),
		Body:              redactAndTruncate(ev.Review.Body, maxItemBodyRunes),
		ReviewState:       reviewState,
		CommitSHA:         strings.TrimSpace(ev.Review.CommitID),
		URL:               strings.TrimSpace(ev.Review.HTMLURL),
		GitHubCreatedAt:   submittedAt,
		GitHubUpdatedAt:   now,
	})
	if errors.Is(err, store.ErrNotFound) {
		p.hydration.Enqueue(full)
		return "ignored", full, nil
	}
	if err != nil {
		return "", full, err
	}
	p.publishCommentEvent(stored.Project, full, parent.ID, parent.Number, action == "submitted" && created, "review", now)
	return "ok", full, nil
}

func (p *EventProcessor) handlePullRequestReviewComment(ctx context.Context, payload []byte) (string, string, error) {
	var ev whPullRequestReviewCommentEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode pull_request_review_comment: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.PullRequest == nil || ev.PullRequest.Number <= 0 || ev.Comment == nil || ev.Comment.ID <= 0 {
		return "ignored", full, nil
	}
	owner, name, _ := store.ParseGitHubRepo(full)
	now := p.now().UTC()
	commentID := fmt.Sprintf("%s#review_inline:%d", full, ev.Comment.ID)
	action := strings.ToLower(strings.TrimSpace(ev.Action))
	if action == "deleted" {
		return p.deleteCommentAndPublish(ctx, full, name, commentID, now)
	}

	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	parent := buildPRItem(owner, full, stored.Project, "", ev.PullRequest, now)
	ok, err := p.ensureParentItem(ctx, full, parent)
	if err != nil {
		return "", full, err
	}
	if !ok {
		return "ignored", full, nil
	}

	diffHunk, _ := secrets.Redact(ev.Comment.DiffHunk)
	line := ev.Comment.Line
	if line == nil {
		line = ev.Comment.OriginalLine
	}
	created, _, _, err := p.store.UpsertGitHubComment(ctx, store.GitHubComment{
		ID:                commentID,
		ItemID:            parent.ID,
		RepoFullName:      full,
		CommentKind:       "review_inline",
		GitHubID:          ev.Comment.ID,
		InReplyToID:       ev.Comment.InReplyToID,
		AuthorLogin:       userLogin(ev.Comment.User),
		AuthorAssociation: strings.TrimSpace(ev.Comment.AuthorAssociation),
		Body:              redactAndTruncate(ev.Comment.Body, maxItemBodyRunes),
		Path:              strings.TrimSpace(ev.Comment.Path),
		Line:              line,
		Side:              strings.ToUpper(strings.TrimSpace(ev.Comment.Side)),
		DiffHunk:          diffHunk,
		CommitSHA:         strings.TrimSpace(ev.Comment.CommitID),
		URL:               strings.TrimSpace(ev.Comment.HTMLURL),
		GitHubCreatedAt:   parseTimeOrNow(ev.Comment.CreatedAt, now),
		GitHubUpdatedAt:   parseTimeOrNow(ev.Comment.UpdatedAt, now),
	})
	if errors.Is(err, store.ErrNotFound) {
		p.hydration.Enqueue(full)
		return "ignored", full, nil
	}
	if err != nil {
		return "", full, err
	}
	p.publishCommentEvent(stored.Project, full, parent.ID, parent.Number, action == "created" && created, "inline comment", now)
	return "ok", full, nil
}

func (p *EventProcessor) handlePullRequestReviewThread(ctx context.Context, payload []byte) (string, string, error) {
	var ev whPullRequestReviewThreadEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode pull_request_review_thread: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.Thread == nil {
		return "ignored", full, nil
	}
	var resolved bool
	switch strings.ToLower(strings.TrimSpace(ev.Action)) {
	case "resolved":
		resolved = true
	case "unresolved":
		resolved = false
	default:
		return "ignored", full, nil
	}
	threadID := strings.TrimSpace(ev.Thread.NodeID)
	if threadID == "" {
		return "ignored", full, nil
	}
	commentIDs := make([]string, 0, len(ev.Thread.Comments))
	for _, c := range ev.Thread.Comments {
		if c.ID > 0 {
			commentIDs = append(commentIDs, fmt.Sprintf("%s#review_inline:%d", full, c.ID))
		}
	}
	itemID, updated, err := p.store.SetReviewThreadResolved(ctx, threadID, commentIDs, resolved)
	if err != nil {
		return "", full, err
	}
	if updated == 0 {
		p.hydration.Enqueue(full)
		return "ok", full, nil
	}
	_, name, _ := store.ParseGitHubRepo(full)
	project, err := p.resolveProject(ctx, full, name)
	if err != nil {
		return "", full, err
	}
	p.bus.Publish(eventbus.Event{
		Topic:      eventbus.TopicGitHub,
		Action:     "comment.updated",
		Project:    project,
		TargetID:   itemID,
		OccurredAt: p.now().UTC(),
	})
	return "ok", full, nil
}

func (p *EventProcessor) handleDiscussionComment(ctx context.Context, payload []byte) (string, string, error) {
	var ev whDiscussionCommentEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode discussion_comment: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.Discussion == nil || ev.Discussion.Number <= 0 || ev.Comment == nil || ev.Comment.ID <= 0 {
		return "ignored", full, nil
	}
	owner, name, _ := store.ParseGitHubRepo(full)
	now := p.now().UTC()
	commentID := fmt.Sprintf("%s#discussion:%d", full, ev.Comment.ID)
	action := strings.ToLower(strings.TrimSpace(ev.Action))
	if action == "deleted" {
		return p.deleteCommentAndPublish(ctx, full, name, commentID, now)
	}

	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	parent := buildDiscussionItem(owner, full, stored.Project, "", ev.Discussion, now)
	ok, err := p.ensureParentItem(ctx, full, parent)
	if err != nil {
		return "", full, err
	}
	if !ok {
		return "ignored", full, nil
	}

	created, _, _, err := p.store.UpsertGitHubComment(ctx, store.GitHubComment{
		ID:                commentID,
		ItemID:            parent.ID,
		RepoFullName:      full,
		CommentKind:       "discussion",
		GitHubID:          ev.Comment.ID,
		InReplyToID:       ev.Comment.ParentID,
		AuthorLogin:       userLogin(ev.Comment.User),
		AuthorAssociation: strings.TrimSpace(ev.Comment.AuthorAssociation),
		Body:              redactAndTruncate(ev.Comment.Body, maxItemBodyRunes),
		URL:               strings.TrimSpace(ev.Comment.HTMLURL),
		GitHubCreatedAt:   parseTimeOrNow(ev.Comment.CreatedAt, now),
		GitHubUpdatedAt:   parseTimeOrNow(ev.Comment.UpdatedAt, now),
	})
	if errors.Is(err, store.ErrNotFound) {
		p.hydration.Enqueue(full)
		return "ignored", full, nil
	}
	if err != nil {
		return "", full, err
	}
	p.publishCommentEvent(stored.Project, full, parent.ID, parent.Number, action == "created" && created, "discussion comment", now)
	return "ok", full, nil
}

func (p *EventProcessor) deleteCommentAndPublish(ctx context.Context, full, shortName, commentID string, now time.Time) (string, string, error) {
	itemID, _, _, err := p.store.DeleteGitHubComment(ctx, commentID)
	if errors.Is(err, store.ErrNotFound) {
		return "ignored", full, nil
	}
	if err != nil {
		return "", full, err
	}
	project, err := p.resolveProject(ctx, full, shortName)
	if err != nil {
		return "", full, err
	}
	p.bus.Publish(eventbus.Event{
		Topic:      eventbus.TopicGitHub,
		Action:     "comment.deleted",
		Project:    project,
		TargetID:   itemID,
		Deleted:    true,
		OccurredAt: now,
	})
	return "ok", full, nil
}

func (p *EventProcessor) publishCommentEvent(project, repoFullName, itemID string, itemNumber int, isNew bool, detail string, now time.Time) {
	if !isNew {
		p.bus.Publish(eventbus.Event{
			Topic:      eventbus.TopicGitHub,
			Action:     "comment.updated",
			Project:    project,
			TargetID:   itemID,
			OccurredAt: now,
		})
		return
	}
	p.bus.Publish(eventbus.Event{
		Topic:      eventbus.TopicGitHub,
		Action:     "comment.upserted",
		Project:    project,
		TargetID:   itemID,
		OccurredAt: now,
		Activity: &eventbus.Activity{
			Topic:      eventbus.TopicGitHub,
			Action:     "comment.upserted",
			Project:    project,
			TargetID:   itemID,
			Title:      fmt.Sprintf("%s #%d", repoFullName, itemNumber),
			Detail:     detail,
			OccurredAt: now,
		},
	})
}

// Check run, check suite, and commit status handlers.

func (p *EventProcessor) handleCheckRun(ctx context.Context, payload []byte) (string, string, error) {
	var ev whCheckRunEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode check_run: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.CheckRun == nil || ev.CheckRun.ID <= 0 {
		return "ignored", full, nil
	}
	headSHA := strings.TrimSpace(ev.CheckRun.HeadSHA)
	runName := strings.TrimSpace(ev.CheckRun.Name)
	if headSHA == "" || runName == "" {
		return "ignored", full, nil
	}
	now := p.now().UTC()
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	var appName, summary string
	if ev.CheckRun.App != nil {
		appName = cmp.Or(strings.TrimSpace(ev.CheckRun.App.Name), strings.TrimSpace(ev.CheckRun.App.Slug))
	}
	if ev.CheckRun.Output != nil {
		summary = cmp.Or(ev.CheckRun.Output.Summary, ev.CheckRun.Output.Title)
	}
	affectedPRIDs, err := p.store.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		ID:           fmt.Sprintf("%s#check_run:%d", full, ev.CheckRun.ID),
		RepoFullName: full,
		HeadSHA:      headSHA,
		SourceKind:   "check_run",
		Name:         runName,
		AppName:      appName,
		Status:       cmp.Or(strings.ToLower(strings.TrimSpace(ev.CheckRun.Status)), "queued"),
		Conclusion:   strings.ToLower(strings.TrimSpace(ev.CheckRun.Conclusion)),
		DetailsURL:   cmp.Or(strings.TrimSpace(ev.CheckRun.DetailsURL), strings.TrimSpace(ev.CheckRun.HTMLURL)),
		Summary:      redactAndTruncate(summary, maxSummaryRunes),
		StartedAt:    parseOptionalTimePtr(ev.CheckRun.StartedAt),
		CompletedAt:  parseOptionalTimePtr(ev.CheckRun.CompletedAt),
		UpdatedAt:    now,
	})
	if err != nil {
		return "", full, err
	}
	p.publishChecksUpdated(stored.Project, full, headSHA, affectedPRIDs, now)
	return "ok", full, nil
}

func (p *EventProcessor) handleCheckSuite(ctx context.Context, payload []byte) (string, string, error) {
	var ev whCheckSuiteEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode check_suite: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	if !allowed || ev.CheckSuite == nil {
		return "ignored", full, nil
	}
	now := p.now().UTC()
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	headSHA := strings.TrimSpace(ev.CheckSuite.HeadSHA)
	p.publishChecksUpdated(stored.Project, full, headSHA, nil, now)
	return "ok", full, nil
}

func (p *EventProcessor) handleStatus(ctx context.Context, payload []byte) (string, string, error) {
	var ev whStatusEvent
	if err := json.Unmarshal(payload, &ev); err != nil {
		return "", "", fmt.Errorf("decode status: %w", err)
	}
	full, allowed := p.checkRepoAllowlist(ev.Repository)
	sha := strings.TrimSpace(ev.SHA)
	statusCtx := strings.TrimSpace(ev.Context)
	state := strings.ToLower(strings.TrimSpace(ev.State))
	if !allowed || sha == "" || statusCtx == "" || state == "" {
		return "ignored", full, nil
	}
	now := p.now().UTC()
	stored, err := p.mergeAndUpsertRepo(ctx, ev.Repository, extractInstallationID(ev.Installation), &now, nil)
	if err != nil {
		return "", full, err
	}
	affectedPRIDs, err := p.store.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		ID:           fmt.Sprintf("%s#status:%s:%s", full, sha, statusCtx),
		RepoFullName: full,
		HeadSHA:      sha,
		SourceKind:   "commit_status",
		Name:         statusCtx,
		Status:       state,
		DetailsURL:   strings.TrimSpace(ev.TargetURL),
		Summary:      redactAndTruncate(ev.Description, maxSummaryRunes),
		UpdatedAt:    parseTimeOrNow(cmp.Or(ev.UpdatedAt, ev.CreatedAt), now),
	})
	if err != nil {
		return "", full, err
	}
	p.publishChecksUpdated(stored.Project, full, sha, affectedPRIDs, now)
	return "ok", full, nil
}

func (p *EventProcessor) publishChecksUpdated(project, repoFullName, headSHA string, affectedPRIDs []string, now time.Time) {
	if len(affectedPRIDs) == 0 {
		target := repoFullName
		if headSHA != "" {
			target = repoFullName + "#" + headSHA
		}
		p.bus.Publish(eventbus.Event{
			Topic:      eventbus.TopicGitHub,
			Action:     "checks.updated",
			Project:    project,
			TargetID:   target,
			OccurredAt: now,
		})
		return
	}
	for _, prID := range affectedPRIDs {
		p.bus.Publish(eventbus.Event{
			Topic:      eventbus.TopicGitHub,
			Action:     "checks.updated",
			Project:    project,
			TargetID:   prID,
			OccurredAt: now,
		})
	}
}

// Item builders and shared helpers.

func buildPRItem(owner, full, project, action string, pr *whPullRequest, now time.Time) store.GitHubItem {
	merged := pr.Merged || (pr.MergedAt != nil && strings.TrimSpace(*pr.MergedAt) != "")
	state := normalizePRState(action, pr.State, pr.Draft, merged)
	title, _ := secrets.Redact(strings.TrimSpace(pr.Title))
	var headRef, headSHA, baseRef, baseSHA string
	if pr.Head != nil {
		headRef = strings.TrimSpace(pr.Head.Ref)
		headSHA = strings.TrimSpace(pr.Head.SHA)
	}
	if pr.Base != nil {
		baseRef = strings.TrimSpace(pr.Base.Ref)
		baseSHA = strings.TrimSpace(pr.Base.SHA)
	}
	createdAt := parseTimeOrNow(pr.CreatedAt, now)
	updatedAt := parseTimeOrNow(pr.UpdatedAt, createdAt)
	return store.GitHubItem{
		ID:                 fmt.Sprintf("%s#pr:%d", full, pr.Number),
		RepoFullName:       full,
		Owner:              owner,
		Project:            project,
		Kind:               "pr",
		Number:             pr.Number,
		State:              state,
		Title:              title,
		Body:               redactAndTruncate(pr.Body, maxItemBodyRunes),
		Labels:             labelNames(pr.Labels),
		MilestoneTitle:     milestoneTitle(pr.Milestone),
		URL:                strings.TrimSpace(pr.HTMLURL),
		GitHubCreatedAt:    createdAt,
		GitHubUpdatedAt:    updatedAt,
		AuthorLogin:        userLogin(pr.User),
		Assignees:          userLogins(pr.Assignees),
		RequestedReviewers: userLogins(pr.RequestedReviewers),
		IsDraft:            state == "draft",
		HeadRef:            headRef,
		HeadSHA:            headSHA,
		BaseRef:            baseRef,
		BaseSHA:            baseSHA,
		Additions:          pr.Additions,
		Deletions:          pr.Deletions,
		ChangedFiles:       pr.ChangedFiles,
		MergeableState:     strings.ToLower(strings.TrimSpace(pr.MergeableState)),
		ClosedAt:           parseOptionalTimePtr(pr.ClosedAt),
		MergedAt:           parseOptionalTimePtr(pr.MergedAt),
	}
}

func buildIssueItem(owner, full, project, kind, action string, is *whIssue, now time.Time) store.GitHubItem {
	state := strings.ToLower(strings.TrimSpace(is.State))
	switch {
	case action == "closed" || state == "closed":
		state = "closed"
	default:
		state = "open"
	}
	title, _ := secrets.Redact(strings.TrimSpace(is.Title))
	createdAt := parseTimeOrNow(is.CreatedAt, now)
	updatedAt := parseTimeOrNow(is.UpdatedAt, createdAt)
	return store.GitHubItem{
		ID:              fmt.Sprintf("%s#%s:%d", full, kind, is.Number),
		RepoFullName:    full,
		Owner:           owner,
		Project:         project,
		Kind:            kind,
		Number:          is.Number,
		State:           state,
		Title:           title,
		Body:            redactAndTruncate(is.Body, maxItemBodyRunes),
		Labels:          labelNames(is.Labels),
		MilestoneTitle:  milestoneTitle(is.Milestone),
		URL:             strings.TrimSpace(is.HTMLURL),
		GitHubCreatedAt: createdAt,
		GitHubUpdatedAt: updatedAt,
		AuthorLogin:     userLogin(is.User),
		Assignees:       userLogins(is.Assignees),
		ClosedAt:        parseOptionalTimePtr(is.ClosedAt),
	}
}

func buildDiscussionItem(owner, full, project, action string, disc *whDiscussion, now time.Time) store.GitHubItem {
	state := strings.ToLower(strings.TrimSpace(disc.State))
	switch {
	case action == "closed" || state == "closed":
		state = "closed"
	default:
		state = "open"
	}
	cat := ""
	if disc.Category != nil {
		cat = strings.TrimSpace(disc.Category.Name)
	}
	title, _ := secrets.Redact(strings.TrimSpace(disc.Title))
	createdAt := parseTimeOrNow(disc.CreatedAt, now)
	updatedAt := parseTimeOrNow(disc.UpdatedAt, createdAt)
	return store.GitHubItem{
		ID:              fmt.Sprintf("%s#discussion:%d", full, disc.Number),
		RepoFullName:    full,
		Owner:           owner,
		Project:         project,
		Kind:            "discussion",
		Number:          disc.Number,
		State:           state,
		IssueType:       cat,
		Title:           title,
		Body:            redactAndTruncate(disc.Body, maxItemBodyRunes),
		Labels:          labelNames(disc.Labels),
		URL:             strings.TrimSpace(disc.HTMLURL),
		GitHubCreatedAt: createdAt,
		GitHubUpdatedAt: updatedAt,
		AuthorLogin:     userLogin(disc.User),
		ClosedAt:        parseOptionalTimePtr(disc.ClosedAt),
	}
}

func normalizePRState(action, rawState string, draft, merged bool) string {
	switch {
	case merged:
		return "merged"
	case action == "closed" || strings.EqualFold(strings.TrimSpace(rawState), "closed"):
		return "closed"
	case action == "ready_for_review":
		return "open"
	case action == "converted_to_draft" || draft:
		return "draft"
	default:
		return "open"
	}
}

func normalizeAccountType(raw string) (string, bool) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "organization":
		return "Organization", true
	case "user":
		return "User", true
	default:
		return "", false
	}
}

func (p *EventProcessor) checkRepoAllowlist(repo *whRepository) (string, bool) {
	if repo == nil {
		return "", false
	}
	owner, name, ok := store.ParseGitHubRepo(repo.FullName)
	if !ok {
		return "", false
	}
	full := owner + "/" + name
	if !p.allowlist.AllowsRepo(full) {
		return full, false
	}
	return full, true
}

func (p *EventProcessor) resolveProject(ctx context.Context, repoFullName, shortName string) (string, error) {
	mapped, err := p.store.ListProjectsForRepo(ctx, repoFullName)
	if err != nil {
		return "", err
	}
	candidate := shortName
	if len(mapped) > 0 && strings.TrimSpace(mapped[0]) != "" {
		candidate = strings.TrimSpace(mapped[0])
	}
	resolved, err := p.store.ResolveProjectAlias(ctx, candidate)
	if err != nil {
		return "", err
	}
	return cmp.Or(strings.TrimSpace(resolved), candidate), nil
}

func extractInstallationID(ref *whInstallationRef) *int64 {
	if ref == nil || ref.ID <= 0 {
		return nil
	}
	return new(ref.ID)
}

func redactAndTruncate(s string, maxRunes int) string {
	redacted, _ := secrets.Redact(strings.TrimSpace(s))
	return truncateRunes(redacted, maxRunes)
}

func parseOptionalTimePtr(raw *string) *time.Time {
	if raw == nil {
		return nil
	}
	return parseOptionalTime(*raw)
}

func userLogin(u *whUser) string {
	if u == nil {
		return ""
	}
	return strings.TrimSpace(u.Login)
}

func userLogins(users []whUser) []string {
	out := make([]string, 0, len(users))
	for _, u := range users {
		if login := strings.TrimSpace(u.Login); login != "" {
			out = append(out, login)
		}
	}
	return out
}

func labelNames(labels []whLabel) []string {
	out := make([]string, 0, len(labels))
	for _, l := range labels {
		if name := strings.TrimSpace(l.Name); name != "" {
			out = append(out, name)
		}
	}
	return out
}

func milestoneTitle(m *whMilestoneRef) string {
	if m == nil {
		return ""
	}
	return strings.TrimSpace(m.Title)
}

// flexTime decodes either an RFC3339 string or a Unix epoch integer timestamp.
type flexTime struct {
	t     time.Time
	valid bool
}

func (ft *flexTime) UnmarshalJSONFrom(dec *jsontext.Decoder) error {
	val, err := dec.ReadValue()
	if err != nil {
		return err
	}
	trimmed := strings.TrimSpace(string(val))
	if trimmed == "" || trimmed == "null" {
		return nil
	}
	if trimmed[0] == '"' {
		var s string
		if err := json.Unmarshal(val, &s); err != nil {
			return err
		}
		if t := parseOptionalTime(s); t != nil {
			ft.t = *t
			ft.valid = true
		}
		return nil
	}
	var sec int64
	if err := json.Unmarshal(val, &sec); err != nil {
		return err
	}
	if sec > 0 {
		ft.t = time.Unix(sec, 0).UTC()
		ft.valid = true
	}
	return nil
}

func (ft *flexTime) ptr() *time.Time {
	if ft == nil || !ft.valid {
		return nil
	}
	return new(ft.t)
}

// Typed GitHub webhook payload structs.

type whUser struct {
	Login string `json:"login"`
	Type  string `json:"type"`
}

type whLabel struct {
	Name string `json:"name"`
}

type whMilestoneRef struct {
	Title string `json:"title"`
}

type whGitRef struct {
	Ref string `json:"ref"`
	SHA string `json:"sha"`
}

type whInstallationRef struct {
	ID                  int64   `json:"id"`
	Account             *whUser `json:"account"`
	RepositorySelection string  `json:"repository_selection"`
	SuspendedAt         *string `json:"suspended_at"`
}

type whRepoRef struct {
	FullName string `json:"full_name"`
}

type whRepository struct {
	FullName        string    `json:"full_name"`
	Name            string    `json:"name"`
	Description     *string   `json:"description"`
	Private         *bool     `json:"private"`
	Archived        *bool     `json:"archived"`
	HasDiscussions  *bool     `json:"has_discussions"`
	DefaultBranch   *string   `json:"default_branch"`
	HTMLURL         *string   `json:"html_url"`
	Visibility      *string   `json:"visibility"`
	Topics          *[]string `json:"topics"`
	Language        *string   `json:"language"`
	StargazersCount *int      `json:"stargazers_count"`
	ForksCount      *int      `json:"forks_count"`
	PushedAt        *flexTime `json:"pushed_at"`
}

type whPullRequest struct {
	Number             int             `json:"number"`
	State              string          `json:"state"`
	Title              string          `json:"title"`
	Body               string          `json:"body"`
	Draft              bool            `json:"draft"`
	Merged             bool            `json:"merged"`
	HTMLURL            string          `json:"html_url"`
	User               *whUser         `json:"user"`
	Labels             []whLabel       `json:"labels"`
	Milestone          *whMilestoneRef `json:"milestone"`
	Assignees          []whUser        `json:"assignees"`
	RequestedReviewers []whUser        `json:"requested_reviewers"`
	Head               *whGitRef       `json:"head"`
	Base               *whGitRef       `json:"base"`
	Additions          int             `json:"additions"`
	Deletions          int             `json:"deletions"`
	ChangedFiles       int             `json:"changed_files"`
	MergeableState     string          `json:"mergeable_state"`
	CreatedAt          string          `json:"created_at"`
	UpdatedAt          string          `json:"updated_at"`
	ClosedAt           *string         `json:"closed_at"`
	MergedAt           *string         `json:"merged_at"`
}

type whIssue struct {
	Number      int             `json:"number"`
	State       string          `json:"state"`
	Title       string          `json:"title"`
	Body        string          `json:"body"`
	HTMLURL     string          `json:"html_url"`
	User        *whUser         `json:"user"`
	Labels      []whLabel       `json:"labels"`
	Milestone   *whMilestoneRef `json:"milestone"`
	Assignees   []whUser        `json:"assignees"`
	PullRequest *struct{}       `json:"pull_request"`
	CreatedAt   string          `json:"created_at"`
	UpdatedAt   string          `json:"updated_at"`
	ClosedAt    *string         `json:"closed_at"`
}

type whDiscussion struct {
	Number   int       `json:"number"`
	State    string    `json:"state"`
	Title    string    `json:"title"`
	Body     string    `json:"body"`
	HTMLURL  string    `json:"html_url"`
	User     *whUser   `json:"user"`
	Labels   []whLabel `json:"labels"`
	Category *struct {
		Name string `json:"name"`
	} `json:"category"`
	CreatedAt string  `json:"created_at"`
	UpdatedAt string  `json:"updated_at"`
	ClosedAt  *string `json:"closed_at"`
}

type whComment struct {
	ID                int64   `json:"id"`
	Body              string  `json:"body"`
	HTMLURL           string  `json:"html_url"`
	AuthorAssociation string  `json:"author_association"`
	User              *whUser `json:"user"`
	CreatedAt         string  `json:"created_at"`
	UpdatedAt         string  `json:"updated_at"`
}

type whReview struct {
	ID                int64   `json:"id"`
	Body              string  `json:"body"`
	State             string  `json:"state"`
	HTMLURL           string  `json:"html_url"`
	CommitID          string  `json:"commit_id"`
	AuthorAssociation string  `json:"author_association"`
	User              *whUser `json:"user"`
	SubmittedAt       string  `json:"submitted_at"`
}

type whReviewComment struct {
	ID                int64   `json:"id"`
	InReplyToID       *int64  `json:"in_reply_to_id"`
	Body              string  `json:"body"`
	DiffHunk          string  `json:"diff_hunk"`
	Path              string  `json:"path"`
	Line              *int    `json:"line"`
	OriginalLine      *int    `json:"original_line"`
	Side              string  `json:"side"`
	CommitID          string  `json:"commit_id"`
	HTMLURL           string  `json:"html_url"`
	AuthorAssociation string  `json:"author_association"`
	User              *whUser `json:"user"`
	CreatedAt         string  `json:"created_at"`
	UpdatedAt         string  `json:"updated_at"`
}

type whReviewThread struct {
	NodeID   string `json:"node_id"`
	Comments []struct {
		ID int64 `json:"id"`
	} `json:"comments"`
}

type whDiscussionComment struct {
	ID                int64   `json:"id"`
	ParentID          *int64  `json:"parent_id"`
	Body              string  `json:"body"`
	HTMLURL           string  `json:"html_url"`
	AuthorAssociation string  `json:"author_association"`
	User              *whUser `json:"user"`
	CreatedAt         string  `json:"created_at"`
	UpdatedAt         string  `json:"updated_at"`
}

type whMilestone struct {
	Number       int     `json:"number"`
	Title        string  `json:"title"`
	Description  string  `json:"description"`
	State        string  `json:"state"`
	DueOn        *string `json:"due_on"`
	OpenIssues   int     `json:"open_issues"`
	ClosedIssues int     `json:"closed_issues"`
	UpdatedAt    string  `json:"updated_at"`
}

type whCheckRun struct {
	ID          int64   `json:"id"`
	Name        string  `json:"name"`
	HeadSHA     string  `json:"head_sha"`
	Status      string  `json:"status"`
	Conclusion  string  `json:"conclusion"`
	DetailsURL  string  `json:"details_url"`
	HTMLURL     string  `json:"html_url"`
	StartedAt   *string `json:"started_at"`
	CompletedAt *string `json:"completed_at"`
	App         *struct {
		Name string `json:"name"`
		Slug string `json:"slug"`
	} `json:"app"`
	Output *struct {
		Title   string `json:"title"`
		Summary string `json:"summary"`
	} `json:"output"`
}

type whCheckSuite struct {
	ID      int64  `json:"id"`
	HeadSHA string `json:"head_sha"`
	Status  string `json:"status"`
}

type whRelease struct {
	TagName     string  `json:"tag_name"`
	PublishedAt *string `json:"published_at"`
	CreatedAt   *string `json:"created_at"`
	Draft       bool    `json:"draft"`
	Prerelease  bool    `json:"prerelease"`
}

type whInstallationEvent struct {
	Action       string             `json:"action"`
	Installation *whInstallationRef `json:"installation"`
	Repositories []whRepoRef        `json:"repositories"`
}

type whInstallationReposEvent struct {
	Action              string             `json:"action"`
	Installation        *whInstallationRef `json:"installation"`
	RepositoriesAdded   []whRepoRef        `json:"repositories_added"`
	RepositoriesRemoved []whRepoRef        `json:"repositories_removed"`
}

type whRepositoryEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
}

type whReleaseEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	Release      *whRelease         `json:"release"`
}

type whPushEvent struct {
	Ref          string             `json:"ref"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
}

type whMilestoneEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	Milestone    *whMilestone       `json:"milestone"`
}

type whPullRequestEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	PullRequest  *whPullRequest     `json:"pull_request"`
}

type whIssuesEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	Issue        *whIssue           `json:"issue"`
}

type whDiscussionEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	Discussion   *whDiscussion      `json:"discussion"`
}

type whIssueCommentEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	Issue        *whIssue           `json:"issue"`
	Comment      *whComment         `json:"comment"`
}

type whPullRequestReviewEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	PullRequest  *whPullRequest     `json:"pull_request"`
	Review       *whReview          `json:"review"`
}

type whPullRequestReviewCommentEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	PullRequest  *whPullRequest     `json:"pull_request"`
	Comment      *whReviewComment   `json:"comment"`
}

type whPullRequestReviewThreadEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	Thread       *whReviewThread    `json:"thread"`
}

type whDiscussionCommentEvent struct {
	Action       string               `json:"action"`
	Repository   *whRepository        `json:"repository"`
	Installation *whInstallationRef   `json:"installation"`
	Discussion   *whDiscussion        `json:"discussion"`
	Comment      *whDiscussionComment `json:"comment"`
}

type whCheckRunEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	CheckRun     *whCheckRun        `json:"check_run"`
}

type whCheckSuiteEvent struct {
	Action       string             `json:"action"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
	CheckSuite   *whCheckSuite      `json:"check_suite"`
}

type whStatusEvent struct {
	SHA          string             `json:"sha"`
	Context      string             `json:"context"`
	State        string             `json:"state"`
	Description  string             `json:"description"`
	TargetURL    string             `json:"target_url"`
	CreatedAt    string             `json:"created_at"`
	UpdatedAt    string             `json:"updated_at"`
	Repository   *whRepository      `json:"repository"`
	Installation *whInstallationRef `json:"installation"`
}
