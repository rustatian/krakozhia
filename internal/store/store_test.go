package store_test

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"math"
	"net/url"
	"os"
	"slices"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestComputeRRF(t *testing.T) {
	t.Parallel()

	// RRF(rank) = 1 / (60 + rank), 1-based rank.
	wantBoth := 1.0/61.0 + 1.0/62.0
	wantVecOnly := 1.0 / 63.0
	wantTextOnly := 1.0 / 61.0

	cases := []struct {
		name     string
		vecRank  int
		textRank int
		want     float64
	}{
		{name: "both ranks present", vecRank: 1, textRank: 2, want: wantBoth},
		{name: "vector rank only", vecRank: 3, textRank: 0, want: wantVecOnly},
		{name: "text rank only", vecRank: 0, textRank: 1, want: wantTextOnly},
		{name: "neither rank", vecRank: 0, textRank: 0, want: 0},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := store.ComputeRRF(tc.vecRank, tc.textRank)
			if math.Abs(got-tc.want) > 1e-12 {
				t.Fatalf("ComputeRRF(%d, %d) = %.12f, want %.12f", tc.vecRank, tc.textRank, got, tc.want)
			}
		})
	}
}

func TestComputeRecencyWeight(t *testing.T) {
	t.Parallel()

	now := time.Date(2026, 11, 28, 12, 0, 0, 0, time.UTC)
	cases := []struct {
		name      string
		updatedAt time.Time
		want      float64
	}{
		{name: "same timestamp has weight 1.0", updatedAt: now, want: 1.0},
		{name: "same-day timestamp stays 1.0", updatedAt: now.Add(-12 * time.Hour), want: 1.0},
		{name: "future timestamp clamped to 1.0", updatedAt: now.Add(24 * time.Hour), want: 1.0},
		{name: "zero timestamp defaults to 1.0", updatedAt: time.Time{}, want: 1.0},
		{name: "60 days old decays to 0.70 + 0.30*exp(-1)", updatedAt: now.Add(-60 * 24 * time.Hour), want: 0.70 + 0.30*math.Exp(-1)},
		{name: "360 days old approaches 0.70 floor", updatedAt: now.Add(-360 * 24 * time.Hour), want: 0.70 + 0.30*math.Exp(-6)},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := store.ComputeRecencyWeight(tc.updatedAt, now)
			if math.Abs(got-tc.want) > 1e-12 {
				t.Fatalf("ComputeRecencyWeight() = %.12f, want %.12f", got, tc.want)
			}
		})
	}
}

func TestValidateBenchmarkInput(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		in      store.RecordBenchmarkInput
		wantErr bool
	}{
		{
			name: "valid baseline",
			in: store.RecordBenchmarkInput{
				Project: "krakozhia",
				Suite:   "recall",
				Metric:  "p95_ms",
				Value:   42.5,
				Unit:    "ms",
				Status:  "baseline",
			},
		},
		{
			name: "missing metric",
			in: store.RecordBenchmarkInput{
				Project: "krakozhia",
				Suite:   "recall",
				Value:   10,
				Unit:    "ms",
				Status:  "info",
			},
			wantErr: true,
		},
		{
			name: "invalid status",
			in: store.RecordBenchmarkInput{
				Project: "krakozhia",
				Suite:   "recall",
				Metric:  "p95_ms",
				Value:   10,
				Unit:    "ms",
				Status:  "broken",
			},
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := store.ValidateBenchmarkInput(tc.in)
			if (err != nil) != tc.wantErr {
				t.Fatalf("ValidateBenchmarkInput() err = %v, wantErr %v", err, tc.wantErr)
			}
		})
	}
}

func unitVec(dim, hot int, val float32) []float32 {
	v := make([]float32, dim)
	v[hot] = val
	return v
}

func openTestStore(t *testing.T) *store.Store {
	t.Helper()
	dsn := os.Getenv("KRAKOZHIA_TEST_DSN")
	if dsn == "" {
		t.Skip("KRAKOZHIA_TEST_DSN is not set")
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	var raw [6]byte
	if _, err := rand.Read(raw[:]); err != nil {
		t.Fatalf("rand: %v", err)
	}
	schema := "krakozhia_test_" + hex.EncodeToString(raw[:])

	adminStore, err := store.Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		adminStore.Close()
		t.Fatalf("create schema %s: %v", schema, err)
	}
	t.Cleanup(func() {
		cleanCtx, cleanCancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cleanCancel()
		_ = adminStore.Exec(cleanCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
	})

	s, err := store.OpenWithSearchPath(ctx, dsn, schema+",public")
	if err != nil {
		t.Fatalf("OpenWithSearchPath: %v", err)
	}
	t.Cleanup(s.Close)

	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	// Verify second Migrate call is idempotent.
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("second Migrate: %v", err)
	}
	return s
}

