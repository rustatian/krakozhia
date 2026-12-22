package githubsync_test

import (
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/store"
)

type fakeTokenProvider struct {
	mu                 sync.Mutex
	installations      []githubsync.AppInstallation
	reposByInstall     map[int64][]githubsync.AppRepo
	tokensByInstall    map[int64]string
	tokenCalls         []int64
	tokenForOwnerCalls int
	listReposCalls     []int64
	listInstallErr     error
	tokenErrByInstall  map[int64]error
}

func (p *fakeTokenProvider) ListInstallations(context.Context) ([]githubsync.AppInstallation, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.listInstallErr != nil {
		return nil, p.listInstallErr
	}
	return slices.Clone(p.installations), nil
}

func (p *fakeTokenProvider) ListInstallationRepos(_ context.Context, installationID int64) ([]githubsync.AppRepo, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.listReposCalls = append(p.listReposCalls, installationID)
	if err, ok := p.tokenErrByInstall[installationID]; ok && err != nil {
		return nil, err
	}
	return slices.Clone(p.reposByInstall[installationID]), nil
}

func (p *fakeTokenProvider) TokenForInstallation(_ context.Context, installationID int64) (string, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.tokenCalls = append(p.tokenCalls, installationID)
	if err, ok := p.tokenErrByInstall[installationID]; ok && err != nil {
		return "", err
	}
	tok, ok := p.tokensByInstall[installationID]
	if !ok {
		return "", errors.New("unexpected installation token request")
	}
	return tok, nil
}

func (p *fakeTokenProvider) TokenForOwner(_ context.Context, owner string) (string, int64, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.tokenForOwnerCalls++
	for _, inst := range p.installations {
		if strings.EqualFold(inst.AccountLogin, owner) {
			p.tokenCalls = append(p.tokenCalls, inst.ID)
			return p.tokensByInstall[inst.ID], inst.ID, nil
		}
	}
	return "", 0, errors.New("installation not found")
}

type pruneCall struct {
	deliveryBefore time.Time
	checkBefore    time.Time
}

type fakeLiveSyncStore struct {
	*fakeSyncStore
	mu                 sync.Mutex
	chatProjectsCalled bool
	installations      map[int64]store.GitHubInstallation
	liveItems          map[string]store.GitHubItem
	comments           map[string]store.GitHubComment
	checkRuns          map[string]store.GitHubCheckRun
	preserveFlags      []bool
	pruneCalls         []pruneCall
}

func newFakeLiveSyncStore() *fakeLiveSyncStore {
	return &fakeLiveSyncStore{
		fakeSyncStore: newFakeSyncStore(),
		installations: map[int64]store.GitHubInstallation{},
		liveItems:     map[string]store.GitHubItem{},
		comments:      map[string]store.GitHubComment{},
		checkRuns:     map[string]store.GitHubCheckRun{},
	}
}

func (f *fakeLiveSyncStore) ListChatProjects(context.Context) (map[string]bool, error) {
	f.mu.Lock()
	f.chatProjectsCalled = true
	f.mu.Unlock()
	return map[string]bool{}, nil
}

func (f *fakeLiveSyncStore) UpsertGitHubInstallation(_ context.Context, inst store.GitHubInstallation) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.installations[inst.ID] = inst
	return nil
}

func (f *fakeLiveSyncStore) UpsertGitHubRepoLive(_ context.Context, repo store.GitHubRepo) error {
	f.fakeSyncStore.mu.Lock()
	defer f.fakeSyncStore.mu.Unlock()
	if prev, ok := f.repos[repo.FullName]; ok && repo.SyncHash == "" {
		repo.SyncHash = prev.SyncHash
	}
	f.repos[repo.FullName] = repo
	return nil
}

func (f *fakeLiveSyncStore) UpsertGitHubItemFromWebhook(_ context.Context, item store.GitHubItem, preserveGraphQLFields bool) (store.UpsertGitHubItemResult, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.fakeSyncStore.mu.Lock()
	defer f.fakeSyncStore.mu.Unlock()
	f.preserveFlags = append(f.preserveFlags, preserveGraphQLFields)
	prev, exists := f.liveItems[item.ID]
	if item.ContentHash == "" {
		item.ContentHash = store.HashGitHubItem(item)
	}
	f.liveItems[item.ID] = item
	f.items[item.ID] = item
	contentChanged := !exists || prev.ContentHash != item.ContentHash
	return store.UpsertGitHubItemResult{
		Changed:        contentChanged,
		ContentChanged: contentChanged,
		Item:           item,
	}, nil
}

func (f *fakeLiveSyncStore) UpsertGitHubComment(_ context.Context, c store.GitHubComment) (bool, int, string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	prev, exists := f.comments[c.ID]
	if exists && c.ThreadID == "" {
		c.ThreadID = prev.ThreadID
		c.IsResolved = prev.IsResolved
	}
	f.comments[c.ID] = c
	count := 0
	for _, existing := range f.comments {
		if existing.ItemID == c.ItemID {
			count++
		}
	}
	return !exists, count, "", nil
}

func (f *fakeLiveSyncStore) SetReviewThreadResolved(_ context.Context, threadID string, commentIDs []string, resolved bool) (string, int64, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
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
	return itemID, updated, nil
}

func (f *fakeLiveSyncStore) UpsertGitHubCheckRun(_ context.Context, cr store.GitHubCheckRun) ([]string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.checkRuns[cr.ID] = cr
	var affected []string
	for id, it := range f.liveItems {
		if it.RepoFullName == cr.RepoFullName && it.Kind == "pr" && it.HeadSHA == cr.HeadSHA {
			affected = append(affected, id)
		}
	}
	return affected, nil
}

func (f *fakeLiveSyncStore) PruneGitHubLiveData(_ context.Context, deliveryBefore, checkBefore time.Time) (int64, int64, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.pruneCalls = append(f.pruneCalls, pruneCall{
		deliveryBefore: deliveryBefore,
		checkBefore:    checkBefore,
	})
	return 3, 2, nil
}

