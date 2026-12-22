package githubsync

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/store"
)

type fakeEventStore struct {
	mu sync.Mutex

	installations      map[int64]store.GitHubInstallation
	removedCalls       []removedInstallationCall
	clearedInstCalls   []clearedRepoInstCall
	repos              map[string]store.GitHubRepo
	items              map[string]store.GitHubItem
	preserveFlags      []bool
	comments           map[string]store.GitHubComment
	checkRuns          map[string]store.GitHubCheckRun
	milestones         map[string][]store.GitHubMilestone
	projectRepos       map[string][]string
	projectAliases     map[string]string
	threadUpdatedCount int64
	lastThreadResolved bool
	lastThreadID       string
}

type removedInstallationCall struct {
	id          int64
	suspendedAt *time.Time
	removedAt   *time.Time
}

type clearedRepoInstCall struct {
	repoFullName   string
	installationID int64
}

func newFakeEventStore() *fakeEventStore {
	return &fakeEventStore{
		installations:  make(map[int64]store.GitHubInstallation),
		repos:          make(map[string]store.GitHubRepo),
		items:          make(map[string]store.GitHubItem),
		comments:       make(map[string]store.GitHubComment),
		checkRuns:      make(map[string]store.GitHubCheckRun),
		milestones:     make(map[string][]store.GitHubMilestone),
		projectRepos:   make(map[string][]string),
		projectAliases: make(map[string]string),
	}
}

func (f *fakeEventStore) UpsertGitHubInstallation(_ context.Context, inst store.GitHubInstallation) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.installations[inst.ID] = inst
	return nil
}

func (f *fakeEventStore) MarkGitHubInstallationRemoved(_ context.Context, id int64, suspendedAt, removedAt *time.Time) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.removedCalls = append(f.removedCalls, removedInstallationCall{
		id:          id,
		suspendedAt: suspendedAt,
		removedAt:   removedAt,
	})
	if inst, ok := f.installations[id]; ok {
		if suspendedAt != nil {
			inst.SuspendedAt = suspendedAt
		}
		if removedAt != nil {
			inst.RemovedAt = removedAt
		}
		f.installations[id] = inst
	}
	return nil
}

func (f *fakeEventStore) UpsertGitHubRepoLive(_ context.Context, repo store.GitHubRepo) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if repo.Topics == nil {
		repo.Topics = []string{}
	} else {
		repo.Topics = slices.Clone(repo.Topics)
	}
	// Match SQL subquery (SELECT id FROM github_installations WHERE id = $12).
	if repo.InstallationID != nil {
		if _, ok := f.installations[*repo.InstallationID]; !ok {
			repo.InstallationID = nil
		}
	}
	if prev, ok := f.repos[repo.FullName]; ok {
		if repo.PushedAt == nil {
			repo.PushedAt = prev.PushedAt
		}
		if repo.InstallationID == nil {
			repo.InstallationID = prev.InstallationID
		}
		if repo.DefaultBranch == "" {
			repo.DefaultBranch = prev.DefaultBranch
		}
		if repo.HTMLURL == "" {
			repo.HTMLURL = prev.HTMLURL
		}
		if repo.Visibility == "" {
			repo.Visibility = prev.Visibility
		}
		if repo.PrimaryLanguage == "" {
			repo.PrimaryLanguage = prev.PrimaryLanguage
		}
		if repo.LatestReleaseTag == "" {
			repo.LatestReleaseTag = prev.LatestReleaseTag
		}
		if repo.LatestReleaseAt == nil {
			repo.LatestReleaseAt = prev.LatestReleaseAt
		}
		if repo.LastWebhookAt == nil {
			repo.LastWebhookAt = prev.LastWebhookAt
		}
	}
	f.repos[repo.FullName] = repo
	return nil
}

func (f *fakeEventStore) ClearRepoInstallation(_ context.Context, repoFullName string, installationID int64) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.clearedInstCalls = append(f.clearedInstCalls, clearedRepoInstCall{
		repoFullName:   repoFullName,
		installationID: installationID,
	})
	if repo, ok := f.repos[repoFullName]; ok && repo.InstallationID != nil && *repo.InstallationID == installationID {
		repo.InstallationID = nil
		f.repos[repoFullName] = repo
	}
	return nil
}

func (f *fakeEventStore) GetGitHubRepo(_ context.Context, fullName string) (store.GitHubRepo, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	repo, ok := f.repos[fullName]
	if !ok {
		return store.GitHubRepo{}, store.ErrNotFound
	}
	repo.Topics = slices.Clone(repo.Topics)
	return repo, nil
}

func (f *fakeEventStore) GetGitHubItem(_ context.Context, id string) (store.GitHubItem, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	it, ok := f.items[id]
	if !ok {
		return store.GitHubItem{}, store.ErrNotFound
	}
	return it, nil
}

func (f *fakeEventStore) UpsertGitHubItemFromWebhook(_ context.Context, it store.GitHubItem, preserveGraphQLFields bool) (store.UpsertGitHubItemResult, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.preserveFlags = append(f.preserveFlags, preserveGraphQLFields)

	if it.ID == "" {
		it.ID = fmt.Sprintf("%s#%s:%d", it.RepoFullName, it.Kind, it.Number)
	}
	prev, exists := f.items[it.ID]
	if exists && preserveGraphQLFields {
		if it.IssueType == "" {
			it.IssueType = prev.IssueType
		}
		it.ParentNumber = prev.ParentNumber
		it.SubIssuesTotal = prev.SubIssuesTotal
		it.SubIssuesCompleted = prev.SubIssuesCompleted
	}
	if exists && it.ReviewDecision == "" && (preserveGraphQLFields || prev.ReviewDecision != "review_required") {
		it.ReviewDecision = prev.ReviewDecision
	}
	if exists && prev.CommentCount > 0 {
		it.CommentCount = prev.CommentCount
	}
	if it.Kind == "pr" && it.HeadSHA != "" {
		state, passed, failed, pending := f.rollupLocked(it.RepoFullName, it.HeadSHA)
		it.ChecksState = state
		it.ChecksPassed = passed
		it.ChecksFailed = failed
		it.ChecksPending = pending
	}
	it.ContentHash = store.HashGitHubItem(it)
	contentChanged := !exists || prev.ContentHash != it.ContentHash
	changed := contentChanged || prev.State != it.State || prev.HeadSHA != it.HeadSHA || prev.ChecksState != it.ChecksState
	rollupChanged := !exists && it.ChecksState != "" || (exists && prev.ChecksState != it.ChecksState)
	openChanged := !exists || (prev.State == "open" || prev.State == "draft") != (it.State == "open" || it.State == "draft")
	f.items[it.ID] = it
	return store.UpsertGitHubItemResult{
		Changed:            changed,
		ContentChanged:     contentChanged,
		Item:               it,
		CheckRollupChanged: rollupChanged,
		OpenCountsChanged:  openChanged,
	}, nil
}

func (f *fakeEventStore) UpsertGitHubComment(_ context.Context, c store.GitHubComment) (bool, int, string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if _, ok := f.items[c.ItemID]; !ok {
		return false, 0, "", store.ErrNotFound
	}
	if c.ID == "" {
		c.ID = fmt.Sprintf("%s#%s:%d", c.RepoFullName, c.CommentKind, c.GitHubID)
	}
	prev, exists := f.comments[c.ID]
	if exists && c.ThreadID == "" {
		c.ThreadID = prev.ThreadID
		c.IsResolved = prev.IsResolved
	}
	f.comments[c.ID] = c
	count := f.recomputeCommentsLocked(c.ItemID)
	return !exists, count, f.items[c.ItemID].ReviewDecision, nil
}

func (f *fakeEventStore) DeleteGitHubComment(_ context.Context, id string) (string, int, string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	c, ok := f.comments[id]
	if !ok {
		return "", 0, "", store.ErrNotFound
	}
	delete(f.comments, id)
	count := f.recomputeCommentsLocked(c.ItemID)
	return c.ItemID, count, f.items[c.ItemID].ReviewDecision, nil
}

func (f *fakeEventStore) recomputeCommentsLocked(itemID string) int {
	count := 0
	var hasChanges, hasApproved bool
	for _, c := range f.comments {
		if c.ItemID != itemID {
			continue
		}
		isEmptyVerdict := c.CommentKind == "review" && strings.TrimSpace(c.Body) == "" &&
			(c.ReviewState == "APPROVED" || c.ReviewState == "CHANGES_REQUESTED" || c.ReviewState == "DISMISSED")
		if !isEmptyVerdict {
			count++
		}
		if c.CommentKind == "review" {
			switch strings.ToUpper(c.ReviewState) {
			case "CHANGES_REQUESTED":
				hasChanges = true
			case "APPROVED":
				hasApproved = true
			}
		}
	}
	it := f.items[itemID]
	it.CommentCount = count
	switch {
	case hasChanges:
		it.ReviewDecision = "changes_requested"
	case hasApproved:
		it.ReviewDecision = "approved"
	default:
		it.ReviewDecision = ""
	}
	f.items[itemID] = it
	return count
}

