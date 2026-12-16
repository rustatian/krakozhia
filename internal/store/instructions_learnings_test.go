package store_test

import (
	"errors"
	"math"
	"slices"
	"strings"
	"sync"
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
			name: "valid learning with candidate status",
			in: store.SaveLearningInput{
				ID:       "auto-candidate",
				Category: "workflow",
				Title:    "Auto candidate",
				Content:  "Review before activating.",
				Status:   "candidate",
			},
			wantErr: false,
		},
		{
			name: "valid learning with rejected status",
			in: store.SaveLearningInput{
				ID:       "auto-rejected",
				Category: "workflow",
				Title:    "Auto rejected",
				Content:  "Dismissed candidate.",
				Status:   "rejected",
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
		{
			name: "valid project accepted",
			in: store.SaveLearningInput{
				ID:       "valid-proj-id",
				Project:  "rapira",
				Category: "workflow",
				Title:    "Title",
				Content:  "Content",
			},
		},
		{
			name: "general project keyword accepted",
			in: store.SaveLearningInput{
				ID:       "valid-general-id",
				Project:  "general",
				Category: "workflow",
				Title:    "Title",
				Content:  "Content",
			},
		},
		{
			name: "project containing slash rejected",
			in: store.SaveLearningInput{
				ID:       "bad-proj-slash",
				Project:  "owner/repo",
				Category: "workflow",
				Title:    "Title",
				Content:  "Content",
			},
			wantErr: true,
		},
		{
			name: "project containing whitespace rejected",
			in: store.SaveLearningInput{
				ID:       "bad-proj-space",
				Project:  "my repo",
				Category: "workflow",
				Title:    "Title",
				Content:  "Content",
			},
			wantErr: true,
		},
		{
			name: "valid languages accepted",
			in: store.SaveLearningInput{
				ID:        "valid-lang-id",
				Category:  "engineering",
				Languages: []string{"Go", "c++"},
				Title:     "Title",
				Content:   "Content",
			},
		},
		{
			name: "invalid language rejected",
			in: store.SaveLearningInput{
				ID:        "bad-lang-id",
				Category:  "engineering",
				Languages: []string{"go/bad"},
				Title:     "Title",
				Content:   "Content",
			},
			wantErr: true,
		},
		{
			name: "non-canonical category rejected",
			in: store.SaveLearningInput{
				ID:       "bad-cat-id",
				Category: "collaboration",
				Title:    "Title",
				Content:  "Content",
			},
			wantErr: true,
		},
		{
			name: "uppercase canonical category accepted",
			in: store.SaveLearningInput{
				ID:       "upper-cat-id",
				Category: "Communication",
				Title:    "Title",
				Content:  "Content",
			},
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

func TestLearningLengthWarning(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name        string
		content     string
		wantContain string
	}{
		{
			name:    "empty content",
			content: "",
		},
		{
			name:    "short rule",
			content: "Keep rules concise.",
		},
		{
			name:    "exact 600 ascii runes",
			content: strings.Repeat("a", store.MaxRecommendedLearningRunes),
		},
		{
			name:    "exact 600 multibyte runes",
			content: strings.Repeat("é", store.MaxRecommendedLearningRunes),
		},
		{
			name:    "whitespace padded 600 runes",
			content: "  \n\t" + strings.Repeat("b", store.MaxRecommendedLearningRunes) + "\n ",
		},
		{
			name:        "601 ascii runes warns",
			content:     strings.Repeat("a", store.MaxRecommendedLearningRunes+1),
			wantContain: "601 chars (recommended max 600); move detailed procedures into a guide document via save_document",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := store.LearningLengthWarning(tc.content)
			if tc.wantContain == "" {
				if got != "" {
					t.Fatalf("LearningLengthWarning() = %q, want empty", got)
				}
				return
			}
			if !strings.Contains(got, tc.wantContain) {
				t.Fatalf("LearningLengthWarning() = %q, want substring %q", got, tc.wantContain)
			}
		})
	}
}

func TestNormalizeLearningProject(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		raw     string
		want    string
		wantErr bool
	}{
		{name: "empty is general", raw: "", want: ""},
		{name: "whitespace is general", raw: "   ", want: ""},
		{name: "general keyword is general", raw: "general", want: ""},
		{name: "mixed case General keyword is general", raw: " General ", want: ""},
		{name: "project name trimmed", raw: " rapira ", want: "rapira"},
		{name: "slash rejected", raw: "a/b", wantErr: true},
		{name: "hash rejected", raw: "a#b", wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.NormalizeLearningProject(tc.raw)
			if (err != nil) != tc.wantErr {
				t.Fatalf("NormalizeLearningProject(%q) err = %v, wantErr %v", tc.raw, err, tc.wantErr)
			}
			if got != tc.want {
				t.Fatalf("NormalizeLearningProject(%q) = %q, want %q", tc.raw, got, tc.want)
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
	projects, err := s.ListProjectSummaries(ctx)
	if err != nil || len(projects) != 0 {
		t.Fatalf("ListProjectSummaries = %v, %v; want empty", projects, err)
	}
	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:  store.FormText,
		Text:  "proven answers short sentences",
		Limit: 10,
	})
	if err != nil || len(hits) != 0 {
		t.Fatalf("SearchKnowledge = %+v, %v; want empty", hits, err)
	}
	jobs, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Limit: 20})
	if err != nil || len(jobs) != 0 {
		t.Fatalf("ListEnrichmentJobs = %+v, %v; want empty", jobs, err)
	}
	stats, err := s.Stats(ctx)
	if err != nil {
		t.Fatalf("Stats: %v", err)
	}
	if stats.Learnings != 1 || stats.CandidateLearnings != 0 {
		t.Fatalf("Stats = %+v, want Learnings=1 CandidateLearnings=0", stats)
	}

	// Delete removes learning; second delete returns ErrNotFound.
	if err := s.DeleteLearning(ctx, "challenge-proposals"); err != nil {
		t.Fatalf("DeleteLearning: %v", err)
	}
	if err := s.DeleteLearning(ctx, "challenge-proposals"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("second DeleteLearning err = %v, want ErrNotFound", err)
	}
}

func TestStoreCandidateLearningsAndStatusTransitions(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	// Secret scanner blocks candidate learning save.
	_, _, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:       "bad-candidate",
		Category: "workflow",
		Title:    "Bad",
		Content:  "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
	})
	if secErr, ok := errors.AsType[*secrets.FindingsError](err); !ok || len(secErr.Findings) != 1 {
		t.Fatalf("expected FindingsError for candidate secret, got %v", err)
	}

	// SaveCandidateLearning always stores status=candidate regardless of requested status.
	c1, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:          "prefer-small-prs",
		Category:    "Workflow",
		Title:       "Prefer small pull requests",
		Content:     "Split unrelated features into separate pull requests.",
		Evidence:    "[2026-11-29 krakozhia antigravity:s1] Split into two PRs.",
		Status:      "active",
		SourceAgent: "antigravity",
	})
	if err != nil || !saved {
		t.Fatalf("SaveCandidateLearning 1 = %+v, saved=%v, err=%v", c1, saved, err)
	}
	if c1.Status != "candidate" || c1.Category != "workflow" {
		t.Fatalf("c1 = %+v, want status=candidate category=workflow", c1)
	}

	// Updating an existing candidate merges new evidence, avoids duplicate evidence, and preserves CreatedAt.
	c1Again, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:          "prefer-small-prs",
		Category:    "workflow",
		Title:       "Prefer small pull requests",
		Content:     "Keep each pull request focused on one feature.",
		Evidence:    "[2026-11-29 krakozhia codex:s2] Separate backend and UI PRs.",
		SourceAgent: "codex",
	})
	if err != nil || !saved {
		t.Fatalf("SaveCandidateLearning merge = %+v, saved=%v, err=%v", c1Again, saved, err)
	}
	if c1Again.Status != "candidate" || !c1Again.CreatedAt.Equal(c1.CreatedAt) ||
		c1Again.Evidence != "[2026-11-29 krakozhia antigravity:s1] Split into two PRs.\n[2026-11-29 krakozhia codex:s2] Separate backend and UI PRs." {
		t.Fatalf("merged candidate = %+v", c1Again)
	}

	// Re-submitting already-recorded evidence does not duplicate it.
	c1Dup, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:          "prefer-small-prs",
		Category:    "workflow",
		Title:       "Prefer small pull requests",
		Content:     "Keep each pull request focused on one feature.",
		Evidence:    "[2026-11-29 krakozhia codex:s2] Separate backend and UI PRs.",
		SourceAgent: "codex",
	})
	if err != nil || !saved || c1Dup.Evidence != c1Again.Evidence {
		t.Fatalf("duplicate evidence candidate = %+v, saved=%v, err=%v", c1Dup, saved, err)
	}

	// Candidate does not appear in active list or active Stats count.
	activeRows, err := s.ListLearnings(ctx, store.LearningFilter{Status: "active"})
	if err != nil || len(activeRows) != 0 {
		t.Fatalf("ListLearnings active = %+v, %v; want empty", activeRows, err)
	}
	candRows, err := s.ListLearnings(ctx, store.LearningFilter{Status: "candidate"})
	if err != nil || len(candRows) != 1 || candRows[0].ID != "prefer-small-prs" {
		t.Fatalf("ListLearnings candidate = %+v, %v", candRows, err)
	}
	stats, err := s.Stats(ctx)
	if err != nil || stats.Learnings != 0 || stats.CandidateLearnings != 1 {
		t.Fatalf("Stats = %+v, %v; want Learnings=0 CandidateLearnings=1", stats, err)
	}

	// Approve candidate -> active, then verify SaveCandidateLearning does NOT overwrite active row.
	approved, err := s.UpdateLearningStatus(ctx, "prefer-small-prs", "active")
	if err != nil || approved.Status != "active" || !approved.CreatedAt.Equal(c1.CreatedAt) {
		t.Fatalf("UpdateLearningStatus active = %+v, err=%v", approved, err)
	}
	_, saved, err = s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:          "prefer-small-prs",
		Category:    "style",
		Title:       "Overwritten title",
		Content:     "Overwritten content",
		SourceAgent: "claude",
	})
	if err != nil || saved {
		t.Fatalf("SaveCandidateLearning on active = saved:%v err:%v; want false, nil", saved, err)
	}
	gotActive, err := s.GetLearning(ctx, "prefer-small-prs")
	if err != nil || gotActive.Title != "Prefer small pull requests" || gotActive.Status != "active" {
		t.Fatalf("GetLearning active after candidate skip = %+v, %v", gotActive, err)
	}

	// Reject a second candidate and verify SaveCandidateLearning does NOT overwrite rejected row.
	if _, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:          "noisy-rule",
		Category:    "style",
		Title:       "Noisy rule",
		Content:     "One-off instruction.",
		SourceAgent: "antigravity",
	}); err != nil || !saved {
		t.Fatalf("SaveCandidateLearning noisy-rule = saved:%v err:%v", saved, err)
	}
	rejected, err := s.UpdateLearningStatus(ctx, "noisy-rule", "rejected")
	if err != nil || rejected.Status != "rejected" {
		t.Fatalf("UpdateLearningStatus rejected = %+v, err=%v", rejected, err)
	}
	_, saved, err = s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:          "noisy-rule",
		Category:    "style",
		Title:       "Re-proposed noisy rule",
		Content:     "Should stay rejected.",
		SourceAgent: "antigravity",
	})
	if err != nil || saved {
		t.Fatalf("SaveCandidateLearning on rejected = saved:%v err:%v; want false, nil", saved, err)
	}
	rejRows, err := s.ListLearnings(ctx, store.LearningFilter{Status: "rejected"})
	if err != nil || len(rejRows) != 1 || rejRows[0].Title != "Noisy rule" {
		t.Fatalf("ListLearnings rejected = %+v, %v", rejRows, err)
	}

	// Validation and missing ID errors on UpdateLearningStatus and GetLearning.
	if _, err := s.UpdateLearningStatus(ctx, "prefer-small-prs", ""); err == nil {
		t.Fatalf("expected error for empty status")
	}
	if _, err := s.UpdateLearningStatus(ctx, "prefer-small-prs", "bogus"); err == nil {
		t.Fatalf("expected error for invalid status")
	}
	if _, err := s.UpdateLearningStatus(ctx, "missing-id", "active"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("UpdateLearningStatus missing err = %v, want ErrNotFound", err)
	}
	if _, err := s.GetLearning(ctx, "missing-id"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("GetLearning missing err = %v, want ErrNotFound", err)
	}
}

