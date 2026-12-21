package reviewsvc

import (
	"slices"
	"strings"
	"testing"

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

func TestFilterSkillNamesHelperBehavior(t *testing.T) {
	t.Parallel()

	// Ensure BundleID and BuildReviewFileBundles agree with Gate bundle numbering.
	bundles, _ := reviewwf.BuildReviewFileBundles([]store.ReviewFile{
		{Path: "internal/store/a.go", ChangeType: store.FileChangeModified, AddedLines: 5},
		{Path: "README.md", ChangeType: store.FileChangeModified, AddedLines: 2},
	})
	var ids []string
	for i := range bundles {
		ids = append(ids, reviewwf.BundleID(bundles[i].Index))
	}
	if !slices.Equal(ids, []string{"B1", "B2"}) {
		t.Fatalf("bundle IDs = %v, want [B1 B2]", ids)
	}
	md := reviewwf.RenderReviewBundlesMD(bundles, nil)
	if !strings.Contains(md, "Bundle 1 (B1)") || !strings.Contains(md, "Bundle 2 (B2)") {
		t.Fatalf("unexpected BUNDLES.md:\n%s", md)
	}
}
