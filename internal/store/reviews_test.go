package store_test

import (
	"errors"
	"fmt"
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestParseUnifiedDiffHunks(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name string
		file string
		diff string
		want []store.DiffHunk
	}{
		{
			name: "empty diff returns empty slice",
			file: "empty.go",
			diff: "",
			want: []store.DiffHunk{},
		},
		{
			name: "added file hunk anchors on after side",
			file: "new.go",
			diff: strings.Join([]string{
				"diff --git a/new.go b/new.go",
				"new file mode 100644",
				"--- /dev/null",
				"+++ b/new.go",
				"@@ -0,0 +1,3 @@",
				"+package main",
				"+",
				"+func f() {}",
			}, "\n"),
			want: []store.DiffHunk{
				{
					File:      "new.go",
					Side:      store.SideAfter,
					OldStart:  0,
					OldLines:  0,
					NewStart:  1,
					NewLines:  3,
					StartLine: 1,
					EndLine:   3,
				},
			},
		},
		{
			name: "modified hunk excludes unchanged context lines",
			file: "main.go",
			diff: strings.Join([]string{
				"diff --git a/main.go b/main.go",
				"--- a/main.go",
				"+++ b/main.go",
				"@@ -10,8 +10,9 @@ func run() {",
				" ctx1",
				" ctx2",
				" ctx3",
				"-oldLine()",
				"+newLine1()",
				"+newLine2()",
				" ctx4",
				" ctx5",
				" ctx6",
			}, "\n"),
			want: []store.DiffHunk{
				{
					File:      "main.go",
					Side:      store.SideAfter,
					OldStart:  10,
					OldLines:  8,
					NewStart:  10,
					NewLines:  9,
					StartLine: 13,
					EndLine:   14,
				},
			},
		},
		{
			name: "pure deletion hunk anchors on before side",
			file: "main.go",
			diff: strings.Join([]string{
				"--- a/main.go",
				"+++ b/main.go",
				"@@ -20,8 +20,6 @@ func cleanup() {",
				" ctx1",
				" ctx2",
				" ctx3",
				"-dead1()",
				"-dead2()",
				" ctx4",
				" ctx5",
				" ctx6",
			}, "\n"),
			want: []store.DiffHunk{
				{
					File:      "main.go",
					Side:      store.SideBefore,
					OldStart:  20,
					OldLines:  8,
					NewStart:  20,
					NewLines:  6,
					StartLine: 23,
					EndLine:   24,
				},
			},
		},
		{
			name: "multi hunk with no newline marker",
			file: "multi.txt",
			diff: strings.Join([]string{
				"--- a/multi.txt",
				"+++ b/multi.txt",
				"@@ -1 +1 @@",
				"-a",
				"+b",
				"@@ -10,2 +10,3 @@",
				" keep",
				"+added1",
				" end",
				`\ No newline at end of file`,
			}, "\n"),
			want: []store.DiffHunk{
				{File: "multi.txt", Side: store.SideAfter, OldStart: 1, OldLines: 1, NewStart: 1, NewLines: 1, StartLine: 1, EndLine: 1},
				{File: "multi.txt", Side: store.SideAfter, OldStart: 10, OldLines: 2, NewStart: 10, NewLines: 3, StartLine: 11, EndLine: 11},
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := store.ParseUnifiedDiffHunks(tc.file, tc.diff)
			if !slices.Equal(got, tc.want) {
				t.Fatalf("ParseUnifiedDiffHunks() = %+v, want %+v", got, tc.want)
			}
		})
	}
}

func TestCountLinesAndExtractLineSnippet(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name       string
		text       string
		start      int
		end        int
		wantLines  int
		wantResult string
	}{
		{name: "empty text", text: "", start: 1, end: 1, wantLines: 0, wantResult: ""},
		{name: "single line with trailing newline", text: "alpha\n", start: 1, end: 1, wantLines: 1, wantResult: "alpha"},
		{name: "multi line slice", text: "one\ntwo\nthree\n", start: 2, end: 3, wantLines: 3, wantResult: "two\nthree"},
		{name: "single newline char counts as one blank line", text: "\n", start: 1, end: 1, wantLines: 1, wantResult: ""},
		{name: "out of range returns empty", text: "one\ntwo\n", start: 4, end: 4, wantLines: 2, wantResult: ""},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := store.CountLines(tc.text); got != tc.wantLines {
				t.Fatalf("CountLines() = %d, want %d", got, tc.wantLines)
			}
			if got := store.ExtractLineSnippet(tc.text, tc.start, tc.end); got != tc.wantResult {
				t.Fatalf("ExtractLineSnippet() = %q, want %q", got, tc.wantResult)
			}
		})
	}
}

