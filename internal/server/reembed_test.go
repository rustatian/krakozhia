package server_test

import (
	json "encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestAdminReembedBackfillAndPagination(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()

	vecOld := make([]float32, 1024)
	vecOld[1] = 1.0
	vecNew := make([]float32, 1024)
	vecNew[9] = 1.0

	var embedCalls atomic.Int32
	currentVec := vecOld
	inf := &fakeInference{
		embedFn: func(string) []float32 {
			embedCalls.Add(1)
			return currentVec
		},
	}
	globalRules := store.NewGlobalRuleCache()
	const token = "reembed-secret-token"
	srv := server.New(server.Config{
		Store:       st,
		Inference:   inf,
		GlobalRules: globalRules,
		Token:       token,
		Version:     "test",
	})
	defer srv.Close()
	ts := httptest.NewServer(srv.Handler())
	defer ts.Close()

	// Seed global instructions and warm GlobalRuleCache with vecOld.
	if _, err := st.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD:   "- Always run tests with race detector.\n",
		SourceAgent: "test",
	}); err != nil {
		t.Fatalf("SaveGlobalInstructions: %v", err)
	}
	if _, err := globalRules.Match(ctx, st, inf.EmbedDocuments, vecOld, 0.5, 5); err != nil {
		t.Fatalf("warm GlobalRuleCache: %v", err)
	}
	callsAfterWarm := embedCalls.Load()
	if callsAfterWarm == 0 {
		t.Fatalf("expected GlobalRuleCache warm call to embed global rules")
	}

	// Seed records across all 5 vector tables with vecOld, plus one unembedded closed GitHub item.
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:       "krakozhia",
		Name:          "reembed-spec",
		DocType:       "spec",
		Title:         "Reembed Spec",
		Content:       "# Reembed Spec\n\n## Alpha\nFirst section.\n\n## Beta\nSecond section.\n",
		SkipEnrichDoc: true,
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Reembed Spec > Alpha", Content: "First section."}, Embedding: vecOld},
			{Section: chunk.Section{Index: 1, HeadingPath: "Reembed Spec > Beta", Content: "Second section."}, Embedding: vecOld},
		},
	}); err != nil {
		t.Fatalf("SaveDocument: %v", err)
	}
	if err := st.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          "krakozhia/reembed-note",
		Project:     "krakozhia",
		NoteType:    "reference",
		Name:        "Reembed Note",
		Description: "Note before upgrade",
		Content:     "Old model vector.",
		Embedding:   vecOld,
	}); err != nil {
		t.Fatalf("UpsertNote: %v", err)
	}
	now := time.Now().UTC().Truncate(time.Second)
	if err := st.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}
	if _, err := st.UpsertGitHubItem(ctx, store.GitHubItem{
		ID: "rustatian/krakozhia#issue:10", RepoFullName: "rustatian/krakozhia", Owner: "rustatian",
		Project: "krakozhia", Kind: "issue", Number: 10, State: "open", Title: "Embedded issue",
		Body: "Tracked issue.", URL: "https://github.com/rustatian/krakozhia/issues/10",
		GitHubCreatedAt: now, GitHubUpdatedAt: now,
	}); err != nil {
		t.Fatalf("UpsertGitHubItem #10: %v", err)
	}
	if ok, err := st.UpdateGitHubItemEmbedding(ctx, "rustatian/krakozhia#issue:10", "", vecOld); err != nil || !ok {
		t.Fatalf("UpdateGitHubItemEmbedding #10 = (%v, %v)", ok, err)
	}
	if _, err := st.UpsertGitHubItem(ctx, store.GitHubItem{
		ID: "rustatian/krakozhia#issue:11", RepoFullName: "rustatian/krakozhia", Owner: "rustatian",
		Project: "krakozhia", Kind: "issue", Number: 11, State: "closed", Title: "Unembedded issue",
		Body: "Reconciled issue without embedding.", URL: "https://github.com/rustatian/krakozhia/issues/11",
		GitHubCreatedAt: now, GitHubUpdatedAt: now,
	}); err != nil {
		t.Fatalf("UpsertGitHubItem #11: %v", err)
	}
	if _, err := st.SaveLearning(ctx, store.SaveLearningInput{
		ID:        "reembed-learning",
		Category:  "engineering",
		Title:     "Reembed Learning",
		Content:   "Always test vector backfill.",
		Status:    store.LearningStatusActive,
		Embedding: vecOld,
	}); err != nil {
		t.Fatalf("SaveLearning: %v", err)
	}
	if _, err := st.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "reembed-res",
		Title:      "Reembed Guide",
		URL:        "https://example.com/reembed",
		WhenToRead: "When upgrading embedding models",
		Notes:      "Vector upgrade checklist.",
		Embedding:  vecOld,
	}); err != nil {
		t.Fatalf("SaveResource: %v", err)
	}

	// Switch fake inference output to vecNew.
	currentVec = vecNew

	// Invalid target returns 400.
	code, body := doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/admin/reembed", map[string]any{
		"target": "bogus",
	})
	if code != http.StatusBadRequest {
		t.Fatalf("invalid target status = %d (%s), want 400", code, body)
	}

	// Paginated chunks backfill (batch_size=1) steps cleanly across both chunks.
	var chunkPages []api.ReembedTableResult
	after := ""
	for range 5 {
		code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/admin/reembed", map[string]any{
			"target":     "chunks",
			"after_id":   after,
			"batch_size": 1,
		})
		if code != http.StatusOK {
			t.Fatalf("paginated chunks status = %d (%s)", code, body)
		}
		var resp api.ReembedResponse
		if err := json.Unmarshal(body, &resp); err != nil {
			t.Fatalf("decode chunks response: %v", err)
		}
		if len(resp.Results) != 1 {
			t.Fatalf("expected 1 result, got %+v", resp)
		}
		chunkPages = append(chunkPages, resp.Results[0])
		if resp.Results[0].Done {
			break
		}
		after = resp.Results[0].NextAfterID
	}
	totalChunkUpdated := 0
	for _, p := range chunkPages {
		totalChunkUpdated += p.Updated
	}
	if totalChunkUpdated != 2 {
		t.Fatalf("paginated chunk updated = %d (pages=%+v), want 2", totalChunkUpdated, chunkPages)
	}

	// Full one-shot backfill refreshes all 5 tables and resets GlobalRuleCache.
	code, body = doAuthedJSON(t, ts.URL, token, http.MethodPost, "/api/v1/admin/reembed", nil)
	if code != http.StatusOK {
		t.Fatalf("full reembed status = %d (%s)", code, body)
	}
	var fullResp api.ReembedResponse
	if err := json.Unmarshal(body, &fullResp); err != nil {
		t.Fatalf("decode full response: %v", err)
	}
	if !fullResp.GlobalRulesReset || len(fullResp.Results) != 5 {
		t.Fatalf("unexpected full response: %+v", fullResp)
	}
	gotUpdated := map[api.ReembedTarget]int{}
	for _, r := range fullResp.Results {
		if !r.Done {
			t.Fatalf("expected Done=true for %+v", r)
		}
		gotUpdated[r.Target] = r.Updated
	}
	if gotUpdated[api.ReembedTargetChunks] != 2 ||
		gotUpdated[api.ReembedTargetNotes] != 1 ||
		gotUpdated[api.ReembedTargetGitHub] != 1 ||
		gotUpdated[api.ReembedTargetLearnings] != 1 ||
		gotUpdated[api.ReembedTargetResources] != 1 {
		t.Fatalf("reembed counts = %+v, want chunks=2 notes=1 github=1 learnings=1 resources=1", gotUpdated)
	}

	// GlobalRuleCache was invalidated, so matching against vecNew triggers fresh rule embedding.
	callsBeforeMatch := embedCalls.Load()
	matches, err := globalRules.Match(ctx, st, inf.EmbedDocuments, vecNew, 0.05, 5)
	if err != nil {
		t.Fatalf("GlobalRuleCache.Match after reset: %v", err)
	}
	if embedCalls.Load() <= callsBeforeMatch || len(matches) != 1 {
		t.Fatalf("expected GlobalRuleCache re-embed on match after reset, calls=%d->%d matches=%+v", callsBeforeMatch, embedCalls.Load(), matches)
	}

	// Vector search matches vecNew across doc, note, github, learning, and resource, and never revives #11.
	for _, kind := range []string{"doc", "note", "github", "learning", "resource"} {
		hits, err := st.SearchKnowledge(ctx, store.SearchQuery{
			Form:        store.FormVector,
			QueryVector: vecNew,
			Kind:        kind,
			Limit:       5,
		})
		if err != nil {
			t.Fatalf("SearchKnowledge(%s): %v", kind, err)
		}
		if len(hits) == 0 || hits[0].Distance == nil || *hits[0].Distance > 0.01 {
			t.Fatalf("SearchKnowledge(%s) after reembed = %+v, want near-zero distance to vecNew", kind, hits)
		}
		if kind == "github" && len(hits) != 1 {
			t.Fatalf("expected only embedded github item #10 matched, got %+v", hits)
		}
	}

	// Unconfigured inference returns 503.
	noInfSrv := server.New(server.Config{Store: st, Token: token})
	defer noInfSrv.Close()
	noInfTS := httptest.NewServer(noInfSrv.Handler())
	defer noInfTS.Close()
	code, body = doAuthedJSON(t, noInfTS.URL, token, http.MethodPost, "/api/v1/admin/reembed", nil)
	if code != http.StatusServiceUnavailable || !strings.Contains(string(body), "inference") {
		t.Fatalf("no-inf reembed = %d (%s), want 503", code, body)
	}
}
