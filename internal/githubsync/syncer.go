// Package githubsync incrementally synchronizes GitHub repositories, milestones, issues, pull requests, and discussions.
package githubsync

import (
	"bytes"
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	defaultGraphQLURL     = "https://api.github.com/graphql"
	defaultSyncInterval   = 2 * time.Hour
	defaultClosedLookback = 90 * 24 * time.Hour
	maxItemBodyRunes      = 6000
	maxSyncPages          = 50
	startupSyncDelay      = 15 * time.Second
)

// Store abstracts persistence methods required by Syncer.
type Store interface {
	GetGitHubRepo(ctx context.Context, fullName string) (store.GitHubRepo, error)
	UpsertGitHubRepo(ctx context.Context, repo store.GitHubRepo) error
	UpsertGitHubMilestones(ctx context.Context, repoFullName string, milestones []store.GitHubMilestone) error
	UpsertGitHubItem(ctx context.Context, item store.GitHubItem) (bool, error)
	CloseMissingOpenGitHubItems(ctx context.Context, repoFullName, kind string, openIDs []string) (int, error)
	ListProjectsForRepo(ctx context.Context, repoFullName string) ([]string, error)
	ListChatProjects(ctx context.Context) (map[string]bool, error)
	ResolveProjectAlias(ctx context.Context, project string) (string, error)
	EnqueueJob(ctx context.Context, jobType, targetKind, targetID string) error
}

// Config configures a GitHub Syncer.
type Config struct {
	Store          Store
	Owners         []string
	Repos          []string
	DefaultToken   string
	OwnerTokens    map[string]string
	GraphQLURL     string
	SyncInterval   time.Duration
	ClosedLookback time.Duration
	HTTPClient     *http.Client
	Now            func() time.Time
	Logger         *slog.Logger
}

// SyncSummary reports totals from one SyncAll pass.
type SyncSummary struct {
	Owners        int      `json:"owners"`
	ReposScanned  int      `json:"repos_scanned"`
	ItemsUpserted int      `json:"items_upserted"`
	ItemsChanged  int      `json:"items_changed"`
	Errors        []string `json:"errors,omitempty"`
}

// Syncer polls allowlisted GitHub owners and standalone repos and updates PostgreSQL roadmap tables.
type Syncer struct {
	store          Store
	owners         []string
	repos          []string
	defaultToken   string
	ownerTokens    map[string]string
	graphqlURL     string
	syncInterval   time.Duration
	closedLookback time.Duration
	httpClient     *http.Client
	now            func() time.Time
	log            *slog.Logger
	mu             sync.Mutex
}

// New creates a configured Syncer.
func New(cfg Config) *Syncer {
	gqlURL := strings.TrimSpace(cfg.GraphQLURL)
	if gqlURL == "" {
		gqlURL = defaultGraphQLURL
	}
	interval := cfg.SyncInterval
	if interval <= 0 {
		interval = defaultSyncInterval
	}
	lookback := cfg.ClosedLookback
	if lookback <= 0 {
		lookback = defaultClosedLookback
	}
	httpClient := cfg.HTTPClient
	if httpClient == nil {
		httpClient = &http.Client{Timeout: 60 * time.Second}
	}
	nowFn := cfg.Now
	if nowFn == nil {
		nowFn = func() time.Time { return time.Now().UTC() }
	}
	logger := cfg.Logger
	if logger == nil {
		logger = slog.Default()
	}
	tokens := make(map[string]string, len(cfg.OwnerTokens))
	for k, v := range cfg.OwnerTokens {
		if lk := strings.ToLower(strings.TrimSpace(k)); lk != "" && strings.TrimSpace(v) != "" {
			tokens[lk] = strings.TrimSpace(v)
		}
	}
	return &Syncer{
		store:          cfg.Store,
		owners:         cfg.Owners,
		repos:          cfg.Repos,
		defaultToken:   strings.TrimSpace(cfg.DefaultToken),
		ownerTokens:    tokens,
		graphqlURL:     gqlURL,
		syncInterval:   interval,
		closedLookback: lookback,
		httpClient:     httpClient,
		now:            nowFn,
		log:            logger,
	}
}

// ParseOwners splits a comma-separated owner allowlist into deduplicated owner names.
func ParseOwners(raw string) []string {
	var out []string
	seen := map[string]bool{}
	for _, part := range strings.Split(raw, ",") {
		v := strings.TrimSpace(part)
		if v == "" {
			continue
		}
		key := strings.ToLower(v)
		if seen[key] {
			continue
		}
		seen[key] = true
		out = append(out, v)
	}
	return out
}

// ParseRepos splits a comma-separated list of standalone "owner/repo" names into deduplicated entries.
func ParseRepos(raw string) []string {
	var out []string
	seen := map[string]bool{}
	for _, part := range strings.Split(raw, ",") {
		v := strings.TrimSpace(part)
		owner, name, ok := store.ParseGitHubRepo(v)
		if !ok {
			continue
		}
		full := owner + "/" + name
		key := strings.ToLower(full)
		if seen[key] {
			continue
		}
		seen[key] = true
		out = append(out, full)
	}
	return out
}

// ParseOwnerTokens parses comma- or semicolon-separated "owner=token" overrides.
func ParseOwnerTokens(raw string) map[string]string {
	out := map[string]string{}
	replacer := strings.NewReplacer(";", ",")
	for _, part := range strings.Split(replacer.Replace(raw), ",") {
		owner, tok, ok := strings.Cut(strings.TrimSpace(part), "=")
		if !ok {
			continue
		}
		owner = strings.ToLower(strings.TrimSpace(owner))
		tok = strings.TrimSpace(tok)
		if owner != "" && tok != "" {
			out[owner] = tok
		}
	}
	return out
}