func TestReconcileAppModeSkipsUnauthorizedInstallationsAndBackfills14Days(t *testing.T) {
	t.Parallel()

	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	fiveDaysAgo := now.Add(-5 * 24 * time.Hour)
	thirtyDaysAgo := now.Add(-30 * 24 * time.Hour)
	releaseAt := now.Add(-48 * time.Hour)

	const (
		unauthInstallID = int64(101)
		allowInstallID  = int64(202)
		repoFull        = "rustatian/krakozhia"
	)

	var (
		mu       sync.Mutex
		restHits []string
	)
	recordREST := func(path string) {
		mu.Lock()
		restHits = append(restHits, path)
		mu.Unlock()
	}

	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if got := r.Header.Get("Authorization"); got != "Bearer inst-202-token" {
			http.Error(w, "unexpected token "+got, http.StatusUnauthorized)
			return
		}
		var req struct {
			Query     string         `json:"query"`
			Variables map[string]any `json:"variables"`
		}
		if err := json.UnmarshalRead(r.Body, &req); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch {
		case strings.Contains(req.Query, "repositoryTopics"):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"name":                  "krakozhia",
						"nameWithOwner":         repoFull,
						"description":           "Knowledge server",
						"url":                   "https://github.com/rustatian/krakozhia",
						"isPrivate":             false,
						"isArchived":            false,
						"visibility":            "PUBLIC",
						"hasDiscussionsEnabled": false,
						"pushedAt":              now.Format(time.RFC3339),
						"defaultBranchRef":      map[string]any{"name": "main"},
						"primaryLanguage":       map[string]any{"name": "Go"},
						"stargazerCount":        42,
						"forkCount":             7,
						"repositoryTopics": map[string]any{
							"nodes": []map[string]any{
								{"topic": map[string]any{"name": "go"}},
								{"topic": map[string]any{"name": "mcp"}},
							},
						},
						"latestRelease": map[string]any{
							"tagName":     "v1.4.0",
							"publishedAt": releaseAt.Format(time.RFC3339),
						},
						"issues":       map[string]any{"totalCount": 0},
						"pullRequests": map[string]any{"totalCount": 1},
					},
				},
			})
		case strings.Contains(req.Query, "milestones("):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"milestones": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{
								{
									"number":       1,
									"title":        "v1.5",
									"description":  "Live GitHub",
									"state":        "OPEN",
									"updatedAt":    now.Format(time.RFC3339),
									"openIssues":   map[string]any{"totalCount": 1},
									"closedIssues": map[string]any{"totalCount": 2},
								},
							},
						},
					},
				},
			})
		case strings.Contains(req.Query, "pullRequests(states: [OPEN]"):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{
								{
									"number":           10,
									"state":            "OPEN",
									"title":            "Open PR",
									"body":             "Active work",
									"isDraft":          false,
									"url":              "https://github.com/rustatian/krakozhia/pull/10",
									"createdAt":        fiveDaysAgo.Format(time.RFC3339),
									"updatedAt":        now.Format(time.RFC3339),
									"author":           map[string]any{"login": "alice"},
									"assignees":        map[string]any{"nodes": []map[string]any{{"login": "bob"}}},
									"reviewRequests":   map[string]any{"nodes": []map[string]any{{"requestedReviewer": map[string]any{"login": "carol"}}}},
									"labels":           map[string]any{"nodes": []map[string]any{{"name": "enhancement"}}},
									"milestone":        map[string]any{"title": "  v1.5  "},
									"headRefName":      "feat/live",
									"headRefOid":       "sha-open",
									"baseRefName":      "main",
									"baseRefOid":       "sha-base",
									"additions":        120,
									"deletions":        15,
									"changedFiles":     4,
									"mergeStateStatus": "CLEAN",
									"reviewDecision":   "APPROVED",
									"comments":         map[string]any{"totalCount": 1},
								},
							},
						},
					},
				},
			})
		case strings.Contains(req.Query, "pullRequests(states: [CLOSED, MERGED]"):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{
								{
									"number":           9,
									"state":            "MERGED",
									"title":            "Merged 5d ago",
									"body":             "Recent merge",
									"isDraft":          true,
									"url":              "https://github.com/rustatian/krakozhia/pull/9",
									"createdAt":        thirtyDaysAgo.Format(time.RFC3339),
									"updatedAt":        fiveDaysAgo.Format(time.RFC3339),
									"closedAt":         fiveDaysAgo.Format(time.RFC3339),
									"mergedAt":         fiveDaysAgo.Format(time.RFC3339),
									"author":           map[string]any{"login": "bob"},
									"labels":           map[string]any{"nodes": []map[string]any{}},
									"headRefName":      "feat/5d",
									"headRefOid":       "sha-5d",
									"baseRefName":      "main",
									"baseRefOid":       "sha-base",
									"additions":        10,
									"deletions":        2,
									"changedFiles":     1,
									"mergeStateStatus": "UNKNOWN",
									"reviewDecision":   "APPROVED",
									"comments":         map[string]any{"totalCount": 1},
								},
								{
									"number":           8,
									"state":            "CLOSED",
									"title":            "Closed 30d ago",
									"body":             "Summary only",
									"isDraft":          false,
									"url":              "https://github.com/rustatian/krakozhia/pull/8",
									"createdAt":        thirtyDaysAgo.Add(-24 * time.Hour).Format(time.RFC3339),
									"updatedAt":        thirtyDaysAgo.Format(time.RFC3339),
									"closedAt":         thirtyDaysAgo.Format(time.RFC3339),
									"author":           map[string]any{"login": "carol"},
									"labels":           map[string]any{"nodes": []map[string]any{}},
									"headRefName":      "feat/30d",
									"headRefOid":       "sha-30d",
									"baseRefName":      "main",
									"baseRefOid":       "sha-base",
									"additions":        5,
									"deletions":        5,
									"changedFiles":     1,
									"mergeStateStatus": "UNKNOWN",
									"comments":         map[string]any{"totalCount": 4},
								},
							},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [OPEN]"):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [CLOSED]"):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{},
						},
					},
				},
			})
		case strings.Contains(req.Query, "reviewThreads("):
			var nodes []map[string]any
			if num, ok := req.Variables["number"].(float64); ok && int(num) == 10 {
				nodes = []map[string]any{
					{
						"id":         "PRRT_open_1",
						"isResolved": true,
						"comments": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{{"databaseId": 3001}},
						},
					},
				}
			}
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequest": map[string]any{
							"reviewThreads": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes":    nodes,
							},
						},
					},
				},
			})
		default:
			http.Error(w, "unexpected query: "+req.Query, http.StatusBadRequest)
		}
	}))
	defer gqlSrv.Close()

	restSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if got := r.Header.Get("Authorization"); got != "Bearer inst-202-token" {
			http.Error(w, "unexpected token "+got, http.StatusUnauthorized)
			return
		}
		recordREST(r.URL.Path)
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/repos/rustatian/krakozhia/issues/10/comments":
			_ = json.MarshalWrite(w, []map[string]any{
				{
					"id":                 1001,
					"user":               map[string]any{"login": "alice"},
					"author_association": "MEMBER",
					"body":               "Open PR comment",
					"html_url":           "https://github.com/rustatian/krakozhia/pull/10#issuecomment-1001",
					"created_at":         now.Format(time.RFC3339),
					"updated_at":         now.Format(time.RFC3339),
				},
			})
		case "/repos/rustatian/krakozhia/pulls/10/reviews":
			_ = json.MarshalWrite(w, []map[string]any{
				{
					"id":                 2001,
					"user":               map[string]any{"login": "carol"},
					"author_association": "MEMBER",
					"body":               "Looks great",
					"state":              "APPROVED",
					"commit_id":          "sha-open",
					"html_url":           "https://github.com/rustatian/krakozhia/pull/10#pullrequestreview-2001",
					"submitted_at":       now.Format(time.RFC3339),
				},
			})
		case "/repos/rustatian/krakozhia/pulls/10/comments":
			_ = json.MarshalWrite(w, []map[string]any{
				{
					"id":                 3001,
					"user":               map[string]any{"login": "carol"},
					"author_association": "MEMBER",
					"body":               "Rename variable",
					"path":               "main.go",
					"line":               42,
					"side":               "RIGHT",
					"diff_hunk":          "@@ -40,4 +40,4 @@",
					"commit_id":          "sha-open",
					"html_url":           "https://github.com/rustatian/krakozhia/pull/10#discussion_r3001",
					"created_at":         now.Format(time.RFC3339),
					"updated_at":         now.Format(time.RFC3339),
				},
			})
		case "/repos/rustatian/krakozhia/commits/sha-open/check-runs":
			_ = json.MarshalWrite(w, map[string]any{
				"total_count": 1,
				"check_runs": []map[string]any{
					{
						"id":           5001,
						"name":         "ci/test",
						"status":       "completed",
						"conclusion":   "success",
						"details_url":  "https://github.com/rustatian/krakozhia/runs/5001",
						"started_at":   now.Add(-2 * time.Minute).Format(time.RFC3339),
						"completed_at": now.Add(-time.Minute).Format(time.RFC3339),
						"app":          map[string]any{"name": "GitHub Actions"},
						"output":       map[string]any{"summary": "All tests passed"},
					},
				},
			})
		case "/repos/rustatian/krakozhia/commits/sha-open/status":
			_ = json.MarshalWrite(w, map[string]any{
				"state": "success",
				"sha":   "sha-open",
				"statuses": []map[string]any{
					{
						"context":     "lint/golangci",
						"state":       "success",
						"description": "Zero issues",
						"target_url":  "https://ci.example/lint",
						"updated_at":  now.Format(time.RFC3339),
					},
				},
			})
		case "/repos/rustatian/krakozhia/issues/9/comments":
			_ = json.MarshalWrite(w, []map[string]any{
				{
					"id":         1009,
					"user":       map[string]any{"login": "bob"},
					"body":       "5d merged comment",
					"html_url":   "https://github.com/rustatian/krakozhia/pull/9#issuecomment-1009",
					"created_at": fiveDaysAgo.Format(time.RFC3339),
					"updated_at": fiveDaysAgo.Format(time.RFC3339),
				},
			})
		case "/repos/rustatian/krakozhia/pulls/9/reviews":
			_ = json.MarshalWrite(w, []map[string]any{})
		case "/repos/rustatian/krakozhia/pulls/9/comments":
			_ = json.MarshalWrite(w, []map[string]any{})
		case "/repos/rustatian/krakozhia/commits/sha-5d/check-runs":
			_ = json.MarshalWrite(w, map[string]any{
				"total_count": 1,
				"check_runs": []map[string]any{
					{
						"id":         5009,
						"name":       "ci/build",
						"status":     "completed",
						"conclusion": "success",
					},
				},
			})
		case "/repos/rustatian/krakozhia/commits/sha-5d/status":
			_ = json.MarshalWrite(w, map[string]any{"state": "pending", "sha": "sha-5d", "statuses": []map[string]any{}})
		default:
			http.Error(w, "unexpected REST path: "+r.URL.Path, http.StatusNotFound)
		}
	}))
	defer restSrv.Close()

	allowlist, err := githubsync.ParseAllowlist("rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	st := newFakeLiveSyncStore()
	st.projByRepo[repoFull] = []string{"kb-alias"}
	st.aliases["kb-alias"] = "krakozhia-kb"

	provider := &fakeTokenProvider{
		installations: []githubsync.AppInstallation{
			{ID: unauthInstallID, AccountLogin: "evil-org", AccountType: "Organization"},
			{ID: allowInstallID, AccountLogin: "rustatian", AccountType: "Organization"},
		},
		reposByInstall: map[int64][]githubsync.AppRepo{
			allowInstallID: {
				{FullName: repoFull, Owner: "rustatian", Name: "krakozhia", DefaultBranch: "main"},
			},
		},
		tokensByInstall: map[int64]string{
			allowInstallID: "inst-202-token",
		},
	}

	bus := eventbus.New()
	defer bus.Close()
	sub := bus.Subscribe()
	defer sub.Close()

	var (
		metricMu sync.Mutex
		metrics  []string
	)
	syncer := githubsync.New(githubsync.Config{
		Store:       st,
		AppAuth:     provider,
		Allowlist:   allowlist,
		GraphQLURL:  gqlSrv.URL,
		RESTBaseURL: restSrv.URL,
		Now:         func() time.Time { return now },
		EventBus:    bus,
		OnReconcile: func(result string) {
			metricMu.Lock()
			metrics = append(metrics, result)
			metricMu.Unlock()
		},
	})

	sum, err := syncer.SyncAll(t.Context())
	if err != nil {
		t.Fatalf("SyncAll: %v", err)
	}
	if len(sum.Errors) != 0 {
		t.Fatalf("SyncAll unexpected errors: %v", sum.Errors)
	}
	if sum.ReposScanned != 1 {
		t.Fatalf("ReposScanned = %d, want 1", sum.ReposScanned)
	}

	if slices.Contains(provider.tokenCalls, unauthInstallID) {
		t.Fatalf("TokenForInstallation called for unauthorized installation %d: %v", unauthInstallID, provider.tokenCalls)
	}
	if slices.Contains(provider.listReposCalls, unauthInstallID) {
		t.Fatalf("ListInstallationRepos called for unauthorized installation %d: %v", unauthInstallID, provider.listReposCalls)
	}
	if _, exists := st.installations[unauthInstallID]; exists {
		t.Fatalf("unauthorized installation %d was written to DB", unauthInstallID)
	}
	if _, exists := st.installations[allowInstallID]; !exists {
		t.Fatalf("allowlisted installation %d was not written to DB", allowInstallID)
	}
	if st.chatProjectsCalled {
		t.Fatal("ListChatProjects should be bypassed in App mode")
	}

	repo, ok := st.repos[repoFull]
	if !ok {
		t.Fatalf("repo %s not saved", repoFull)
	}
	if repo.Project != "krakozhia-kb" {
		t.Fatalf("repo.Project = %q, want krakozhia-kb", repo.Project)
	}
	if repo.DefaultBranch != "main" || repo.PrimaryLanguage != "Go" || repo.StargazersCount != 42 || repo.ForksCount != 7 || repo.LatestReleaseTag != "v1.4.0" {
		t.Fatalf("unexpected extended repo metadata: %+v", repo)
	}
	if !slices.Equal(repo.Topics, []string{"go", "mcp"}) {
		t.Fatalf("repo.Topics = %v, want [go mcp]", repo.Topics)
	}
	if repo.InstallationID == nil || *repo.InstallationID != allowInstallID {
		t.Fatalf("repo.InstallationID = %v, want %d", repo.InstallationID, allowInstallID)
	}
	if repo.LatestReleaseAt == nil || !repo.LatestReleaseAt.Equal(releaseAt) {
		t.Fatalf("repo.LatestReleaseAt = %v, want %v", repo.LatestReleaseAt, releaseAt)
	}

	if len(st.milestones[repoFull]) != 1 {
		t.Fatalf("milestones count = %d, want 1", len(st.milestones[repoFull]))
	}
	if len(st.liveItems) != 3 {
		t.Fatalf("liveItems count = %d, want 3", len(st.liveItems))
	}
	for i, preserve := range st.preserveFlags {
		if preserve {
			t.Fatalf("preserveGraphQLFields[%d] = true, want false for reconciler", i)
		}
	}

	openPR := st.liveItems[repoFull+"#pr:10"]
	if openPR.AuthorLogin != "alice" || !slices.Equal(openPR.Assignees, []string{"bob"}) || !slices.Equal(openPR.RequestedReviewers, []string{"carol"}) {
		t.Fatalf("unexpected open PR actors: %+v", openPR)
	}
	if openPR.HeadRef != "feat/live" || openPR.HeadSHA != "sha-open" || openPR.BaseRef != "main" || openPR.BaseSHA != "sha-base" {
		t.Fatalf("unexpected open PR refs: %+v", openPR)
	}
	if openPR.Additions != 120 || openPR.Deletions != 15 || openPR.ChangedFiles != 4 || openPR.MergeableState != "clean" || openPR.ReviewDecision != "approved" {
		t.Fatalf("unexpected open PR metrics: %+v", openPR)
	}
	if openPR.MilestoneTitle != "v1.5" {
		t.Fatalf("openPR.MilestoneTitle = %q, want trimmed v1.5", openPR.MilestoneTitle)
	}
	if mergedPR := st.liveItems[repoFull+"#pr:9"]; mergedPR.IsDraft {
		t.Fatalf("merged PR IsDraft = true, want false")
	}

	closed30d := st.liveItems[repoFull+"#pr:8"]
	if closed30d.ClosedAt == nil || !closed30d.ClosedAt.Equal(thirtyDaysAgo) {
		t.Fatalf("closed 30d PR ClosedAt = %v, want %v", closed30d.ClosedAt, thirtyDaysAgo)
	}

	for _, hit := range restHits {
		if strings.Contains(hit, "/8/") || strings.Contains(hit, "sha-30d") {
			t.Fatalf("unexpected REST detail fetch for 30d-old closed PR: %s", hit)
		}
	}
	if _, ok := st.comments[repoFull+"#issue:1001"]; !ok {
		t.Fatal("missing open PR comment")
	}
	if _, ok := st.comments[repoFull+"#review:2001"]; !ok {
		t.Fatal("missing open PR review")
	}
	if inline, ok := st.comments[repoFull+"#review_inline:3001"]; !ok || inline.ThreadID != "PRRT_open_1" || !inline.IsResolved {
		t.Fatalf("expected inline comment bound to resolved thread PRRT_open_1, got (%+v, %v)", inline, ok)
	}
	if _, ok := st.comments[repoFull+"#issue:1009"]; !ok {
		t.Fatal("missing 5d merged PR comment")
	}
	if cr, ok := st.checkRuns[repoFull+"#check_run:5001"]; !ok || !cr.UpdatedAt.Equal(now.Add(-time.Minute)) {
		t.Fatalf("expected check_run 5001 UpdatedAt=%v (completedAt), got (%+v, %v)", now.Add(-time.Minute), cr, ok)
	}
	if _, ok := st.checkRuns[repoFull+"#status:sha-open:lint/golangci"]; !ok {
		t.Fatal("missing commit status lint/golangci for open PR")
	}
	if cr, ok := st.checkRuns[repoFull+"#check_run:5009"]; !ok || !cr.UpdatedAt.Equal(now) {
		t.Fatalf("expected check_run 5009 UpdatedAt=%v (fallback now), got (%+v, %v)", now, cr, ok)
	}

	foundReconciled := false
	deadline := time.After(time.Second)
	for !foundReconciled {
		select {
		case ev := <-sub.Events():
			if ev.Topic == eventbus.TopicGitHub && ev.Action == "reconciled" {
				if !ev.AffectsJobs || !ev.WakeJobs {
					t.Fatalf("reconciled event flags = (jobs=%v wake=%v), want (true, true)", ev.AffectsJobs, ev.WakeJobs)
				}
				foundReconciled = true
			}
		case <-deadline:
			t.Fatal("expected TopicGitHub reconciled event")
		}
	}
	if !slices.Equal(metrics, []string{"ok"}) {
		t.Fatalf("OnReconcile calls = %v, want [ok]", metrics)
	}
}