func TestStoreLearningProjectScopingAndMerge(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	if _, err := s.SetProjectAlias(ctx, "rapira-old", "rapira"); err != nil {
		t.Fatalf("SetProjectAlias: %v", err)
	}

	gen, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "gen-rule",
		Project:  "general",
		Category: "style",
		Title:    "General rule",
		Content:  "Applies everywhere.",
	})
	if err != nil || gen.Project != "" {
		t.Fatalf("SaveLearning general = %+v, %v", gen, err)
	}

	rap, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "rapira-rule",
		Project:  "rapira-old",
		Category: "workflow",
		Title:    "Rapira rule",
		Content:  "Applies to rapira.",
	})
	if err != nil || rap.Project != "rapira" {
		t.Fatalf("SaveLearning alias project = %+v, %v; want project=rapira", rap, err)
	}

	other, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "krakozhia-rule",
		Project:  "krakozhia",
		Category: "workflow",
		Title:    "Krakozhia rule",
		Content:  "Applies to krakozhia.",
	})
	if err != nil || other.Project != "krakozhia" {
		t.Fatalf("SaveLearning krakozhia = %+v, %v", other, err)
	}

	// GeneralOnly returns only general learnings.
	genOnly, err := s.ListLearnings(ctx, store.LearningFilter{Status: "active", GeneralOnly: true})
	if err != nil || len(genOnly) != 1 || genOnly[0].ID != "gen-rule" {
		t.Fatalf("ListLearnings GeneralOnly = %+v, %v", genOnly, err)
	}

	// Exact project filter resolves aliases and excludes general.
	rapOnly, err := s.ListLearnings(ctx, store.LearningFilter{Status: "active", Project: "rapira-old"})
	if err != nil || len(rapOnly) != 1 || rapOnly[0].ID != "rapira-rule" {
		t.Fatalf("ListLearnings exact project = %+v, %v", rapOnly, err)
	}

	// IncludeGeneral returns general + target project (resolving alias) and excludes other projects.
	rapAndGen, err := s.ListLearnings(ctx, store.LearningFilter{Status: "active", Project: "rapira-old", IncludeGeneral: true})
	if err != nil || len(rapAndGen) != 2 {
		t.Fatalf("ListLearnings IncludeGeneral = %+v, %v; want 2", rapAndGen, err)
	}

	// UpdateLearningProject moves a learning between projects and back to general.
	reassigned, err := s.UpdateLearningProject(ctx, "krakozhia-rule", "rapira-old")
	if err != nil || reassigned.Project != "rapira" {
		t.Fatalf("UpdateLearningProject alias = %+v, %v; want project=rapira", reassigned, err)
	}
	reassignedGen, err := s.UpdateLearningProject(ctx, "krakozhia-rule", "general")
	if err != nil || reassignedGen.Project != "" {
		t.Fatalf("UpdateLearningProject general = %+v, %v; want project=\"\"", reassignedGen, err)
	}
	if _, err := s.UpdateLearningProject(ctx, "missing", "rapira"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("UpdateLearningProject missing err = %v, want ErrNotFound", err)
	}
	if _, err := s.UpdateLearningProject(ctx, "gen-rule", "bad/name"); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("UpdateLearningProject invalid err = %v, want ErrInvalidInput", err)
	}

	// SaveCandidateLearning stores project on insert and preserves manual assignment on conflict.
	cand, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:       "cand-rule",
		Project:  "legacy-proj",
		Category: "workflow",
		Title:    "Candidate rule",
		Content:  "Initial.",
		Evidence: "[2026-11-30 legacy-proj s1]",
	})
	if err != nil || !saved || cand.Project != "legacy-proj" {
		t.Fatalf("SaveCandidateLearning = %+v, saved=%v, err=%v", cand, saved, err)
	}
	candAgain, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:       "cand-rule",
		Project:  "other-proj",
		Category: "workflow",
		Title:    "Candidate rule",
		Content:  "Updated.",
		Evidence: "[2026-11-30 other-proj s2]",
	})
	if err != nil || !saved || candAgain.Project != "legacy-proj" {
		t.Fatalf("SaveCandidateLearning conflict should preserve project: %+v, saved=%v, err=%v", candAgain, saved, err)
	}

	// MergeProject moves learnings from source to target project.
	merged, err := s.MergeProject(ctx, "legacy-proj", "rapira")
	if err != nil {
		t.Fatalf("MergeProject: %v", err)
	}
	if merged.LearningsMoved != 1 {
		t.Fatalf("MergeProject LearningsMoved = %d, want 1", merged.LearningsMoved)
	}
	gotCand, err := s.GetLearning(ctx, "cand-rule")
	if err != nil || gotCand.Project != "rapira" {
		t.Fatalf("GetLearning after MergeProject = %+v, %v; want project=rapira", gotCand, err)
	}
}

func TestStoreListLearningsFullTextQuery(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	seeds := []store.SaveLearningInput{
		{
			ID:          "active-coderabbit",
			Category:    "communication",
			Title:       "Evaluate AI review comments",
			Content:     "Do not auto-apply CodeRabbit suggestions.",
			Evidence:    "User asked to evaluate Coderabbit bots first.",
			Status:      "active",
			SourceAgent: "antigravity",
		},
		{
			ID:          "candidate-coderabbit",
			Project:     "rapira",
			Category:    "workflow",
			Title:       "Triage CodeRabbit threads",
			Content:     "Resolve minor bot threads without replying.",
			Evidence:    "PR #348 review triage",
			Status:      "candidate",
			SourceAgent: "claude",
		},
		{
			ID:          "rejected-coderabbit",
			Project:     "krakozhia",
			Category:    "style",
			Title:       "Ignore all bots",
			Content:     "Skip CodeRabbit completely.",
			Status:      "rejected",
			SourceAgent: "codex",
		},
		{
			ID:          "active-gobin",
			Project:     "krakozhia",
			Category:    "workflow",
			Title:       "Use default GOBIN in fish",
			Content:     "Run go install with default GOBIN.",
			Evidence:    "Session 100%_literal check",
			Status:      "active",
			SourceAgent: "antigravity",
		},
	}
	for _, in := range seeds {
		if _, err := s.SaveLearning(ctx, in); err != nil {
			t.Fatalf("SaveLearning(%q): %v", in.ID, err)
		}
	}

	cases := []struct {
		name    string
		filter  store.LearningFilter
		wantIDs []string
	}{
		{
			name:    "case-insensitive single word matches active tab only",
			filter:  store.LearningFilter{Status: "active", Query: "coderabbit"},
			wantIDs: []string{"active-coderabbit"},
		},
		{
			name:    "uppercase query matches mixed-case content in candidate tab",
			filter:  store.LearningFilter{Status: "candidate", Query: "CODERABBIT"},
			wantIDs: []string{"candidate-coderabbit"},
		},
		{
			name:    "all statuses returns every matching learning",
			filter:  store.LearningFilter{Query: "coderabbit"},
			wantIDs: []string{"active-coderabbit", "candidate-coderabbit", "rejected-coderabbit"},
		},
		{
			name:    "multi-word query matches terms across title and evidence",
			filter:  store.LearningFilter{Query: "triage #348"},
			wantIDs: []string{"candidate-coderabbit"},
		},
		{
			name:    "multi-word query requires every term",
			filter:  store.LearningFilter{Query: "coderabbit gobin"},
			wantIDs: nil,
		},
		{
			name:    "matches category and source agent fields",
			filter:  store.LearningFilter{Query: "workflow claude"},
			wantIDs: []string{"candidate-coderabbit"},
		},
		{
			name:    "matches learning id field",
			filter:  store.LearningFilter{Query: "active-gobin"},
			wantIDs: []string{"active-gobin"},
		},
		{
			name:    "matches project field",
			filter:  store.LearningFilter{Query: "rapira"},
			wantIDs: []string{"candidate-coderabbit"},
		},
		{
			name:    "combines query with project filter",
			filter:  store.LearningFilter{Project: "rapira", Query: "coderabbit"},
			wantIDs: []string{"candidate-coderabbit"},
		},
		{
			name:    "combines query with general-only filter",
			filter:  store.LearningFilter{GeneralOnly: true, Query: "coderabbit"},
			wantIDs: []string{"active-coderabbit"},
		},
		{
			name:    "sql wildcard characters match literally",
			filter:  store.LearningFilter{Query: "100%_literal"},
			wantIDs: []string{"active-gobin"},
		},
		{
			name:    "percent character does not act as wildcard",
			filter:  store.LearningFilter{Query: "%"},
			wantIDs: []string{"active-gobin"},
		},
		{
			name:    "whitespace-only query returns all rows for status",
			filter:  store.LearningFilter{Status: "active", Query: "   \t  "},
			wantIDs: []string{"active-coderabbit", "active-gobin"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			rows, err := s.ListLearnings(ctx, tc.filter)
			if err != nil {
				t.Fatalf("ListLearnings(%+v): %v", tc.filter, err)
			}
			gotIDs := make([]string, 0, len(rows))
			for _, r := range rows {
				gotIDs = append(gotIDs, r.ID)
			}
			slices.Sort(gotIDs)
			want := slices.Clone(tc.wantIDs)
			slices.Sort(want)
			if !slices.Equal(gotIDs, want) {
				t.Fatalf("ListLearnings(%+v) IDs = %v, want %v", tc.filter, gotIDs, want)
			}
		})
	}
}

