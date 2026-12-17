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
