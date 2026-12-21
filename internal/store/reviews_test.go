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

func TestComputeReviewCoverage(t *testing.T) {
	t.Parallel()

	modDiff := strings.Join([]string{
		"--- a/a.go",
		"+++ b/a.go",
		"@@ -1,4 +1,5 @@",
		" line1",
		"+added2",
		" line2",
		" line3",
		"@@ -20,4 +21,3 @@",
		" top",
		"-removed21",
		" mid",
		" bot",
	}, "\n")

	files := []store.ReviewFile{
		{Path: "a.go", ChangeType: store.FileChangeModified, UnifiedDiff: modDiff},
		{Path: "ref.go", ChangeType: store.FileChangeContext, UnifiedDiff: "@@ -1,1 +1,1 @@\n-a\n+b"},
		{Path: "go.sum", ChangeType: store.FileChangeModified, OmittedReason: "lockfile", UnifiedDiff: "@@ -1,1 +1,1 @@\n-a\n+b"},
	}

	cases := []struct {
		name         string
		notes        []store.ReviewWhyNote
		wantTotal    int
		wantCovered  int
		wantUncovLen int
	}{
		{
			name:         "no notes leaves both hunks uncovered",
			notes:        nil,
			wantTotal:    2,
			wantCovered:  0,
			wantUncovLen: 2,
		},
		{
			name: "after note covers only first hunk",
			notes: []store.ReviewWhyNote{
				{FilePath: "a.go", Side: store.SideAfter, StartLine: 2, EndLine: 2},
			},
			wantTotal:    2,
			wantCovered:  1,
			wantUncovLen: 1,
		},
		{
			name: "after and before notes cover both hunks",
			notes: []store.ReviewWhyNote{
				{FilePath: "a.go", Side: store.SideAfter, StartLine: 2, EndLine: 2},
				{FilePath: "a.go", Side: store.SideBefore, StartLine: 21, EndLine: 21},
			},
			wantTotal:    2,
			wantCovered:  2,
			wantUncovLen: 0,
		},
		{
			name: "file-level note covers all hunks in file",
			notes: []store.ReviewWhyNote{
				{FilePath: "a.go", Side: store.SideFile, StartLine: 0, EndLine: 0},
			},
			wantTotal:    2,
			wantCovered:  2,
			wantUncovLen: 0,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			cov := store.ComputeReviewCoverage(files, tc.notes)
			if cov.TotalHunks != tc.wantTotal || cov.CoveredHunks != tc.wantCovered || len(cov.Uncovered) != tc.wantUncovLen {
				t.Fatalf("ComputeReviewCoverage() = %+v, want total=%d covered=%d uncovered=%d",
					cov, tc.wantTotal, tc.wantCovered, tc.wantUncovLen)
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

	// Seed an alias so CreateReview resolves project aliases inside its transaction.
	if _, err := s.SetProjectAlias(ctx, "krakozhia-alias", "krakozhia"); err != nil {
		t.Fatalf("SetProjectAlias: %v", err)
	}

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
		Project:     "krakozhia-alias",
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

	// Out-of-bounds WHY line range and invalid WHY references must be rejected.
	badWhyRefCases := []struct {
		name string
		note store.ReviewWhyNoteInput
	}{
		{
			name: "out_of_bounds_line_range",
			note: store.ReviewWhyNoteInput{FilePath: "main.go", Side: store.SideAfter, StartLine: 99, EndLine: 100, BodyMD: "bad range"},
		},
		{
			name: "why_ref_empty_snippet",
			note: store.ReviewWhyNoteInput{
				FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, BodyMD: "Extract helper.",
				References: []store.ReviewCodeReference{{FilePath: "other.go", Snippet: "   "}},
			},
		},
		{
			name: "why_ref_bad_path",
			note: store.ReviewWhyNoteInput{
				FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, BodyMD: "Extract helper.",
				References: []store.ReviewCodeReference{{FilePath: "../escape.go", Snippet: "package p"}},
			},
		},
		{
			name: "why_ref_nul_byte",
			note: store.ReviewWhyNoteInput{
				FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, BodyMD: "Extract helper.",
				References: []store.ReviewCodeReference{{FilePath: "other.go", Snippet: "func x()\x00{}"}},
			},
		},
		{
			name: "why_ref_too_many",
			note: store.ReviewWhyNoteInput{
				FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, BodyMD: "Extract helper.",
				References: func() []store.ReviewCodeReference {
					refs := make([]store.ReviewCodeReference, 13)
					for i := range refs {
						refs[i] = store.ReviewCodeReference{FilePath: "other.go", Snippet: "func x() {}"}
					}
					return refs
				}(),
			},
		},
	}
	for _, tc := range badWhyRefCases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
				ReviewID: created.ID,
				WhyNotes: []store.ReviewWhyNoteInput{tc.note},
			})
			if !errors.Is(err, store.ErrInvalidInput) {
				t.Fatalf("expected ErrInvalidInput for %s, got %v", tc.name, err)
			}
		})
	}
	t.Run("why_ref_secret", func(t *testing.T) {
		_, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
			ReviewID: created.ID,
			WhyNotes: []store.ReviewWhyNoteInput{
				{
					FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, BodyMD: "Extract helper.",
					References: []store.ReviewCodeReference{{FilePath: "other.go", Snippet: "tok := \"" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\""}},
				},
			},
		})
		if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
			t.Fatalf("expected FindingsError for why_ref_secret, got %v", err)
		}
	})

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

	// Save valid WHY note with attached code reference + structured diagram and promote revision to ready.
	saved, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     created.ID,
		SummaryMD:    "Added helper function.",
		Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Scope: "unit", Passed: true, Summary: "ok"}},
		ReadingOrder: []string{"main.go", "ref.go"},
		SourceAgent:  "antigravity",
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
		WhyNotes: []store.ReviewWhyNoteInput{
			{
				FilePath:  "main.go",
				Side:      store.SideAfter,
				StartLine: 3,
				EndLine:   5,
				Category:  "design",
				BodyMD:    "Extract helper for reuse.",
				References: []store.ReviewCodeReference{
					{
						FilePath:  "crates/sapi/module.c",
						Symbol:    "rapira_take_had_fatal",
						StartLine: 1290,
						EndLine:   1294,
						Snippet:   "bool rapira_take_had_fatal(void) {\n    bool v = rapira_had_fatal;\n    rapira_had_fatal = false;\n    return v;\n}",
					},
				},
			},
		},
	})
	if err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}
	if saved.Status != store.ReviewStatusOpen || saved.Coverage.TotalHunks != 1 || saved.Coverage.CoveredHunks != 1 {
		t.Fatalf("unexpected SaveReviewNotes result: %+v", saved)
	}
	rev1Detail, err := s.GetReview(ctx, created.ID, 1)
	if err != nil {
		t.Fatalf("GetReview(rev 1): %v", err)
	}
	if len(rev1Detail.Files) != 2 || rev1Detail.Files[0].BeforeSHA != "1111111111111111111111111111111111111111" || rev1Detail.Files[0].AfterSHA != "2222222222222222222222222222222222222222" {
		t.Fatalf("unexpected file SHAs on GetReview(rev 1): %+v", rev1Detail.Files)
	}
	if len(rev1Detail.WhyNotes) != 1 || len(rev1Detail.WhyNotes[0].References) != 1 || rev1Detail.WhyNotes[0].References[0].Symbol != "rapira_take_had_fatal" {
		t.Fatalf("expected WHY note references on GetReview(rev 1), got %+v", rev1Detail.WhyNotes)
	}
	if rev1Detail.Revision.Diagram == nil || len(rev1Detail.Revision.Diagram.Nodes) != 2 || len(rev1Detail.Revision.Diagram.Nodes[0].References) != 1 || rev1Detail.Revision.Diagram.Nodes[0].References[0].Symbol != "PoolConfig" {
		t.Fatalf("expected structured diagram with node reference on GetReview(rev 1), got %+v", rev1Detail.Revision.Diagram)
	}

	// Add human comment and verify snippet auto-extraction and nearby WHY context.
	c1, err := s.AddReviewComment(ctx, &store.AddReviewCommentInput{
		ReviewID:  created.ID,
		FilePath:  "main.go",
		Side:      store.SideAfter,
		StartLine: 3,
		EndLine:   4,
		Author:    store.CommentAuthorHuman,
		Body:      "Can helper return a constant?",
	})
	if err != nil {
		t.Fatalf("AddReviewComment: %v", err)
	}
	if c1.CodeSnippet != "func helper() int {\n    return 42" || c1.Status != store.CommentStatusOpen {
		t.Fatalf("unexpected root comment: %+v", c1)
	}

	threads, err := s.ListReviewComments(ctx, &store.ReviewCommentFilter{ReviewID: created.ID, Status: store.CommentStatusOpen})
	if err != nil {
		t.Fatalf("ListReviewComments: %v", err)
	}
	if len(threads) != 1 || len(threads[0].NearbyWhyNotes) != 1 || len(threads[0].NearbyWhyNotes[0].References) != 1 || threads[0].NearbyWhyNotes[0].References[0].Symbol != "rapira_take_had_fatal" {
		t.Fatalf("expected 1 thread with 1 nearby WHY note carrying reference, got %+v", threads)
	}

	// Upload Revision 2 and reply as agent marking parent thread addressed.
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

	reply, err := s.AddReviewComment(ctx, &store.AddReviewCommentInput{
		ReviewID: created.ID,
		ParentID: new(c1.ID),
		Author:   store.CommentAuthorAgent,
		Body:     "Replaced helper with const answer.",
		References: []store.ReviewCodeReference{
			{
				FilePath:  "crates/config/src/pool.rs",
				Symbol:    "PoolSettings",
				StartLine: 18,
				Snippet:   "pub struct PoolSettings {\n    pub workers: usize,\n}\n",
			},
		},
		SetParentStatus: " " + store.CommentStatusAddressed + " ",
	})
	if err != nil {
		t.Fatalf("AddReviewComment reply: %v", err)
	}
	if len(reply.References) != 1 || reply.References[0].FilePath != "crates/config/src/pool.rs" || reply.References[0].EndLine != 18 {
		t.Fatalf("unexpected reply.References: %+v", reply.References)
	}

	badRefCases := []struct {
		name string
		refs []store.ReviewCodeReference
	}{
		{
			name: "missing_file_path",
			refs: []store.ReviewCodeReference{{FilePath: "", Snippet: "code"}},
		},
		{
			name: "empty_snippet",
			refs: []store.ReviewCodeReference{{FilePath: "pool.rs", Snippet: "  \n"}},
		},
		{
			name: "negative_line",
			refs: []store.ReviewCodeReference{{FilePath: "pool.rs", StartLine: -1, Snippet: "code"}},
		},
		{
			name: "reversed_line_range",
			refs: []store.ReviewCodeReference{{FilePath: "pool.rs", StartLine: 10, EndLine: 5, Snippet: "code"}},
		},
		{
			name: "too_many_references",
			refs: make([]store.ReviewCodeReference, 13),
		},
		{
			name: "snippet_exceeds_8kib",
			refs: []store.ReviewCodeReference{{FilePath: "pool.rs", Snippet: strings.Repeat("x", (8<<10)+1)}},
		},
		{
			name: "nul_byte_in_snippet",
			refs: []store.ReviewCodeReference{{FilePath: "pool.rs", Snippet: "pub fn x() {\x00}"}},
		},
	}
	for _, tc := range badRefCases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := s.AddReviewComment(ctx, &store.AddReviewCommentInput{
				ReviewID:   created.ID,
				ParentID:   new(c1.ID),
				Author:     store.CommentAuthorAgent,
				Body:       "bad refs",
				References: tc.refs,
			})
			if !errors.Is(err, store.ErrInvalidInput) {
				t.Fatalf("expected ErrInvalidInput for %s, got %v", tc.name, err)
			}
		})
	}
	// Nested replies to replies are rejected.
	_, err = s.AddReviewComment(ctx, &store.AddReviewCommentInput{
		ReviewID: created.ID,
		ParentID: new(reply.ID),
		Author:   store.CommentAuthorHuman,
		Body:     "nested",
	})
	if !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for nested reply, got %v", err)
	}

	watchState0, err := s.ListHumanReviewCommentsAfter(ctx, created.ID, 0)
	if err != nil || watchState0.Status != store.ReviewStatusOpen || watchState0.CurrentRevision != 2 || len(watchState0.Comments) != 1 || watchState0.Comments[0].ID != c1.ID {
		t.Fatalf("ListHumanReviewCommentsAfter(0) = (%+v, %v)", watchState0, err)
	}
	watchStateC1, err := s.ListHumanReviewCommentsAfter(ctx, created.ID, c1.ID)
	if err != nil || len(watchStateC1.Comments) != 0 {
		t.Fatalf("ListHumanReviewCommentsAfter(%d) = (%+v, %v), want empty", c1.ID, watchStateC1, err)
	}
	if _, err := s.ListHumanReviewCommentsAfter(ctx, created.ID, -1); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for negative afterID, got %v", err)
	}
	if _, err := s.ListHumanReviewCommentsAfter(ctx, "rev_missing", 0); !errors.Is(err, store.ErrNotFound) {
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
		ReadingOrder:  []string{"main.go"},
		WhyNotes: []store.ReviewWhyNoteInput{
			{
				FilePath:  "main.go",
				Side:      store.SideAfter,
				StartLine: 3,
				EndLine:   3,
				BodyMD:    "Use constant instead of helper.",
				References: []store.ReviewCodeReference{
					{FilePath: "ref.go", Symbol: "oldRef", Snippet: "package main"},
				},
			},
		},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev2 initial: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		SummaryMD:     "Simplified helper to const answer.",
		StepSummaryMD: "Replaced helper with const answer.",
		Tests:         []store.ReviewTestEntry{{Command: "go test ./...", Scope: "unit", Passed: true}},
		ReadingOrder:  []string{"main.go"},
		WhyNotes: []store.ReviewWhyNoteInput{
			{FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 3, BodyMD: "Use constant instead of helper."},
		},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev2 replacement: %v", err)
	}

	if _, err := s.UpdateReviewCommentStatus(ctx, created.ID, c1.ID, store.CommentStatusResolved); err != nil {
		t.Fatalf("UpdateReviewCommentStatus: %v", err)
	}
	if _, err := s.SetReviewFileViewed(ctx, created.ID, rev2.Files[0].ID, true); err != nil {
		t.Fatalf("SetReviewFileViewed: %v", err)
	}
	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 2); err != nil {
		t.Fatalf("UpdateReviewStatus: %v", err)
	}

	detail, err := s.GetReview(ctx, created.ID, 0)
	if err != nil {
		t.Fatalf("GetReview: %v", err)
	}
	if detail.Revision.Revision != 2 || detail.Review.Status != store.ReviewStatusApproved || len(detail.Revisions) != 2 || !detail.Files[0].Viewed || len(detail.Comments) != 1 || len(detail.Comments[0].Replies) != 1 {
		t.Fatalf("unexpected GetReview detail: %+v", detail)
	}
	if detail.Revision.Diagram != nil {
		t.Fatalf("expected rev2 without diagram to leave Revision.Diagram nil, got %+v", detail.Revision.Diagram)
	}
	if len(detail.WhyNotes) != 1 || len(detail.WhyNotes[0].References) != 0 {
		t.Fatalf("expected replaced rev2 WHY note without references, got %+v", detail.WhyNotes)
	}
	if len(detail.Comments[0].Replies[0].References) != 1 || detail.Comments[0].Replies[0].References[0].Symbol != "PoolSettings" {
		t.Fatalf("expected persisted reference on GetReview reply, got %+v", detail.Comments[0].Replies[0].References)
	}

	summaries, err := s.ListReviews(ctx, &store.ReviewFilter{Project: "krakozhia-alias"})
	if err != nil || len(summaries) != 1 || summaries[0].ID != created.ID {
		t.Fatalf("ListReviews = %+v, err=%v", summaries, err)
	}

	stats, err := s.Stats(ctx)
	if err != nil || stats.Reviews != 1 {
		t.Fatalf("Stats = %+v, err=%v", stats, err)
	}

	mergeRes, err := s.MergeProject(ctx, "krakozhia", "krakozhia-merged")
	if err != nil || mergeRes.ReviewsMoved != 1 {
		t.Fatalf("MergeProject = %+v, err=%v", mergeRes, err)
	}

	if err := s.DeleteReview(ctx, created.ID); err != nil {
		t.Fatalf("DeleteReview: %v", err)
	}
	if _, err := s.GetReview(ctx, created.ID, 0); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected ErrNotFound after DeleteReview, got %v", err)
	}
}