func TestStoreDocumentsNotesBenchmarksSearchAndJobs(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()

	// 1. Secret scanner blocks document save before writing.
	_, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "leaked",
		DocType: "spec",
		Content: "# Secret\n\ntoken=" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\n",
	})
	var secErr *secrets.FindingsError
	if !errors.As(err, &secErr) || len(secErr.Findings) != 1 {
		t.Fatalf("expected FindingsError, got %v", err)
	}

	// 2. Save document revision 1 with two sections.
	v0 := unitVec(1024, 0, 1.0)
	v1 := unitVec(1024, 1, 1.0)
	docRes, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:     "krakozhia",
		Name:        "vector-design",
		DocType:     "spec",
		Title:       "Vector Design",
		Content:     "# Vector Design\n\n## Storage\nPostgreSQL with pgvector extension 0.8.7.\n\n## Retrieval\nHybrid exact cosine and tsvector.\n",
		SourceAgent: "claude",
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Vector Design > Storage", Content: "PostgreSQL with pgvector extension 0.8.7."}, Embedding: v0},
			{Section: chunk.Section{Index: 1, HeadingPath: "Vector Design > Retrieval", Content: "Hybrid exact cosine and tsvector."}, Embedding: v1},
		},
	})
	if err != nil {
		t.Fatalf("SaveDocument rev1: %v", err)
	}
	if docRes.Revision != 1 || docRes.ChunkCount != 2 {
		t.Fatalf("unexpected SaveDocument rev1 result: %+v", docRes)
	}

	// Unchanged content skips new revision.
	docSame, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:     "krakozhia",
		Name:        "vector-design",
		DocType:     "spec",
		Title:       "Vector Design",
		Content:     "# Vector Design\n\n## Storage\nPostgreSQL with pgvector extension 0.8.7.\n\n## Retrieval\nHybrid exact cosine and tsvector.\n",
		SourceAgent: "claude",
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Vector Design > Storage", Content: "PostgreSQL with pgvector extension 0.8.7."}, Embedding: v0},
			{Section: chunk.Section{Index: 1, HeadingPath: "Vector Design > Retrieval", Content: "Hybrid exact cosine and tsvector."}, Embedding: v1},
		},
	})
	if err != nil || docSame.Revision != 1 {
		t.Fatalf("unchanged SaveDocument = %+v, %v; want Revision 1", docSame, err)
	}

	// Revision 2 shrinks to 1 section; stale chunk 1 must be removed.
	docRev2, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:     "krakozhia",
		Name:        "vector-design",
		DocType:     "spec",
		Title:       "Vector Design",
		Content:     "# Vector Design\n\n## Storage\nPostgreSQL 18.7 with pgvector 0.8.7 and exact scan.\n",
		SourceAgent: "codex",
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Vector Design > Storage", Content: "PostgreSQL 18.7 with pgvector 0.8.7 and exact scan."}, Embedding: v0},
		},
	})
	if err != nil || docRev2.Revision != 2 || docRev2.ChunkCount != 1 {
		t.Fatalf("SaveDocument rev2 = %+v, %v", docRev2, err)
	}

	gotRev1, err := s.GetDocument(ctx, "krakozhia/vector-design", 1)
	if err != nil || gotRev1.Revision != 1 {
		t.Fatalf("GetDocument rev1 = %+v, %v", gotRev1, err)
	}
	gotCur, err := s.GetDocument(ctx, "krakozhia/vector-design", 0)
	if err != nil || gotCur.Revision != 2 {
		t.Fatalf("GetDocument current = %+v, %v", gotCur, err)
	}
	docs, err := s.ListDocuments(ctx, "krakozhia", "spec", 10)
	if err != nil || len(docs) != 1 || docs[0].ID != "krakozhia/vector-design" {
		t.Fatalf("ListDocuments = %+v, %v", docs, err)
	}

	// 3. Notes upsert, list hashes, and delete.
	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          "infra/pgvector-note",
		Project:     "infra",
		NoteType:    "reference",
		Name:        "pgvector on app-db",
		Description: "app-db bundles pgvector 0.8.7",
		Content:     "Database krakozhia enables vector 0.8.7 on CloudNativePG.",
		SourceAgent: "claude",
		Embedding:   unitVec(1024, 2, 1.0),
	}); err != nil {
		t.Fatalf("UpsertNote: %v", err)
	}
	hashes, err := s.ListNoteHashes(ctx)
	if err != nil || len(hashes["infra/pgvector-note"]) != 64 {
		t.Fatalf("ListNoteHashes = %+v, %v", hashes, err)
	}

	// 4. Hybrid search across docs and notes, with project exclusion and doc deduplication.
	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:               store.FormHybrid,
		Text:               "pgvector 0.8.7",
		QueryVector:        v0,
		ExcludeNoteProject: "other-project",
		Limit:              10,
		DedupeDocs:         true,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge: %v", err)
	}
	if len(hits) != 2 {
		t.Fatalf("expected 2 hits (1 doc chunk + 1 note), got %d: %+v", len(hits), hits)
	}
	if hits[0].Kind != "doc" || hits[0].ID != "krakozhia/vector-design#0" {
		t.Fatalf("expected top hit to be krakozhia/vector-design#0, got %+v", hits[0])
	}

	// Excluding infra notes hides infra/pgvector-note.
	docOnlyHits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:               store.FormText,
		Text:               "pgvector",
		ExcludeNoteProject: "infra",
		Limit:              10,
	})
	if err != nil || len(docOnlyHits) != 1 || docOnlyHits[0].Kind != "doc" {
		t.Fatalf("SearchKnowledge ExcludeNoteProject = %+v, %v", docOnlyHits, err)
	}

	// 5. Benchmarks: baseline + derived delta_pct + compare + latest.
	baseBench, err := s.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project:   "krakozhia",
		Suite:     "recall",
		Metric:    "p95_ms",
		Value:     500.0,
		Unit:      "ms",
		GitCommit: "abc1111",
		Branch:    "main",
		Status:    "baseline",
	})
	if err != nil {
		t.Fatalf("RecordBenchmark baseline: %v", err)
	}
	improvedBench, err := s.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project:    "krakozhia",
		Suite:      "recall",
		Metric:     "p95_ms",
		Value:      50.0,
		Unit:       "ms",
		BaselineID: &baseBench.ID,
		GitCommit:  "def2222",
		Branch:     "feat/pgvector",
		Status:     "kept",
		DocumentID: &docRes.ID,
	})
	if err != nil {
		t.Fatalf("RecordBenchmark kept: %v", err)
	}
	if improvedBench.DeltaPct == nil || math.Abs(*improvedBench.DeltaPct-(-90.0)) > 1e-9 {
		t.Fatalf("DeltaPct = %v, want -90.0", improvedBench.DeltaPct)
	}

	latest, err := s.QueryBenchmarks(ctx, store.BenchmarkFilter{Project: "krakozhia", LatestOnly: true, Limit: 10})
	if err != nil || len(latest) != 1 || latest[0].ID != improvedBench.ID {
		t.Fatalf("QueryBenchmarks latest = %+v, %v", latest, err)
	}
	cmp, err := s.CompareBenchmarks(ctx, "krakozhia", "recall", "p95_ms", 10)
	if err != nil || len(cmp) != 2 {
		t.Fatalf("CompareBenchmarks = %+v, %v", cmp, err)
	}

	// 6. Enrichment job lifecycle & updates.
	job, err := s.ClaimNextJob(ctx)
	if err != nil || job == nil {
		t.Fatalf("ClaimNextJob = %+v, %v", job, err)
	}
	if err := s.CompleteJob(ctx, job.ID, job.LeaseOwner, job.Attempts); err != nil {
		t.Fatalf("CompleteJob: %v", err)
	}
	if ok, err := s.UpdateDocumentEnrichment(ctx, "krakozhia/vector-design", 0, "Summary text.", []string{"postgres", "pgvector"}); err != nil || !ok {
		t.Fatalf("UpdateDocumentEnrichment: ok=%v err=%v", ok, err)
	}
	if ok, err := s.UpdateChunkEnrichment(ctx, "krakozhia/vector-design#0", 0, "Context prefix.", v0); err != nil || !ok {
		t.Fatalf("UpdateChunkEnrichment: ok=%v err=%v", ok, err)
	}
	if err := s.UpsertProjectBrief(ctx, "krakozhia", "# Brief\nUses pgvector.", "hash123"); err != nil {
		t.Fatalf("UpsertProjectBrief: %v", err)
	}
	brief, err := s.GetProjectBrief(ctx, "krakozhia")
	if err != nil || brief.BriefMD != "# Brief\nUses pgvector." {
		t.Fatalf("GetProjectBrief = %+v, %v", brief, err)
	}
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc",
		SourceID:   "krakozhia/vector-design",
		TargetKind: "note",
		TargetID:   "infra/pgvector-note",
		Relation:   "supersedes",
		Note:       "Doc replaces initial note.",
	}); err != nil {
		t.Fatalf("AddRecordLink: %v", err)
	}

	gotEnriched, err := s.GetDocument(ctx, "krakozhia/vector-design", 0)
	if err != nil || gotEnriched.Summary != "Summary text." || !slices.Equal(gotEnriched.Tags, []string{"postgres", "pgvector"}) {
		t.Fatalf("enriched doc = %+v, %v", gotEnriched, err)
	}
	chunks, err := s.ListChunks(ctx, "krakozhia/vector-design")
	if err != nil || len(chunks) != 1 || chunks[0].ContextPrefix != "Context prefix." {
		t.Fatalf("ListChunks = %+v, %v", chunks, err)
	}
	notes, err := s.ListNotes(ctx, "infra", "", 10)
	if err != nil || len(notes) != 1 || notes[0].ID != "infra/pgvector-note" {
		t.Fatalf("ListNotes = %+v, %v", notes, err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "ghost-proj",
		Name:             "zero-chat-doc",
		DocType:          "note",
		Title:            "Zero-chat project document",
		Content:          "# Ghost\n\nShould stay hidden with 0 chats.\n",
		SkipEnrichDoc:    true,
		SkipRefreshBrief: true,
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Ghost", Content: "Should stay hidden with 0 chats."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument ghost-proj: %v", err)
	}
	for _, proj := range []string{"krakozhia", "infra"} {
		if _, err := s.UpsertChatSession(ctx, store.IngestChatInput{
			SourceAgent: "claude",
			ExternalID:  "summary-" + proj,
			Project:     proj,
			Title:       "Seed summary for " + proj,
			RawExcerpt:  "User: Track " + proj + ".\nAssistant: Recorded.",
		}); err != nil {
			t.Fatalf("UpsertChatSession(%s): %v", proj, err)
		}
	}
	summaries0, err := s.ListProjectSummaries(ctx)
	if err != nil {
		t.Fatalf("ListProjectSummaries: %v", err)
	}
	var projNames []string
	for _, ps := range summaries0 {
		projNames = append(projNames, ps.Project)
	}
	slices.Sort(projNames)
	if !slices.Equal(projNames, []string{"infra", "krakozhia"}) {
		t.Fatalf("ListProjectSummaries names = %v", projNames)
	}
	links, err := s.ListRecordLinks(ctx, "note", "infra/pgvector-note")
	if err != nil || len(links) != 1 || links[0].Relation != "supersedes" {
		t.Fatalf("ListRecordLinks = %+v, %v", links, err)
	}

	if err := s.DeleteNotes(ctx, []string{"infra/pgvector-note"}); err != nil {
		t.Fatalf("DeleteNotes: %v", err)
	}
	if err := s.DeleteDocument(ctx, "krakozhia/vector-design"); err != nil {
		t.Fatalf("DeleteDocument: %v", err)
	}
}

func TestSearchFTSORLexemes(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()

	seedNotes := []store.UpsertNoteInput{
		{
			ID:          "infra/roche-host",
			Project:     "infra",
			NoteType:    "reference",
			Name:        "rlc-roche host configuration",
			Description: "SSH and CLAUDE.md notes for rlc-roche",
			Content:     "Connect via ssh rlc-roche and edit CLAUDE.md in the repository.",
			SourceAgent: "claude",
		},
		{
			ID:          "infra/unrelated",
			Project:     "infra",
			NoteType:    "reference",
			Name:        "docker nginx proxy",
			Description: "Container reverse proxy configuration",
			Content:     "Run nginx container with custom upstream config.",
			SourceAgent: "claude",
		},
	}
	for _, n := range seedNotes {
		if err := s.UpsertNote(ctx, n); err != nil {
			t.Fatalf("UpsertNote %s: %v", n.ID, err)
		}
	}

	cases := []struct {
		name      string
		query     string
		wantTopID string
		wantCount int
	}{
		{
			name:      "long prompt matches partial terms via OR",
			query:     "please check the CLAUDE.md file on rlc-roche host after copying backups",
			wantTopID: "infra/roche-host",
			wantCount: 1,
		},
		{
			name:      "punctuation backslashes quotes and Cyrillic do not error",
			query:     `foo\bar 'quoted' !&|() привет rlc-roche`,
			wantTopID: "infra/roche-host",
			wantCount: 1,
		},
		{
			name:      "stopwords and punctuation only return empty without error",
			query:     "the and for of in !!! &&& ||| ()",
			wantCount: 0,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
				Form:  store.FormText,
				Text:  tc.query,
				Limit: 10,
			})
			if err != nil {
				t.Fatalf("SearchKnowledge(%q) err = %v", tc.query, err)
			}
			if len(hits) != tc.wantCount {
				t.Fatalf("SearchKnowledge(%q) count = %d, want %d (hits=%+v)", tc.query, len(hits), tc.wantCount, hits)
			}
			if tc.wantTopID != "" {
				if hits[0].ID != tc.wantTopID {
					t.Fatalf("top hit = %q, want %q", hits[0].ID, tc.wantTopID)
				}
				if hits[0].TextScore == nil || *hits[0].TextScore <= 0 {
					t.Fatalf("expected positive TextScore on hit: %+v", hits[0])
				}
			}
		})
	}
}

