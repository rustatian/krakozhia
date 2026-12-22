package store_test

import (
	"errors"
	"slices"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestRecomputeChecksRollup(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name        string
		runs        []store.GitHubCheckRun
		wantState   string
		wantPassed  int
		wantFailed  int
		wantPending int
	}{
		{
			name:        "empty runs",
			runs:        nil,
			wantState:   "",
			wantPassed:  0,
			wantFailed:  0,
			wantPending: 0,
		},
		{
			name: "passed conclusions",
			runs: []store.GitHubCheckRun{
				{Status: "completed", Conclusion: "success"},
				{Status: "completed", Conclusion: "neutral"},
				{Status: "completed", Conclusion: "skipped"},
				{Status: "success"},
			},
			wantState:  "success",
			wantPassed: 4,
		},
		{
			name: "pending beats passed",
			runs: []store.GitHubCheckRun{
				{Status: "completed", Conclusion: "success"},
				{Status: "queued"},
				{Status: "in_progress"},
				{Status: "pending"},
			},
			wantState:   "pending",
			wantPassed:  1,
			wantPending: 3,
		},
		{
			name: "failed beats pending and passed",
			runs: []store.GitHubCheckRun{
				{Status: "completed", Conclusion: "success"},
				{Status: "in_progress"},
				{Status: "completed", Conclusion: "failure"},
				{Status: "completed", Conclusion: "timed_out"},
				{Status: "completed", Conclusion: "cancelled"},
				{Status: "completed", Conclusion: "action_required"},
				{Status: "error"},
				{Status: "failure"},
			},
			wantState:   "failure",
			wantPassed:  1,
			wantPending: 1,
			wantFailed:  6,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			state, passed, failed, pending := store.RecomputeChecksRollup(tc.runs)
			if state != tc.wantState || passed != tc.wantPassed || failed != tc.wantFailed || pending != tc.wantPending {
				t.Fatalf("RecomputeChecksRollup() = (%q, %d, %d, %d), want (%q, %d, %d, %d)",
					state, passed, failed, pending, tc.wantState, tc.wantPassed, tc.wantFailed, tc.wantPending)
			}
		})
	}
}

func TestGitHubInstallationsAndRepoLive(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 22, 10, 0, 0, 0, time.UTC)
	if err := s.UpsertGitHubInstallation(ctx, store.GitHubInstallation{
		ID:           101,
		AccountLogin: "rapira-rs",
		AccountType:  "Organization",
	}); err != nil {
		t.Fatalf("UpsertGitHubInstallation org: %v", err)
	}
	if err := s.UpsertGitHubInstallation(ctx, store.GitHubInstallation{
		ID:           202,
		AccountLogin: "rustatian",
		AccountType:  "User",
	}); err != nil {
		t.Fatalf("UpsertGitHubInstallation user: %v", err)
	}

	suspended := now.Add(-time.Hour)
	removed := now
	if err := s.MarkGitHubInstallationRemoved(ctx, 202, &suspended, &removed); err != nil {
		t.Fatalf("MarkGitHubInstallationRemoved: %v", err)
	}

	active, err := s.ListGitHubInstallations(ctx, false)
	if err != nil || len(active) != 1 || active[0].ID != 101 {
		t.Fatalf("ListGitHubInstallations(false) = (%+v, %v), want only 101", active, err)
	}
	all, err := s.ListGitHubInstallations(ctx, true)
	if err != nil || len(all) != 2 {
		t.Fatalf("ListGitHubInstallations(true) = (%+v, %v), want 2 rows", all, err)
	}

	instID := int64(101)
	relAt := now.Add(-24 * time.Hour)
	hookAt := now
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:         "rapira-rs/rapira-rs.github.io",
		Owner:            "rapira-rs",
		Name:             "rapira-rs.github.io",
		Project:          "rapira",
		Description:      "Documentation site",
		InstallationID:   &instID,
		DefaultBranch:    "main",
		HTMLURL:          "https://github.com/rapira-rs/rapira-rs.github.io",
		Visibility:       "public",
		Topics:           []string{"docs", "rust"},
		PrimaryLanguage:  "TypeScript",
		StargazersCount:  12,
		ForksCount:       3,
		LatestReleaseTag: "v0.12.0",
		LatestReleaseAt:  &relAt,
		LastWebhookAt:    &hookAt,
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive initial: %v", err)
	}

	// Empty Project and release metadata on a later repo webhook must preserve stored values.
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:        "rapira-rs/rapira-rs.github.io",
		Description:     "Updated docs site",
		StargazersCount: 15,
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive partial: %v", err)
	}

	got, err := s.GetGitHubRepo(ctx, "rapira-rs/rapira-rs.github.io")
	if err != nil {
		t.Fatalf("GetGitHubRepo: %v", err)
	}
	if got.Project != "rapira" || got.LatestReleaseTag != "v0.12.0" || got.DefaultBranch != "main" || got.StargazersCount != 15 || got.InstallationID == nil || *got.InstallationID != 101 {
		t.Fatalf("unexpected repo after partial live upsert: %+v", got)
	}

	repos, err := s.ListGitHubRepos(ctx, store.GitHubRepoFilter{Owner: "RAPIRA-RS", Project: "rapira", Query: "docs"})
	if err != nil || len(repos) != 1 || repos[0].FullName != got.FullName {
		t.Fatalf("ListGitHubRepos = (%+v, %v), want %s", repos, err, got.FullName)
	}

	// Wrong installation ID must not clear the stored installation.
	if err := s.ClearRepoInstallation(ctx, got.FullName, 999); err != nil {
		t.Fatalf("ClearRepoInstallation wrong id: %v", err)
	}
	if stillSet, err := s.GetGitHubRepo(ctx, got.FullName); err != nil || stillSet.InstallationID == nil || *stillSet.InstallationID != 101 {
		t.Fatalf("expected installation_id 101 retained, got (%+v, %v)", stillSet, err)
	}
	if err := s.ClearRepoInstallation(ctx, got.FullName, 101); err != nil {
		t.Fatalf("ClearRepoInstallation: %v", err)
	}
	if cleared, err := s.GetGitHubRepo(ctx, got.FullName); err != nil || cleared.InstallationID != nil {
		t.Fatalf("expected installation_id cleared, got (%+v, %v)", cleared, err)
	}
}