func TestStoreLearningEmbeddingsAndSimilarity(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	vQuery := unitVec(1024, 0, 1.0)
	vNear := make([]float32, 1024)
	vNear[0] = 0.98
	vNear[1] = 0.199
	vMid := make([]float32, 1024)
	vMid[0] = 0.8
	vMid[1] = 0.6
	vFar := unitVec(1024, 1, 1.0)

	// Save active learning with embedding directly.
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:        "active-near",
		Category:  "workflow",
		Title:     "Keep PRs small",
		Content:   "Keep pull requests focused on one change.",
		Status:    "active",
		Embedding: vNear,
	}); err != nil {
		t.Fatalf("SaveLearning active-near: %v", err)
	}
	// Save rejected learning without embedding, then backfill via ListUnembeddedLearnings + UpdateLearningEmbedding.
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "rejected-mid",
		Category: "engineering",
		Title:    "Revert PHP version",
		Content:  "Revert PHP in CI on incompatibility.",
		Status:   "rejected",
	}); err != nil {
		t.Fatalf("SaveLearning rejected-mid: %v", err)
	}
	// Save candidate learning with far embedding.
	if _, _, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:        "candidate-far",
		Project:   "krakozhia",
		Category:  "style",
		Title:     "Unrelated rule",
		Content:   "Completely different topic.",
		Embedding: vFar,
	}); err != nil {
		t.Fatalf("SaveCandidateLearning candidate-far: %v", err)
	}
	// Save another row without embedding to verify unembedded rows are excluded from similarity results.
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "unembedded-only",
		Category: "workflow",
		Title:    "No vector yet",
		Content:  "Waiting for embedding.",
		Status:   "active",
	}); err != nil {
		t.Fatalf("SaveLearning unembedded-only: %v", err)
	}

	unembedded, err := s.ListUnembeddedLearnings(ctx, 10)
	if err != nil {
		t.Fatalf("ListUnembeddedLearnings: %v", err)
	}
	var unembeddedIDs []string
	for _, l := range unembedded {
		unembeddedIDs = append(unembeddedIDs, l.ID)
	}
	slices.Sort(unembeddedIDs)
	if !slices.Equal(unembeddedIDs, []string{"rejected-mid", "unembedded-only"}) {
		t.Fatalf("unembedded IDs = %v, want [rejected-mid unembedded-only]", unembeddedIDs)
	}

	if err := s.UpdateLearningEmbedding(ctx, "rejected-mid", vMid); err != nil {
		t.Fatalf("UpdateLearningEmbedding: %v", err)
	}

	// Updating only evidence on active-near preserves its existing embedding.
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "active-near",
		Category: "workflow",
		Title:    "Keep PRs small",
		Content:  "Keep pull requests focused on one change.",
		Evidence: "Confirmed again in review.",
		Status:   "active",
	}); err != nil {
		t.Fatalf("SaveLearning evidence-only update: %v", err)
	}
	unembeddedAfterEvidence, err := s.ListUnembeddedLearnings(ctx, 10)
	if err != nil {
		t.Fatalf("ListUnembeddedLearnings after evidence update: %v", err)
	}
	if len(unembeddedAfterEvidence) != 1 || unembeddedAfterEvidence[0].ID != "unembedded-only" {
		t.Fatalf("unembedded after evidence update = %+v, want only unembedded-only", unembeddedAfterEvidence)
	}

	// FindSimilarLearnings returns embedded rows across all statuses ordered by cosine distance.
	similar, err := s.FindSimilarLearnings(ctx, vQuery, 0.42, 5)
	if err != nil {
		t.Fatalf("FindSimilarLearnings: %v", err)
	}
	if len(similar) != 2 || similar[0].ID != "active-near" || similar[1].ID != "rejected-mid" {
		t.Fatalf("FindSimilarLearnings(max=0.42) = %+v, want [active-near, rejected-mid]", similar)
	}
	if math.Abs(similar[0].Distance-0.02) > 0.005 || math.Abs(similar[1].Distance-0.20) > 0.005 {
		t.Fatalf("distances = [%f, %f], want ~[0.02, 0.20]", similar[0].Distance, similar[1].Distance)
	}

	// Editing content without passing a new embedding invalidates the stale embedding.
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "active-near",
		Category: "workflow",
		Title:    "Keep PRs small",
		Content:  "Keep pull requests under 10 commits and focused on one task.",
		Status:   "active",
	}); err != nil {
		t.Fatalf("SaveLearning content edit: %v", err)
	}
	unembeddedAfterEdit, err := s.ListUnembeddedLearnings(ctx, 10)
	if err != nil {
		t.Fatalf("ListUnembeddedLearnings after content edit: %v", err)
	}
	var afterEditIDs []string
	for _, l := range unembeddedAfterEdit {
		afterEditIDs = append(afterEditIDs, l.ID)
	}
	slices.Sort(afterEditIDs)
	if !slices.Equal(afterEditIDs, []string{"active-near", "unembedded-only"}) {
		t.Fatalf("unembedded after content edit = %v, want [active-near unembedded-only]", afterEditIDs)
	}
}

func TestStoreMergeCandidateLearning(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	if _, _, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:          "cand-rule",
		Project:     "krakozhia",
		Category:    "workflow",
		Title:       "Use default GOBIN",
		Content:     "Run go install with default GOBIN.",
		Evidence:    "[2026-12-01 krakozhia antigravity:s1] use default gobin",
		SourceAgent: "antigravity",
		Embedding:   unitVec(1024, 0, 1.0),
	}); err != nil {
		t.Fatalf("SaveCandidateLearning: %v", err)
	}
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "active-rule",
		Category: "workflow",
		Title:    "Active rule",
		Content:  "Must not be mutated by candidate merge.",
		Evidence: "original active evidence",
		Status:   "active",
	}); err != nil {
		t.Fatalf("SaveLearning active: %v", err)
	}
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "rejected-rule",
		Category: "workflow",
		Title:    "Rejected rule",
		Content:  "Must not be mutated by candidate merge.",
		Evidence: "original rejected evidence",
		Status:   "rejected",
	}); err != nil {
		t.Fatalf("SaveLearning rejected: %v", err)
	}

	cases := []struct {
		name           string
		targetID       string
		evidence       string
		sourceAgent    string
		wantMerged     bool
		wantSecretErr  bool
		wantEvidenceIn []string
	}{
		{
			name:           "appends new evidence to existing candidate and preserves project and content",
			targetID:       "cand-rule",
			evidence:       "[2026-12-01 krakozhia claude:s2] do not override gobin",
			sourceAgent:    "claude",
			wantMerged:     true,
			wantEvidenceIn: []string{"antigravity:s1", "claude:s2"},
		},
		{
			name:           "duplicate evidence substring is not appended twice",
			targetID:       "cand-rule",
			evidence:       "[2026-12-01 krakozhia claude:s2] do not override gobin",
			sourceAgent:    "claude",
			wantMerged:     true,
			wantEvidenceIn: []string{"antigravity:s1", "claude:s2"},
		},
		{
			name:        "skips active learning without overwriting",
			targetID:    "active-rule",
			evidence:    "new evidence",
			sourceAgent: "antigravity",
			wantMerged:  false,
		},
		{
			name:        "skips rejected learning without overwriting",
			targetID:    "rejected-rule",
			evidence:    "new evidence",
			sourceAgent: "antigravity",
			wantMerged:  false,
		},
		{
			name:        "missing target returns not merged without error",
			targetID:    "does-not-exist",
			evidence:    "new evidence",
			sourceAgent: "antigravity",
			wantMerged:  false,
		},
		{
			name:          "secret in evidence is rejected",
			targetID:      "cand-rule",
			evidence:      "token ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
			sourceAgent:   "antigravity",
			wantSecretErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got, merged, err := s.MergeCandidateLearning(ctx, tc.targetID, tc.evidence, tc.sourceAgent)
			if tc.wantSecretErr {
				if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
					t.Fatalf("expected FindingsError, got %v", err)
				}
				return
			}
			if err != nil {
				t.Fatalf("MergeCandidateLearning() err = %v", err)
			}
			if merged != tc.wantMerged {
				t.Fatalf("merged = %v, want %v (got=%+v)", merged, tc.wantMerged, got)
			}
			if tc.wantMerged {
				if got.Project != "krakozhia" || got.Title != "Use default GOBIN" || got.Status != "candidate" {
					t.Fatalf("merged candidate metadata mutated: %+v", got)
				}
				for _, sub := range tc.wantEvidenceIn {
					if !strings.Contains(got.Evidence, sub) {
						t.Fatalf("evidence %q missing %q", got.Evidence, sub)
					}
				}
				if strings.Count(got.Evidence, "claude:s2") != 1 {
					t.Fatalf("duplicate evidence appended: %q", got.Evidence)
				}
			}
		})
	}

	// Verify active and rejected rows stayed untouched.
	act, err := s.GetLearning(ctx, "active-rule")
	if err != nil || act.Evidence != "original active evidence" {
		t.Fatalf("active-rule was modified: %+v, err=%v", act, err)
	}
	rej, err := s.GetLearning(ctx, "rejected-rule")
	if err != nil || rej.Evidence != "original rejected evidence" {
		t.Fatalf("rejected-rule was modified: %+v, err=%v", rej, err)
	}
}