func TestChatSessionStoreLifecycle(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()

	// Secret detection blocks raw chat ingestion.
	_, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "claude",
		ExternalID:  "bad-sess",
		Project:     "krakozhia",
		RawExcerpt:  "User: token=" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
	})
	var secErr *secrets.FindingsError
	if !errors.As(err, &secErr) {
		t.Fatalf("expected FindingsError, got %v", err)
	}

	queued, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent:   "claude",
		ExternalID:    "abc-123",
		Project:       "krakozhia",
		WorkspacePath: "/home/valery/projects/krakozhia",
		Title:         "Chat design",
		RawExcerpt:    "User: Add chat sync.\nAssistant: We will distill sessions on GPU.",
	})
	if err != nil || !queued {
		t.Fatalf("UpsertChatSession 1 = %v, %v; want true, nil", queued, err)
	}

	// Re-ingesting identical content is a no-op.
	queued2, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "claude",
		ExternalID:  "abc-123",
		Project:     "krakozhia",
		Title:       "Chat design",
		RawExcerpt:  "User: Add chat sync.\nAssistant: We will distill sessions on GPU.",
	})
	if err != nil || queued2 {
		t.Fatalf("UpsertChatSession 2 = %v, %v; want false, nil", queued2, err)
	}

	hashes, err := s.ListChatHashes(ctx)
	if err != nil || len(hashes["claude:abc-123"]) != 64 {
		t.Fatalf("ListChatHashes = %+v, %v", hashes, err)
	}
	chatProjects, err := s.ListChatProjects(ctx)
	if err != nil || len(chatProjects) != 1 || !chatProjects["krakozhia"] {
		t.Fatalf("ListChatProjects = %+v, %v", chatProjects, err)
	}

	cs, err := s.GetChatSession(ctx, "claude:abc-123")
	if err != nil || cs.Project != "krakozhia" || cs.RawExcerpt == "" {
		t.Fatalf("GetChatSession = %+v, %v", cs, err)
	}

	// Save a chat document and mark session distilled, clearing raw_excerpt.
	docRes, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:       "krakozhia",
		Name:          "chat-claude-abc-123",
		DocType:       "chat",
		Title:         "Chat design",
		Summary:       "Decided to distill sessions on GPU.",
		Tags:          []string{"chat", "gpu"},
		Content:       "# Chat design\n\n## Decisions Made\nDistill sessions on GPU.\n",
		SourceAgent:   "claude",
		SkipEnrichDoc: true,
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Chat design > Decisions Made", Content: "Distill sessions on GPU."}},
		},
	})
	if err != nil || docRes.ID != "krakozhia/chat-claude-abc-123" {
		t.Fatalf("SaveDocument chat = %+v, %v", docRes, err)
	}
	if err := s.MarkChatDistilled(ctx, cs.ID, docRes.ID, cs.TranscriptHash); err != nil {
		t.Fatalf("MarkChatDistilled: %v", err)
	}
	afterDistill, err := s.GetChatSession(ctx, cs.ID)
	if err != nil || afterDistill.RawExcerpt == "" || afterDistill.DistilledHash != cs.TranscriptHash || afterDistill.DocumentID == nil || *afterDistill.DocumentID != docRes.ID {
		t.Fatalf("after MarkChatDistilled = %+v, %v (expected raw_excerpt retained until learnings extracted)", afterDistill, err)
	}
	if err := s.MarkChatLearningsExtracted(ctx, cs.ID, cs.TranscriptHash); err != nil {
		t.Fatalf("MarkChatLearningsExtracted: %v", err)
	}
	after, err := s.GetChatSession(ctx, cs.ID)
	if err != nil || after.RawExcerpt != "" || after.DistilledHash != cs.TranscriptHash || after.LearningsHash != cs.TranscriptHash {
		t.Fatalf("after both chat markers = %+v, %v", after, err)
	}

	// Verify reverse completion order (learnings extracted before distillation) also clears raw_excerpt once both finish.
	queuedRev, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "codex",
		ExternalID:  "rev-456",
		Project:     "krakozhia",
		Title:       "Reverse order session",
		RawExcerpt:  "User: Keep functions short.\nAssistant: Understood.",
	})
	if err != nil || !queuedRev {
		t.Fatalf("UpsertChatSession rev = %v, %v", queuedRev, err)
	}
	csRev, err := s.GetChatSession(ctx, "codex:rev-456")
	if err != nil {
		t.Fatalf("GetChatSession rev: %v", err)
	}
	if err := s.MarkChatLearningsExtracted(ctx, csRev.ID, csRev.TranscriptHash); err != nil {
		t.Fatalf("MarkChatLearningsExtracted rev: %v", err)
	}
	afterLearnOnly, err := s.GetChatSession(ctx, csRev.ID)
	if err != nil || afterLearnOnly.RawExcerpt == "" || afterLearnOnly.LearningsHash != csRev.TranscriptHash {
		t.Fatalf("after learnings only = %+v, %v (expected raw_excerpt retained until distilled)", afterLearnOnly, err)
	}
	if err := s.MarkChatDistilled(ctx, csRev.ID, docRes.ID, csRev.TranscriptHash); err != nil {
		t.Fatalf("MarkChatDistilled rev: %v", err)
	}
	afterRevBoth, err := s.GetChatSession(ctx, csRev.ID)
	if err != nil || afterRevBoth.RawExcerpt != "" || afterRevBoth.DistilledHash != csRev.TranscriptHash {
		t.Fatalf("after rev both = %+v, %v", afterRevBoth, err)
	}

	// Verify stale MarkChatDistilled and MarkChatLearningsExtracted do not clear a newer pending raw_excerpt or overwrite hashes.
	if _, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "claude",
		ExternalID:  "abc-123",
		Project:     "krakozhia",
		Title:       "Chat design",
		RawExcerpt:  "User: Updated transcript with new turn.\nAssistant: Confirmed.",
	}); err != nil {
		t.Fatalf("UpsertChatSession updated: %v", err)
	}
	csNew, err := s.GetChatSession(ctx, cs.ID)
	if err != nil {
		t.Fatalf("GetChatSession updated: %v", err)
	}
	if err := s.MarkChatLearningsExtracted(ctx, cs.ID, csNew.TranscriptHash); err != nil {
		t.Fatalf("current MarkChatLearningsExtracted: %v", err)
	}
	if err := s.MarkChatDistilled(ctx, cs.ID, docRes.ID, cs.TranscriptHash); err != nil {
		t.Fatalf("stale MarkChatDistilled: %v", err)
	}
	if err := s.MarkChatLearningsExtracted(ctx, cs.ID, cs.TranscriptHash); err != nil {
		t.Fatalf("stale MarkChatLearningsExtracted: %v", err)
	}
	afterStale, err := s.GetChatSession(ctx, cs.ID)
	if err != nil || afterStale.RawExcerpt == "" || afterStale.LearningsHash != csNew.TranscriptHash {
		t.Fatalf("stale chat markers corrupted newer session: %+v, err=%v", afterStale, err)
	}
}