func TestStoreReviewFileViewedPersistence(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	carryCases := []struct {
		name       string
		initViewed bool
		rev1       store.ReviewFileInput
		rev2       store.ReviewFileInput
		wantViewed bool
	}{
		{
			name:       "unchanged_modified_stays_viewed",
			initViewed: true,
			rev1: store.ReviewFileInput{
				Path:          "mod_same.go",
				ChangeType:    store.FileChangeModified,
				BeforeContent: "package a\n",
				AfterContent:  "package a\nvar x = 1\n",
				BeforeSHA:     "1111",
				AfterSHA:      "2222",
			},
			rev2: store.ReviewFileInput{
				Path:          "mod_same.go",
				ChangeType:    store.FileChangeModified,
				BeforeContent: "package a\n",
				AfterContent:  "package a\nvar x = 1\n",
				BeforeSHA:     "1111",
				AfterSHA:      "2222",
			},
			wantViewed: true,
		},
		{
			name:       "changed_modified_after_content_resets",
			initViewed: true,
			rev1: store.ReviewFileInput{
				Path:          "mod_changed.go",
				ChangeType:    store.FileChangeModified,
				BeforeContent: "package a\n",
				AfterContent:  "package a\nvar x = 1\n",
				BeforeSHA:     "1111",
				AfterSHA:      "2222",
			},
			rev2: store.ReviewFileInput{
				Path:          "mod_changed.go",
				ChangeType:    store.FileChangeModified,
				BeforeContent: "package a\n",
				AfterContent:  "package a\nvar x = 2\n",
				BeforeSHA:     "1111",
				AfterSHA:      "3333",
			},
			wantViewed: false,
		},
		{
			name:       "unchanged_added_stays_viewed",
			initViewed: true,
			rev1: store.ReviewFileInput{
				Path:         "added_same.go",
				ChangeType:   store.FileChangeAdded,
				AfterContent: "package added\n",
				AfterSHA:     "aaaa",
			},
			rev2: store.ReviewFileInput{
				Path:         "added_same.go",
				ChangeType:   store.FileChangeAdded,
				AfterContent: "package added\n",
				AfterSHA:     "aaaa",
			},
			wantViewed: true,
		},
		{
			name:       "unchanged_deleted_stays_viewed",
			initViewed: true,
			rev1: store.ReviewFileInput{
				Path:          "deleted_same.go",
				ChangeType:    store.FileChangeDeleted,
				BeforeContent: "package dead\n",
				BeforeSHA:     "dddd",
			},
			rev2: store.ReviewFileInput{
				Path:          "deleted_same.go",
				ChangeType:    store.FileChangeDeleted,
				BeforeContent: "package dead\n",
				BeforeSHA:     "dddd",
			},
			wantViewed: true,
		},
		{
			name:       "unchanged_renamed_stays_viewed",
			initViewed: true,
			rev1: store.ReviewFileInput{
				Path:          "new_name.go",
				OldPath:       "old_name.go",
				ChangeType:    store.FileChangeRenamed,
				BeforeContent: "package r\n",
				AfterContent:  "package r\nvar y = 1\n",
				BeforeSHA:     "r111",
				AfterSHA:      "r222",
			},
			rev2: store.ReviewFileInput{
				Path:          "new_name.go",
				OldPath:       "old_name.go",
				ChangeType:    store.FileChangeRenamed,
				BeforeContent: "package r\n",
				AfterContent:  "package r\nvar y = 1\n",
				BeforeSHA:     "r111",
				AfterSHA:      "r222",
			},
			wantViewed: true,
		},
		{
			name:       "changed_before_content_rebase_resets",
			initViewed: true,
			rev1: store.ReviewFileInput{
				Path:          "rebased.go",
				ChangeType:    store.FileChangeModified,
				BeforeContent: "base1\n",
				AfterContent:  "head\n",
				BeforeSHA:     "b111",
				AfterSHA:      "h111",
			},
			rev2: store.ReviewFileInput{
				Path:          "rebased.go",
				ChangeType:    store.FileChangeModified,
				BeforeContent: "base2\n",
				AfterContent:  "head\n",
				BeforeSHA:     "b222",
				AfterSHA:      "h111",
			},
			wantViewed: false,
		},
		{
			name:       "unchanged_omitted_lockfile_with_shas_stays_viewed",
			initViewed: true,
			rev1: store.ReviewFileInput{
				Path:          "go.sum",
				ChangeType:    store.FileChangeModified,
				OmittedReason: "lockfile",
				BeforeSHA:     "sum1",
				AfterSHA:      "sum2",
			},
			rev2: store.ReviewFileInput{
				Path:          "go.sum",
				ChangeType:    store.FileChangeModified,
				OmittedReason: "lockfile",
				BeforeSHA:     "sum1",
				AfterSHA:      "sum2",
			},
			wantViewed: true,
		},
		{
			name:       "changed_omitted_lockfile_with_different_sha_resets",
			initViewed: true,
			rev1: store.ReviewFileInput{
				Path:          "Cargo.lock",
				ChangeType:    store.FileChangeModified,
				OmittedReason: "lockfile",
				BeforeSHA:     "lock1",
				AfterSHA:      "lock2",
			},
			rev2: store.ReviewFileInput{
				Path:          "Cargo.lock",
				ChangeType:    store.FileChangeModified,
				OmittedReason: "lockfile",
				BeforeSHA:     "lock1",
				AfterSHA:      "lock3",
			},
			wantViewed: false,
		},
		{
			name:       "legacy_omitted_without_shas_resets",
			initViewed: true,
			rev1: store.ReviewFileInput{
				Path:          "big.bin",
				ChangeType:    store.FileChangeModified,
				OmittedReason: "too_large",
			},
			rev2: store.ReviewFileInput{
				Path:          "big.bin",
				ChangeType:    store.FileChangeModified,
				OmittedReason: "too_large",
			},
			wantViewed: false,
		},
		{
			name:       "unchanged_unviewed_stays_unviewed",
			initViewed: false,
			rev1: store.ReviewFileInput{
				Path:          "unviewed.go",
				ChangeType:    store.FileChangeModified,
				BeforeContent: "old\n",
				AfterContent:  "new\n",
				BeforeSHA:     "u111",
				AfterSHA:      "u222",
			},
			rev2: store.ReviewFileInput{
				Path:          "unviewed.go",
				ChangeType:    store.FileChangeModified,
				BeforeContent: "old\n",
				AfterContent:  "new\n",
				BeforeSHA:     "u111",
				AfterSHA:      "u222",
			},
			wantViewed: false,
		},
	}

	rev1Inputs := make([]store.ReviewFileInput, 0, len(carryCases))
	rev2Inputs := make([]store.ReviewFileInput, 0, len(carryCases))
	for _, tc := range carryCases {
		rev1Inputs = append(rev1Inputs, tc.rev1)
		rev2Inputs = append(rev2Inputs, tc.rev2)
	}

	created, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "viewed persistence matrix",
		Files:   rev1Inputs,
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	idByPath := make(map[string]int64, len(created.Files))
	for _, f := range created.Files {
		idByPath[f.Path] = f.ID
	}
	for _, tc := range carryCases {
		if tc.initViewed {
			if _, err := s.SetReviewFileViewed(ctx, created.ID, idByPath[tc.rev1.Path], true); err != nil {
				t.Fatalf("SetReviewFileViewed(%s): %v", tc.rev1.Path, err)
			}
		}
	}

	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ID,
		Files:    rev2Inputs,
	}); err != nil {
		t.Fatalf("AddReviewRevision rev2: %v", err)
	}
	rev2Detail, err := s.GetReview(ctx, created.ID, 2)
	if err != nil {
		t.Fatalf("GetReview rev2: %v", err)
	}
	rev2ByPath := make(map[string]store.ReviewFile, len(rev2Detail.Files))
	for _, f := range rev2Detail.Files {
		rev2ByPath[f.Path] = f
	}
	for _, tc := range carryCases {
		t.Run(tc.name, func(t *testing.T) {
			got := rev2ByPath[tc.rev2.Path]
			if got.Viewed != tc.wantViewed {
				t.Fatalf("file %s viewed = %v, want %v", tc.rev2.Path, got.Viewed, tc.wantViewed)
			}
		})
	}

	// Verify SetReviewFileViewed forward propagation across revisions (and stops on missing intermediate revision).
	propRev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "viewed forward propagation",
		Files: []store.ReviewFileInput{
			{Path: "f1.go", ChangeType: store.FileChangeModified, BeforeContent: "base\n", AfterContent: "v1\n", BeforeSHA: "b0", AfterSHA: "s1"},
			{Path: "f2.go", ChangeType: store.FileChangeModified, BeforeContent: "base\n", AfterContent: "v1\n", BeforeSHA: "b0", AfterSHA: "s1"},
			{Path: "f3.go", ChangeType: store.FileChangeAdded, AfterContent: "added1\n", AfterSHA: "a1"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview prop: %v", err)
	}
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: propRev.ID,
		Files: []store.ReviewFileInput{
			{Path: "f1.go", ChangeType: store.FileChangeModified, BeforeContent: "base\n", AfterContent: "v1\n", BeforeSHA: "b0", AfterSHA: "s1"},
			{Path: "f2.go", ChangeType: store.FileChangeModified, BeforeContent: "base\n", AfterContent: "v2\n", BeforeSHA: "b0", AfterSHA: "s2"},
		},
	}); err != nil {
		t.Fatalf("AddReviewRevision prop rev2: %v", err)
	}
	if _, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: propRev.ID,
		Files: []store.ReviewFileInput{
			{Path: "f1.go", ChangeType: store.FileChangeModified, BeforeContent: "base\n", AfterContent: "v1\n", BeforeSHA: "b0", AfterSHA: "s1"},
			{Path: "f2.go", ChangeType: store.FileChangeModified, BeforeContent: "base\n", AfterContent: "v1\n", BeforeSHA: "b0", AfterSHA: "s1"},
			{Path: "f3.go", ChangeType: store.FileChangeAdded, AfterContent: "added1\n", AfterSHA: "a1"},
		},
	}); err != nil {
		t.Fatalf("AddReviewRevision prop rev3: %v", err)
	}

	propR1, err := s.GetReview(ctx, propRev.ID, 1)
	if err != nil {
		t.Fatalf("GetReview prop r1: %v", err)
	}
	if _, err := s.SetReviewFileViewed(ctx, propRev.ID, propR1.Files[0].ID, true); err != nil {
		t.Fatalf("mark f1 rev1 viewed=true: %v", err)
	}
	if _, err := s.SetReviewFileViewed(ctx, propRev.ID, propR1.Files[1].ID, true); err != nil {
		t.Fatalf("mark f2 rev1 viewed=true: %v", err)
	}
	if _, err := s.SetReviewFileViewed(ctx, propRev.ID, propR1.Files[2].ID, true); err != nil {
		t.Fatalf("mark f3 rev1 viewed=true: %v", err)
	}

	checkViewed := func(revNum int, want map[string]bool) {
		t.Helper()
		d, err := s.GetReview(ctx, propRev.ID, revNum)
		if err != nil {
			t.Fatalf("GetReview rev %d: %v", revNum, err)
		}
		got := make(map[string]bool, len(d.Files))
		for _, f := range d.Files {
			got[f.Path] = f.Viewed
		}
		for path, wantVal := range want {
			if gotVal, ok := got[path]; !ok || gotVal != wantVal {
				t.Fatalf("rev %d file %s viewed = (%v, ok=%v), want %v (all=%+v)", revNum, path, gotVal, ok, wantVal, got)
			}
		}
	}
	checkViewed(1, map[string]bool{"f1.go": true, "f2.go": true, "f3.go": true})
	checkViewed(2, map[string]bool{"f1.go": true, "f2.go": false})
	checkViewed(3, map[string]bool{"f1.go": true, "f2.go": false, "f3.go": false})

	// Unviewing Rev 1 propagates false to unchanged Rev 2 and Rev 3.
	if _, err := s.SetReviewFileViewed(ctx, propRev.ID, propR1.Files[0].ID, false); err != nil {
		t.Fatalf("unmark f1 rev1: %v", err)
	}
	checkViewed(1, map[string]bool{"f1.go": false, "f2.go": true, "f3.go": true})
	checkViewed(2, map[string]bool{"f1.go": false, "f2.go": false})
	checkViewed(3, map[string]bool{"f1.go": false, "f2.go": false, "f3.go": false})

	// Re-marking Rev 1 propagates true, and unviewing Rev 3 does not mutate Rev 1 or Rev 2.
	if _, err := s.SetReviewFileViewed(ctx, propRev.ID, propR1.Files[0].ID, true); err != nil {
		t.Fatalf("remark f1 rev1: %v", err)
	}
	propR3, err := s.GetReview(ctx, propRev.ID, 3)
	if err != nil {
		t.Fatalf("GetReview prop r3: %v", err)
	}
	if _, err := s.SetReviewFileViewed(ctx, propRev.ID, propR3.Files[0].ID, false); err != nil {
		t.Fatalf("unmark f1 rev3: %v", err)
	}
	checkViewed(1, map[string]bool{"f1.go": true, "f2.go": true, "f3.go": true})
	checkViewed(2, map[string]bool{"f1.go": true, "f2.go": false})
	checkViewed(3, map[string]bool{"f1.go": false, "f2.go": false, "f3.go": false})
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
		ReviewID:     created.ID,
		Revision:     1,
		SummaryMD:    "Initial summary.",
		ReadingOrder: []string{"main.go"},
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
				ReadingOrder:  []string{"main.go"},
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
		ReadingOrder:  []string{"main.go"},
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
		ReadingOrder: []string{
			"runtime.php",
		},
		Diagram: &store.ReviewDiagram{
			Title: `Temporal\\\\Internal\\\\Bridge Architecture`,
			Groups: []store.ReviewDiagramGroup{
				{ID: "bridge", Title: `Temporal\\\\Internal\\\\Bridge Runtime Lifecycle (rapira serve)`, Tone: "green"},
			},
			Nodes: []store.ReviewDiagramNode{
				{ID: "rt", Group: "bridge", Label: `Temporal\\Internal\\Bridge\\Runtime`, Detail: "Throws `\\\\Error` on init failure."},
			},
		},
		WhyNotes: []store.ReviewWhyNoteInput{
			{
				FilePath:  "runtime.php",
				Side:      store.SideAfter,
				StartLine: 1,
				EndLine:   3,
				BodyMD:    "Defines `Temporal\\\\Internal\\\\Bridge\\\\Runtime`.\n\n" + fencedBlock,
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
		ReadingOrder:  []string{"runtime.php"},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev2: %v", err)
	}

	rootHuman, err := s.AddReviewComment(ctx, &store.AddReviewCommentInput{
		ReviewID: created.ID,
		Revision: 2,
		Side:     store.SideGeneral,
		Author:   store.CommentAuthorHuman,
		Body:     `Keep ` + "`Temporal\\\\Internal\\\\Bridge`" + ` verbatim in human text.`,
	})
	if err != nil {
		t.Fatalf("AddReviewComment human: %v", err)
	}
	if _, err := s.AddReviewComment(ctx, &store.AddReviewCommentInput{
		ReviewID: created.ID,
		ParentID: &rootHuman.ID,
		Author:   store.CommentAuthorAgent,
		Body:     "Fixed `Temporal\\\\Internal\\\\Bridge\\\\Runtime` and `\\\\RuntimeException`.",
	}); err != nil {
		t.Fatalf("AddReviewComment agent: %v", err)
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
	wantWhy1 := "Defines `Temporal\\Internal\\Bridge\\Runtime`.\n\n" + fencedBlock
	if len(rev1Detail.WhyNotes) != 1 || rev1Detail.WhyNotes[0].BodyMD != wantWhy1 {
		t.Fatalf("rev1 WhyNotes = %+v, want %q", rev1Detail.WhyNotes, wantWhy1)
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
	if len(rev2Detail.Comments) != 1 {
		t.Fatalf("comments count = %d, want 1", len(rev2Detail.Comments))
	}
	if rev2Detail.Comments[0].Root.Body != `Keep `+"`Temporal\\\\Internal\\\\Bridge`"+` verbatim in human text.` {
		t.Fatalf("human comment modified: %q", rev2Detail.Comments[0].Root.Body)
	}
	if len(rev2Detail.Comments[0].Replies) != 1 ||
		rev2Detail.Comments[0].Replies[0].Body != "Fixed `Temporal\\Internal\\Bridge\\Runtime` and `\\RuntimeException`." {
		t.Fatalf("agent reply = %+v", rev2Detail.Comments[0].Replies)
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
					ReviewID:     created.ID,
					Revision:     1,
					SummaryMD:    "Initial summary.",
					ReadingOrder: []string{"main.go"},
					WhyNotes:     []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "Package declaration."}},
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
			ReviewID:     created.ID,
			Revision:     1,
			SummaryMD:    "Initial summary.",
			ReadingOrder: []string{"main.go"},
			WhyNotes:     []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "Package declaration."}},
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
			ReadingOrder:  []string{"main.go"},
			WhyNotes:      []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "Updated package."}},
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
		ReviewID:     created.ID,
		Revision:     1,
		SummaryMD:    "Rev 1 ready.",
		ReadingOrder: []string{"main.go"},
		WhyNotes:     []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "v1"}},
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
		ReadingOrder:  []string{"main.go"},
		WhyNotes:      []store.ReviewWhyNoteInput{{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "v2"}},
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
	if _, err := s.SyncReviewRevision(ctx, &store.SyncReviewRevisionInput{
		ReviewID: created.ID, BaseSHA: baseC, HeadSHA: strings.Repeat("4", 40), Files: file,
	}); err != nil {
		t.Fatalf("SyncReviewRevision rev4: %v", err)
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

func TestStoreSyncReviewRevision(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	created, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project:      "krakozhia",
		RepoFullName: "rustatian/krakozhia",
		Title:        "feat: sync test",
		Branch:       "feat/sync-test",
		BaseRef:      "main",
		BaseSHA:      "1111111111111111111111111111111111111111",
		HeadSHA:      "2222222222222222222222222222222222222222",
		SourceAgent:  "cli",
		Files: []store.ReviewFileInput{
			{
				Path:          "keep.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    1,
				BeforeContent: "package p\nvar a = 1\n",
				AfterContent:  "package p\nvar a = 2\n",
				BeforeSHA:     "aaaa000000000000000000000000000000000001",
				AfterSHA:      "aaaa000000000000000000000000000000000002",
				UnifiedDiff:   "--- a/keep.go\n+++ b/keep.go\n@@ -1,2 +1,2 @@\n package p\n-var a = 1\n+var a = 2\n",
			},
			{
				Path:          "edit.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    1,
				BeforeContent: "package p\nvar b = 1\n",
				AfterContent:  "package p\nvar b = 2\n",
				BeforeSHA:     "bbbb000000000000000000000000000000000001",
				AfterSHA:      "bbbb000000000000000000000000000000000002",
				UnifiedDiff:   "--- a/edit.go\n+++ b/edit.go\n@@ -1,2 +1,2 @@\n package p\n-var b = 1\n+var b = 2\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}

	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     created.ID,
		Revision:     1,
		SummaryMD:    "Original summary.",
		ReadingOrder: []string{"keep.go", "edit.go"},
		Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
		WhyNotes: []store.ReviewWhyNoteInput{
			{FilePath: "keep.go", Side: store.SideAfter, StartLine: 2, EndLine: 2, BodyMD: "Keep note."},
			{FilePath: "edit.go", Side: store.SideAfter, StartLine: 2, EndLine: 2, BodyMD: "Old edit note."},
		},
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}
	if _, err := s.SetReviewFileViewed(ctx, created.ID, created.Files[0].ID, true); err != nil {
		t.Fatalf("SetReviewFileViewed: %v", err)
	}
	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusApproved, 1); err != nil {
		t.Fatalf("UpdateReviewStatus approved: %v", err)
	}

	// Same head and base SHA must be a no-op up-to-date result.
	noop, err := s.SyncReviewRevision(ctx, &store.SyncReviewRevisionInput{
		ReviewID:      created.ID,
		RepoFullName:  "rustatian/krakozhia",
		BaseSHA:       "1111111111111111111111111111111111111111",
		HeadSHA:       "2222222222222222222222222222222222222222",
		StepSummaryMD: "Noop",
		Files:         []store.ReviewFileInput{{Path: "keep.go", ChangeType: store.FileChangeAdded, AfterContent: "x\n"}},
	})
	if err != nil {
		t.Fatalf("SyncReviewRevision noop: %v", err)
	}
	if noop.Synced || !noop.UpToDate || noop.Revision != 1 {
		t.Fatalf("unexpected noop sync result: %+v", noop)
	}

	// New head SHA creates a ready revision, revokes approved -> open, preserves unchanged viewed & WHY notes.
	synced, err := s.SyncReviewRevision(ctx, &store.SyncReviewRevisionInput{
		ReviewID:      created.ID,
		RepoFullName:  "rustatian/krakozhia",
		BaseSHA:       "1111111111111111111111111111111111111111",
		HeadSHA:       "3333333333333333333333333333333333333333",
		StepSummaryMD: "Synced from branch `feat/sync-test` (`2222222` -> `3333333`, 1 commit).",
		SourceAgent:   "github-sync",
		Files: []store.ReviewFileInput{
			{
				Path:          "keep.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    1,
				BeforeContent: "package p\nvar a = 1\n",
				AfterContent:  "package p\nvar a = 2\n",
				BeforeSHA:     "aaaa000000000000000000000000000000000001",
				AfterSHA:      "aaaa000000000000000000000000000000000002",
				UnifiedDiff:   "--- a/keep.go\n+++ b/keep.go\n@@ -1,2 +1,2 @@\n package p\n-var a = 1\n+var a = 2\n",
			},
			{
				Path:          "edit.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    1,
				BeforeContent: "package p\nvar b = 1\n",
				AfterContent:  "package p\nvar b = 3\n",
				BeforeSHA:     "bbbb000000000000000000000000000000000001",
				AfterSHA:      "bbbb000000000000000000000000000000000003",
				UnifiedDiff:   "--- a/edit.go\n+++ b/edit.go\n@@ -1,2 +1,2 @@\n package p\n-var b = 1\n+var b = 3\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("SyncReviewRevision: %v", err)
	}
	if !synced.Synced || synced.UpToDate || synced.Revision != 2 || synced.Status != store.ReviewStatusOpen {
		t.Fatalf("unexpected synced result: %+v", synced)
	}

	detail, err := s.GetReview(ctx, created.ID, 0)
	if err != nil {
		t.Fatalf("GetReview: %v", err)
	}
	if detail.Revision.Revision != 2 || detail.Revision.Status != store.RevisionStatusReady {
		t.Fatalf("expected rev 2 ready by default, got %+v", detail.Revision)
	}
	if detail.Review.RepoFullName != "rustatian/krakozhia" {
		t.Fatalf("RepoFullName = %q, want rustatian/krakozhia", detail.Review.RepoFullName)
	}
	if detail.Revision.SummaryMD != "Original summary." || !strings.Contains(detail.Revision.StepSummaryMD, "3333333") {
		t.Fatalf("unexpected summaries: summary=%q step=%q", detail.Revision.SummaryMD, detail.Revision.StepSummaryMD)
	}
	if len(detail.Revision.Tests) != 0 {
		t.Fatalf("synced revision inherited stale tests = %+v, want empty", detail.Revision.Tests)
	}
	if detail.Revision.GuidanceFromRevision != 1 {
		t.Fatalf("GuidanceFromRevision = %d, want 1", detail.Revision.GuidanceFromRevision)
	}
	rev1Detail, err := s.GetReview(ctx, created.ID, 1)
	if err != nil {
		t.Fatalf("GetReview rev1: %v", err)
	}
	if len(rev1Detail.Revision.Tests) != 1 || !rev1Detail.Revision.Tests[0].Passed {
		t.Fatalf("rev1 tests = %+v, want original passing test preserved", rev1Detail.Revision.Tests)
	}
	if rev1Detail.Revision.GuidanceFromRevision != 0 {
		t.Fatalf("rev1 GuidanceFromRevision = %d, want 0", rev1Detail.Revision.GuidanceFromRevision)
	}
	if rev1Detail.Revision.BaseSHA != "1111111111111111111111111111111111111111" || detail.Revision.BaseSHA != "1111111111111111111111111111111111111111" {
		t.Fatalf("revision base_sha mismatch: rev1=%q rev2=%q", rev1Detail.Revision.BaseSHA, detail.Revision.BaseSHA)
	}
	if len(detail.WhyNotes) != 1 || detail.WhyNotes[0].FilePath != "keep.go" {
		t.Fatalf("expected only unchanged file WHY note carried forward, got %+v", detail.WhyNotes)
	}
	if !detail.Files[0].Viewed || detail.Files[1].Viewed {
		t.Fatalf("expected keep.go viewed=true and edit.go viewed=false, got %+v", detail.Files)
	}

	// Calling SaveReviewNotes on a synced revision clears guidance_from_revision and records fresh tests.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		SummaryMD:     "Updated summary for rev 2.",
		StepSummaryMD: "Re-annotated rev 2.",
		ReadingOrder:  []string{"keep.go", "edit.go"},
		Tests:         []store.ReviewTestEntry{{Command: "go test ./...", Passed: true, Summary: "rev 2 pass"}},
		WhyNotes:      []store.ReviewWhyNoteInput{{FilePath: "keep.go", Side: store.SideAfter, StartLine: 2, EndLine: 2, BodyMD: "Keep note."}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev 2: %v", err)
	}
	refreshed, err := s.GetReview(ctx, created.ID, 2)
	if err != nil {
		t.Fatalf("GetReview rev 2 after notes: %v", err)
	}
	if refreshed.Revision.GuidanceFromRevision != 0 || len(refreshed.Revision.Tests) != 1 {
		t.Fatalf("expected fresh guidance and tests on rev 2, got guidance=%d tests=%+v", refreshed.Revision.GuidanceFromRevision, refreshed.Revision.Tests)
	}

	// Archived review must reject sync with ErrConflict.
	if _, err := s.UpdateReviewStatus(ctx, created.ID, store.ReviewStatusArchived, 0); err != nil {
		t.Fatalf("archive: %v", err)
	}
	if _, err := s.SyncReviewRevision(ctx, &store.SyncReviewRevisionInput{
		ReviewID: created.ID,
		HeadSHA:  "4444444444444444444444444444444444444444",
		Files:    []store.ReviewFileInput{{Path: "keep.go", ChangeType: store.FileChangeAdded, AfterContent: "y\n"}},
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("archived sync err = %v, want ErrConflict", err)
	}

	// ResolveReviewRepo must reject ambiguous multi-owner mappings with identical repo names.
	for _, fullName := range []string{"alice/ambigproj", "bob/ambigproj"} {
		if err := s.UpsertProjectRepo(ctx, "ambigproj", fullName); err != nil {
			t.Fatalf("UpsertProjectRepo(%s): %v", fullName, err)
		}
	}
	if _, err := s.ResolveReviewRepo(ctx, "ambigproj", ""); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("ResolveReviewRepo ambiguous err = %v, want ErrInvalidInput", err)
	}

	// Working-tree revision must bypass the SHA up-to-date shortcut when synced at the same HEAD SHA.
	wtRev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project:        "krakozhia",
		RepoFullName:   "rustatian/krakozhia",
		Title:          "feat: working tree sync",
		Branch:         "feat/wt-sync",
		BaseRef:        "main",
		BaseSHA:        "1111111111111111111111111111111111111111",
		HeadSHA:        "2222222222222222222222222222222222222222",
		SnapshotOrigin: store.SnapshotOriginWorkingTree,
		SourceAgent:    "cli",
		Files: []store.ReviewFileInput{
			{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "func Dirty() {}\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview working tree: %v", err)
	}
	syncState, err := s.GetReviewSyncState(ctx, wtRev.ID)
	if err != nil {
		t.Fatalf("GetReviewSyncState: %v", err)
	}
	if syncState.SnapshotOrigin != store.SnapshotOriginWorkingTree {
		t.Fatalf("syncState.SnapshotOrigin = %q, want %q", syncState.SnapshotOrigin, store.SnapshotOriginWorkingTree)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     wtRev.ID,
		Revision:     1,
		SummaryMD:    "Dirty summary.",
		ReadingOrder: []string{"a.go"},
		WhyNotes:     []store.ReviewWhyNoteInput{{FilePath: "a.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, BodyMD: "Dirty code."}},
	}); err != nil {
		t.Fatalf("SaveReviewNotes wt: %v", err)
	}
	if _, err := s.UpdateReviewStatus(ctx, wtRev.ID, store.ReviewStatusApproved, 1); err != nil {
		t.Fatalf("approve wt rev 1: %v", err)
	}
	wtSynced, err := s.SyncReviewRevision(ctx, &store.SyncReviewRevisionInput{
		ReviewID:      wtRev.ID,
		RepoFullName:  "rustatian/krakozhia",
		BaseSHA:       "1111111111111111111111111111111111111111",
		HeadSHA:       "2222222222222222222222222222222222222222",
		StepSummaryMD: "Synced published commit.",
		Files: []store.ReviewFileInput{
			{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "func Published() {}\n"},
		},
	})
	if err != nil {
		t.Fatalf("SyncReviewRevision after working tree: %v", err)
	}
	if !wtSynced.Synced || wtSynced.UpToDate || wtSynced.Revision != 2 || wtSynced.Status != store.ReviewStatusOpen {
		t.Fatalf("expected working-tree review to sync into rev 2 open, got %+v", wtSynced)
	}
	wtNoop, err := s.SyncReviewRevision(ctx, &store.SyncReviewRevisionInput{
		ReviewID:     wtRev.ID,
		RepoFullName: "rustatian/krakozhia",
		BaseSHA:      "1111111111111111111111111111111111111111",
		HeadSHA:      "2222222222222222222222222222222222222222",
		Files: []store.ReviewFileInput{
			{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "func Published() {}\n"},
		},
	})
	if err != nil {
		t.Fatalf("SyncReviewRevision commit noop: %v", err)
	}
	if wtNoop.Synced || !wtNoop.UpToDate || wtNoop.Revision != 2 {
		t.Fatalf("expected second sync after commit snapshot to be up to date, got %+v", wtNoop)
	}
}

func TestStoreReviewDesignDocLinkLifecycle(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	docA, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:       "rapira",
		Name:          "kv-design",
		DocType:       "spec",
		Title:         "KV Plugin Design",
		Content:       "# KV Design v1\n\n## Architecture\n\nInitial design.",
		SourceAgent:   "test",
		SkipEnrichDoc: true,
	})
	if err != nil {
		t.Fatalf("SaveDocument docA: %v", err)
	}
	docB, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:       "rapira",
		Name:          "kv-design-v2",
		DocType:       "spec",
		Title:         "KV Plugin Design Replacement",
		Content:       "# Replacement Spec\n\n## Details\n\nReplacement content.",
		SourceAgent:   "test",
		SkipEnrichDoc: true,
	})
	if err != nil {
		t.Fatalf("SaveDocument docB: %v", err)
	}

	// Unknown design_doc_id must fail with ErrNotFound.
	if _, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project:     "rapira",
		Title:       "feat: missing doc",
		DesignDocID: "rapira/does-not-exist",
		Files:       []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"}},
	}); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("CreateReview unknown design_doc_id err = %v, want ErrNotFound", err)
	}

	// CreateReview with valid design_doc_id links it and exposes it on GetReview, GetReviewPageData, and ListReviews.
	created, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project:     "rapira",
		Title:       "feat: kv plugin",
		Branch:      "feat/kv",
		BaseRef:     "main",
		DesignDocID: docA.ID,
		Files:       []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"}},
	})
	if err != nil {
		t.Fatalf("CreateReview with design_doc_id: %v", err)
	}

	page, err := s.GetReviewPageData(ctx, created.ID, 1)
	if err != nil {
		t.Fatalf("GetReviewPageData r1: %v", err)
	}
	if page.Review.DesignDocID != docA.ID {
		t.Fatalf("Review.DesignDocID = %q, want %q", page.Review.DesignDocID, docA.ID)
	}
	if page.DesignDoc == nil || page.DesignDoc.ID != docA.ID || page.DesignDoc.Revision != 1 || !strings.Contains(page.DesignDoc.ContentMD, "Initial design.") {
		t.Fatalf("unexpected DesignDoc on r1: %+v", page.DesignDoc)
	}

	// Updating the linked document automatically serves the newer revision on GetReviewPageData.
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:       "rapira",
		Name:          "kv-design",
		DocType:       "spec",
		Title:         "KV Plugin Design",
		Content:       "# KV Design v2\n\n## Architecture\n\nUpdated design.",
		SourceAgent:   "test",
		SkipEnrichDoc: true,
	}); err != nil {
		t.Fatalf("SaveDocument docA rev 2: %v", err)
	}
	pageAfterDocEdit, err := s.GetReviewPageData(ctx, created.ID, 1)
	if err != nil {
		t.Fatalf("GetReviewPageData after doc edit: %v", err)
	}
	if pageAfterDocEdit.DesignDoc == nil || pageAfterDocEdit.DesignDoc.Revision != 2 || !strings.Contains(pageAfterDocEdit.DesignDoc.ContentMD, "Updated design.") {
		t.Fatalf("expected live revision 2 of linked design doc, got %+v", pageAfterDocEdit.DesignDoc)
	}

	// Omitting design_doc_id on SaveReviewNotes and AddReviewRevision preserves the existing link.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     created.ID,
		Revision:     1,
		SummaryMD:    "Concise implementation summary.",
		ReadingOrder: []string{"main.go"},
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
	if r2Detail.Review.DesignDocID != docA.ID {
		t.Fatalf("DesignDocID lost after AddReviewRevision: got %q, want %q", r2Detail.Review.DesignDocID, docA.ID)
	}

	// Passing an unknown design_doc_id to SaveReviewNotes returns ErrNotFound and keeps the prior link.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		DesignDocID:   "rapira/missing-doc",
		SummaryMD:     "Summary.",
		StepSummaryMD: "Changes.",
		ReadingOrder:  []string{"main.go"},
	}); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("SaveReviewNotes unknown design_doc_id err = %v, want ErrNotFound", err)
	}

	// Passing a new valid design_doc_id updates the link across the review.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      created.ID,
		Revision:      2,
		DesignDocID:   docB.ID,
		SummaryMD:     "Summary.",
		StepSummaryMD: "Switched design doc.",
		ReadingOrder:  []string{"main.go"},
	}); err != nil {
		t.Fatalf("SaveReviewNotes switch design_doc_id: %v", err)
	}
	listed, err := s.ListReviews(ctx, &store.ReviewFilter{Project: "rapira"})
	if err != nil || len(listed) != 1 || listed[0].DesignDocID != docB.ID {
		t.Fatalf("ListReviews design_doc_id mismatch: err=%v listed=%+v", err, listed)
	}

	// MergeProject repoints reviews.design_doc_id to the target project document ID.
	if _, err := s.MergeProject(ctx, "rapira", "rapira-merged"); err != nil {
		t.Fatalf("MergeProject: %v", err)
	}
	afterMerge, err := s.GetReviewPageData(ctx, created.ID, 2)
	if err != nil {
		t.Fatalf("GetReviewPageData after merge: %v", err)
	}
	wantMergedDocID := "rapira-merged/kv-design-v2"
	if afterMerge.Review.DesignDocID != wantMergedDocID || afterMerge.DesignDoc == nil || afterMerge.DesignDoc.ID != wantMergedDocID {
		t.Fatalf("expected repointed design_doc_id %q after merge, got id=%q doc=%+v", wantMergedDocID, afterMerge.Review.DesignDocID, afterMerge.DesignDoc)
	}

	// Deleting the linked document clears reviews.design_doc_id via ON DELETE SET NULL without breaking the review.
	if _, err := s.DeleteDocument(ctx, wantMergedDocID); err != nil {
		t.Fatalf("DeleteDocument: %v", err)
	}
	afterDelete, err := s.GetReviewPageData(ctx, created.ID, 2)
	if err != nil {
		t.Fatalf("GetReviewPageData after doc delete: %v", err)
	}
	if afterDelete.Review.DesignDocID != "" || afterDelete.DesignDoc != nil {
		t.Fatalf("expected cleared design_doc_id after document delete, got id=%q doc=%+v", afterDelete.Review.DesignDocID, afterDelete.DesignDoc)
	}
}
