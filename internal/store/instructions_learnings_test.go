package store_test

import (
	"errors"
	"testing"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestValidateGlobalInstructionsInput(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		in      store.SaveGlobalInstructionsInput
		wantErr bool
	}{
		{
			name: "valid markdown content",
			in: store.SaveGlobalInstructionsInput{
				ContentMD:   "## Rules\n- Use short sentences.\n",
				SourceAgent: "antigravity",
			},
			wantErr: false,
		},
		{
			name: "empty content rejected",
			in: store.SaveGlobalInstructionsInput{
				ContentMD: "",
			},
			wantErr: true,
		},
		{
			name: "whitespace-only content rejected",
			in: store.SaveGlobalInstructionsInput{
				ContentMD: "   \n\t  ",
			},
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := store.ValidateGlobalInstructionsInput(tc.in)
			if (err != nil) != tc.wantErr {
				t.Fatalf("ValidateGlobalInstructionsInput() err = %v, wantErr %v", err, tc.wantErr)
			}
		})
	}
}

func TestValidateLearningInput(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		in      store.SaveLearningInput
		wantErr bool
	}{
		{
			name: "valid learning with default active status",
			in: store.SaveLearningInput{
				ID:       "prefer-proven-answers",
				Category: "discussion",
				Title:    "Prefer proven answers",
				Content:  "Verify claims from code, docs, or measurements before answering.",
			},
			wantErr: false,
		},
		{
			name: "valid learning with promoted status",
			in: store.SaveLearningInput{
				ID:       "discuss-proposals",
				Category: "Discussion",
				Title:    "Discuss proposals critically",
				Content:  "Challenge proposals and explain trade-offs before implementation.",
				Status:   "promoted",
			},
			wantErr: false,
		},
		{
			name: "valid learning with archived status",
			in: store.SaveLearningInput{
				ID:       "old-habit",
				Category: "workflow",
				Title:    "Old habit",
				Content:  "No longer applies.",
				Status:   "archived",
			},
			wantErr: false,
		},
		{
			name: "missing id rejected",
			in: store.SaveLearningInput{
				Category: "style",
				Title:    "Title",
				Content:  "Content",
			},
			wantErr: true,
		},
		{
			name: "id with whitespace rejected",
			in: store.SaveLearningInput{
				ID:       "has space",
				Category: "style",
				Title:    "Title",
				Content:  "Content",
			},
			wantErr: true,
		},
		{
			name: "id with slash rejected",
			in: store.SaveLearningInput{
				ID:       "global/slug",
				Category: "style",
				Title:    "Title",
				Content:  "Content",
			},
			wantErr: true,
		},
		{
			name: "id with hash rejected",
			in: store.SaveLearningInput{
				ID:       "slug#1",
				Category: "style",
				Title:    "Title",
				Content:  "Content",
			},
			wantErr: true,
		},
		{
			name: "missing category rejected",
			in: store.SaveLearningInput{
				ID:      "valid-id",
				Title:   "Title",
				Content: "Content",
			},
			wantErr: true,
		},
		{
			name: "missing title rejected",
			in: store.SaveLearningInput{
				ID:       "valid-id",
				Category: "style",
				Content:  "Content",
			},
			wantErr: true,
		},
		{
			name: "missing content rejected",
			in: store.SaveLearningInput{
				ID:       "valid-id",
				Category: "style",
				Title:    "Title",
			},
			wantErr: true,
		},
		{
			name: "invalid status rejected",
			in: store.SaveLearningInput{
				ID:       "valid-id",
				Category: "style",
				Title:    "Title",
				Content:  "Content",
				Status:   "deleted",
			},
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := store.ValidateLearningInput(tc.in)
			if (err != nil) != tc.wantErr {
				t.Fatalf("ValidateLearningInput() err = %v, wantErr %v", err, tc.wantErr)
			}
		})
	}
}