func TestRecencySupersedeAndJobQueue(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()

	vec := unitVec(1024, 5, 1.0)
	for _, docName := range []string{"old-design", "new-design"} {
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "krakozhia",
			Name:    docName,
			DocType: "spec",
			Title:   "Storage Design",
			Content: "# Storage Design\n\nPostgreSQL vector storage architecture.\n",
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: "Storage Design", Content: "PostgreSQL vector storage architecture."}, Embedding: vec},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", docName, err)
		}
	}

	// Age old-design by 180 days; recency weighting must rank new-design first.
	if err := s.Exec(ctx, `UPDATE documents SET updated_at = NOW() - INTERVAL '180 days' WHERE id = 'krakozhia/old-design'`); err != nil {
		t.Fatalf("age old-design: %v", err)
	}
	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormHybrid,
		Text:        "PostgreSQL vector storage",
		QueryVector: vec,
		Kind:        "doc",
		Limit:       5,
		DedupeDocs:  true,
	})
	if err != nil || len(hits) != 2 {
		t.Fatalf("SearchKnowledge recency = %+v, err=%v", hits, err)
	}
	if hits[0].DocumentID != "krakozhia/new-design" || hits[0].Score <= hits[1].Score {
		t.Fatalf("expected newer doc ranked above older doc, got %+v", hits)
	}

	// Equalize timestamps and mark old-design superseded by new-design; supersede penalty must rank new-design first.
	if err := s.Exec(ctx, `UPDATE documents SET updated_at = NOW() WHERE id IN ('krakozhia/old-design', 'krakozhia/new-design')`); err != nil {
		t.Fatalf("equalize timestamps: %v", err)
	}
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc",
		SourceID:   "krakozhia/new-design",
		TargetKind: "doc",
		TargetID:   "krakozhia/old-design",
		Relation:   "possible_supersedes",
		Note:       "Replaces earlier storage design.",
	}); err != nil {
		t.Fatalf("AddRecordLink: %v", err)
	}
	hits, err = s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormHybrid,
		Text:        "PostgreSQL vector storage",
		QueryVector: vec,
		Kind:        "doc",
		Limit:       5,
		DedupeDocs:  true,
	})
	if err != nil || len(hits) != 2 {
		t.Fatalf("SearchKnowledge supersede = %+v, err=%v", hits, err)
	}
	if hits[0].DocumentID != "krakozhia/new-design" || hits[1].SupersededBy != "krakozhia/new-design" {
		t.Fatalf("expected superseded doc penalized and annotated, got %+v", hits)
	}

	// Saving an org roadmap with SkipRefreshBrief must not pollute ListProjects or enqueue refresh_brief.
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "rapira-rs",
		Name:             "org-roadmap",
		DocType:          "roadmap",
		Title:            "Org Roadmap",
		Content:          "# Org Roadmap\n\nDirection.\n",
		SkipEnrichDoc:    true,
		SkipRefreshBrief: true,
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Org Roadmap", Content: "Direction."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument org-roadmap: %v", err)
	}
	preSummaries, err := s.ListProjectSummaries(ctx)
	if err != nil {
		t.Fatalf("ListProjectSummaries: %v", err)
	}
	for _, ps := range preSummaries {
		if ps.Project == "rapira-rs" {
			t.Fatalf("ListProjectSummaries should exclude org-roadmap-only owners, got %+v", preSummaries)
		}
	}

	// Drain existing jobs, then test concurrent follow-up enqueue while running and startup ReclaimRunningJobs.
	for {
		j, err := s.ClaimNextJob(ctx)
		if err != nil {
			t.Fatalf("drain ClaimNextJob: %v", err)
		}
		if j == nil {
			break
		}
		if err := s.CompleteJob(ctx, j.ID, j.LeaseOwner, j.Attempts); err != nil {
			t.Fatalf("drain CompleteJob: %v", err)
		}
	}
	if err := s.EnqueueJob(ctx, "refresh_brief", "project", "krakozhia"); err != nil {
		t.Fatalf("EnqueueJob #1: %v", err)
	}
	j1, err := s.ClaimNextJob(ctx)
	if err != nil || j1 == nil || j1.JobType != "refresh_brief" || j1.LeaseOwner == "" || j1.LeaseExpiresAt == nil {
		t.Fatalf("ClaimNextJob #1 = %+v, err=%v", j1, err)
	}
	// Enqueue follow-up while j1 is running; 004_job_queue.sql allows one pending row alongside running.
	if err := s.EnqueueJob(ctx, "refresh_brief", "project", "krakozhia"); err != nil {
		t.Fatalf("EnqueueJob while running: %v", err)
	}
	// Concurrent startup reclaim must NOT steal an unexpired running job.
	if err := s.ReclaimRunningJobs(ctx); err != nil {
		t.Fatalf("ReclaimRunningJobs while live: %v", err)
	}
	j2, err := s.ClaimNextJob(ctx)
	if err != nil || j2 == nil || j2.ID == j1.ID {
		t.Fatalf("expected follow-up pending job while j1 is live, got %+v (j1=%+v) err=%v", j2, j1, err)
	}
	// Expiring j1 and j2 lets startup reclaim mark stale j1 done and return lone expired j2 to pending.
	if err := s.Exec(ctx, `UPDATE enrichment_jobs SET lease_expires_at = NOW() - INTERVAL '1 minute' WHERE id IN ($1, $2)`, j1.ID, j2.ID); err != nil {
		t.Fatalf("expire leases: %v", err)
	}
	if err := s.ReclaimRunningJobs(ctx); err != nil {
		t.Fatalf("ReclaimRunningJobs expired: %v", err)
	}
	j3, err := s.ClaimNextJob(ctx)
	if err != nil || j3 == nil || j3.ID != j2.ID || j3.Attempts != 2 || j3.LeaseOwner == j2.LeaseOwner {
		t.Fatalf("expected reclaimed job %d at attempt 2 with new owner, got %+v err=%v", j2.ID, j3, err)
	}
	// Late CompleteJob or FailJob from attempt 1 must not overwrite attempt 2.
	if err := s.CompleteJob(ctx, j2.ID, j2.LeaseOwner, j2.Attempts); err != nil {
		t.Fatalf("stale CompleteJob: %v", err)
	}
	if err := s.FailJob(ctx, j2.ID, j2.LeaseOwner, j2.Attempts, "stale error", time.Second); err != nil {
		t.Fatalf("stale FailJob: %v", err)
	}
	runningAfterStale, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Status: "running", Limit: 10})
	if err != nil || len(runningAfterStale) != 1 || runningAfterStale[0].ID != j3.ID || runningAfterStale[0].Attempts != 2 {
		t.Fatalf("stale completion/failure altered running claim: %+v, err=%v", runningAfterStale, err)
	}

	// Verify ListEnrichmentJobs orders running -> pending -> failed -> done and supports status and project filters.
	if err := s.EnqueueJob(ctx, "enrich_doc", "doc", "krakozhia/new-design"); err != nil {
		t.Fatalf("EnqueueJob pending: %v", err)
	}
	if err := s.Exec(ctx, `INSERT INTO enrichment_jobs (job_type, target_kind, target_id, project, status, attempts, last_error) VALUES ('enrich_note', 'note', 'krakozhia/bad', 'krakozhia', 'failed', 5, 'gpu timeout')`); err != nil {
		t.Fatalf("insert failed job: %v", err)
	}
	if err := s.EnqueueJob(ctx, "refresh_brief", "project", "other-proj"); err != nil {
		t.Fatalf("EnqueueJob other-proj: %v", err)
	}
	allJobs, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Limit: 10})
	if err != nil || len(allJobs) < 5 {
		t.Fatalf("ListEnrichmentJobs all = %+v, err=%v", allJobs, err)
	}
	if allJobs[0].Status != "running" || allJobs[0].Project != "krakozhia" || allJobs[1].Status != "pending" || allJobs[3].Status != "failed" || allJobs[4].Status != "done" {
		t.Fatalf("unexpected status priority order: %+v", allJobs[:5])
	}
	failedOnly, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Status: "failed", Limit: 10})
	if err != nil || len(failedOnly) != 1 || failedOnly[0].LastError != "gpu timeout" || failedOnly[0].Project != "krakozhia" {
		t.Fatalf("ListEnrichmentJobs failed = %+v, err=%v", failedOnly, err)
	}
	otherJobs, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Project: "other-proj", Limit: 10})
	if err != nil || len(otherJobs) != 1 || otherJobs[0].Project != "other-proj" {
		t.Fatalf("ListEnrichmentJobs other-proj = %+v, err=%v", otherJobs, err)
	}

	// Verify per-project JobStats and ListProjectSummaries.
	projStats, err := s.JobStats(ctx, "krakozhia")
	if err != nil || projStats["running"] != 1 || projStats["pending"] != 1 || projStats["failed"] != 1 {
		t.Fatalf("JobStats krakozhia = %+v, err=%v", projStats, err)
	}
	otherStats, err := s.JobStats(ctx, "other-proj")
	if err != nil || otherStats["pending"] != 1 || otherStats["running"] != 0 {
		t.Fatalf("JobStats other-proj = %+v, err=%v", otherStats, err)
	}
	if err := s.Exec(ctx, `
		INSERT INTO chat_sessions (id, source_agent, external_id, project, transcript_hash, raw_excerpt)
		VALUES
			('claude:sum-krakozhia', 'claude', 'sum-krakozhia', 'krakozhia', 'hash-sum-k', ''),
			('claude:sum-other', 'claude', 'sum-other', 'other-proj', 'hash-sum-o', '')`); err != nil {
		t.Fatalf("seed chat_sessions for summaries: %v", err)
	}
	if err := s.UpsertProjectBrief(ctx, "no-chat-brief", "# No chat brief", "hash-no-chat"); err != nil {
		t.Fatalf("UpsertProjectBrief no-chat-brief: %v", err)
	}
	summaries, err := s.ListProjectSummaries(ctx)
	if err != nil {
		t.Fatalf("ListProjectSummaries: %v", err)
	}
	byProj := map[string]store.ProjectSummary{}
	for _, ps := range summaries {
		byProj[ps.Project] = ps
	}
	if _, hasOrg := byProj["rapira-rs"]; hasOrg {
		t.Fatalf("ListProjectSummaries should exclude org-roadmap-only owner rapira-rs: %+v", summaries)
	}
	if _, hasNoChat := byProj["no-chat-brief"]; hasNoChat {
		t.Fatalf("ListProjectSummaries should exclude zero-chat brief project no-chat-brief: %+v", summaries)
	}
	kSum, ok := byProj["krakozhia"]
	if !ok || kSum.Documents != 2 || kSum.ActiveJobs != 2 || kSum.FailedJobs != 1 {
		t.Fatalf("krakozhia summary = %+v (ok=%v)", kSum, ok)
	}
	oSum, ok := byProj["other-proj"]
	if !ok || oSum.Documents != 0 || oSum.ActiveJobs != 1 {
		t.Fatalf("other-proj summary = %+v (ok=%v)", oSum, ok)
	}
}

