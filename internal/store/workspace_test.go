package store_test

import (
	"errors"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestWorkspaceSummariesAndRecentActivity(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	// Blank IDs must return ErrInvalidInput rather than ErrNotFound.
	if _, err := s.GetReviewSummary(ctx, "   "); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("blank GetReviewSummary err = %v, want ErrInvalidInput", err)
	}
	if _, err := s.GetTutorialSummary(ctx, ""); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("blank GetTutorialSummary err = %v, want ErrInvalidInput", err)
	}

	// Empty project rows (possible on global learnings/resources) must be excluded from ListWorkspaceProjects.
	if _, err := s.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "global-res",
		Project:    "",
		Title:      "Global Resource",
		URL:        "https://example.com/global",
		WhenToRead: "Always",
	}); err != nil {
		t.Fatalf("SaveResource global: %v", err)
	}

	// Create records in a project with no chat_sessions rows.
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "solo-doc-proj",
		Name:    "design",
		DocType: "spec",
		Title:   "Solo Spec",
		Content: "# Solo Spec\nDetails",
	}); err != nil {
		t.Fatalf("SaveDocument: %v", err)
	}
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "solo-cand",
		Project:  "solo-doc-proj",
		Category: "engineering",
		Title:    "Candidate Rule",
		Content:  "Keep it simple.",
		Status:   store.LearningStatusCandidate,
	}); err != nil {
		t.Fatalf("SaveLearning candidate: %v", err)
	}
	if _, err := s.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project: "solo-doc-proj",
		Suite:   "parse",
		Metric:  "ns_op",
		Value:   42.5,
		Unit:    "ns/op",
		Status:  "kept",
	}); err != nil {
		t.Fatalf("RecordBenchmark: %v", err)
	}

	// Create notes, active/rejected learnings, chat_sessions, and resources in notes-proj.
	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID:       "notes-proj/debug",
		Project:  "notes-proj",
		NoteType: "debug",
		Name:     "Debug Note",
		Content:  "Check Postgres logs.",
	}); err != nil {
		t.Fatalf("UpsertNote: %v", err)
	}
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "notes-active",
		Project:  "notes-proj",
		Category: "engineering",
		Title:    "Active Rule",
		Content:  "Always test filters.",
		Status:   store.LearningStatusActive,
	}); err != nil {
		t.Fatalf("SaveLearning active: %v", err)
	}
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "notes-rejected",
		Project:  "notes-proj",
		Category: "engineering",
		Title:    "Rejected Rule",
		Content:  "Ignore.",
		Status:   store.LearningStatusRejected,
	}); err != nil {
		t.Fatalf("SaveLearning rejected: %v", err)
	}
	if _, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "claude",
		ExternalID:  "notes-chat-1",
		Project:     "notes-proj",
		Title:       "Notes Chat",
		RawExcerpt:  "User: hello\nAssistant: world",
	}); err != nil {
		t.Fatalf("UpsertChatSession: %v", err)
	}
	if _, err := s.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "notes-res",
		Project:    "notes-proj",
		Title:      "Notes Resource",
		URL:        "https://example.com/notes",
		WhenToRead: "Reading",
	}); err != nil {
		t.Fatalf("SaveResource project: %v", err)
	}

	// Create reviews (open vs approved) and an audit row to test context exclusion, comments, and JOINs.
	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "review-proj",
		Title:   "feat: test workspace summary",
		Files: []store.ReviewFileInput{
			{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"},
			{Path: "ctx.go", ChangeType: store.FileChangeContext, AfterContent: "package main\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview open: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     rev.ID,
		SummaryMD:    "Ready for audit.",
		ReadingOrder: []string{"main.go"},
	}); err != nil {
		t.Fatalf("SaveReviewNotes open: %v", err)
	}
	if _, err := s.AddReviewComment(ctx, &store.AddReviewCommentInput{
		ReviewID:  rev.ID,
		Author:    store.CommentAuthorHuman,
		FilePath:  "main.go",
		Side:      store.SideAfter,
		StartLine: 1,
		EndLine:   1,
		Body:      "Explain main",
	}); err != nil {
		t.Fatalf("AddReviewComment: %v", err)
	}
	if _, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID: rev.ID,
		Revision: 1,
		Mode:     store.AuditModeFull,
	}); err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	rs, err := s.GetReviewSummary(ctx, rev.ID)
	if err != nil {
		t.Fatalf("GetReviewSummary: %v", err)
	}
	if rs.ID != rev.ID || rs.FileCount != 1 || rs.OpenCommentCount != 1 || rs.AuditSummary == nil || rs.Project != "review-proj" {
		t.Fatalf("unexpected GetReviewSummary result: %+v", rs)
	}
	if _, err := s.GetReviewSummary(ctx, "rev_missing"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("missing GetReviewSummary err = %v, want ErrNotFound", err)
	}

	approvedRev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "review-proj",
		Title:   "feat: already approved",
		Files: []store.ReviewFileInput{
			{Path: "ok.go", ChangeType: store.FileChangeAdded, AfterContent: "package ok\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview approved: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     approvedRev.ID,
		SummaryMD:    "Ready.",
		ReadingOrder: []string{"ok.go"},
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}
	if _, err := s.UpdateReviewStatus(ctx, approvedRev.ID, store.ReviewStatusApproved, 1); err != nil {
		t.Fatalf("UpdateReviewStatus(APPROVED): %v", err)
	}

	// Create tutorials (active ready vs cancelled) with steps and open comment.
	tut, err := s.CreateTutorial(ctx, &store.CreateTutorialInput{
		Project: "review-proj",
		Title:   "Walkthrough",
	})
	if err != nil {
		t.Fatalf("CreateTutorial active: %v", err)
	}
	if _, err := s.ReplaceTutorialSteps(ctx, tut.ID, "", []store.TutorialStepUploadInput{
		{StepIndex: 0, Title: "Step 0", Files: []store.TutorialStepFileInput{{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "package a\n"}}},
		{StepIndex: 1, Title: "Step 1", Files: []store.TutorialStepFileInput{{Path: "b.go", ChangeType: store.FileChangeAdded, AfterContent: "package b\n"}}},
	}); err != nil {
		t.Fatalf("ReplaceTutorialSteps: %v", err)
	}
	if _, err := s.SetTutorialStepCompleted(ctx, tut.ID, 0, true); err != nil {
		t.Fatalf("SetTutorialStepCompleted: %v", err)
	}
	if _, err := s.AddTutorialComment(ctx, &store.AddTutorialCommentInput{
		TutorialID: tut.ID,
		StepIndex:  0,
		Author:     store.CommentAuthorHuman,
		Side:       store.TutorialCommentSideGeneral,
		Body:       "Why step 0?",
	}); err != nil {
		t.Fatalf("AddTutorialComment: %v", err)
	}
	ts, err := s.GetTutorialSummary(ctx, tut.ID)
	if err != nil {
		t.Fatalf("GetTutorialSummary: %v", err)
	}
	if ts.ID != tut.ID || ts.Project != "review-proj" || ts.StepCount != 2 || ts.CompletedStepCount != 1 || ts.OpenCommentCount != 1 {
		t.Fatalf("unexpected GetTutorialSummary result: %+v", ts)
	}
	if _, err := s.GetTutorialSummary(ctx, "tut_missing"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("missing GetTutorialSummary err = %v, want ErrNotFound", err)
	}

	cancelledTut, err := s.CreateTutorial(ctx, &store.CreateTutorialInput{
		Project: "review-proj",
		Title:   "Cancelled walkthrough",
	})
	if err != nil {
		t.Fatalf("CreateTutorial cancelled: %v", err)
	}
	if _, err := s.CancelTutorial(ctx, cancelledTut.ID); err != nil {
		t.Fatalf("CancelTutorial: %v", err)
	}
	activeTuts, err := s.ListTutorials(ctx, &store.TutorialFilter{Project: "review-proj", ActiveOnly: true, Limit: 10})
	if err != nil {
		t.Fatalf("ListTutorials(ActiveOnly): %v", err)
	}
	if len(activeTuts) != 1 || activeTuts[0].ID != tut.ID {
		t.Fatalf("ListTutorials(ActiveOnly) = %+v, want only %s", activeTuts, tut.ID)
	}

	// Failed/done direct job + GitHub job mapped via project_repos.
	if err := s.Exec(ctx, `INSERT INTO enrichment_jobs (job_type, target_kind, target_id, project, status) VALUES
		('enrich_doc', 'doc', 'fail-proj/d1', 'fail-proj', 'failed'),
		('enrich_doc', 'doc', 'fail-proj/d2', 'fail-proj', 'done')`); err != nil {
		t.Fatalf("insert fail-proj jobs: %v", err)
	}
	now := time.Now().UTC()
	if err := s.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "rustatian/mapped-repo",
		Owner:    "rustatian",
		Name:     "mapped-repo",
		Project:  "mapped-repo",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}
	if err := s.UpsertProjectRepo(ctx, "gh-mapped-proj", "rustatian/mapped-repo"); err != nil {
		t.Fatalf("UpsertProjectRepo: %v", err)
	}
	if _, err := s.UpsertGitHubItem(ctx, store.GitHubItem{
		ID:              "rustatian/mapped-repo#issue:1",
		RepoFullName:    "rustatian/mapped-repo",
		Owner:           "rustatian",
		Project:         "mapped-repo",
		Kind:            "issue",
		Number:          1,
		State:           "open",
		Title:           "Mapped issue",
		URL:             "https://github.com/rustatian/mapped-repo/issues/1",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}); err != nil {
		t.Fatalf("UpsertGitHubItem: %v", err)
	}

	projects, err := s.ListWorkspaceProjects(ctx)
	if err != nil {
		t.Fatalf("ListWorkspaceProjects: %v", err)
	}
	byName := make(map[string]store.WorkspaceProjectSummary, len(projects))
	for i := range projects {
		if projects[i].Project == "" {
			t.Fatalf("empty project row should be excluded from ListWorkspaceProjects: %+v", projects[i])
		}
		byName[projects[i].Project] = projects[i]
	}

	solo, ok := byName["solo-doc-proj"]
	if !ok || solo.Documents != 1 || solo.CandidateLearnings != 1 || solo.Benchmarks != 1 || solo.ActiveJobs != 1 {
		t.Fatalf("unexpected solo-doc-proj summary: ok=%v %+v", ok, solo)
	}
	np, ok := byName["notes-proj"]
	if !ok || np.Notes != 1 || np.ActiveLearnings != 1 || np.CandidateLearnings != 0 || np.ActiveJobs != 2 {
		t.Fatalf("unexpected notes-proj summary: ok=%v %+v", ok, np)
	}
	rp, ok := byName["review-proj"]
	if !ok || rp.OpenReviews != 1 || rp.ActiveTutorials != 1 {
		t.Fatalf("unexpected review-proj summary (approved/cancelled excluded): ok=%v %+v", ok, rp)
	}
	fp, ok := byName["fail-proj"]
	if !ok || fp.FailedJobs != 1 || fp.ActiveJobs != 0 {
		t.Fatalf("unexpected fail-proj summary: ok=%v %+v", ok, fp)
	}
	gp, ok := byName["gh-mapped-proj"]
	if !ok || gp.ActiveJobs != 1 {
		t.Fatalf("unexpected gh-mapped-proj summary (expected project_repos job): ok=%v %+v", ok, gp)
	}

	// Verify active-work sort order is non-increasing.
	activeWork := func(p store.WorkspaceProjectSummary) int64 {
		return p.OpenReviews + p.ActiveTutorials + p.CandidateLearnings + p.ActiveJobs + p.FailedJobs
	}
	for i := 1; i < len(projects); i++ {
		if activeWork(projects[i]) > activeWork(projects[i-1]) {
			t.Fatalf("projects out of active-work order at %d: %+v", i, projects)
		}
	}

	activity, err := s.ListRecentActivity(ctx, 20)
	if err != nil {
		t.Fatalf("ListRecentActivity: %v", err)
	}
	seenKinds := make(map[string]bool)
	for i, item := range activity {
		seenKinds[item.Kind] = true
		if i > 0 && item.OccurredAt.After(activity[i-1].OccurredAt) {
			t.Fatalf("activity not ordered descending at %d: %v > %v", i, item.OccurredAt, activity[i-1].OccurredAt)
		}
	}
	for _, wantKind := range []string{"review", "audit", "learning", "tutorial", "document", "benchmark"} {
		if !seenKinds[wantKind] {
			t.Fatalf("expected activity kind %q in %+v", wantKind, activity)
		}
	}
	limitedActivity, err := s.ListRecentActivity(ctx, 2)
	if err != nil {
		t.Fatalf("ListRecentActivity(2): %v", err)
	}
	if len(limitedActivity) != 2 {
		t.Fatalf("ListRecentActivity(2) len = %d, want 2", len(limitedActivity))
	}
}