func TestStoreReviewsLifecycle(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	// Secret scanner blocks leaked credentials in uploaded files.
	_, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Leaked key",
		Files: []store.ReviewFileInput{
			{Path: "secret.go", ChangeType: store.FileChangeAdded, AfterContent: "tok = \"" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\"\n"},
		},
	})
	if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("expected FindingsError, got %v", err)
	}

	diffV1 := strings.Join([]string{
		"--- a/main.go",
		"+++ b/main.go",
		"@@ -1,3 +1,5 @@",
		" package main",
		" ",
		"+func helper() int {",
		"+    return 42",
		"+}",
		" func main() {}",
	}, "\n")

	created, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project:     "krakozhia",
		Title:       "feat: add helper",
		Branch:      "feat/helper",
		BaseRef:     "main",
		BaseSHA:     "aaa111",
		HeadSHA:     "bbb222",
		SourceAgent: "cli",
		Files: []store.ReviewFileInput{
			{
				Path:          "main.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    3,
				BeforeContent: "package main\n\nfunc main() {}\n",
				AfterContent:  "package main\n\nfunc helper() int {\n    return 42\n}\nfunc main() {}\n",
				BeforeSHA:     "1111111111111111111111111111111111111111",
				AfterSHA:      "2222222222222222222222222222222222222222",
				UnifiedDiff:   diffV1,
			},
			{
				Path:         "ref.go",
				ChangeType:   store.FileChangeContext,
				Language:     "go",
				AfterContent: "package main\n\nvar version = 1\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if created.Project != "krakozhia" || created.Revision != 1 || created.Status != store.ReviewStatusDraft {
		t.Fatalf("unexpected CreateReview result: %+v", created)
	}
	if len(created.Files) != 2 || len(created.Files[0].Hunks) != 1 || created.Files[0].Hunks[0].StartLine != 3 {
		t.Fatalf("unexpected manifest: %+v", created.Files)
	}

	badDiagramCases := []struct {
		name    string
		diagram *store.ReviewDiagram
	}{
		{
			name:    "empty_nodes",
			diagram: &store.ReviewDiagram{Nodes: []store.ReviewDiagramNode{}},
		},
		{
			name: "duplicate_group_id",
			diagram: &store.ReviewDiagram{
				Groups: []store.ReviewDiagramGroup{
					{ID: "cli", Title: "CLI"},
					{ID: "cli", Title: "CLI 2"},
				},
				Nodes: []store.ReviewDiagramNode{{ID: "a", Label: "A"}},
			},
		},
		{
			name: "duplicate_node_id",
			diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{
					{ID: "a", Label: "A"},
					{ID: "a", Label: "B"},
				},
			},
		},
		{
			name: "unknown_group",
			diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{{ID: "a", Group: "missing", Label: "A"}},
			},
		},
		{
			name: "unknown_edge_source",
			diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{{ID: "a", Label: "A"}},
				Edges: []store.ReviewDiagramEdge{{From: "missing", To: "a"}},
			},
		},
		{
			name: "unknown_edge_target",
			diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{{ID: "a", Label: "A"}},
				Edges: []store.ReviewDiagramEdge{{From: "a", To: "missing"}},
			},
		},
		{
			name: "too_many_groups",
			diagram: &store.ReviewDiagram{
				Groups: func() []store.ReviewDiagramGroup {
					groups := make([]store.ReviewDiagramGroup, 17)
					for i := range groups {
						groups[i] = store.ReviewDiagramGroup{ID: fmt.Sprintf("g%d", i), Title: "Group"}
					}
					return groups
				}(),
				Nodes: []store.ReviewDiagramNode{{ID: "a", Label: "A"}},
			},
		},
		{
			name: "too_many_nodes",
			diagram: &store.ReviewDiagram{
				Nodes: func() []store.ReviewDiagramNode {
					nodes := make([]store.ReviewDiagramNode, 65)
					for i := range nodes {
						nodes[i] = store.ReviewDiagramNode{ID: fmt.Sprintf("n%d", i), Label: "Node"}
					}
					return nodes
				}(),
			},
		},
		{
			name: "too_many_edges",
			diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{
					{ID: "a", Label: "A"},
					{ID: "b", Label: "B"},
				},
				Edges: func() []store.ReviewDiagramEdge {
					edges := make([]store.ReviewDiagramEdge, 129)
					for i := range edges {
						edges[i] = store.ReviewDiagramEdge{From: "a", To: "b"}
					}
					return edges
				}(),
			},
		},
		{
			name: "invalid_direction",
			diagram: &store.ReviewDiagram{
				Direction: "diagonal",
				Nodes:     []store.ReviewDiagramNode{{ID: "a", Label: "A"}},
			},
		},
		{
			name: "invalid_tone",
			diagram: &store.ReviewDiagram{
				Groups: []store.ReviewDiagramGroup{{ID: "g", Title: "G", Tone: "neon"}},
				Nodes:  []store.ReviewDiagramNode{{ID: "a", Group: "g", Label: "A"}},
			},
		},
		{
			name: "invalid_role",
			diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{{ID: "a", Label: "A", Role: "boss"}},
			},
		},
		{
			name: "invalid_edge_style",
			diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{
					{ID: "a", Label: "A"},
					{ID: "b", Label: "B"},
				},
				Edges: []store.ReviewDiagramEdge{{From: "a", To: "b", Style: "dotted"}},
			},
		},
		{
			name: "nul_byte",
			diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{{ID: "a", Label: "A\x00B"}},
			},
		},
		{
			name: "bad_node_ref",
			diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{
					{
						ID:         "a",
						Label:      "A",
						References: []store.ReviewCodeReference{{FilePath: "../escape.go", Snippet: "package p"}},
					},
				},
			},
		},
	}
	for _, tc := range badDiagramCases {
		t.Run("diagram_"+tc.name, func(t *testing.T) {
			_, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
				ReviewID: created.ID,
				Diagram:  tc.diagram,
			})
			if !errors.Is(err, store.ErrInvalidInput) {
				t.Fatalf("expected ErrInvalidInput for %s, got %v", tc.name, err)
			}
		})
	}
	t.Run("diagram_secret", func(t *testing.T) {
		_, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
			ReviewID: created.ID,
			Diagram: &store.ReviewDiagram{
				Nodes: []store.ReviewDiagramNode{
					{ID: "a", Label: "tok := \"" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\""},
				},
			},
		})
		if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
			t.Fatalf("expected FindingsError for diagram_secret, got %v", err)
		}
	})

	// Save structured diagram and promote revision to ready.
	saved, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:    created.ID,
		SummaryMD:   "Added helper function.",
		Tests:       []store.ReviewTestEntry{{Command: "go test ./...", Scope: "unit", Passed: true, Summary: "ok"}},
		SourceAgent: "antigravity",
		Diagram: &store.ReviewDiagram{
			Title:     "Request flow",
			Direction: "lr",
			Groups: []store.ReviewDiagramGroup{
				{ID: "runtime", Title: "Runtime", Tone: "blue"},
			},
			Nodes: []store.ReviewDiagramNode{
				{
					ID:     "start",
					Group:  "runtime",
					Label:  "helper()",
					Detail: "returns 42",
					Role:   "entry",
					References: []store.ReviewCodeReference{
						{FilePath: "config/pool.go", Symbol: "PoolConfig", StartLine: 4, EndLine: 6, Snippet: "type PoolConfig struct{}"},
					},
				},
				{
					ID:    "done",
					Group: "runtime",
					Label: "exit()",
					Role:  "shutdown",
				},
			},
			Edges: []store.ReviewDiagramEdge{
				{From: "start", To: "done", Label: "ok", Style: "solid"},
			},
		},
	})
	if err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}
	if saved.Status != store.ReviewStatusOpen {
		t.Fatalf("unexpected SaveReviewNotes result: %+v", saved)
	}
	rev1Detail, err := s.GetReview(ctx, created.ID, 1)
	if err != nil {
		t.Fatalf("GetReview(rev 1): %v", err)
	}
	if len(rev1Detail.Files) != 2 || rev1Detail.Files[0].BeforeSHA != "1111111111111111111111111111111111111111" || rev1Detail.Files[0].AfterSHA != "2222222222222222222222222222222222222222" {
		t.Fatalf("unexpected file SHAs on GetReview(rev 1): %+v", rev1Detail.Files)
	}
	if rev1Detail.Revision.Diagram == nil || len(rev1Detail.Revision.Diagram.Nodes) != 2 || len(rev1Detail.Revision.Diagram.Nodes[0].References) != 1 || rev1Detail.Revision.Diagram.Nodes[0].References[0].Symbol != "PoolConfig" {
		t.Fatalf("expected structured diagram with node reference on GetReview(rev 1), got %+v", rev1Detail.Revision.Diagram)
	}

	// Upload Revision 2.
	rev2, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID:    created.ID,
		HeadSHA:     "ccc333",
		SourceAgent: "cli",
		Files: []store.ReviewFileInput{
			{
				Path:          "main.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    2,
				BeforeContent: "package main\n\nfunc main() {}\n",
				AfterContent:  "package main\n\nconst answer = 42\nfunc main() {}\n",
				UnifiedDiff:   "--- a/main.go\n+++ b/main.go\n@@ -1,3 +1,4 @@\n package main\n \n+const answer = 42\n func main() {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("AddReviewRevision: %v", err)
	}
	if rev2.Revision != 2 {
		t.Fatalf("expected revision 2, got %d", rev2.Revision)
	}

	// Unpinned GetReview stays on latest ready revision (1) while Rev 2 is draft.
	defaultView, err := s.GetReview(ctx, created.ID, 0)
	if err != nil || defaultView.Revision.Revision != 1 || defaultView.Revision.Status != store.RevisionStatusReady {
		t.Fatalf("expected default GetReview on rev 1 ready, got rev=%d status=%q err=%v",
			defaultView.Revision.Revision, defaultView.Revision.Status, err)
	}
	draftView, err := s.GetReview(ctx, created.ID, 2)
	if err != nil || draftView.Revision.Revision != 2 || draftView.Revision.Status != store.RevisionStatusDraft {
		t.Fatalf("expected explicit rev 2 draft, got rev=%d status=%q err=%v",
			draftView.Revision.Revision, draftView.Revision.Status, err)
	}

	watchState, err := s.GetReviewWatchState(ctx, created.ID)
	if err != nil || watchState.Status != store.ReviewStatusOpen || watchState.CurrentRevision != 2 {
		t.Fatalf("GetReviewWatchState() = (%+v, %v)", watchState, err)
	}
	if _, err := s.GetReviewWatchState(ctx, "rev_missing"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected ErrNotFound for missing review, got %v", err)
	}
	if exists, err := s.ReviewExists(ctx, created.ID); err != nil || !exists {
		t.Fatalf("ReviewExists(%q) = (%v, %v), want (true, nil)", created.ID, exists, err)
	}
	if exists, err := s.ReviewExists(ctx, "rev_missing"); err != nil || exists {
		t.Fatalf("ReviewExists(missing) = (%v, %v), want (false, nil)", exists, err)
	}
	if _, err := s.ReviewExists(ctx, "  "); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for blank review_id in ReviewExists, got %v", err)
	}

	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		SummaryMD:     "Simplified helper to const answer.",
		StepSummaryMD: "Replaced helper with const answer.",
		Tests:         []store.ReviewTestEntry{{Command: "go test ./...", Scope: "unit", Passed: true}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev2: %v", err)
	}

	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 2); err != nil {
		t.Fatalf("UpdateReviewStatus: %v", err)
	}

	detail, err := s.GetReview(ctx, created.ID, 0)
	if err != nil {
		t.Fatalf("GetReview: %v", err)
	}
	if detail.Revision.Revision != 2 || detail.Review.Status != store.ReviewStatusApproved || len(detail.Revisions) != 2 {
		t.Fatalf("unexpected GetReview detail: %+v", detail)
	}
	if detail.Revision.Diagram != nil {
		t.Fatalf("expected rev2 without diagram to leave Revision.Diagram nil, got %+v", detail.Revision.Diagram)
	}

	summaries, err := s.ListReviews(ctx, &store.ReviewFilter{Project: "krakozhia"})
	if err != nil || len(summaries) != 1 || summaries[0].ID != created.ID {
		t.Fatalf("ListReviews = %+v, err=%v", summaries, err)
	}

	stats, err := s.Stats(ctx)
	if err != nil || stats.Reviews != 1 {
		t.Fatalf("Stats = %+v, err=%v", stats, err)
	}

	if err := s.DeleteReview(ctx, created.ID); err != nil {
		t.Fatalf("DeleteReview: %v", err)
	}
	if _, err := s.GetReview(ctx, created.ID, 0); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected ErrNotFound after DeleteReview, got %v", err)
	}
}