func TestUpsertChatSessionExtractLearningsDebounce(t *testing.T) {
	now := time.Now().UTC()

	cases := []struct {
		name               string
		updatedAt          time.Time
		secondUpdatedAt    *time.Time
		wantClaimLearnings bool
		wantMinDelay       time.Duration
		wantMaxDelay       time.Duration
	}{
		{
			name:               "recent session defers extract_learnings until cooldown elapses",
			updatedAt:          now.Add(-2 * time.Minute),
			wantClaimLearnings: false,
			wantMinDelay:       25 * time.Minute,
			wantMaxDelay:       30 * time.Minute,
		},
		{
			name:               "updating a pending recent session pushes run_after forward",
			updatedAt:          now.Add(-20 * time.Minute),
			secondUpdatedAt:    new(now.Add(-1 * time.Minute)),
			wantClaimLearnings: false,
			wantMinDelay:       26 * time.Minute,
			wantMaxDelay:       30 * time.Minute,
		},
		{
			name:               "historical session older than cooldown is immediately claimable",
			updatedAt:          now.Add(-2 * time.Hour),
			wantClaimLearnings: true,
		},
		{
			name:               "future skewed timestamp clamps run_after to cooldown",
			updatedAt:          now.Add(5 * time.Hour),
			wantClaimLearnings: false,
			wantMinDelay:       28 * time.Minute,
			wantMaxDelay:       31 * time.Minute,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			s := openTestStore(t)
			ctx := t.Context()

			queued, err := s.UpsertChatSession(ctx, store.IngestChatInput{
				SourceAgent: "antigravity",
				ExternalID:  "debounce-sess",
				Project:     "krakozhia",
				Title:       "Debounce test",
				RawExcerpt:  "User: Always keep commits small.\nAssistant: Understood.",
				UpdatedAt:   new(tc.updatedAt),
			})
			if err != nil || !queued {
				t.Fatalf("UpsertChatSession 1 = %v, %v", queued, err)
			}

			if tc.secondUpdatedAt != nil {
				queued2, err := s.UpsertChatSession(ctx, store.IngestChatInput{
					SourceAgent: "antigravity",
					ExternalID:  "debounce-sess",
					Project:     "krakozhia",
					Title:       "Debounce test",
					RawExcerpt:  "User: Always keep commits small.\nAssistant: Understood.\nUser: Also sign commits.",
					UpdatedAt:   tc.secondUpdatedAt,
				})
				if err != nil || !queued2 {
					t.Fatalf("UpsertChatSession 2 = %v, %v", queued2, err)
				}
			}

			// distill_chat must always be immediately claimable regardless of session recency.
			j1, err := s.ClaimNextJob(ctx)
			if err != nil || j1 == nil || j1.JobType != "distill_chat" {
				t.Fatalf("first ClaimNextJob = %+v, err=%v; want distill_chat", j1, err)
			}

			j2, err := s.ClaimNextJob(ctx)
			if err != nil {
				t.Fatalf("second ClaimNextJob: %v", err)
			}
			if tc.wantClaimLearnings {
				if j2 == nil || j2.JobType != "extract_learnings" {
					t.Fatalf("second ClaimNextJob = %+v, want extract_learnings", j2)
				}
				return
			}
			if j2 != nil {
				t.Fatalf("expected extract_learnings to stay deferred, but ClaimNextJob returned %+v", j2)
			}

			pending, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Status: "pending", Limit: 10})
			if err != nil || len(pending) != 1 || pending[0].JobType != "extract_learnings" {
				t.Fatalf("pending jobs = %+v, err=%v; want 1 pending extract_learnings", pending, err)
			}
			delay := time.Until(pending[0].RunAfter)
			if delay < tc.wantMinDelay || delay > tc.wantMaxDelay {
				t.Fatalf("extract_learnings delay = %v, want between %v and %v", delay, tc.wantMinDelay, tc.wantMaxDelay)
			}
		})
	}
}