func TestNormalizeLearningLanguages(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		in      []string
		want    []string
		wantErr bool
	}{
		{
			name: "nil input returns empty slice",
			in:   nil,
			want: []string{},
		},
		{
			name: "whitespace entries skipped",
			in:   []string{"", "   ", "\t"},
			want: []string{},
		},
		{
			name: "lowercased deduplicated and sorted",
			in:   []string{"Rust", " go ", "GO", "c"},
			want: []string{"c", "go", "rust"},
		},
		{
			name: "canonical aliases normalized",
			in:   []string{"Golang", "rs", "C++", "TS", "js", "py", "tf", "hcl", "bash", "fish", "Dockerfile", "k8s"},
			want: []string{"cpp", "docker", "go", "javascript", "kubernetes", "python", "rust", "shell", "terraform", "typescript"},
		},
		{
			name: "custom lowercase slug with hyphen accepted",
			in:   []string{"objective-c", "zig"},
			want: []string{"objective-c", "zig"},
		},
		{
			name:    "reserved keyword none rejected",
			in:      []string{"none"},
			wantErr: true,
		},
		{
			name:    "reserved keyword all rejected",
			in:      []string{"all"},
			wantErr: true,
		},
		{
			name:    "whitespace inside token rejected",
			in:      []string{"go lang"},
			wantErr: true,
		},
		{
			name:    "slash inside token rejected",
			in:      []string{"go/v2"},
			wantErr: true,
		},
		{
			name:    "leading hyphen rejected",
			in:      []string{"-go"},
			wantErr: true,
		},
		{
			name:    "invalid punctuation rejected",
			in:      []string{"go!"},
			wantErr: true,
		},
		{
			name:    "token over 32 characters rejected",
			in:      []string{strings.Repeat("a", 33)},
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.NormalizeLearningLanguages(tc.in)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("NormalizeLearningLanguages(%v) err = %v, want ErrInvalidInput", tc.in, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("NormalizeLearningLanguages(%v) unexpected err: %v", tc.in, err)
			}
			if got == nil {
				t.Fatalf("NormalizeLearningLanguages(%v) returned nil slice, want non-nil", tc.in)
			}
			if !slices.Equal(got, tc.want) {
				t.Fatalf("NormalizeLearningLanguages(%v) = %v, want %v", tc.in, got, tc.want)
			}
		})
	}
}

func TestParseLearningLanguages(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		raw     string
		want    []string
		wantErr bool
	}{
		{
			name: "empty string returns empty slice",
			raw:  "",
			want: []string{},
		},
		{
			name: "comma list normalized and deduplicated",
			raw:  "Golang, ts, go, , rs",
			want: []string{"go", "rust", "typescript"},
		},
		{
			name:    "invalid token in list rejected",
			raw:     "go, bad/lang",
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.ParseLearningLanguages(tc.raw)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("ParseLearningLanguages(%q) err = %v, want ErrInvalidInput", tc.raw, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("ParseLearningLanguages(%q) unexpected err: %v", tc.raw, err)
			}
			if !slices.Equal(got, tc.want) {
				t.Fatalf("ParseLearningLanguages(%q) = %v, want %v", tc.raw, got, tc.want)
			}
		})
	}
}

func TestStoreLearningLanguagesLifecycleAndFiltering(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	seeds := []store.SaveLearningInput{
		{
			ID:       "global-ste",
			Category: "style",
			Title:    "Use STE",
			Content:  "Write short active-voice sentences.",
			Status:   "active",
		},
		{
			ID:        "go-named-structs",
			Category:  "engineering",
			Languages: []string{"Golang"},
			Title:     "Return named structs",
			Content:   "Return a named struct instead of opaque callbacks.",
			Status:    "active",
		},
		{
			ID:        "ffi-boundary",
			Category:  "engineering",
			Languages: []string{"rs", "C"},
			Title:     "Keep FFI layout explicit",
			Content:   "Verify struct alignment across the boundary.",
			Status:    "active",
		},
		{
			ID:        "php-strict",
			Category:  "engineering",
			Languages: []string{"php"},
			Title:     "Declare strict types",
			Content:   "Enable strict_types in library files.",
			Status:    "active",
		},
		{
			ID:        "rapira-rust",
			Project:   "rapira",
			Category:  "engineering",
			Languages: []string{"rust"},
			Title:     "Keep SAPI guards sound",
			Content:   "Do not unwind across C frames.",
			Status:    "active",
		},
		{
			ID:       "rapira-general",
			Project:  "rapira",
			Category: "workflow",
			Title:    "Verify contract parity",
			Content:  "Check PHP contract stubs before release.",
			Status:   "active",
		},
	}
	for _, in := range seeds {
		saved, err := s.SaveLearning(ctx, in)
		if err != nil {
			t.Fatalf("SaveLearning(%q): %v", in.ID, err)
		}
		wantLangs, err := store.NormalizeLearningLanguages(in.Languages)
		if err != nil {
			t.Fatalf("NormalizeLearningLanguages(%q): %v", in.ID, err)
		}
		if !slices.Equal(saved.Languages, wantLangs) {
			t.Fatalf("SaveLearning(%q) languages = %v, want %v", in.ID, saved.Languages, wantLangs)
		}
	}

	// Verify GetLearning returns normalized languages.
	gotFFI, err := s.GetLearning(ctx, "ffi-boundary")
	if err != nil {
		t.Fatalf("GetLearning(ffi-boundary): %v", err)
	}
	if !slices.Equal(gotFFI.Languages, []string{"c", "rust"}) {
		t.Fatalf("GetLearning(ffi-boundary) languages = %v, want [c rust]", gotFFI.Languages)
	}

	// Verify ListLearningLanguages returns sorted distinct languages.
	allLangs, err := s.ListLearningLanguages(ctx)
	if err != nil {
		t.Fatalf("ListLearningLanguages(): %v", err)
	}
	if !slices.Equal(allLangs, []string{"c", "go", "php", "rust"}) {
		t.Fatalf("ListLearningLanguages() = %v, want [c go php rust]", allLangs)
	}

	cases := []struct {
		name    string
		filter  store.LearningFilter
		wantIDs []string
	}{
		{
			name: "go session returns agnostic and go general learnings only",
			filter: store.LearningFilter{
				Project:                 "krakozhia",
				IncludeGeneral:          true,
				Status:                  "active",
				Languages:               []string{"go"},
				IncludeLanguageAgnostic: true,
			},
			wantIDs: []string{"global-ste", "go-named-structs"},
		},
		{
			name: "polyglot rapira session includes project and matching language learnings",
			filter: store.LearningFilter{
				Project:                 "rapira",
				IncludeGeneral:          true,
				Status:                  "active",
				Languages:               []string{"rust", "php"},
				IncludeLanguageAgnostic: true,
			},
			wantIDs: []string{"ffi-boundary", "global-ste", "php-strict", "rapira-general", "rapira-rust"},
		},
		{
			name: "exact language filter with alias excludes agnostic learnings",
			filter: store.LearningFilter{
				Status:    "active",
				Languages: []string{"Golang"},
			},
			wantIDs: []string{"go-named-structs"},
		},
		{
			name: "language-agnostic-only filter excludes language-scoped learnings",
			filter: store.LearningFilter{
				Status:               "active",
				LanguageAgnosticOnly: true,
			},
			wantIDs: []string{"global-ste", "rapira-general"},
		},
		{
			name: "omitted languages fails open for backwards compatibility",
			filter: store.LearningFilter{
				Project:        "krakozhia",
				IncludeGeneral: true,
				Status:         "active",
			},
			wantIDs: []string{"ffi-boundary", "global-ste", "go-named-structs", "php-strict"},
		},
		{
			name: "full-text query matches language column",
			filter: store.LearningFilter{
				Status: "active",
				Query:  "rust",
			},
			wantIDs: []string{"ffi-boundary", "rapira-rust"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			rows, err := s.ListLearnings(ctx, tc.filter)
			if err != nil {
				t.Fatalf("ListLearnings(%+v): %v", tc.filter, err)
			}
			gotIDs := make([]string, 0, len(rows))
			for _, r := range rows {
				gotIDs = append(gotIDs, r.ID)
			}
			slices.Sort(gotIDs)
			if !slices.Equal(gotIDs, tc.wantIDs) {
				t.Fatalf("ListLearnings(%+v) IDs = %v, want %v", tc.filter, gotIDs, tc.wantIDs)
			}
		})
	}

	// Verify UpdateLearningLanguages updates, clears, and validates errors.
	updated, err := s.UpdateLearningLanguages(ctx, "go-named-structs", []string{"Golang", "c"})
	if err != nil {
		t.Fatalf("UpdateLearningLanguages(update): %v", err)
	}
	if !slices.Equal(updated.Languages, []string{"c", "go"}) {
		t.Fatalf("UpdateLearningLanguages languages = %v, want [c go]", updated.Languages)
	}
	cleared, err := s.UpdateLearningLanguages(ctx, "go-named-structs", nil)
	if err != nil {
		t.Fatalf("UpdateLearningLanguages(clear): %v", err)
	}
	if len(cleared.Languages) != 0 {
		t.Fatalf("UpdateLearningLanguages(clear) = %v, want empty", cleared.Languages)
	}
	if _, err := s.UpdateLearningLanguages(ctx, "go-named-structs", []string{"bad/lang"}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("UpdateLearningLanguages(invalid) err = %v, want ErrInvalidInput", err)
	}
	if _, err := s.UpdateLearningLanguages(ctx, "missing-id", []string{"go"}); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("UpdateLearningLanguages(missing) err = %v, want ErrNotFound", err)
	}

	// Verify SaveCandidateLearning stores languages and keeps manually assigned candidate languages on conflict.
	cand, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:        "cand-lang-rule",
		Category:  "engineering",
		Languages: []string{"ts"},
		Title:     "Avoid type assertions",
		Content:   "Use type guards instead of unchecked assertions.",
		Evidence:  "s1",
	})
	if err != nil || !saved {
		t.Fatalf("SaveCandidateLearning(insert) = %+v, saved=%v, err=%v", cand, saved, err)
	}
	if !slices.Equal(cand.Languages, []string{"typescript"}) {
		t.Fatalf("candidate languages = %v, want [typescript]", cand.Languages)
	}
	cand2, saved2, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:        "cand-lang-rule",
		Category:  "engineering",
		Languages: []string{"javascript"},
		Title:     "Avoid type assertions",
		Content:   "Use type guards instead of unchecked assertions.",
		Evidence:  "s2",
	})
	if err != nil || !saved2 {
		t.Fatalf("SaveCandidateLearning(conflict) = %+v, saved=%v, err=%v", cand2, saved2, err)
	}
	if !slices.Equal(cand2.Languages, []string{"typescript"}) {
		t.Fatalf("candidate languages overwritten on conflict: %v, want [typescript]", cand2.Languages)
	}
}