func TestStoreReviewStepSummaryValidationAndPersistence(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	created, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "step summary checks",
		Files: []store.ReviewFileInput{
			{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}

	// Rev 1 allows empty StepSummaryMD.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:  created.ID,
		Revision:  1,
		SummaryMD: "Initial summary.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev1: %v", err)
	}

	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ID,
		HeadSHA:  "abc12345",
		Files: []store.ReviewFileInput{
			{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\nfunc f() {}\n"},
		},
	}); err != nil {
		t.Fatalf("AddReviewRevision rev2: %v", err)
	}

	badStepCases := []struct {
		name        string
		stepSummary string
		wantSecret  bool
	}{
		{name: "empty_step_summary", stepSummary: ""},
		{name: "whitespace_step_summary", stepSummary: "   \n\t  "},
		{name: "secret_in_step_summary", stepSummary: "token=" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890", wantSecret: true},
	}
	for _, tc := range badStepCases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
				ReviewID:      created.ID,
				Revision:      2,
				SummaryMD:     "Updated overall summary.",
				StepSummaryMD: tc.stepSummary,
			})
			if tc.wantSecret {
				if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
					t.Fatalf("expected FindingsError, got %v", err)
				}
				return
			}
			if !errors.Is(err, store.ErrInvalidInput) {
				t.Fatalf("expected ErrInvalidInput, got %v", err)
			}
		})
	}

	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		SummaryMD:     "Updated overall summary for Base -> Rev 2.",
		StepSummaryMD: "Added `f()` to handle empty input.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev2 valid: %v", err)
	}

	rev2Detail, err := s.GetReview(ctx, created.ID, 2)
	if err != nil {
		t.Fatalf("GetReview rev2: %v", err)
	}
	if rev2Detail.Revision.StepSummaryMD != "Added `f()` to handle empty input." {
		t.Fatalf("rev2 StepSummaryMD = %q", rev2Detail.Revision.StepSummaryMD)
	}
	rev1Detail, err := s.GetReview(ctx, created.ID, 1)
	if err != nil {
		t.Fatalf("GetReview rev1: %v", err)
	}
	if len(rev1Detail.Revisions) != 2 || rev1Detail.Revisions[1].StepSummaryMD != "Added `f()` to handle empty input." {
		t.Fatalf("rev1 Revisions[1].StepSummaryMD = %+v", rev1Detail.Revisions)
	}
}

