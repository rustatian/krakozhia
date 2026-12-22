package store_test

import (
	"errors"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestWorkspaceSummariesAndRecentActivity(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	if _, err := s.GetReviewSummary(ctx, "   "); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("blank GetReviewSummary err = %v, want ErrInvalidInput", err)
	}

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

	archivedRev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "review-proj",
		Title:   "feat: archived",
		Files: []store.ReviewFileInput{
			{Path: "ok.go", ChangeType: store.FileChangeAdded, AfterContent: "package ok\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview archived: %v", err)
	}
	if _, err := s.UpdateReviewStatus(ctx, archivedRev.ID, store.ReviewStatusArchived, 0); err != nil {
		t.Fatalf("UpdateReviewStatus(ARCHIVED): %v", err)
	}

	projects, err := s.ListWorkspaceProjects(ctx)
	if err != nil {
		t.Fatalf("ListWorkspaceProjects: %v", err)
	}
	if len(projects) != 1 || projects[0].Project != "review-proj" || projects[0].OpenReviews != 1 {
		t.Fatalf("unexpected ListWorkspaceProjects result (archived should not count as open): %+v", projects)
	}

	activity, err := s.ListRecentActivity(ctx, 10)
	if err != nil {
		t.Fatalf("ListRecentActivity: %v", err)
	}
	if len(activity) != 3 {
		t.Fatalf("ListRecentActivity len = %d, want 3 (2 reviews + 1 audit): %+v", len(activity), activity)
	}
	seenKind := map[string]int{}
	for _, a := range activity {
		seenKind[a.Kind]++
	}
	if seenKind["review"] != 2 || seenKind["audit"] != 1 {
		t.Fatalf("unexpected activity kinds: %+v", seenKind)
	}
}
