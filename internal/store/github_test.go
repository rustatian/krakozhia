package store_test

import (
	"context"
	"slices"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestParseGitHubRepo(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name      string
		in        string
		wantOwner string
		wantName  string
		wantOK    bool
	}{
		{name: "standard owner and repo", in: "rapira-rs/rapira", wantOwner: "rapira-rs", wantName: "rapira", wantOK: true},
		{name: "strips trailing .git", in: "rustatian/krakozhia.git", wantOwner: "rustatian", wantName: "krakozhia", wantOK: true},
		{name: "preserves dots and hyphens", in: "rapira-rs/rapira-rs.github.io", wantOwner: "rapira-rs", wantName: "rapira-rs.github.io", wantOK: true},
		{name: "dot repo name allowed", in: "rapira-rs/.github", wantOwner: "rapira-rs", wantName: ".github", wantOK: true},
		{name: "missing slash rejected", in: "krakozhia", wantOK: false},
		{name: "extra path segment rejected", in: "rustatian/krakozhia/extra", wantOK: false},
		{name: "whitespace rejected", in: "rustatian/kra kozhia", wantOK: false},
		{name: "empty rejected", in: "", wantOK: false},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			owner, name, ok := store.ParseGitHubRepo(tc.in)
			if ok != tc.wantOK || owner != tc.wantOwner || name != tc.wantName {
				t.Fatalf("ParseGitHubRepo(%q) = (%q, %q, %v), want (%q, %q, %v)",
					tc.in, owner, name, ok, tc.wantOwner, tc.wantName, tc.wantOK)
			}
		})
	}
}