func (f *fakeEventStore) SetReviewThreadResolved(_ context.Context, threadID string, commentIDs []string, resolved bool) (string, int64, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.lastThreadID = threadID
	f.lastThreadResolved = resolved
	idSet := make(map[string]bool, len(commentIDs))
	for _, cid := range commentIDs {
		if cid != "" {
			idSet[cid] = true
		}
	}
	var itemID string
	var updated int64
	for id, c := range f.comments {
		if c.ThreadID != threadID && !idSet[id] {
			continue
		}
		c.ThreadID = threadID
		c.IsResolved = resolved
		f.comments[id] = c
		if itemID == "" {
			itemID = c.ItemID
		}
		updated++
	}
	f.threadUpdatedCount = updated
	return itemID, updated, nil
}

func (f *fakeEventStore) UpsertGitHubCheckRun(_ context.Context, cr store.GitHubCheckRun) ([]string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if _, ok := f.repos[cr.RepoFullName]; !ok {
		return nil, errors.New("missing parent repo")
	}
	f.checkRuns[cr.ID] = cr
	var affected []string
	for id, it := range f.items {
		if it.RepoFullName != cr.RepoFullName || it.Kind != "pr" || it.HeadSHA != cr.HeadSHA {
			continue
		}
		state, passed, failed, pending := f.rollupLocked(it.RepoFullName, it.HeadSHA)
		it.ChecksState = state
		it.ChecksPassed = passed
		it.ChecksFailed = failed
		it.ChecksPending = pending
		f.items[id] = it
		affected = append(affected, id)
	}
	slices.Sort(affected)
	return affected, nil
}

func (f *fakeEventStore) rollupLocked(repoFullName, headSHA string) (string, int, int, int) {
	var runs []store.GitHubCheckRun
	for _, cr := range f.checkRuns {
		if cr.RepoFullName == repoFullName && cr.HeadSHA == headSHA {
			runs = append(runs, cr)
		}
	}
	return store.RecomputeChecksRollup(runs)
}

func (f *fakeEventStore) UpsertGitHubMilestone(_ context.Context, m store.GitHubMilestone) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if _, ok := f.repos[m.RepoFullName]; !ok {
		return errors.New("missing parent repo")
	}
	list := f.milestones[m.RepoFullName]
	for i := range list {
		if list[i].Number == m.Number {
			list[i] = m
			return nil
		}
	}
	f.milestones[m.RepoFullName] = append(list, m)
	return nil
}

func (f *fakeEventStore) DeleteGitHubMilestone(_ context.Context, repoFullName string, number int) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	list := f.milestones[repoFullName]
	next := make([]store.GitHubMilestone, 0, len(list))
	for _, m := range list {
		if m.Number != number {
			next = append(next, m)
		}
	}
	f.milestones[repoFullName] = next
	return nil
}

func (f *fakeEventStore) ListProjectsForRepo(_ context.Context, repoFullName string) ([]string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return slices.Clone(f.projectRepos[repoFullName]), nil
}

func (f *fakeEventStore) ResolveProjectAlias(_ context.Context, project string) (string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if canonical, ok := f.projectAliases[project]; ok {
		return canonical, nil
	}
	return project, nil
}

func collectEvents(sub *eventbus.Subscription) []eventbus.Event {
	var out []eventbus.Event
	for {
		select {
		case ev := <-sub.Events():
			out = append(out, ev)
		default:
			return out
		}
	}
}

