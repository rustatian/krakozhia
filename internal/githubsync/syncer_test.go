package githubsync_test

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"maps"
	"net/http"
	"net/http/httptest"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestParseOwnerConfig(t *testing.T) {
	t.Parallel()

	ownerCases := []struct {
		name string
		raw  string
		want []string
	}{
		{name: "trims and deduplicates owners", raw: " roadrunner-server, rapira-rs , rustatian, RAPIRA-RS ", want: []string{"roadrunner-server", "rapira-rs", "rustatian"}},
		{name: "empty string returns nil", raw: "   ", want: nil},
	}
	for _, tc := range ownerCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := githubsync.ParseOwners(tc.raw)
			if !slices.Equal(got, tc.want) {
				t.Fatalf("ParseOwners(%q) = %v, want %v", tc.raw, got, tc.want)
			}
		})
	}

	tokCases := []struct {
		name string
		raw  string
		want map[string]string
	}{
		{
			name: "parses comma separated owner=token pairs",
			raw:  "Rapira-RS=tok-rapira, roadrunner-server=tok-rr, rustatian=tok-me",
			want: map[string]string{"rapira-rs": "tok-rapira", "roadrunner-server": "tok-rr", "rustatian": "tok-me"},
		},
		{
			name: "skips malformed entries without equals",
			raw:  "badentry, rustatian=tok=with=eq",
			want: map[string]string{"rustatian": "tok=with=eq"},
		},
	}
	for _, tc := range tokCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := githubsync.ParseOwnerTokens(tc.raw)
			if len(got) != len(tc.want) {
				t.Fatalf("ParseOwnerTokens(%q) = %v, want %v", tc.raw, got, tc.want)
			}
			for k, v := range tc.want {
				if got[k] != v {
					t.Fatalf("token[%q] = %q, want %q", k, got[k], v)
				}
			}
		})
	}

	repoCases := []struct {
		name string
		raw  string
		want []string
	}{
		{
			name: "trims validates and deduplicates owner/repo entries",
			raw:  " rustatian/krakozhia , rustatian/redlamp.me, RUSTATIAN/KRAKOZHIA, rustatian/rustatian.me ",
			want: []string{"rustatian/krakozhia", "rustatian/redlamp.me", "rustatian/rustatian.me"},
		},
		{
			name: "skips malformed entries without single slash",
			raw:  "badentry, a/b/c, /missing-owner, missing-repo/, rustatian/jak-tam-to-slowo",
			want: []string{"rustatian/jak-tam-to-slowo"},
		},
		{
			name: "empty string returns nil",
			raw:  "   ",
			want: nil,
		},
	}
	for _, tc := range repoCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := githubsync.ParseRepos(tc.raw)
			if !slices.Equal(got, tc.want) {
				t.Fatalf("ParseRepos(%q) = %v, want %v", tc.raw, got, tc.want)
			}
		})
	}
}

type fakeSyncStore struct {
	repos         map[string]store.GitHubRepo
	milestones    map[string][]store.GitHubMilestone
	items         map[string]store.GitHubItem
	projByRepo    map[string][]string
	chatProjects  map[string]bool
	aliases       map[string]string
	jobs          []string
	failItemWrite bool
}

func newFakeSyncStore() *fakeSyncStore {
	return &fakeSyncStore{
		repos:        map[string]store.GitHubRepo{},
		milestones:   map[string][]store.GitHubMilestone{},
		items:        map[string]store.GitHubItem{},
		projByRepo:   map[string][]string{},
		chatProjects: map[string]bool{},
		aliases:      map[string]string{},
	}
}

func (f *fakeSyncStore) GetGitHubRepo(_ context.Context, fullName string) (store.GitHubRepo, error) {
	r, ok := f.repos[fullName]
	if !ok {
		return store.GitHubRepo{}, store.ErrNotFound
	}
	return r, nil
}

func (f *fakeSyncStore) UpsertGitHubRepo(_ context.Context, repo store.GitHubRepo) error {
	if prev, ok := f.repos[repo.FullName]; ok && repo.SyncHash == "" {
		repo.SyncHash = prev.SyncHash
	}
	f.repos[repo.FullName] = repo
	return nil
}

func (f *fakeSyncStore) UpsertGitHubMilestones(_ context.Context, repoFullName string, ms []store.GitHubMilestone) error {
	f.milestones[repoFullName] = ms
	return nil
}

func (f *fakeSyncStore) UpsertGitHubItem(_ context.Context, item store.GitHubItem) (bool, error) {
	if f.failItemWrite {
		return false, errors.New("simulated item write failure")
	}
	prev, exists := f.items[item.ID]
	f.items[item.ID] = item
	return !exists || prev.ContentHash != item.ContentHash, nil
}

func (f *fakeSyncStore) CloseMissingOpenGitHubItems(_ context.Context, repoFullName, kind string, openIDs []string) (int, error) {
	openSet := make(map[string]bool, len(openIDs))
	for _, id := range openIDs {
		openSet[id] = true
	}
	closed := 0
	for id, it := range f.items {
		if it.RepoFullName == repoFullName && it.Kind == kind && (it.State == "open" || it.State == "draft") && !openSet[id] {
			it.State = "closed"
			it.ContentHash = store.HashGitHubItem(it)
			f.items[id] = it
			closed++
		}
	}
	return closed, nil
}

func (f *fakeSyncStore) ListProjectsForRepo(_ context.Context, repoFullName string) ([]string, error) {
	if list, ok := f.projByRepo[repoFullName]; ok {
		return list, nil
	}
	_, name, ok := store.ParseGitHubRepo(repoFullName)
	if !ok {
		return nil, nil
	}
	return []string{name}, nil
}

func (f *fakeSyncStore) EnqueueJob(_ context.Context, jobType, targetKind, targetID string) error {
	f.jobs = append(f.jobs, jobType+":"+targetKind+":"+targetID)
	return nil
}

func (f *fakeSyncStore) ListChatProjects(context.Context) (map[string]bool, error) {
	return maps.Clone(f.chatProjects), nil
}

func (f *fakeSyncStore) ResolveProjectAlias(_ context.Context, project string) (string, error) {
	trimmed := strings.TrimSpace(project)
	if canonical, ok := f.aliases[trimmed]; ok {
		return canonical, nil
	}
	return trimmed, nil
}

