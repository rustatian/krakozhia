package webui

import (
	"bytes"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestReviewDiagramViewRendersSVGGraphPreviewToggleAndFlowConnections(t *testing.T) {
	t.Parallel()

	diagram := &store.ReviewDiagram{
		Title:     "Audit Lifecycle",
		Subtitle:  "How multi-agent review executes.",
		Direction: "lr",
		Groups: []store.ReviewDiagramGroup{
			{ID: "api", Title: "HTTP API", Tone: "blue"},
			{ID: "wf", Title: "Temporal Worker", Tone: "green"},
		},
		Nodes: []store.ReviewDiagramNode{
			{
				ID:     "n1",
				Group:  "api",
				Label:  "ApproveReview",
				Detail: "Commits review status immediately.",
				Role:   "entry",
				References: []store.ReviewCodeReference{
					{FilePath: "internal/server/reviews.go", StartLine: 142},
				},
			},
			{
				ID:     "n2",
				Group:  "wf",
				Label:  "SignalComplete",
				Detail: "Signals workflow asynchronously.",
				Role:   "shutdown",
			},
		},
		Edges: []store.ReviewDiagramEdge{
			{From: "n1", To: "n2", Label: "async signal", Style: "dashed"},
		},
	}

	var buf bytes.Buffer
	if err := ReviewDiagramView(diagram, "", nil).Render(t.Context(), &buf); err != nil {
		t.Fatalf("render diagram: %v", err)
	}
	out := buf.String()
	for _, want := range []string{
		"Audit Lifecycle",
		`<svg class="diagram-svg"`,
		`stroke-dasharray="5 5"`,
		"ApproveReview",
		"SignalComplete",
		`data-jump-file="internal/server/reviews.go"`,
		`data-jump-line="142"`,
		`data-diagram-toggle="preview"`,
		`data-diagram-toggle="code"`,
		"Flow connections",
		"async signal",
	} {
		if !strings.Contains(out, want) {
			t.Fatalf("rendered diagram missing %q:\n%s", want, out)
		}
	}

	// Fallback Mermaid-only diagram must emit lazy mermaid-block with Preview/Code toggles.
	buf.Reset()
	if err := ReviewDiagramView(nil, "sequenceDiagram\nA->>B: ping", nil).Render(t.Context(), &buf); err != nil {
		t.Fatalf("render fallback mermaid: %v", err)
	}
	fb := buf.String()
	if !strings.Contains(fb, `data-mermaid-block`) || !strings.Contains(fb, `class="language-mermaid"`) {
		t.Fatalf("fallback mermaid missing lazy block markers:\n%s", fb)
	}
}

func TestBuildDiagramSVGLayoutHandlesBidirectionalCyclesCompactly(t *testing.T) {
	t.Parallel()

	diagram := &store.ReviewDiagram{
		Direction: "lr",
		Nodes: []store.ReviewDiagramNode{
			{ID: "a", Label: "Client"},
			{ID: "b", Label: "FutureSlot"},
			{ID: "c", Label: "RedisDriver"},
		},
		Edges: []store.ReviewDiagramEdge{
			{From: "a", To: "b", Label: "pending"},
			{From: "b", To: "c", Label: "spawn"},
			{From: "c", To: "b", Label: "complete"},
		},
	}
	layout := buildDiagramSVGLayout(diagram, nil)
	if len(layout.Nodes) != 3 {
		t.Fatalf("len(Nodes) = %d, want 3", len(layout.Nodes))
	}
	maxCol := 0
	for _, n := range layout.Nodes {
		if n.Col > maxCol {
			maxCol = n.Col
		}
	}
	if maxCol != 2 {
		t.Fatalf("bidirectional cycle expanded columns to %d, want 2", maxCol)
	}
}

func TestReviewWorkbenchOverviewRendersLinkedDesignDoc(t *testing.T) {
	t.Parallel()

	designMD := strings.Join([]string{
		"# Design: KV Plugin",
		"",
		"## 1. Architecture",
		"",
		"```mermaid",
		"flowchart LR",
		"  A --> B",
		"```",
		"",
		"## 2. Decisions",
		"",
		"Keep it simple.",
	}, "\n")

	basePage := store.ReviewPageData{
		Review: store.Review{
			ID:              "rev_test123",
			Project:         "rapira",
			Title:           "feat(kv): add KV plugin",
			Branch:          "feat/kv",
			BaseRef:         "main",
			DesignDocID:     "rapira/issue-365-kv-plugin-design",
			Status:          store.ReviewStatusOpen,
			CurrentRevision: 2,
		},
		DesignDoc: &store.Document{
			ID:        "rapira/issue-365-kv-plugin-design",
			Project:   "rapira",
			Name:      "issue-365-kv-plugin-design",
			Title:     "Design: KV Plugin",
			Revision:  2,
			ContentMD: designMD,
		},
		Revision: store.ReviewRevision{
			ReviewID:      "rev_test123",
			Revision:      2,
			HeadSHA:       "abcdef1234567",
			SummaryMD:     "## 1. Architecture\n\nShort branch summary.",
			StepSummaryMD: "## 1. Architecture\n\nFixed audit findings.",
			ReadingOrder:  []string{"src/server.rs"},
			Status:        store.RevisionStatusReady,
		},
	}

	var buf bytes.Buffer
	err := ReviewWorkbenchPage(PageMeta{Title: "Review"}, ReviewWorkbenchViewData{
		Page: basePage,
	}).Render(t.Context(), &buf)
	if err != nil {
		t.Fatalf("render workbench with linked design doc: %v", err)
	}
	out := buf.String()
	for _, want := range []string{
		`class="design-doc-bar"`,
		`/documents/rapira%2Fissue-365-kv-plugin-design`,
		`>r2<`,
		`Branch implementation summary`,
		`Short branch summary.`,
		`Fixed audit findings.`,
		`data-toc-link="1-architecture"`,
		`data-toc-link="2-decisions"`,
		`data-mermaid-block`,
		`class="language-mermaid"`,
	} {
		if !strings.Contains(out, want) {
			t.Fatalf("rendered linked-doc overview missing %q", want)
		}
	}
	if got := strings.Count(out, `id="1-architecture"`); got != 1 {
		t.Fatalf("id=\"1-architecture\" count = %d, want 1 (secondary summary headings must not collide with design doc TOC anchors)", got)
	}

	// Without a linked design doc, Overview must fall back to Revision.SummaryMD directly.
	basePage.DesignDoc = nil
	basePage.Review.DesignDocID = ""
	basePage.Revision.SummaryMD = "## Summary Heading\n\nFallback summary body."
	buf.Reset()
	err = ReviewWorkbenchPage(PageMeta{Title: "Review"}, ReviewWorkbenchViewData{
		Page: basePage,
	}).Render(t.Context(), &buf)
	if err != nil {
		t.Fatalf("render workbench without design doc: %v", err)
	}
	fallbackOut := buf.String()
	if strings.Contains(fallbackOut, `class="design-doc-bar"`) || strings.Contains(fallbackOut, `Branch implementation summary`) {
		t.Fatalf("fallback overview should not render linked design doc chrome")
	}
	for _, want := range []string{`data-toc-link="summary-heading"`, `Fallback summary body.`} {
		if !strings.Contains(fallbackOut, want) {
			t.Fatalf("fallback overview missing %q", want)
		}
	}
}