func TestReconcilePrunesDeliveriesAndOrphanedChecks(t *testing.T) {
	t.Parallel()

	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	allowlist, err := githubsync.ParseAllowlist("rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	st := newFakeLiveSyncStore()
	provider := &fakeTokenProvider{
		installations: []githubsync.AppInstallation{},
	}
	syncer := githubsync.New(githubsync.Config{
		Store:     st,
		AppAuth:   provider,
		Allowlist: allowlist,
		Now:       func() time.Time { return now },
	})

	if _, err := syncer.SyncAll(t.Context()); err != nil {
		t.Fatalf("SyncAll: %v", err)
	}
	if len(st.pruneCalls) != 1 {
		t.Fatalf("PruneGitHubLiveData calls = %d, want 1", len(st.pruneCalls))
	}
	wantDeliveryBefore := now.Add(-14 * 24 * time.Hour)
	wantCheckBefore := now.Add(-30 * 24 * time.Hour)
	got := st.pruneCalls[0]
	if !got.deliveryBefore.Equal(wantDeliveryBefore) {
		t.Fatalf("deliveryBefore = %v, want %v", got.deliveryBefore, wantDeliveryBefore)
	}
	if !got.checkBefore.Equal(wantCheckBefore) {
		t.Fatalf("checkBefore = %v, want %v", got.checkBefore, wantCheckBefore)
	}
}

func TestReconcilePostgresLiveIntegration(t *testing.T) {
	st := openGitHubSyncTestStore(t)
	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	const repoFull = "rustatian/krakozhia"

	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Query     string         `json:"query"`
			Variables map[string]any `json:"variables"`
		}
		if err := json.UnmarshalRead(r.Body, &req); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch {
		case strings.Contains(req.Query, "repositoryTopics"):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"name":             "krakozhia",
						"nameWithOwner":    repoFull,
						"description":      "KB",
						"url":              "https://github.com/rustatian/krakozhia",
						"visibility":       "PUBLIC",
						"defaultBranchRef": map[string]any{"name": "main"},
						"primaryLanguage":  map[string]any{"name": "Go"},
						"stargazerCount":   10,
						"forkCount":        2,
						"repositoryTopics": map[string]any{"nodes": []map[string]any{}},
						"issues":           map[string]any{"totalCount": 0},
						"pullRequests":     map[string]any{"totalCount": 1},
					},
				},
			})
		case strings.Contains(req.Query, "milestones("):
			_ = json.MarshalWrite(w, map[string]any{"data": map[string]any{"repository": map[string]any{"milestones": map[string]any{"pageInfo": map[string]any{}, "nodes": []any{}}}}})
		case strings.Contains(req.Query, "pullRequests(states: [OPEN]"):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{},
							"nodes": []map[string]any{
								{
									"number":     7,
									"state":      "OPEN",
									"title":      "Check rollup PR",
									"body":       "Body",
									"url":        "https://github.com/rustatian/krakozhia/pull/7",
									"createdAt":  now.Format(time.RFC3339),
									"updatedAt":  now.Format(time.RFC3339),
									"author":     map[string]any{"login": "alice"},
									"headRefOid": "sha-7",
									"baseRefOid": "sha-main",
								},
							},
						},
					},
				},
			})
		case strings.Contains(req.Query, "pullRequests(states: [CLOSED, MERGED]"):
			_ = json.MarshalWrite(w, map[string]any{"data": map[string]any{"repository": map[string]any{"pullRequests": map[string]any{"pageInfo": map[string]any{}, "nodes": []any{}}}}})
		case strings.Contains(req.Query, "issues(states: [OPEN]"):
			_ = json.MarshalWrite(w, map[string]any{"data": map[string]any{"repository": map[string]any{"issues": map[string]any{"pageInfo": map[string]any{}, "nodes": []any{}}}}})
		case strings.Contains(req.Query, "issues(states: [CLOSED]"):
			_ = json.MarshalWrite(w, map[string]any{"data": map[string]any{"repository": map[string]any{"issues": map[string]any{"pageInfo": map[string]any{}, "nodes": []any{}}}}})
		case strings.Contains(req.Query, "reviewThreads("):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequest": map[string]any{
							"reviewThreads": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes": []map[string]any{
									{
										"id":         "PRRT_live_7",
										"isResolved": true,
										"comments": map[string]any{
											"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
											"nodes":    []map[string]any{{"databaseId": 301}},
										},
									},
								},
							},
						},
					},
				},
			})
		}
	}))
	defer gqlSrv.Close()

	var inlineBodyMu sync.Mutex
	inlineBody := "Original inline review note"
	restSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/repos/rustatian/krakozhia/issues/7/comments":
			_ = json.MarshalWrite(w, []map[string]any{
				{"id": 11, "user": map[string]any{"login": "alice"}, "body": "comment body", "created_at": now.Format(time.RFC3339), "updated_at": now.Format(time.RFC3339)},
			})
		case "/repos/rustatian/krakozhia/pulls/7/reviews":
			_ = json.MarshalWrite(w, []map[string]any{
				{"id": 22, "user": map[string]any{"login": "bob"}, "body": "lgtm", "state": "APPROVED", "submitted_at": now.Format(time.RFC3339)},
			})
		case "/repos/rustatian/krakozhia/pulls/7/comments":
			inlineBodyMu.Lock()
			body := inlineBody
			inlineBodyMu.Unlock()
			_ = json.MarshalWrite(w, []map[string]any{
				{"id": 301, "user": map[string]any{"login": "bob"}, "body": body, "path": "a.go", "line": 10, "side": "RIGHT", "created_at": now.Format(time.RFC3339), "updated_at": now.Format(time.RFC3339)},
			})
		case "/repos/rustatian/krakozhia/commits/sha-7/check-runs":
			_ = json.MarshalWrite(w, map[string]any{
				"check_runs": []map[string]any{
					{"id": 33, "name": "ci", "status": "completed", "conclusion": "success"},
				},
			})
		case "/repos/rustatian/krakozhia/commits/sha-7/status":
			_ = json.MarshalWrite(w, map[string]any{"state": "success", "sha": "sha-7", "statuses": []any{}})
		}
	}))
	defer restSrv.Close()

	allowlist, err := githubsync.ParseAllowlist("rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	provider := &fakeTokenProvider{
		installations: []githubsync.AppInstallation{
			{ID: 700, AccountLogin: "rustatian", AccountType: "Organization"},
		},
		reposByInstall: map[int64][]githubsync.AppRepo{
			700: {{FullName: repoFull, Owner: "rustatian", Name: "krakozhia"}},
		},
		tokensByInstall: map[int64]string{700: "tok-700"},
	}
	syncer := githubsync.New(githubsync.Config{
		Store:       st,
		AppAuth:     provider,
		Allowlist:   allowlist,
		GraphQLURL:  gqlSrv.URL,
		RESTBaseURL: restSrv.URL,
		Now:         func() time.Time { return now },
	})

	sum, err := syncer.SyncAll(t.Context())
	if err != nil || len(sum.Errors) != 0 {
		t.Fatalf("SyncAll = (%+v, %v)", sum, err)
	}
	detail, err := st.GetGitHubItemDetail(t.Context(), repoFull+"#pr:7")
	if err != nil {
		t.Fatalf("GetGitHubItemDetail: %v", err)
	}
	if detail.Item.ChecksState != "success" || detail.Item.ChecksPassed != 1 || detail.Item.ReviewDecision != "approved" {
		t.Fatalf("unexpected PR rollups: %+v", detail.Item)
	}
	if len(detail.Comments) != 3 || len(detail.CheckRuns) != 1 {
		t.Fatalf("comments=%d checkRuns=%d, want 3 and 1", len(detail.Comments), len(detail.CheckRuns))
	}
	var inlineComment store.GitHubComment
	for _, c := range detail.Comments {
		if c.ID == repoFull+"#review_inline:301" {
			inlineComment = c
		}
	}
	if inlineComment.ThreadID != "PRRT_live_7" || !inlineComment.IsResolved {
		t.Fatalf("inline comment after initial sync = %+v, want thread PRRT_live_7 resolved=true", inlineComment)
	}

	// Simulate an inline comment edit arriving without thread_id/is_resolved, then re-run SyncAll.
	if _, _, _, err := st.UpsertGitHubComment(t.Context(), store.GitHubComment{
		ID:              repoFull + "#review_inline:301",
		ItemID:          repoFull + "#pr:7",
		RepoFullName:    repoFull,
		CommentKind:     "review_inline",
		GitHubID:        301,
		AuthorLogin:     "bob",
		Body:            "Edited via webhook",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(time.Minute),
	}); err != nil {
		t.Fatalf("UpsertGitHubComment webhook edit: %v", err)
	}
	afterWebhook, err := st.GetGitHubItemDetail(t.Context(), repoFull+"#pr:7")
	if err != nil {
		t.Fatalf("GetGitHubItemDetail after webhook edit: %v", err)
	}
	for _, c := range afterWebhook.Comments {
		if c.ID == repoFull+"#review_inline:301" && (c.ThreadID != "PRRT_live_7" || !c.IsResolved) {
			t.Fatalf("webhook edit lost thread state: %+v", c)
		}
	}

	inlineBodyMu.Lock()
	inlineBody = "Edited via REST"
	inlineBodyMu.Unlock()

	// Re-running with identical item content must enqueue zero additional embed_github_item jobs.
	sum, err = syncer.SyncAll(t.Context())
	if err != nil || len(sum.Errors) != 0 {
		t.Fatalf("second SyncAll = (%+v, %v)", sum, err)
	}
	afterSecond, err := st.GetGitHubItemDetail(t.Context(), repoFull+"#pr:7")
	if err != nil {
		t.Fatalf("GetGitHubItemDetail after second SyncAll: %v", err)
	}
	for _, c := range afterSecond.Comments {
		if c.ID == repoFull+"#review_inline:301" && (c.ThreadID != "PRRT_live_7" || !c.IsResolved) {
			t.Fatalf("second SyncAll lost thread state: %+v", c)
		}
	}
	jobs, err := st.ListEnrichmentJobs(t.Context(), store.EnrichmentJobFilter{Limit: 100})
	if err != nil {
		t.Fatalf("ListEnrichmentJobs: %v", err)
	}
	embedJobs := 0
	for _, j := range jobs {
		if j.JobType == "embed_github_item" && j.TargetID == repoFull+"#pr:7" {
			embedJobs++
		}
	}
	if embedJobs != 1 {
		t.Fatalf("embed_github_item jobs = %d, want 1 (all=%+v)", embedJobs, jobs)
	}
}