// Run executes an initial delayed sync and then repeats on SyncInterval until ctx is canceled.
func (s *Syncer) Run(ctx context.Context) {
	if len(s.owners) == 0 && len(s.repos) == 0 {
		return
	}
	delay := time.NewTimer(startupSyncDelay)
	select {
	case <-ctx.Done():
		delay.Stop()
		return
	case <-delay.C:
	}

	s.runOnceLogged(ctx)
	ticker := time.NewTicker(s.syncInterval)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
			s.runOnceLogged(ctx)
		}
	}
}

func (s *Syncer) runOnceLogged(ctx context.Context) {
	sum, err := s.SyncAll(ctx)
	if err != nil {
		s.log.Warn("github sync failed", "err", err)
		return
	}
	s.log.Info("github sync complete",
		"owners", sum.Owners,
		"repos", sum.ReposScanned,
		"items_upserted", sum.ItemsUpserted,
		"items_changed", sum.ItemsChanged,
		"errors", len(sum.Errors),
	)
}

// SyncAll synchronizes allowlisted owners and standalone repos sequentially and queues roadmap jobs for changes.
func (s *Syncer) SyncAll(ctx context.Context) (SyncSummary, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	var sum SyncSummary
	activeProjects, err := s.store.ListChatProjects(ctx)
	if err != nil {
		return sum, err
	}
	if len(activeProjects) == 0 {
		return sum, nil
	}

	syncedRepos := map[string]bool{}
	for _, owner := range s.owners {
		if ctx.Err() != nil {
			return sum, ctx.Err()
		}
		tok := s.tokenForOwner(owner)
		if tok == "" {
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: no GitHub token configured", owner))
			continue
		}
		sum.Owners++
		ownerSum, changedProjects, err := s.syncOwner(ctx, owner, tok, activeProjects, syncedRepos)
		sum.ReposScanned += ownerSum.ReposScanned
		sum.ItemsUpserted += ownerSum.ItemsUpserted
		sum.ItemsChanged += ownerSum.ItemsChanged
		sum.Errors = append(sum.Errors, ownerSum.Errors...)
		if err != nil {
			if ctx.Err() != nil {
				return sum, ctx.Err()
			}
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: %v", owner, err))
			continue
		}
		s.enqueueRoadmapJobs(ctx, owner, changedProjects, true, &sum.Errors)
	}

	// Sync standalone allowlisted repos without generating an org-level roadmap across unrelated repositories.
	seenStandaloneProj := map[string]bool{}
	for _, fullName := range s.repos {
		repoSum, err := s.syncSingleRepoLocked(ctx, fullName, activeProjects, syncedRepos, seenStandaloneProj)
		sum.ReposScanned += repoSum.ReposScanned
		sum.ItemsUpserted += repoSum.ItemsUpserted
		sum.ItemsChanged += repoSum.ItemsChanged
		sum.Errors = append(sum.Errors, repoSum.Errors...)
		if err != nil {
			return sum, err
		}
	}
	if ctx.Err() != nil {
		return sum, ctx.Err()
	}
	return sum, nil
}

// TracksRepo reports whether fullName falls under an allowlisted owner or standalone repository.
func (s *Syncer) TracksRepo(fullName string) bool {
	owner, name, ok := store.ParseGitHubRepo(fullName)
	if !ok {
		return false
	}
	if s.hasOwner(owner) {
		return true
	}
	canonical := owner + "/" + name
	for _, repo := range s.repos {
		if strings.EqualFold(repo, canonical) {
			return true
		}
	}
	return false
}