func newTestEventProcessor(t *testing.T, st *fakeEventStore, bus *eventbus.Bus, hq *HydrationQueue, ownersCSV, reposCSV string) *EventProcessor {
	t.Helper()
	allow, err := ParseAllowlist(ownersCSV, reposCSV, true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	fixedNow := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	return NewEventProcessor(EventProcessorConfig{
		Store:          st,
		Allowlist:      allow,
		HydrationQueue: hq,
		EventBus:       bus,
		Now:            func() time.Time { return fixedNow },
	})
}

func TestEventProcessorPullRequestAndIssueLifecycle(t *testing.T) {
	st := newFakeEventStore()
	st.projectRepos["rustatian/krakozhia"] = []string{"kb-main"}
	st.projectAliases["short-app"] = "canonical-app"

	bus := eventbus.New()
	t.Cleanup(bus.Close)
	sub := bus.Subscribe()
	t.Cleanup(sub.Close)

	proc := newTestEventProcessor(t, st, bus, nil, "rustatian", "")

	steps := []struct {
		name            string
		event           string
		payload         string
		wantID          string
		wantState       string
		wantDraft       bool
		wantProject     string
		wantHeadSHA     string
		wantActivity    bool
		wantAffectsProj bool
		wantAffectsJobs bool
		wantWakeJobs    bool
	}{
		{
			name:  "pr opened uses project_repos",
			event: "pull_request",
			payload: `{
				"action": "opened",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}, "topics": ["go"]},
				"pull_request": {
					"number": 42, "state": "open", "draft": false, "title": "Add webhooks", "body": "Live stream",
					"html_url": "https://github.com/rustatian/krakozhia/pull/42",
					"user": {"login": "alice"},
					"labels": [{"name": "Feature"}],
					"head": {"ref": "feat/hooks", "sha": "sha1"},
					"base": {"ref": "main", "sha": "base1"},
					"additions": 100, "deletions": 10, "changed_files": 4,
					"created_at": "2026-12-22T10:00:00Z", "updated_at": "2026-12-22T10:00:00Z"
				}
			}`,
			wantID:          "rustatian/krakozhia#pr:42",
			wantState:       "open",
			wantProject:     "kb-main",
			wantHeadSHA:     "sha1",
			wantActivity:    true,
			wantAffectsProj: true,
			wantAffectsJobs: true,
			wantWakeJobs:    true,
		},
		{
			name:  "pr synchronize updates head_sha without activity or job wake",
			event: "pull_request",
			payload: `{
				"action": "synchronize",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"pull_request": {
					"number": 42, "state": "open", "draft": false, "title": "Add webhooks", "body": "Live stream",
					"labels": [{"name": "Feature"}],
					"head": {"ref": "feat/hooks", "sha": "sha2"},
					"base": {"ref": "main", "sha": "base1"},
					"updated_at": "2026-12-22T10:05:00Z"
				}
			}`,
			wantID:      "rustatian/krakozhia#pr:42",
			wantState:   "open",
			wantProject: "kb-main",
			wantHeadSHA: "sha2",
		},
		{
			name:  "pr labeled suppresses activity",
			event: "pull_request",
			payload: `{
				"action": "labeled",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"pull_request": {
					"number": 42, "state": "open", "draft": false, "title": "Add webhooks", "body": "Live stream",
					"labels": [{"name": "Feature"}, {"name": "size/m"}],
					"head": {"ref": "feat/hooks", "sha": "sha2"},
					"base": {"ref": "main", "sha": "base1"},
					"updated_at": "2026-12-22T10:05:30Z"
				}
			}`,
			wantID:          "rustatian/krakozhia#pr:42",
			wantState:       "open",
			wantProject:     "kb-main",
			wantHeadSHA:     "sha2",
			wantAffectsJobs: true,
			wantWakeJobs:    true,
		},
		{
			name:  "pr converted_to_draft sets draft state without activity",
			event: "pull_request",
			payload: `{
				"action": "converted_to_draft",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"pull_request": {
					"number": 42, "state": "open", "draft": true, "title": "Add webhooks", "body": "Live stream",
					"labels": [{"name": "Feature"}, {"name": "size/m"}],
					"head": {"ref": "feat/hooks", "sha": "sha2"},
					"updated_at": "2026-12-22T10:06:00Z"
				}
			}`,
			wantID:          "rustatian/krakozhia#pr:42",
			wantState:       "draft",
			wantDraft:       true,
			wantProject:     "kb-main",
			wantHeadSHA:     "sha2",
			wantAffectsJobs: true,
			wantWakeJobs:    true,
		},
		{
			name:  "pr ready_for_review clears draft state without activity",
			event: "pull_request",
			payload: `{
				"action": "ready_for_review",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"pull_request": {
					"number": 42, "state": "open", "draft": false, "title": "Add webhooks", "body": "Live stream",
					"labels": [{"name": "Feature"}, {"name": "size/m"}],
					"head": {"ref": "feat/hooks", "sha": "sha2"},
					"updated_at": "2026-12-22T10:07:00Z"
				}
			}`,
			wantID:          "rustatian/krakozhia#pr:42",
			wantState:       "open",
			wantDraft:       false,
			wantProject:     "kb-main",
			wantHeadSHA:     "sha2",
			wantAffectsJobs: true,
			wantWakeJobs:    true,
		},
		{
			name:  "pr closed merged sets merged state with activity",
			event: "pull_request",
			payload: `{
				"action": "closed",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"pull_request": {
					"number": 42, "state": "closed", "merged": true, "title": "Add webhooks", "body": "Live stream",
					"labels": [{"name": "Feature"}, {"name": "size/m"}],
					"head": {"ref": "feat/hooks", "sha": "sha2"},
					"closed_at": "2026-12-22T10:10:00Z", "merged_at": "2026-12-22T10:10:00Z",
					"updated_at": "2026-12-22T10:10:00Z"
				}
			}`,
			wantID:          "rustatian/krakozhia#pr:42",
			wantState:       "merged",
			wantProject:     "kb-main",
			wantHeadSHA:     "sha2",
			wantActivity:    true,
			wantAffectsProj: true,
			wantAffectsJobs: true,
			wantWakeJobs:    true,
		},
		{
			name:  "issue opened resolves short repo alias",
			event: "issues",
			payload: `{
				"action": "opened",
				"repository": {"full_name": "rustatian/short-app", "name": "short-app", "owner": {"login": "rustatian"}},
				"issue": {
					"number": 7, "state": "open", "title": "Track sync lag", "body": "Initial body",
					"user": {"login": "bob"}, "labels": [{"name": "bug"}],
					"created_at": "2026-12-22T11:00:00Z", "updated_at": "2026-12-22T11:00:00Z"
				}
			}`,
			wantID:          "rustatian/short-app#issue:7",
			wantState:       "open",
			wantProject:     "canonical-app",
			wantActivity:    true,
			wantAffectsProj: true,
			wantAffectsJobs: true,
			wantWakeJobs:    true,
		},
		{
			name:  "issue edited updates title and body without activity",
			event: "issues",
			payload: `{
				"action": "edited",
				"repository": {"full_name": "rustatian/short-app", "name": "short-app", "owner": {"login": "rustatian"}},
				"issue": {
					"number": 7, "state": "open", "title": "Track webhook lag", "body": "Updated body",
					"user": {"login": "bob"},
					"updated_at": "2026-12-22T11:05:00Z"
				}
			}`,
			wantID:          "rustatian/short-app#issue:7",
			wantState:       "open",
			wantProject:     "canonical-app",
			wantAffectsJobs: true,
			wantWakeJobs:    true,
		},
		{
			name:  "issue closed sets closed state with activity",
			event: "issues",
			payload: `{
				"action": "closed",
				"repository": {"full_name": "rustatian/short-app", "name": "short-app", "owner": {"login": "rustatian"}},
				"issue": {
					"number": 7, "state": "closed", "title": "Track webhook lag", "body": "Updated body",
					"closed_at": "2026-12-22T11:10:00Z", "updated_at": "2026-12-22T11:10:00Z"
				}
			}`,
			wantID:          "rustatian/short-app#issue:7",
			wantState:       "closed",
			wantProject:     "canonical-app",
			wantActivity:    true,
			wantAffectsProj: true,
			wantAffectsJobs: true,
			wantWakeJobs:    true,
		},
	}

	for i, tc := range steps {
		t.Run(tc.name, func(t *testing.T) {
			res, repo, err := proc.Process(t.Context(), tc.event, fmt.Sprintf("del-%d", i), []byte(tc.payload))
			if err != nil {
				t.Fatalf("Process error: %v", err)
			}
			if res != "ok" {
				t.Fatalf("result = %q, want ok (repo=%q)", res, repo)
			}
			it, ok := st.items[tc.wantID]
			if !ok {
				t.Fatalf("missing item %q in store", tc.wantID)
			}
			if it.State != tc.wantState || it.IsDraft != tc.wantDraft || it.Project != tc.wantProject || it.HeadSHA != tc.wantHeadSHA {
				t.Fatalf("item = %+v, want state=%q draft=%v project=%q head_sha=%q",
					it, tc.wantState, tc.wantDraft, tc.wantProject, tc.wantHeadSHA)
			}
			evs := collectEvents(sub)
			if len(evs) != 1 {
				t.Fatalf("events len = %d, want 1: %+v", len(evs), evs)
			}
			ev := evs[0]
			if ev.Topic != eventbus.TopicGitHub || ev.Action != "item.upserted" {
				t.Fatalf("event = %+v, want TopicGitHub item.upserted", ev)
			}
			if (ev.Activity != nil) != tc.wantActivity {
				t.Fatalf("event.Activity present = %v, want %v (ev=%+v)", ev.Activity != nil, tc.wantActivity, ev)
			}
			if ev.AffectsProjects != tc.wantAffectsProj || ev.AffectsJobs != tc.wantAffectsJobs || ev.WakeJobs != tc.wantWakeJobs {
				t.Fatalf("event flags = (proj=%v jobs=%v wake=%v), want (%v %v %v)",
					ev.AffectsProjects, ev.AffectsJobs, ev.WakeJobs,
					tc.wantAffectsProj, tc.wantAffectsJobs, tc.wantWakeJobs)
			}
		})
	}
}

func TestEventProcessorCommentsReviewsAndThreads(t *testing.T) {
	st := newFakeEventStore()
	bus := eventbus.New()
	t.Cleanup(bus.Close)
	sub := bus.Subscribe()
	t.Cleanup(sub.Close)

	hq := NewHydrationQueue(func(context.Context, string) error {
		return nil
	}, nil)
	proc := newTestEventProcessor(t, st, bus, hq, "rustatian", "")

	// Seed repo and parent items.
	st.repos["rustatian/krakozhia"] = store.GitHubRepo{FullName: "rustatian/krakozhia", Owner: "rustatian", Name: "krakozhia", Project: "krakozhia"}
	st.items["rustatian/krakozhia#issue:5"] = store.GitHubItem{ID: "rustatian/krakozhia#issue:5", RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "issue", Number: 5, State: "open", Title: "Issue 5"}
	st.items["rustatian/krakozhia#pr:9"] = store.GitHubItem{ID: "rustatian/krakozhia#pr:9", RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 9, State: "open", Title: "PR 9"}
	st.items["rustatian/krakozhia#discussion:3"] = store.GitHubItem{ID: "rustatian/krakozhia#discussion:3", RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "discussion", Number: 3, State: "open", Title: "Disc 3"}

	cases := []struct {
		name          string
		event         string
		payload       string
		wantAction    string
		wantActivity  bool
		wantDeleted   bool
		wantCommentID string
		wantReviewDec string
	}{
		{
			name:  "issue_comment created",
			event: "issue_comment",
			payload: `{
				"action": "created",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"issue": {"number": 5, "title": "Issue 5", "state": "open"},
				"comment": {"id": 101, "body": "First note", "user": {"login": "alice"}, "created_at": "2026-12-22T12:00:00Z", "updated_at": "2026-12-22T12:00:00Z"}
			}`,
			wantAction:    "comment.upserted",
			wantActivity:  true,
			wantCommentID: "rustatian/krakozhia#issue:101",
		},
		{
			name:  "issue_comment edited emits comment.updated without activity",
			event: "issue_comment",
			payload: `{
				"action": "edited",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"issue": {"number": 5, "title": "Issue 5", "state": "open"},
				"comment": {"id": 101, "body": "Edited note", "user": {"login": "alice"}, "created_at": "2026-12-22T12:00:00Z", "updated_at": "2026-12-22T12:01:00Z"}
			}`,
			wantAction:    "comment.updated",
			wantActivity:  false,
			wantCommentID: "rustatian/krakozhia#issue:101",
		},
		{
			name:  "issue_comment deleted",
			event: "issue_comment",
			payload: `{
				"action": "deleted",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"issue": {"number": 5, "title": "Issue 5", "state": "open"},
				"comment": {"id": 101}
			}`,
			wantAction:   "comment.deleted",
			wantActivity: false,
			wantDeleted:  true,
		},
		{
			name:  "pull_request_review submitted",
			event: "pull_request_review",
			payload: `{
				"action": "submitted",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"pull_request": {"number": 9, "title": "PR 9", "state": "open"},
				"review": {"id": 201, "state": "approved", "body": "LGTM", "user": {"login": "bob"}, "commit_id": "abc", "submitted_at": "2026-12-22T12:02:00Z"}
			}`,
			wantAction:    "comment.upserted",
			wantActivity:  true,
			wantCommentID: "rustatian/krakozhia#review:201",
			wantReviewDec: "approved",
		},
		{
			name:  "pull_request_review dismissed suppresses activity",
			event: "pull_request_review",
			payload: `{
				"action": "dismissed",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"pull_request": {"number": 9, "title": "PR 9", "state": "open"},
				"review": {"id": 201, "state": "dismissed", "body": "Outdated", "user": {"login": "bob"}, "commit_id": "abc", "submitted_at": "2026-12-22T12:03:00Z"}
			}`,
			wantAction:    "comment.updated",
			wantActivity:  false,
			wantCommentID: "rustatian/krakozhia#review:201",
		},
		{
			name:  "pull_request_review_comment created",
			event: "pull_request_review_comment",
			payload: `{
				"action": "created",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"pull_request": {"number": 9, "title": "PR 9", "state": "open"},
				"comment": {"id": 301, "body": "Use switch here", "path": "a.go", "line": 12, "side": "right", "diff_hunk": "@@ -1 +1 @@", "user": {"login": "carol"}}
			}`,
			wantAction:    "comment.upserted",
			wantActivity:  true,
			wantCommentID: "rustatian/krakozhia#review_inline:301",
		},
		{
			name:  "discussion_comment created",
			event: "discussion_comment",
			payload: `{
				"action": "created",
				"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
				"discussion": {"number": 3, "title": "Disc 3", "state": "open"},
				"comment": {"id": 401, "body": "Great idea", "user": {"login": "dave"}}
			}`,
			wantAction:    "comment.upserted",
			wantActivity:  true,
			wantCommentID: "rustatian/krakozhia#discussion:401",
		},
	}

	for i, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			res, _, err := proc.Process(t.Context(), tc.event, fmt.Sprintf("c-%d", i), []byte(tc.payload))
			if err != nil {
				t.Fatalf("Process: %v", err)
			}
			if res != "ok" {
				t.Fatalf("result = %q, want ok", res)
			}
			evs := collectEvents(sub)
			if len(evs) != 1 {
				t.Fatalf("events len = %d, want 1", len(evs))
			}
			ev := evs[0]
			if ev.Action != tc.wantAction || ev.Deleted != tc.wantDeleted {
				t.Fatalf("event = %+v, want action=%q deleted=%v", ev, tc.wantAction, tc.wantDeleted)
			}
			if (ev.Activity != nil) != tc.wantActivity {
				t.Fatalf("event.Activity present = %v, want %v", ev.Activity != nil, tc.wantActivity)
			}
			if tc.wantCommentID != "" {
				if _, ok := st.comments[tc.wantCommentID]; !ok {
					t.Fatalf("expected comment %q in store", tc.wantCommentID)
				}
			}
			if tc.wantReviewDec != "" && st.items["rustatian/krakozhia#pr:9"].ReviewDecision != tc.wantReviewDec {
				t.Fatalf("review_decision = %q, want %q", st.items["rustatian/krakozhia#pr:9"].ReviewDecision, tc.wantReviewDec)
			}
		})
	}

	// Verify pull_request_review_thread binds comment IDs when thread_id starts empty,
	// and preserves thread_id/is_resolved across inline comment edits.
	c := st.comments["rustatian/krakozhia#review_inline:301"]
	for _, action := range []string{"resolved", "unresolved", "resolved"} {
		payload := fmt.Sprintf(`{
			"action": %q,
			"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
			"pull_request": {"number": 9},
			"thread": {"node_id": "PRRT_thread1", "comments": [{"id": 301}]}
		}`, action)
		res, _, err := proc.Process(t.Context(), "pull_request_review_thread", "thread-"+action, []byte(payload))
		if err != nil || res != "ok" {
			t.Fatalf("thread %s = (%q, %v), want (ok, nil)", action, res, err)
		}
		want := action == "resolved"
		got := st.comments[c.ID]
		if got.ThreadID != "PRRT_thread1" || got.IsResolved != want {
			t.Fatalf("after %s got thread=%q resolved=%v, want (PRRT_thread1, %v)", action, got.ThreadID, got.IsResolved, want)
		}
		evs := collectEvents(sub)
		if len(evs) != 1 || evs[0].Action != "comment.updated" || evs[0].Activity != nil {
			t.Fatalf("thread %s events = %+v, want single comment.updated without Activity", action, evs)
		}
	}
	if res, _, err := proc.Process(t.Context(), "pull_request_review_comment", "inline-edit", []byte(`{
		"action": "edited",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"pull_request": {"number": 9, "title": "PR 9", "state": "open"},
		"comment": {"id": 301, "body": "Edited inline", "path": "a.go", "line": 12, "side": "right", "user": {"login": "carol"}}
	}`)); err != nil || res != "ok" {
		t.Fatalf("inline comment edit = (%q, %v), want (ok, nil)", res, err)
	}
	if got := st.comments[c.ID]; got.ThreadID != "PRRT_thread1" || !got.IsResolved {
		t.Fatalf("inline edit lost thread state: %+v", got)
	}
	_ = collectEvents(sub)

	// Unknown thread enqueues hydration.
	res, _, err := proc.Process(t.Context(), "pull_request_review_thread", "thread-miss", []byte(`{
		"action": "resolved",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"thread": {"node_id": "PRRT_unknown"}
	}`))
	if err != nil || res != "ok" {
		t.Fatalf("unknown thread = (%q, %v), want (ok, nil)", res, err)
	}
	if _, ok := hq.pending["rustatian/krakozhia"]; !ok {
		t.Fatalf("expected missing thread to enqueue hydration, got %v", maps.Keys(hq.pending))
	}
}