func TestStoreReviewNamespaceNormalizationPersistence(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	created, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Initial `Temporal\\\\Internal\\\\Bridge` title",
		Files: []store.ReviewFileInput{
			{
				Path:         "runtime.php",
				ChangeType:   store.FileChangeAdded,
				AfterContent: "<?php\nnamespace Temporal\\Internal\\Bridge;\nfinal class Runtime {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}

	fencedBlock := "```c\nINIT_NS_CLASS_ENTRY(ce, \"Temporal\\\\Internal\\\\Bridge\", \"Runtime\");\n```"
	inRev1 := &store.SaveReviewNotesInput{
		ReviewID:  created.ID,
		Revision:  1,
		Title:     "Register `Temporal\\\\Internal\\\\Bridge\\\\Runtime`",
		SummaryMD: "Registers `\\\\RuntimeException` and `Temporal\\\\Internal\\\\Bridge\\\\Runtime`.\n\n" + fencedBlock,
		Diagram: &store.ReviewDiagram{
			Title: `Temporal\\\\Internal\\\\Bridge Architecture`,
			Groups: []store.ReviewDiagramGroup{
				{ID: "bridge", Title: `Temporal\\\\Internal\\\\Bridge Runtime Lifecycle (rapira serve)`, Tone: "green"},
			},
			Nodes: []store.ReviewDiagramNode{
				{ID: "rt", Group: "bridge", Label: `Temporal\\Internal\\Bridge\\Runtime`, Detail: "Throws `\\\\Error` on init failure."},
			},
		},
	}

	if _, err := s.SaveReviewNotes(ctx, inRev1); err != nil {
		t.Fatalf("SaveReviewNotes rev1: %v", err)
	}
	if inRev1.SummaryMD != "Registers `\\\\RuntimeException` and `Temporal\\\\Internal\\\\Bridge\\\\Runtime`.\n\n"+fencedBlock {
		t.Fatalf("SaveReviewNotes mutated caller SummaryMD: %q", inRev1.SummaryMD)
	}

	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ID,
		HeadSHA:  "deadbeef",
		Files: []store.ReviewFileInput{
			{
				Path:         "runtime.php",
				ChangeType:   store.FileChangeAdded,
				AfterContent: "<?php\nnamespace Temporal\\Internal\\Bridge;\nfinal class Runtime { public function ok(): void {} }\n",
			},
		},
	}); err != nil {
		t.Fatalf("AddReviewRevision rev2: %v", err)
	}

	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		SummaryMD:     "Registers `Temporal\\\\Internal\\\\Bridge\\\\Runtime`.",
		StepSummaryMD: "Tightened `\\\\RuntimeException` checks in `Temporal\\\\Internal\\\\Bridge`.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev2: %v", err)
	}

	rev1Detail, err := s.GetReview(ctx, created.ID, 1)
	if err != nil {
		t.Fatalf("GetReview rev1: %v", err)
	}
	wantSummary1 := "Registers `\\RuntimeException` and `Temporal\\Internal\\Bridge\\Runtime`.\n\n" + fencedBlock
	if rev1Detail.Revision.SummaryMD != wantSummary1 {
		t.Fatalf("rev1 SummaryMD = %q, want %q", rev1Detail.Revision.SummaryMD, wantSummary1)
	}
	if rev1Detail.Revision.Diagram == nil ||
		rev1Detail.Revision.Diagram.Title != `Temporal\Internal\Bridge Architecture` ||
		rev1Detail.Revision.Diagram.Groups[0].Title != `Temporal\Internal\Bridge Runtime Lifecycle (rapira serve)` ||
		rev1Detail.Revision.Diagram.Nodes[0].Label != `Temporal\Internal\Bridge\Runtime` ||
		rev1Detail.Revision.Diagram.Nodes[0].Detail != "Throws `\\Error` on init failure." {
		t.Fatalf("rev1 Diagram mismatch: %+v", rev1Detail.Revision.Diagram)
	}

	rev2Detail, err := s.GetReview(ctx, created.ID, 2)
	if err != nil {
		t.Fatalf("GetReview rev2: %v", err)
	}
	if rev2Detail.Review.Title != "Register `Temporal\\Internal\\Bridge\\Runtime`" {
		t.Fatalf("Review.Title = %q", rev2Detail.Review.Title)
	}
	if rev2Detail.Revision.StepSummaryMD != "Tightened `\\RuntimeException` checks in `Temporal\\Internal\\Bridge`." {
		t.Fatalf("rev2 StepSummaryMD = %q", rev2Detail.Revision.StepSummaryMD)
	}
}