func TestWeightedFTSPgTrgmStateAndLearningSearch(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	vMatch := unitVec(1024, 9, 1.0)
	vOrth := unitVec(1024, 10, 1.0)

	// Two equal-length docs: one puts the keyword in heading_path (weight A), one in body (weight C).
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "heading-hit",
		DocType: "spec",
		Title:   "Kestrel Architecture",
		Content: "# Kestrel Architecture\n\nGeneral overview of storage components and layout details.\n",
		Chunks: []store.ChunkInput{
			{
				Section:   chunk.Section{Index: 0, HeadingPath: "Kestrel Architecture", Content: "General overview of storage components and layout details."},
				Embedding: vMatch,
			},
		},
	}); err != nil {
		t.Fatalf("SaveDocument heading-hit: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "body-hit",
		DocType: "spec",
		Title:   "General Architecture",
		Content: "# General Architecture\n\nKestrel overview of storage components and layout details.\n",
		Chunks: []store.ChunkInput{
			{
				Section:   chunk.Section{Index: 0, HeadingPath: "General Architecture", Content: "Kestrel overview of storage components and layout details."},
				Embedding: vOrth,
			},
		},
	}); err != nil {
		t.Fatalf("SaveDocument body-hit: %v", err)
	}
	if ok, err := s.UpdateDocumentEnrichment(ctx, "krakozhia/heading-hit", 0, "Covers xylophone summary metadata.", []string{"search"}); err != nil || !ok {
		t.Fatalf("UpdateDocumentEnrichment: ok=%v err=%v", ok, err)
	}
	if ok, err := s.UpdateChunkEnrichment(ctx, "krakozhia/heading-hit#0", 0, "Storage architecture prefix.", vMatch); err != nil || !ok {
		t.Fatalf("UpdateChunkEnrichment heading-hit: ok=%v err=%v", ok, err)
	}
	if ok, err := s.UpdateChunkEnrichment(ctx, "krakozhia/body-hit#0", 0, "Storage architecture prefix.", vOrth); err != nil || !ok {
		t.Fatalf("UpdateChunkEnrichment body-hit: ok=%v err=%v", ok, err)
	}

	// Note with compound identifier for pg_trgm substring and typo matching.
	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          "krakozhia/pg-locks",
		Project:     "krakozhia",
		NoteType:    "reference",
		Name:        "Advisory locking",
		Description: "PostgreSQL transaction locks",
		Content:     "Serialize revisions with pg_advisory_xact_lock inside transactions.",
		Embedding:   vOrth,
	}); err != nil {
		t.Fatalf("UpsertNote: %v", err)
	}

	// Open and closed GitHub items with identical text, vector, and timestamp.
	ghTime := time.Now().UTC().Truncate(time.Second)
	if err := s.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}
	for _, item := range []store.GitHubItem{
		{
			ID:              "rustatian/krakozhia#issue:101",
			RepoFullName:    "rustatian/krakozhia",
			Owner:           "rustatian",
			Project:         "krakozhia",
			Kind:            "issue",
			Number:          101,
			State:           "closed",
			Title:           "Zephyr pipeline design",
			Body:            "Zephyr retrieval pipeline architecture.",
			GitHubUpdatedAt: ghTime,
		},
		{
			ID:              "rustatian/krakozhia#issue:102",
			RepoFullName:    "rustatian/krakozhia",
			Owner:           "rustatian",
			Project:         "krakozhia",
			Kind:            "issue",
			Number:          102,
			State:           "open",
			Title:           "Zephyr pipeline design",
			Body:            "Zephyr retrieval pipeline architecture.",
			GitHubUpdatedAt: ghTime,
		},
	} {
		if _, err := s.UpsertGitHubItem(ctx, item); err != nil {
			t.Fatalf("UpsertGitHubItem %s: %v", item.ID, err)
		}
		if updated, err := s.UpdateGitHubItemEmbedding(ctx, item.ID, "", vMatch); err != nil || !updated {
			t.Fatalf("UpdateGitHubItemEmbedding %s = (%v, %v)", item.ID, updated, err)
		}
	}

	// Active and rejected learnings with embeddings.
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:        "active-sign-commits",
		Project:   "krakozhia",
		Category:  "workflow",
		Title:     "Sign all git commits",
		Content:   "Always sign commits with git commit -s -S.",
		Status:    "active",
		Embedding: vMatch,
	}); err != nil {
		t.Fatalf("SaveLearning active: %v", err)
	}
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID:        "rejected-sign-commits",
		Project:   "krakozhia",
		Category:  "workflow",
		Title:     "Sign all git commits rejected",
		Content:   "Always sign commits with git commit -s -S.",
		Status:    "rejected",
		Embedding: vMatch,
	}); err != nil {
		t.Fatalf("SaveLearning rejected: %v", err)
	}

	cases := []struct {
		name              string
		query             store.SearchQuery
		wantTopID         string
		wantCount         int
		wantContextPrefix string
		wantState         string
	}{
		{
			name: "heading match outranks equal-length body match via setweight",
			query: store.SearchQuery{
				Form:  store.FormText,
				Text:  "Kestrel",
				Kind:  "doc",
				Limit: 5,
			},
			wantTopID:         "krakozhia/heading-hit#0",
			wantCount:         2,
			wantContextPrefix: "Storage architecture prefix.",
		},
		{
			name: "document summary matches chunk full-text search",
			query: store.SearchQuery{
				Form:  store.FormText,
				Text:  "xylophone",
				Kind:  "doc",
				Limit: 5,
			},
			wantTopID: "krakozhia/heading-hit#0",
			wantCount: 1,
		},
		{
			name: "trigram matches partial compound identifier",
			query: store.SearchQuery{
				Form:  store.FormText,
				Text:  "advisory_xact",
				Kind:  "note",
				Limit: 5,
			},
			wantTopID: "krakozhia/pg-locks",
			wantCount: 1,
		},
		{
			name: "trigram matches minor typo",
			query: store.SearchQuery{
				Form:  store.FormText,
				Text:  "Kestrl",
				Kind:  "doc",
				Limit: 5,
			},
			wantTopID: "krakozhia/heading-hit#0",
			wantCount: 2,
		},
		{
			name: "open github issue outranks identical closed issue",
			query: store.SearchQuery{
				Form:        store.FormHybrid,
				Text:        "Zephyr pipeline",
				QueryVector: vMatch,
				Kind:        "github",
				Limit:       5,
			},
			wantTopID: "rustatian/krakozhia#issue:102",
			wantCount: 2,
			wantState: "open",
		},
		{
			name: "state filter returns only closed github items",
			query: store.SearchQuery{
				Form:        store.FormHybrid,
				Text:        "Zephyr pipeline",
				QueryVector: vMatch,
				Kind:        "github",
				State:       "closed",
				Limit:       5,
			},
			wantTopID: "rustatian/krakozhia#issue:101",
			wantCount: 1,
			wantState: "closed",
		},
		{
			name: "learning kind searches active learnings only",
			query: store.SearchQuery{
				Form:        store.FormHybrid,
				Text:        "sign git commits",
				QueryVector: vMatch,
				Kind:        "learning",
				Limit:       5,
			},
			wantTopID: "active-sign-commits",
			wantCount: 1,
		},
		{
			name: "hybrid drops orthogonal vector-only noise above distance ceiling",
			query: store.SearchQuery{
				Form:        store.FormHybrid,
				Text:        "unmatchedquerytoken",
				QueryVector: vMatch,
				Kind:        "doc",
				Limit:       5,
			},
			wantTopID: "krakozhia/heading-hit#0",
			wantCount: 1,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			hits, err := s.SearchKnowledge(ctx, tc.query)
			if err != nil {
				t.Fatalf("SearchKnowledge() err = %v", err)
			}
			if len(hits) != tc.wantCount {
				t.Fatalf("len(hits) = %d, want %d (hits=%+v)", len(hits), tc.wantCount, hits)
			}
			if tc.wantTopID != "" && hits[0].ID != tc.wantTopID {
				t.Fatalf("top hit ID = %q, want %q (hits=%+v)", hits[0].ID, tc.wantTopID, hits)
			}
			if tc.wantContextPrefix != "" && hits[0].ContextPrefix != tc.wantContextPrefix {
				t.Fatalf("ContextPrefix = %q, want %q", hits[0].ContextPrefix, tc.wantContextPrefix)
			}
			if tc.wantState != "" && hits[0].State != tc.wantState {
				t.Fatalf("State = %q, want %q", hits[0].State, tc.wantState)
			}
		})
	}
}

func TestSaveDocumentExpectedRevision(t *testing.T) {
	cases := []struct {
		name      string
		seedCount int
		expected  *int
		content   string
		wantRev   int
		wantErr   error
	}{
		{
			name:      "create-only expected_revision 0 succeeds on new doc",
			seedCount: 0,
			expected:  new(0),
			content:   "# New\n\nBody v1.\n",
			wantRev:   1,
		},
		{
			name:      "expected_revision 1 fails on missing doc with ErrConflict",
			seedCount: 0,
			expected:  new(1),
			content:   "# New\n\nBody v1.\n",
			wantErr:   store.ErrConflict,
		},
		{
			name:      "expected_revision 0 fails on existing doc with ErrConflict",
			seedCount: 1,
			expected:  new(0),
			content:   "# New\n\nBody v2.\n",
			wantErr:   store.ErrConflict,
		},
		{
			name:      "matching expected_revision 1 advances to revision 2",
			seedCount: 1,
			expected:  new(1),
			content:   "# New\n\nBody v2.\n",
			wantRev:   2,
		},
		{
			name:      "stale expected_revision 1 fails on revision 2 with ErrConflict",
			seedCount: 2,
			expected:  new(1),
			content:   "# New\n\nBody v3.\n",
			wantErr:   store.ErrConflict,
		},
		{
			name:      "negative expected_revision fails with ErrInvalidInput",
			seedCount: 1,
			expected:  new(-1),
			content:   "# New\n\nBody v2.\n",
			wantErr:   store.ErrInvalidInput,
		},
		{
			name:      "omitted expected_revision still updates unconditionally",
			seedCount: 2,
			expected:  nil,
			content:   "# New\n\nBody v3.\n",
			wantRev:   3,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			s := openTestStore(t)
			ctx := t.Context()

			for rev := range tc.seedCount {
				body := fmt.Sprintf("# New\n\nSeed revision %d.\n", rev+1)
				if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
					Project: "krakozhia",
					Name:    "cas-doc",
					DocType: "spec",
					Content: body,
					Chunks:  []store.ChunkInput{{Section: chunk.Section{Index: 0, HeadingPath: "New", Content: body}}},
				}); err != nil {
					t.Fatalf("seed rev %d: %v", rev+1, err)
				}
			}

			res, err := s.SaveDocument(ctx, store.SaveDocumentInput{
				Project:          "krakozhia",
				Name:             "cas-doc",
				DocType:          "spec",
				Content:          tc.content,
				ExpectedRevision: tc.expected,
				Chunks:           []store.ChunkInput{{Section: chunk.Section{Index: 0, HeadingPath: "New", Content: tc.content}}},
			})
			if tc.wantErr != nil {
				if !errors.Is(err, tc.wantErr) {
					t.Fatalf("SaveDocument err = %v, want %v", err, tc.wantErr)
				}
				return
			}
			if err != nil {
				t.Fatalf("SaveDocument unexpected err: %v", err)
			}
			if res.Revision != tc.wantRev {
				t.Fatalf("Revision = %d, want %d", res.Revision, tc.wantRev)
			}
		})
	}
}

