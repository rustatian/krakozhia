package store_test

import (
	"errors"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestWorkspaceSummariesAndRecentActivity(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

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
		t.Fatalf("SaveLearning: %v", err)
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

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "review-proj",
		Title:   "feat: test workspace summary",
		Files: []store.ReviewFileInput{
			{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	rs, err := s.GetReviewSummary(ctx, rev.ID)
	if err != nil {
		t.Fatalf("GetReviewSummary: %v", err)
	}
	if rs.ID != rev.ID || rs.FileCount != 1 || rs.Project != "review-proj" {
		t.Fatalf("unexpected GetReviewSummary result: %+v", rs)
	}
	if _, err := s.GetReviewSummary(ctx, "rev_missing"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("missing GetReviewSummary err = %v, want ErrNotFound", err)
	}

	tut, err := s.CreateTutorial(ctx, &store.CreateTutorialInput{
		Project: "review-proj",
		Title:   "Walkthrough",
	})
	if err != nil {
		t.Fatalf("CreateTutorial: %v", err)
	}
	ts, err := s.GetTutorialSummary(ctx, tut.ID)
	if err != nil {
		t.Fatalf("GetTutorialSummary: %v", err)
	}
	if ts.ID != tut.ID || ts.Project != "review-proj" {
		t.Fatalf("unexpected GetTutorialSummary result: %+v", ts)
	}
	if _, err := s.GetTutorialSummary(ctx, "tut_missing"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("missing GetTutorialSummary err = %v, want ErrNotFound", err)
	}

	projects, err := s.ListWorkspaceProjects(ctx)
	if err != nil {
		t.Fatalf("ListWorkspaceProjects: %v", err)
	}
	byName := make(map[string]store.WorkspaceProjectSummary, len(projects))
	for i := range projects {
		byName[projects[i].Project] = projects[i]
	}

	solo, ok := byName["solo-doc-proj"]
	if !ok {
		t.Fatalf("expected solo-doc-proj without chat_sessions to appear in %+v", projects)
	}
	if solo.Documents != 1 || solo.CandidateLearnings != 1 || solo.Benchmarks != 1 || solo.ActiveJobs != 1 {
		t.Fatalf("unexpected solo-doc-proj counts: %+v", solo)
	}

	rp, ok := byName["review-proj"]
	if !ok {
		t.Fatalf("expected review-proj to appear in %+v", projects)
	}
	if rp.OpenReviews != 1 || rp.ActiveTutorials != 1 {
		t.Fatalf("unexpected review-proj counts: %+v", rp)
	}

	activity, err := s.ListRecentActivity(ctx, 10)
	if err != nil {
		t.Fatalf("ListRecentActivity: %v", err)
	}
	if len(activity) < 4 {
		t.Fatalf("expected at least 4 activity records, got %d (%+v)", len(activity), activity)
	}
}