func TestGitHubRoadmapStoreLifecycle(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()

	now := time.Now().UTC().Truncate(time.Second)
	pushed := now.Add(-1 * time.Hour)
	if err := s.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName:       "rapira-rs/rapira",
		Owner:          "rapira-rs",
		Name:           "rapira",
		Project:        "rapira",
		Description:    "High-performance PHP application server in Rust",
		IsPrivate:      false,
		HasDiscussions: false,
		PushedAt:       &pushed,
		SyncHash:       "hash-v1",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}

	// Register local workspace project alias "core" -> "rapira-rs/rapira" before any chat exists.
	if err := s.UpsertProjectRepo(ctx, "core", "rapira-rs/rapira"); err != nil {
		t.Fatalf("UpsertProjectRepo before chat: %v", err)
	}
	if noChatJob, err := s.ClaimNextJob(ctx); err != nil || noChatJob != nil {
		t.Fatalf("expected no queued job before chat session exists, got %+v, err=%v", noChatJob, err)
	}

	chatAt := now.Add(-1 * time.Hour)
	if _, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "codex",
		ExternalID:  "core-init",
		Project:     "core",
		Title:       "Core session",
		RawExcerpt:  "User: Initialize core roadmap.\nAssistant: Seeded core chat.",
		UpdatedAt:   &chatAt,
	}); err != nil {
		t.Fatalf("UpsertChatSession: %v", err)
	}
	for {
		j, err := s.ClaimNextJob(ctx)
		if err != nil {
			t.Fatalf("drain chat ClaimNextJob: %v", err)
		}
		if j == nil {
			break
		}
		if err := s.CompleteJob(ctx, j.ID, j.LeaseOwner, j.Attempts); err != nil {
			t.Fatalf("drain chat CompleteJob: %v", err)
		}
	}

	if err := s.UpsertProjectRepo(ctx, "core", "rapira-rs/rapira"); err != nil {
		t.Fatalf("UpsertProjectRepo: %v", err)
	}
	// Because core has a chat session, rapira-rs/rapira has a sync_hash, and core/roadmap does not exist yet,
	// UpsertProjectRepo must enqueue distill_project_roadmap for "core".
	aliasJob, err := s.ClaimNextJob(ctx)
	if err != nil || aliasJob == nil || aliasJob.JobType != "distill_project_roadmap" || aliasJob.TargetID != "core" {
		t.Fatalf("expected distill_project_roadmap for core, got %+v, err=%v", aliasJob, err)
	}
	if err := s.CompleteJob(ctx, aliasJob.ID, aliasJob.LeaseOwner, aliasJob.Attempts); err != nil {
		t.Fatalf("CompleteJob aliasJob: %v", err)
	}

	repos, err := s.ListReposForProject(ctx, "core")
	if err != nil || len(repos) != 1 || repos[0].FullName != "rapira-rs/rapira" {
		t.Fatalf("ListReposForProject(core) = %+v, err=%v", repos, err)
	}
	owners, err := s.ListOwnersForProject(ctx, "core")
	if err != nil || !slices.Equal(owners, []string{"rapira-rs"}) {
		t.Fatalf("ListOwnersForProject(core) = %v, err=%v", owners, err)
	}
	projects, err := s.ListProjectsForOwner(ctx, "rapira-rs")
	if err != nil || !slices.Contains(projects, "core") || !slices.Contains(projects, "rapira") {
		t.Fatalf("ListProjectsForOwner(rapira-rs) = %v, err=%v", projects, err)
	}

	due := now.Add(30 * 24 * time.Hour)
	if err := s.UpsertGitHubMilestones(ctx, "rapira-rs/rapira", []store.GitHubMilestone{
		{
			RepoFullName: "rapira-rs/rapira",
			Number:       1,
			Title:        "v1.0",
			Description:  "Initial stable runtime with queues and streams",
			State:        "open",
			DueOn:        &due,
			OpenIssues:   12,
			ClosedIssues: 25,
			UpdatedAt:    now,
		},
	}); err != nil {
		t.Fatalf("UpsertGitHubMilestones: %v", err)
	}
	milestones, err := s.ListGitHubMilestones(ctx, "rapira-rs/rapira")
	if err != nil || len(milestones) != 1 || milestones[0].Title != "v1.0" {
		t.Fatalf("ListGitHubMilestones = %+v, err=%v", milestones, err)
	}

	parentNum := 33
	item := store.GitHubItem{
		ID:                 "rapira-rs/rapira#issue:37",
		RepoFullName:       "rapira-rs/rapira",
		Owner:              "rapira-rs",
		Project:            "rapira",
		Kind:               "issue",
		Number:             37,
		State:              "open",
		IssueType:          "Feature",
		Title:              "Unified transport interface for HTTP, gRPC, and message brokers",
		Body:               "Design core transport trait so future AMQP, Kafka, and stream plugins fit without breaking changes.",
		Labels:             []string{"enhancement", "architecture"},
		MilestoneTitle:     "v1.0",
		ParentNumber:       &parentNum,
		SubIssuesTotal:     8,
		SubIssuesCompleted: 5,
		URL:                "https://github.com/rapira-rs/rapira/issues/37",
		GitHubCreatedAt:    now.Add(-48 * time.Hour),
		GitHubUpdatedAt:    now,
	}
	changed, err := s.UpsertGitHubItem(ctx, item)
	if err != nil || !changed {
		t.Fatalf("first UpsertGitHubItem = (%v, %v), want (true, nil)", changed, err)
	}

	// Second identical upsert must report unchanged.
	changed, err = s.UpsertGitHubItem(ctx, item)
	if err != nil || changed {
		t.Fatalf("second UpsertGitHubItem = (%v, %v), want (false, nil)", changed, err)
	}

	// Verify embed_github_item job was enqueued.
	job, err := s.ClaimNextJob(ctx)
	if err != nil || job == nil || job.JobType != "embed_github_item" || job.TargetID != item.ID {
		t.Fatalf("ClaimNextJob = %+v, err=%v", job, err)
	}
	if updated, err := s.UpdateGitHubItemEmbedding(ctx, item.ID, "", unitVec(1024, 3, 1.0)); err != nil || !updated {
		t.Fatalf("UpdateGitHubItemEmbedding = (%v, %v)", updated, err)
	}
	if err := s.CompleteJob(ctx, job.ID, job.LeaseOwner, job.Attempts); err != nil {
		t.Fatalf("CompleteJob: %v", err)
	}

	got, err := s.GetGitHubItem(ctx, item.ID)
	if err != nil || got.SubIssuesTotal != 8 || got.ParentNumber == nil || *got.ParentNumber != 33 {
		t.Fatalf("GetGitHubItem = %+v, err=%v", got, err)
	}

	// Verify unlabeled GitHub items (nil Labels slice) persist as empty TEXT[] instead of SQL NULL.
	unlabeled := store.GitHubItem{
		ID:              "rapira-rs/rapira#issue:99",
		RepoFullName:    "rapira-rs/rapira",
		Owner:           "rapira-rs",
		Project:         "rapira",
		Kind:            "issue",
		Number:          99,
		State:           "open",
		Title:           "Unlabeled roadmap issue",
		Body:            "Verify empty labels slice does not trigger SQLSTATE 23502.",
		Labels:          nil,
		URL:             "https://github.com/rapira-rs/rapira/issues/99",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}
	if changed, err := s.UpsertGitHubItem(ctx, unlabeled); err != nil || !changed {
		t.Fatalf("UpsertGitHubItem(nil labels) = (%v, %v), want (true, nil)", changed, err)
	}

	listed, err := s.ListGitHubItems(ctx, store.GitHubItemFilter{Owner: "rapira-rs", State: "open"})
	if err != nil || len(listed) != 2 || listed[0].ID != item.ID {
		t.Fatalf("ListGitHubItems = %+v, err=%v", listed, err)
	}

	// Verify hybrid search over github_items works through project alias ("core" -> "rapira-rs/rapira").
	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormHybrid,
		Text:        "AMQP Kafka broker transport trait",
		QueryVector: unitVec(1024, 3, 1.0),
		Kind:        "github",
		Project:     "core",
		Limit:       5,
	})
	if err != nil || len(hits) != 1 || hits[0].ID != item.ID || hits[0].URL != item.URL {
		t.Fatalf("SearchKnowledge(github, project=core) = %+v, err=%v", hits, err)
	}

	// Verify UpsertChatSession registers project_repos from RepoFullName.
	if _, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent:  "claude",
		ExternalID:   "chat-remote-1",
		Project:      "core-wt",
		RepoFullName: "rapira-rs/rapira",
		Title:        "Transport design",
		RawExcerpt:   "User: Design transport traits.\nAssistant: Keep request envelopes transport-agnostic.",
	}); err != nil {
		t.Fatalf("UpsertChatSession: %v", err)
	}
	wtRepos, err := s.ListReposForProject(ctx, "core-wt")
	if err != nil || len(wtRepos) != 1 || wtRepos[0].FullName != "rapira-rs/rapira" {
		t.Fatalf("ListReposForProject(core-wt) = %+v, err=%v", wtRepos, err)
	}
}

