package reviewsvc

import (
	"context"
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestIsDocOrConfigPathAndVerifyFindingAnchor(t *testing.T) {
	t.Parallel()

	docCases := []struct {
		path string
		want bool
	}{
		{path: "README.md", want: true},
		{path: "docs/guide.mdx", want: true},
		{path: "docs/diagrams/arch.svg", want: true},
		{path: ".editorconfig", want: true},
		{path: "LICENSE", want: true},
		{path: "k8s/deployment.yaml", want: false},
		{path: "internal/store/reviews.go", want: false},
		{path: "Dockerfile", want: false},
	}
	for _, tc := range docCases {
		if got := isDocOrConfigPath(tc.path); got != tc.want {
			t.Fatalf("isDocOrConfigPath(%q) = %v, want %v", tc.path, got, tc.want)
		}
	}

	files := map[string]store.ReviewFile{
		"main.go": {
			Path:          "main.go",
			BeforeContent: "package main\n\nfunc old() {}\n",
			AfterContent:  "package main\n\nfunc run(x int) int {\n\treturn x + 1\n}\n",
		},
	}
	anchorCases := []struct {
		name    string
		finding store.ReviewFinding
		want    bool
	}{
		{
			name:    "empty_path_general_valid",
			finding: store.ReviewFinding{FilePath: "", Side: store.SideGeneral},
			want:    true,
		},
		{
			name:    "missing_file_invalid",
			finding: store.ReviewFinding{FilePath: "missing.go", Side: store.SideAfter, StartLine: 1, EndLine: 1},
			want:    false,
		},
		{
			name:    "after_exact_snippet_normalized_ws",
			finding: store.ReviewFinding{FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 4, CodeSnippet: "return   x + 1"},
			want:    true,
		},
		{
			name:    "after_snippet_within_plus_minus_two_lines",
			finding: store.ReviewFinding{FilePath: "main.go", Side: store.SideAfter, StartLine: 2, EndLine: 2, CodeSnippet: "return x + 1"},
			want:    true,
		},
		{
			name:    "after_snippet_mismatch",
			finding: store.ReviewFinding{FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, CodeSnippet: "panic(\"nope\")"},
			want:    false,
		},
		{
			name:    "out_of_bounds_line",
			finding: store.ReviewFinding{FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 20},
			want:    false,
		},
		{
			name:    "before_valid_bounds",
			finding: store.ReviewFinding{FilePath: "main.go", Side: store.SideBefore, StartLine: 3, EndLine: 3, CodeSnippet: "func old() {}"},
			want:    true,
		},
		{
			name:    "general_existing_file_valid",
			finding: store.ReviewFinding{FilePath: "main.go", Side: store.SideGeneral},
			want:    true,
		},
	}
	for _, tc := range anchorCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := verifyFindingAnchor(&tc.finding, files); got != tc.want {
				t.Fatalf("verifyFindingAnchor(%s) = %v, want %v", tc.name, got, tc.want)
			}
		})
	}
}

func TestAuditIncludesReviewers(t *testing.T) {
	t.Parallel()

	cx, ag := auditIncludesReviewers([]store.ReviewAuditRun{
		{NodeKey: reviewwf.NodeKeyGate},
		{NodeKey: reviewwf.NodeKeyCodexFull},
		{NodeKey: reviewwf.NodeKeySynthesizer},
	})
	if !cx || ag {
		t.Fatalf("codex-only got (codex=%v agy=%v), want (true, false)", cx, ag)
	}
	cx, ag = auditIncludesReviewers([]store.ReviewAuditRun{
		{NodeKey: reviewwf.NodeKeyGate},
		{NodeKey: "agy:correctness-security"},
	})
	if cx || !ag {
		t.Fatalf("agy-only got (codex=%v agy=%v), want (false, true)", cx, ag)
	}
	cx, ag = auditIncludesReviewers([]store.ReviewAuditRun{
		{NodeKey: reviewwf.NodeKeyGate},
		{NodeKey: reviewwf.NodeKeySynthesizer},
	})
	if !cx || !ag {
		t.Fatalf("empty execution runs got (codex=%v agy=%v), want (true, true)", cx, ag)
	}
}