func TestReconcileSingleRepoUpsertsInstallationAndRedactsBoundarySecret(t *testing.T) {
	t.Parallel()

	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	const (
		repoFull  = "rustatian/krakozhia"
		installID = int64(303)
		maxRunes  = 6000
	)
	fakeToken := "ghp_1234567890abcdefghij1234567890"
	boundaryBody := strings.Repeat("a", maxRunes-11) + " " + fakeToken

	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Query string `json:"query"`
		}
		if err := json.UnmarshalRead(r.Body, &req); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch {
		case strings.Contains(req.Query, "repositoryTopics"):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"name":             "krakozhia",
						"nameWithOwner":    repoFull,
						"description":      "KB",
						"url":              "https://github.com/rustatian/krakozhia",
						"visibility":       "PUBLIC",
						"defaultBranchRef": map[string]any{"name": "main"},
						"repositoryTopics": map[string]any{"nodes": []any{}},
						"issues":           map[string]any{"totalCount": 0},
						"pullRequests":     map[string]any{"totalCount": 1},
					},
				},
			})
		case strings.Contains(req.Query, "milestones("):
			_ = json.MarshalWrite(w, map[string]any{"data": map[string]any{"repository": map[string]any{"milestones": map[string]any{"pageInfo": map[string]any{}, "nodes": []any{}}}}})
		case strings.Contains(req.Query, "pullRequests(states: [OPEN]"):
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{},
							"nodes": []map[string]any{
								{
									"number":     1,
									"state":      "OPEN",
									"title":      "Boundary secret PR",
									"body":       boundaryBody,
									"url":        "https://github.com/rustatian/krakozhia/pull/1",
									"createdAt":  now.Format(time.RFC3339),
									"updatedAt":  now.Format(time.RFC3339),
									"headRefOid": "sha-1",
								},
							},
						},
					},
				},
			})
		case strings.Contains(req.Query, "pullRequests(states: [CLOSED, MERGED]"):
			_ = json.MarshalWrite(w, map[string]any{"data": map[string]any{"repository": map[string]any{"pullRequests": map[string]any{"pageInfo": map[string]any{}, "nodes": []any{}}}}})
		case strings.Contains(req.Query, "issues(states: [OPEN]"):
			_ = json.MarshalWrite(w, map[string]any{"data": map[string]any{"repository": map[string]any{"issues": map[string]any{"pageInfo": map[string]any{}, "nodes": []any{}}}}})
		case strings.Contains(req.Query, "issues(states: [CLOSED]"):
			_ = json.MarshalWrite(w, map[string]any{"data": map[string]any{"repository": map[string]any{"issues": map[string]any{"pageInfo": map[string]any{}, "nodes": []any{}}}}})
		case strings.Contains(req.Query, "reviewThreads("):
			_ = json.MarshalWrite(w, map[string]any{"data": map[string]any{"repository": map[string]any{"pullRequest": map[string]any{"reviewThreads": map[string]any{"pageInfo": map[string]any{}, "nodes": []any{}}}}}})
		}
	}))
	defer gqlSrv.Close()

	restSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/repos/rustatian/krakozhia/issues/1/comments",
			"/repos/rustatian/krakozhia/pulls/1/reviews",
			"/repos/rustatian/krakozhia/pulls/1/comments":
			_ = json.MarshalWrite(w, []any{})
		case "/repos/rustatian/krakozhia/commits/sha-1/check-runs":
			http.Error(w, "backfill boom", http.StatusInternalServerError)
		case "/repos/rustatian/krakozhia/commits/sha-1/status":
			_ = json.MarshalWrite(w, map[string]any{"statuses": []any{}})
		}
	}))
	defer restSrv.Close()

	allowlist, err := githubsync.ParseAllowlist("rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	st := newFakeLiveSyncStore()
	provider := &fakeTokenProvider{
		installations: []githubsync.AppInstallation{
			{ID: installID, AccountLogin: "rustatian", AccountType: "Organization"},
		},
		tokensByInstall: map[int64]string{installID: "tok-303"},
	}
	syncer := githubsync.New(githubsync.Config{
		Store:       st,
		AppAuth:     provider,
		Allowlist:   allowlist,
		GraphQLURL:  gqlSrv.URL,
		RESTBaseURL: restSrv.URL,
		Now:         func() time.Time { return now },
	})

	sum, err := syncer.SyncRepo(t.Context(), repoFull)
	if err != nil {
		t.Fatalf("SyncRepo: %v", err)
	}
	if len(sum.Errors) == 0 {
		t.Fatal("expected backfill error for check-runs 500")
	}
	// SyncHash must not be saved when backfill errors occurred.
	if gotHash := st.repos[repoFull].SyncHash; gotHash != "" {
		t.Fatalf("SyncHash = %q, want empty when sum.Errors is non-empty", gotHash)
	}
	if _, ok := st.installations[installID]; !ok {
		t.Fatalf("reconcileSingleRepo did not upsert installation %d", installID)
	}
	if provider.tokenForOwnerCalls != 0 || !slices.Equal(provider.tokenCalls, []int64{installID}) {
		t.Fatalf("token calls = (forOwner=%d, forInstall=%v), want (0, [%d])",
			provider.tokenForOwnerCalls, provider.tokenCalls, installID)
	}

	reconciledBody := st.liveItems[repoFull+"#pr:1"].Body
	if strings.Contains(reconciledBody, "ghp_") || !strings.Contains(reconciledBody, "[REDACTED:") {
		t.Fatalf("reconciled PR leaked boundary secret: tail=%q", reconciledBody[max(0, len(reconciledBody)-40):])
	}
	if len([]rune(reconciledBody)) > maxRunes {
		t.Fatalf("reconciled PR body rune len = %d, want <= %d", len([]rune(reconciledBody)), maxRunes)
	}

	// Verify reconciler redaction/truncation matches webhook EventProcessor byte-for-byte.
	webhookStore := newFakeLiveSyncStore()
	proc := githubsync.NewEventProcessor(githubsync.EventProcessorConfig{
		Store:     &liveSyncToEventAdapter{webhookStore},
		Allowlist: allowlist,
		Now:       func() time.Time { return now },
	})
	payload, _ := json.Marshal(map[string]any{
		"action":     "opened",
		"repository": map[string]any{"full_name": repoFull, "name": "krakozhia"},
		"pull_request": map[string]any{
			"number":     1,
			"state":      "open",
			"title":      "Boundary secret PR",
			"body":       boundaryBody,
			"created_at": now.Format(time.RFC3339),
			"updated_at": now.Format(time.RFC3339),
		},
	})
	if res, _, err := proc.Process(t.Context(), "pull_request", "del-boundary", payload); err != nil || res != "ok" {
		t.Fatalf("webhook Process = (%q, %v), want (ok, nil)", res, err)
	}
	webhookBody := webhookStore.liveItems[repoFull+"#pr:1"].Body
	if reconciledBody != webhookBody {
		t.Fatalf("reconciled body != webhook body:\nreconciled tail=%q\nwebhook    tail=%q",
			reconciledBody[max(0, len(reconciledBody)-40):], webhookBody[max(0, len(webhookBody)-40):])
	}
}