func TestUpsertGitHubItemClearsStaleEmbedding(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 12, 12, 0, 0, 0, time.UTC)
	if err := s.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}

	item := store.GitHubItem{
		ID:              "rustatian/krakozhia#issue:55",
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "issue",
		Number:          55,
		State:           "open",
		Title:           "Original alpha transport title",
		Body:            "Original alpha body.",
		URL:             "https://github.com/rustatian/krakozhia/issues/55",
		GitHubCreatedAt: now.Add(-time.Hour),
		GitHubUpdatedAt: now,
	}
	if changed, err := s.UpsertGitHubItem(ctx, item); err != nil || !changed {
		t.Fatalf("UpsertGitHubItem v1 = (%v, %v)", changed, err)
	}
	v1Stored, err := s.GetGitHubItem(ctx, item.ID)
	if err != nil {
		t.Fatalf("GetGitHubItem v1: %v", err)
	}
	vec1 := unitVec(1024, 5, 1.0)
	if updated, err := s.UpdateGitHubItemEmbedding(ctx, item.ID, v1Stored.ContentHash, vec1); err != nil || !updated {
		t.Fatalf("UpdateGitHubItemEmbedding v1 = (%v, %v)", updated, err)
	}
	// Complete initial embed job so we can observe re-queuing after edit and failed refresh.
	if j, err := s.ClaimNextJob(ctx); err != nil || j == nil {
		t.Fatalf("ClaimNextJob v1 = (%+v, %v)", j, err)
	} else if err := s.CompleteJob(ctx, j.ID, j.LeaseOwner, j.Attempts); err != nil {
		t.Fatalf("CompleteJob v1: %v", err)
	}

	// Edit title/body; embedding must be cleared until a fresh vector is computed.
	item.Title = "Completely renamed beta billing title"
	item.Body = "Completely different beta billing body."
	item.GitHubUpdatedAt = now.Add(time.Minute)
	if changed, err := s.UpsertGitHubItem(ctx, item); err != nil || !changed {
		t.Fatalf("UpsertGitHubItem v2 = (%v, %v)", changed, err)
	}
	v2Stored, err := s.GetGitHubItem(ctx, item.ID)
	if err != nil {
		t.Fatalf("GetGitHubItem v2: %v", err)
	}

	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormVector,
		QueryVector: vec1,
		Kind:        "github",
		Project:     "krakozhia",
		Limit:       5,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge semantic after edit: %v", err)
	}
	if len(hits) != 0 {
		t.Fatalf("edited item still matched stale v1 embedding: %+v", hits)
	}

	// Exhaust the v2 embed_github_item job; unchanged re-upsert must re-queue because embedding is NULL.
	for range 5 {
		j, err := s.ClaimNextJob(ctx)
		if err != nil || j == nil || j.JobType != "embed_github_item" {
			t.Fatalf("ClaimNextJob v2 fail = (%+v, %v)", j, err)
		}
		if err := s.FailJob(ctx, j.ID, j.LeaseOwner, j.Attempts, "embed outage", 0); err != nil {
			t.Fatalf("FailJob v2: %v", err)
		}
	}
	if changed, err := s.UpsertGitHubItem(ctx, item); err != nil || changed {
		t.Fatalf("unchanged UpsertGitHubItem after failed refresh = (%v, %v)", changed, err)
	}
	pendingJobs, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Status: "pending", Limit: 10})
	if err != nil || len(pendingJobs) != 1 || pendingJobs[0].JobType != "embed_github_item" {
		t.Fatalf("expected re-queued embed_github_item after failed refresh, got %+v, err=%v", pendingJobs, err)
	}

	// Reverse-order embedding completion: v2 writes first, then late v1 write must be rejected.
	vec2 := unitVec(1024, 9, 1.0)
	if updated, err := s.UpdateGitHubItemEmbedding(ctx, item.ID, v2Stored.ContentHash, vec2); err != nil || !updated {
		t.Fatalf("UpdateGitHubItemEmbedding v2 = (%v, %v)", updated, err)
	}
	if updated, err := s.UpdateGitHubItemEmbedding(ctx, item.ID, v1Stored.ContentHash, vec1); err != nil || updated {
		t.Fatalf("stale UpdateGitHubItemEmbedding v1 = (%v, %v), want (false, nil)", updated, err)
	}

	hitsV2, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormVector,
		QueryVector: vec2,
		Kind:        "github",
		Project:     "krakozhia",
		Limit:       5,
	})
	if err != nil || len(hitsV2) != 1 || hitsV2[0].ID != item.ID {
		t.Fatalf("SearchKnowledge v2 = (%+v, %v), want %q", hitsV2, err, item.ID)
	}
	hitsOld, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormVector,
		QueryVector: vec1,
		Kind:        "github",
		Project:     "krakozhia",
		Limit:       5,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge old vec after v2: %v", err)
	}
	for _, h := range hitsOld {
		if h.ID == item.ID && h.Distance != nil && *h.Distance < 0.5 {
			t.Fatalf("stale v1 vector overwrote v2 embedding: %+v", h)
		}
	}
}