func TestStoreAddReviewRevisionResetsApprovalStatus(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	cases := []struct {
		name          string
		initialStatus string
		wantAfterRev2 string
	}{
		{name: "draft_stays_draft", initialStatus: store.ReviewStatusDraft, wantAfterRev2: store.ReviewStatusDraft},
		{name: "open_stays_open", initialStatus: store.ReviewStatusOpen, wantAfterRev2: store.ReviewStatusOpen},
		{name: "changes_requested_stays_changes_requested", initialStatus: store.ReviewStatusChangesRequested, wantAfterRev2: store.ReviewStatusChangesRequested},
		{name: "approved_resets_to_open", initialStatus: store.ReviewStatusApproved, wantAfterRev2: store.ReviewStatusOpen},
		{name: "archived_stays_archived", initialStatus: store.ReviewStatusArchived, wantAfterRev2: store.ReviewStatusArchived},
	}

	fileForRev := func(rev string) []store.ReviewFileInput {
		return []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   1,
				AfterContent: "package " + rev + "\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1 @@\n+package " + rev + "\n",
			},
		}
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			created, err := s.CreateReview(ctx, &store.CreateReviewInput{
				Project: "krakozhia",
				Title:   "Status transition " + tc.name,
				Branch:  "feat/" + tc.name,
				Files:   fileForRev("v1"),
			})
			if err != nil {
				t.Fatalf("CreateReview: %v", err)
			}

			if tc.initialStatus != store.ReviewStatusDraft {
				if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
					ReviewID:  created.ID,
					Revision:  1,
					SummaryMD: "Initial summary.",
				}); err != nil {
					t.Fatalf("SaveReviewNotes rev1: %v", err)
				}
				if tc.initialStatus != store.ReviewStatusOpen {
					if _, err := s.UpdateReviewStatus(ctx, created.ID, tc.initialStatus, 1); err != nil {
						t.Fatalf("UpdateReviewStatus(%s): %v", tc.initialStatus, err)
					}
				}
			}

			rev2, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
				ReviewID:    created.ID,
				HeadSHA:     "deadbeef2",
				SourceAgent: "cli",
				Files:       fileForRev("v2"),
			})
			if err != nil {
				t.Fatalf("AddReviewRevision rev2: %v", err)
			}
			if rev2.Status != tc.wantAfterRev2 {
				t.Fatalf("AddReviewRevision status = %q, want %q", rev2.Status, tc.wantAfterRev2)
			}

			detail, err := s.GetReview(ctx, created.ID, 0)
			if err != nil {
				t.Fatalf("GetReview after rev2: %v", err)
			}
			if detail.Review.Status != tc.wantAfterRev2 {
				t.Fatalf("GetReview status = %q, want %q", detail.Review.Status, tc.wantAfterRev2)
			}
		})
	}

	t.Run("rev2_reapprove_and_rev3_revokes_again", func(t *testing.T) {
		created, err := s.CreateReview(ctx, &store.CreateReviewInput{
			Project: "krakozhia",
			Title:   "Status transition multi-rev",
			Branch:  "feat/multi-rev-reapprove",
			Files:   fileForRev("v1"),
		})
		if err != nil {
			t.Fatalf("CreateReview: %v", err)
		}
		if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
			ReviewID:  created.ID,
			Revision:  1,
			SummaryMD: "Initial summary.",
		}); err != nil {
			t.Fatalf("SaveReviewNotes rev1: %v", err)
		}
		if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 1); err != nil {
			t.Fatalf("UpdateReviewStatus rev1 approve: %v", err)
		}
		rev2, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
			ReviewID:    created.ID,
			HeadSHA:     "deadbeef2",
			SourceAgent: "cli",
			Files:       fileForRev("v2"),
		})
		if err != nil || rev2.Status != store.ReviewStatusOpen {
			t.Fatalf("AddReviewRevision rev2 = %+v, err=%v", rev2, err)
		}
		notesRes, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
			ReviewID:      created.ID,
			Revision:      2,
			SummaryMD:     "Updated summary.",
			StepSummaryMD: "Fix linter warning.",
		})
		if err != nil || notesRes.Status != store.ReviewStatusOpen {
			t.Fatalf("SaveReviewNotes rev2 = %+v, err=%v", notesRes, err)
		}
		if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 2); err != nil {
			t.Fatalf("UpdateReviewStatus rev2 approve: %v", err)
		}
		rev3, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
			ReviewID:    created.ID,
			HeadSHA:     "deadbeef3",
			SourceAgent: "cli",
			Files:       fileForRev("v3"),
		})
		if err != nil {
			t.Fatalf("AddReviewRevision rev3: %v", err)
		}
		if rev3.Status != store.ReviewStatusOpen {
			t.Fatalf("rev3 status = %q, want %q", rev3.Status, store.ReviewStatusOpen)
		}
		detail, err := s.GetReview(ctx, created.ID, 0)
		if err != nil || detail.Review.Status != store.ReviewStatusOpen {
			t.Fatalf("GetReview rev3 = %+v, err=%v", detail.Review, err)
		}
	})
}