func TestLearningConflictErrorFormatting(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name        string
		err         store.LearningConflictError
		wantContain []string
	}{
		{
			name: "protected rejected status",
			err: store.LearningConflictError{
				Reason:   "protected_status",
				Existing: store.Learning{ID: "hold-docs", Status: "rejected"},
			},
			wantContain: []string{`"hold-docs"`, "already rejected"},
		},
		{
			name: "protected archived status",
			err: store.LearningConflictError{
				Reason:   "protected_status",
				Existing: store.Learning{ID: "old-rule", Status: "archived"},
			},
			wantContain: []string{`"old-rule"`, "is archived"},
		},
		{
			name: "protected active status names project scope",
			err: store.LearningConflictError{
				Reason:   "protected_status",
				Existing: store.Learning{ID: "active-rule", Project: "rapira", Status: "active"},
			},
			wantContain: []string{`"active-rule"`, `status "active"`, "project=rapira"},
		},
		{
			name: "duplicate of active general rule includes distance when present",
			err: store.LearningConflictError{
				Reason:   "duplicate",
				Existing: store.Learning{ID: "named-structs", Title: "Prefer named structs", Status: "active"},
				Distance: new(0.042),
			},
			wantContain: []string{`"named-structs"`, "project=general", "cosine_distance=0.042", `project="general"`},
		},
		{
			name: "duplicate of rejected rule warns not to recreate",
			err: store.LearningConflictError{
				Reason:   "duplicate",
				Existing: store.Learning{ID: "bad-task", Project: "roadrunner", Title: "Replace gzip", Status: "rejected"},
			},
			wantContain: []string{"rejected learning", `"bad-task"`, "project=roadrunner", "do not recreate"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if !errors.Is(&tc.err, store.ErrConflict) {
				t.Fatalf("LearningConflictError must unwrap to ErrConflict")
			}
			msg := tc.err.Error()
			for _, sub := range tc.wantContain {
				if !strings.Contains(msg, sub) {
					t.Fatalf("Error() = %q, want substring %q", msg, sub)
				}
			}
		})
	}
}