func TestGitHubLiveRollupsAndPreservation(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 22, 11, 0, 0, 0, time.UTC)
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive: %v", err)
	}

	parent := 10
	seeded := store.GitHubItem{
		ID:                 "rustatian/krakozhia#issue:42",
		RepoFullName:       "rustatian/krakozhia",
		Owner:              "rustatian",
		Project:            "krakozhia",
		Kind:               "issue",
		Number:             42,
		State:              "open",
		IssueType:          "Bug",
		Title:              "Webhook race on reconnect",
		Body:               "Repro steps included.",
		Labels:             []string{"bug", "webhooks"},
		MilestoneTitle:     "v1.2",
		ParentNumber:       &parent,
		SubIssuesTotal:     3,
		SubIssuesCompleted: 1,
		URL:                "https://github.com/rustatian/krakozhia/issues/42",
		GitHubCreatedAt:    now.Add(-2 * time.Hour),
		GitHubUpdatedAt:    now.Add(-time.Hour),
	}
	if changed, err := s.UpsertGitHubItem(ctx, seeded); err != nil || !changed {
		t.Fatalf("seed UpsertGitHubItem = (%v, %v), want (true, nil)", changed, err)
	}
	seededStored, err := s.GetGitHubItem(ctx, seeded.ID)
	if err != nil {
		t.Fatalf("GetGitHubItem seeded: %v", err)
	}
	drainAllJobs(t, s)

	// Re-deliver unchanged content via webhook without GraphQL-only fields.
	unchangedWebhook := seeded
	unchangedWebhook.IssueType = ""
	unchangedWebhook.ParentNumber = nil
	unchangedWebhook.SubIssuesTotal = 0
	unchangedWebhook.SubIssuesCompleted = 0
	res, err := s.UpsertGitHubItemFromWebhook(ctx, unchangedWebhook, true)
	if err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook unchanged: %v", err)
	}
	if res.Item.ContentHash != seededStored.ContentHash {
		t.Fatalf("content_hash drifted: got %q, want %q", res.Item.ContentHash, seededStored.ContentHash)
	}
	if res.Item.IssueType != "Bug" || res.Item.ParentNumber == nil || *res.Item.ParentNumber != 10 || res.Item.SubIssuesTotal != 3 || res.Item.SubIssuesCompleted != 1 {
		t.Fatalf("GraphQL fields lost on unchanged webhook: %+v", res.Item)
	}
	if pending := countPendingEmbedJobs(t, s); pending != 0 {
		t.Fatalf("expected 0 embed jobs on unchanged webhook, got %d", pending)
	}

	// Update title/state via webhook while omitting GraphQL-only fields; all 4 must survive.
	updatedWebhook := unchangedWebhook
	updatedWebhook.Title = "Webhook race on reconnect (fixed)"
	updatedWebhook.State = "closed"
	updatedWebhook.GitHubUpdatedAt = now
	res, err = s.UpsertGitHubItemFromWebhook(ctx, updatedWebhook, true)
	if err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook title/state update: %v", err)
	}
	if !res.Changed || !res.OpenCountsChanged {
		t.Fatalf("expected Changed=true and OpenCountsChanged=true, got %+v", res)
	}
	if res.Item.IssueType != "Bug" || res.Item.ParentNumber == nil || *res.Item.ParentNumber != 10 || res.Item.SubIssuesTotal != 3 || res.Item.SubIssuesCompleted != 1 {
		t.Fatalf("GraphQL fields lost on updated webhook: %+v", res.Item)
	}
	wantHashItem := updatedWebhook
	wantHashItem.IssueType = "Bug"
	wantHashItem.ParentNumber = &parent
	wantHashItem.SubIssuesTotal = 3
	wantHashItem.SubIssuesCompleted = 1
	if want := store.HashGitHubItem(wantHashItem); res.Item.ContentHash != want {
		t.Fatalf("hash = %q, want %q", res.Item.ContentHash, want)
	}
	drainAllJobs(t, s)

	// Open a PR and verify repo open counts and comment/review rollups.
	prRes, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "pr",
		Number:          77,
		State:           "open",
		Title:           "feat: add live store",
		Body:            "PR body",
		HeadRef:         "feat/live",
		HeadSHA:         "sha-pr-77",
		BaseRef:         "main",
		URL:             "https://github.com/rustatian/krakozhia/pull/77",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}, true)
	if err != nil || !prRes.OpenCountsChanged {
		t.Fatalf("UpsertGitHubItemFromWebhook PR = (%+v, %v)", prRes, err)
	}
	drainAllJobs(t, s)

	// Draft PR also counts toward open_prs_count.
	if _, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "pr",
		Number:          78,
		State:           "draft",
		IsDraft:         true,
		Title:           "wip: draft PR",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}, true); err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook draft PR: %v", err)
	}
	drainAllJobs(t, s)

	repo, err := s.GetGitHubRepo(ctx, "rustatian/krakozhia")
	if err != nil || repo.OpenIssuesCount != 0 || repo.OpenPRsCount != 2 {
		t.Fatalf("repo counts = (issues=%d, prs=%d, err=%v), want (0, 2, nil)", repo.OpenIssuesCount, repo.OpenPRsCount, err)
	}

	// Issue comment increments comment_count with zero embed jobs.
	created, count, decision, err := s.UpsertGitHubComment(ctx, store.GitHubComment{
		ItemID:          prRes.Item.ID,
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "issue",
		GitHubID:        1,
		AuthorLogin:     "alice",
		Body:            "Looks promising",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	})
	if err != nil || !created || count != 1 || decision != "" {
		t.Fatalf("issue comment upsert = (%v, %d, %q, %v), want (true, 1, \"\", nil)", created, count, decision, err)
	}

	// Updating same comment returns created=false and preserves count.
	created, count, decision, err = s.UpsertGitHubComment(ctx, store.GitHubComment{
		ItemID:          prRes.Item.ID,
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "issue",
		GitHubID:        1,
		AuthorLogin:     "alice",
		Body:            "Looks very promising",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(time.Minute),
	})
	if err != nil || created || count != 1 || decision != "" {
		t.Fatalf("issue comment update = (%v, %d, %q, %v), want (false, 1, \"\", nil)", created, count, decision, err)
	}

	// Empty-body APPROVED review sets review_decision without inflating comment_count.
	created, count, decision, err = s.UpsertGitHubComment(ctx, store.GitHubComment{
		ItemID:          prRes.Item.ID,
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "review",
		GitHubID:        2,
		AuthorLogin:     "alice",
		ReviewState:     "APPROVED",
		Body:            "",
		GitHubCreatedAt: now.Add(2 * time.Minute),
		GitHubUpdatedAt: now.Add(2 * time.Minute),
	})
	if err != nil || !created || count != 1 || decision != "approved" {
		t.Fatalf("approved review upsert = (%v, %d, %q, %v), want (true, 1, \"approved\", nil)", created, count, decision, err)
	}

	// CHANGES_REQUESTED review with body beats APPROVED and increments comment_count.
	created, count, decision, err = s.UpsertGitHubComment(ctx, store.GitHubComment{
		ItemID:          prRes.Item.ID,
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "review",
		GitHubID:        3,
		AuthorLogin:     "bob",
		ReviewState:     "CHANGES_REQUESTED",
		Body:            "Please handle timeout",
		GitHubCreatedAt: now.Add(3 * time.Minute),
		GitHubUpdatedAt: now.Add(3 * time.Minute),
	})
	if err != nil || !created || count != 2 || decision != "changes_requested" {
		t.Fatalf("changes_requested review upsert = (%v, %d, %q, %v), want (true, 2, \"changes_requested\", nil)", created, count, decision, err)
	}

	// Inline thread resolution toggle.
	if _, _, _, err := s.UpsertGitHubComment(ctx, store.GitHubComment{
		ItemID:          prRes.Item.ID,
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "review_inline",
		GitHubID:        4,
		ThreadID:        "PRRT_1",
		AuthorLogin:     "bob",
		Body:            "Inline note",
		Path:            "internal/store/github_live.go",
		Line:            new(42),
		Side:            "RIGHT",
		GitHubCreatedAt: now.Add(4 * time.Minute),
		GitHubUpdatedAt: now.Add(4 * time.Minute),
	}); err != nil {
		t.Fatalf("inline comment upsert: %v", err)
	}
	itemID, resolvedRows, err := s.SetReviewThreadResolved(ctx, "PRRT_1", nil, true)
	if err != nil || itemID != prRes.Item.ID || resolvedRows != 1 {
		t.Fatalf("SetReviewThreadResolved = (%q, %d, %v), want (%q, 1, nil)", itemID, resolvedRows, err, prRes.Item.ID)
	}

	// Delete CHANGES_REQUESTED review; decision must fall back to approved.
	delItemID, count, decision, err := s.DeleteGitHubComment(ctx, "rustatian/krakozhia#review:3")
	if err != nil || delItemID != prRes.Item.ID || count != 2 || decision != "approved" {
		t.Fatalf("DeleteGitHubComment = (%q, %d, %q, %v), want (%q, 2, \"approved\", nil)", delItemID, count, decision, err, prRes.Item.ID)
	}

	// Dismissing alice's approval clears review_decision.
	_, count, decision, err = s.UpsertGitHubComment(ctx, store.GitHubComment{
		ItemID:          prRes.Item.ID,
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "review",
		GitHubID:        5,
		AuthorLogin:     "alice",
		ReviewState:     "DISMISSED",
		Body:            "",
		GitHubCreatedAt: now.Add(5 * time.Minute),
		GitHubUpdatedAt: now.Add(5 * time.Minute),
	})
	if err != nil || count != 2 || decision != "" {
		t.Fatalf("dismissed review = (%d, %q, %v), want (2, \"\", nil)", count, decision, err)
	}

	if pending := countPendingEmbedJobs(t, s); pending != 0 {
		t.Fatalf("comments/reviews enqueued %d embed_github_item jobs, want 0", pending)
	}

	// CloseMissingOpenGitHubItems updates open_prs_count.
	if closed, err := s.CloseMissingOpenGitHubItems(ctx, "rustatian/krakozhia", "pr", []string{prRes.Item.ID}); err != nil || closed != 1 {
		t.Fatalf("CloseMissingOpenGitHubItems = (%d, %v), want (1, nil)", closed, err)
	}
	repo, err = s.GetGitHubRepo(ctx, "rustatian/krakozhia")
	if err != nil || repo.OpenPRsCount != 1 {
		t.Fatalf("repo.OpenPRsCount after CloseMissingOpenGitHubItems = (%d, %v), want 1", repo.OpenPRsCount, err)
	}
}