func TestEventProcessorCheckRunsAndStatusesOutOfOrder(t *testing.T) {
	st := newFakeEventStore()
	bus := eventbus.New()
	t.Cleanup(bus.Close)
	sub := bus.Subscribe()
	t.Cleanup(sub.Close)
	proc := newTestEventProcessor(t, st, bus, nil, "rustatian", "")

	// Check run arrives BEFORE pull_request.opened.
	crPayload := `{
		"action": "completed",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"check_run": {
			"id": 9001, "name": "build", "head_sha": "deadbeef",
			"status": "completed", "conclusion": "success",
			"app": {"name": "GitHub Actions"},
			"details_url": "https://github.com/rustatian/krakozhia/runs/9001",
			"output": {"summary": "All green"}
		}
	}`
	if res, _, err := proc.Process(t.Context(), "check_run", "cr-1", []byte(crPayload)); err != nil || res != "ok" {
		t.Fatalf("check_run = (%q, %v), want (ok, nil)", res, err)
	}
	if _, ok := st.checkRuns["rustatian/krakozhia#check_run:9001"]; !ok {
		t.Fatalf("check_run missing expected ID, got keys %v", slices.Sorted(maps.Keys(st.checkRuns)))
	}

	// Commit status arrives BEFORE pull_request.opened.
	statusPayload := `{
		"sha": "deadbeef",
		"context": "ci/lint",
		"state": "failure",
		"description": "lint failed",
		"target_url": "https://ci.example/lint",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}}
	}`
	if res, _, err := proc.Process(t.Context(), "status", "st-1", []byte(statusPayload)); err != nil || res != "ok" {
		t.Fatalf("status = (%q, %v), want (ok, nil)", res, err)
	}
	wantStatusID := "rustatian/krakozhia#status:deadbeef:ci/lint"
	if _, ok := st.checkRuns[wantStatusID]; !ok {
		t.Fatalf("status missing expected ID %q, got keys %v", wantStatusID, slices.Sorted(maps.Keys(st.checkRuns)))
	}

	evs := collectEvents(sub)
	if len(evs) != 2 {
		t.Fatalf("events len = %d, want 2", len(evs))
	}
	for _, ev := range evs {
		if ev.Action != "checks.updated" || ev.Activity != nil {
			t.Fatalf("event = %+v, want checks.updated with nil Activity", ev)
		}
	}

	// Now PR arrives and rolls up the existing check run and status.
	prPayload := `{
		"action": "opened",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"pull_request": {
			"number": 15, "state": "open", "title": "Late PR", "body": "Arrives after checks",
			"head": {"ref": "feat/late", "sha": "deadbeef"}
		}
	}`
	if res, _, err := proc.Process(t.Context(), "pull_request", "pr-late", []byte(prPayload)); err != nil || res != "ok" {
		t.Fatalf("pull_request = (%q, %v), want (ok, nil)", res, err)
	}
	pr := st.items["rustatian/krakozhia#pr:15"]
	if pr.ChecksState != "failure" || pr.ChecksPassed != 1 || pr.ChecksFailed != 1 || pr.ChecksPending != 0 {
		t.Fatalf("rollup = (%q, %d, %d, %d), want (failure, 1, 1, 0)",
			pr.ChecksState, pr.ChecksPassed, pr.ChecksFailed, pr.ChecksPending)
	}

	// Check run arrives for a future head_sha, then pull_request.synchronize picks it up.
	_ = collectEvents(sub)
	nextCR := `{
		"action": "completed",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"check_run": {
			"id": 9002, "name": "unit", "head_sha": "sha-next",
			"status": "completed", "conclusion": "success"
		}
	}`
	if res, _, err := proc.Process(t.Context(), "check_run", "cr-next", []byte(nextCR)); err != nil || res != "ok" {
		t.Fatalf("check_run next = (%q, %v), want (ok, nil)", res, err)
	}
	evs = collectEvents(sub)
	if len(evs) != 1 || evs[0].Action != "checks.updated" || evs[0].TargetID != "rustatian/krakozhia#sha-next" || evs[0].Activity != nil {
		t.Fatalf("pre-sync check event = %+v, want checks.updated targeting sha-next without Activity", evs)
	}
	syncPR := `{
		"action": "synchronize",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"pull_request": {
			"number": 15, "state": "open", "title": "Late PR", "body": "Arrives after checks",
			"head": {"ref": "feat/late", "sha": "sha-next"}
		}
	}`
	if res, _, err := proc.Process(t.Context(), "pull_request", "pr-sync", []byte(syncPR)); err != nil || res != "ok" {
		t.Fatalf("pull_request.synchronize = (%q, %v), want (ok, nil)", res, err)
	}
	pr = st.items["rustatian/krakozhia#pr:15"]
	if pr.ChecksState != "success" || pr.ChecksPassed != 1 || pr.ChecksFailed != 0 || pr.ChecksPending != 0 {
		t.Fatalf("post-sync rollup = (%q, %d, %d, %d), want (success, 1, 0, 0)",
			pr.ChecksState, pr.ChecksPassed, pr.ChecksFailed, pr.ChecksPending)
	}

	// Check run arriving after PR exists emits checks.updated targeted at the PR ID without Activity.
	_ = collectEvents(sub)
	afterCR := `{
		"action": "completed",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"check_run": {
			"id": 9003, "name": "lint", "head_sha": "sha-next",
			"status": "completed", "conclusion": "failure"
		}
	}`
	if res, _, err := proc.Process(t.Context(), "check_run", "cr-after", []byte(afterCR)); err != nil || res != "ok" {
		t.Fatalf("check_run after = (%q, %v), want (ok, nil)", res, err)
	}
	evs = collectEvents(sub)
	if len(evs) != 1 || evs[0].Action != "checks.updated" || evs[0].TargetID != "rustatian/krakozhia#pr:15" || evs[0].Activity != nil {
		t.Fatalf("post-PR check event = %+v, want checks.updated targeting pr:15 without Activity", evs)
	}
}