func TestUpdateReviewStatusRequiresCurrentReadyRevision(t *testing.T) {
	t.Parallel()
	s := openTestStore(t)
	ctx := t.Context()

	filesFor := func(ver string) []store.ReviewFileInput {
		return []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   1,
				AfterContent: "package " + ver + "\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1 @@\n+package " + ver + "\n",
			},
		}
	}

	created, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Guard approval revision",
		Branch:  "feat/guard-approval",
		Files:   filesFor("v1"),
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}

	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 0); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("approve with expected_revision=0 err = %v, want ErrInvalidInput", err)
	}
	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 1); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("approve draft rev1 err = %v, want ErrConflict", err)
	}

	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:  created.ID,
		Revision:  1,
		SummaryMD: "Rev 1 ready.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev1: %v", err)
	}

	// Push rev 2 (draft). GetReview serves rev 1 for display while current_revision is 2.
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID:    created.ID,
		HeadSHA:     "deadbeef2",
		SourceAgent: "cli",
		Files:       filesFor("v2"),
	}); err != nil {
		t.Fatalf("AddReviewRevision rev2: %v", err)
	}

	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 1); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("approve stale rev1 while rev2 draft err = %v, want ErrConflict", err)
	}
	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 2); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("approve draft rev2 err = %v, want ErrConflict", err)
	}

	// Promoting rev 2 to ready must keep status open (no inherited stale approval).
	resRev2, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		SummaryMD:     "Rev 2 ready.",
		StepSummaryMD: "Promote rev 2 to ready.",
	})
	if err != nil {
		t.Fatalf("SaveReviewNotes rev2: %v", err)
	}
	if resRev2.Status != store.ReviewStatusOpen {
		t.Fatalf("SaveReviewNotes rev2 status = %q, want open", resRev2.Status)
	}

	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 1); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("approve stale rev1 when rev2 ready err = %v, want ErrConflict", err)
	}

	approved, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 2)
	if err != nil || approved.Status != store.ReviewStatusApproved {
		t.Fatalf("approve ready rev2 = %+v, err=%v", approved, err)
	}

	// Archiving an approved review blocks direct re-approval until reopened.
	archived, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusArchived, 0)
	if err != nil || archived.Status != store.ReviewStatusArchived {
		t.Fatalf("archive approved review = %+v, err=%v", archived, err)
	}
	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 2); !errors.Is(err, store.ErrConflict) || !strings.Contains(err.Error(), "archived") {
		t.Fatalf("approve archived review err = %v, want ErrConflict mentioning archived", err)
	}
	reopened, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusOpen, 0)
	if err != nil || reopened.Status != store.ReviewStatusOpen {
		t.Fatalf("reopen archived review = %+v, err=%v", reopened, err)
	}
	reapproved, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 2)
	if err != nil || reapproved.Status != store.ReviewStatusApproved {
		t.Fatalf("approve reopened review = %+v, err=%v", reapproved, err)
	}
}