func TestStoreReviewRegressions(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	// 1. SaveDocument rejects blank content, '#' in name, and secret in Title.
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia", Name: "blank", DocType: "spec", Content: "   \n",
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("blank content err = %v, want ErrInvalidInput", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia", Name: "bad#name", DocType: "spec", Content: "# Bad\n\nBody.\n",
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("hash in name err = %v, want ErrInvalidInput", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia", Name: "sec-title", DocType: "spec",
		Title:   "Leak " + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
		Content: "# Clean\n\nBody.\n",
	}); func() bool { var fe *secrets.FindingsError; return !errors.As(err, &fe) }() {
		t.Fatalf("secret in title err = %v, want FindingsError", err)
	}

	// 2. RecordBenchmark normalizes blank DocumentID to NULL and returns ErrNotFound for missing DocumentID.
	bBlank, err := s.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project: "krakozhia", Suite: "s", Metric: "m", Value: 10, Unit: "ms",
		DocumentID: new("   "),
	})
	if err != nil || bBlank.DocumentID != nil {
		t.Fatalf("blank DocumentID = %+v, err=%v; want nil DocumentID", bBlank, err)
	}
	if _, err := s.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project: "krakozhia", Suite: "s", Metric: "m", Value: 10, Unit: "ms",
		DocumentID: new("krakozhia/nonexistent"),
	}); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("missing DocumentID err = %v, want ErrNotFound", err)
	}

	// 3. UpsertNote with Embedding=nil and unchanged content preserves existing embedding.
	vec := unitVec(1024, 3, 1.0)
	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID: "krakozhia/emb-note", Project: "krakozhia", NoteType: "reference",
		Name: "Emb", Description: "d", Content: "Body", Embedding: vec,
	}); err != nil {
		t.Fatalf("UpsertNote initial: %v", err)
	}
	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID: "krakozhia/emb-note", Project: "krakozhia", NoteType: "reference",
		Name: "Emb", Description: "d", Content: "Body", Embedding: nil,
	}); err != nil {
		t.Fatalf("UpsertNote re-sync without embedding: %v", err)
	}
	vecHits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form: store.FormVector, QueryVector: vec, Kind: "note", Limit: 5,
	})
	if err != nil || len(vecHits) != 1 || vecHits[0].ID != "krakozhia/emb-note" {
		t.Fatalf("vector search after nil-embedding re-upsert = %+v, err=%v", vecHits, err)
	}

	// 4. DeleteDocument, DeleteNotes, and DeleteLearning clean up record_links.
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia", Name: "doc-a", DocType: "spec", Content: "# A\n\nBody.\n",
		Chunks: []store.ChunkInput{{Section: chunk.Section{Index: 0, HeadingPath: "A", Content: "Body."}}},
	}); err != nil {
		t.Fatalf("SaveDocument doc-a: %v", err)
	}
	if _, err := s.SaveLearning(ctx, store.SaveLearningInput{
		ID: "learn-a", Category: "workflow", Title: "Learn A", Content: "Rule A",
	}); err != nil {
		t.Fatalf("SaveLearning learn-a: %v", err)
	}
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc", SourceID: "krakozhia/doc-a",
		TargetKind: "note", TargetID: "krakozhia/emb-note", Relation: "related_to",
	}); err != nil {
		t.Fatalf("AddRecordLink doc->note: %v", err)
	}
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "learning", SourceID: "learn-a",
		TargetKind: "doc", TargetID: "krakozhia/doc-a", Relation: "derived_from",
	}); err != nil {
		t.Fatalf("AddRecordLink learning->doc: %v", err)
	}
	if err := s.DeleteNotes(ctx, []string{"krakozhia/emb-note"}); err != nil {
		t.Fatalf("DeleteNotes: %v", err)
	}
	if links, err := s.ListRecordLinks(ctx, "doc", "krakozhia/doc-a"); err != nil || len(links) != 1 {
		t.Fatalf("links after DeleteNotes = %+v, err=%v (want only learning->doc)", links, err)
	}
	if err := s.DeleteLearning(ctx, "learn-a"); err != nil {
		t.Fatalf("DeleteLearning: %v", err)
	}
	if links, err := s.ListRecordLinks(ctx, "doc", "krakozhia/doc-a"); err != nil || len(links) != 0 {
		t.Fatalf("links after DeleteLearning = %+v, err=%v (want 0)", links, err)
	}
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc", SourceID: "krakozhia/doc-a",
		TargetKind: "doc", TargetID: "krakozhia/doc-other", Relation: "related_to",
	}); err != nil {
		t.Fatalf("AddRecordLink doc->other: %v", err)
	}
	if err := s.DeleteDocument(ctx, "krakozhia/doc-a"); err != nil {
		t.Fatalf("DeleteDocument: %v", err)
	}
	if links, err := s.ListRecordLinks(ctx, "doc", "krakozhia/doc-other"); err != nil || len(links) != 0 {
		t.Fatalf("links after DeleteDocument = %+v, err=%v (want 0)", links, err)
	}
}

func TestMigrateNonSuperuserRole(t *testing.T) {
	dsn := os.Getenv("KRAKOZHIA_TEST_DSN")
	if dsn == "" {
		t.Skip("KRAKOZHIA_TEST_DSN is not set")
	}

	ctx := t.Context()
	// Ensure vector and pg_trgm extensions exist in public just like a DBA-provisioned cluster.
	_ = openTestStore(t)

	var raw [6]byte
	if _, err := rand.Read(raw[:]); err != nil {
		t.Fatalf("rand: %v", err)
	}
	suffix := hex.EncodeToString(raw[:])
	role := "krakozhia_app_" + suffix
	schema := "krakozhia_nosu_" + suffix
	pass := "p_" + suffix

	adminStore, err := store.Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	t.Cleanup(adminStore.Close)

	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE ROLE %s LOGIN NOSUPERUSER PASSWORD '%s'", role, pass)); err != nil {
		t.Fatalf("CREATE ROLE: %v", err)
	}
	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s AUTHORIZATION %s", schema, role)); err != nil {
		t.Fatalf("CREATE SCHEMA: %v", err)
	}
	t.Cleanup(func() {
		cleanCtx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		_ = adminStore.Exec(cleanCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		_ = adminStore.Exec(cleanCtx, fmt.Sprintf("DROP ROLE IF EXISTS %s", role))
	})

	u, err := url.Parse(dsn)
	if err != nil {
		t.Fatalf("url.Parse: %v", err)
	}
	u.User = url.UserPassword(role, pass)

	appStore, err := store.OpenWithSearchPath(ctx, u.String(), schema+",public")
	if err != nil {
		t.Fatalf("OpenWithSearchPath non-superuser: %v", err)
	}
	t.Cleanup(appStore.Close)

	if err := appStore.Migrate(ctx); err != nil {
		t.Fatalf("Migrate as non-superuser failed: %v", err)
	}
}

func TestNoteEmbedText(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name        string
		noteName    string
		description string
		summary     string
		tags        []string
		content     string
		want        string
	}{
		{
			name:        "strips yaml frontmatter and prepends structured metadata",
			noteName:    "GPU Passthrough",
			description: "RX 9070 XT reset procedure",
			summary:     "Use vfio-rx9070xt.sh on wodka-3.",
			tags:        []string{"gpu", "vfio"},
			content:     "---\nname: GPU Passthrough\ntype: reference\n---\n\nRun vfio-rx9070xt.sh before starting VM.",
			want:        "GPU Passthrough\nRX 9070 XT reset procedure\nSummary: Use vfio-rx9070xt.sh on wodka-3.\nTags: gpu, vfio\n\nRun vfio-rx9070xt.sh before starting VM.",
		},
		{
			name:        "keeps body without frontmatter and omits empty metadata",
			noteName:    "Deploy Note",
			description: "ArgoCD rollout",
			content:     "Bump deployment manifest in infrastructure repo.",
			want:        "Deploy Note\nArgoCD rollout\n\nBump deployment manifest in infrastructure repo.",
		},
		{
			name:        "handles crlf frontmatter and deduplicates identical summary",
			noteName:    "WinVM",
			description: "SSH Windows test host",
			summary:     "SSH Windows test host",
			content:     "---\r\nname: WinVM\r\n---\r\nHost winvm runs Windows 11.",
			want:        "WinVM\nSSH Windows test host\n\nHost winvm runs Windows 11.",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := store.NoteEmbedText(tc.noteName, tc.description, tc.summary, tc.tags, tc.content); got != tc.want {
				t.Fatalf("NoteEmbedText() =\n%q\nwant:\n%q", got, tc.want)
			}
		})
	}
}