func TestEventProcessorRedactsSecretsAndNoReEmbed(t *testing.T) {
	st := newFakeEventStore()
	proc := newTestEventProcessor(t, st, nil, nil, "rustatian", "")

	fakeToken := "ghp_1234567890abcdefghij1234567890"
	fakePEM := "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAtest\n-----END RSA PRIVATE KEY-----"
	// Place the token across the 6000-rune boundary so redaction must precede truncation.
	longBody := strings.Repeat("a", maxItemBodyRunes-11) + " " + fakeToken

	// PR with secrets and body exceeding maxItemBodyRunes.
	prPayload := fmt.Sprintf(`{
		"action": "opened",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"pull_request": {
			"number": 88, "state": "open",
			"title": "Secret %s",
			"body": %q,
			"head": {"ref": "sec", "sha": "secsha"}
		}
	}`, fakeToken, longBody)
	if _, _, err := proc.Process(t.Context(), "pull_request", "sec-pr", []byte(prPayload)); err != nil {
		t.Fatalf("pr Process: %v", err)
	}
	pr := st.items["rustatian/krakozhia#pr:88"]
	if strings.Contains(pr.Title, fakeToken) || strings.Contains(pr.Body, "ghp_") || !strings.Contains(pr.Body, "[REDACTED:") {
		t.Fatalf("PR leaked raw or boundary token: title=%q tail=%q", pr.Title, pr.Body[max(0, len(pr.Body)-40):])
	}
	if len([]rune(pr.Body)) > maxItemBodyRunes {
		t.Fatalf("PR body rune len = %d, want <= %d", len([]rune(pr.Body)), maxItemBodyRunes)
	}

	// Issue, issue delete, discussion, and discussion delete must all pass preserveGraphQLFields=true.
	for _, tc := range []struct {
		event   string
		payload string
	}{
		{
			event:   "issues",
			payload: `{"action":"opened","repository":{"full_name":"rustatian/krakozhia","name":"krakozhia"},"issue":{"number":1,"state":"open","title":"I1"}}`,
		},
		{
			event:   "issues",
			payload: `{"action":"deleted","repository":{"full_name":"rustatian/krakozhia","name":"krakozhia"},"issue":{"number":1,"state":"open","title":"I1"}}`,
		},
		{
			event:   "discussion",
			payload: `{"action":"created","repository":{"full_name":"rustatian/krakozhia","name":"krakozhia"},"discussion":{"number":2,"state":"open","title":"D2"}}`,
		},
		{
			event:   "discussion",
			payload: `{"action":"deleted","repository":{"full_name":"rustatian/krakozhia","name":"krakozhia"},"discussion":{"number":2,"state":"open","title":"D2"}}`,
		},
	} {
		if _, _, err := proc.Process(t.Context(), tc.event, "preserve-"+tc.event, []byte(tc.payload)); err != nil {
			t.Fatalf("%s Process: %v", tc.event, err)
		}
	}
	if len(st.preserveFlags) != 5 || slices.Contains(st.preserveFlags, false) {
		t.Fatalf("preserveFlags = %v, want 5x true", st.preserveFlags)
	}

	// Inline review comment with PEM block and token in diff_hunk.
	rcPayload := fmt.Sprintf(`{
		"action": "created",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"pull_request": {"number": 88, "title": "Secret", "state": "open"},
		"comment": {
			"id": 701,
			"body": %q,
			"diff_hunk": %q,
			"path": "secret.pem", "line": 1, "side": "RIGHT"
		}
	}`, fakePEM, "+ token="+fakeToken+"\n"+fakePEM)
	if _, _, err := proc.Process(t.Context(), "pull_request_review_comment", "sec-rc", []byte(rcPayload)); err != nil {
		t.Fatalf("review_comment Process: %v", err)
	}
	rc := st.comments["rustatian/krakozhia#review_inline:701"]
	if strings.Contains(rc.Body, "BEGIN RSA PRIVATE KEY") || !strings.Contains(rc.Body, "[REDACTED:private-key]") {
		t.Fatalf("comment body not redacted: %q", rc.Body)
	}
	if strings.Contains(rc.DiffHunk, fakeToken) || strings.Contains(rc.DiffHunk, "BEGIN RSA PRIVATE KEY") {
		t.Fatalf("diff_hunk leaked secret: %q", rc.DiffHunk)
	}

	// Check run with secrets and summary exceeding 2000 runes.
	longSummary := fakePEM + " " + fakeToken + " " + strings.Repeat("x", 2200)
	crPayload := fmt.Sprintf(`{
		"action": "completed",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"check_run": {
			"id": 702, "name": "scan", "head_sha": "secsha",
			"status": "completed", "conclusion": "failure",
			"output": {"summary": %q}
		}
	}`, longSummary)
	if _, _, err := proc.Process(t.Context(), "check_run", "sec-cr", []byte(crPayload)); err != nil {
		t.Fatalf("check_run Process: %v", err)
	}
	cr := st.checkRuns["rustatian/krakozhia#check_run:702"]
	if strings.Contains(cr.Summary, fakeToken) || strings.Contains(cr.Summary, "BEGIN RSA PRIVATE KEY") {
		t.Fatalf("check summary leaked secret: %q", cr.Summary)
	}
	if len([]rune(cr.Summary)) > 2000 {
		t.Fatalf("check summary rune len = %d, want <= 2000", len([]rune(cr.Summary)))
	}

	// Commit status description with token crossing the 2000-rune boundary.
	statusDesc := strings.Repeat("s", 1989) + " " + fakeToken
	statusPayload := fmt.Sprintf(`{
		"sha": "secsha",
		"context": "ci/sec",
		"state": "failure",
		"description": %q,
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}}
	}`, statusDesc)
	if _, _, err := proc.Process(t.Context(), "status", "sec-st", []byte(statusPayload)); err != nil {
		t.Fatalf("status Process: %v", err)
	}
	stRun := st.checkRuns["rustatian/krakozhia#status:secsha:ci/sec"]
	if strings.Contains(stRun.Summary, "ghp_") || !strings.Contains(stRun.Summary, "[REDACTED:") || len([]rune(stRun.Summary)) > 2000 {
		t.Fatalf("status summary not redacted/truncated safely: len=%d tail=%q",
			len([]rune(stRun.Summary)), stRun.Summary[max(0, len(stRun.Summary)-40):])
	}
}