func TestNormalizeRepoFullName(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name string
		raw  string
		want string
	}{
		{name: "valid owner and repo", raw: "rustatian/krakozhia", want: "rustatian/krakozhia"},
		{name: "trims spaces and git suffix", raw: "  rapira-rs/rapira-rs.github.io.git ", want: "rapira-rs/rapira-rs.github.io"},
		{name: "rejects empty", raw: "", want: ""},
		{name: "rejects missing slash", raw: "krakozhia", want: ""},
		{name: "rejects extra path segment", raw: "owner/repo/extra", want: ""},
		{name: "rejects parent traversal", raw: "owner/..", want: ""},
		{name: "rejects query injection", raw: "owner/repo?foo=1", want: ""},
		{name: "rejects whitespace inside segment", raw: "owner/my repo", want: ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := store.NormalizeRepoFullName(tc.raw); got != tc.want {
				t.Fatalf("NormalizeRepoFullName(%q) = %q, want %q", tc.raw, got, tc.want)
			}
		})
	}
}

func TestReviewFileHelpers(t *testing.T) {
	t.Parallel()

	if !store.IsReviewLockfile("web/bun.lock") || !store.IsReviewLockfile("go.sum") {
		t.Fatal("expected bun.lock and go.sum to be classified as lockfiles")
	}
	if store.IsReviewLockfile("web/package.json") {
		t.Fatal("package.json must not be classified as a lockfile")
	}
	if !store.IsBinaryReviewData([]byte{0x89, 0x50, 0x00, 0x47}) {
		t.Fatal("expected NUL bytes to be detected as binary")
	}
	if store.IsBinaryReviewData([]byte("package main\n")) {
		t.Fatal("expected valid UTF-8 text to be non-binary")
	}
	if got := store.InferReviewLanguage("Dockerfile.dev"); got != "docker" {
		t.Fatalf("InferReviewLanguage(Dockerfile.dev) = %q, want docker", got)
	}
	if got := store.InferReviewLanguage("web/src/App.tsx"); got != "typescript" {
		t.Fatalf("InferReviewLanguage(web/src/App.tsx) = %q, want typescript", got)
	}
}

func TestStoreReviewRevisionBaseSHA(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	baseA := strings.Repeat("a", 40)
	baseB := strings.Repeat("b", 40)
	baseC := strings.Repeat("c", 40)
	file := []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, Language: "go", AfterContent: "package p\n"}}

	created, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia", Title: "base sha test", Branch: "feat/base", BaseRef: "main",
		BaseSHA: baseA, HeadSHA: strings.Repeat("1", 40), Files: file,
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ID, BaseSHA: baseB, HeadSHA: strings.Repeat("2", 40), Files: file,
	}); err != nil {
		t.Fatalf("AddReviewRevision rev2: %v", err)
	}
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ID, HeadSHA: strings.Repeat("3", 40), Files: file,
	}); err != nil {
		t.Fatalf("AddReviewRevision rev3 empty base: %v", err)
	}
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ID, BaseSHA: baseC, HeadSHA: strings.Repeat("4", 40), Files: file,
	}); err != nil {
		t.Fatalf("AddReviewRevision rev4: %v", err)
	}

	want := map[int]string{1: baseA, 2: baseB, 3: "", 4: baseC}
	for rev, wantBase := range want {
		d, err := s.GetReview(ctx, created.ID, rev)
		if err != nil {
			t.Fatalf("GetReview rev %d: %v", rev, err)
		}
		if d.Revision.BaseSHA != wantBase {
			t.Fatalf("rev %d Revision.BaseSHA = %q, want %q", rev, d.Revision.BaseSHA, wantBase)
		}
		if d.Review.BaseSHA != baseC {
			t.Fatalf("rev %d Review.BaseSHA = %q, want latest %q", rev, d.Review.BaseSHA, baseC)
		}
	}
}