func TestStoreProposeLearningAndDedup(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	vBase := unitVec(1024, 0, 1.0)
	vNear := make([]float32, 1024)
	vNear[0] = 0.98
	vNear[1] = 0.199 // cosine dist ~0.02 <= 0.14
	vDistinct := make([]float32, 1024)
	vDistinct[0] = 0.80
	vDistinct[2] = 0.60 // cosine dist = 0.20 > 0.14 and <= 0.24
	vFar := make([]float32, 1024)
	vFar[0] = 0.60
	vFar[3] = 0.80 // cosine dist = 0.40 > 0.24

	// Seed one active, one promoted, one rejected, and one archived learning.
	for _, seed := range []store.SaveLearningInput{
		{
			ID:        "active-rust-structs",
			Languages: []string{"rust"},
			Category:  "engineering",
			Title:     "Prefer private named structs over tuples",
			Content:   "Use named structs for multi-field Rust values.",
			Evidence:  "Always use named structs in Rust; never return opaque multi-field tuples.",
			Status:    "active",
			Embedding: vBase,
		},
		{
			ID:       "promoted-ste",
			Category: "style",
			Title:    "Use Simplified Technical English",
			Content:  "Write short active-voice sentences.",
			Status:   "promoted",
		},
		{
			ID:       "rejected-release-hold",
			Project:  "roadrunner",
			Category: "workflow",
			Title:    "Hold docs PR until v3.5.0",
			Content:  "Keep the compression docs PR open until the release.",
			Status:   "rejected",
		},
		{
			ID:       "archived-old-guide",
			Category: "workflow",
			Title:    "Archived legacy rule",
			Content:  "Superseded by a concise guide pointer.",
			Status:   "archived",
		},
	} {
		if _, err := s.SaveLearning(ctx, seed); err != nil {
			t.Fatalf("seed %s: %v", seed.ID, err)
		}
	}

	// Nil input rejected.
	if _, err := s.ProposeLearning(ctx, nil); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("ProposeLearning(nil) err = %v, want ErrInvalidInput", err)
	}

	// New proposal forces candidate status even when caller requests active.
	cand, err := s.ProposeLearning(ctx, &store.SaveLearningInput{
		ID:          "prefer-switch-case",
		Languages:   []string{"go"},
		Category:    "style",
		Title:       "Prefer switch case over if-else",
		Content:     "Use switch case with default instead of if-else chains.",
		Evidence:    "First user correction",
		Status:      "active",
		SourceAgent: "opencode",
		Embedding:   unitVec(1024, 5, 1.0),
	})
	if err != nil {
		t.Fatalf("ProposeLearning new: %v", err)
	}
	if cand.Status != "candidate" {
		t.Fatalf("ProposeLearning status = %q, want candidate", cand.Status)
	}

	// Updating same candidate ID stays candidate and appends new evidence.
	updatedCand, err := s.ProposeLearning(ctx, &store.SaveLearningInput{
		ID:          "prefer-switch-case",
		Languages:   []string{"go"},
		Category:    "style",
		Title:       "Prefer switch case over if-else",
		Content:     "Use switch case with default instead of long if-else chains.",
		Evidence:    "Second user correction",
		SourceAgent: "opencode",
		Embedding:   unitVec(1024, 5, 1.0),
	})
	if err != nil {
		t.Fatalf("ProposeLearning update candidate: %v", err)
	}
	if updatedCand.Status != "candidate" ||
		!strings.Contains(updatedCand.Evidence, "First user correction") ||
		!strings.Contains(updatedCand.Evidence, "Second user correction") {
		t.Fatalf("updatedCand = %+v", updatedCand)
	}

	conflictCases := []struct {
		name           string
		in             store.SaveLearningInput
		wantReason     string
		wantExistingID string
		wantDistance   bool
	}{
		{
			name: "blocks overwrite of active row by same id",
			in: store.SaveLearningInput{
				ID:       "active-rust-structs",
				Category: "engineering",
				Title:    "Different title",
				Content:  "Different content",
			},
			wantReason:     "protected_status",
			wantExistingID: "active-rust-structs",
		},
		{
			name: "blocks overwrite of promoted row by same id",
			in: store.SaveLearningInput{
				ID:       "promoted-ste",
				Category: "style",
				Title:    "Different title",
				Content:  "Different content",
			},
			wantReason:     "protected_status",
			wantExistingID: "promoted-ste",
		},
		{
			name: "blocks overwrite of rejected row by same id",
			in: store.SaveLearningInput{
				ID:       "rejected-release-hold",
				Category: "workflow",
				Title:    "Different title",
				Content:  "Different content",
			},
			wantReason:     "protected_status",
			wantExistingID: "rejected-release-hold",
		},
		{
			name: "blocks overwrite of archived row by same id",
			in: store.SaveLearningInput{
				ID:       "archived-old-guide",
				Category: "workflow",
				Title:    "Different title",
				Content:  "Different content",
			},
			wantReason:     "protected_status",
			wantExistingID: "archived-old-guide",
		},
		{
			name: "blocks normalized title duplicate with tabs newlines and case differences",
			in: store.SaveLearningInput{
				ID:       "docs-release-hold-copy",
				Project:  "docs",
				Category: "workflow",
				Title:    "\tHOLD   docs PR\nuntil v3.5.0  ",
				Content:  "Unique body copy for another repo.",
			},
			wantReason:     "duplicate",
			wantExistingID: "rejected-release-hold",
		},
		{
			name: "blocks normalized content duplicate across projects",
			in: store.SaveLearningInput{
				ID:       "rapira-named-structs-copy",
				Project:  "rapira",
				Category: "engineering",
				Title:    "Completely different title",
				Content:  "  use  named structs\tfor multi-field rust values. ",
			},
			wantReason:     "duplicate",
			wantExistingID: "active-rust-structs",
		},
		{
			name: "blocks duplicate of pending candidate under another id",
			in: store.SaveLearningInput{
				ID:       "roadrunner-switch-copy",
				Project:  "roadrunner",
				Category: "style",
				Title:    "Prefer switch case over if-else",
				Content:  "Another copy in another project.",
			},
			wantReason:     "duplicate",
			wantExistingID: "prefer-switch-case",
		},
		{
			name: "blocks semantic near duplicate within 0.14",
			in: store.SaveLearningInput{
				ID:        "rust-tuples-semantic-dup",
				Project:   "rapira",
				Category:  "engineering",
				Title:     "Avoid Rust tuples for multi-field state",
				Content:   "Prefer explicit private structs over anonymous tuples.",
				Embedding: vNear,
			},
			wantReason:     "duplicate",
			wantExistingID: "active-rust-structs",
			wantDistance:   true,
		},
		{
			name: "blocks same-evidence paraphrase within 0.24",
			in: store.SaveLearningInput{
				ID:        "rust-tuples-same-quote-dup",
				Project:   "rapira",
				Category:  "engineering",
				Title:     "Keep Rust return fields named",
				Content:   "Create small structs when returning paired numbers in Rust.",
				Evidence:  "never return opaque multi-field tuples.",
				Embedding: vDistinct,
			},
			wantReason:     "duplicate",
			wantExistingID: "active-rust-structs",
			wantDistance:   true,
		},
	}

	for _, tc := range conflictCases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := s.ProposeLearning(ctx, &tc.in)
			if !errors.Is(err, store.ErrConflict) {
				t.Fatalf("ProposeLearning() err = %v, want ErrConflict", err)
			}
			ce, ok := errors.AsType[*store.LearningConflictError](err)
			if !ok {
				t.Fatalf("err type = %T, want *store.LearningConflictError", err)
			}
			if ce.Reason != tc.wantReason || ce.Existing.ID != tc.wantExistingID {
				t.Fatalf("conflict = {reason:%q existing:%q}, want {reason:%q existing:%q}", ce.Reason, ce.Existing.ID, tc.wantReason, tc.wantExistingID)
			}
			if (ce.Distance != nil) != tc.wantDistance {
				t.Fatalf("conflict distance = %v, wantDistance=%v", ce.Distance, tc.wantDistance)
			}
		})
	}

	// Distinct rule beyond 0.14 without overlapping evidence succeeds.
	if _, err := s.ProposeLearning(ctx, &store.SaveLearningInput{
		ID:        "rust-ffi-layout",
		Category:  "engineering",
		Title:     "Keep Rust FFI layouts explicit",
		Content:   "Annotate FFI structs with repr(C).",
		Embedding: vDistinct,
	}); err != nil {
		t.Fatalf("ProposeLearning distinct rule beyond 0.14: %v", err)
	}
	// Distinct rule beyond 0.24 even with shared evidence paragraph succeeds.
	if _, err := s.ProposeLearning(ctx, &store.SaveLearningInput{
		ID:        "rust-separate-rule-same-paragraph",
		Category:  "engineering",
		Title:     "Separate rule from same user message",
		Content:   "Document safety preconditions on every unsafe Rust block.",
		Evidence:  "never return opaque multi-field tuples.",
		Embedding: vFar,
	}); err != nil {
		t.Fatalf("ProposeLearning distinct rule beyond 0.24 with shared evidence: %v", err)
	}
	// SaveCandidateLearning drops semantic duplicates of active rows and merges semantic duplicates of candidate rows.
	if _, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:        "race-dup-active",
		Category:  "engineering",
		Title:     "Race dup active",
		Content:   "Another wording of named structs.",
		Embedding: vNear,
	}); err != nil || saved {
		t.Fatalf("SaveCandidateLearning semantic dup of active = saved:%v err:%v; want false, nil", saved, err)
	}
	if err := s.UpdateLearningEmbedding(ctx, "prefer-switch-case", unitVec(1024, 7, 1.0)); err != nil {
		t.Fatalf("UpdateLearningEmbedding prefer-switch-case: %v", err)
	}
	vCandNear := make([]float32, 1024)
	vCandNear[7] = 0.99
	vCandNear[8] = 0.14
	mergedCand, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:        "race-dup-cand",
		Category:  "style",
		Title:     "Use switch statements",
		Content:   "Avoid chained if-else statements.",
		Evidence:  "merged from racing candidate save",
		Embedding: vCandNear,
	})
	if err != nil || !saved || mergedCand.ID != "prefer-switch-case" || !strings.Contains(mergedCand.Evidence, "merged from racing candidate save") {
		t.Fatalf("SaveCandidateLearning semantic dup of candidate = (%+v, saved=%v, err=%v)", mergedCand, saved, err)
	}
	// SaveCandidateLearning must respect protected status on cand.id BEFORE cross-ID candidate merging.
	if _, saved, err := s.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:        "rejected-release-hold",
		Category:  "style",
		Title:     "Switch phrasing colliding with candidate",
		Content:   "Should not merge into prefer-switch-case when own ID is rejected.",
		Evidence:  "must not leak into prefer-switch-case",
		Embedding: vCandNear,
	}); err != nil || saved {
		t.Fatalf("SaveCandidateLearning with rejected own ID = saved:%v err:%v; want false, nil", saved, err)
	}
	afterRejCheck, err := s.GetLearning(ctx, "prefer-switch-case")
	if err != nil || strings.Contains(afterRejCheck.Evidence, "must not leak into prefer-switch-case") {
		t.Fatalf("rejected own ID leaked evidence into candidate: %+v, err=%v", afterRejCheck, err)
	}

	// Prefixed worker evidence lines compare quote bodies across dates/sessions and ignore truncated prefixes.
	vPref := unitVec(1024, 15, 1.0)
	vPrefNear := make([]float32, 1024)
	vPrefNear[15] = 0.80
	vPrefNear[16] = 0.60 // Cosine distance 0.20 is within the 0.24 threshold.
	if _, err := s.ProposeLearning(ctx, &store.SaveLearningInput{
		ID:        "prefixed-quote-seed",
		Category:  "workflow",
		Title:     "Seed prefixed worker quote",
		Content:   "Keep pull requests narrowly scoped.",
		Evidence:  "[2026-12-12 my-long-project-name antigravity:sess-1] Always keep pull requests focused on one single topic.\n[2026-12-12 my-long-project-name antigravity:",
		Embedding: vPref,
	}); err != nil {
		t.Fatalf("ProposeLearning prefixed-quote-seed: %v", err)
	}
	if _, err := s.ProposeLearning(ctx, &store.SaveLearningInput{
		ID:        "prefixed-quote-dup-other-day",
		Category:  "workflow",
		Title:     "Duplicate quote from later day",
		Content:   "Keep each pull request limited to a single change.",
		Evidence:  "[2026-12-13 my-long-project-name claude:sess-2] Always keep pull requests focused on one single topic.",
		Embedding: vPrefNear,
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("cross-day prefixed quote dup err = %v, want ErrConflict", err)
	}
	if _, err := s.ProposeLearning(ctx, &store.SaveLearningInput{
		ID:        "prefixed-quote-distinct-rule",
		Category:  "workflow",
		Title:     "Distinct rule with same prefix date/project",
		Content:   "Include migration rollbacks in deployment plans.",
		Evidence:  "[2026-12-12 my-long-project-name antigravity:sess-3] Always document rollback commands for schema changes.",
		Embedding: vPrefNear,
	}); err != nil {
		t.Fatalf("distinct rule sharing only truncated prefix should succeed, got %v", err)
	}

	// SaveLearning with Deduplicate=true allows same-ID updates and blocks cross-ID duplicates.
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "active-rust-structs",
		Languages:   []string{"rust"},
		Category:    "engineering",
		Title:       "Prefer private named structs over tuples",
		Content:     "Use named structs for multi-field Rust values.",
		Status:      "active",
		Embedding:   vBase,
		Deduplicate: true,
	}); err != nil {
		t.Fatalf("SaveLearning Deduplicate self-update: %v", err)
	}
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "cli-dup-attempt",
		Project:     "rapira",
		Category:    "engineering",
		Title:       "Prefer private named structs over tuples",
		Content:     "Duplicate from CLI.",
		Status:      "active",
		Deduplicate: true,
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("SaveLearning Deduplicate cross-id err = %v, want ErrConflict", err)
	}

	// Concurrent ProposeLearning calls for 3 projects with identical content persist exactly 1 row.
	var (
		wg       sync.WaitGroup
		mu       sync.Mutex
		savedCnt int
		confCnt  int
	)
	for _, proj := range []string{"compression", "roadrunner", "docs"} {
		wg.Go(func() {
			_, pErr := s.ProposeLearning(ctx, &store.SaveLearningInput{
				ID:        proj + "-concurrent-dup",
				Project:   proj,
				Category:  "engineering",
				Title:     "Concurrent duplicate title",
				Content:   "Concurrent duplicate content.",
				Embedding: unitVec(1024, 9, 1.0),
			})
			mu.Lock()
			defer mu.Unlock()
			switch {
			case pErr == nil:
				savedCnt++
			case errors.Is(pErr, store.ErrConflict):
				confCnt++
			default:
				t.Errorf("unexpected error for %s: %v", proj, pErr)
			}
		})
	}
	wg.Wait()
	if savedCnt != 1 || confCnt != 2 {
		t.Fatalf("concurrent ProposeLearning: saved=%d conflicts=%d, want 1 and 2", savedCnt, confCnt)
	}
}