func TestEventProcessorInstallationAndHydrationCoalescing(t *testing.T) {
	st := newFakeEventStore()
	var calls atomic.Int32
	var synced []string
	var syncMu sync.Mutex
	doneCh := make(chan struct{}, 1)

	hq := NewHydrationQueue(func(_ context.Context, repo string) error {
		calls.Add(1)
		syncMu.Lock()
		synced = append(synced, repo)
		syncMu.Unlock()
		select {
		case doneCh <- struct{}{}:
		default:
		}
		return nil
	}, nil)

	proc := newTestEventProcessor(t, st, nil, hq, "rustatian", "rustatian/krakozhia")

	// Seed an item so we can verify installation.deleted preserves items.
	st.repos["rustatian/krakozhia"] = store.GitHubRepo{FullName: "rustatian/krakozhia", Owner: "rustatian", Name: "krakozhia", Project: "krakozhia"}
	st.items["rustatian/krakozhia#issue:1"] = store.GitHubItem{ID: "rustatian/krakozhia#issue:1", RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "issue", Number: 1, State: "open", Title: "Keep me"}

	// installation_repositories.added enqueues allowlisted repo once and ignores non-allowlisted repos.
	addPayload := `{
		"action": "added",
		"installation": {"id": 55, "account": {"login": "rustatian", "type": "User"}},
		"repositories_added": [
			{"full_name": "rustatian/krakozhia"},
			{"full_name": "rustatian/krakozhia"},
			{"full_name": "rustatian/other-repo"},
			{"full_name": "evil/repo"}
		]
	}`
	if res, _, err := proc.Process(t.Context(), "installation_repositories", "inst-add", []byte(addPayload)); err != nil || res != "ok" {
		t.Fatalf("installation_repositories.added = (%q, %v), want (ok, nil)", res, err)
	}
	if len(hq.pending) != 1 {
		t.Fatalf("pending len = %d, want 1 (%v)", len(hq.pending), hq.pending)
	}
	if _, ok := hq.pending["rustatian/krakozhia"]; !ok {
		t.Fatalf("expected rustatian/krakozhia in pending: %v", hq.pending)
	}

	// installation.deleted marks removed without deleting items.
	delPayload := `{
		"action": "deleted",
		"installation": {"id": 55, "account": {"login": "rustatian", "type": "User"}}
	}`
	if res, _, err := proc.Process(t.Context(), "installation", "inst-del", []byte(delPayload)); err != nil || res != "ok" {
		t.Fatalf("installation.deleted = (%q, %v), want (ok, nil)", res, err)
	}
	if len(st.removedCalls) != 1 || st.removedCalls[0].id != 55 || st.removedCalls[0].removedAt == nil {
		t.Fatalf("removedCalls = %+v, want single removal for id 55", st.removedCalls)
	}
	if _, ok := st.items["rustatian/krakozhia#issue:1"]; !ok {
		t.Fatal("installation.deleted must not delete items")
	}

	// Coalesce 5 identical enqueues into 1 syncFn call.
	for range 5 {
		hq.Enqueue("rustatian/krakozhia")
	}
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	var wg sync.WaitGroup
	wg.Go(func() {
		hq.Run(ctx)
	})

	select {
	case <-doneCh:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for hydration sync")
	}
	// Give worker a moment to confirm no duplicate sync fires.
	time.Sleep(50 * time.Millisecond)
	cancel()
	wg.Wait()

	if got := calls.Load(); got != 1 {
		t.Fatalf("syncFn calls = %d, want 1 (synced=%v)", got, synced)
	}
}