func TestGitHubCheckRunsOutOfOrderAndHeadSHAChange(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName: "rapira-rs/rapira",
		Owner:    "rapira-rs",
		Name:     "rapira",
		Project:  "rapira",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive: %v", err)
	}

	// Insert check_run and commit_status BEFORE any PR exists.
	affected, err := s.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		ID:           "rapira-rs/rapira#check_run:1",
		RepoFullName: "rapira-rs/rapira",
		HeadSHA:      "sha-1",
		SourceKind:   "check_run",
		Name:         "cargo-test",
		AppName:      "GitHub Actions",
		Status:       "completed",
		Conclusion:   "success",
		UpdatedAt:    now,
	})
	if err != nil || len(affected) != 0 {
		t.Fatalf("early check_run = (%v, %v), want (empty, nil)", affected, err)
	}
	affected, err = s.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		RepoFullName: "rapira-rs/rapira",
		HeadSHA:      "sha-1",
		SourceKind:   "commit_status",
		Name:         "ci/clippy",
		Status:       "pending",
		UpdatedAt:    now,
	})
	if err != nil || len(affected) != 0 {
		t.Fatalf("early commit_status = (%v, %v), want (empty, nil)", affected, err)
	}

	// Insert PR with head_sha=sha-1; rollup must pick up both existing checks.
	prRes, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rapira-rs/rapira",
		Owner:           "rapira-rs",
		Project:         "rapira",
		Kind:            "pr",
		Number:          12,
		State:           "open",
		Title:           "feat: fast parser",
		HeadSHA:         "sha-1",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}, true)
	if err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook PR sha-1: %v", err)
	}
	if !prRes.CheckRollupChanged || prRes.Item.ChecksState != "pending" || prRes.Item.ChecksPassed != 1 || prRes.Item.ChecksPending != 1 || prRes.Item.ChecksFailed != 0 {
		t.Fatalf("unexpected initial PR rollup: %+v", prRes)
	}
	drainAllJobs(t, s)

	// Add a failing check for sha-1; PR rollup switches to failure with zero embed jobs.
	affected, err = s.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		ID:           "rapira-rs/rapira#check_run:2",
		RepoFullName: "rapira-rs/rapira",
		HeadSHA:      "sha-1",
		SourceKind:   "check_run",
		Name:         "miri",
		Status:       "completed",
		Conclusion:   "failure",
		UpdatedAt:    now.Add(time.Minute),
	})
	if err != nil || !slices.Equal(affected, []string{prRes.Item.ID}) {
		t.Fatalf("failing check_run affected = (%v, %v), want [%s]", affected, err, prRes.Item.ID)
	}
	detail, err := s.GetGitHubItemDetail(ctx, prRes.Item.ID)
	if err != nil {
		t.Fatalf("GetGitHubItemDetail: %v", err)
	}
	if detail.Item.ChecksState != "failure" || detail.Item.ChecksFailed != 1 || detail.Item.ChecksPassed != 1 || detail.Item.ChecksPending != 1 || len(detail.CheckRuns) != 3 {
		t.Fatalf("unexpected detail rollup/checks: item=%+v len(checks)=%d", detail.Item, len(detail.CheckRuns))
	}
	if pending := countPendingEmbedJobs(t, s); pending != 0 {
		t.Fatalf("check_run enqueued %d embed_github_item jobs, want 0", pending)
	}

	// Update PR head_sha to sha-2 (no checks); rollup resets cleanly to empty 0/0/0.
	syncRes, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rapira-rs/rapira",
		Owner:           "rapira-rs",
		Project:         "rapira",
		Kind:            "pr",
		Number:          12,
		State:           "open",
		Title:           "feat: fast parser",
		HeadSHA:         "sha-2",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(2 * time.Minute),
	}, true)
	if err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook PR sha-2: %v", err)
	}
	if !syncRes.CheckRollupChanged || syncRes.Item.ChecksState != "" || syncRes.Item.ChecksPassed != 0 || syncRes.Item.ChecksFailed != 0 || syncRes.Item.ChecksPending != 0 {
		t.Fatalf("expected rollup reset on head_sha change, got %+v", syncRes)
	}
	if pending := countPendingEmbedJobs(t, s); pending != 0 {
		t.Fatalf("head_sha change enqueued %d embed_github_item jobs, want 0", pending)
	}

	// Two concurrent PRs sharing the same commit_status context must not collide.
	prA, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rapira-rs/rapira",
		Owner:           "rapira-rs",
		Project:         "rapira",
		Kind:            "pr",
		Number:          13,
		State:           "open",
		Title:           "feat: concurrent PR A",
		HeadSHA:         "sha-a",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(3 * time.Minute),
	}, true)
	if err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook PR sha-a: %v", err)
	}
	prB, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rapira-rs/rapira",
		Owner:           "rapira-rs",
		Project:         "rapira",
		Kind:            "pr",
		Number:          14,
		State:           "open",
		Title:           "feat: concurrent PR B",
		HeadSHA:         "sha-b",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(4 * time.Minute),
	}, true)
	if err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook PR sha-b: %v", err)
	}
	affectedA, err := s.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		RepoFullName: "rapira-rs/rapira",
		HeadSHA:      "sha-a",
		SourceKind:   "commit_status",
		Name:         "ci/clippy",
		Status:       "success",
		UpdatedAt:    now.Add(5 * time.Minute),
	})
	if err != nil || !slices.Equal(affectedA, []string{prA.Item.ID}) {
		t.Fatalf("commit_status sha-a affected = (%v, %v), want [%s]", affectedA, err, prA.Item.ID)
	}
	affectedB, err := s.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		RepoFullName: "rapira-rs/rapira",
		HeadSHA:      "sha-b",
		SourceKind:   "commit_status",
		Name:         "ci/clippy",
		Status:       "failure",
		UpdatedAt:    now.Add(6 * time.Minute),
	})
	if err != nil || !slices.Equal(affectedB, []string{prB.Item.ID}) {
		t.Fatalf("commit_status sha-b affected = (%v, %v), want [%s]", affectedB, err, prB.Item.ID)
	}
	// Upserting an explicit ID with a different head_sha must keep the row pinned to its original SHA.
	affectedPin, err := s.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		ID:           "rapira-rs/rapira#status:sha-a:ci/clippy",
		RepoFullName: "rapira-rs/rapira",
		HeadSHA:      "sha-b",
		SourceKind:   "commit_status",
		Name:         "ci/clippy",
		Status:       "pending",
		UpdatedAt:    now.Add(7 * time.Minute),
	})
	if err != nil || !slices.Equal(affectedPin, []string{prA.Item.ID}) {
		t.Fatalf("pinned commit_status update affected = (%v, %v), want [%s]", affectedPin, err, prA.Item.ID)
	}
	detailA, err := s.GetGitHubItemDetail(ctx, prA.Item.ID)
	if err != nil || detailA.Item.ChecksState != "pending" || detailA.Item.ChecksPending != 1 || len(detailA.CheckRuns) != 1 || detailA.CheckRuns[0].HeadSHA != "sha-a" {
		t.Fatalf("unexpected PR A detail after concurrent commit_status: item=%+v checks=%+v err=%v", detailA.Item, detailA.CheckRuns, err)
	}
	detailB, err := s.GetGitHubItemDetail(ctx, prB.Item.ID)
	if err != nil || detailB.Item.ChecksState != "failure" || detailB.Item.ChecksFailed != 1 || len(detailB.CheckRuns) != 1 || detailB.CheckRuns[0].HeadSHA != "sha-b" {
		t.Fatalf("unexpected PR B detail after concurrent commit_status: item=%+v checks=%+v err=%v", detailB.Item, detailB.CheckRuns, err)
	}
}