func TestStoreLearningBatchOverlapsAndCandidateMerge(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	vBase := unitVec(1024, 0, 1.0)
	vClose := make([]float32, 1024)
	vClose[0] = 0.85
	vClose[1] = 0.5268 // cosine dist ~0.15
	vMid := make([]float32, 1024)
	vMid[0] = 0.72
	vMid[2] = 0.6940 // cosine dist ~0.28
	vFar := unitVec(1024, 5, 1.0)

	for _, seed := range []store.SaveLearningInput{
		{
			ID:        "cand-primary",
			Project:   "redlamp.me",
			Category:  "style",
			Title:     "Primary pixel art rule",
			Content:   "Check faces and hands at play size.",
			Evidence:  "Primary quote",
			Status:    "candidate",
			Embedding: vBase,
		},
		{
			ID:        "cand-duplicate",
			Project:   "redlamp.me",
			Languages: []string{"typescript"},
			Category:  "style",
			Title:     "Secondary pixel art rule",
			Content:   "Inspect sprites in enlarged crops.",
			Evidence:  "Primary quote\nSecondary crop quote",
			Status:    "candidate",
			Embedding: vClose,
		},
		{
			ID:        "active-neighbor",
			Project:   "redlamp.me",
			Category:  "style",
			Title:     "Active visual consistency rule",
			Content:   "Keep game scenes visually consistent.",
			Status:    "active",
			Embedding: vMid,
		},
		{
			ID:        "far-active",
			Category:  "workflow",
			Title:     "Unrelated workflow rule",
			Content:   "Completely unrelated rule.",
			Status:    "active",
			Embedding: vFar,
		},
		{
			ID:       "cand-unembedded",
			Category: "workflow",
			Title:    "No vector candidate",
			Content:  "Candidate without embedding.",
			Status:   "candidate",
		},
	} {
		if _, err := s.SaveLearning(ctx, seed); err != nil {
			t.Fatalf("SaveLearning %s: %v", seed.ID, err)
		}
	}

	// Add an outgoing and incoming manual link on cand-duplicate to verify repointing in both directions on merge.
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "learning", SourceID: "cand-duplicate",
		TargetKind: "learning", TargetID: "active-neighbor",
		Relation: "related_to", Source: "manual", Note: "kept outgoing on merge",
	}); err != nil {
		t.Fatalf("AddRecordLink outgoing: %v", err)
	}
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "learning", SourceID: "far-active",
		TargetKind: "learning", TargetID: "cand-duplicate",
		Relation: "related_to", Source: "manual", Note: "kept incoming on merge",
	}); err != nil {
		t.Fatalf("AddRecordLink incoming: %v", err)
	}

	overlaps, err := s.FindSimilarLearningsBatch(ctx, []string{"cand-primary", "cand-unembedded"}, 0.35, 2)
	if err != nil {
		t.Fatalf("FindSimilarLearningsBatch: %v", err)
	}
	gotPrimary := overlaps["cand-primary"]
	if len(gotPrimary) != 2 || gotPrimary[0].ID != "cand-duplicate" || gotPrimary[1].ID != "active-neighbor" {
		t.Fatalf("overlaps[cand-primary] = %+v, want [cand-duplicate, active-neighbor]", gotPrimary)
	}
	if len(overlaps["cand-unembedded"]) != 0 {
		t.Fatalf("overlaps[cand-unembedded] = %+v, want empty", overlaps["cand-unembedded"])
	}

	// Self merge rejected with ErrInvalidInput; non-candidate rejected with ErrConflict; missing rejected with ErrNotFound.
	if _, err := s.MergeAndDeleteCandidateLearning(ctx, "cand-primary", "cand-primary"); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("self merge err = %v, want ErrInvalidInput", err)
	}
	if _, err := s.MergeAndDeleteCandidateLearning(ctx, "cand-duplicate", "active-neighbor"); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("merge into active err = %v, want ErrConflict", err)
	}
	if _, err := s.MergeAndDeleteCandidateLearning(ctx, "active-neighbor", "cand-primary"); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("merge from active err = %v, want ErrConflict", err)
	}
	if _, err := s.MergeAndDeleteCandidateLearning(ctx, "missing", "cand-primary"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("merge missing err = %v, want ErrNotFound", err)
	}

	// Merging cand-duplicate into cand-primary appends deduplicated evidence, adopts languages, repoints links, and deletes source.
	merged, err := s.MergeAndDeleteCandidateLearning(ctx, "cand-duplicate", "cand-primary")
	if err != nil {
		t.Fatalf("MergeAndDeleteCandidateLearning: %v", err)
	}
	if merged.ID != "cand-primary" || merged.Evidence != "Primary quote\nSecondary crop quote" || !slices.Equal(merged.Languages, []string{"typescript"}) {
		t.Fatalf("merged candidate = %+v", merged)
	}
	if _, err := s.GetLearning(ctx, "cand-duplicate"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("source candidate should be deleted, got err=%v", err)
	}
	incomingLinks, err := s.ListRecordLinks(ctx, "learning", "cand-primary")
	if err != nil || len(incomingLinks) != 1 || incomingLinks[0].SourceID != "far-active" || incomingLinks[0].Source != "manual" || incomingLinks[0].Note != "kept incoming on merge" {
		t.Fatalf("repointed incoming links = %+v, err=%v", incomingLinks, err)
	}
	outgoingLinks, err := s.ListRecordLinks(ctx, "learning", "active-neighbor")
	if err != nil || len(outgoingLinks) != 1 || outgoingLinks[0].SourceID != "cand-primary" || outgoingLinks[0].Source != "manual" || outgoingLinks[0].Note != "kept outgoing on merge" {
		t.Fatalf("repointed outgoing links = %+v, err=%v", outgoingLinks, err)
	}
}

func TestStoreFindSimilarLearningsBatchTargetStatusFilter(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	vecWithCosine := func(cos float32, orthIdx int) []float32 {
		v := make([]float32, 1024)
		v[0] = cos
		v[orthIdx] = float32(math.Sqrt(float64(1 - cos*cos)))
		return v
	}

	for _, seed := range []store.SaveLearningInput{
		{
			ID: "act-src", Category: "engineering", Title: "Source active rule",
			Content: "Use guard clauses.", Status: "active", Embedding: unitVec(1024, 0, 1.0),
		},
		{
			ID: "rej-near", Category: "engineering", Title: "Rejected closest rule",
			Content: "Rejected close rule.", Status: "rejected", Embedding: vecWithCosine(0.95, 1),
		},
		{
			ID: "arch-near", Category: "engineering", Title: "Archived near rule",
			Content: "Archived near rule.", Status: "archived", Embedding: vecWithCosine(0.91, 2),
		},
		{
			ID: "prom-near", Category: "engineering", Title: "Promoted near rule",
			Content: "Promoted near rule.", Status: "promoted", Embedding: vecWithCosine(0.88, 3),
		},
		{
			ID: "act-peer", Category: "engineering", Title: "Active peer rule",
			Content: "Active overlapping rule.", Status: "active", Embedding: vecWithCosine(0.84, 4),
		},
		{
			ID: "cand-peer", Category: "engineering", Title: "Candidate peer rule",
			Content: "Candidate overlapping rule.", Status: "candidate", Embedding: vecWithCosine(0.78, 5),
		},
		{
			ID: "act-far", Category: "workflow", Title: "Unrelated active rule",
			Content: "Far away rule.", Status: "active", Embedding: unitVec(1024, 6, 1.0),
		},
	} {
		if _, err := s.SaveLearning(ctx, seed); err != nil {
			t.Fatalf("SaveLearning %s: %v", seed.ID, err)
		}
	}

	tests := []struct {
		name           string
		targetStatuses []store.LearningStatus
		wantIDs        []string
	}{
		{
			name:           "unfiltered returns nearest neighbors regardless of status",
			targetStatuses: nil,
			wantIDs:        []string{"rej-near", "arch-near"},
		},
		{
			name:           "active and candidate filter skips closer non-mergeable statuses before limit",
			targetStatuses: []store.LearningStatus{store.LearningStatusActive, store.LearningStatusCandidate},
			wantIDs:        []string{"act-peer", "cand-peer"},
		},
		{
			name:           "active-only filter excludes candidate neighbors",
			targetStatuses: []store.LearningStatus{store.LearningStatusActive},
			wantIDs:        []string{"act-peer"},
		},
		{
			name:           "whitespace and duplicate target statuses normalize cleanly",
			targetStatuses: []store.LearningStatus{" active ", "", store.LearningStatusActive},
			wantIDs:        []string{"act-peer"},
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			overlaps, err := s.FindSimilarLearningsBatch(ctx, []string{"act-src"}, store.LearningOverlapMaxDistance, 2, tc.targetStatuses...)
			if err != nil {
				t.Fatalf("FindSimilarLearningsBatch: %v", err)
			}
			refs := overlaps["act-src"]
			gotIDs := make([]string, 0, len(refs))
			for _, ref := range refs {
				gotIDs = append(gotIDs, ref.ID)
			}
			if !slices.Equal(gotIDs, tc.wantIDs) {
				t.Fatalf("overlaps[act-src] = %v, want %v", gotIDs, tc.wantIDs)
			}
		})
	}
}

func TestMergeEvidenceLines(t *testing.T) {
	t.Parallel()

	tests := []struct {
		name     string
		parts    []string
		maxRunes int
		want     string
	}{
		{
			name:     "deduplicates normalized lines in order",
			parts:    []string{"First quote\nSecond quote", "  first   quote  \nThird quote"},
			maxRunes: 2000,
			want:     "First quote\nSecond quote\nThird quote",
		},
		{
			name:     "ignores blank lines and empty parts",
			parts:    []string{"", " \n  ", "Only quote\n\n"},
			maxRunes: 2000,
			want:     "Only quote",
		},
		{
			name:     "truncates single oversize first line",
			parts:    []string{"abcdefghij", "later"},
			maxRunes: 5,
			want:     "abcde",
		},
		{
			name:     "stops appending when next line exceeds cap",
			parts:    []string{"abcde", "fghij"},
			maxRunes: 8,
			want:     "abcde",
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := store.MergeEvidenceLines(tc.parts, tc.maxRunes)
			if got != tc.want {
				t.Fatalf("MergeEvidenceLines() = %q, want %q", got, tc.want)
			}
		})
	}
}

func TestStoreConsolidateLearningsValidationAndErrors(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	for _, seed := range []store.SaveLearningInput{
		{ID: "cand-a", Category: "workflow", Title: "Cand A", Content: "Rule A", Status: "candidate"},
		{ID: "act-a", Category: "workflow", Title: "Act A", Content: "Rule Act A", Status: "active"},
		{ID: "rej-a", Category: "workflow", Title: "Rej A", Content: "Rule Rej A", Status: "rejected"},
		{ID: "arch-a", Category: "workflow", Title: "Arch A", Content: "Rule Arch A", Status: "archived"},
		{ID: "other-active", Category: "workflow", Title: "Other", Content: "Unrelated rule", Status: "active"},
	} {
		if _, err := s.SaveLearning(ctx, seed); err != nil {
			t.Fatalf("SaveLearning %s: %v", seed.ID, err)
		}
	}

	validTarget := store.SaveLearningInput{
		ID:       "act-a",
		Category: "workflow",
		Title:    "Merged rule",
		Content:  "Combined content.",
		Status:   "active",
	}

	tests := []struct {
		name      string
		in        *store.ConsolidateLearningsInput
		wantErr   error
		wantSecFn bool
	}{
		{
			name:    "nil input rejected",
			in:      nil,
			wantErr: store.ErrInvalidInput,
		},
		{
			name: "fewer than two distinct source IDs rejected",
			in: &store.ConsolidateLearningsInput{
				SourceIDs: []string{"cand-a", " cand-a "},
				Target:    validTarget,
			},
			wantErr: store.ErrInvalidInput,
		},
		{
			name: "more than max source IDs rejected",
			in: &store.ConsolidateLearningsInput{
				SourceIDs: []string{"a", "b", "c", "d", "e", "f", "g"},
				Target:    validTarget,
			},
			wantErr: store.ErrInvalidInput,
		},
		{
			name: "non-mergeable target status rejected",
			in: &store.ConsolidateLearningsInput{
				SourceIDs: []string{"cand-a", "act-a"},
				Target: store.SaveLearningInput{
					ID:       "act-a",
					Category: "workflow",
					Title:    "Merged",
					Content:  "Combined.",
					Status:   "archived",
				},
			},
			wantErr: store.ErrInvalidInput,
		},
		{
			name: "secret in merged content rejected",
			in: &store.ConsolidateLearningsInput{
				SourceIDs: []string{"cand-a", "act-a"},
				Target: store.SaveLearningInput{
					ID:       "act-a",
					Category: "workflow",
					Title:    "Merged",
					Content:  "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
					Status:   "active",
				},
			},
			wantSecFn: true,
		},
		{
			name: "missing source ID returns ErrNotFound",
			in: &store.ConsolidateLearningsInput{
				SourceIDs: []string{"cand-a", "missing-id"},
				Target:    validTarget,
			},
			wantErr: store.ErrNotFound,
		},
		{
			name: "rejected source learning returns ErrConflict",
			in: &store.ConsolidateLearningsInput{
				SourceIDs: []string{"cand-a", "rej-a"},
				Target:    validTarget,
			},
			wantErr: store.ErrConflict,
		},
		{
			name: "archived source learning returns ErrConflict",
			in: &store.ConsolidateLearningsInput{
				SourceIDs: []string{"cand-a", "arch-a"},
				Target:    validTarget,
			},
			wantErr: store.ErrConflict,
		},
		{
			name: "colliding unrelated target ID returns ErrConflict",
			in: &store.ConsolidateLearningsInput{
				SourceIDs: []string{"cand-a", "act-a"},
				Target: store.SaveLearningInput{
					ID:       "other-active",
					Category: "workflow",
					Title:    "Overwrite attempt",
					Content:  "Should conflict.",
					Status:   "active",
				},
			},
			wantErr: store.ErrConflict,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			_, err := s.ConsolidateLearnings(ctx, tc.in)
			if tc.wantSecFn {
				if secErr, ok := errors.AsType[*secrets.FindingsError](err); !ok || len(secErr.Findings) == 0 {
					t.Fatalf("ConsolidateLearnings() err = %v, want *secrets.FindingsError", err)
				}
				return
			}
			if !errors.Is(err, tc.wantErr) {
				t.Fatalf("ConsolidateLearnings() err = %v, want %v", err, tc.wantErr)
			}
		})
	}
}