func TestCountChangedLinesBetweenAndFileChangedFromBase(t *testing.T) {
	t.Parallel()

	var baseLines, curLines []string
	for i := range 80 {
		line := "line" + strings.Repeat("x", i%5)
		baseLines = append(baseLines, line)
		curLines = append(curLines, line)
	}
	curLines[2] = "edited-top"
	curLines[75] = "edited-bottom"
	base := strings.Join(baseLines, "\n") + "\n"
	cur := strings.Join(curLines, "\n") + "\n"

	cases := []struct {
		name   string
		before string
		after  string
		want   int
	}{
		{name: "empty", before: "", after: "", want: 0},
		{name: "identical", before: "a\nb\n", after: "a\nb\n", want: 0},
		{name: "single_insert", before: "a\nb\n", after: "a\nx\nb\n", want: 1},
		{name: "single_delete", before: "a\nx\nb\n", after: "a\nb\n", want: 1},
		{name: "two_distant_replacements", before: base, after: cur, want: 4},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := countChangedLinesBetween(tc.before, tc.after); got != tc.want {
				t.Fatalf("countChangedLinesBetween(%s) = %d, want %d", tc.name, got, tc.want)
			}
		})
	}

	if fileChangedFromBase(&store.ReviewFile{AfterSHA: "abc"}, &store.ReviewFile{AfterSHA: "abc"}) {
		t.Fatal("matching AfterSHA should not be marked changed")
	}
	if !fileChangedFromBase(&store.ReviewFile{AfterSHA: "abc"}, &store.ReviewFile{AfterSHA: "def"}) {
		t.Fatal("differing AfterSHA should be marked changed")
	}
}

func TestSanitizeSynthesisPayload(t *testing.T) {
	t.Parallel()

	valid := map[int64]struct{}{10: {}, 11: {}, 12: {}}
	clusters, dismissals, dropped := sanitizeSynthesisPayload(
		[]reviewwf.SynthesisCluster{
			{CanonicalFindingID: 10, DuplicateIDs: []int64{10, 11, 999}},
			{CanonicalFindingID: 888, DuplicateIDs: []int64{12}},
		},
		[]reviewwf.SynthesisDismissal{
			{FindingID: 10, Reason: "should drop canonical"},
			{FindingID: 777, Reason: "unknown"},
			{FindingID: 12, Reason: "noise"},
		},
		valid,
	)
	if dropped != 5 {
		t.Fatalf("dropped = %d, want 5", dropped)
	}
	if len(clusters) != 1 || clusters[0].CanonicalFindingID != 10 || !slices.Equal(clusters[0].DuplicateIDs, []int64{11}) {
		t.Fatalf("unexpected clusters: %+v", clusters)
	}
	if len(dismissals) != 1 || dismissals[0].FindingID != 12 {
		t.Fatalf("unexpected dismissals: %+v", dismissals)
	}
}

func TestStartAuditRejectsUnsupportedReviewerBeforeMutating(t *testing.T) {
	t.Parallel()

	svc := New(Config{
		Store:   &store.Store{},
		AuditWF: &stubReviewAuditWF{},
	})
	_, err := svc.StartAudit(t.Context(), "rev_1", &api.StartReviewAuditRequest{
		Reviewers: []string{"codex", "claude"},
	})
	if !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("err = %v, want ErrInvalidInput", err)
	}
}

type stubReviewAuditWF struct{}

func (*stubReviewAuditWF) StartAudit(context.Context, string, reviewwf.ReviewAuditInput) (string, string, error) {
	return "", "", nil
}
func (*stubReviewAuditWF) RequestFollowup(context.Context, string, string, reviewwf.FollowupRequest) error {
	return nil
}
func (*stubReviewAuditWF) RequestRetryNode(context.Context, string, string, string, reviewwf.Reviewer) error {
	return nil
}
func (*stubReviewAuditWF) SignalComplete(context.Context, string, string, string) error { return nil }
func (*stubReviewAuditWF) CancelAudit(context.Context, string, string) error            { return nil }
func (*stubReviewAuditWF) WorkflowURL(string, string) string                            { return "" }