func TestGitHubWebhookDeliveryDedupAndPrune(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	if last, err := s.LastGitHubWebhookAt(ctx); err != nil || last != nil {
		t.Fatalf("LastGitHubWebhookAt empty = (%v, %v), want (nil, nil)", last, err)
	}

	now := time.Now().UTC().Truncate(time.Second)
	oldDelivery := now.Add(-15 * 24 * time.Hour)
	inserted, err := s.InsertWebhookDelivery(ctx, store.GitHubWebhookDelivery{
		DeliveryID:   "del-old",
		Event:        "ping",
		RepoFullName: "rustatian/krakozhia",
		ReceivedAt:   oldDelivery,
	})
	if err != nil || !inserted {
		t.Fatalf("first InsertWebhookDelivery old = (%v, %v), want (true, nil)", inserted, err)
	}
	inserted, err = s.InsertWebhookDelivery(ctx, store.GitHubWebhookDelivery{
		DeliveryID: "del-old",
		Event:      "ping",
	})
	if err != nil || inserted {
		t.Fatalf("duplicate InsertWebhookDelivery = (%v, %v), want (false, nil)", inserted, err)
	}
	if err := s.FinishWebhookDelivery(ctx, "del-old", ""); err != nil {
		t.Fatalf("FinishWebhookDelivery: %v", err)
	}

	inserted, err = s.InsertWebhookDelivery(ctx, store.GitHubWebhookDelivery{
		DeliveryID: "del-new",
		Event:      "pull_request",
		Action:     "opened",
		ReceivedAt: now,
	})
	if err != nil || !inserted {
		t.Fatalf("InsertWebhookDelivery new = (%v, %v), want (true, nil)", inserted, err)
	}
	if last, err := s.LastGitHubWebhookAt(ctx); err != nil || last == nil || !last.Equal(now) {
		t.Fatalf("LastGitHubWebhookAt = (%v, %v), want %v", last, err, now)
	}

	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive: %v", err)
	}
	if _, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "pr",
		Number:          5,
		State:           "open",
		Title:           "Open PR with old check run",
		HeadSHA:         "sha-open",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}, true); err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook open PR: %v", err)
	}

	oldCheck := now.Add(-31 * 24 * time.Hour)
	for _, cr := range []store.GitHubCheckRun{
		{ID: "rustatian/krakozhia#check_run:open", RepoFullName: "rustatian/krakozhia", HeadSHA: "sha-open", SourceKind: "check_run", Name: "kept-open-pr", Status: "completed", Conclusion: "success", UpdatedAt: oldCheck},
		{ID: "rustatian/krakozhia#check_run:orphan", RepoFullName: "rustatian/krakozhia", HeadSHA: "sha-orphan", SourceKind: "check_run", Name: "pruned-orphan", Status: "completed", Conclusion: "success", UpdatedAt: oldCheck},
		{ID: "rustatian/krakozhia#check_run:recent", RepoFullName: "rustatian/krakozhia", HeadSHA: "sha-orphan-new", SourceKind: "check_run", Name: "kept-recent", Status: "completed", Conclusion: "success", UpdatedAt: now},
	} {
		if _, err := s.UpsertGitHubCheckRun(ctx, cr); err != nil {
			t.Fatalf("UpsertGitHubCheckRun %s: %v", cr.ID, err)
		}
	}

	delRemoved, checksRemoved, err := s.PruneGitHubLiveData(ctx, now.Add(-14*24*time.Hour), now.Add(-30*24*time.Hour))
	if err != nil {
		t.Fatalf("PruneGitHubLiveData: %v", err)
	}
	if delRemoved != 1 || checksRemoved != 1 {
		t.Fatalf("PruneGitHubLiveData = (deliveries=%d, checks=%d), want (1, 1)", delRemoved, checksRemoved)
	}
	detail, err := s.GetGitHubItemDetail(ctx, "rustatian/krakozhia#pr:5")
	if err != nil || len(detail.CheckRuns) != 1 || detail.CheckRuns[0].Name != "kept-open-pr" {
		t.Fatalf("expected open PR check run preserved, got (%+v, %v)", detail.CheckRuns, err)
	}
}