func TestStoreConsolidateLearningsReuseAndNewID(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	if _, err := s.SetProjectAlias(ctx, "krak-old", "krakozhia"); err != nil {
		t.Fatalf("SetProjectAlias: %v", err)
	}

	vOld := unitVec(1024, 1, 1.0)
	vNew := unitVec(1024, 2, 1.0)

	act1, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:        "push-draft-pr",
		Project:   "",
		Category:  "workflow",
		Title:     "Push draft PRs",
		Content:   "Open draft PRs for CI.",
		Evidence:  "Quote 1",
		Status:    "active",
		Embedding: vOld,
	})
	if err != nil {
		t.Fatalf("SaveLearning push-draft-pr: %v", err)
	}
	for _, seed := range []store.SaveLearningInput{
		{
			ID:        "why-review",
			Project:   "",
			Category:  "workflow",
			Title:     "Publish WHY review",
			Content:   "Publish krakozhia review before PR.",
			Evidence:  "Quote 1\nQuote 2",
			Status:    "active",
			Embedding: vOld,
		},
		{
			ID:        "cand-draft-review",
			Project:   "krakozhia",
			Languages: []string{"go"},
			Category:  "workflow",
			Title:     "Open draft PR with review",
			Content:   "Open draft PR alongside krakozhia review.",
			Evidence:  "Quote 3",
			Status:    "candidate",
			Embedding: vOld,
		},
		{
			ID:        "external-peer",
			Category:  "workflow",
			Title:     "External peer",
			Content:   "Kept outside merge.",
			Status:    "active",
			Embedding: unitVec(1024, 9, 1.0),
		},
	} {
		if _, err := s.SaveLearning(ctx, seed); err != nil {
			t.Fatalf("SaveLearning %s: %v", seed.ID, err)
		}
	}

	// Internal link between merged sources must be dropped; colliding links to external-peer preserve manual provenance.
	for _, link := range []store.RecordLink{
		{SourceKind: "learning", SourceID: "cand-draft-review", TargetKind: "learning", TargetID: "why-review", Relation: "related_to", Source: "manual", Note: "internal"},
		{SourceKind: "learning", SourceID: "why-review", TargetKind: "learning", TargetID: "external-peer", Relation: "related_to", Source: "auto", Note: "auto note"},
		{SourceKind: "learning", SourceID: "cand-draft-review", TargetKind: "learning", TargetID: "external-peer", Relation: "related_to", Source: "manual", Note: "manual wins"},
		{SourceKind: "learning", SourceID: "external-peer", TargetKind: "learning", TargetID: "cand-draft-review", Relation: "related_to", Source: "manual", Note: "incoming kept"},
	} {
		if err := s.AddRecordLink(ctx, link); err != nil {
			t.Fatalf("AddRecordLink %+v: %v", link, err)
		}
	}

	// Case 1: Reuse existing active ID push-draft-pr across 3 mixed learnings (2 active + 1 candidate).
	res, err := s.ConsolidateLearnings(ctx, &store.ConsolidateLearningsInput{
		SourceIDs: []string{"cand-draft-review", "push-draft-pr", "why-review"},
		Target: store.SaveLearningInput{
			ID:          "push-draft-pr",
			Project:     "krak-old",
			Languages:   []string{"Go", "rust"},
			Category:    "Workflow",
			Title:       "Publish krakozhia review and draft PR together",
			Content:     "Publish the krakozhia WHY review and open a draft PR in parallel, then mark ready after approval.",
			Status:      "active",
			SourceAgent: "webui",
			Embedding:   vNew,
		},
	})
	if err != nil {
		t.Fatalf("ConsolidateLearnings reuse: %v", err)
	}
	if res.Learning.ID != "push-draft-pr" || res.Learning.Project != "krakozhia" || res.Learning.Status != "active" {
		t.Fatalf("reused learning = %+v", res.Learning)
	}
	if !res.Learning.CreatedAt.Equal(act1.CreatedAt) {
		t.Fatalf("CreatedAt = %v, want preserved %v", res.Learning.CreatedAt, act1.CreatedAt)
	}
	if !slices.Equal(res.Learning.Languages, []string{"go", "rust"}) {
		t.Fatalf("Languages = %v, want [go rust]", res.Learning.Languages)
	}
	if res.Learning.Evidence != "Quote 1\nQuote 3\nQuote 2" {
		t.Fatalf("Evidence = %q, want target-first deduplicated evidence", res.Learning.Evidence)
	}
	if !slices.Equal(res.DeletedIDs, []string{"cand-draft-review", "why-review"}) {
		t.Fatalf("DeletedIDs = %v, want [cand-draft-review why-review]", res.DeletedIDs)
	}
	for _, delID := range res.DeletedIDs {
		if _, err := s.GetLearning(ctx, delID); !errors.Is(err, store.ErrNotFound) {
			t.Fatalf("deleted source %s still exists: err=%v", delID, err)
		}
	}
	incoming, err := s.ListRecordLinks(ctx, "learning", "push-draft-pr")
	if err != nil || len(incoming) != 1 || incoming[0].SourceID != "external-peer" || incoming[0].Note != "incoming kept" {
		t.Fatalf("incoming links on push-draft-pr = %+v, err=%v", incoming, err)
	}
	outgoing, err := s.ListRecordLinks(ctx, "learning", "external-peer")
	if err != nil || len(outgoing) != 1 || outgoing[0].SourceID != "push-draft-pr" || outgoing[0].Source != "manual" || outgoing[0].Note != "manual wins" {
		t.Fatalf("outgoing links to external-peer = %+v, err=%v", outgoing, err)
	}

	// Verify new embedding replaced old vector.
	sim, err := s.FindSimilarLearnings(ctx, vNew, 0.05, 5)
	if err != nil || len(sim) != 1 || sim[0].ID != "push-draft-pr" {
		t.Fatalf("FindSimilarLearnings(vNew) = %+v, err=%v; want [push-draft-pr]", sim, err)
	}

	// Case 2: Merge into a brand-new ID without passing an embedding (clears embedding for backfill) and delete all sources.
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "cand-extra",
		Category: "workflow",
		Title:    "Extra candidate",
		Content:  "Extra workflow rule.",
		Evidence: "Quote 4",
		Status:   "candidate",
	}); err != nil {
		t.Fatalf("SaveLearning cand-extra: %v", err)
	}
	resNew, err := s.ConsolidateLearnings(ctx, &store.ConsolidateLearningsInput{
		SourceIDs: []string{"push-draft-pr", "cand-extra"},
		Target: store.SaveLearningInput{
			ID:          "unified-pr-review-workflow",
			Project:     "general",
			Category:    "workflow",
			Title:       "Unified PR and review workflow",
			Content:     "Run krakozhia review and draft PR together.",
			Status:      "candidate",
			SourceAgent: "webui",
		},
	})
	if err != nil {
		t.Fatalf("ConsolidateLearnings new ID: %v", err)
	}
	if resNew.Learning.ID != "unified-pr-review-workflow" || resNew.Learning.Project != "" || resNew.Learning.Status != "candidate" {
		t.Fatalf("new ID learning = %+v", resNew.Learning)
	}
	if !slices.Equal(resNew.DeletedIDs, []string{"push-draft-pr", "cand-extra"}) {
		t.Fatalf("DeletedIDs = %v, want [push-draft-pr cand-extra]", resNew.DeletedIDs)
	}
	if resNew.Learning.Evidence != "Quote 1\nQuote 3\nQuote 2\nQuote 4" {
		t.Fatalf("new ID evidence = %q", resNew.Learning.Evidence)
	}
	unembedded, err := s.ListUnembeddedLearnings(ctx, 10)
	if err != nil || len(unembedded) != 1 || unembedded[0].ID != "unified-pr-review-workflow" {
		t.Fatalf("ListUnembeddedLearnings = %+v, err=%v; want [unified-pr-review-workflow]", unembedded, err)
	}
	repointedOut, err := s.ListRecordLinks(ctx, "learning", "external-peer")
	if err != nil || len(repointedOut) != 1 || repointedOut[0].SourceID != "unified-pr-review-workflow" {
		t.Fatalf("repointed outgoing links = %+v, err=%v", repointedOut, err)
	}
}