func TestEventProcessorPartialRepoEventsAndRemainingHandlers(t *testing.T) {
	st := newFakeEventStore()
	st.repos["rustatian/krakozhia"] = store.GitHubRepo{
		FullName:        "rustatian/krakozhia",
		Owner:           "rustatian",
		Name:            "krakozhia",
		Project:         "krakozhia",
		Description:     "Original desc",
		Topics:          []string{"go", "gpui"},
		StargazersCount: 42,
		ForksCount:      5,
		HasDiscussions:  true,
	}
	bus := eventbus.New()
	t.Cleanup(bus.Close)
	sub := bus.Subscribe()
	t.Cleanup(sub.Close)
	hq := NewHydrationQueue(func(context.Context, string) error { return nil }, nil)
	proc := newTestEventProcessor(t, st, bus, hq, "rustatian", "")

	// push with integer Unix pushed_at preserves existing topics and metadata.
	pushPayload := `{
		"ref": "refs/heads/main",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}, "pushed_at": 1766404800}
	}`
	if res, _, err := proc.Process(t.Context(), "push", "push-1", []byte(pushPayload)); err != nil || res != "ok" {
		t.Fatalf("push = (%q, %v), want (ok, nil)", res, err)
	}
	repo := st.repos["rustatian/krakozhia"]
	if !slices.Equal(repo.Topics, []string{"go", "gpui"}) || repo.Description != "Original desc" || repo.StargazersCount != 42 {
		t.Fatalf("push overwrote repo metadata: %+v", repo)
	}
	if repo.PushedAt == nil || repo.PushedAt.Unix() != 1766404800 {
		t.Fatalf("pushed_at = %v, want unix 1766404800", repo.PushedAt)
	}

	// release.published updates latest_release_tag while keeping existing topics.
	relPayload := `{
		"action": "published",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"release": {"tag_name": "v1.2.3", "published_at": "2026-12-22T12:00:00Z", "draft": false}
	}`
	if res, _, err := proc.Process(t.Context(), "release", "rel-1", []byte(relPayload)); err != nil || res != "ok" {
		t.Fatalf("release = (%q, %v), want (ok, nil)", res, err)
	}
	if st.repos["rustatian/krakozhia"].LatestReleaseTag != "v1.2.3" || !slices.Equal(st.repos["rustatian/krakozhia"].Topics, []string{"go", "gpui"}) {
		t.Fatalf("release repo = %+v", st.repos["rustatian/krakozhia"])
	}

	// prereleased action and prerelease=true releases are ignored.
	for _, tc := range []struct {
		name    string
		payload string
	}{
		{
			name:    "prereleased action",
			payload: `{"action":"prereleased","repository":{"full_name":"rustatian/krakozhia","name":"krakozhia"},"release":{"tag_name":"v1.2.4-rc1","draft":false,"prerelease":true}}`,
		},
		{
			name:    "published prerelease",
			payload: `{"action":"published","repository":{"full_name":"rustatian/krakozhia","name":"krakozhia"},"release":{"tag_name":"v1.2.4-rc2","draft":false,"prerelease":true}}`,
		},
	} {
		if res, _, err := proc.Process(t.Context(), "release", "rel-"+tc.name, []byte(tc.payload)); err != nil || res != "ignored" {
			t.Fatalf("%s = (%q, %v), want (ignored, nil)", tc.name, res, err)
		}
	}
	if st.repos["rustatian/krakozhia"].LatestReleaseTag != "v1.2.3" {
		t.Fatalf("prerelease overwrote latest_release_tag: %q", st.repos["rustatian/krakozhia"].LatestReleaseTag)
	}

	// milestone created truncates description to 2000 runes and redacts secret.
	msPayload := fmt.Sprintf(`{
		"action": "created",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"milestone": {"number": 1, "title": "v1.3", "description": %q, "state": "open", "open_issues": 3, "closed_issues": 1}
	}`, "ghp_1234567890abcdefghij1234567890 "+strings.Repeat("m", 2100))
	if res, _, err := proc.Process(t.Context(), "milestone", "ms-1", []byte(msPayload)); err != nil || res != "ok" {
		t.Fatalf("milestone = (%q, %v), want (ok, nil)", res, err)
	}
	ms := st.milestones["rustatian/krakozhia"]
	if len(ms) != 1 || len([]rune(ms[0].Description)) > 2000 || strings.Contains(ms[0].Description, "ghp_") {
		t.Fatalf("milestone = %+v", ms)
	}

	// discussion created, category_changed, and deleted (propagating AffectsProjects).
	_ = collectEvents(sub)
	discPayload := `{
		"action": "created",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"discussion": {"number": 12, "state": "open", "title": "RFC", "body": "Proposal", "category": {"name": "Ideas"}}
	}`
	if res, _, err := proc.Process(t.Context(), "discussion", "disc-1", []byte(discPayload)); err != nil || res != "ok" {
		t.Fatalf("discussion = (%q, %v), want (ok, nil)", res, err)
	}
	if st.items["rustatian/krakozhia#discussion:12"].IssueType != "Ideas" {
		t.Fatalf("discussion item = %+v", st.items["rustatian/krakozhia#discussion:12"])
	}
	discCat := `{
		"action": "category_changed",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"discussion": {"number": 12, "state": "open", "title": "RFC", "body": "Proposal", "category": {"name": "Q&A"}}
	}`
	if res, _, err := proc.Process(t.Context(), "discussion", "disc-cat", []byte(discCat)); err != nil || res != "ok" {
		t.Fatalf("discussion.category_changed = (%q, %v), want (ok, nil)", res, err)
	}
	if st.items["rustatian/krakozhia#discussion:12"].IssueType != "Q&A" {
		t.Fatalf("discussion category after category_changed = %q, want Q&A", st.items["rustatian/krakozhia#discussion:12"].IssueType)
	}
	_ = collectEvents(sub)
	discDel := `{
		"action": "deleted",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"discussion": {"number": 12, "state": "open", "title": "RFC"}
	}`
	if res, _, err := proc.Process(t.Context(), "discussion", "disc-del", []byte(discDel)); err != nil || res != "ok" {
		t.Fatalf("discussion.deleted = (%q, %v), want (ok, nil)", res, err)
	}
	if st.items["rustatian/krakozhia#discussion:12"].State != "closed" {
		t.Fatalf("deleted discussion state = %q, want closed", st.items["rustatian/krakozhia#discussion:12"].State)
	}
	delEvs := collectEvents(sub)
	if len(delEvs) != 1 || delEvs[0].Action != "item.deleted" || !delEvs[0].AffectsProjects {
		t.Fatalf("discussion.deleted events = %+v, want single item.deleted with AffectsProjects=true", delEvs)
	}

	// check_suite emits checks.updated without Activity and does not insert synthetic check_run.
	_ = collectEvents(sub)
	csPayload := `{
		"action": "completed",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"check_suite": {"id": 500, "head_sha": "abc123", "status": "completed", "conclusion": "success"}
	}`
	if res, _, err := proc.Process(t.Context(), "check_suite", "cs-1", []byte(csPayload)); err != nil || res != "ok" {
		t.Fatalf("check_suite = (%q, %v), want (ok, nil)", res, err)
	}
	if len(st.checkRuns) != 0 {
		t.Fatalf("check_suite must not insert synthetic check_runs, got %d", len(st.checkRuns))
	}
	evs := collectEvents(sub)
	if len(evs) != 1 || evs[0].Action != "checks.updated" || evs[0].Activity != nil {
		t.Fatalf("check_suite events = %+v, want checks.updated without Activity", evs)
	}

	// Out-of-order issue_comment on missing parent PR upserts parent and enqueues hydration.
	commentPayload := `{
		"action": "created",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "owner": {"login": "rustatian"}},
		"issue": {"number": 77, "title": "Out of order PR", "state": "open", "pull_request": {}},
		"comment": {"id": 888, "body": "Early comment", "user": {"login": "eve"}}
	}`
	if res, _, err := proc.Process(t.Context(), "issue_comment", "ic-ooo", []byte(commentPayload)); err != nil || res != "ok" {
		t.Fatalf("out-of-order issue_comment = (%q, %v), want (ok, nil)", res, err)
	}
	if _, ok := st.items["rustatian/krakozhia#pr:77"]; !ok {
		t.Fatal("expected parent PR to be upserted from payload")
	}
	if _, ok := st.comments["rustatian/krakozhia#issue:888"]; !ok {
		t.Fatal("expected early comment to be stored")
	}
	if _, ok := hq.pending["rustatian/krakozhia"]; !ok {
		t.Fatal("expected out-of-order comment to enqueue repo hydration")
	}

	// Repository archived/unarchived updates is_archived and enqueues hydration on unarchived.
	clear(hq.pending)
	archPayload := `{
		"action": "archived",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "archived": true}
	}`
	if res, _, err := proc.Process(t.Context(), "repository", "repo-arch", []byte(archPayload)); err != nil || res != "ok" {
		t.Fatalf("repository.archived = (%q, %v), want (ok, nil)", res, err)
	}
	if !st.repos["rustatian/krakozhia"].IsArchived {
		t.Fatal("expected repository.archived to set is_archived=true")
	}

	// installation_repositories.removed clears matching installation_id.
	var instID int64 = 99
	r := st.repos["rustatian/krakozhia"]
	r.InstallationID = &instID
	st.repos["rustatian/krakozhia"] = r
	remPayload := `{
		"action": "removed",
		"installation": {"id": 99, "account": {"login": "rustatian", "type": "User"}},
		"repositories_removed": [{"full_name": "rustatian/krakozhia"}]
	}`
	if res, _, err := proc.Process(t.Context(), "installation_repositories", "inst-rem", []byte(remPayload)); err != nil || res != "ok" {
		t.Fatalf("installation_repositories.removed = (%q, %v), want (ok, nil)", res, err)
	}
	if st.repos["rustatian/krakozhia"].InstallationID != nil {
		t.Fatalf("expected installation_id cleared, got %v", st.repos["rustatian/krakozhia"].InstallationID)
	}

	// Non-allowlisted repo is ignored without writes.
	if res, _, err := proc.Process(t.Context(), "pull_request", "denied-pr", []byte(`{
		"action": "opened",
		"repository": {"full_name": "evil/repo", "name": "repo"},
		"pull_request": {"number": 1, "state": "open", "title": "Nope"}
	}`)); err != nil || res != "ignored" {
		t.Fatalf("denied pull_request = (%q, %v), want (ignored, nil)", res, err)
	}

	// issue_comment for missing parent with empty title returns ignored and enqueues hydration.
	clear(hq.pending)
	if res, _, err := proc.Process(t.Context(), "issue_comment", "ic-notitle", []byte(`{
		"action": "created",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia"},
		"issue": {"number": 404, "state": "open"},
		"comment": {"id": 999, "body": "Orphan"}
	}`)); err != nil || res != "ignored" {
		t.Fatalf("no-title issue_comment = (%q, %v), want (ignored, nil)", res, err)
	}
	if _, ok := hq.pending["rustatian/krakozhia"]; !ok {
		t.Fatal("expected orphan comment to enqueue hydration")
	}

	// Out-of-order pull_request referencing an unknown installation_id succeeds with NULL installation_id and enqueues hydration.
	clear(hq.pending)
	oooPR := `{
		"action": "opened",
		"installation": {"id": 55},
		"repository": {"full_name": "rustatian/new-repo", "name": "new-repo", "description": "desc", "private": false, "topics": [], "stargazers_count": 0},
		"pull_request": {"number": 1, "state": "open", "title": "Before installation.created"}
	}`
	if res, _, err := proc.Process(t.Context(), "pull_request", "pr-ooo-inst", []byte(oooPR)); err != nil || res != "ok" {
		t.Fatalf("out-of-order installation pull_request = (%q, %v), want (ok, nil)", res, err)
	}
	if st.repos["rustatian/new-repo"].InstallationID != nil {
		t.Fatalf("InstallationID = %v, want nil before installation.created", st.repos["rustatian/new-repo"].InstallationID)
	}
	if _, ok := hq.pending["rustatian/new-repo"]; !ok {
		t.Fatal("expected unknown installation_id to enqueue repo hydration")
	}

	// installation created, suspend, and unsuspend lifecycle.
	clear(hq.pending)
	if res, _, err := proc.Process(t.Context(), "installation", "inst-create", []byte(`{
		"action": "created",
		"installation": {"id": 77, "account": {"login": "rustatian", "type": "User"}},
		"repositories": [{"full_name": "rustatian/krakozhia"}, {"full_name": "evil/repo"}]
	}`)); err != nil || res != "ok" {
		t.Fatalf("installation.created = (%q, %v), want (ok, nil)", res, err)
	}
	if _, ok := st.installations[77]; !ok {
		t.Fatal("expected installation 77 stored")
	}
	if _, ok := hq.pending["rustatian/krakozhia"]; !ok || len(hq.pending) != 1 {
		t.Fatalf("pending after installation.created = %v, want only rustatian/krakozhia", hq.pending)
	}
	if res, _, err := proc.Process(t.Context(), "installation", "inst-susp", []byte(`{
		"action": "suspend",
		"installation": {"id": 77, "account": {"login": "rustatian", "type": "User"}, "suspended_at": "2026-12-22T12:00:00Z"}
	}`)); err != nil || res != "ok" {
		t.Fatalf("installation.suspend = (%q, %v), want (ok, nil)", res, err)
	}
	if st.installations[77].SuspendedAt == nil {
		t.Fatal("expected suspended_at set")
	}
	if res, _, err := proc.Process(t.Context(), "installation", "inst-unsusp", []byte(`{
		"action": "unsuspend",
		"installation": {"id": 77, "account": {"login": "rustatian", "type": "User"}}
	}`)); err != nil || res != "ok" {
		t.Fatalf("installation.unsuspend = (%q, %v), want (ok, nil)", res, err)
	}
	if st.installations[77].SuspendedAt != nil {
		t.Fatalf("expected suspended_at cleared on unsuspend, got %v", st.installations[77].SuspendedAt)
	}

	// repository created and unarchived enqueue hydration.
	for _, action := range []string{"created", "unarchived"} {
		clear(hq.pending)
		payload := fmt.Sprintf(`{"action": %q, "repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia", "archived": false}}`, action)
		if res, _, err := proc.Process(t.Context(), "repository", "repo-"+action, []byte(payload)); err != nil || res != "ok" {
			t.Fatalf("repository.%s = (%q, %v), want (ok, nil)", action, res, err)
		}
		if _, ok := hq.pending["rustatian/krakozhia"]; !ok {
			t.Fatalf("expected repository.%s to enqueue hydration", action)
		}
	}

	// milestone closed and deleted preserve sibling milestones.
	if res, _, err := proc.Process(t.Context(), "milestone", "ms-2", []byte(`{
		"action": "created",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia"},
		"milestone": {"number": 2, "title": "v1.4", "state": "open"}
	}`)); err != nil || res != "ok" {
		t.Fatalf("milestone.created #2 = (%q, %v), want (ok, nil)", res, err)
	}
	if res, _, err := proc.Process(t.Context(), "milestone", "ms-1-close", []byte(`{
		"action": "closed",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia"},
		"milestone": {"number": 1, "title": "v1.3", "state": "open"}
	}`)); err != nil || res != "ok" {
		t.Fatalf("milestone.closed #1 = (%q, %v), want (ok, nil)", res, err)
	}
	if res, _, err := proc.Process(t.Context(), "milestone", "ms-2-del", []byte(`{
		"action": "deleted",
		"repository": {"full_name": "rustatian/krakozhia", "name": "krakozhia"},
		"milestone": {"number": 2, "title": "v1.4"}
	}`)); err != nil || res != "ok" {
		t.Fatalf("milestone.deleted #2 = (%q, %v), want (ok, nil)", res, err)
	}
	ms = st.milestones["rustatian/krakozhia"]
	if len(ms) != 1 || ms[0].Number != 1 || ms[0].State != "closed" {
		t.Fatalf("milestones after close/delete = %+v, want single closed #1", ms)
	}

	// Invalid JSON returns an error; unknown event returns ignored.
	if _, _, err := proc.Process(t.Context(), "pull_request", "bad-json", []byte(`{invalid`)); err == nil {
		t.Fatal("expected error for invalid JSON")
	}
	if res, repo, err := proc.Process(t.Context(), "star", "unknown-ev", []byte(`{}`)); err != nil || res != "ignored" || repo != "" {
		t.Fatalf("unknown event = (%q, %q, %v), want (ignored, \"\", nil)", res, repo, err)
	}
}

