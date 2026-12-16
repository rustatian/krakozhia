package store

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/chunk"
)

func openInternalTestStore(t *testing.T) (*Store, string) {
	t.Helper()
	dsn := os.Getenv("KRAKOZHIA_TEST_DSN")
	if dsn == "" {
		t.Skip("KRAKOZHIA_TEST_DSN is not set")
	}

	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()

	var raw [6]byte
	if _, err := rand.Read(raw[:]); err != nil {
		t.Fatalf("rand: %v", err)
	}
	schema := "krakozhia_int_" + hex.EncodeToString(raw[:])

	adminStore, err := Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		adminStore.Close()
		t.Fatalf("create schema %s: %v", schema, err)
	}
	t.Cleanup(func() {
		cleanCtx, cleanCancel := context.WithTimeout(context.WithoutCancel(t.Context()), 15*time.Second)
		defer cleanCancel()
		_ = adminStore.Exec(cleanCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
	})

	s, err := OpenWithSearchPath(ctx, dsn, schema+",public")
	if err != nil {
		t.Fatalf("OpenWithSearchPath: %v", err)
	}
	t.Cleanup(s.Close)

	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	return s, schema
}

func TestVectorHNSWIndexesAndIterativeScan(t *testing.T) {
	s, schema := openInternalTestStore(t)
	ctx := t.Context()

	wantIndexes := []string{
		"chunks_embedding_hnsw_idx",
		"notes_embedding_hnsw_idx",
		"github_items_embedding_hnsw_idx",
		"learnings_embedding_hnsw_idx",
		"resources_embedding_hnsw_idx",
	}
	for _, idxName := range wantIndexes {
		var indexDef string
		err := s.pool.QueryRow(ctx, `
			SELECT indexdef
			FROM pg_indexes
			WHERE schemaname = $1 AND indexname = $2`, schema, idxName).Scan(&indexDef)
		if err != nil {
			t.Fatalf("missing index %s: %v", idxName, err)
		}
		if !strings.Contains(strings.ToLower(indexDef), "using hnsw") {
			t.Fatalf("index %s definition %q does not use hnsw", idxName, indexDef)
		}
	}

	// Verify session-level iterative scan GUC is enabled on pooled connections.
	var iterScan string
	if err := s.pool.QueryRow(ctx, `SELECT '[1,2]'::vector IS NOT NULL`).Scan(new(bool)); err != nil {
		t.Fatalf("load vector library: %v", err)
	}
	if err := s.pool.QueryRow(ctx, `SHOW hnsw.iterative_scan`).Scan(&iterScan); err != nil {
		t.Fatalf("SHOW hnsw.iterative_scan: %v", err)
	}
	if iterScan != "relaxed_order" {
		t.Fatalf("hnsw.iterative_scan = %q, want relaxed_order", iterScan)
	}
}

func TestShouldRunTrigram(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		query    string
		ftsCount int
		limit    int
		want     bool
	}{
		{
			name:     "skips trigram for normal multi-word query with sufficient FTS hits",
			query:    "pgvector HNSW index search latency",
			ftsCount: 10,
			limit:    10,
			want:     false,
		},
		{
			name:     "skips trigram for single plain word when FTS already filled limit",
			query:    "pgvector",
			ftsCount: 10,
			limit:    10,
			want:     false,
		},
		{
			name:     "runs trigram when FTS under-fills limit for typo rescue",
			query:    "Kestrl",
			ftsCount: 0,
			limit:    5,
			want:     true,
		},
		{
			name:     "runs trigram for snake_case identifier even when FTS filled limit",
			query:    "advisory_xact",
			ftsCount: 10,
			limit:    5,
			want:     true,
		},
		{
			name:     "runs trigram for camelCase symbol even when FTS filled limit",
			query:    "SearchKnowledge",
			ftsCount: 10,
			limit:    5,
			want:     true,
		},
		{
			name:     "skips queries shorter than 3 runes",
			query:    "go",
			ftsCount: 0,
			limit:    5,
			want:     false,
		},
		{
			name:     "skips long natural language prompts over 64 runes",
			query:    "please explain how krakozhia handles PostgreSQL hybrid retrieval across projects",
			ftsCount: 0,
			limit:    5,
			want:     false,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := shouldRunTrigram(tc.query, tc.ftsCount, tc.limit); got != tc.want {
				t.Fatalf("shouldRunTrigram(%q, %d, %d) = %v, want %v", tc.query, tc.ftsCount, tc.limit, got, tc.want)
			}
		})
	}
}