func TestEnrichmentPreservesSourceUpdatedAt(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	oldTime := time.Date(2026, 6, 1, 12, 0, 0, 0, time.UTC)
	vec := unitVec(1024, 12, 1.0)
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:   "krakozhia",
		Name:      "aged-doc",
		DocType:   "spec",
		Title:     "Aged Doc",
		Content:   "# Aged Doc\n\nHistorical spec.\n",
		UpdatedAt: new(oldTime),
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Aged Doc", Content: "Historical spec."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument aged-doc: %v", err)
	}
	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          "krakozhia/aged-note",
		Project:     "krakozhia",
		NoteType:    "reference",
		Name:        "Aged Note",
		Description: "Historical fact",
		Content:     "Recorded six months ago.",
		UpdatedAt:   new(oldTime),
	}); err != nil {
		t.Fatalf("UpsertNote aged-note: %v", err)
	}

	if ok, err := s.UpdateDocumentEnrichment(ctx, "krakozhia/aged-doc", 0, "Derived summary.", []string{"history"}); err != nil || !ok {
		t.Fatalf("UpdateDocumentEnrichment: ok=%v err=%v", ok, err)
	}
	if ok, err := s.UpdateNoteEnrichment(ctx, "krakozhia/aged-note", "", "Derived note summary.", []string{"history"}); err != nil || !ok {
		t.Fatalf("UpdateNoteEnrichment: ok=%v err=%v", ok, err)
	}
	if ok, err := s.UpdateNoteEmbedding(ctx, "krakozhia/aged-note", "", vec); err != nil || !ok {
		t.Fatalf("UpdateNoteEmbedding: ok=%v err=%v", ok, err)
	}
	// Stale content_hash guard blocks outdated enrichment writes.
	if ok, err := s.UpdateNoteEnrichment(ctx, "krakozhia/aged-note", "stale-hash", "Wrong summary.", []string{"wrong"}); err != nil || ok {
		t.Fatalf("stale UpdateNoteEnrichment = ok:%v err:%v, want false, nil", ok, err)
	}

	doc, err := s.GetDocument(ctx, "krakozhia/aged-doc", 0)
	if err != nil {
		t.Fatalf("GetDocument aged-doc: %v", err)
	}
	if !doc.UpdatedAt.Equal(oldTime) {
		t.Fatalf("doc.UpdatedAt = %v after enrichment, want preserved %v", doc.UpdatedAt, oldTime)
	}
	n, err := s.GetNote(ctx, "krakozhia/aged-note")
	if err != nil {
		t.Fatalf("GetNote aged-note: %v", err)
	}
	if !n.UpdatedAt.Equal(oldTime) {
		t.Fatalf("note.UpdatedAt = %v after enrichment, want preserved %v", n.UpdatedAt, oldTime)
	}
}

func TestClaimNextJobPriorityOrder(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	// Enqueue lowest priority first to prove priority overrides FIFO insertion order.
	enqueueOrder := [][3]string{
		{"embed_github_item", "github", "rustatian/krakozhia#issue:1"},
		{"extract_learnings", "chat", "claude:s1"},
		{"refresh_brief", "project", "krakozhia"},
		{"distill_project_roadmap", "project", "krakozhia"},
		{"distill_org_roadmap", "org", "rustatian"},
		{"distill_chat", "chat", "claude:s2"},
		{"enrich_note", "note", "krakozhia/n1"},
		{"enrich_doc", "doc", "krakozhia/d1"},
	}
	for _, spec := range enqueueOrder {
		if err := s.EnqueueJob(ctx, spec[0], spec[1], spec[2]); err != nil {
			t.Fatalf("EnqueueJob(%s): %v", spec[0], err)
		}
	}

	wantOrder := []string{
		"enrich_note",
		"enrich_doc",
		"distill_chat",
		"distill_org_roadmap",
		"distill_project_roadmap",
		"refresh_brief",
		"embed_github_item",
		"extract_learnings",
	}
	var gotOrder []string
	for range len(wantOrder) {
		j, err := s.ClaimNextJob(ctx)
		if err != nil || j == nil {
			t.Fatalf("ClaimNextJob() = %+v, err=%v", j, err)
		}
		gotOrder = append(gotOrder, j.JobType)
		if err := s.CompleteJob(ctx, j.ID, j.LeaseOwner, j.Attempts); err != nil {
			t.Fatalf("CompleteJob(%d): %v", j.ID, err)
		}
	}
	if !slices.Equal(gotOrder, wantOrder) {
		t.Fatalf("claim order = %v, want %v", gotOrder, wantOrder)
	}
}

func TestDeleteOrgRoadmapRefreshesChildProjectsNotOwner(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	if _, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "claude",
		ExternalID:  "org-del-chat",
		Project:     "child-proj",
		Title:       "Child session",
		RawExcerpt:  "User: Track child-proj.\nAssistant: Done.",
	}); err != nil {
		t.Fatalf("UpsertChatSession: %v", err)
	}
	if err := s.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "my-org/child-repo",
		Owner:    "my-org",
		Name:     "child-repo",
		Project:  "child-proj",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "my-org",
		Name:             "org-roadmap",
		DocType:          "roadmap",
		Title:            "my-org Roadmap",
		Content:          "# my-org Roadmap\n\nDirection.\n",
		SkipEnrichDoc:    true,
		SkipRefreshBrief: true,
		Chunks:           []store.ChunkInput{{Section: chunk.Section{Index: 0, HeadingPath: "Roadmap", Content: "Direction."}}},
	}); err != nil {
		t.Fatalf("SaveDocument org-roadmap: %v", err)
	}
	if err := s.Exec(ctx, `DELETE FROM enrichment_jobs`); err != nil {
		t.Fatalf("clear jobs: %v", err)
	}

	if err := s.DeleteDocument(ctx, "my-org/org-roadmap"); err != nil {
		t.Fatalf("DeleteDocument org-roadmap: %v", err)
	}
	jobs, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Status: "pending", Limit: 10})
	if err != nil {
		t.Fatalf("ListEnrichmentJobs: %v", err)
	}
	if len(jobs) != 1 || jobs[0].JobType != "refresh_brief" || jobs[0].TargetID != "child-proj" {
		t.Fatalf("pending jobs after deleting org-roadmap = %+v, want single refresh_brief for child-proj", jobs)
	}
}

func TestUpsertChatSessionRetryFailedStages(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	in := store.IngestChatInput{
		SourceAgent: "codex",
		ExternalID:  "retry-exhausted",
		Project:     "krakozhia",
		Title:       "Exhausted chat",
		RawExcerpt:  "User: Fix retries.\nAssistant: Checking.",
	}
	queued, err := s.UpsertChatSession(ctx, in)
	if err != nil || !queued {
		t.Fatalf("initial UpsertChatSession = (%v, %v), want (true, nil)", queued, err)
	}

	// Exhaust distill_chat after 5 attempts while leaving extract_learnings pending.
	for range 5 {
		j, err := s.ClaimNextJob(ctx)
		if err != nil || j == nil || j.JobType != "distill_chat" {
			t.Fatalf("ClaimNextJob distill_chat = (%+v, %v)", j, err)
		}
		if err := s.FailJob(ctx, j.ID, j.LeaseOwner, j.Attempts, "gpu outage", 0); err != nil {
			t.Fatalf("FailJob: %v", err)
		}
	}
	failedJobs, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Status: "failed", Limit: 10})
	if err != nil || len(failedJobs) != 1 || failedJobs[0].JobType != "distill_chat" {
		t.Fatalf("expected 1 failed distill_chat job, got %+v, err=%v", failedJobs, err)
	}

	// Duplicate normal sync remains unchanged.
	queued, err = s.UpsertChatSession(ctx, in)
	if err != nil || queued {
		t.Fatalf("normal re-upsert = (%v, %v), want (false, nil)", queued, err)
	}

	// RetryFailed re-queues only the exhausted distill_chat stage.
	retryIn := in
	retryIn.RetryFailed = true
	queued, err = s.UpsertChatSession(ctx, retryIn)
	if err != nil || !queued {
		t.Fatalf("RetryFailed UpsertChatSession = (%v, %v), want (true, nil)", queued, err)
	}
	// Duplicate retry while distill_chat is already pending must be a no-op.
	queued, err = s.UpsertChatSession(ctx, retryIn)
	if err != nil || queued {
		t.Fatalf("duplicate RetryFailed while pending = (%v, %v), want (false, nil)", queued, err)
	}

	// Mark both stages completed and confirm RetryFailed does not re-queue finished transcripts.
	cs, err := s.GetChatSession(ctx, "codex:retry-exhausted")
	if err != nil {
		t.Fatalf("GetChatSession: %v", err)
	}
	savedDoc, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "krakozhia",
		Name:             "chat-codex-retry-exhausted",
		DocType:          "chat",
		Title:            "Exhausted chat",
		Content:          "# Exhausted chat\n\nDistilled summary.\n",
		SourceAgent:      "codex",
		SkipEnrichDoc:    true,
		SkipRefreshBrief: true,
	})
	if err != nil {
		t.Fatalf("SaveDocument: %v", err)
	}
	if err := s.MarkChatDistilled(ctx, cs.ID, savedDoc.ID, cs.TranscriptHash); err != nil {
		t.Fatalf("MarkChatDistilled: %v", err)
	}
	if err := s.MarkChatLearningsExtracted(ctx, cs.ID, cs.TranscriptHash); err != nil {
		t.Fatalf("MarkChatLearningsExtracted: %v", err)
	}
	queued, err = s.UpsertChatSession(ctx, retryIn)
	if err != nil || queued {
		t.Fatalf("RetryFailed on already distilled transcript = (%v, %v), want (false, nil)", queued, err)
	}
}