func TestListWorkspaceProjectsGitHubCountsScopedToKB(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "kb-proj",
		Name:    "overview",
		DocType: "spec",
		Title:   "KB Project Overview",
		Content: "# KB Project\nDetails.",
	}); err != nil {
		t.Fatalf("SaveDocument: %v", err)
	}
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName: "rustatian/linked-repo",
		Owner:    "rustatian",
		Name:     "linked-repo",
		Project:  "kb-proj",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive linked: %v", err)
	}
	if err := s.UpsertProjectRepo(ctx, "kb-proj", "rustatian/linked-repo"); err != nil {
		t.Fatalf("UpsertProjectRepo: %v", err)
	}
	for _, it := range []store.GitHubItem{
		{RepoFullName: "rustatian/linked-repo", Owner: "rustatian", Project: "kb-proj", Kind: "pr", Number: 1, State: "open", Title: "Open PR", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{RepoFullName: "rustatian/linked-repo", Owner: "rustatian", Project: "kb-proj", Kind: "pr", Number: 2, State: "draft", IsDraft: true, Title: "Draft PR", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{RepoFullName: "rustatian/linked-repo", Owner: "rustatian", Project: "kb-proj", Kind: "pr", Number: 3, State: "closed", Title: "Closed PR", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{RepoFullName: "rustatian/linked-repo", Owner: "rustatian", Project: "kb-proj", Kind: "issue", Number: 4, State: "open", Title: "Open issue", GitHubCreatedAt: now, GitHubUpdatedAt: now},
	} {
		if _, err := s.UpsertGitHubItemFromWebhook(ctx, it, true); err != nil {
			t.Fatalf("UpsertGitHubItemFromWebhook %d: %v", it.Number, err)
		}
	}

	// Insert an unlinked installed repo and open PR via the webhook path (enqueues embed_github_item).
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName: "rustatian/unlinked-repo",
		Owner:    "rustatian",
		Name:     "unlinked-repo",
		Project:  "unlinked-repo",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive unlinked: %v", err)
	}
	if _, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/unlinked-repo",
		Owner:           "rustatian",
		Project:         "unlinked-repo",
		Kind:            "pr",
		Number:          9,
		State:           "open",
		Title:           "Unlinked PR",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}, true); err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook unlinked: %v", err)
	}

	projects, err := s.ListWorkspaceProjects(ctx)
	if err != nil {
		t.Fatalf("ListWorkspaceProjects: %v", err)
	}
	if len(projects) != 1 || projects[0].Project != "kb-proj" || projects[0].OpenPRs != 2 || projects[0].OpenIssues != 1 {
		t.Fatalf("ListWorkspaceProjects = %+v, want only kb-proj (open_prs=2, open_issues=1)", projects)
	}
}