func TestSearchLexicalCoveragePhraseAndCrossKindFairness(t *testing.T) {
	s, _ := openInternalTestStore(t)
	ctx := t.Context()

	// 1. Multi-term coverage: matching all 5 terms must outrank repeating 2 common terms 30 times.
	if _, err := s.SaveDocument(ctx, SaveDocumentInput{
		Project: "krakozhia",
		Name:    "search-index-spam",
		DocType: "report",
		Title:   "Search Index Notes",
		Content: "# Search Index Notes\n\n" + strings.Repeat("search index ", 30) + "\n",
		Chunks: []ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Search Index Notes", Content: strings.Repeat("search index ", 30)}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument spam: %v", err)
	}
	if _, err := s.SaveDocument(ctx, SaveDocumentInput{
		Project: "krakozhia",
		Name:    "pgvector-hnsw-latency",
		DocType: "spec",
		Title:   "Storage Latency",
		Content: "# Storage Latency\n\nTuning pgvector HNSW index search latency in PostgreSQL.\n",
		Chunks: []ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Storage Latency", Content: "Tuning pgvector HNSW index search latency in PostgreSQL."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument match: %v", err)
	}

	hits, err := s.SearchKnowledge(ctx, SearchQuery{
		Form:  FormText,
		Text:  "pgvector HNSW index search latency",
		Kind:  "doc",
		Limit: 5,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge coverage: %v", err)
	}
	if len(hits) != 2 {
		t.Fatalf("coverage hits len = %d, want 2: %+v", len(hits), hits)
	}
	if hits[0].DocumentID != "krakozhia/pgvector-hnsw-latency" {
		t.Fatalf("top hit = %q (text=%.3f), want krakozhia/pgvector-hnsw-latency; second=%q (text=%.3f)",
			hits[0].DocumentID, *hits[0].TextScore, hits[1].DocumentID, *hits[1].TextScore)
	}
	if *hits[0].TextScore < 0.70 {
		t.Fatalf("full 5-term match text_score = %.3f, want >= 0.70", *hits[0].TextScore)
	}
	if *hits[1].TextScore >= 0.50 {
		t.Fatalf("2-of-5 repeated-term spam text_score = %.3f, want < 0.50", *hits[1].TextScore)
	}

	// 2. Adjacent phrase match outranks separated terms of equal length.
	if _, err := s.SaveDocument(ctx, SaveDocumentInput{
		Project: "krakozhia",
		Name:    "phrase-split",
		DocType: "spec",
		Title:   "Alpha Spec",
		Content: "# Alpha Spec\n\nQuasar handles storage and layout before beacon starts.\n",
		Chunks: []ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Alpha Spec", Content: "Quasar handles storage and layout before beacon starts."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument phrase-split: %v", err)
	}
	if _, err := s.SaveDocument(ctx, SaveDocumentInput{
		Project: "krakozhia",
		Name:    "phrase-exact",
		DocType: "spec",
		Title:   "Alpha Spec",
		Content: "# Alpha Spec\n\nQuasar beacon handles storage and layout before starts.\n",
		Chunks: []ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Alpha Spec", Content: "Quasar beacon handles storage and layout before starts."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument phrase-exact: %v", err)
	}
	phraseHits, err := s.SearchKnowledge(ctx, SearchQuery{
		Form:  FormText,
		Text:  "quasar beacon",
		Kind:  "doc",
		Limit: 5,
	})
	if err != nil || len(phraseHits) != 2 {
		t.Fatalf("phrase hits = %+v, err=%v", phraseHits, err)
	}
	if phraseHits[0].DocumentID != "krakozhia/phrase-exact" || *phraseHits[0].TextScore <= *phraseHits[1].TextScore {
		t.Fatalf("expected adjacent phrase match first, got %+v", phraseHits)
	}

	// 3. Cross-kind fairness: doc and note with identical title and body produce scores within 10% of each other.
	if _, err := s.SaveDocument(ctx, SaveDocumentInput{
		Project: "krakozhia",
		Name:    "fair-doc",
		DocType: "spec",
		Title:   "Obsidian Snapshot Policy",
		Content: "# Obsidian Snapshot Policy\n\nObsidian snapshot retention policy for local replicas.\n",
		Chunks: []ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Obsidian Snapshot Policy", Content: "Obsidian snapshot retention policy for local replicas."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument fair-doc: %v", err)
	}
	if err := s.UpsertNote(ctx, UpsertNoteInput{
		ID:          "krakozhia/fair-note",
		Project:     "krakozhia",
		NoteType:    "reference",
		Name:        "Obsidian Snapshot Policy",
		Description: "Obsidian snapshot retention policy",
		Content:     "Obsidian snapshot retention policy for local replicas.",
	}); err != nil {
		t.Fatalf("UpsertNote fair-note: %v", err)
	}
	fairHits, err := s.SearchKnowledge(ctx, SearchQuery{
		Form:  FormText,
		Text:  "obsidian snapshot policy",
		Limit: 5,
	})
	if err != nil || len(fairHits) != 2 {
		t.Fatalf("fairness hits = %+v, err=%v", fairHits, err)
	}
	ratio := *fairHits[0].TextScore / *fairHits[1].TextScore
	if ratio > 1.15 {
		t.Fatalf("cross-kind FTS score ratio = %.3f (top=%s %.3f, second=%s %.3f), want <= 1.15",
			ratio, fairHits[0].Kind, *fairHits[0].TextScore, fairHits[1].Kind, *fairHits[1].TextScore)
	}
}

func TestSearchPerDocChunkPoolCap(t *testing.T) {
	s, _ := openInternalTestStore(t)
	ctx := t.Context()

	vec := make([]float32, 1024)
	vec[7] = 1.0
	bigChunks := make([]ChunkInput, 12)
	for i := range 12 {
		bigChunks[i] = ChunkInput{
			Section:   chunk.Section{Index: i, HeadingPath: fmt.Sprintf("Big Doc > Part %d", i), Content: "Vortex pipeline tuning details."},
			Embedding: vec,
		}
	}
	if _, err := s.SaveDocument(ctx, SaveDocumentInput{
		Project: "krakozhia",
		Name:    "big-doc",
		DocType: "spec",
		Title:   "Big Doc",
		Content: "# Big Doc\n\nVortex pipeline tuning details.\n",
		Chunks:  bigChunks,
	}); err != nil {
		t.Fatalf("SaveDocument big-doc: %v", err)
	}
	vec2 := make([]float32, 1024)
	vec2[7] = 0.98
	vec2[8] = 0.198997
	if _, err := s.SaveDocument(ctx, SaveDocumentInput{
		Project: "krakozhia",
		Name:    "second-doc",
		DocType: "spec",
		Title:   "Second Doc",
		Content: "# Second Doc\n\nVortex pipeline tuning summary.\n",
		Chunks: []ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Second Doc", Content: "Vortex pipeline tuning summary."}, Embedding: vec2},
		},
	}); err != nil {
		t.Fatalf("SaveDocument second-doc: %v", err)
	}

	hits, err := s.SearchKnowledge(ctx, SearchQuery{
		Form:        FormHybrid,
		Text:        "vortex pipeline tuning",
		QueryVector: vec,
		Kind:        "doc",
		Limit:       5,
		DedupeDocs:  false,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge pool cap: %v", err)
	}
	bigCount := 0
	sawSecond := false
	for _, h := range hits {
		switch h.DocumentID {
		case "krakozhia/big-doc":
			bigCount++
		case "krakozhia/second-doc":
			sawSecond = true
		}
	}
	if bigCount > maxChunksPerDocInPool {
		t.Fatalf("big-doc contributed %d chunks, want <= %d", bigCount, maxChunksPerDocInPool)
	}
	if !sawSecond {
		t.Fatalf("second-doc was crowded out by big-doc chunks: %+v", hits)
	}
}

func TestFirstSearchErrorPreservesRootCause(t *testing.T) {
	t.Parallel()

	dbErr := errors.New("fts query failed")
	cases := []struct {
		name      string
		cancelErr error
		vecErr    error
		textErr   error
		want      error
	}{
		{
			name:      "searchFTS failure is not masked by canceled searchVector",
			cancelErr: dbErr,
			vecErr:    context.Canceled,
			textErr:   dbErr,
			want:      dbErr,
		},
		{
			name:      "searchVector failure wins when searchFTS cancels",
			cancelErr: dbErr,
			vecErr:    dbErr,
			textErr:   context.Canceled,
			want:      dbErr,
		},
		{
			name:    "both nil returns nil",
			vecErr:  nil,
			textErr: nil,
			want:    nil,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			parent := t.Context()
			searchCtx, cancel := context.WithCancelCause(parent)
			if tc.cancelErr != nil {
				cancel(tc.cancelErr)
			} else {
				defer cancel(nil)
			}
			got := firstSearchError(parent, searchCtx, tc.vecErr, tc.textErr)
			if !errors.Is(got, tc.want) {
				t.Fatalf("firstSearchError() = %v, want %v", got, tc.want)
			}
		})
	}
}
