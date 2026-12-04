package store_test

import (
	"fmt"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestBM25IDFAndLengthNormalization(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	if !s.BM25Enabled() {
		t.Skip("pg_textsearch BM25 extension is not enabled on KRAKOZHIA_TEST_DSN")
	}

	// Five background docs containing common term "pipeline" so its IDF stays low.
	for i := range 5 {
		name := fmt.Sprintf("bg-pipe-%d", i)
		body := fmt.Sprintf("Background pipeline note number %d describing batch scheduler steps.", i)
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    name,
			DocType: "spec",
			Title:   "Background Note",
			Content: "# Background Note\n\n" + body + "\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: "Background Note", Content: body}},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", name, err)
		}
	}

	filler := strings.Repeat("general operational prose without specific symbols ", 28)
	seedDocs := []struct {
		name  string
		title string
		body  string
	}{
		{
			name:  "spam-common",
			title: "Batch Runner",
			body:  "pipeline pipeline pipeline pipeline pipeline pipeline runner status.",
		},
		{
			name:  "rare-term",
			title: "Consensus Note",
			body:  "pipeline quorum coordination checkpoint.",
		},
		{
			name:  "concise-wal",
			title: "Storage Flush",
			body:  "wal_sync flushes dirty buffers to disk.",
		},
		{
			name:  "verbose-wal",
			title: "Storage Flush",
			body:  filler + "wal_sync flushes dirty buffers to disk.",
		},
	}
	for _, d := range seedDocs {
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    d.name,
			DocType: "spec",
			Title:   d.title,
			Content: "# " + d.title + "\n\n" + d.body + "\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: d.title, Content: d.body}},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", d.name, err)
		}
	}

	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          "krakozhia/bm25-note",
		Project:     "krakozhia",
		NoteType:    "reference",
		Name:        "Block-Max WAND",
		Description: "PostgreSQL BM25 index notes",
		Content:     "pg_textsearch uses Block-Max WAND over compressed inverted segments.",
	}); err != nil {
		t.Fatalf("UpsertNote: %v", err)
	}

	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "bm25-learning",
		Project:  "krakozhia",
		Category: "engineering",
		Title:    "Prefer BM25 ranking",
		Content:  "Use Okapi BM25 for lexical saturation and length normalization.",
		Status:   "active",
	}); err != nil {
		t.Fatalf("SaveLearning: %v", err)
	}

	cases := []struct {
		name      string
		query     store.SearchQuery
		wantTopID string
		wantEmpty bool
	}{
		{
			name: "rare IDF term outranks repeated common term",
			query: store.SearchQuery{
				Form:  store.FormText,
				Text:  "pipeline quorum",
				Kind:  "doc",
				Limit: 5,
			},
			wantTopID: "krakozhia/rare-term#0",
		},
		{
			name: "concise chunk outranks verbose filler via length normalization",
			query: store.SearchQuery{
				Form:  store.FormText,
				Text:  "wal_sync",
				Kind:  "doc",
				Limit: 5,
			},
			wantTopID: "krakozhia/concise-wal#0",
		},
		{
			name: "stopwords-only query returns zero hits without error",
			query: store.SearchQuery{
				Form:  store.FormText,
				Text:  "the and of",
				Kind:  "doc",
				Limit: 5,
			},
			wantEmpty: true,
		},
		{
			name: "note BM25 search returns positive bounded TextScore",
			query: store.SearchQuery{
				Form:  store.FormText,
				Text:  "Block-Max WAND segments",
				Kind:  "note",
				Limit: 5,
			},
			wantTopID: "krakozhia/bm25-note",
		},
		{
			name: "learning BM25 search returns active learning",
			query: store.SearchQuery{
				Form:  store.FormText,
				Text:  "Okapi saturation",
				Kind:  "learning",
				Limit: 5,
			},
			wantTopID: "bm25-learning",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			hits, err := s.SearchKnowledge(ctx, tc.query)
			if err != nil {
				t.Fatalf("SearchKnowledge: %v", err)
			}
			if tc.wantEmpty {
				if len(hits) != 0 {
					t.Fatalf("expected 0 hits, got %+v", hits)
				}
				return
			}
			if len(hits) == 0 {
				t.Fatalf("expected at least 1 hit, got 0")
			}
			if hits[0].ID != tc.wantTopID {
				t.Fatalf("top hit = %q (score=%.4f), want %q (all=%+v)", hits[0].ID, hits[0].Score, tc.wantTopID, hits)
			}
			if hits[0].TextScore == nil || *hits[0].TextScore <= 0 || *hits[0].TextScore >= 1.0 {
				t.Fatalf("expected TextScore in (0, 1), got %v", hits[0].TextScore)
			}
		})
	}
}