func TestCloseMissingOpenGitHubItems(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 12, 15, 0, 0, 0, time.UTC)
	if err := s.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}

	seed := []store.GitHubItem{
		{ID: "rustatian/krakozhia#pr:1", RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 1, State: "open", Title: "Still open PR", Body: "Open.", URL: "https://example.com/1", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{ID: "rustatian/krakozhia#pr:2", RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 2, State: "draft", Title: "Vanished draft PR", Body: "Draft.", URL: "https://example.com/2", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{ID: "rustatian/krakozhia#pr:3", RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 3, State: "merged", Title: "Already merged PR", Body: "Merged.", URL: "https://example.com/3", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{ID: "rustatian/krakozhia#issue:4", RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "issue", Number: 4, State: "open", Title: "Open issue untouched by PR reconcile", Body: "Issue.", URL: "https://example.com/4", GitHubCreatedAt: now, GitHubUpdatedAt: now},
	}
	for _, it := range seed {
		if _, err := s.UpsertGitHubItem(ctx, it); err != nil {
			t.Fatalf("UpsertGitHubItem %s: %v", it.ID, err)
		}
		if ok, err := s.UpdateGitHubItemEmbedding(ctx, it.ID, "", unitVec(1024, 2, 1.0)); err != nil || !ok {
			t.Fatalf("UpdateGitHubItemEmbedding %s = (%v, %v)", it.ID, ok, err)
		}
	}

	closed, err := s.CloseMissingOpenGitHubItems(ctx, "rustatian/krakozhia", "pr", []string{"rustatian/krakozhia#pr:1"})
	if err != nil || closed != 1 {
		t.Fatalf("CloseMissingOpenGitHubItems = (%d, %v), want (1, nil)", closed, err)
	}

	for _, want := range []struct {
		id    string
		state string
	}{
		{"rustatian/krakozhia#pr:1", "open"},
		{"rustatian/krakozhia#pr:2", "closed"},
		{"rustatian/krakozhia#pr:3", "merged"},
		{"rustatian/krakozhia#issue:4", "open"},
	} {
		got, err := s.GetGitHubItem(ctx, want.id)
		if err != nil || got.State != want.state {
			t.Fatalf("item %s = (%q, %v), want %q", want.id, got.State, err, want.state)
		}
	}

	// Reconciled PR #2 must have its stale embedding cleared.
	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormVector,
		QueryVector: unitVec(1024, 2, 1.0),
		Kind:        "github",
		Project:     "krakozhia",
		Limit:       10,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge: %v", err)
	}
	for _, h := range hits {
		if h.ID == "rustatian/krakozhia#pr:2" {
			t.Fatalf("reconciled PR #2 still retained stale embedding in vector search")
		}
	}
}