func TestHydrationQueueSafetyBoundsAndErrorRecovery(t *testing.T) {
	// Nil receiver must be safe.
	var nilQ *HydrationQueue
	nilQ.Enqueue("rustatian/krakozhia")
	nilQ.Run(t.Context())

	// Bounded queue caps pending entries at maxHydrationQueueSize.
	bounded := NewHydrationQueue(func(context.Context, string) error { return nil }, nil)
	for i := range maxHydrationQueueSize + 5 {
		bounded.Enqueue(fmt.Sprintf("rustatian/repo-%d", i))
	}
	if len(bounded.pending) != maxHydrationQueueSize {
		t.Fatalf("bounded pending len = %d, want %d", len(bounded.pending), maxHydrationQueueSize)
	}

	// Error from syncFn does not stop subsequent repositories from syncing.
	var seenMu sync.Mutex
	seen := map[string]int{}
	doneCh := make(chan struct{}, 1)
	recovery := NewHydrationQueue(func(_ context.Context, repo string) error {
		seenMu.Lock()
		seen[repo]++
		total := len(seen)
		seenMu.Unlock()
		if total == 2 {
			select {
			case doneCh <- struct{}{}:
			default:
			}
		}
		if repo == "rustatian/fail-repo" {
			return errors.New("boom")
		}
		return nil
	}, nil)
	recovery.Enqueue("rustatian/fail-repo")
	recovery.Enqueue("rustatian/ok-repo")

	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	var wg sync.WaitGroup
	wg.Go(func() { recovery.Run(ctx) })

	select {
	case <-doneCh:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for hydration recovery")
	}
	cancel()
	wg.Wait()

	if seen["rustatian/fail-repo"] != 1 || seen["rustatian/ok-repo"] != 1 {
		t.Fatalf("seen = %v, want both repos synced once", seen)
	}
}

func TestHandleInstallationTriggersCoalescedReconcileAll(t *testing.T) {
	t.Parallel()

	allowlist, err := ParseAllowlist("rapira-rs,rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	st := newFakeEventStore()
	reconcileCalls := 0
	reconcileDone := make(chan struct{}, 2)
	hq := NewHydrationQueue(func(context.Context, string) error {
		t.Error("unexpected single-repo syncFn call during full reconcile")
		return nil
	}, nil)
	hq.SetReconcileFunc(func(context.Context) error {
		reconcileCalls++
		select {
		case reconcileDone <- struct{}{}:
		default:
		}
		return nil
	})

	proc := NewEventProcessor(EventProcessorConfig{
		Store:          st,
		Allowlist:      allowlist,
		HydrationQueue: hq,
		Now:            func() time.Time { return time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC) },
	})

	// Seed a pending single-repo entry; full reconcile clears redundant single-repo work.
	hq.Enqueue("rustatian/krakozhia")

	// installation.created with repository_selection="all" and partial repositories triggers full reconcile.
	if res, _, err := proc.Process(t.Context(), "installation", "inst-all-1", []byte(`{
		"action": "created",
		"installation": {"id": 88, "repository_selection": "all", "account": {"login": "rapira-rs", "type": "Organization"}},
		"repositories": [{"full_name": "rapira-rs/rapira"}]
	}`)); err != nil || res != "ok" {
		t.Fatalf("installation.created(all) = (%q, %v), want (ok, nil)", res, err)
	}
	if !hq.pendingReconcile {
		t.Fatal("expected pendingReconcile=true for repository_selection=all")
	}

	// Second full-reconcile trigger (unsuspend with empty repositories) coalesces cleanly.
	if res, _, err := proc.Process(t.Context(), "installation", "inst-unsusp-empty", []byte(`{
		"action": "unsuspend",
		"installation": {"id": 88, "repository_selection": "selected", "account": {"login": "rapira-rs", "type": "Organization"}}
	}`)); err != nil || res != "ok" {
		t.Fatalf("installation.unsuspend(empty) = (%q, %v), want (ok, nil)", res, err)
	}

	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	var wg sync.WaitGroup
	wg.Go(func() { hq.Run(ctx) })

	select {
	case <-reconcileDone:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for coalesced reconcile")
	}
	cancel()
	wg.Wait()

	if reconcileCalls != 1 {
		t.Fatalf("reconcileCalls = %d, want 1 coalesced sweep", reconcileCalls)
	}
	if len(hq.pending) != 0 {
		t.Fatalf("expected pending cleared by full reconcile, got %v", hq.pending)
	}

	// installation.created with repository_selection="selected" and explicit repositories keeps single-repo enqueue.
	if res, _, err := proc.Process(t.Context(), "installation", "inst-sel-1", []byte(`{
		"action": "created",
		"installation": {"id": 89, "repository_selection": "selected", "account": {"login": "rustatian", "type": "User"}},
		"repositories": [{"full_name": "rustatian/krakozhia"}]
	}`)); err != nil || res != "ok" {
		t.Fatalf("installation.created(selected) = (%q, %v), want (ok, nil)", res, err)
	}
	if hq.pendingReconcile {
		t.Fatal("did not expect pendingReconcile=true for selected installation with repositories")
	}
	if _, ok := hq.pending["rustatian/krakozhia"]; !ok || len(hq.pending) != 1 {
		t.Fatalf("pending = %v, want only rustatian/krakozhia", hq.pending)
	}
}