func TestSyncAllGraphQLAndIdempotency(t *testing.T) {
	t.Parallel()

	now := time.Date(2026, 11, 28, 10, 0, 0, 0, time.UTC)
	recentClosed := now.Add(-10 * 24 * time.Hour).Format(time.RFC3339)
	ancientClosed := now.Add(-200 * 24 * time.Hour).Format(time.RFC3339)
	recentOpen := now.Add(-2 * time.Hour).Format(time.RFC3339)
	secretTok := "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890"

	seenAuth := map[string]string{}
	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Query     string         `json:"query"`
			Variables map[string]any `json:"variables"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		owner, _ := req.Variables["owner"].(string)
		seenAuth[owner] = r.Header.Get("Authorization")
		w.Header().Set("Content-Type", "application/json")

		switch {
		case strings.Contains(req.Query, "repositoryOwner"):
			switch owner {
			case "rapira-rs":
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repositoryOwner": map[string]any{
							"repositories": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes": []map[string]any{
									{
										"name":                  "rapira",
										"nameWithOwner":         "rapira-rs/rapira",
										"description":           "Rust PHP application server",
										"isPrivate":             false,
										"isArchived":            false,
										"hasDiscussionsEnabled": true,
										"pushedAt":              recentOpen,
										"issues":                map[string]any{"totalCount": 1},
										"pullRequests":          map[string]any{"totalCount": 1},
									},
									{
										"name":                  "old-archived",
										"nameWithOwner":         "rapira-rs/old-archived",
										"description":           "Never tracked archived repo",
										"isPrivate":             false,
										"isArchived":            true,
										"hasDiscussionsEnabled": false,
										"pushedAt":              ancientClosed,
										"issues":                map[string]any{"totalCount": 0},
										"pullRequests":          map[string]any{"totalCount": 0},
									},
									{
										"name":                  "newly-archived",
										"nameWithOwner":         "rapira-rs/newly-archived",
										"description":           "Previously tracked repo now archived",
										"isPrivate":             false,
										"isArchived":            true,
										"hasDiscussionsEnabled": false,
										"pushedAt":              ancientClosed,
										"issues":                map[string]any{"totalCount": 0},
										"pullRequests":          map[string]any{"totalCount": 0},
									},
								},
							},
						},
					},
				})
			case "rustatian":
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repositoryOwner": map[string]any{
							"repositories": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes": []map[string]any{
									{
										"name":                  "krakozhia",
										"nameWithOwner":         "rustatian/krakozhia",
										"description":           "Self-hosted AI knowledge base",
										"isPrivate":             false,
										"isArchived":            false,
										"hasDiscussionsEnabled": false,
										"pushedAt":              recentOpen,
										"issues":                map[string]any{"totalCount": 0},
										"pullRequests":          map[string]any{"totalCount": 0},
									},
								},
							},
						},
					},
				})
			}

		case strings.Contains(req.Query, "milestones("):
			if owner != "rapira-rs" {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"milestones": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes":    []map[string]any{},
							},
						},
					},
				})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"milestones": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{
								{
									"number":       1,
									"title":        "v1.0",
									"description":  "Transport unification",
									"state":        "OPEN",
									"dueOn":        "2027-01-15T00:00:00Z",
									"updatedAt":    recentOpen,
									"openIssues":   map[string]any{"totalCount": 5},
									"closedIssues": map[string]any{"totalCount": 12},
								},
							},
						},
					},
				},
			})

		case strings.Contains(req.Query, "pullRequests(states: [OPEN]"):
			if owner != "rapira-rs" {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"pullRequests": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes":    []map[string]any{},
							},
						},
					},
				})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{
								{
									"number":    401,
									"state":     "OPEN",
									"title":     "feat: draft broker trait",
									"body":      "Draft PR for future AMQP and Kafka brokers.",
									"isDraft":   true,
									"url":       "https://github.com/rapira-rs/rapira/pull/401",
									"createdAt": recentOpen,
									"updatedAt": recentOpen,
									"labels":    map[string]any{"nodes": []map[string]any{{"name": "enhancement"}}},
									"milestone": map[string]any{"title": "v1.0"},
								},
							},
						},
					},
				},
			})

		case strings.Contains(req.Query, "pullRequests(states: [CLOSED, MERGED]"):
			if owner != "rapira-rs" {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"pullRequests": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes":    []map[string]any{},
							},
						},
					},
				})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{
								{
									"number":    402,
									"state":     "MERGED",
									"title":     "feat: pool buffer reuse",
									"body":      "Merged PR that reduced frame allocations.",
									"isDraft":   false,
									"url":       "https://github.com/rapira-rs/rapira/pull/402",
									"createdAt": recentClosed,
									"updatedAt": recentClosed,
									"labels":    map[string]any{"nodes": []map[string]any{{"name": "performance"}}},
								},
								{
									"number":    403,
									"state":     "CLOSED",
									"title":     "old closed PR outside lookback",
									"body":      "Should be skipped by 90d cutoff.",
									"isDraft":   false,
									"url":       "https://github.com/rapira-rs/rapira/pull/403",
									"createdAt": ancientClosed,
									"updatedAt": ancientClosed,
									"labels":    map[string]any{"nodes": []map[string]any{}},
								},
							},
						},
					},
				},
			})

		case strings.Contains(req.Query, "issues(states: [OPEN]"):
			if owner != "rapira-rs" {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"issues": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes":    []map[string]any{},
							},
						},
					},
				})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{
								{
									"number":           37,
									"state":            "OPEN",
									"title":            "Unified broker and stream interface",
									"body":             "Support future brokers; test secret " + secretTok,
									"url":              "https://github.com/rapira-rs/rapira/issues/37",
									"createdAt":        recentOpen,
									"updatedAt":        recentOpen,
									"issueType":        map[string]any{"name": "Feature"},
									"labels":           map[string]any{"nodes": []map[string]any{{"name": "architecture"}}},
									"milestone":        map[string]any{"title": "v1.0"},
									"parent":           map[string]any{"number": 33},
									"subIssuesSummary": map[string]any{"total": 8, "completed": 5},
								},
							},
						},
					},
				},
			})

		case strings.Contains(req.Query, "issues(states: [CLOSED]"):
			if owner != "rapira-rs" {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"issues": map[string]any{"nodes": []map[string]any{}},
						},
					},
				})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{
							"nodes": []map[string]any{
								{
									"number":           30,
									"state":            "CLOSED",
									"title":            "Recently shipped ZTS worker pool",
									"body":             "Implemented single-process ZTS worker pool.",
									"url":              "https://github.com/rapira-rs/rapira/issues/30",
									"createdAt":        recentClosed,
									"updatedAt":        recentClosed,
									"labels":           map[string]any{"nodes": []map[string]any{}},
									"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
								},
								{
									"number":           5,
									"state":            "CLOSED",
									"title":            "Ancient issue outside lookback",
									"body":             "Should be skipped by 90d cutoff.",
									"url":              "https://github.com/rapira-rs/rapira/issues/5",
									"createdAt":        ancientClosed,
									"updatedAt":        ancientClosed,
									"labels":           map[string]any{"nodes": []map[string]any{}},
									"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
								},
							},
						},
					},
				},
			})

		case strings.Contains(req.Query, "discussions("):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"discussions": map[string]any{
							"nodes": []map[string]any{
								{
									"number":    12,
									"title":     "RFC: Streaming RPC and Queue Architecture",
									"body":      "Proposal for unifying streaming and queue consumers.",
									"url":       "https://github.com/rapira-rs/rapira/discussions/12",
									"closed":    false,
									"createdAt": recentOpen,
									"updatedAt": recentOpen,
									"category":  map[string]any{"name": "Ideas"},
									"labels":    map[string]any{"nodes": []map[string]any{{"name": "rfc"}}},
								},
							},
						},
					},
				},
			})
		}
	}))
	defer gqlSrv.Close()

	st := newFakeSyncStore()
	st.projByRepo["rapira-rs/rapira"] = []string{"core", "rapira"}
	st.chatProjects = map[string]bool{"core": true, "rapira": true, "krakozhia": true}
	st.repos["rapira-rs/newly-archived"] = store.GitHubRepo{
		FullName:   "rapira-rs/newly-archived",
		Owner:      "rapira-rs",
		Name:       "newly-archived",
		Project:    "newly-archived",
		IsArchived: false,
	}

	syncer := githubsync.New(githubsync.Config{
		Store:        st,
		Owners:       []string{"rapira-rs", "rustatian"},
		DefaultToken: "tok-default",
		OwnerTokens:  map[string]string{"rapira-rs": "tok-rapira"},
		GraphQLURL:   gqlSrv.URL,
		Now:          func() time.Time { return now },
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	sum1, err := syncer.SyncAll(context.Background())
	if err != nil {
		t.Fatalf("SyncAll #1: %v", err)
	}
	if sum1.Owners != 2 || sum1.ReposScanned != 2 || len(sum1.Errors) != 0 {
		t.Fatalf("unexpected summary #1: %+v", sum1)
	}
	if seenAuth["rapira-rs"] != "Bearer tok-rapira" || seenAuth["rustatian"] != "Bearer tok-default" {
		t.Fatalf("per-owner token selection failed: %+v", seenAuth)
	}
	// Verify untracked archived repo is not inserted, tracked archived repo is updated, ancient closed items are skipped, and 5 items are synced.
	if _, exists := st.repos["rapira-rs/old-archived"]; exists {
		t.Fatalf("untracked archived repo should not be inserted")
	}
	if !st.repos["rapira-rs/newly-archived"].IsArchived {
		t.Fatalf("previously tracked archived repo should be marked archived")
	}
	if _, exists := st.items["rapira-rs/rapira#issue:5"]; exists {
		t.Fatalf("ancient closed issue #5 should have been skipped")
	}
	if _, exists := st.items["rapira-rs/rapira#pr:403"]; exists {
		t.Fatalf("ancient closed PR #403 should have been skipped")
	}
	for _, wantID := range []string{
		"rapira-rs/rapira#issue:37",
		"rapira-rs/rapira#issue:30",
		"rapira-rs/rapira#pr:401",
		"rapira-rs/rapira#pr:402",
		"rapira-rs/rapira#discussion:12",
	} {
		if _, ok := st.items[wantID]; !ok {
			t.Fatalf("missing synced item %q; have %v", wantID, st.items)
		}
	}
	issue37 := st.items["rapira-rs/rapira#issue:37"]
	if findings := secrets.Scan(issue37.Body); len(findings) != 0 {
		t.Fatalf("secret leaked into github item body: %+v", findings)
	}
	if issue37.ParentNumber == nil || *issue37.ParentNumber != 33 || issue37.SubIssuesTotal != 8 {
		t.Fatalf("parent/sub-issues not preserved: %+v", issue37)
	}
	if st.items["rapira-rs/rapira#pr:401"].State != "draft" {
		t.Fatalf("draft PR state = %q, want draft", st.items["rapira-rs/rapira#pr:401"].State)
	}
	if st.items["rapira-rs/rapira#pr:402"].State != "merged" {
		t.Fatalf("merged PR state = %q, want merged", st.items["rapira-rs/rapira#pr:402"].State)
	}
	// Verify org roadmap job is enqueued before mapped project roadmap jobs.
	wantJobs := []string{
		"distill_org_roadmap:org:rapira-rs",
		"distill_project_roadmap:project:core",
		"distill_project_roadmap:project:rapira",
	}
	if !slices.Equal(st.jobs, wantJobs) {
		t.Fatalf("enqueued jobs = %v, want %v", st.jobs, wantJobs)
	}

	// Second identical sync must enqueue zero new roadmap jobs.
	st.jobs = nil
	sum2, err := syncer.SyncAll(context.Background())
	if err != nil {
		t.Fatalf("SyncAll #2: %v", err)
	}
	if len(st.jobs) != 0 || sum2.ItemsChanged != 0 {
		t.Fatalf("second identical sync not idempotent: jobs=%v summary=%+v", st.jobs, sum2)
	}
}

func TestSyncStandaloneReposSkipsOrgRoadmap(t *testing.T) {
	t.Parallel()

	now := time.Date(2026, 11, 28, 13, 0, 0, 0, time.UTC)
	recentOpen := now.Add(-1 * time.Hour).Format(time.RFC3339)

	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Query     string         `json:"query"`
			Variables map[string]any `json:"variables"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")

		switch {
		case strings.Contains(req.Query, "hasDiscussionsEnabled") && !strings.Contains(req.Query, "repositoryOwner"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"name":                  "krakozhia",
						"nameWithOwner":         "rustatian/krakozhia",
						"description":           "Self-hosted AI knowledge base",
						"isPrivate":             false,
						"isArchived":            false,
						"hasDiscussionsEnabled": false,
						"pushedAt":              recentOpen,
						"issues":                map[string]any{"totalCount": 1},
						"pullRequests":          map[string]any{"totalCount": 0},
					},
				},
			})
		case strings.Contains(req.Query, "milestones("):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"milestones": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{},
						},
					},
				},
			})
		case strings.Contains(req.Query, "pullRequests(states:"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [OPEN]"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{
								{
									"number":           40,
									"state":            "OPEN",
									"title":            "Allow standalone personal repositories",
									"body":             "Sync selected personal repos without an org roadmap.",
									"url":              "https://github.com/rustatian/krakozhia/issues/40",
									"createdAt":        recentOpen,
									"updatedAt":        recentOpen,
									"labels":           map[string]any{"nodes": []map[string]any{{"name": "enhancement"}}},
									"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
								},
							},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [CLOSED]"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{"nodes": []map[string]any{}},
					},
				},
			})
		}
	}))
	defer gqlSrv.Close()

	st := newFakeSyncStore()
	st.chatProjects = map[string]bool{"krakozhia": true}
	syncer := githubsync.New(githubsync.Config{
		Store:        st,
		Repos:        []string{"rustatian/krakozhia"},
		DefaultToken: "tok-default",
		GraphQLURL:   gqlSrv.URL,
		Now:          func() time.Time { return now },
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	sum, err := syncer.SyncAll(context.Background())
	if err != nil {
		t.Fatalf("SyncAll: %v", err)
	}
	if sum.Owners != 0 || sum.ReposScanned != 1 || sum.ItemsChanged != 1 || len(sum.Errors) != 0 {
		t.Fatalf("unexpected summary: %+v", sum)
	}
	wantJobs := []string{"distill_project_roadmap:project:krakozhia"}
	if !slices.Equal(st.jobs, wantJobs) {
		t.Fatalf("enqueued jobs = %v, want %v (must not enqueue org roadmap)", st.jobs, wantJobs)
	}
}

func TestSyncRepoRetriesAfterPartialFailureAndMilestoneEdits(t *testing.T) {
	t.Parallel()

	now := time.Date(2026, 11, 28, 14, 0, 0, 0, time.UTC)
	recentOpen := now.Add(-1 * time.Hour).Format(time.RFC3339)
	milestoneDesc := "Initial scope"
	milestoneDue := "2027-01-15T00:00:00Z"

	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Query string `json:"query"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch {
		case strings.Contains(req.Query, "hasDiscussionsEnabled") && !strings.Contains(req.Query, "repositoryOwner"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"name":                  "krakozhia",
						"nameWithOwner":         "rustatian/krakozhia",
						"description":           "KB",
						"isPrivate":             false,
						"isArchived":            false,
						"hasDiscussionsEnabled": false,
						"pushedAt":              recentOpen,
						"issues":                map[string]any{"totalCount": 1},
						"pullRequests":          map[string]any{"totalCount": 0},
					},
				},
			})
		case strings.Contains(req.Query, "milestones("):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"milestones": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{{
								"number":       1,
								"title":        "v1.0",
								"description":  milestoneDesc,
								"state":        "OPEN",
								"dueOn":        milestoneDue,
								"updatedAt":    recentOpen,
								"openIssues":   map[string]any{"totalCount": 1},
								"closedIssues": map[string]any{"totalCount": 0},
							}},
						},
					},
				},
			})
		case strings.Contains(req.Query, "pullRequests(states:"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [OPEN]"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{{
								"number":           10,
								"state":            "OPEN",
								"title":            "Test issue",
								"body":             "Body.",
								"url":              "https://github.com/rustatian/krakozhia/issues/10",
								"createdAt":        recentOpen,
								"updatedAt":        recentOpen,
								"labels":           map[string]any{"nodes": []map[string]any{}},
								"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
							}},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [CLOSED]"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{"nodes": []map[string]any{}},
					},
				},
			})
		}
	}))
	defer gqlSrv.Close()

	st := newFakeSyncStore()
	st.chatProjects = map[string]bool{"krakozhia": true}
	st.failItemWrite = true
	syncer := githubsync.New(githubsync.Config{
		Store:        st,
		Repos:        []string{"rustatian/krakozhia"},
		DefaultToken: "tok",
		GraphQLURL:   gqlSrv.URL,
		Now:          func() time.Time { return now },
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	// 1. Item write failure must NOT persist sync_hash.
	sum1, err := syncer.SyncAll(context.Background())
	if err != nil {
		t.Fatalf("SyncAll #1: %v", err)
	}
	if len(sum1.Errors) == 0 {
		t.Fatalf("expected sync error on item write failure")
	}
	if st.repos["rustatian/krakozhia"].SyncHash != "" {
		t.Fatalf("sync_hash persisted despite item write failure: %q", st.repos["rustatian/krakozhia"].SyncHash)
	}

	// 2. Recovering item writes retries and succeeds.
	st.failItemWrite = false
	sum2, err := syncer.SyncAll(context.Background())
	if err != nil {
		t.Fatalf("SyncAll #2: %v", err)
	}
	if len(sum2.Errors) != 0 || sum2.ItemsChanged != 1 || st.repos["rustatian/krakozhia"].SyncHash == "" {
		t.Fatalf("retry sync failed: summary=%+v repo=%+v", sum2, st.repos["rustatian/krakozhia"])
	}
	hashBefore := st.repos["rustatian/krakozhia"].SyncHash

	// 3. Updating milestone description/dueOn must change sync_hash and re-sync milestones.
	milestoneDesc = "Updated scope"
	milestoneDue = "2027-02-01T00:00:00Z"
	st.jobs = nil
	if _, err := syncer.SyncAll(context.Background()); err != nil {
		t.Fatalf("SyncAll #3: %v", err)
	}
	if st.repos["rustatian/krakozhia"].SyncHash == hashBefore {
		t.Fatalf("sync_hash unchanged after milestone description and dueOn update")
	}
	if len(st.jobs) == 0 {
		t.Fatalf("expected roadmap job enqueued after milestone update")
	}
}

func TestSyncChatsGatingAndSyncRepo(t *testing.T) {
	t.Parallel()

	now := time.Date(2026, 12, 10, 12, 0, 0, 0, time.UTC)
	recentOpen := now.Add(-1 * time.Hour).Format(time.RFC3339)

	cases := []struct {
		name             string
		owners           []string
		repos            []string
		projByRepo       map[string][]string
		chatProjects     map[string]bool
		aliases          map[string]string
		syncRepoTarget   string
		wantZeroHTTP     bool
		wantScanned      int
		wantRepos        []string
		wantSkippedRepos []string
		wantJobs         []string
	}{
		{
			name:         "sync all skips all GraphQL requests when no chat projects exist",
			owners:       []string{"rapira-rs"},
			repos:        []string{"rustatian/krakozhia"},
			chatProjects: map[string]bool{},
			wantZeroHTTP: true,
			wantScanned:  0,
		},
		{
			name:             "sync all syncs only active owner repo and skips zero-chat sibling repo",
			owners:           []string{"rapira-rs"},
			chatProjects:     map[string]bool{"rapira": true},
			wantScanned:      1,
			wantRepos:        []string{"rapira-rs/rapira"},
			wantSkippedRepos: []string{"rapira-rs/dormant-unused"},
			wantJobs: []string{
				"distill_org_roadmap:org:rapira-rs",
				"distill_project_roadmap:project:rapira",
			},
		},
		{
			name:         "sync all skips standalone repo without chats before fetchRepoMeta",
			repos:        []string{"rustatian/krakozhia"},
			chatProjects: map[string]bool{"other": true},
			wantZeroHTTP: true,
			wantScanned:  0,
		},
		{
			name:         "sync all resolves project alias before checking chat gating",
			owners:       []string{"alias-org"},
			aliases:      map[string]string{"rapira-core": "rapira"},
			chatProjects: map[string]bool{"rapira": true},
			wantScanned:  1,
			wantRepos:    []string{"alias-org/rapira-core"},
			wantJobs: []string{
				"distill_org_roadmap:org:alias-org",
				"distill_project_roadmap:project:rapira",
			},
		},
		{
			name:             "sync all skips allowlisted repo when only unmapped projects have chats",
			owners:           []string{"rapira-rs"},
			projByRepo:       map[string][]string{"rapira-rs/dormant-unused": {"custom-proj"}},
			chatProjects:     map[string]bool{"custom-proj": true},
			wantScanned:      1,
			wantRepos:        []string{"rapira-rs/dormant-unused"},
			wantSkippedRepos: []string{"rapira-rs/rapira"},
			wantJobs: []string{
				"distill_org_roadmap:org:rapira-rs",
				"distill_project_roadmap:project:custom-proj",
			},
		},
		{
			name:           "sync repo syncs allowlisted org repo with chats and enqueues org and project roadmaps",
			owners:         []string{"rapira-rs"},
			syncRepoTarget: "rapira-rs/rapira",
			chatProjects:   map[string]bool{"rapira": true},
			wantScanned:    1,
			wantRepos:      []string{"rapira-rs/rapira"},
			wantJobs: []string{
				"distill_org_roadmap:org:rapira-rs",
				"distill_project_roadmap:project:rapira",
			},
		},
		{
			name:           "sync repo normalizes mixed-case owner to configured owner",
			owners:         []string{"rapira-rs"},
			syncRepoTarget: "Rapira-RS/rapira",
			chatProjects:   map[string]bool{"rapira": true},
			wantScanned:    1,
			wantRepos:      []string{"rapira-rs/rapira"},
			wantJobs: []string{
				"distill_org_roadmap:org:rapira-rs",
				"distill_project_roadmap:project:rapira",
			},
		},
		{
			name:           "sync repo syncs allowlisted standalone repo with chats without org roadmap",
			repos:          []string{"rustatian/krakozhia"},
			syncRepoTarget: "rustatian/krakozhia",
			chatProjects:   map[string]bool{"krakozhia": true},
			wantScanned:    1,
			wantRepos:      []string{"rustatian/krakozhia"},
			wantJobs:       []string{"distill_project_roadmap:project:krakozhia"},
		},
		{
			name:           "sync repo skips non-allowlisted repo",
			owners:         []string{"rapira-rs"},
			repos:          []string{"rustatian/krakozhia"},
			syncRepoTarget: "other/untracked",
			chatProjects:   map[string]bool{"untracked": true},
			wantZeroHTTP:   true,
			wantScanned:    0,
		},
		{
			name:           "sync repo skips allowlisted repo with zero chats",
			repos:          []string{"rustatian/krakozhia"},
			syncRepoTarget: "rustatian/krakozhia",
			chatProjects:   map[string]bool{"other": true},
			wantZeroHTTP:   true,
			wantScanned:    0,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			var mu sync.Mutex
			httpRequests := 0
			itemQueries := map[string]bool{}

			gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				var req struct {
					Query     string         `json:"query"`
					Variables map[string]any `json:"variables"`
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					w.WriteHeader(http.StatusBadRequest)
					return
				}
				owner, _ := req.Variables["owner"].(string)
				name, _ := req.Variables["name"].(string)

				mu.Lock()
				httpRequests++
				if name != "" && !strings.Contains(req.Query, "hasDiscussionsEnabled") {
					itemQueries[owner+"/"+name] = true
				}
				mu.Unlock()

				w.Header().Set("Content-Type", "application/json")
				switch {
				case strings.Contains(req.Query, "repositoryOwner"):
					var nodes []map[string]any
					switch owner {
					case "rapira-rs":
						nodes = []map[string]any{
							{
								"name":                  "rapira",
								"nameWithOwner":         "rapira-rs/rapira",
								"description":           "Active tracked repo",
								"isPrivate":             false,
								"isArchived":            false,
								"hasDiscussionsEnabled": false,
								"pushedAt":              recentOpen,
								"issues":                map[string]any{"totalCount": 1},
								"pullRequests":          map[string]any{"totalCount": 0},
							},
							{
								"name":                  "dormant-unused",
								"nameWithOwner":         "rapira-rs/dormant-unused",
								"description":           "Zero-chat sibling repo",
								"isPrivate":             false,
								"isArchived":            false,
								"hasDiscussionsEnabled": false,
								"pushedAt":              recentOpen,
								"issues":                map[string]any{"totalCount": 1},
								"pullRequests":          map[string]any{"totalCount": 0},
							},
						}
					case "alias-org":
						nodes = []map[string]any{
							{
								"name":                  "rapira-core",
								"nameWithOwner":         "alias-org/rapira-core",
								"description":           "Aliased core repo",
								"isPrivate":             false,
								"isArchived":            false,
								"hasDiscussionsEnabled": false,
								"pushedAt":              recentOpen,
								"issues":                map[string]any{"totalCount": 1},
								"pullRequests":          map[string]any{"totalCount": 0},
							},
						}
					}
					_ = json.NewEncoder(w).Encode(map[string]any{
						"data": map[string]any{
							"repositoryOwner": map[string]any{
								"repositories": map[string]any{
									"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
									"nodes":    nodes,
								},
							},
						},
					})
				case strings.Contains(req.Query, "hasDiscussionsEnabled"):
					_ = json.NewEncoder(w).Encode(map[string]any{
						"data": map[string]any{
							"repository": map[string]any{
								"name":                  name,
								"nameWithOwner":         owner + "/" + name,
								"description":           "Tracked repo " + name,
								"isPrivate":             false,
								"isArchived":            false,
								"hasDiscussionsEnabled": false,
								"pushedAt":              recentOpen,
								"issues":                map[string]any{"totalCount": 1},
								"pullRequests":          map[string]any{"totalCount": 0},
							},
						},
					})
				case strings.Contains(req.Query, "milestones("):
					_ = json.NewEncoder(w).Encode(map[string]any{
						"data": map[string]any{
							"repository": map[string]any{
								"milestones": map[string]any{
									"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
									"nodes":    []map[string]any{},
								},
							},
						},
					})
				case strings.Contains(req.Query, "pullRequests(states:"):
					_ = json.NewEncoder(w).Encode(map[string]any{
						"data": map[string]any{
							"repository": map[string]any{
								"pullRequests": map[string]any{
									"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
									"nodes":    []map[string]any{},
								},
							},
						},
					})
				case strings.Contains(req.Query, "issues(states: [OPEN]"):
					_ = json.NewEncoder(w).Encode(map[string]any{
						"data": map[string]any{
							"repository": map[string]any{
								"issues": map[string]any{
									"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
									"nodes": []map[string]any{
										{
											"number":           1,
											"state":            "OPEN",
											"title":            "Open work for " + name,
											"body":             "Track active chat repository issues.",
											"url":              "https://github.com/" + owner + "/" + name + "/issues/1",
											"createdAt":        recentOpen,
											"updatedAt":        recentOpen,
											"labels":           map[string]any{"nodes": []map[string]any{}},
											"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
										},
									},
								},
							},
						},
					})
				case strings.Contains(req.Query, "issues(states: [CLOSED]"):
					_ = json.NewEncoder(w).Encode(map[string]any{
						"data": map[string]any{
							"repository": map[string]any{
								"issues": map[string]any{"nodes": []map[string]any{}},
							},
						},
					})
				}
			}))
			defer gqlSrv.Close()

			st := newFakeSyncStore()
			st.chatProjects = maps.Clone(tc.chatProjects)
			if tc.projByRepo != nil {
				st.projByRepo = maps.Clone(tc.projByRepo)
			}
			if tc.aliases != nil {
				st.aliases = maps.Clone(tc.aliases)
			}

			syncer := githubsync.New(githubsync.Config{
				Store:        st,
				Owners:       tc.owners,
				Repos:        tc.repos,
				DefaultToken: "tok",
				GraphQLURL:   gqlSrv.URL,
				Now:          func() time.Time { return now },
				Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
			})

			var (
				sum githubsync.SyncSummary
				err error
			)
			if tc.syncRepoTarget != "" {
				sum, err = syncer.SyncRepo(t.Context(), tc.syncRepoTarget)
			} else {
				sum, err = syncer.SyncAll(t.Context())
			}
			if err != nil {
				t.Fatalf("sync returned error: %v", err)
			}
			if len(sum.Errors) != 0 {
				t.Fatalf("unexpected sync errors: %+v", sum.Errors)
			}
			if sum.ReposScanned != tc.wantScanned {
				t.Fatalf("ReposScanned = %d, want %d", sum.ReposScanned, tc.wantScanned)
			}
			mu.Lock()
			gotRequests := httpRequests
			gotItemQueries := maps.Clone(itemQueries)
			mu.Unlock()
			if tc.wantZeroHTTP && gotRequests != 0 {
				t.Fatalf("httpRequests = %d, want 0", gotRequests)
			}
			if !tc.wantZeroHTTP && gotRequests == 0 {
				t.Fatalf("httpRequests = 0, want > 0")
			}
			for _, repoFull := range tc.wantRepos {
				if _, ok := st.repos[repoFull]; !ok {
					t.Fatalf("missing synced repo %q in %+v", repoFull, st.repos)
				}
			}
			for _, skippedRepo := range tc.wantSkippedRepos {
				if _, ok := st.repos[skippedRepo]; ok {
					t.Fatalf("zero-chat repo %q was stored unexpectedly", skippedRepo)
				}
				if gotItemQueries[skippedRepo] {
					t.Fatalf("zero-chat repo %q triggered GraphQL item queries", skippedRepo)
				}
			}
			if !slices.Equal(st.jobs, tc.wantJobs) {
				t.Fatalf("jobs = %v, want %v", st.jobs, tc.wantJobs)
			}
		})
	}
}

func openGitHubSyncTestStore(t *testing.T) *store.Store {
	t.Helper()
	dsn := os.Getenv("KRAKOZHIA_TEST_DSN")
	if dsn == "" {
		t.Skip("KRAKOZHIA_TEST_DSN is not set")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	var raw [6]byte
	if _, err := rand.Read(raw[:]); err != nil {
		t.Fatalf("rand: %v", err)
	}
	schema := "krakozhia_gh_" + hex.EncodeToString(raw[:])

	adminStore, err := store.Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		adminStore.Close()
		t.Fatalf("CREATE SCHEMA: %v", err)
	}
	sep := "?"
	if strings.Contains(dsn, "?") {
		sep = "&"
	}
	testDSN := dsn + sep + "search_path=" + schema + ",public"
	st, err := store.Open(ctx, testDSN)
	if err != nil {
		_ = adminStore.Exec(ctx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
		t.Fatalf("Open test store: %v", err)
	}
	if err := st.Migrate(ctx); err != nil {
		st.Close()
		_ = adminStore.Exec(ctx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
		t.Fatalf("Migrate: %v", err)
	}
	t.Cleanup(func() {
		st.Close()
		dropCtx, dropCancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer dropCancel()
		_ = adminStore.Exec(dropCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
	})
	return st
}

func TestSyncTransientFailurePreservesMilestonesPostgres(t *testing.T) {
	st := openGitHubSyncTestStore(t)
	ctx := t.Context()

	if _, err := st.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "codex",
		ExternalID:  "milestone-chat",
		Project:     "krakozhia",
		Title:       "Milestone chat",
		RawExcerpt:  "User: Track milestones.\nAssistant: Syncing GitHub milestones.",
	}); err != nil {
		t.Fatalf("UpsertChatSession: %v", err)
	}

	now := time.Date(2026, 12, 12, 10, 0, 0, 0, time.UTC)
	recentOpen := now.Add(-1 * time.Hour).Format(time.RFC3339)

	var (
		mu             sync.Mutex
		failMilestones bool
		milestoneNodes = []map[string]any{{
			"number":       1,
			"title":        "v1.0",
			"description":  "Initial release",
			"state":        "OPEN",
			"dueOn":        "2027-01-01T00:00:00Z",
			"updatedAt":    recentOpen,
			"openIssues":   map[string]any{"totalCount": 1},
			"closedIssues": map[string]any{"totalCount": 0},
		}}
	)

	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Query string `json:"query"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch {
		case strings.Contains(req.Query, "hasDiscussionsEnabled"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"name":                  "krakozhia",
						"nameWithOwner":         "rustatian/krakozhia",
						"description":           "Knowledge base",
						"isPrivate":             false,
						"isArchived":            false,
						"hasDiscussionsEnabled": false,
						"pushedAt":              recentOpen,
						"issues":                map[string]any{"totalCount": 1},
						"pullRequests":          map[string]any{"totalCount": 0},
					},
				},
			})
		case strings.Contains(req.Query, "milestones("):
			mu.Lock()
			fail := failMilestones
			nodes := milestoneNodes
			mu.Unlock()
			if fail {
				w.WriteHeader(http.StatusServiceUnavailable)
				_, _ = w.Write([]byte("upstream unavailable"))
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"milestones": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    nodes,
						},
					},
				},
			})
		case strings.Contains(req.Query, "pullRequests(states:"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [OPEN]"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{{
								"number":           10,
								"state":            "OPEN",
								"title":            "Milestone issue",
								"body":             "Body.",
								"url":              "https://github.com/rustatian/krakozhia/issues/10",
								"createdAt":        recentOpen,
								"updatedAt":        recentOpen,
								"labels":           map[string]any{"nodes": []map[string]any{}},
								"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
							}},
						},
					},
				},
			})
		case strings.Contains(req.Query, "issues(states: [CLOSED]"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{"nodes": []map[string]any{}},
					},
				},
			})
		}
	}))
	defer gqlSrv.Close()

	syncer := githubsync.New(githubsync.Config{
		Store:        st,
		Repos:        []string{"rustatian/krakozhia"},
		DefaultToken: "tok",
		GraphQLURL:   gqlSrv.URL,
		Now:          func() time.Time { return now },
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	// Pass 1: successful sync stores 1 milestone.
	sum1, err := syncer.SyncAll(ctx)
	if err != nil || len(sum1.Errors) != 0 {
		t.Fatalf("SyncAll pass 1 = (%+v, %v)", sum1, err)
	}
	ms1, err := st.ListGitHubMilestones(ctx, "rustatian/krakozhia")
	if err != nil || len(ms1) != 1 {
		t.Fatalf("pass 1 milestones = %+v, err=%v (want 1)", ms1, err)
	}

	// Pass 2: transient 503 on milestones/PRs must NOT wipe stored milestones.
	mu.Lock()
	failMilestones = true
	mu.Unlock()
	sum2, err := syncer.SyncAll(ctx)
	if err != nil || len(sum2.Errors) == 0 {
		t.Fatalf("SyncAll pass 2 = (%+v, %v), want transient error", sum2, err)
	}
	ms2, err := st.ListGitHubMilestones(ctx, "rustatian/krakozhia")
	if err != nil || len(ms2) != 1 {
		t.Fatalf("pass 2 milestones after 503 = %d, want 1", len(ms2))
	}

	// Pass 3: recovery with original response keeps the milestone intact.
	mu.Lock()
	failMilestones = false
	mu.Unlock()
	sum3, err := syncer.SyncAll(ctx)
	if err != nil || len(sum3.Errors) != 0 {
		t.Fatalf("SyncAll pass 3 = (%+v, %v)", sum3, err)
	}
	ms3, err := st.ListGitHubMilestones(ctx, "rustatian/krakozhia")
	if err != nil || len(ms3) != 1 {
		t.Fatalf("pass 3 milestones after recovery = %d, want 1", len(ms3))
	}

	// Pass 4: genuine empty milestones response clears stored milestones.
	mu.Lock()
	milestoneNodes = []map[string]any{}
	mu.Unlock()
	sum4, err := syncer.SyncAll(ctx)
	if err != nil || len(sum4.Errors) != 0 {
		t.Fatalf("SyncAll pass 4 = (%+v, %v)", sum4, err)
	}
	ms4, err := st.ListGitHubMilestones(ctx, "rustatian/krakozhia")
	if err != nil || len(ms4) != 0 {
		t.Fatalf("pass 4 milestones after genuine empty response = %d, want 0", len(ms4))
	}

	// Pass 5: a repo with a legacy pre-v2 sync_hash and wiped milestones reconciles on the first sync.
	mu.Lock()
	milestoneNodes = []map[string]any{{
		"number":       1,
		"title":        "v1.0",
		"description":  "Initial release",
		"state":        "OPEN",
		"dueOn":        "2027-01-01T00:00:00Z",
		"updatedAt":    recentOpen,
		"openIssues":   map[string]any{"totalCount": 1},
		"closedIssues": map[string]any{"totalCount": 0},
	}}
	mu.Unlock()
	if err := st.Exec(ctx, `UPDATE github_repos SET sync_hash = 'legacy-v1-hash' WHERE full_name = 'rustatian/krakozhia'`); err != nil {
		t.Fatalf("set legacy sync_hash: %v", err)
	}
	sum5, err := syncer.SyncAll(ctx)
	if err != nil || len(sum5.Errors) != 0 {
		t.Fatalf("SyncAll pass 5 = (%+v, %v)", sum5, err)
	}
	ms5, err := st.ListGitHubMilestones(ctx, "rustatian/krakozhia")
	if err != nil || len(ms5) != 1 {
		t.Fatalf("pass 5 milestones after legacy hash reconciliation = %d, want 1", len(ms5))
	}
}

func TestSyncPaginationAndStaleOpenReconciliationPostgres(t *testing.T) {
	st := openGitHubSyncTestStore(t)
	ctx := t.Context()

	if _, err := st.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "codex",
		ExternalID:  "m11-chat",
		Project:     "krakozhia",
		Title:       "Pagination chat",
		RawExcerpt:  "User: Paginate PRs and reconcile stale open items.\nAssistant: Checking.",
	}); err != nil {
		t.Fatalf("UpsertChatSession: %v", err)
	}

	now := time.Date(2026, 12, 12, 14, 0, 0, 0, time.UTC)
	recentOpen := now.Add(-1 * time.Hour).Format(time.RFC3339)
	recentClosed := now.Add(-24 * time.Hour).Format(time.RFC3339)
	ancientClosed := now.Add(-200 * 24 * time.Hour).Format(time.RFC3339)

	var (
		mu            sync.Mutex
		pass          = 1
		failOpenPage2 bool
	)

	gqlSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Query     string         `json:"query"`
			Variables map[string]any `json:"variables"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		cursor, _ := req.Variables["cursor"].(string)
		mu.Lock()
		curPass := pass
		failPage2 := failOpenPage2
		mu.Unlock()

		w.Header().Set("Content-Type", "application/json")
		switch {
		case strings.Contains(req.Query, "hasDiscussionsEnabled"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"name":                  "krakozhia",
						"nameWithOwner":         "rustatian/krakozhia",
						"description":           "Knowledge base",
						"isPrivate":             false,
						"isArchived":            false,
						"hasDiscussionsEnabled": false,
						"pushedAt":              recentOpen,
						"issues":                map[string]any{"totalCount": 2},
						"pullRequests":          map[string]any{"totalCount": 2},
					},
				},
			})

		case strings.Contains(req.Query, "milestones("):
			if cursor == "" {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"milestones": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": true, "endCursor": "ms-p2"},
								"nodes": []map[string]any{{
									"number":       1,
									"title":        "v1.0",
									"description":  "First page milestone",
									"state":        "OPEN",
									"updatedAt":    recentOpen,
									"openIssues":   map[string]any{"totalCount": 1},
									"closedIssues": map[string]any{"totalCount": 0},
								}},
							},
							"pullRequests": map[string]any{"nodes": []map[string]any{}},
						},
					},
				})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"milestones": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{{
								"number":       2,
								"title":        "v2.0",
								"description":  "Second page milestone",
								"state":        "OPEN",
								"updatedAt":    recentOpen,
								"openIssues":   map[string]any{"totalCount": 1},
								"closedIssues": map[string]any{"totalCount": 0},
							}},
						},
					},
				},
			})

		case strings.Contains(req.Query, "pullRequests(states: [OPEN]"):
			if curPass >= 2 {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"pullRequests": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes":    []map[string]any{},
							},
						},
					},
				})
				return
			}
			if cursor == "" {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"pullRequests": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": true, "endCursor": "pr-open-p2"},
								"nodes": []map[string]any{{
									"number":    101,
									"state":     "OPEN",
									"title":     "Open PR page 1",
									"body":      "Body 101.",
									"isDraft":   false,
									"url":       "https://github.com/rustatian/krakozhia/pull/101",
									"createdAt": recentOpen,
									"updatedAt": recentOpen,
									"labels":    map[string]any{"nodes": []map[string]any{}},
								}},
							},
						},
					},
				})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{{
								"number":    102,
								"state":     "OPEN",
								"title":     "Draft PR page 2",
								"body":      "Body 102.",
								"isDraft":   true,
								"url":       "https://github.com/rustatian/krakozhia/pull/102",
								"createdAt": recentOpen,
								"updatedAt": recentOpen,
								"labels":    map[string]any{"nodes": []map[string]any{}},
							}},
						},
					},
				},
			})

		case strings.Contains(req.Query, "pullRequests(states: [CLOSED, MERGED]"):
			if curPass == 1 {
				if cursor == "" {
					_ = json.NewEncoder(w).Encode(map[string]any{
						"data": map[string]any{
							"repository": map[string]any{
								"pullRequests": map[string]any{
									"pageInfo": map[string]any{"hasNextPage": true, "endCursor": "pr-closed-p2"},
									"nodes": []map[string]any{{
										"number":    201,
										"state":     "MERGED",
										"title":     "Recent merged PR page 1",
										"body":      "Body 201.",
										"isDraft":   false,
										"url":       "https://github.com/rustatian/krakozhia/pull/201",
										"createdAt": recentClosed,
										"updatedAt": recentClosed,
										"labels":    map[string]any{"nodes": []map[string]any{}},
									}},
								},
							},
						},
					})
					return
				}
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"pullRequests": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": true, "endCursor": "pr-closed-p3-should-not-fetch"},
								"nodes": []map[string]any{
									{
										"number":    202,
										"state":     "CLOSED",
										"title":     "Recent closed PR page 2",
										"body":      "Body 202.",
										"isDraft":   false,
										"url":       "https://github.com/rustatian/krakozhia/pull/202",
										"createdAt": recentClosed,
										"updatedAt": recentClosed,
										"labels":    map[string]any{"nodes": []map[string]any{}},
									},
									{
										"number":    203,
										"state":     "CLOSED",
										"title":     "Ancient closed PR",
										"body":      "Body 203.",
										"isDraft":   false,
										"url":       "https://github.com/rustatian/krakozhia/pull/203",
										"createdAt": ancientClosed,
										"updatedAt": ancientClosed,
										"labels":    map[string]any{"nodes": []map[string]any{}},
									},
								},
							},
						},
					},
				})
				return
			}
			// Pass 2+: PR #101 was merged recently; PR #102 disappeared beyond closed window.
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"pullRequests": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes": []map[string]any{{
								"number":    101,
								"state":     "MERGED",
								"title":     "Open PR page 1",
								"body":      "Body 101.",
								"isDraft":   false,
								"url":       "https://github.com/rustatian/krakozhia/pull/101",
								"createdAt": recentOpen,
								"updatedAt": recentOpen,
								"labels":    map[string]any{"nodes": []map[string]any{}},
							}},
						},
					},
				},
			})

		case strings.Contains(req.Query, "issues(states: [OPEN]"):
			if curPass == 1 {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"issues": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes": []map[string]any{
									{
										"number":           10,
										"state":            "OPEN",
										"title":            "Still open issue",
										"body":             "Body 10.",
										"url":              "https://github.com/rustatian/krakozhia/issues/10",
										"createdAt":        recentOpen,
										"updatedAt":        recentOpen,
										"labels":           map[string]any{"nodes": []map[string]any{}},
										"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
									},
									{
										"number":           11,
										"state":            "OPEN",
										"title":            "Soon closed beyond window",
										"body":             "Body 11.",
										"url":              "https://github.com/rustatian/krakozhia/issues/11",
										"createdAt":        recentOpen,
										"updatedAt":        recentOpen,
										"labels":           map[string]any{"nodes": []map[string]any{}},
										"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
									},
								},
							},
						},
					},
				})
				return
			}
			if curPass == 2 {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"issues": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
								"nodes": []map[string]any{
									{
										"number":           10,
										"state":            "OPEN",
										"title":            "Still open issue",
										"body":             "Body 10.",
										"url":              "https://github.com/rustatian/krakozhia/issues/10",
										"createdAt":        recentOpen,
										"updatedAt":        recentOpen,
										"labels":           map[string]any{"nodes": []map[string]any{}},
										"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
									},
									{
										"number":           12,
										"state":            "OPEN",
										"title":            "Second page open issue",
										"body":             "Body 12.",
										"url":              "https://github.com/rustatian/krakozhia/issues/12",
										"createdAt":        recentOpen,
										"updatedAt":        recentOpen,
										"labels":           map[string]any{"nodes": []map[string]any{}},
										"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
									},
								},
							},
						},
					},
				})
				return
			}
			// Pass 3: interrupted second page must NOT falsely close issue #12.
			if cursor == "" {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"data": map[string]any{
						"repository": map[string]any{
							"issues": map[string]any{
								"pageInfo": map[string]any{"hasNextPage": true, "endCursor": "issues-p2"},
								"nodes": []map[string]any{{
									"number":           10,
									"state":            "OPEN",
									"title":            "Still open issue",
									"body":             "Body 10.",
									"url":              "https://github.com/rustatian/krakozhia/issues/10",
									"createdAt":        recentOpen,
									"updatedAt":        recentOpen,
									"labels":           map[string]any{"nodes": []map[string]any{}},
									"subIssuesSummary": map[string]any{"total": 0, "completed": 0},
								}},
							},
						},
					},
				})
				return
			}
			if failPage2 {
				w.WriteHeader(http.StatusServiceUnavailable)
				_, _ = w.Write([]byte("interrupted page 2"))
				return
			}

		case strings.Contains(req.Query, "issues(states: [CLOSED]"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"data": map[string]any{
					"repository": map[string]any{
						"issues": map[string]any{
							"pageInfo": map[string]any{"hasNextPage": false, "endCursor": ""},
							"nodes":    []map[string]any{},
						},
					},
				},
			})
		}
	}))
	defer gqlSrv.Close()

	syncer := githubsync.New(githubsync.Config{
		Store:        st,
		Repos:        []string{"rustatian/krakozhia"},
		DefaultToken: "tok",
		GraphQLURL:   gqlSrv.URL,
		Now:          func() time.Time { return now },
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	// Pass 1: paginated milestones (2), paginated open PRs (101, 102), paginated recent closed PRs (201, 202), open issues (10, 11).
	sum1, err := syncer.SyncAll(ctx)
	if err != nil || len(sum1.Errors) != 0 {
		t.Fatalf("SyncAll pass 1 = (%+v, %v)", sum1, err)
	}
	ms, err := st.ListGitHubMilestones(ctx, "rustatian/krakozhia")
	if err != nil || len(ms) != 2 {
		t.Fatalf("pass 1 milestones = %d, want 2 (paginated)", len(ms))
	}
	for _, tc := range []struct {
		id    string
		state string
	}{
		{"rustatian/krakozhia#pr:101", "open"},
		{"rustatian/krakozhia#pr:102", "draft"},
		{"rustatian/krakozhia#pr:201", "merged"},
		{"rustatian/krakozhia#pr:202", "closed"},
		{"rustatian/krakozhia#issue:10", "open"},
		{"rustatian/krakozhia#issue:11", "open"},
	} {
		it, err := st.GetGitHubItem(ctx, tc.id)
		if err != nil || it.State != tc.state {
			t.Fatalf("pass 1 item %s = (%q, %v), want %q", tc.id, it.State, err, tc.state)
		}
	}
	if _, err := st.GetGitHubItem(ctx, "rustatian/krakozhia#pr:203"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("ancient closed PR #203 should not be ingested, err=%v", err)
	}

	// Pass 2: issue #11 and PR #102 vanished from open lists (closed beyond lookback); PR #101 merged; historical PR #202 retained.
	mu.Lock()
	pass = 2
	mu.Unlock()
	sum2, err := syncer.SyncAll(ctx)
	if err != nil || len(sum2.Errors) != 0 {
		t.Fatalf("SyncAll pass 2 = (%+v, %v)", sum2, err)
	}
	for _, tc := range []struct {
		id    string
		state string
	}{
		{"rustatian/krakozhia#issue:10", "open"},
		{"rustatian/krakozhia#issue:11", "closed"},
		{"rustatian/krakozhia#issue:12", "open"},
		{"rustatian/krakozhia#pr:101", "merged"},
		{"rustatian/krakozhia#pr:102", "closed"},
		{"rustatian/krakozhia#pr:202", "closed"},
	} {
		it, err := st.GetGitHubItem(ctx, tc.id)
		if err != nil || it.State != tc.state {
			t.Fatalf("pass 2 item %s = (%q, %v), want %q", tc.id, it.State, err, tc.state)
		}
	}

	// Pass 3: interrupted open-issues final page must NOT close issue #12.
	mu.Lock()
	pass = 3
	failOpenPage2 = true
	mu.Unlock()
	sum3, err := syncer.SyncAll(ctx)
	if err != nil || len(sum3.Errors) == 0 {
		t.Fatalf("SyncAll pass 3 = (%+v, %v), want interrupted page error", sum3, err)
	}
	it12, err := st.GetGitHubItem(ctx, "rustatian/krakozhia#issue:12")
	if err != nil || it12.State != "open" {
		t.Fatalf("pass 3 interrupted fetch altered issue #12 = (%q, %v), want open", it12.State, err)
	}
}