func TestStoreReviewDesignDocMDLifecycle(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	const (
		docV1 = "# KV Design v1\n\n## Architecture\n\nInitial design."
		docV2 = "# KV Design v2\n\n## Architecture\n\nUpdated via notes."
		docV3 = "# KV Design v3\n\n## Architecture\n\nUpdated via revision."
	)
	leaked := "token=" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890"
	file := []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"}}

	// Secret scanner blocks leaked credentials in inline design_doc_md on create.
	if _, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project:     "rapira",
		Title:       "feat: leaked doc",
		DesignDocMD: leaked,
		Files:       file,
	}); err == nil {
		t.Fatal("expected FindingsError for leaked secret on CreateReview")
	} else if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("CreateReview secret err = %v, want *secrets.FindingsError", err)
	}

	// CreateReview stores trimmed inline DesignDocMD and returns it on GetReview and ListReviews.
	created, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project:     "rapira",
		Title:       "feat: kv plugin",
		Branch:      "feat/kv",
		BaseRef:     "main",
		DesignDocMD: "  " + docV1 + "\n  ",
		Files:       file,
	})
	if err != nil {
		t.Fatalf("CreateReview with design_doc_md: %v", err)
	}

	r1Detail, err := s.GetReview(ctx, created.ID, 1)
	if err != nil {
		t.Fatalf("GetReview r1: %v", err)
	}
	if r1Detail.Review.DesignDocMD != docV1 {
		t.Fatalf("Review.DesignDocMD = %q, want %q", r1Detail.Review.DesignDocMD, docV1)
	}

	// Omitting DesignDocMD on SaveReviewNotes and AddReviewRevision preserves the existing text.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:  created.ID,
		Revision:  1,
		SummaryMD: "Concise implementation summary.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes r1: %v", err)
	}
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ID,
		Files:    []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n// r2\n"}},
	}); err != nil {
		t.Fatalf("AddReviewRevision r2: %v", err)
	}
	r2Detail, err := s.GetReview(ctx, created.ID, 2)
	if err != nil {
		t.Fatalf("GetReview r2: %v", err)
	}
	if r2Detail.Review.DesignDocMD != docV1 {
		t.Fatalf("DesignDocMD lost after AddReviewRevision: got %q, want %q", r2Detail.Review.DesignDocMD, docV1)
	}

	// Secret scanner blocks leaked credentials in SaveReviewNotes and preserves previous text.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		DesignDocMD:   leaked,
		SummaryMD:     "Summary.",
		StepSummaryMD: "Changes.",
	}); err == nil {
		t.Fatal("expected FindingsError for leaked secret on SaveReviewNotes")
	} else if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("SaveReviewNotes secret err = %v, want *secrets.FindingsError", err)
	}

	// Passing a new DesignDocMD to SaveReviewNotes updates the review inline.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		DesignDocMD:   docV2,
		SummaryMD:     "Summary.",
		StepSummaryMD: "Updated design doc.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes update design_doc_md: %v", err)
	}
	listed, err := s.ListReviews(ctx, &store.ReviewFilter{Project: "rapira"})
	if err != nil || len(listed) != 1 || listed[0].DesignDocMD != docV2 {
		t.Fatalf("ListReviews design_doc_md mismatch: err=%v listed=%+v", err, listed)
	}

	// Secret scanner blocks leaked credentials on AddReviewRevision and preserves docV2.
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID:    created.ID,
		DesignDocMD: leaked,
		Files:       []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n// r3\n"}},
	}); err == nil {
		t.Fatal("expected FindingsError for leaked secret on AddReviewRevision")
	} else if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("AddReviewRevision secret err = %v, want *secrets.FindingsError", err)
	}

	// Passing a new DesignDocMD on AddReviewRevision updates the review inline.
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID:    created.ID,
		DesignDocMD: docV3,
		Files:       []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n// r3\n"}},
	}); err != nil {
		t.Fatalf("AddReviewRevision update design_doc_md: %v", err)
	}
	r3Detail, err := s.GetReview(ctx, created.ID, 3)
	if err != nil {
		t.Fatalf("GetReview r3: %v", err)
	}
	if r3Detail.Review.DesignDocMD != docV3 {
		t.Fatalf("Review.DesignDocMD after r3 = %q, want %q", r3Detail.Review.DesignDocMD, docV3)
	}
}