func TestStoreStatsOpenGitHubPRs(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive: %v", err)
	}

	for _, it := range []store.GitHubItem{
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 1, State: "open", Title: "Open PR", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 2, State: "draft", IsDraft: true, Title: "Draft PR", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 3, State: "merged", Title: "Merged PR", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 4, State: "closed", Title: "Closed PR", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "issue", Number: 5, State: "open", Title: "Open issue", GitHubCreatedAt: now, GitHubUpdatedAt: now},
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "discussion", Number: 6, State: "open", Title: "Open discussion", GitHubCreatedAt: now, GitHubUpdatedAt: now},
	} {
		if _, err := s.UpsertGitHubItemFromWebhook(ctx, it, true); err != nil {
			t.Fatalf("UpsertGitHubItemFromWebhook %d: %v", it.Number, err)
		}
	}

	stats, err := s.Stats(ctx)
	if err != nil {
		t.Fatalf("Stats: %v", err)
	}
	if stats.GitHubItems != 6 || stats.OpenGitHubPRs != 2 {
		t.Fatalf("Stats = (GitHubItems=%d, OpenGitHubPRs=%d), want (6, 2)", stats.GitHubItems, stats.OpenGitHubPRs)
	}
}

func TestListGitHubItemsFiltersAndCommentFTS(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive: %v", err)
	}

	items := []store.GitHubItem{
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 1, State: "open", Title: "Open PR", GitHubCreatedAt: now, GitHubUpdatedAt: now.Add(-1 * time.Hour)},
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 2, State: "draft", IsDraft: true, Title: "Draft PR", GitHubCreatedAt: now, GitHubUpdatedAt: now.Add(-2 * time.Hour)},
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 3, State: "merged", Title: "Recent merged PR", GitHubCreatedAt: now, GitHubUpdatedAt: now.Add(-3 * 24 * time.Hour)},
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "pr", Number: 4, State: "merged", Title: "Old merged PR", GitHubCreatedAt: now, GitHubUpdatedAt: now.Add(-20 * 24 * time.Hour)},
		{RepoFullName: "rustatian/krakozhia", Owner: "rustatian", Project: "krakozhia", Kind: "issue", Number: 5, State: "open", Title: "Open issue", GitHubCreatedAt: now, GitHubUpdatedAt: now.Add(-3 * time.Hour)},
	}
	for _, it := range items {
		if _, err := s.UpsertGitHubItemFromWebhook(ctx, it, true); err != nil {
			t.Fatalf("UpsertGitHubItemFromWebhook %d: %v", it.Number, err)
		}
	}
	if _, _, _, err := s.UpsertGitHubComment(ctx, store.GitHubComment{
		ItemID:          "rustatian/krakozhia#issue:5",
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "issue",
		GitHubID:        501,
		AuthorLogin:     "alice",
		Body:            "Investigate zephyr-mutex-lock contention under load",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}); err != nil {
		t.Fatalf("UpsertGitHubComment: %v", err)
	}

	openItems, err := s.ListGitHubItems(ctx, store.GitHubItemFilter{State: "open"})
	if err != nil || len(openItems) != 3 {
		t.Fatalf("State=open len = %d, err=%v, want 3 (open PR, draft PR, open issue)", len(openItems), err)
	}

	allItems, err := s.ListGitHubItems(ctx, store.GitHubItemFilter{State: "all"})
	if err != nil || len(allItems) != 5 {
		t.Fatalf("State=all len = %d, err=%v, want 5", len(allItems), err)
	}

	since14d := now.Add(-14 * 24 * time.Hour)
	projectItems, err := s.ListGitHubItems(ctx, store.GitHubItemFilter{
		Project:                     "krakozhia",
		State:                       "open",
		IncludeRecentClosedPRsSince: &since14d,
	})
	if err != nil || len(projectItems) != 4 {
		t.Fatalf("IncludeRecentClosedPRsSince len = %d, err=%v, want 4", len(projectItems), err)
	}

	updatedAfter := now.Add(-2*time.Hour - 30*time.Minute)
	recentItems, err := s.ListGitHubItems(ctx, store.GitHubItemFilter{State: "all", UpdatedAfter: &updatedAfter})
	if err != nil || len(recentItems) != 2 {
		t.Fatalf("UpdatedAfter len = %d, err=%v, want 2", len(recentItems), err)
	}

	ftsItems, _, err := s.ListGitHubItemsPage(ctx, store.GitHubItemFilter{State: "all", Query: "zephyr-mutex-lock"})
	if err != nil || len(ftsItems) != 1 || ftsItems[0].ID != "rustatian/krakozhia#issue:5" {
		t.Fatalf("comment FTS Query = (%+v, %v), want issue:5", ftsItems, err)
	}

	// Cursor pagination must return non-overlapping complete pages.
	page1, cursor1, err := s.ListGitHubItemsPage(ctx, store.GitHubItemFilter{State: "all", Limit: 2})
	if err != nil || len(page1) != 2 || cursor1 == "" {
		t.Fatalf("page1 = (len=%d, cursor=%q, err=%v), want (2, non-empty, nil)", len(page1), cursor1, err)
	}
	page2, cursor2, err := s.ListGitHubItemsPage(ctx, store.GitHubItemFilter{State: "all", Limit: 2, Cursor: cursor1})
	if err != nil || len(page2) != 2 || cursor2 == "" {
		t.Fatalf("page2 = (len=%d, cursor=%q, err=%v), want (2, non-empty, nil)", len(page2), cursor2, err)
	}
	page3, cursor3, err := s.ListGitHubItemsPage(ctx, store.GitHubItemFilter{State: "all", Limit: 2, Cursor: cursor2})
	if err != nil || len(page3) != 1 || cursor3 != "" {
		t.Fatalf("page3 = (len=%d, cursor=%q, err=%v), want (1, empty, nil)", len(page3), cursor3, err)
	}
	seen := map[string]bool{}
	for _, it := range append(append(page1, page2...), page3...) {
		if seen[it.ID] {
			t.Fatalf("duplicate item %s across paginated results", it.ID)
		}
		seen[it.ID] = true
	}
	if _, _, err := s.ListGitHubItemsPage(ctx, store.GitHubItemFilter{Cursor: "not-a-valid-cursor"}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("invalid cursor err = %v, want ErrInvalidInput", err)
	}
}

