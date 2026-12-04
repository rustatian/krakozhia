package store_test

import (
	"errors"
	"testing"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestValidateRecordLink(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		link    store.RecordLink
		wantErr bool
	}{
		{
			name: "valid doc supersedes doc link",
			link: store.RecordLink{
				SourceKind: "doc", SourceID: "krakozhia/v2",
				TargetKind: "doc", TargetID: "krakozhia/v1",
				Relation: "supersedes",
			},
		},
		{
			name: "valid doc related_to note link",
			link: store.RecordLink{
				SourceKind: "doc", SourceID: "krakozhia/v2",
				TargetKind: "note", TargetID: "krakozhia/mem",
				Relation: "related_to",
			},
		},
		{
			name: "unknown relation rejected",
			link: store.RecordLink{
				SourceKind: "doc", SourceID: "krakozhia/v2",
				TargetKind: "doc", TargetID: "krakozhia/v1",
				Relation: "invented_edge",
			},
			wantErr: true,
		},
		{
			name: "unknown kind rejected",
			link: store.RecordLink{
				SourceKind: "widget", SourceID: "krakozhia/v2",
				TargetKind: "doc", TargetID: "krakozhia/v1",
				Relation: "related_to",
			},
			wantErr: true,
		},
		{
			name: "self link rejected",
			link: store.RecordLink{
				SourceKind: "doc", SourceID: "krakozhia/v1",
				TargetKind: "doc", TargetID: "krakozhia/v1",
				Relation: "related_to",
			},
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := store.ValidateRecordLink(tc.link)
			if (err != nil) != tc.wantErr {
				t.Fatalf("ValidateRecordLink() err = %v, wantErr %v", err, tc.wantErr)
			}
			if tc.wantErr && !errors.Is(err, store.ErrInvalidInput) {
				t.Fatalf("expected ErrInvalidInput, got %v", err)
			}
		})
	}
}

