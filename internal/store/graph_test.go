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
		{
			name: "valid auto source accepted",
			link: store.RecordLink{
				SourceKind: "doc", SourceID: "krakozhia/v2",
				TargetKind: "doc", TargetID: "krakozhia/v1",
				Relation: "related_to", Source: "auto",
			},
		},
		{
			name: "invalid source rejected",
			link: store.RecordLink{
				SourceKind: "doc", SourceID: "krakozhia/v2",
				TargetKind: "doc", TargetID: "krakozhia/v1",
				Relation: "related_to", Source: "bot",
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

	// 1. Multi-hop ListSupersededDocsDetailed resolves spec-v1 all the way to spec-v3 (not spec-v2).
	sup, err := s.ListSupersededDocsDetailed(ctx, []string{"krakozhia/spec-v1", "krakozhia/spec-v2", "krakozhia/spec-v3"})
	if err != nil {
		t.Fatalf("ListSupersededDocsDetailed: %v", err)
	}
	if sup["krakozhia/spec-v1"].SupersededBy != "krakozhia/spec-v3" || !sup["krakozhia/spec-v1"].Confirmed {
		t.Fatalf("sup[spec-v1] = %+v, want krakozhia/spec-v3 confirmed", sup["krakozhia/spec-v1"])
	}
	if sup["krakozhia/spec-v2"].SupersededBy != "krakozhia/spec-v3" || !sup["krakozhia/spec-v2"].Confirmed {
		t.Fatalf("sup[spec-v2] = %+v, want krakozhia/spec-v3 confirmed", sup["krakozhia/spec-v2"])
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

	// 4. Cycle guard: mutual supersedes links terminate in both ListSupersededDocsDetailed and FindRelated.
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
	cycSup, err := s.ListSupersededDocsDetailed(ctx, []string{"krakozhia/cyc-a", "krakozhia/cyc-b"})
	if err != nil {
		t.Fatalf("ListSupersededDocsDetailed cycle: %v", err)
	}
	if cycSup["krakozhia/cyc-a"].SupersededBy != "krakozhia/cyc-b" || cycSup["krakozhia/cyc-b"].SupersededBy != "krakozhia/cyc-a" {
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

func TestGraphSupersessionPrecedenceInjectionMaxSimAndLearnings(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	// 1. Confirmed 1-hop supersedes beats deeper 2-hop possible_supersedes, and penalties differ (0.65 vs 0.85).
	vBase := unitVec(1024, 20, 1.0)
	vUnrelated := unitVec(1024, 25, 1.0)
	for _, d := range []struct {
		name  string
		title string
		body  string
		vec   []float32
	}{
		{name: "origin", title: "Origin Spec", body: "Cobalt legacy protocol details.", vec: vBase},
		{name: "confirmed-v2", title: "Confirmed V2", body: "Modern replacement runtime architecture.", vec: vUnrelated},
		{name: "speculative-v2", title: "Speculative V2", body: "Tentative draft one.", vec: vUnrelated},
		{name: "speculative-v3", title: "Speculative V3", body: "Tentative draft two.", vec: vUnrelated},
		{name: "possible-old", title: "Possible Old", body: "Cobalt legacy protocol details.", vec: vBase},
		{name: "confirmed-old", title: "Confirmed Old", body: "Cobalt legacy protocol details.", vec: vBase},
	} {
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    d.name,
			DocType: "spec",
			Title:   d.title,
			Content: "# " + d.title + "\n\n" + d.body + "\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: d.title, Content: d.body}, Embedding: d.vec},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", d.name, err)
		}
	}
	for _, link := range []store.RecordLink{
		{SourceKind: "doc", SourceID: "krakozhia/confirmed-v2", TargetKind: "doc", TargetID: "krakozhia/origin", Relation: "supersedes"},
		{SourceKind: "doc", SourceID: "krakozhia/speculative-v2", TargetKind: "doc", TargetID: "krakozhia/origin", Relation: "possible_supersedes"},
		{SourceKind: "doc", SourceID: "krakozhia/speculative-v3", TargetKind: "doc", TargetID: "krakozhia/speculative-v2", Relation: "possible_supersedes"},
		{SourceKind: "doc", SourceID: "krakozhia/speculative-v2", TargetKind: "doc", TargetID: "krakozhia/possible-old", Relation: "possible_supersedes"},
		{SourceKind: "doc", SourceID: "krakozhia/confirmed-v2", TargetKind: "doc", TargetID: "krakozhia/confirmed-old", Relation: "supersedes"},
	} {
		if err := s.AddRecordLink(ctx, link); err != nil {
			t.Fatalf("AddRecordLink %+v: %v", link, err)
		}
	}

	detailed, err := s.ListSupersededDocsDetailed(ctx, []string{"krakozhia/origin", "krakozhia/possible-old", "krakozhia/confirmed-old"})
	if err != nil {
		t.Fatalf("ListSupersededDocsDetailed: %v", err)
	}
	if got := detailed["krakozhia/origin"]; got.SupersededBy != "krakozhia/confirmed-v2" || !got.Confirmed {
		t.Fatalf("origin supersession = %+v, want confirmed krakozhia/confirmed-v2", got)
	}
	if got := detailed["krakozhia/possible-old"]; got.SupersededBy != "krakozhia/speculative-v3" || got.Confirmed {
		t.Fatalf("possible-old supersession = %+v, want unconfirmed krakozhia/speculative-v3", got)
	}

	// 2. Search for "Cobalt legacy protocol":
	// - confirmed-v2 has orthogonal vector and disjoint text, yet must be injected via 1-hop superseder expansion above origin/confirmed-old.
	// - possible-old (0.85x) must outrank confirmed-old (0.65x).
	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormHybrid,
		Text:        "Cobalt legacy protocol",
		QueryVector: vBase,
		Kind:        "doc",
		Limit:       10,
		DedupeDocs:  true,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge superseder injection: %v", err)
	}
	posByDoc := map[string]int{}
	scoreByDoc := map[string]float64{}
	for i, h := range hits {
		posByDoc[h.DocumentID] = i
		scoreByDoc[h.DocumentID] = h.Score
	}
	confirmedV2Pos, hasInjected := posByDoc["krakozhia/confirmed-v2"]
	if !hasInjected {
		t.Fatalf("expected terminal superseder krakozhia/confirmed-v2 injected into hits: %+v", hits)
	}
	if confirmedV2Pos >= posByDoc["krakozhia/origin"] {
		t.Fatalf("injected confirmed-v2 (pos=%d) should rank above superseded origin (pos=%d): %+v",
			confirmedV2Pos, posByDoc["krakozhia/origin"], hits)
	}
	if scoreByDoc["krakozhia/possible-old"] <= scoreByDoc["krakozhia/confirmed-old"] {
		t.Fatalf("possible_supersedes score (%.5f) should exceed confirmed supersedes score (%.5f)",
			scoreByDoc["krakozhia/possible-old"], scoreByDoc["krakozhia/confirmed-old"])
	}

	// 3. Multi-topic document MaxSim: a 6-chunk doc with 5 chunks on topic A (dim 30) and 1 chunk on topic B (dim 31)
	// must find a neighbor on topic B with distance ~0.0 (centroid average would give distance ~0.6+).
	vTopicA := unitVec(1024, 30, 1.0)
	vTopicB := unitVec(1024, 31, 1.0)
	multiChunks := make([]store.ChunkInput, 6)
	for i := range 5 {
		multiChunks[i] = store.ChunkInput{
			Section:   chunk.Section{Index: i, HeadingPath: "Multi > Topic A", Content: "Topic A details."},
			Embedding: vTopicA,
		}
	}
	multiChunks[5] = store.ChunkInput{
		Section:   chunk.Section{Index: 5, HeadingPath: "Multi > Topic B", Content: "Topic B details."},
		Embedding: vTopicB,
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "multi-topic",
		DocType: "spec",
		Title:   "Multi Topic",
		Content: "# Multi Topic\n\nTopic A and Topic B.\n",
		Chunks:  multiChunks,
	}); err != nil {
		t.Fatalf("SaveDocument multi-topic: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "topic-b-peer",
		DocType: "spec",
		Title:   "Topic B Peer",
		Content: "# Topic B Peer\n\nDedicated Topic B doc.\n",
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Topic B Peer", Content: "Dedicated Topic B doc."}, Embedding: vTopicB},
		},
	}); err != nil {
		t.Fatalf("SaveDocument topic-b-peer: %v", err)
	}
	// 4. Active learning on topic B must appear in FindRelated semantic neighbors; rejected learning must not.
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:        "topic-b-active-learning",
		Project:   "krakozhia",
		Category:  "engineering",
		Title:     "Topic B Active Rule",
		Content:   "Follow topic B rule.",
		Status:    "active",
		Embedding: vTopicB,
	}); err != nil {
		t.Fatalf("SaveLearning active: %v", err)
	}
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:        "topic-b-rejected-learning",
		Project:   "krakozhia",
		Category:  "engineering",
		Title:     "Topic B Rejected Rule",
		Content:   "Ignored rule.",
		Status:    "rejected",
		Embedding: vTopicB,
	}); err != nil {
		t.Fatalf("SaveLearning rejected: %v", err)
	}

	rel, err := s.FindRelated(ctx, "doc", "krakozhia/multi-topic", 1, 5)
	if err != nil {
		t.Fatalf("FindRelated multi-topic: %v", err)
	}
	var gotPeerDist *float64
	sawActiveLearning := false
	sawRejectedLearning := false
	for _, n := range rel.SemanticNeighbors {
		switch {
		case n.Kind == "doc" && n.ID == "krakozhia/topic-b-peer":
			gotPeerDist = n.Distance
		case n.Kind == "learning" && n.ID == "topic-b-active-learning":
			sawActiveLearning = true
		case n.Kind == "learning" && n.ID == "topic-b-rejected-learning":
			sawRejectedLearning = true
		}
	}
	if gotPeerDist == nil || *gotPeerDist > 0.05 {
		t.Fatalf("expected topic-b-peer via MaxSim with dist <= 0.05, got dist=%v neighbors=%+v", gotPeerDist, rel.SemanticNeighbors)
	}
	if !sawActiveLearning || sawRejectedLearning {
		t.Fatalf("learnings in FindRelated: active=%v rejected=%v neighbors=%+v", sawActiveLearning, sawRejectedLearning, rel.SemanticNeighbors)
	}

	// 5. Large 45-chunk seed document must not starve doc semantic neighbors in FindRelated.
	vLarge := unitVec(1024, 40, 1.0)
	vNear := make([]float32, 1024)
	vNear[40] = 0.95
	vNear[41] = 0.31225 // cosine distance ~0.05 to vLarge
	largeChunks := make([]store.ChunkInput, 45)
	for i := range 45 {
		largeChunks[i] = store.ChunkInput{
			Section:   chunk.Section{Index: i, HeadingPath: "Large Spec", Content: "Repeated large spec section."},
			Embedding: vLarge,
		}
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "large-seed-doc",
		DocType: "spec",
		Title:   "Large Seed Doc",
		Content: "# Large Seed Doc\n\nRepeated sections.\n",
		Chunks:  largeChunks,
	}); err != nil {
		t.Fatalf("SaveDocument large-seed-doc: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "large-peer-doc",
		DocType: "spec",
		Title:   "Large Peer Doc",
		Content: "# Large Peer Doc\n\nClose semantic neighbor.\n",
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Large Peer Doc", Content: "Close semantic neighbor."}, Embedding: vNear},
		},
	}); err != nil {
		t.Fatalf("SaveDocument large-peer-doc: %v", err)
	}
	relLarge, err := s.FindRelated(ctx, "doc", "krakozhia/large-seed-doc", 1, 5)
	if err != nil {
		t.Fatalf("FindRelated large-seed-doc: %v", err)
	}
	sawLargePeer := false
	for _, n := range relLarge.SemanticNeighbors {
		if n.Kind == "doc" && n.ID == "krakozhia/large-peer-doc" {
			sawLargePeer = true
			break
		}
	}
	if !sawLargePeer {
		t.Fatalf("45-chunk seed starved large-peer-doc from FindRelated semantic neighbors: %+v", relLarge.SemanticNeighbors)
	}

	// 6. Cyclic superseder injection must not inject the cycle partner as an un-superseded active doc.
	for _, d := range []struct {
		name string
		body string
	}{
		{name: "cyc-inj-a", body: "Quartzcycle unique query token."},
		{name: "cyc-inj-b", body: "Disjoint text without matching keywords."},
	} {
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    d.name,
			DocType: "spec",
			Title:   d.name,
			Content: "# " + d.name + "\n\n" + d.body + "\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: d.name, Content: d.body}},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", d.name, err)
		}
	}
	for _, link := range []store.RecordLink{
		{SourceKind: "doc", SourceID: "krakozhia/cyc-inj-a", TargetKind: "doc", TargetID: "krakozhia/cyc-inj-b", Relation: "supersedes"},
		{SourceKind: "doc", SourceID: "krakozhia/cyc-inj-b", TargetKind: "doc", TargetID: "krakozhia/cyc-inj-a", Relation: "supersedes"},
	} {
		if err := s.AddRecordLink(ctx, link); err != nil {
			t.Fatalf("AddRecordLink cycle inj %+v: %v", link, err)
		}
	}
	cycHits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:  store.FormText,
		Text:  "Quartzcycle",
		Kind:  "doc",
		Limit: 5,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge cycle inj: %v", err)
	}
	for _, h := range cycHits {
		if h.DocumentID == "krakozhia/cyc-inj-b" && (h.SupersededBy != "krakozhia/cyc-inj-a" || h.GraphBoosted) {
			t.Fatalf("injected cycle partner cyc-inj-b was treated as active/boosted: %+v", h)
		}
	}

	// 7. AddRecordLink with source="auto" preserves existing manual link source and note.
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc", SourceID: "krakozhia/confirmed-v2",
		TargetKind: "doc", TargetID: "krakozhia/topic-b-peer",
		Relation: "related_to", Source: "manual", Note: "human curated note",
	}); err != nil {
		t.Fatalf("AddRecordLink manual: %v", err)
	}
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc", SourceID: "krakozhia/confirmed-v2",
		TargetKind: "doc", TargetID: "krakozhia/topic-b-peer",
		Relation: "related_to", Source: "auto", Note: "overwriting auto note",
	}); err != nil {
		t.Fatalf("AddRecordLink auto conflict: %v", err)
	}
	curatedLinks, err := s.ListRecordLinks(ctx, "doc", "krakozhia/topic-b-peer")
	if err != nil || len(curatedLinks) != 1 || curatedLinks[0].Source != "manual" || curatedLinks[0].Note != "human curated note" {
		t.Fatalf("manual link overwritten by auto conflict: %+v, err=%v", curatedLinks, err)
	}
}