// SyncRepo synchronizes one allowlisted GitHub repository when at least one mapped project has chat sessions.
func (s *Syncer) SyncRepo(ctx context.Context, fullName string) (SyncSummary, error) {
	if !s.TracksRepo(fullName) {
		return SyncSummary{}, nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()

	activeProjects, err := s.store.ListChatProjects(ctx)
	if err != nil {
		return SyncSummary{}, err
	}
	if len(activeProjects) == 0 {
		return SyncSummary{}, nil
	}
	return s.syncSingleRepoLocked(ctx, fullName, activeProjects, map[string]bool{}, map[string]bool{})
}

func (s *Syncer) configuredOwner(owner string) (string, bool) {
	for _, configured := range s.owners {
		if strings.EqualFold(configured, owner) {
			return configured, true
		}
	}
	return "", false
}

func (s *Syncer) hasOwner(owner string) bool {
	_, ok := s.configuredOwner(owner)
	return ok
}

func (s *Syncer) syncSingleRepoLocked(
	ctx context.Context,
	fullName string,
	activeProjects map[string]bool,
	syncedRepos map[string]bool,
	seenProj map[string]bool,
) (SyncSummary, error) {
	var sum SyncSummary
	if ctx.Err() != nil {
		return sum, ctx.Err()
	}
	owner, name, ok := store.ParseGitHubRepo(fullName)
	if !ok {
		return sum, nil
	}
	if canonicalOwner, ok := s.configuredOwner(owner); ok {
		owner = canonicalOwner
	}
	full := owner + "/" + name
	if syncedRepos[strings.ToLower(full)] {
		return sum, nil
	}
	eligible, err := s.activeProjectsForRepo(ctx, full, name, activeProjects)
	if err != nil {
		if ctx.Err() != nil {
			return sum, ctx.Err()
		}
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: active projects: %v", full, err))
		return sum, nil
	}
	if len(eligible) == 0 {
		return sum, nil
	}
	tok := s.tokenForOwner(owner)
	if tok == "" {
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: no GitHub token configured", full))
		return sum, nil
	}
	node, err := s.fetchRepoMeta(ctx, owner, name, tok)
	if err != nil {
		if ctx.Err() != nil {
			return sum, ctx.Err()
		}
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: %v", full, err))
		return sum, nil
	}
	syncedRepos[strings.ToLower(node.NameWithOwner)] = true
	repoSum, changedProjects := s.syncRepoNode(ctx, owner, node, s.now().Add(-s.closedLookback), tok, activeProjects, eligible, seenProj)
	sum.ReposScanned += repoSum.ReposScanned
	sum.ItemsUpserted += repoSum.ItemsUpserted
	sum.ItemsChanged += repoSum.ItemsChanged
	sum.Errors = append(sum.Errors, repoSum.Errors...)
	s.enqueueRoadmapJobs(ctx, owner, changedProjects, s.hasOwner(owner), &sum.Errors)
	return sum, nil
}

func (s *Syncer) enqueueRoadmapJobs(ctx context.Context, owner string, changedProjects []string, includeOrg bool, errs *[]string) {
	if len(changedProjects) == 0 {
		return
	}
	if includeOrg {
		// Enqueue the org roadmap before project roadmaps so project synthesis sees the updated org direction.
		if err := s.store.EnqueueJob(ctx, "distill_org_roadmap", "org", owner); err != nil {
			*errs = append(*errs, fmt.Sprintf("%s enqueue org roadmap: %v", owner, err))
		}
	}
	for _, proj := range changedProjects {
		if err := s.store.EnqueueJob(ctx, "distill_project_roadmap", "project", proj); err != nil {
			*errs = append(*errs, fmt.Sprintf("%s enqueue roadmap %s: %v", owner, proj, err))
		}
	}
}

func (s *Syncer) activeProjectsForRepo(ctx context.Context, fullName, defaultProject string, activeProjects map[string]bool) ([]string, error) {
	if len(activeProjects) == 0 {
		return nil, nil
	}
	mapped, err := s.store.ListProjectsForRepo(ctx, fullName)
	if err != nil {
		return nil, err
	}
	candidates := slices.Clone(mapped)
	if defaultProject != "" {
		candidates = append(candidates, defaultProject)
	}
	seen := map[string]bool{}
	var active []string
	for _, proj := range candidates {
		resolved, err := s.store.ResolveProjectAlias(ctx, proj)
		if err != nil {
			return nil, err
		}
		target := cmp.Or(resolved, proj)
		if activeProjects[target] && !seen[target] {
			seen[target] = true
			active = append(active, target)
		}
	}
	slices.Sort(active)
	return active, nil
}

func (s *Syncer) tokenForOwner(owner string) string {
	return cmp.Or(s.ownerTokens[strings.ToLower(strings.TrimSpace(owner))], s.defaultToken)
}

type gqlRepoNode struct {
	Name                  string `json:"name"`
	NameWithOwner         string `json:"nameWithOwner"`
	Description           string `json:"description"`
	IsPrivate             bool   `json:"isPrivate"`
	IsArchived            bool   `json:"isArchived"`
	HasDiscussionsEnabled bool   `json:"hasDiscussionsEnabled"`
	PushedAt              string `json:"pushedAt"`
	Issues                struct {
		TotalCount int `json:"totalCount"`
	} `json:"issues"`
	PullRequests struct {
		TotalCount int `json:"totalCount"`
	} `json:"pullRequests"`
}

func (s *Syncer) syncOwner(ctx context.Context, owner, token string, activeProjects, syncedRepos map[string]bool) (SyncSummary, []string, error) {
	repos, err := s.listOwnerRepos(ctx, owner, token)
	if err != nil {
		return SyncSummary{}, nil, err
	}

	var sum SyncSummary
	var changedProjects []string
	seenProj := map[string]bool{}
	cutoff := s.now().Add(-s.closedLookback)

	for _, r := range repos {
		if ctx.Err() != nil {
			return sum, changedProjects, ctx.Err()
		}
		syncedRepos[strings.ToLower(r.NameWithOwner)] = true
		repoSum, projects := s.syncRepoNode(ctx, owner, r, cutoff, token, activeProjects, nil, seenProj)
		sum.ReposScanned += repoSum.ReposScanned
		sum.ItemsUpserted += repoSum.ItemsUpserted
		sum.ItemsChanged += repoSum.ItemsChanged
		sum.Errors = append(sum.Errors, repoSum.Errors...)
		changedProjects = append(changedProjects, projects...)
	}
	if ctx.Err() != nil {
		return sum, changedProjects, ctx.Err()
	}
	return sum, changedProjects, nil
}

func (s *Syncer) syncRepoNode(
	ctx context.Context,
	owner string,
	r gqlRepoNode,
	cutoff time.Time,
	token string,
	activeProjects map[string]bool,
	preEligible []string,
	seenProj map[string]bool,
) (SyncSummary, []string) {
	var sum SyncSummary
	var changedProjects []string

	pushedAt := parseOptionalTime(r.PushedAt)
	if r.IsArchived {
		if existing, err := s.store.GetGitHubRepo(ctx, r.NameWithOwner); err == nil && !existing.IsArchived {
			existing.IsArchived = true
			_ = s.store.UpsertGitHubRepo(ctx, existing)
		}
		return sum, nil
	}

	eligible := preEligible
	if eligible == nil {
		var err error
		eligible, err = s.activeProjectsForRepo(ctx, r.NameWithOwner, r.Name, activeProjects)
		if err != nil {
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: active projects: %v", r.NameWithOwner, err))
			return sum, nil
		}
	}
	if len(eligible) == 0 {
		return sum, nil
	}

	sum.ReposScanned++
	existing, getErr := s.store.GetGitHubRepo(ctx, r.NameWithOwner)
	if getErr != nil && !errors.Is(getErr, store.ErrNotFound) {
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: load repo: %v", r.NameWithOwner, getErr))
		return sum, nil
	}

	now := s.now()
	repoRecord := store.GitHubRepo{
		FullName:       r.NameWithOwner,
		Owner:          owner,
		Name:           r.Name,
		Project:        r.Name,
		Description:    strings.TrimSpace(r.Description),
		IsPrivate:      r.IsPrivate,
		IsArchived:     false,
		HasDiscussions: r.HasDiscussionsEnabled,
		PushedAt:       pushedAt,
		LastSyncedAt:   &now,
	}
	// Ensure newly discovered repos exist in github_repos before child milestone/item foreign keys.
	if errors.Is(getErr, store.ErrNotFound) {
		if err := s.store.UpsertGitHubRepo(ctx, repoRecord); err != nil {
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: upsert repo: %v", r.NameWithOwner, err))
			return sum, nil
		}
	}

	// Skip GraphQL item fetches for dormant repos with zero open issues/PRs and no prior synced items.
	dormant := r.Issues.TotalCount == 0 && r.PullRequests.TotalCount == 0 && !r.HasDiscussionsEnabled &&
		existing.SyncHash == "" && (pushedAt == nil || pushedAt.Before(cutoff))
	if dormant {
		if !errors.Is(getErr, store.ErrNotFound) {
			_ = s.store.UpsertGitHubRepo(ctx, repoRecord)
		}
		return sum, nil
	}

	fetched := s.fetchRepoData(ctx, owner, r.Name, r.NameWithOwner, r.HasDiscussionsEnabled, cutoff, token)
	sum.Errors = append(sum.Errors, fetched.errs...)

	syncHash := computeRepoSyncHash(r.Description, fetched.milestones, fetched.items)
	if len(fetched.errs) == 0 && !errors.Is(getErr, store.ErrNotFound) && existing.SyncHash == syncHash {
		// Refresh last_synced_at while keeping existing sync_hash untouched.
		if err := s.store.UpsertGitHubRepo(ctx, repoRecord); err != nil {
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: refresh repo: %v", r.NameWithOwner, err))
		}
		return sum, nil
	}

	writeFailed := false
	if fetched.milestonesComplete {
		if err := s.store.UpsertGitHubMilestones(ctx, r.NameWithOwner, fetched.milestones); err != nil {
			writeFailed = true
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: milestones: %v", r.NameWithOwner, err))
		}
	}
	for i := range fetched.items {
		sum.ItemsUpserted++
		changed, err := s.store.UpsertGitHubItem(ctx, fetched.items[i])
		if err != nil {
			writeFailed = true
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: upsert %s: %v", r.NameWithOwner, fetched.items[i].ID, err))
			continue
		}
		if changed {
			sum.ItemsChanged++
		}
	}
	if !writeFailed {
		if fetched.openIssuesComplete && fetched.closedIssuesComplete {
			closed, err := s.store.CloseMissingOpenGitHubItems(ctx, r.NameWithOwner, "issue", fetched.openIssueIDs)
			if err != nil {
				writeFailed = true
				sum.Errors = append(sum.Errors, fmt.Sprintf("%s: reconcile open issues: %v", r.NameWithOwner, err))
			} else {
				sum.ItemsChanged += closed
			}
		}
		if fetched.openPRsComplete && fetched.closedPRsComplete {
			closed, err := s.store.CloseMissingOpenGitHubItems(ctx, r.NameWithOwner, "pr", fetched.openPRIDs)
			if err != nil {
				writeFailed = true
				sum.Errors = append(sum.Errors, fmt.Sprintf("%s: reconcile open prs: %v", r.NameWithOwner, err))
			} else {
				sum.ItemsChanged += closed
			}
		}
	}
	if len(fetched.errs) == 0 && !writeFailed {
		repoRecord.SyncHash = syncHash
	}
	if err := s.store.UpsertGitHubRepo(ctx, repoRecord); err != nil {
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: save sync hash: %v", r.NameWithOwner, err))
	}

	hasStoredChange := sum.ItemsChanged > 0 || (len(fetched.errs) == 0 && (len(fetched.items) > 0 || len(fetched.milestones) > 0 || existing.SyncHash != ""))
	if hasStoredChange {
		for _, proj := range eligible {
			if !seenProj[proj] {
				seenProj[proj] = true
				changedProjects = append(changedProjects, proj)
			}
		}
	}
	return sum, changedProjects
}

const getRepoQuery = `
query($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    name
    nameWithOwner
    description
    isPrivate
    isArchived
    hasDiscussionsEnabled
    pushedAt
    issues(states: [OPEN]) { totalCount }
    pullRequests(states: [OPEN]) { totalCount }
  }
}`

func (s *Syncer) fetchRepoMeta(ctx context.Context, owner, name, token string) (gqlRepoNode, error) {
	var resp struct {
		Repository *gqlRepoNode `json:"repository"`
	}
	if err := s.doGraphQL(ctx, token, getRepoQuery, map[string]any{"owner": owner, "name": name}, &resp); err != nil {
		return gqlRepoNode{}, err
	}
	if resp.Repository == nil {
		return gqlRepoNode{}, fmt.Errorf("repository %s/%s not found", owner, name)
	}
	return *resp.Repository, nil
}

const listOwnerReposQuery = `
query($owner: String!, $cursor: String) {
  repositoryOwner(login: $owner) {
    repositories(first: 100, after: $cursor, ownerAffiliations: [OWNER], orderBy: {field: PUSHED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        name
        nameWithOwner
        description
        isPrivate
        isArchived
        hasDiscussionsEnabled
        pushedAt
        issues(states: [OPEN]) { totalCount }
        pullRequests(states: [OPEN]) { totalCount }
      }
    }
  }
}`

func (s *Syncer) listOwnerRepos(ctx context.Context, owner, token string) ([]gqlRepoNode, error) {
	var all []gqlRepoNode
	var cursor any
	for page := 0; page < 20; page++ {
		vars := map[string]any{"owner": owner, "cursor": cursor}
		var resp struct {
			RepositoryOwner *struct {
				Repositories struct {
					PageInfo struct {
						HasNextPage bool   `json:"hasNextPage"`
						EndCursor   string `json:"endCursor"`
					} `json:"pageInfo"`
					Nodes []gqlRepoNode `json:"nodes"`
				} `json:"repositories"`
			} `json:"repositoryOwner"`
		}
		if err := s.doGraphQL(ctx, token, listOwnerReposQuery, vars, &resp); err != nil {
			return nil, err
		}
		if resp.RepositoryOwner == nil {
			return nil, fmt.Errorf("owner %q not found", owner)
		}
		all = append(all, resp.RepositoryOwner.Repositories.Nodes...)
		if !resp.RepositoryOwner.Repositories.PageInfo.HasNextPage || resp.RepositoryOwner.Repositories.PageInfo.EndCursor == "" {
			break
		}
		cursor = resp.RepositoryOwner.Repositories.PageInfo.EndCursor
	}
	return all, nil
}

const repoMilestonesQuery = `
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    milestones(first: 50, after: $cursor, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        title
        description
        state
        dueOn
        updatedAt
        openIssues: issues(states: [OPEN]) { totalCount }
        closedIssues: issues(states: [CLOSED]) { totalCount }
      }
    }
  }
}`

const repoOpenPRsQuery = `
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: [OPEN], first: 50, after: $cursor, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        state
        title
        body
        isDraft
        url
        createdAt
        updatedAt
        labels(first: 15) { nodes { name } }
        milestone { title }
      }
    }
  }
}`

const repoClosedPRsQuery = `
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: [CLOSED, MERGED], first: 50, after: $cursor, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        state
        title
        body
        isDraft
        url
        createdAt
        updatedAt
        labels(first: 15) { nodes { name } }
        milestone { title }
      }
    }
  }
}`

const repoOpenIssuesQuery = `
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    issues(states: [OPEN], first: 50, after: $cursor, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        state
        title
        body
        url
        createdAt
        updatedAt
        issueType { name }
        labels(first: 15) { nodes { name } }
        milestone { title }
        parent { number }
        subIssuesSummary { total completed }
      }
    }
  }
}`

const repoClosedIssuesQuery = `
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    issues(states: [CLOSED], first: 50, after: $cursor, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        state
        title
        body
        url
        createdAt
        updatedAt
        issueType { name }
        labels(first: 15) { nodes { name } }
        milestone { title }
        parent { number }
        subIssuesSummary { total completed }
      }
    }
  }
}`

const repoDiscussionsQuery = `
query($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    discussions(first: 50, orderBy: {field: UPDATED_AT, direction: DESC}) {
      nodes {
        number
        title
        body
        url
        closed
        createdAt
        updatedAt
        category { name }
        labels(first: 10) { nodes { name } }
      }
    }
  }
}`

type gqlIssueNode struct {
	Number    int    `json:"number"`
	State     string `json:"state"`
	Title     string `json:"title"`
	Body      string `json:"body"`
	URL       string `json:"url"`
	CreatedAt string `json:"createdAt"`
	UpdatedAt string `json:"updatedAt"`
	IssueType *struct {
		Name string `json:"name"`
	} `json:"issueType"`
	Labels struct {
		Nodes []struct {
			Name string `json:"name"`
		} `json:"nodes"`
	} `json:"labels"`
	Milestone *struct {
		Title string `json:"title"`
	} `json:"milestone"`
	Parent *struct {
		Number int `json:"number"`
	} `json:"parent"`
	SubIssuesSummary *struct {
		Total     int `json:"total"`
		Completed int `json:"completed"`
	} `json:"subIssuesSummary"`
}

type gqlPageInfo struct {
	HasNextPage bool   `json:"hasNextPage"`
	EndCursor   string `json:"endCursor"`
}

type gqlPRNode struct {
	Number    int    `json:"number"`
	State     string `json:"state"`
	Title     string `json:"title"`
	Body      string `json:"body"`
	IsDraft   bool   `json:"isDraft"`
	URL       string `json:"url"`
	CreatedAt string `json:"createdAt"`
	UpdatedAt string `json:"updatedAt"`
	Labels    struct {
		Nodes []struct {
			Name string `json:"name"`
		} `json:"nodes"`
	} `json:"labels"`
	Milestone *struct {
		Title string `json:"title"`
	} `json:"milestone"`
}

type repoFetchResult struct {
	milestones           []store.GitHubMilestone
	milestonesComplete   bool
	items                []store.GitHubItem
	openIssueIDs         []string
	openIssuesComplete   bool
	closedIssuesComplete bool
	openPRIDs            []string
	openPRsComplete      bool
	closedPRsComplete    bool
	errs                 []string
}

func (s *Syncer) fetchRepoData(
	ctx context.Context,
	owner, name, fullName string,
	hasDiscussions bool,
	closedCutoff time.Time,
	token string,
) repoFetchResult {
	var res repoFetchResult

	// 1. Milestones (paginated completely).
	var msCursor any
	for page := range maxSyncPages {
		var msResp struct {
			Repository *struct {
				Milestones struct {
					PageInfo gqlPageInfo `json:"pageInfo"`
					Nodes    []struct {
						Number       int                      `json:"number"`
						Title        string                   `json:"title"`
						Description  string                   `json:"description"`
						State        string                   `json:"state"`
						DueOn        string                   `json:"dueOn"`
						UpdatedAt    string                   `json:"updatedAt"`
						OpenIssues   struct{ TotalCount int } `json:"openIssues"`
						ClosedIssues struct{ TotalCount int } `json:"closedIssues"`
					} `json:"nodes"`
				} `json:"milestones"`
			} `json:"repository"`
		}
		if err := s.doGraphQL(ctx, token, repoMilestonesQuery, map[string]any{"owner": owner, "name": name, "cursor": msCursor}, &msResp); err != nil {
			res.errs = append(res.errs, fmt.Sprintf("%s milestones: %v", fullName, err))
			break
		}
		if msResp.Repository == nil {
			break
		}
		for _, m := range msResp.Repository.Milestones.Nodes {
			desc, _ := secrets.Redact(truncateRunes(strings.TrimSpace(m.Description), 2000))
			res.milestones = append(res.milestones, store.GitHubMilestone{
				RepoFullName: fullName,
				Number:       m.Number,
				Title:        strings.TrimSpace(m.Title),
				Description:  desc,
				State:        strings.ToLower(m.State),
				DueOn:        parseOptionalTime(m.DueOn),
				OpenIssues:   m.OpenIssues.TotalCount,
				ClosedIssues: m.ClosedIssues.TotalCount,
				UpdatedAt:    parseTimeOrNow(m.UpdatedAt, s.now()),
			})
		}
		pi := msResp.Repository.Milestones.PageInfo
		if !pi.HasNextPage {
			res.milestonesComplete = true
			break
		}
		if pi.EndCursor == "" {
			res.errs = append(res.errs, fmt.Sprintf("%s milestones: missing pagination cursor", fullName))
			break
		}
		if page == maxSyncPages-1 {
			res.errs = append(res.errs, fmt.Sprintf("%s milestones: exceeded %d pages", fullName, maxSyncPages))
			break
		}
		msCursor = pi.EndCursor
	}

	// 2. Open and draft PRs (paginated completely).
	var openPRCursor any
	for page := range maxSyncPages {
		var prResp struct {
			Repository *struct {
				PullRequests struct {
					PageInfo gqlPageInfo `json:"pageInfo"`
					Nodes    []gqlPRNode `json:"nodes"`
				} `json:"pullRequests"`
			} `json:"repository"`
		}
		if err := s.doGraphQL(ctx, token, repoOpenPRsQuery, map[string]any{"owner": owner, "name": name, "cursor": openPRCursor}, &prResp); err != nil {
			res.errs = append(res.errs, fmt.Sprintf("%s open prs: %v", fullName, err))
			break
		}
		if prResp.Repository == nil {
			break
		}
		for _, pr := range prResp.Repository.PullRequests.Nodes {
			item := prNodeToItem(owner, name, fullName, pr, s.now())
			res.items = append(res.items, item)
			res.openPRIDs = append(res.openPRIDs, item.ID)
		}
		pi := prResp.Repository.PullRequests.PageInfo
		if !pi.HasNextPage {
			res.openPRsComplete = true
			break
		}
		if pi.EndCursor == "" {
			res.errs = append(res.errs, fmt.Sprintf("%s open prs: missing pagination cursor", fullName))
			break
		}
		if page == maxSyncPages-1 {
			res.errs = append(res.errs, fmt.Sprintf("%s open prs: exceeded %d pages", fullName, maxSyncPages))
			break
		}
		openPRCursor = pi.EndCursor
	}

	// 3. Recently closed and merged PRs within ClosedLookback (paginated until cutoff).
	var closedPRCursor any
	for page := range maxSyncPages {
		var prResp struct {
			Repository *struct {
				PullRequests struct {
					PageInfo gqlPageInfo `json:"pageInfo"`
					Nodes    []gqlPRNode `json:"nodes"`
				} `json:"pullRequests"`
			} `json:"repository"`
		}
		if err := s.doGraphQL(ctx, token, repoClosedPRsQuery, map[string]any{"owner": owner, "name": name, "cursor": closedPRCursor}, &prResp); err != nil {
			res.errs = append(res.errs, fmt.Sprintf("%s closed prs: %v", fullName, err))
			break
		}
		if prResp.Repository == nil {
			break
		}
		reachedCutoff := false
		for _, pr := range prResp.Repository.PullRequests.Nodes {
			updated := parseTimeOrNow(pr.UpdatedAt, s.now())
			if updated.Before(closedCutoff) {
				reachedCutoff = true
				break
			}
			res.items = append(res.items, prNodeToItem(owner, name, fullName, pr, s.now()))
		}
		pi := prResp.Repository.PullRequests.PageInfo
		if reachedCutoff || !pi.HasNextPage {
			res.closedPRsComplete = true
			break
		}
		if pi.EndCursor == "" {
			res.errs = append(res.errs, fmt.Sprintf("%s closed prs: missing pagination cursor", fullName))
			break
		}
		if page == maxSyncPages-1 {
			res.errs = append(res.errs, fmt.Sprintf("%s closed prs: exceeded %d pages", fullName, maxSyncPages))
			break
		}
		closedPRCursor = pi.EndCursor
	}

	// 4. Open issues (paginated completely).
	var openIssueCursor any
	for page := range maxSyncPages {
		var openResp struct {
			Repository *struct {
				Issues struct {
					PageInfo gqlPageInfo    `json:"pageInfo"`
					Nodes    []gqlIssueNode `json:"nodes"`
				} `json:"issues"`
			} `json:"repository"`
		}
		if err := s.doGraphQL(ctx, token, repoOpenIssuesQuery, map[string]any{"owner": owner, "name": name, "cursor": openIssueCursor}, &openResp); err != nil {
			res.errs = append(res.errs, fmt.Sprintf("%s open issues: %v", fullName, err))
			break
		}
		if openResp.Repository == nil {
			break
		}
		for _, is := range openResp.Repository.Issues.Nodes {
			item := issueNodeToItem(owner, name, fullName, is, s.now())
			res.items = append(res.items, item)
			res.openIssueIDs = append(res.openIssueIDs, item.ID)
		}
		pi := openResp.Repository.Issues.PageInfo
		if !pi.HasNextPage {
			res.openIssuesComplete = true
			break
		}
		if pi.EndCursor == "" {
			res.errs = append(res.errs, fmt.Sprintf("%s open issues: missing pagination cursor", fullName))
			break
		}
		if page == maxSyncPages-1 {
			res.errs = append(res.errs, fmt.Sprintf("%s open issues: exceeded %d pages", fullName, maxSyncPages))
			break
		}
		openIssueCursor = pi.EndCursor
	}

	// 5. Recently closed issues within ClosedLookback (paginated until cutoff).
	var closedIssueCursor any
	for page := range maxSyncPages {
		var closedResp struct {
			Repository *struct {
				Issues struct {
					PageInfo gqlPageInfo    `json:"pageInfo"`
					Nodes    []gqlIssueNode `json:"nodes"`
				} `json:"issues"`
			} `json:"repository"`
		}
		if err := s.doGraphQL(ctx, token, repoClosedIssuesQuery, map[string]any{"owner": owner, "name": name, "cursor": closedIssueCursor}, &closedResp); err != nil {
			res.errs = append(res.errs, fmt.Sprintf("%s closed issues: %v", fullName, err))
			break
		}
		if closedResp.Repository == nil {
			break
		}
		reachedCutoff := false
		for _, is := range closedResp.Repository.Issues.Nodes {
			updated := parseTimeOrNow(is.UpdatedAt, s.now())
			if updated.Before(closedCutoff) {
				reachedCutoff = true
				break
			}
			res.items = append(res.items, issueNodeToItem(owner, name, fullName, is, s.now()))
		}
		pi := closedResp.Repository.Issues.PageInfo
		if reachedCutoff || !pi.HasNextPage {
			res.closedIssuesComplete = true
			break
		}
		if pi.EndCursor == "" {
			res.errs = append(res.errs, fmt.Sprintf("%s closed issues: missing pagination cursor", fullName))
			break
		}
		if page == maxSyncPages-1 {
			res.errs = append(res.errs, fmt.Sprintf("%s closed issues: exceeded %d pages", fullName, maxSyncPages))
			break
		}
		closedIssueCursor = pi.EndCursor
	}

	// 6. Discussions when enabled on the repository.
	if hasDiscussions {
		var discResp struct {
			Repository *struct {
				Discussions struct {
					Nodes []struct {
						Number    int    `json:"number"`
						Title     string `json:"title"`
						Body      string `json:"body"`
						URL       string `json:"url"`
						Closed    bool   `json:"closed"`
						CreatedAt string `json:"createdAt"`
						UpdatedAt string `json:"updatedAt"`
						Category  *struct {
							Name string `json:"name"`
						} `json:"category"`
						Labels struct {
							Nodes []struct {
								Name string `json:"name"`
							} `json:"nodes"`
						} `json:"labels"`
					} `json:"nodes"`
				} `json:"discussions"`
			} `json:"repository"`
		}
		if err := s.doGraphQL(ctx, token, repoDiscussionsQuery, map[string]any{"owner": owner, "name": name}, &discResp); err != nil {
			// Discussions require an additional fine-grained token permission; log without failing issues/PRs.
			s.log.Warn("github discussions fetch skipped", "repo", fullName, "err", err)
		} else if discResp.Repository != nil {
			for _, d := range discResp.Repository.Discussions.Nodes {
				state := "open"
				if d.Closed {
					state = "closed"
				}
				cat := ""
				if d.Category != nil {
					cat = d.Category.Name
				}
				var labels []string
				for _, l := range d.Labels.Nodes {
					labels = append(labels, l.Name)
				}
				res.items = append(res.items, sanitizeItem(store.GitHubItem{
					ID:              fmt.Sprintf("%s#discussion:%d", fullName, d.Number),
					RepoFullName:    fullName,
					Owner:           owner,
					Project:         name,
					Kind:            "discussion",
					Number:          d.Number,
					State:           state,
					IssueType:       cat,
					Title:           d.Title,
					Body:            d.Body,
					Labels:          labels,
					URL:             d.URL,
					GitHubCreatedAt: parseTimeOrNow(d.CreatedAt, s.now()),
					GitHubUpdatedAt: parseTimeOrNow(d.UpdatedAt, s.now()),
				}))
			}
		}
	}

	return res
}

func prNodeToItem(owner, name, fullName string, pr gqlPRNode, now time.Time) store.GitHubItem {
	state := strings.ToLower(strings.TrimSpace(pr.State))
	if state == "" || state == "open" {
		if pr.IsDraft {
			state = "draft"
		} else {
			state = "open"
		}
	}
	var labels []string
	for _, l := range pr.Labels.Nodes {
		labels = append(labels, l.Name)
	}
	msTitle := ""
	if pr.Milestone != nil {
		msTitle = pr.Milestone.Title
	}
	return sanitizeItem(store.GitHubItem{
		ID:              fmt.Sprintf("%s#pr:%d", fullName, pr.Number),
		RepoFullName:    fullName,
		Owner:           owner,
		Project:         name,
		Kind:            "pr",
		Number:          pr.Number,
		State:           state,
		Title:           pr.Title,
		Body:            pr.Body,
		Labels:          labels,
		MilestoneTitle:  msTitle,
		URL:             pr.URL,
		GitHubCreatedAt: parseTimeOrNow(pr.CreatedAt, now),
		GitHubUpdatedAt: parseTimeOrNow(pr.UpdatedAt, now),
	})
}

func issueNodeToItem(owner, name, fullName string, is gqlIssueNode, now time.Time) store.GitHubItem {
	var labels []string
	for _, l := range is.Labels.Nodes {
		labels = append(labels, l.Name)
	}
	issueType := ""
	if is.IssueType != nil {
		issueType = is.IssueType.Name
	}
	msTitle := ""
	if is.Milestone != nil {
		msTitle = is.Milestone.Title
	}
	var parentNum *int
	if is.Parent != nil && is.Parent.Number > 0 {
		n := is.Parent.Number
		parentNum = &n
	}
	subTotal, subCompleted := 0, 0
	if is.SubIssuesSummary != nil {
		subTotal = is.SubIssuesSummary.Total
		subCompleted = is.SubIssuesSummary.Completed
	}
	return sanitizeItem(store.GitHubItem{
		ID:                 fmt.Sprintf("%s#issue:%d", fullName, is.Number),
		RepoFullName:       fullName,
		Owner:              owner,
		Project:            name,
		Kind:               "issue",
		Number:             is.Number,
		State:              strings.ToLower(is.State),
		IssueType:          issueType,
		Title:              is.Title,
		Body:               is.Body,
		Labels:             labels,
		MilestoneTitle:     msTitle,
		ParentNumber:       parentNum,
		SubIssuesTotal:     subTotal,
		SubIssuesCompleted: subCompleted,
		URL:                is.URL,
		GitHubCreatedAt:    parseTimeOrNow(is.CreatedAt, now),
		GitHubUpdatedAt:    parseTimeOrNow(is.UpdatedAt, now),
	})
}

func sanitizeItem(it store.GitHubItem) store.GitHubItem {
	title, _ := secrets.Redact(strings.TrimSpace(it.Title))
	body, _ := secrets.Redact(truncateRunes(strings.TrimSpace(it.Body), maxItemBodyRunes))
	it.Title = title
	it.Body = body
	it.ContentHash = store.HashGitHubItem(it)
	return it
}

func computeRepoSyncHash(desc string, milestones []store.GitHubMilestone, items []store.GitHubItem) string {
	h := sha256.New()
	_, _ = h.Write([]byte("sync:v2\n"))
	_, _ = fmt.Fprintf(h, "desc:%s\n", strings.TrimSpace(desc))
	msSorted := slices.Clone(milestones)
	slices.SortFunc(msSorted, func(a, b store.GitHubMilestone) int { return cmp.Compare(a.Number, b.Number) })
	for _, m := range msSorted {
		due := ""
		if m.DueOn != nil && !m.DueOn.IsZero() {
			due = m.DueOn.UTC().Format(time.RFC3339)
		}
		_, _ = fmt.Fprintf(h, "m:%d:%s:%s:%s:%s:%d:%d\n", m.Number, m.State, m.Title, due, strings.TrimSpace(m.Description), m.OpenIssues, m.ClosedIssues)
	}
	itSorted := slices.Clone(items)
	slices.SortFunc(itSorted, func(a, b store.GitHubItem) int { return strings.Compare(a.ID, b.ID) })
	for _, it := range itSorted {
		_, _ = fmt.Fprintf(h, "i:%s:%s\n", it.ID, it.ContentHash)
	}
	return hex.EncodeToString(h.Sum(nil))
}

func (s *Syncer) doGraphQL(ctx context.Context, token, query string, vars map[string]any, dst any) error {
	payload, err := json.Marshal(map[string]any{
		"query":     query,
		"variables": vars,
	})
	if err != nil {
		return err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.graphqlURL, bytes.NewReader(payload))
	if err != nil {
		return err
	}
	req.Header.Set("Authorization", "Bearer "+token)
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/vnd.github+json")
	req.Header.Set("User-Agent", "krakozhia/0.1")

	resp, err := s.httpClient.Do(req)
	if err != nil {
		return err
	}
	defer func() { _ = resp.Body.Close() }()

	const maxGraphQLBody = 8 << 20
	body, err := io.ReadAll(io.LimitReader(resp.Body, maxGraphQLBody+1))
	if err != nil {
		return err
	}
	if len(body) > maxGraphQLBody {
		return fmt.Errorf("github graphql response exceeded %d bytes", maxGraphQLBody)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return fmt.Errorf("github graphql status %d: %s", resp.StatusCode, strings.TrimSpace(string(body)))
	}
	var env struct {
		Data   json.RawMessage `json:"data"`
		Errors []struct {
			Message string `json:"message"`
		} `json:"errors"`
	}
	if err := json.Unmarshal(body, &env); err != nil {
		return fmt.Errorf("decode graphql envelope: %w", err)
	}
	if len(env.Errors) > 0 {
		return errors.New(env.Errors[0].Message)
	}
	if len(env.Data) > 0 && string(env.Data) != "null" {
		if err := json.Unmarshal(env.Data, dst); err != nil {
			return fmt.Errorf("decode graphql data: %w", err)
		}
	}
	return nil
}

func parseOptionalTime(raw string) *time.Time {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return nil
	}
	t, err := time.Parse(time.RFC3339, raw)
	if err != nil {
		return nil
	}
	return new(t.UTC())
}

func parseTimeOrNow(raw string, fallback time.Time) time.Time {
	if t := parseOptionalTime(raw); t != nil {
		return *t
	}
	return fallback.UTC()
}

func truncateRunes(s string, limit int) string {
	if limit <= 0 || utf8.RuneCountInString(s) <= limit {
		return s
	}
	return string([]rune(s)[:limit])
}