func TestStoreGlobalInstructionsAndLearningsLifecycle(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	// Missing global instructions return ErrNotFound.
	if _, err := s.GetGlobalInstructions(ctx, 0); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("GetGlobalInstructions empty err = %v, want ErrNotFound", err)
	}

	// Secret scanner blocks global instructions save.
	_, err := s.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD: "## Secret\n" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\n",
	})
	if secErr, ok := errors.AsType[*secrets.FindingsError](err); !ok || len(secErr.Findings) != 1 {
		t.Fatalf("expected FindingsError for instructions secret, got %v", err)
	}

	// Save revision 1.
	rev1, err := s.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD:   "## Rules\n- Write short sentences.\n",
		SourceAgent: "antigravity",
	})
	if err != nil {
		t.Fatalf("SaveGlobalInstructions rev1: %v", err)
	}
	if rev1.Revision != 1 || rev1.Unchanged || len(rev1.ContentHash) != 64 {
		t.Fatalf("rev1 = %+v, want revision=1 unchanged=false sha256", rev1)
	}

	// Identical content returns Unchanged without creating revision 2.
	revSame, err := s.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD:   "## Rules\n- Write short sentences.\n",
		SourceAgent: "codex",
	})
	if err != nil {
		t.Fatalf("SaveGlobalInstructions unchanged: %v", err)
	}
	if revSame.Revision != 1 || !revSame.Unchanged || revSame.ContentHash != rev1.ContentHash {
		t.Fatalf("revSame = %+v, want revision=1 unchanged=true", revSame)
	}

	// Changed content increments to revision 2 while preserving revision 1.
	rev2, err := s.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD:   "## Rules\n- Write short sentences.\n- Verify facts from primary sources.\n",
		SourceAgent: "antigravity",
	})
	if err != nil {
		t.Fatalf("SaveGlobalInstructions rev2: %v", err)
	}
	if rev2.Revision != 2 || rev2.Unchanged || rev2.ContentHash == rev1.ContentHash {
		t.Fatalf("rev2 = %+v, want revision=2 unchanged=false new hash", rev2)
	}

	gotLatest, err := s.GetGlobalInstructions(ctx, 0)
	if err != nil || gotLatest.Revision != 2 || gotLatest.SourceAgent != "antigravity" {
		t.Fatalf("GetGlobalInstructions latest = %+v, %v", gotLatest, err)
	}
	gotRev1, err := s.GetGlobalInstructions(ctx, 1)
	if err != nil || gotRev1.Revision != 1 || gotRev1.ContentHash != rev1.ContentHash {
		t.Fatalf("GetGlobalInstructions rev1 = %+v, %v", gotRev1, err)
	}
	if _, err := s.GetGlobalInstructions(ctx, 99); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("GetGlobalInstructions rev99 err = %v, want ErrNotFound", err)
	}

	// Secret scanner blocks learning save (including evidence).
	_, err = s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "bad-learning",
		Category: "style",
		Title:    "Bad",
		Content:  "Clean content",
		Evidence: "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
	})
	if secErr, ok := errors.AsType[*secrets.FindingsError](err); !ok || len(secErr.Findings) != 1 {
		t.Fatalf("expected FindingsError for learning secret, got %v", err)
	}

	// Save two learnings: verify category lowercasing and default status.
	l1, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "prefer-proven-answers",
		Category:    "Discussion",
		Title:       "Prefer proven answers",
		Content:     "Verify versions, APIs, and behaviors against primary sources or measurements.",
		Evidence:    "User explicitly asked for proven answers.",
		SourceAgent: "antigravity",
	})
	if err != nil {
		t.Fatalf("SaveLearning l1: %v", err)
	}
	if l1.Category != "discussion" || l1.Status != "active" || l1.CreatedAt.IsZero() || l1.UpdatedAt.IsZero() {
		t.Fatalf("l1 = %+v, want normalized category=discussion status=active", l1)
	}

	l2, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "challenge-proposals",
		Category:    "style",
		Title:       "Discuss proposals critically",
		Content:     "Evaluate trade-offs and propose alternatives instead of agreeing blindly.",
		Status:      "active",
		SourceAgent: "antigravity",
	})
	if err != nil {
		t.Fatalf("SaveLearning l2: %v", err)
	}

	// Upsert updates existing learning and preserves CreatedAt.
	l2Updated, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "challenge-proposals",
		Category:    "discussion",
		Title:       "Discuss proposals critically",
		Content:     "Challenge weak assumptions and list trade-offs before implementation.",
		Status:      "promoted",
		SourceAgent: "codex",
	})
	if err != nil {
		t.Fatalf("SaveLearning l2 update: %v", err)
	}
	if l2Updated.Status != "promoted" || l2Updated.Category != "discussion" || !l2Updated.CreatedAt.Equal(l2.CreatedAt) {
		t.Fatalf("l2Updated = %+v, want promoted status and preserved CreatedAt %v", l2Updated, l2.CreatedAt)
	}

	// Filter by status and category.
	activeRows, err := s.ListLearnings(ctx, store.LearningFilter{Status: "active"})
	if err != nil || len(activeRows) != 1 || activeRows[0].ID != "prefer-proven-answers" {
		t.Fatalf("ListLearnings active = %+v, %v", activeRows, err)
	}
	allRows, err := s.ListLearnings(ctx, store.LearningFilter{})
	if err != nil || len(allRows) != 2 {
		t.Fatalf("ListLearnings all = %+v, %v", allRows, err)
	}
	promotedRows, err := s.ListLearnings(ctx, store.LearningFilter{Category: "Discussion", Status: "promoted"})
	if err != nil || len(promotedRows) != 1 || promotedRows[0].ID != "challenge-proposals" {
		t.Fatalf("ListLearnings promoted = %+v, %v", promotedRows, err)
	}
	if _, err := s.ListLearnings(ctx, store.LearningFilter{Status: "invalid"}); err == nil {
		t.Fatalf("expected error for invalid filter status")
	}

	// Isolation: instructions and learnings must not pollute projects, search, or enrichment jobs.
	projects, err := s.ListProjects(ctx)
	if err != nil || len(projects) != 0 {
		t.Fatalf("ListProjects = %v, %v; want empty", projects, err)
	}
	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:  store.FormText,
		Text:  "proven answers short sentences",
		Limit: 10,
	})
	if err != nil || len(hits) != 0 {
		t.Fatalf("SearchKnowledge = %+v, %v; want empty", hits, err)
	}
	jobs, err := s.ListEnrichmentJobs(ctx, "", 20)
	if err != nil || len(jobs) != 0 {
		t.Fatalf("ListEnrichmentJobs = %+v, %v; want empty", jobs, err)
	}
	stats, err := s.Stats(ctx)
	if err != nil {
		t.Fatalf("Stats: %v", err)
	}
	if stats.Learnings != 1 {
		t.Fatalf("Stats = %+v, want Learnings=1 (active only)", stats)
	}

	// Delete removes learning; second delete returns ErrNotFound.
	if err := s.DeleteLearning(ctx, "challenge-proposals"); err != nil {
		t.Fatalf("DeleteLearning: %v", err)
	}
	if err := s.DeleteLearning(ctx, "challenge-proposals"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("second DeleteLearning err = %v, want ErrNotFound", err)
	}
}