func TestUpsertGitHubRepoLiveUnknownInstallationAndMilestones(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	unknownInstID := int64(999999)
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:       "rustatian/out-of-order",
		Owner:          "rustatian",
		Name:           "out-of-order",
		Project:        "out-of-order",
		InstallationID: &unknownInstID,
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive with unknown installation_id failed: %v", err)
	}
	repo, err := s.GetGitHubRepo(ctx, "rustatian/out-of-order")
	if err != nil {
		t.Fatalf("GetGitHubRepo: %v", err)
	}
	if repo.InstallationID != nil {
		t.Fatalf("InstallationID = %v, want nil for unknown installation", *repo.InstallationID)
	}

	knownInstID := int64(42)
	if err := s.UpsertGitHubInstallation(ctx, store.GitHubInstallation{
		ID:           knownInstID,
		AccountLogin: "rustatian",
		AccountType:  "User",
	}); err != nil {
		t.Fatalf("UpsertGitHubInstallation: %v", err)
	}
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:       "rustatian/out-of-order",
		Owner:          "rustatian",
		Name:           "out-of-order",
		Project:        "out-of-order",
		InstallationID: &knownInstID,
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive with known installation_id: %v", err)
	}
	// Updating with an unknown installation_id must preserve the existing valid installation_id.
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:       "rustatian/out-of-order",
		Owner:          "rustatian",
		Name:           "out-of-order",
		Project:        "out-of-order",
		InstallationID: &unknownInstID,
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive with unknown installation_id on conflict: %v", err)
	}
	repo, err = s.GetGitHubRepo(ctx, "rustatian/out-of-order")
	if err != nil {
		t.Fatalf("GetGitHubRepo after conflict: %v", err)
	}
	if repo.InstallationID == nil || *repo.InstallationID != knownInstID {
		t.Fatalf("InstallationID after conflict = %v, want %d", repo.InstallationID, knownInstID)
	}

	// Single-row milestone upsert and delete preserve sibling rows.
	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	if err := s.UpsertGitHubMilestone(ctx, store.GitHubMilestone{
		RepoFullName: "rustatian/out-of-order",
		Number:       1,
		Title:        "v1.0",
		State:        "open",
		UpdatedAt:    now,
	}); err != nil {
		t.Fatalf("UpsertGitHubMilestone 1: %v", err)
	}
	if err := s.UpsertGitHubMilestone(ctx, store.GitHubMilestone{
		RepoFullName: "rustatian/out-of-order",
		Number:       2,
		Title:        "v2.0",
		State:        "open",
		UpdatedAt:    now,
	}); err != nil {
		t.Fatalf("UpsertGitHubMilestone 2: %v", err)
	}
	if err := s.UpsertGitHubMilestone(ctx, store.GitHubMilestone{
		RepoFullName: "rustatian/out-of-order",
		Number:       1,
		Title:        "v1.0 final",
		State:        "closed",
		UpdatedAt:    now.Add(time.Minute),
	}); err != nil {
		t.Fatalf("UpsertGitHubMilestone 1 update: %v", err)
	}
	if err := s.DeleteGitHubMilestone(ctx, "rustatian/out-of-order", 2); err != nil {
		t.Fatalf("DeleteGitHubMilestone 2: %v", err)
	}
	// Deleting a missing milestone is idempotent.
	if err := s.DeleteGitHubMilestone(ctx, "rustatian/out-of-order", 99); err != nil {
		t.Fatalf("DeleteGitHubMilestone missing: %v", err)
	}
	ms, err := s.ListGitHubMilestones(ctx, "rustatian/out-of-order")
	if err != nil {
		t.Fatalf("ListGitHubMilestones: %v", err)
	}
	if len(ms) != 1 || ms[0].Number != 1 || ms[0].Title != "v1.0 final" || ms[0].State != "closed" {
		t.Fatalf("milestones = %+v, want single closed milestone #1 v1.0 final", ms)
	}
}