func TestMultiHopSupersedeFindRelatedAndGraphBoost(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	vA := unitVec(1024, 11, 1.0)
	vB := make([]float32, 1024)
	vB[11] = 0.9
	vB[12] = 0.43589 // cosine distance ~0.10 to vA
	vC := make([]float32, 1024)
	vC[11] = 0.8
	vC[13] = 0.6 // cosine distance ~0.20 to vA
	vFar := unitVec(1024, 15, 1.0)

	seedDocs := []struct {
		name    string
		title   string
		content string
		vec     []float32
	}{
		{name: "spec-v1", title: "Spec V1", content: "Initial storage architecture for atlas.", vec: vA},
		{name: "spec-v2", title: "Spec V2", content: "Updated storage architecture for atlas.", vec: vB},
		{name: "spec-v3", title: "Spec V3", content: "Final storage architecture for atlas.", vec: vC},
		{name: "linked-guide", title: "Linked Guide", content: "Operational guide for atlas storage.", vec: vFar},
		{name: "unlinked-guide", title: "Unlinked Guide", content: "Operational guide for atlas storage.", vec: vFar},
	}
	for _, d := range seedDocs {
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    d.name,
			DocType: "spec",
			Title:   d.title,
			Content: "# " + d.title + "\n\n" + d.content + "\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: d.title, Content: d.content}, Embedding: d.vec},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", d.name, err)
		}
	}

	// Build a 2-hop supersede chain (spec-v3 -> spec-v2 -> spec-v1) and a related_to edge.
	for _, link := range []store.RecordLink{
		{SourceKind: "doc", SourceID: "krakozhia/spec-v2", TargetKind: "doc", TargetID: "krakozhia/spec-v1", Relation: "supersedes", Note: "v2 replaces v1"},
		{SourceKind: "doc", SourceID: "krakozhia/spec-v3", TargetKind: "doc", TargetID: "krakozhia/spec-v2", Relation: "supersedes", Note: "v3 replaces v2"},
		{SourceKind: "doc", SourceID: "krakozhia/linked-guide", TargetKind: "doc", TargetID: "krakozhia/spec-v3", Relation: "related_to", Note: "guide for v3"},
	} {
		if err := s.AddRecordLink(ctx, link); err != nil {
			t.Fatalf("AddRecordLink %+v: %v", link, err)
		}
	}
	// Link a benchmark to spec-v3.
	if _, err := s.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project:    "krakozhia",
		Suite:      "atlas",
		Metric:     "p95_ms",
		Value:      12.4,
		Unit:       "ms",
		Status:     "kept",
		DocumentID: new("krakozhia/spec-v3"),
	}); err != nil {
		t.Fatalf("RecordBenchmark: %v", err)
	}

	// 1. Multi-hop ListSupersededDocs resolves spec-v1 all the way to spec-v3 (not spec-v2).
	sup, err := s.ListSupersededDocs(ctx, []string{"krakozhia/spec-v1", "krakozhia/spec-v2", "krakozhia/spec-v3"})
	if err != nil {
		t.Fatalf("ListSupersededDocs: %v", err)
	}
	if sup["krakozhia/spec-v1"] != "krakozhia/spec-v3" {
		t.Fatalf("sup[spec-v1] = %q, want krakozhia/spec-v3", sup["krakozhia/spec-v1"])
	}
	if sup["krakozhia/spec-v2"] != "krakozhia/spec-v3" {
		t.Fatalf("sup[spec-v2] = %q, want krakozhia/spec-v3", sup["krakozhia/spec-v2"])
	}
	if _, ok := sup["krakozhia/spec-v3"]; ok {
		t.Fatalf("spec-v3 should not be superseded: %+v", sup)
	}

	// 2. FindRelated traverses 2 hops from spec-v1 -> spec-v2 -> spec-v3 and also returns semantic neighbors.
	rel, err := s.FindRelated(ctx, "doc", "krakozhia/spec-v1", 2, 5)
	if err != nil {
		t.Fatalf("FindRelated(spec-v1): %v", err)
	}
	gotGraph := map[string]int{}
	for _, g := range rel.GraphLinks {
		gotGraph[g.Kind+":"+g.ID] = g.Depth
	}
	if gotGraph["doc:krakozhia/spec-v2"] != 1 || gotGraph["doc:krakozhia/spec-v3"] != 2 {
		t.Fatalf("expected 1-hop spec-v2 and 2-hop spec-v3, got graph_links=%+v", rel.GraphLinks)
	}

	// FindRelated on spec-v3 surfaces linked-guide + benchmark + semantic neighbor spec-v1 (at depth 1 links only).
	relV3, err := s.FindRelated(ctx, "doc", "krakozhia/spec-v3", 1, 5)
	if err != nil {
		t.Fatalf("FindRelated(spec-v3): %v", err)
	}
	hasGuide := false
	hasBench := false
	for _, g := range relV3.GraphLinks {
		if g.Kind == "doc" && g.ID == "krakozhia/linked-guide" && g.Relation == "related_to" {
			hasGuide = true
		}
		if g.Kind == "benchmark" && g.Relation == "evidenced_by" {
			hasBench = true
		}
	}
	if !hasGuide || !hasBench {
		t.Fatalf("spec-v3 graph links missing guide=%v bench=%v: %+v", hasGuide, hasBench, relV3.GraphLinks)
	}
	hasSemanticV1 := false
	for _, n := range relV3.SemanticNeighbors {
		if n.Kind == "doc" && n.ID == "krakozhia/spec-v1" && n.Distance != nil && *n.Distance < 0.3 {
			hasSemanticV1 = true
		}
	}
	if !hasSemanticV1 {
		t.Fatalf("spec-v3 semantic neighbors missing spec-v1: %+v", relV3.SemanticNeighbors)
	}

	// 3. Graph-boosted hybrid search: linked-guide (linked to top hit spec-v3) outranks identical unlinked-guide,
	// and hits include compact Related pointers.
	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormHybrid,
		Text:        "atlas storage operational guide",
		QueryVector: vC,
		Kind:        "doc",
		Limit:       5,
		DedupeDocs:  true,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge graph boost: %v", err)
	}
	linkedPos, unlinkedPos := -1, -1
	specV3HasRelated := false
	for i, h := range hits {
		switch h.DocumentID {
		case "krakozhia/linked-guide":
			linkedPos = i
		case "krakozhia/unlinked-guide":
			unlinkedPos = i
		case "krakozhia/spec-v3":
			if len(h.Related) > 0 {
				specV3HasRelated = true
			}
		}
	}
	if linkedPos < 0 || unlinkedPos < 0 || linkedPos >= unlinkedPos {
		t.Fatalf("expected linked-guide (%d) ranked above unlinked-guide (%d): %+v", linkedPos, unlinkedPos, hits)
	}
	if !specV3HasRelated {
		t.Fatalf("expected spec-v3 search hit to carry Related graph pointers: %+v", hits)
	}

	// 4. Cycle guard: mutual supersedes links terminate in both ListSupersededDocs and FindRelated.
	for _, name := range []string{"cyc-a", "cyc-b"} {
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    name,
			DocType: "spec",
			Title:   name,
			Content: "# " + name + "\n\nCycle test document.\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: name, Content: "Cycle test document."}},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", name, err)
		}
	}
	for _, link := range []store.RecordLink{
		{SourceKind: "doc", SourceID: "krakozhia/cyc-a", TargetKind: "doc", TargetID: "krakozhia/cyc-b", Relation: "supersedes"},
		{SourceKind: "doc", SourceID: "krakozhia/cyc-b", TargetKind: "doc", TargetID: "krakozhia/cyc-a", Relation: "supersedes"},
	} {
		if err := s.AddRecordLink(ctx, link); err != nil {
			t.Fatalf("AddRecordLink cycle %+v: %v", link, err)
		}
	}
	cycSup, err := s.ListSupersededDocs(ctx, []string{"krakozhia/cyc-a", "krakozhia/cyc-b"})
	if err != nil {
		t.Fatalf("ListSupersededDocs cycle: %v", err)
	}
	if cycSup["krakozhia/cyc-a"] != "krakozhia/cyc-b" || cycSup["krakozhia/cyc-b"] != "krakozhia/cyc-a" {
		t.Fatalf("unexpected cycle supersede result: %+v", cycSup)
	}
	cycRel, err := s.FindRelated(ctx, "doc", "krakozhia/cyc-a", 4, 5)
	if err != nil {
		t.Fatalf("FindRelated cycle: %v", err)
	}
	if len(cycRel.GraphLinks) != 1 || cycRel.GraphLinks[0].ID != "krakozhia/cyc-b" || cycRel.GraphLinks[0].Depth != 1 {
		t.Fatalf("FindRelated cycle graph_links = %+v, want single depth-1 link to krakozhia/cyc-b", cycRel.GraphLinks)
	}

	// 5. Missing seed record returns ErrNotFound.
	if _, err := s.FindRelated(ctx, "doc", "krakozhia/does-not-exist", 2, 5); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("FindRelated missing err = %v, want ErrNotFound", err)
	}
}