type liveSyncToEventAdapter struct {
	*fakeLiveSyncStore
}

func (a *liveSyncToEventAdapter) MarkGitHubInstallationRemoved(context.Context, int64, *time.Time, *time.Time) error {
	return nil
}
func (a *liveSyncToEventAdapter) ClearRepoInstallation(context.Context, string, int64) error {
	return nil
}
func (a *liveSyncToEventAdapter) GetGitHubItem(_ context.Context, id string) (store.GitHubItem, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	it, ok := a.liveItems[id]
	if !ok {
		return store.GitHubItem{}, store.ErrNotFound
	}
	return it, nil
}
func (a *liveSyncToEventAdapter) DeleteGitHubComment(context.Context, string) (string, int, string, error) {
	return "", 0, "", store.ErrNotFound
}
func (a *liveSyncToEventAdapter) UpsertGitHubMilestone(context.Context, store.GitHubMilestone) error {
	return nil
}
func (a *liveSyncToEventAdapter) DeleteGitHubMilestone(context.Context, string, int) error {
	return nil
}

func TestReconcileAllBoundedConcurrencyAndCancellation(t *testing.T) {
	t.Parallel()

	const repoCount = 8
	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)

	repos := make([]githubsync.AppRepo, 0, repoCount)
	for i := range repoCount {
		name := fmt.Sprintf("repo-%d", i)
		repos = append(repos, githubsync.AppRepo{
			Owner:    "rustatian",
			Name:     name,
			FullName: "rustatian/" + name,
		})
	}

	var (
		inFlight    atomic.Int32
		maxInFlight atomic.Int32
	)
	updateMax := func(cur int32) {
		for {
			prev := maxInFlight.Load()
			if cur <= prev || maxInFlight.CompareAndSwap(prev, cur) {
				return
			}
		}
	}

	// Barrier releases once 2 workers enter meta queries concurrently, with a safety timeout.
	twoEntered := make(chan struct{})
	var closeTwo sync.Once

	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Query     string         `json:"query"`
			Variables map[string]any `json:"variables"`
		}
		if err := json.UnmarshalRead(r.Body, &req); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		repoName, _ := req.Variables["name"].(string)
		if strings.Contains(req.Query, "defaultBranchRef") {
			cur := inFlight.Add(1)
			updateMax(cur)
			if cur >= 2 {
				closeTwo.Do(func() { close(twoEntered) })
			}
			select {
			case <-twoEntered:
			case <-time.After(1 * time.Second):
			case <-r.Context().Done():
				inFlight.Add(-1)
				return
			}
			time.Sleep(25 * time.Millisecond)
			inFlight.Add(-1)

			w.Header().Set("Content-Type", "application/json")
			_ = json.MarshalWrite(w, map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"nameWithOwner":    "rustatian/" + repoName,
						"description":      "desc " + repoName,
						"isPrivate":        false,
						"isArchived":       false,
						"hasDiscussions":   false,
						"url":              "https://github.com/rustatian/" + repoName,
						"visibility":       "PUBLIC",
						"stargazerCount":   1,
						"forkCount":        0,
						"defaultBranchRef": map[string]any{"name": "main"},
						"primaryLanguage":  map[string]any{"name": "Go"},
						"repositoryTopics": map[string]any{"nodes": []any{}},
						"openIssues":       map[string]any{"totalCount": 0},
						"openPRs":          map[string]any{"totalCount": 0},
					},
				},
			})
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.MarshalWrite(w, map[string]any{
			"data": map[string]any{
				"repository": map[string]any{
					"milestones":   map[string]any{"nodes": []any{}, "pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""}},
					"pullRequests": map[string]any{"nodes": []any{}, "pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""}},
					"issues":       map[string]any{"nodes": []any{}, "pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""}},
					"discussions":  map[string]any{"nodes": []any{}, "pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""}},
				},
			},
		})
	}))
	defer gqlSrv.Close()

	restSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`[]`))
	}))
	defer restSrv.Close()

	st := newFakeLiveSyncStore()
	allowlist, err := githubsync.ParseAllowlist("rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	auth := &fakeTokenProvider{
		installations: []githubsync.AppInstallation{{ID: 1, AccountLogin: "rustatian", AccountType: "User"}},
		reposByInstall: map[int64][]githubsync.AppRepo{
			1: repos,
		},
		tokensByInstall: map[int64]string{1: "tok-1"},
	}

	syncer := githubsync.New(githubsync.Config{
		Store:       st,
		AppAuth:     auth,
		Allowlist:   allowlist,
		GraphQLURL:  gqlSrv.URL,
		RESTBaseURL: restSrv.URL,
		Now:         func() time.Time { return now },
	})

	sum, err := syncer.SyncAll(t.Context())
	if err != nil {
		t.Fatalf("SyncAll: %v", err)
	}
	if sum.Owners != 1 || sum.ReposScanned != repoCount || len(sum.Errors) != 0 {
		t.Fatalf("summary = %+v, want owners=1 repos=%d errors=0", sum, repoCount)
	}
	if maxSeen := maxInFlight.Load(); maxSeen < 2 || maxSeen > 4 {
		t.Fatalf("maxInFlight = %d, want in [2, 4]", maxSeen)
	}

	// Verify context cancellation stops remaining tasks cleanly without hanging.
	cancelCtx, cancel := context.WithCancel(t.Context())
	var cancelHits atomic.Int32
	cancelSrv := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		if cancelHits.Add(1) == 1 {
			cancel()
		}
		select {
		case <-cancelCtx.Done():
		case <-r.Context().Done():
		}
	}))
	defer cancelSrv.Close()

	cancelSyncer := githubsync.New(githubsync.Config{
		Store:       newFakeLiveSyncStore(),
		AppAuth:     auth,
		Allowlist:   allowlist,
		GraphQLURL:  cancelSrv.URL,
		RESTBaseURL: restSrv.URL,
		Now:         func() time.Time { return now },
	})
	if _, err := cancelSyncer.SyncAll(cancelCtx); !errors.Is(err, context.Canceled) {
		t.Fatalf("canceled SyncAll err = %v, want context.Canceled", err)
	}
}