func TestGitHubLiveThreadBindingOscillationAndFilters(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	if err := s.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive: %v", err)
	}

	// Missing repo FK on UpsertGitHubCheckRun maps to ErrNotFound.
	if _, err := s.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		ID:           "missing/repo#check_run:1",
		RepoFullName: "missing/repo",
		HeadSHA:      "sha-missing",
		SourceKind:   "check_run",
		Name:         "ci",
		Status:       "queued",
		UpdatedAt:    now,
	}); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("UpsertGitHubCheckRun missing repo err = %v, want ErrNotFound", err)
	}

	// Insert PR and verify ContentChanged vs metadata-only change.
	prRes, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "pr",
		Number:          90,
		State:           "open",
		Title:           "Thread persistence",
		Body:            "Initial body",
		HeadSHA:         "sha-1",
		ReviewDecision:  "review_required",
		CommentCount:    3,
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}, false)
	if err != nil {
		t.Fatalf("insert PR: %v", err)
	}
	if !prRes.Changed || !prRes.ContentChanged {
		t.Fatalf("insert PR result = %+v, want Changed=true ContentChanged=true", prRes)
	}

	// Metadata-only update (head_sha) keeps ContentChanged=false and preserves review_required + comment_count=3 on webhook.
	metaRes, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "pr",
		Number:          90,
		State:           "open",
		Title:           "Thread persistence",
		Body:            "Initial body",
		HeadSHA:         "sha-2",
		CommentCount:    1,
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(time.Minute),
	}, true)
	if err != nil {
		t.Fatalf("webhook meta update: %v", err)
	}
	if !metaRes.Changed || metaRes.ContentChanged {
		t.Fatalf("meta update result = %+v, want Changed=true ContentChanged=false", metaRes)
	}
	if metaRes.Item.ReviewDecision != "review_required" || metaRes.Item.CommentCount != 3 {
		t.Fatalf("webhook meta update lost review_decision/comment_count: %+v", metaRes.Item)
	}

	// Reconciler (preserveGraphQLFields=false) clears review_required when incoming ReviewDecision is empty,
	// while still preserving stored CommentCount > 0.
	recRes, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "pr",
		Number:          90,
		State:           "open",
		Title:           "Thread persistence",
		Body:            "Initial body",
		HeadSHA:         "sha-2",
		CommentCount:    1,
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(2 * time.Minute),
	}, false)
	if err != nil {
		t.Fatalf("reconciler review_required clear: %v", err)
	}
	if recRes.Item.ReviewDecision != "" || recRes.Item.CommentCount != 3 {
		t.Fatalf("reconciler item = %+v, want review_decision=\"\" and comment_count=3", recRes.Item)
	}

	// Reconciler preserves non-review_required decision (approved) when incoming ReviewDecision is empty.
	if _, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "pr",
		Number:          90,
		State:           "open",
		Title:           "Thread persistence",
		Body:            "Initial body",
		HeadSHA:         "sha-2",
		ReviewDecision:  "approved",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(3 * time.Minute),
	}, false); err != nil {
		t.Fatalf("set approved: %v", err)
	}
	keepApproved, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "pr",
		Number:          90,
		State:           "open",
		Title:           "Thread persistence",
		Body:            "Initial body",
		HeadSHA:         "sha-2",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(4 * time.Minute),
	}, false)
	if err != nil || keepApproved.Item.ReviewDecision != "approved" {
		t.Fatalf("expected approved preserved, got (%+v, %v)", keepApproved.Item, err)
	}

	// Discussion category_changed updates IssueType even with preserveGraphQLFields=true,
	// while empty IssueType preserves the stored category.
	if _, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "discussion",
		Number:          12,
		State:           "open",
		IssueType:       "Ideas",
		Title:           "Category test",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}, true); err != nil {
		t.Fatalf("insert discussion: %v", err)
	}
	catChanged, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "discussion",
		Number:          12,
		State:           "open",
		IssueType:       "Q&A",
		Title:           "Category test",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(time.Minute),
	}, true)
	if err != nil || catChanged.Item.IssueType != "Q&A" {
		t.Fatalf("category_changed = (%q, %v), want Q&A", catChanged.Item.IssueType, err)
	}
	catKeep, err := s.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "discussion",
		Number:          12,
		State:           "open",
		IssueType:       "",
		Title:           "Category test",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(2 * time.Minute),
	}, true)
	if err != nil || catKeep.Item.IssueType != "Q&A" {
		t.Fatalf("empty IssueType overwrite = (%q, %v), want Q&A", catKeep.Item.IssueType, err)
	}

	// Inline comment starts with empty thread_id and is_resolved=false.
	inlineID := "rustatian/krakozhia#review_inline:901"
	if _, _, _, err := s.UpsertGitHubComment(ctx, store.GitHubComment{
		ID:              inlineID,
		ItemID:          prRes.Item.ID,
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "review_inline",
		GitHubID:        901,
		AuthorLogin:     "alice",
		Body:            "Original inline note",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}); err != nil {
		t.Fatalf("insert inline comment: %v", err)
	}

	// SetReviewThreadResolved binds by commentIDs and sets is_resolved=true.
	itemID, updated, err := s.SetReviewThreadResolved(ctx, "PRRT_bound", []string{inlineID}, true)
	if err != nil || itemID != prRes.Item.ID || updated != 1 {
		t.Fatalf("SetReviewThreadResolved bind = (%q, %d, %v), want (%q, 1, nil)", itemID, updated, err, prRes.Item.ID)
	}

	// Editing the inline comment without thread_id preserves both thread_id and is_resolved.
	if _, _, _, err := s.UpsertGitHubComment(ctx, store.GitHubComment{
		ID:              inlineID,
		ItemID:          prRes.Item.ID,
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "review_inline",
		GitHubID:        901,
		AuthorLogin:     "alice",
		Body:            "Edited inline note",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(time.Minute),
	}); err != nil {
		t.Fatalf("edit inline comment: %v", err)
	}
	detail, err := s.GetGitHubItemDetail(ctx, prRes.Item.ID)
	if err != nil || len(detail.Comments) != 1 {
		t.Fatalf("GetGitHubItemDetail comments = (%+v, %v), want 1 comment", detail.Comments, err)
	}
	if detail.Comments[0].ThreadID != "PRRT_bound" || !detail.Comments[0].IsResolved || detail.Comments[0].Body != "Edited inline note" {
		t.Fatalf("comment after edit lost thread state: %+v", detail.Comments[0])
	}

	// Explicitly providing thread_id updates is_resolved.
	if _, _, _, err := s.UpsertGitHubComment(ctx, store.GitHubComment{
		ID:              inlineID,
		ItemID:          prRes.Item.ID,
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "review_inline",
		GitHubID:        901,
		ThreadID:        "PRRT_bound",
		IsResolved:      false,
		AuthorLogin:     "alice",
		Body:            "Edited with thread",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now.Add(2 * time.Minute),
	}); err != nil {
		t.Fatalf("edit inline comment with thread_id: %v", err)
	}
	detail, err = s.GetGitHubItemDetail(ctx, prRes.Item.ID)
	if err != nil || detail.Comments[0].IsResolved {
		t.Fatalf("expected is_resolved=false when thread_id supplied, got (%+v, %v)", detail.Comments, err)
	}

	// Case-insensitive Owner and RepoFullName filtering on ListGitHubItemsPage.
	filtered, _, err := s.ListGitHubItemsPage(ctx, store.GitHubItemFilter{
		Owner:        "RUSTATIAN",
		RepoFullName: "RUSTATIAN/KRAKOZHIA",
		State:        "all",
	})
	if err != nil || len(filtered) != 2 {
		t.Fatalf("case-insensitive ListGitHubItemsPage = (len=%d, err=%v), want 2", len(filtered), err)
	}
}

func drainAllJobs(t *testing.T, s *store.Store) {
	t.Helper()
	ctx := t.Context()
	for {
		j, err := s.ClaimNextJob(ctx)
		if err != nil {
			t.Fatalf("ClaimNextJob: %v", err)
		}
		if j == nil {
			return
		}
		if _, err := s.CompleteJob(ctx, j.ID, j.LeaseOwner, j.Attempts); err != nil {
			t.Fatalf("CompleteJob: %v", err)
		}
	}
}

func countPendingEmbedJobs(t *testing.T, s *store.Store) int {
	t.Helper()
	jobs, err := s.ListEnrichmentJobs(t.Context(), store.EnrichmentJobFilter{Status: "pending", Limit: 50})
	if err != nil {
		t.Fatalf("ListEnrichmentJobs: %v", err)
	}
	count := 0
	for _, j := range jobs {
		if j.JobType == "embed_github_item" {
			count++
		}
	}
	return count
}
