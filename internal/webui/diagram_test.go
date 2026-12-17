package webui

import (
	"bytes"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestReviewDiagramViewRendersLanesRolesAndJumpButtons(t *testing.T) {
	diagram := &store.ReviewDiagram{
		Title:    "Audit Lifecycle",
		Subtitle: "How multi-agent review executes.",
		Groups: []store.ReviewDiagramGroup{
			{ID: "api", Title: "HTTP API"},
			{ID: "wf", Title: "Temporal Worker"},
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
		"HTTP API",
		"Temporal Worker",
		"ApproveReview",
		"shutdown",
		`data-jump-file="internal/server/reviews.go"`,
		`data-jump-line="142"`,
		"async signal",
	} {
		if !strings.Contains(out, want) {
			t.Fatalf("rendered diagram missing %q:\n%s", want, out)
		}
	}
}
