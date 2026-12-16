package enrich_test

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"math"
	"os"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/enrich"
	"github.com/rustatian/krakozhia/internal/inference"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestParseDocMeta(t *testing.T) {
	t.Parallel()

	peers := []string{
		"krakozhia/old-spec",
		"krakozhia/related-doc",
		"krakozhia/self-doc",
	}

	cases := []struct {
		name        string
		raw         string
		wantSum     string
		wantTags    []string
		wantLinks   []enrich.SupersedeHint
		wantRelated []enrich.SupersedeHint
		wantErr     bool
	}{
		{
			name:        "raw json normalizes tags and resolves 1-based peer indices while filtering invalid self and duplicates",
			raw:         `{"summary":"  pgvector design  ","tags":["Postgres","pgvector","postgres","  Go "],"possible_supersedes":[{"index":1,"reason":"replaces S3 Vectors"},{"index":3,"reason":"self"},{"index":0,"reason":"zero"},{"index":99,"reason":"out of range"}],"related_docs":[{"index":2,"reason":"shares vector index"},{"index":1,"reason":"duplicate of supersede"},{"index":3,"reason":"self"},{"index":-1,"reason":"negative"}]}`,
			wantSum:     "pgvector design",
			wantTags:    []string{"postgres", "pgvector", "go"},
			wantLinks:   []enrich.SupersedeHint{{ID: "krakozhia/old-spec", Reason: "replaces S3 Vectors"}},
			wantRelated: []enrich.SupersedeHint{{ID: "krakozhia/related-doc", Reason: "shares vector index"}},
		},
		{
			name:     "fenced json block accepted",
			raw:      "```json\n{\"summary\":\"Brief summary.\",\"tags\":[\"k8s\"]}\n```",
			wantSum:  "Brief summary.",
			wantTags: []string{"k8s"},
		},
		{
			name:     "string tags normalized",
			raw:      `{"summary":"String tags summary.","tags":"Go, Postgres - pgvector"}`,
			wantSum:  "String tags summary.",
			wantTags: []string{"go", "postgres", "pgvector"},
		},
		{
			name:    "invalid json fails",
			raw:     "not json at all",
			wantErr: true,
		},
		{
			name:    "empty summary fails",
			raw:     `{"summary":"   ","tags":["a"]}`,
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := enrich.ParseDocMeta(tc.raw, peers, "krakozhia/self-doc")
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got %+v", got)
				}
				return
			}
			if err != nil {
				t.Fatalf("ParseDocMeta() = %v", err)
			}
			if got.Summary != tc.wantSum || !slices.Equal(got.Tags, tc.wantTags) || !slices.Equal(got.PossibleSupersedes, tc.wantLinks) || !slices.Equal(got.RelatedDocs, tc.wantRelated) {
				t.Fatalf("got %+v, want sum=%q tags=%v links=%+v related=%+v", got, tc.wantSum, tc.wantTags, tc.wantLinks, tc.wantRelated)
			}
		})
	}
}

func TestParseDocLinks(t *testing.T) {
	t.Parallel()

	peers := []string{
		"krakozhia/doc-1",
		"krakozhia/doc-2",
		"krakozhia/doc-3",
		"krakozhia/doc-4",
		"krakozhia/doc-5",
		"krakozhia/doc-6",
		"krakozhia/doc-7",
		"krakozhia/self-doc",
	}

	cases := []struct {
		name        string
		raw         string
		wantSup     []enrich.SupersedeHint
		wantRelated []enrich.SupersedeHint
		wantErr     bool
	}{
		{
			name:        "resolves indices enforces supersede precedence and caps related at five",
			raw:         `{"possible_supersedes":[{"index":1,"reason":" replaces doc 1 "},{"index":1,"reason":"dup"},{"index":8,"reason":"self"},{"index":0,"reason":"zero"}],"related_docs":[{"index":1,"reason":"already superseded"},{"index":2,"reason":"r2"},{"index":3,"reason":"r3"},{"index":4,"reason":"r4"},{"index":5,"reason":"r5"},{"index":6,"reason":"r6"},{"index":7,"reason":"over cap"},{"index":99,"reason":"oob"}]}`,
			wantSup:     []enrich.SupersedeHint{{ID: "krakozhia/doc-1", Reason: "replaces doc 1"}},
			wantRelated: []enrich.SupersedeHint{{ID: "krakozhia/doc-2", Reason: "r2"}, {ID: "krakozhia/doc-3", Reason: "r3"}, {ID: "krakozhia/doc-4", Reason: "r4"}, {ID: "krakozhia/doc-5", Reason: "r5"}, {ID: "krakozhia/doc-6", Reason: "r6"}},
		},
		{
			name:        "accepts quoted or bracketed index strings and skips non-numeric indices",
			raw:         `{"possible_supersedes":[{"index":"1","reason":"quoted"}],"related_docs":[{"index":"[2]","reason":"bracketed"},{"index":"abc","reason":"ignored"}]}`,
			wantSup:     []enrich.SupersedeHint{{ID: "krakozhia/doc-1", Reason: "quoted"}},
			wantRelated: []enrich.SupersedeHint{{ID: "krakozhia/doc-2", Reason: "bracketed"}},
		},
		{
			name: "empty link arrays succeed",
			raw:  `{"possible_supersedes":[],"related_docs":[]}`,
		},
		{
			name:    "invalid json fails",
			raw:     `{not json`,
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			sup, rel, err := enrich.ParseDocLinks(tc.raw, peers, "krakozhia/self-doc")
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got sup=%+v rel=%+v", sup, rel)
				}
				return
			}
			if err != nil {
				t.Fatalf("ParseDocLinks() = %v", err)
			}
			if !slices.Equal(sup, tc.wantSup) || !slices.Equal(rel, tc.wantRelated) {
				t.Fatalf("got sup=%+v rel=%+v, want sup=%+v rel=%+v", sup, rel, tc.wantSup, tc.wantRelated)
			}
		})
	}
}

func TestBackoff(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		attempt int
		want    time.Duration
	}{
		{name: "first attempt", attempt: 1, want: 30 * time.Second},
		{name: "second attempt", attempt: 2, want: 60 * time.Second},
		{name: "fourth attempt", attempt: 4, want: 4 * time.Minute},
		{name: "capped at 15m", attempt: 10, want: 15 * time.Minute},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := enrich.Backoff(tc.attempt); got != tc.want {
				t.Fatalf("Backoff(%d) = %v, want %v", tc.attempt, got, tc.want)
			}
		})
	}
}

type mockInference struct {
	chatCalls        int
	embedCalls       int
	failChat         bool
	extractPrompt    string
	extractJSONReply string
	extractChatCalls int
	verifyPrompts    []string
	verifyReplyFn    func(userPrompt string) string
	verifyChatCalls  int
	docMetaPrompt     string
	docMetaReply      string
	docMetaErr        func() error
	noteMetaReply     string
	noteMetaErr       func() error
	docLinksPrompt    string
	docLinksReply     string
	docMetaMaxTokens  int
	docLinksMaxTokens int
	briefPrompts      []string
	briefReplyFn      func(userPrompt string) string
	briefMaxTokens    int
	onDocMetaChat     func()
	onDocLinksChat    func()
	embedFn           func(text string) []float32
}

func (m *mockInference) EmbedDocument(_ context.Context, text string) ([]float32, error) {
	m.embedCalls++
	if m.embedFn != nil {
		return m.embedFn(text), nil
	}
	v := make([]float32, 1024)
	v[0] = 1.0
	return v, nil
}

func (m *mockInference) EmbedDocuments(ctx context.Context, texts []string) ([][]float32, error) {
	out := make([][]float32, len(texts))
	for i, text := range texts {
		vec, err := m.EmbedDocument(ctx, text)
		if err != nil {
			return nil, err
		}
		out[i] = vec
	}
	return out, nil
}

func (m *mockInference) ChatJSON(ctx context.Context, sys, user string, maxTokens int) (string, error) {
	if strings.Contains(sys, "conversation") && !strings.Contains(sys, "collaboration learnings") {
		return "", errors.New("distill_chat must use Chat instead of ChatJSON")
	}
	return m.Chat(ctx, sys, user, maxTokens)
}

func (m *mockInference) Chat(_ context.Context, sys, user string, maxTokens int) (string, error) {
	m.chatCalls++
	if m.failChat {
		return "", errors.New("gpu offline")
	}
	if strings.Contains(sys, "learning verifier and consolidator") {
		m.verifyChatCalls++
		m.verifyPrompts = append(m.verifyPrompts, user)
		if m.verifyReplyFn != nil {
			return m.verifyReplyFn(user), nil
		}
		return `{"verdict":"KEEP","reason":"novel durable rule"}`, nil
	}
	if strings.Contains(sys, "collaboration learnings") {
		m.extractChatCalls++
		m.extractPrompt = user
		if m.extractJSONReply != "" {
			return m.extractJSONReply, nil
		}
		return `{"learnings":[]}`, nil
	}
	if strings.Contains(sys, "contextual") {
		return "<think>reasoning about chunk</think>\nThis section covers storage details in Vector Design.", nil
	}
	if strings.Contains(sys, "project brief") {
		m.briefPrompts = append(m.briefPrompts, user)
		m.briefMaxTokens = maxTokens
		if m.briefReplyFn != nil {
			return m.briefReplyFn(user), nil
		}
		if strings.Contains(user, "Project Roadmap") || strings.Contains(user, "Organization Direction Map") {
			return "# core\n\nUses Rust ZTS runtime. Planned roadmap includes message brokers and streams (rapira-rs/rapira#37).", nil
		}
		return "# krakozhia\n\nUses PostgreSQL with pgvector 0.8.7. Latest p95 recall: 42.5 ms.", nil
	}
	if strings.Contains(sys, "organization-wide GitHub roadmap") {
		return "## Ecosystem Overview\nRapira Rust ecosystem.\n\n## Planned Features and Active Epics\n- rapira-rs/rapira#37: Unified transport interface for HTTP, gRPC, brokers, and streams.\n\n## Architectural Directions and Extension Points\nKeep core runtime traits transport-agnostic for future message queues and streams.", nil
	}
	if strings.Contains(sys, "project GitHub roadmap") {
		return "## Current Scope\nHTTP and gRPC PHP worker server.\n\n## Planned Features and Epics\n- rapira-rs/rapira#37: Add broker and stream transports.\n\n## Future Directions and Design Constraints\nAvoid HTTP-only assumptions in request traits.", nil
	}
	if strings.Contains(sys, "conversation") {
		return "Title: Chat History Design\nSummary: Decided to distill transcripts asynchronously on RX 9070 XT.\nTags: chat, gpu, postgres\n\n---\n## Context and Goal\nStore cross-model chat history.\n\n## Decisions Made\nDistill transcripts into versioned chat documents.\n\n## Changes and Outcomes\nAdded chat_sessions table.\n\n## Open Questions\nNone.", nil
	}
	if strings.Contains(sys, "graph links between a knowledge document") {
		m.docLinksPrompt = user
		m.docLinksMaxTokens = maxTokens
		if m.onDocLinksChat != nil {
			m.onDocLinksChat()
		}
		if m.docLinksReply != "" {
			return m.docLinksReply, nil
		}
		return `{"possible_supersedes":[],"related_docs":[]}`, nil
	}
	if strings.Contains(user, "Existing documents") {
		m.docMetaPrompt = user
		m.docMetaMaxTokens = maxTokens
		if m.onDocMetaChat != nil {
			m.onDocMetaChat()
		}
		if m.docMetaErr != nil {
			if err := m.docMetaErr(); err != nil {
				return "", err
			}
		}
		if m.docMetaReply != "" {
			return m.docMetaReply, nil
		}
		return `{"summary":"Vector storage architecture.","tags":["PostgreSQL","pgvector"],"possible_supersedes":[{"index":1,"reason":"replaces old spec"}]}`, nil
	}
	if m.noteMetaErr != nil {
		if err := m.noteMetaErr(); err != nil {
			return "", err
		}
	}
	if m.noteMetaReply != "" {
		return m.noteMetaReply, nil
	}
	return `{"summary":"GPU note summary.","tags":["gpu","vulkan"]}`, nil
}

func openEnrichTestStore(t *testing.T) *store.Store {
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
	schema := "krakozhia_enr_" + hex.EncodeToString(raw[:])

	adminStore, err := store.Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		adminStore.Close()
		t.Fatalf("create schema: %v", err)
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
	return s
}

func TestWorkerIntegrationAndIdempotency(t *testing.T) {
	st := openEnrichTestStore(t)
	ctx := context.Background()

	// Seed an older document that the new doc will supersede.
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "old-spec",
		DocType: "spec",
		Title:   "Old S3 Spec",
		Content: "# Old S3 Spec\n\nUsed S3 Vectors.\n",
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Old S3 Spec", Content: "Used S3 Vectors."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument old-spec: %v", err)
	}
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "pg-spec",
		DocType: "spec",
		Title:   "Vector Design",
		Content: "# Vector Design\n\n## Storage\nUses pgvector.\n",
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Vector Design > Storage", Content: "Uses pgvector."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument pg-spec: %v", err)
	}
	if err := st.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          "krakozhia/gpu",
		Project:     "krakozhia",
		NoteType:    "reference",
		Name:        "GPU setup",
		Description: "RX 9070 XT on wodka-3",
		Content:     "llama-server Vulkan router mode.",
	}); err != nil {
		t.Fatalf("UpsertNote: %v", err)
	}
	if _, err := st.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project: "krakozhia",
		Suite:   "recall",
		Metric:  "p95_ms",
		Value:   42.5,
		Unit:    "ms",
		Status:  "baseline",
	}); err != nil {
		t.Fatalf("RecordBenchmark: %v", err)
	}

	inf := &mockInference{failChat: true}
	w := enrich.New(enrich.Config{
		Store:        st,
		Inference:    inf,
		PollInterval: 10 * time.Millisecond,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	// First job fails while GPU is offline without blocking writes.
	didWork, err := w.ProcessOnce(ctx)
	if !didWork || err == nil {
		t.Fatalf("expected failed job while GPU offline, got didWork=%v err=%v", didWork, err)
	}

	// Recover GPU, make retry immediately eligible, and drain all queued jobs.
	inf.failChat = false
	if err := st.Exec(ctx, `UPDATE enrichment_jobs SET run_after = NOW()`); err != nil {
		t.Fatalf("reset run_after: %v", err)
	}
	for i := 0; i < 20; i++ {
		worked, err := w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("ProcessOnce step %d: %v", i, err)
		}
		if !worked {
			break
		}
	}

	doc, err := st.GetDocument(ctx, "krakozhia/pg-spec", 0)
	if err != nil || doc.Summary != "Vector storage architecture." || !slices.Equal(doc.Tags, []string{"postgresql", "pgvector"}) {
		t.Fatalf("enriched doc = %+v, err=%v", doc, err)
	}
	chunks, err := st.ListChunks(ctx, "krakozhia/pg-spec")
	if err != nil || len(chunks) != 1 || chunks[0].ContextPrefix != "This section covers storage details in Vector Design." {
		t.Fatalf("enriched chunks = %+v, err=%v", chunks, err)
	}
	links, err := st.ListRecordLinks(ctx, "doc", "krakozhia/old-spec")
	if err != nil || len(links) != 1 || links[0].SourceID != "krakozhia/pg-spec" {
		t.Fatalf("record links = %+v, err=%v", links, err)
	}
	note, err := st.GetNote(ctx, "krakozhia/gpu")
	if err != nil || note.Summary != "GPU note summary." {
		t.Fatalf("enriched note = %+v, err=%v", note, err)
	}
	brief, err := st.GetProjectBrief(ctx, "krakozhia")
	if err != nil || !strings.Contains(brief.BriefMD, "42.5 ms") {
		t.Fatalf("brief = %+v, err=%v", brief, err)
	}

	// Refresh once so the brief reflects all newly enriched summaries, then verify a repeat refresh is a no-op.
	if err := st.Exec(ctx, `INSERT INTO enrichment_jobs (job_type, target_kind, target_id) VALUES ('refresh_brief', 'project', 'krakozhia')`); err != nil {
		t.Fatalf("insert refresh_brief 1: %v", err)
	}
	if _, err := w.ProcessOnce(ctx); err != nil {
		t.Fatalf("ProcessOnce refresh_brief 1: %v", err)
	}
	chatsBefore := inf.chatCalls
	if err := st.Exec(ctx, `INSERT INTO enrichment_jobs (job_type, target_kind, target_id) VALUES ('refresh_brief', 'project', 'krakozhia')`); err != nil {
		t.Fatalf("insert refresh_brief 2: %v", err)
	}
	worked, err := w.ProcessOnce(ctx)
	if err != nil || !worked {
		t.Fatalf("idempotent refresh_brief = worked:%v err:%v", worked, err)
	}
	if inf.chatCalls != chatsBefore {
		t.Fatalf("expected 0 chat calls when source_hash matches, got %d", inf.chatCalls-chatsBefore)
	}

	// Verify distill_chat creates a doc_type=chat document with summary/tags, preserves session updated_at, clears raw_excerpt, and updates brief.
	chatTime := time.Date(2026, 11, 18, 18, 0, 0, 0, time.UTC)
	queued, err := st.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "antigravity",
		ExternalID:  "97826401-98c5-47d1-911c-e5ce4b7fa8d6",
		Project:     "krakozhia",
		Title:       "Chat History Session",
		RawExcerpt:  "User: Store all chat histories.\nAssistant: We will distill them into versioned chat documents.",
		UpdatedAt:   &chatTime,
	})
	if err != nil || !queued {
		t.Fatalf("UpsertChatSession = %v, %v", queued, err)
	}
	for i := 0; i < 10; i++ {
		w2, err := w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("ProcessOnce distill step %d: %v", i, err)
		}
		if !w2 {
			break
		}
	}
	chatSession, err := st.GetChatSession(ctx, "antigravity:97826401-98c5-47d1-911c-e5ce4b7fa8d6")
	if err != nil || chatSession.RawExcerpt != "" || chatSession.DocumentID == nil {
		t.Fatalf("distilled chat session = %+v, err=%v", chatSession, err)
	}
	chatDoc, err := st.GetDocument(ctx, *chatSession.DocumentID, 0)
	if err != nil || chatDoc.DocType != "chat" || chatDoc.Summary == "" || len(chatDoc.Tags) == 0 {
		t.Fatalf("distilled chat doc = %+v, err=%v", chatDoc, err)
	}
	if gotDate := chatDoc.UpdatedAt.UTC().Format(time.DateOnly); gotDate != "2026-11-18" {
		t.Fatalf("distilled chat doc updated_at = %q, want 2026-11-18", gotDate)
	}

	// Verify GitHub roadmap distillation (embed_github_item, distill_org_roadmap, distill_project_roadmap)
	// flows into the project brief for an active chat project alias ("core" -> "rapira-rs/rapira")
	// while skipping zero-chat sibling project ("rapira").
	if _, err := st.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "codex",
		ExternalID:  "core-roadmap-chat",
		Project:     "core",
		Title:       "Core transport planning",
		RawExcerpt:  "User: Plan broker trait.\nAssistant: Unify queues and streams.",
		UpdatedAt:   &chatTime,
	}); err != nil {
		t.Fatalf("UpsertChatSession core: %v", err)
	}
	if err := st.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName:    "rapira-rs/rapira",
		Owner:       "rapira-rs",
		Name:        "rapira",
		Project:     "rapira",
		Description: "Rust PHP application server",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}
	if err := st.UpsertProjectRepo(ctx, "core", "rapira-rs/rapira"); err != nil {
		t.Fatalf("UpsertProjectRepo: %v", err)
	}
	if _, err := st.UpsertGitHubItem(ctx, store.GitHubItem{
		ID:             "rapira-rs/rapira#issue:37",
		RepoFullName:   "rapira-rs/rapira",
		Owner:          "rapira-rs",
		Project:        "rapira",
		Kind:           "issue",
		Number:         37,
		State:          "open",
		IssueType:      "Feature",
		Title:          "Unified broker and stream transport trait",
		Body:           "Design transport interface for HTTP, gRPC, message queues, brokers, and streams.",
		Labels:         []string{"architecture"},
		SubIssuesTotal: 8,
	}); err != nil {
		t.Fatalf("UpsertGitHubItem: %v", err)
	}
	if err := st.EnqueueJob(ctx, "distill_org_roadmap", "org", "rapira-rs"); err != nil {
		t.Fatalf("EnqueueJob org roadmap: %v", err)
	}
	if err := st.EnqueueJob(ctx, "distill_project_roadmap", "project", "core"); err != nil {
		t.Fatalf("EnqueueJob project roadmap: %v", err)
	}
	for i := 0; i < 20; i++ {
		worked, err := w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("ProcessOnce roadmap step %d: %v", i, err)
		}
		if !worked {
			break
		}
	}
	orgDoc, err := st.GetDocument(ctx, "rapira-rs/org-roadmap", 0)
	if err != nil || orgDoc.DocType != "roadmap" || !strings.Contains(orgDoc.ContentMD, "rapira-rs/rapira#37") {
		t.Fatalf("org roadmap = %+v, err=%v", orgDoc, err)
	}
	projDoc, err := st.GetDocument(ctx, "core/roadmap", 0)
	if err != nil || projDoc.DocType != "roadmap" || !strings.Contains(projDoc.ContentMD, "broker and stream") {
		t.Fatalf("project roadmap = %+v, err=%v", projDoc, err)
	}
	coreBrief, err := st.GetProjectBrief(ctx, "core")
	if err != nil || !strings.Contains(coreBrief.BriefMD, "rapira-rs/rapira#37") {
		t.Fatalf("core brief missing roadmap context: %+v, err=%v", coreBrief, err)
	}
	if _, err := st.GetProjectBrief(ctx, "rapira-rs"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected no project brief for org owner rapira-rs, got err=%v", err)
	}
	if _, err := st.GetProjectBrief(ctx, "rapira"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected no project brief for zero-chat repo project rapira, got err=%v", err)
	}
}

func TestParseChatDistill(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name      string
		raw       string
		fallback  string
		wantTitle string
		wantSum   string
		wantTags  []string
		wantMD    string
		wantErr   bool
	}{
		{
			name:      "parses structured markdown with latex backslashes",
			raw:       "Title: Verify heap push path length bound\nSummary: Check whether \\(\\lfloor \\log_2 h \\rfloor\\) includes the added element.\nTags: GPU, Talos, Heaps\n\n---\n## Context and Goal\nVerify \\(\\lfloor \\log_2 h \\rfloor\\) in `chapter2.html`.\n\n---\n## Decisions Made\nKeep explicit derivation.",
			fallback:  "Fallback",
			wantTitle: "Verify heap push path length bound",
			wantSum:   `Check whether \(\lfloor \log_2 h \rfloor\) includes the added element.`,
			wantTags:  []string{"gpu", "talos", "heaps"},
			wantMD:    "## Context and Goal\nVerify \\(\\lfloor \\log_2 h \\rfloor\\) in `chapter2.html`.\n\n---\n## Decisions Made\nKeep explicit derivation.",
		},
		{
			name:      "parses hyphen-separated string tags",
			raw:       "Title: Editorial Review\nSummary: Checked cost analysis.\nTags: rust - python - cost-analysis - review\n---\n## Context and Goal\nVerify editorial.",
			fallback:  "Fallback",
			wantTitle: "Editorial Review",
			wantSum:   "Checked cost analysis.",
			wantTags:  []string{"rust", "python", "cost-analysis", "review"},
			wantMD:    "## Context and Goal\nVerify editorial.",
		},
		{
			name:      "parses space-and-comma-separated string tags",
			raw:       "Title: Fixer Pass\nSummary: Fixed claims.\nTags: rust, html python\n---\n## Changes and Outcomes\nUpdated claims.",
			fallback:  "Fallback",
			wantTitle: "Fixer Pass",
			wantSum:   "Fixed claims.",
			wantTags:  []string{"rust", "html", "python"},
			wantMD:    "## Changes and Outcomes\nUpdated claims.",
		},
		{
			name:      "parses header without rule separator before first heading",
			raw:       "Title: Direct Heading\nSummary: Model omitted rule separator.\nTags: go\n\n## Decisions Made\nProceed with heading.",
			fallback:  "Fallback",
			wantTitle: "Direct Heading",
			wantSum:   "Model omitted rule separator.",
			wantTags:  []string{"go"},
			wantMD:    "## Decisions Made\nProceed with heading.",
		},
		{
			name:      "parses yaml frontmatter delimited by opening and closing rules",
			raw:       "---\nTitle: Frontmatter Style\nSummary: Wrapped in rules.\nTags: k8s, helm\n---\n## Context and Goal\nDeploy update.",
			fallback:  "Fallback",
			wantTitle: "Frontmatter Style",
			wantSum:   "Wrapped in rules.",
			wantTags:  []string{"k8s", "helm"},
			wantMD:    "## Context and Goal\nDeploy update.",
		},
		{
			name:      "parses bold header keys while preserving bold summary values",
			raw:       "- **Title:** GPU Setup\n**Summary**: **Switched** to Gemma 4 12B.\n- Tags: gpu, gemma4\n---\n## Decisions Made\nUse Gemma 4.",
			fallback:  "Fallback",
			wantTitle: "GPU Setup",
			wantSum:   "**Switched** to Gemma 4 12B.",
			wantTags:  []string{"gpu", "gemma4"},
			wantMD:    "## Decisions Made\nUse Gemma 4.",
		},
		{
			name:      "strips think block and outer markdown fence",
			raw:       "<think>reasoning here</think>\n```markdown\nTitle: GPU Setup\nSummary: Switched to Gemma 4 12B.\nTags: gpu, gemma4\n---\n## Decisions Made\nUse Gemma 4.\n```",
			fallback:  "Fallback",
			wantTitle: "GPU Setup",
			wantSum:   "Switched to Gemma 4 12B.",
			wantTags:  []string{"gpu", "gemma4"},
			wantMD:    "## Decisions Made\nUse Gemma 4.",
		},
		{
			name:      "preserves trailing code fence inside markdown body",
			raw:       "Title: Test Run\nSummary: Verified tests pass.\nTags: go\n---\n## Changes and Outcomes\n```sh\ngo test ./...\n```",
			fallback:  "Fallback",
			wantTitle: "Test Run",
			wantSum:   "Verified tests pass.",
			wantTags:  []string{"go"},
			wantMD:    "## Changes and Outcomes\n```sh\ngo test ./...\n```",
		},
		{
			name:      "falls back title summary and tags when header values are blank",
			raw:       "Title:\nSummary:\nTags:\n---\n## Decisions Made\nKept defaults.",
			fallback:  "Original Chat Title",
			wantTitle: "Original Chat Title",
			wantSum:   "Original Chat Title",
			wantTags:  []string{"chat"},
			wantMD:    "## Decisions Made\nKept defaults.",
		},
		{
			name:     "raw json object rejected for retry",
			raw:      `{"title":"GPU Setup","summary":"Summary","tags":["gpu"],"markdown":"## Decisions Made\nUse VFIO."}`,
			fallback: "Fallback",
			wantErr:  true,
		},
		{
			name:     "truncated json object rejected for retry",
			raw:      `{"title":"Truncated","summary":"bound \u2080\u2081`,
			fallback: "Fallback",
			wantErr:  true,
		},
		{
			name:     "plain markdown without metadata header rejected for retry",
			raw:      "# Plain Markdown Title\n\n## Decisions Made\nKept simple config.\n",
			fallback: "Fallback",
			wantErr:  true,
		},
		{
			name:     "header without markdown body fails",
			raw:      "Title: Empty Body\nSummary: Only header.\nTags: go\n---\n   ",
			fallback: "Fallback",
			wantErr:  true,
		},
		{
			name:     "empty response fails",
			raw:      "   ",
			fallback: "Fallback",
			wantErr:  true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := enrich.ParseChatDistill(tc.raw, tc.fallback)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got %+v", got)
				}
				return
			}
			if err != nil {
				t.Fatalf("ParseChatDistill() err = %v", err)
			}
			if got.Title != tc.wantTitle || got.Summary != tc.wantSum || !slices.Equal(got.Tags, tc.wantTags) || got.Markdown != tc.wantMD {
				t.Fatalf("ParseChatDistill() = %+v, want title=%q sum=%q tags=%v md=%q", got, tc.wantTitle, tc.wantSum, tc.wantTags, tc.wantMD)
			}
		})
	}
}

func TestQuoteMatchesUserTurns(t *testing.T) {
	t.Parallel()

	excerpt := strings.Join([]string{
		"User: Never add (#78) at the end of ticket titles.\nKeep Conventional Commits clean.",
		"Assistant: Understood. I will list every file and wait for your approval before deleting anything.",
		"[... middle turns omitted ...]",
		"tail of an omitted assistant reply mentioning secret rule xyzzy.",
		"User: Always run go install in fish with default GOBIN.",
	}, "\n\n")

	cases := []struct {
		name  string
		quote string
		want  bool
	}{
		{
			name:  "exact quote inside user turn matches",
			quote: "Never add (#78) at the end of ticket titles.",
			want:  true,
		},
		{
			name:  "case and whitespace differences match",
			quote: "  never   add (#78) at the end   of ticket titles. ",
			want:  true,
		},
		{
			name:  "surrounding quotes stripped before matching",
			quote: `"Always run go install in fish with default GOBIN."`,
			want:  true,
		},
		{
			name:  "multiline user turn matches across newline",
			quote: "end of ticket titles. Keep Conventional Commits clean.",
			want:  true,
		},
		{
			name:  "quote present only in assistant turn rejected",
			quote: "I will list every file and wait for your approval",
			want:  false,
		},
		{
			name:  "paraphrased quote rejected",
			quote: "Do not append issue numbers to PR titles.",
			want:  false,
		},
		{
			name:  "unlabeled fragment after omission marker not treated as user turn",
			quote: "mentioning secret rule xyzzy",
			want:  false,
		},
		{
			name:  "too-short trivial quote rejected",
			quote: "clean",
			want:  false,
		},
		{
			name:  "empty quote rejected",
			quote: "   ",
			want:  false,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := enrich.QuoteMatchesUserTurns(excerpt, tc.quote); got != tc.want {
				t.Fatalf("QuoteMatchesUserTurns(%q) = %v, want %v", tc.quote, got, tc.want)
			}
		})
	}
}

func TestFormatUserFocusedExcerpt(t *testing.T) {
	t.Parallel()

	longAssistant := strings.Repeat("assistant narration detail ", 40)
	cases := []struct {
		name           string
		raw            string
		maxRunes       int
		wantContains   []string
		wantNotContain []string
	}{
		{
			name: "preserves full user turns while compacting long assistant turns",
			raw: "User: Keep AGENTS.md general and store rules in krakozhia.\n\n" +
				"Assistant: " + longAssistant + "\n\n" +
				"User: Do not add (#78) to titles.",
			maxRunes: 16000,
			wantContains: []string{
				"User: Keep AGENTS.md general and store rules in krakozhia.",
				"User: Do not add (#78) to titles.",
				"Assistant: ",
				" ... ",
			},
		},
		{
			name: "drops unlabeled truncated fragment after middle omission marker",
			raw: "User: First user message.\n\n" +
				"[... middle turns omitted ...]\n\n" +
				"dangling assistant tail fragment\n\n" +
				"User: Second user message.",
			maxRunes: 16000,
			wantContains: []string{
				"User: First user message.",
				"[... middle turns omitted ...]",
				"User: Second user message.",
			},
			wantNotContain: []string{"dangling assistant tail fragment"},
		},
		{
			name:         "falls back cleanly when transcript has no role prefixes",
			raw:          "Plain conversation text without explicit turn prefixes.",
			maxRunes:     30,
			wantContains: []string{"Plain conversation text withou"},
		},
		{
			name:         "preserves user turn longer than 2000 runes up to 4000 runes",
			raw:          "User: " + strings.Repeat("a", 2500) + " tail-rule-marker\n\nAssistant: ok",
			maxRunes:     16000,
			wantContains: []string{"tail-rule-marker"},
		},
		{
			name: "drops middle assistant turns before dropping user turns",
			raw: "User: Opening goal.\n\n" +
				"Assistant: " + strings.Repeat("middle-asst-1 ", 30) + "\n\n" +
				"User: Middle standing preference: always use switch.\n\n" +
				"Assistant: " + strings.Repeat("middle-asst-2 ", 30) + "\n\n" +
				"User: Final closing rule.\n\n" +
				"Assistant: Final confirmation.",
			maxRunes: 260,
			wantContains: []string{
				"User: Opening goal.",
				"User: Middle standing preference: always use switch.",
				"User: Final closing rule.",
			},
			wantNotContain: []string{
				"middle-asst-1",
				"middle-asst-2",
			},
		},
		{
			name: "preserves opening and closing user corrections when user turns exceed maxRunes",
			raw: "User: Opening project setup question.\n\n" +
				"Assistant: Setup done.\n\n" +
				"User: " + strings.Repeat("verbose middle prompt text ", 30) + "\n\n" +
				"Assistant: Worked on it.\n\n" +
				"User: Never hard-wrap Markdown prose in docs.",
			maxRunes: 240,
			wantContains: []string{
				"User: Opening project setup question.",
				"[... middle turns omitted ...]",
				"User: Never hard-wrap Markdown prose in docs.",
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := enrich.FormatUserFocusedExcerpt(tc.raw, tc.maxRunes)
			for _, sub := range tc.wantContains {
				if !strings.Contains(got, sub) {
					t.Fatalf("FormatUserFocusedExcerpt missing %q in:\n%s", sub, got)
				}
			}
			for _, banned := range tc.wantNotContain {
				if strings.Contains(got, banned) {
					t.Fatalf("FormatUserFocusedExcerpt unexpectedly contained %q in:\n%s", banned, got)
				}
			}
			if len([]rune(got)) > tc.maxRunes {
				t.Fatalf("len(runes) = %d, want <= %d", len([]rune(got)), tc.maxRunes)
			}
		})
	}
}

func TestParseExtractedLearnings(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name       string
		raw        string
		wantIDs    []string
		wantCats   []string
		wantScopes []string
		wantLangs  [][]string
		wantErr    bool
	}{
		{
			name:       "empty learnings array returns no candidates",
			raw:        `{"learnings":[]}`,
			wantIDs:    nil,
			wantCats:   nil,
			wantScopes: nil,
		},
		{
			name:       "normalizes slug category scope languages trigger applies_to and strips think fence",
			raw:        "<think>checking feedback</think>\n```json\n{\"learnings\":[{\"id\":\"Prefer Small/PRs!\",\"scope\":\"General\",\"languages\":[\"Golang\",\"rs\",\"go\",\"none\",\"bad/lang\"],\"category\":\"Workflow\",\"trigger\":\"Explicit_Rule\",\"applies_to\":\"Standing_Policy\",\"title\":\"Prefer small pull requests\",\"content\":\"Keep one feature per pull request.\",\"user_quote\":\"Always keep PRs small.\"}]}\n```",
			wantIDs:    []string{"prefer-small-prs"},
			wantCats:   []string{"workflow"},
			wantScopes: []string{"general"},
			wantLangs:  [][]string{{"go", "rust"}},
		},
		{
			name:       "deduplicates slugs and drops incomplete rows without user_quote",
			raw:        `{"learnings":[{"id":"rule-one","scope":"project","category":"style","trigger":"explicit_rule","applies_to":"standing_policy","title":"One","content":"First rule.","user_quote":"Always use rule one."},{"id":"rule-one","category":"style","trigger":"explicit_rule","applies_to":"standing_policy","title":"Dup","content":"Duplicate slug.","user_quote":"Always use rule one."},{"id":"missing-quote","category":"style","trigger":"explicit_rule","applies_to":"standing_policy","title":"No quote","content":"Missing user quote.","user_quote":"  "},{"id":"missing-body","category":"style","trigger":"explicit_rule","applies_to":"standing_policy","title":"No body","content":"  ","user_quote":"Some quote."},{"id":"rule-two","scope":"general","category":"discussion","trigger":"behavior_correction","applies_to":"standing_policy","title":"Two","content":"Second rule.","user_quote":"Do not do that again."}]}`,
			wantIDs:    []string{"rule-one", "rule-two"},
			wantCats:   []string{"style", "discussion"},
			wantScopes: []string{"project", "general"},
		},
		{
			name:    "malformed json fails for retry",
			raw:     `{"learnings":[{"id":"broken"`,
			wantErr: true,
		},
		{
			name:       "empty and non-canonical categories default to workflow empty scope defaults to project and punctuation-only id dropped",
			raw:        `{"learnings":[{"id":"!!!","category":"style","trigger":"explicit_rule","applies_to":"standing_policy","title":"Drop me","content":"Invalid slug.","user_quote":"Always drop punctuation."},{"id":"default-cat","category":"","trigger":"explicit_rule","applies_to":"standing_policy","title":"Default category","content":"Uses workflow.","user_quote":"Always use workflow."},{"id":"non-canonical-cat","category":"collaboration","trigger":"explicit_rule","applies_to":"standing_policy","title":"Normalized category","content":"Maps unknown category to workflow.","user_quote":"Always normalize categories."}]}`,
			wantIDs:    []string{"default-cat", "non-canonical-cat"},
			wantCats:   []string{"workflow", "workflow"},
			wantScopes: []string{"project", "project"},
		},
		{
			name:    "null learnings field fails for retry",
			raw:     `{"learnings":null}`,
			wantErr: true,
		},
		{
			name:    "missing learnings field fails for retry",
			raw:     `{"title":"wrong schema"}`,
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := enrich.ParseExtractedLearnings(tc.raw)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got %+v", got)
				}
				return
			}
			if err != nil {
				t.Fatalf("ParseExtractedLearnings() err = %v", err)
			}
			var gotIDs, gotCats, gotScopes []string
			for _, item := range got {
				gotIDs = append(gotIDs, item.ID)
				gotCats = append(gotCats, item.Category)
				gotScopes = append(gotScopes, item.Scope)
			}
			if !slices.Equal(gotIDs, tc.wantIDs) || !slices.Equal(gotCats, tc.wantCats) || !slices.Equal(gotScopes, tc.wantScopes) {
				t.Fatalf("got ids=%v cats=%v scopes=%v, want ids=%v cats=%v scopes=%v", gotIDs, gotCats, gotScopes, tc.wantIDs, tc.wantCats, tc.wantScopes)
			}
			for i, wantLang := range tc.wantLangs {
				if !slices.Equal(got[i].Languages, wantLang) {
					t.Fatalf("item[%d] languages = %v, want %v", i, got[i].Languages, wantLang)
				}
			}
		})
	}
}

func TestFilterExtractedLearnings(t *testing.T) {
	t.Parallel()

	excerpt := strings.Join([]string{
		"User: Probably we should revert 8.6 php for rr temporal in 883, looks like sdk-php is not ready yet.",
		"Assistant: I will list every file before deleting anything.",
		"User: Never add (#78) at the end of ticket titles. Always keep commits granular. Prefer official deps. Always use fish default GOBIN.",
	}, "\n\n")

	cases := []struct {
		name    string
		items   []enrich.ExtractedLearning
		wantIDs []string
	}{
		{
			name: "keeps explicit_rule standing_policy with grounded user quote",
			items: []enrich.ExtractedLearning{
				{ID: "no-issue-in-titles", Trigger: "explicit_rule", AppliesTo: "standing_policy", Title: "T", Content: "C", UserQuote: "Never add (#78) at the end of ticket titles."},
			},
			wantIDs: []string{"no-issue-in-titles"},
		},
		{
			name: "keeps behavior_correction standing_policy with grounded user quote",
			items: []enrich.ExtractedLearning{
				{ID: "granular-commits", Trigger: "behavior_correction", AppliesTo: "standing_policy", Title: "T", Content: "C", UserQuote: "Always keep commits granular."},
			},
			wantIDs: []string{"granular-commits"},
		},
		{
			name: "drops situational_decision even when user quote matches",
			items: []enrich.ExtractedLearning{
				{ID: "revert-php", Trigger: "situational_decision", AppliesTo: "standing_policy", Title: "T", Content: "C", UserQuote: "revert 8.6 php for rr temporal in 883"},
			},
			wantIDs: nil,
		},
		{
			name: "drops task_requirement even when user quote matches",
			items: []enrich.ExtractedLearning{
				{ID: "task-req", Trigger: "task_requirement", AppliesTo: "standing_policy", Title: "T", Content: "C", UserQuote: "Never add (#78) at the end of ticket titles."},
			},
			wantIDs: nil,
		},
		{
			name: "drops single_task_or_pr even if trigger is explicit_rule",
			items: []enrich.ExtractedLearning{
				{ID: "one-off-pr", Trigger: "explicit_rule", AppliesTo: "single_task_or_pr", Title: "T", Content: "C", UserQuote: "revert 8.6 php for rr temporal in 883"},
			},
			wantIDs: nil,
		},
		{
			name: "drops item whose user_quote appears only in assistant turn",
			items: []enrich.ExtractedLearning{
				{ID: "assistant-quote", Trigger: "explicit_rule", AppliesTo: "standing_policy", Title: "T", Content: "C", UserQuote: "I will list every file before deleting anything."},
			},
			wantIDs: nil,
		},
		{
			name: "caps surviving items at three after filtering tactical entries first",
			items: []enrich.ExtractedLearning{
				{ID: "tactical-1", Trigger: "situational_decision", AppliesTo: "single_task_or_pr", Title: "T", Content: "C", UserQuote: "revert 8.6 php for rr temporal in 883"},
				{ID: "rule-1", Trigger: "explicit_rule", AppliesTo: "standing_policy", Title: "T1", Content: "C1", UserQuote: "Never add (#78) at the end of ticket titles."},
				{ID: "rule-2", Trigger: "explicit_rule", AppliesTo: "standing_policy", Title: "T2", Content: "C2", UserQuote: "Always keep commits granular."},
				{ID: "rule-3", Trigger: "behavior_correction", AppliesTo: "standing_policy", Title: "T3", Content: "C3", UserQuote: "Prefer official deps."},
				{ID: "rule-4", Trigger: "explicit_rule", AppliesTo: "standing_policy", Title: "T4", Content: "C4", UserQuote: "Always use fish default GOBIN."},
			},
			wantIDs: []string{"rule-1", "rule-2", "rule-3"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := enrich.FilterExtractedLearnings(tc.items, excerpt)
			var gotIDs []string
			for _, item := range got {
				gotIDs = append(gotIDs, item.ID)
			}
			if !slices.Equal(gotIDs, tc.wantIDs) {
				t.Fatalf("FilterExtractedLearnings() IDs = %v, want %v", gotIDs, tc.wantIDs)
			}
		})
	}
}

func TestWorkerExtractLearnings(t *testing.T) {
	st := openEnrichTestStore(t)
	ctx := t.Context()

	if _, err := st.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD:   "## Global Rules\n- Use short sentences.\n",
		SourceAgent: "antigravity",
	}); err != nil {
		t.Fatalf("SaveGlobalInstructions: %v", err)
	}
	if _, err := st.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "existing-active",
		Category: "discussion",
		Title:    "Existing active rule",
		Content:  "Verify claims from primary sources.",
		Status:   "active",
	}); err != nil {
		t.Fatalf("SaveLearning active: %v", err)
	}
	if _, err := st.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "dismissed-rule",
		Category: "style",
		Title:    "Dismissed rule",
		Content:  "Original rejected text.",
		Status:   "rejected",
	}); err != nil {
		t.Fatalf("SaveLearning rejected: %v", err)
	}

	chatTime := time.Date(2026, 11, 29, 14, 0, 0, 0, time.UTC)
	queued, err := st.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "antigravity",
		ExternalID:  "sess-learn-1",
		Project:     "krakozhia",
		Title:       "Auto learnings discussion",
		RawExcerpt: "User: Always keep AGENTS.md general and store concrete rules in the KB.\n\n" +
			"Assistant: Understood. I will also list every file before deleting anything.\n\n" +
			"User: For krakozhia, remember to bump the image in infrastructure after pushing to main. Also probably revert PHP 8.6 in PR 883 because sdk-php is not ready yet.",
		UpdatedAt: &chatTime,
	})
	if err != nil || !queued {
		t.Fatalf("UpsertChatSession = %v, %v", queued, err)
	}

	inf := &mockInference{
		embedFn: func(text string) []float32 {
			v := make([]float32, 1024)
			switch {
			case strings.Contains(text, "Existing active"):
				v[0] = 1.0
			case strings.Contains(text, "Dismissed"):
				v[1] = 1.0
			case strings.Contains(text, "AGENTS.md"):
				v[2] = 1.0
			case strings.Contains(text, "krakozhia image"):
				v[3] = 1.0
			default:
				v[4] = 1.0
			}
			return v
		},
		extractJSONReply: `{"learnings":[` +
			`{"id":"keep-agents-general","scope":"general","languages":[],"category":"workflow","trigger":"explicit_rule","applies_to":"standing_policy","title":"Keep AGENTS.md general","content":"Store concrete rules in krakozhia instead of AGENTS.md.","user_quote":"Always keep AGENTS.md general and store concrete rules in the KB."},` +
			`{"id":"bump-krakozhia-image","scope":"project","languages":["Golang","bad/lang"],"category":"workflow","trigger":"explicit_rule","applies_to":"standing_policy","title":"Bump krakozhia image","content":"Bump the krakozhia image in infrastructure after pushing to main.","user_quote":"remember to bump the image in infrastructure after pushing to main"},` +
			`{"id":"revert-php-883","scope":"general","category":"engineering","trigger":"situational_decision","applies_to":"single_task_or_pr","title":"Revert PHP 8.6","content":"Revert PHP when SDK is not ready.","user_quote":"probably revert PHP 8.6 in PR 883 because sdk-php is not ready yet"},` +
			`{"id":"assistant-only","scope":"general","category":"workflow","trigger":"explicit_rule","applies_to":"standing_policy","title":"List files before deleting","content":"List files before deleting anything.","user_quote":"I will also list every file before deleting anything."},` +
			`{"id":"dismissed-rule","scope":"general","category":"style","trigger":"explicit_rule","applies_to":"standing_policy","title":"Attempted overwrite","content":"Should not overwrite rejected entry.","user_quote":"Always keep AGENTS.md general"}` +
			`]}`,
	}
	w := enrich.New(enrich.Config{
		Store:        st,
		Inference:    inf,
		PollInterval: 10 * time.Millisecond,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	for i := range 15 {
		worked, err := w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("ProcessOnce step %d: %v", i, err)
		}
		if !worked {
			break
		}
	}

	if inf.extractChatCalls != 1 {
		t.Fatalf("extractChatCalls = %d, want 1", inf.extractChatCalls)
	}
	if !strings.Contains(inf.extractPrompt, "Always keep AGENTS.md general") {
		t.Fatalf("extract prompt missing transcript content:\n%s", inf.extractPrompt)
	}
	for _, banned := range []string{"Use short sentences.", "existing-active", "dismissed-rule"} {
		if strings.Contains(inf.extractPrompt, banned) {
			t.Fatalf("Stage 1 extract prompt should not dump %q:\n%s", banned, inf.extractPrompt)
		}
	}

	cs, err := st.GetChatSession(ctx, "antigravity:sess-learn-1")
	if err != nil || cs.RawExcerpt != "" || cs.DistilledHash != cs.TranscriptHash || cs.LearningsHash != cs.TranscriptHash {
		t.Fatalf("chat session after drain = %+v, err=%v", cs, err)
	}

	cand, err := st.GetLearning(ctx, "keep-agents-general")
	if err != nil {
		t.Fatalf("GetLearning keep-agents-general: %v", err)
	}
	if cand.Status != "candidate" || cand.Project != "" || len(cand.Languages) != 0 || cand.SourceAgent != "antigravity" ||
		!strings.Contains(cand.Evidence, "[2026-11-29 krakozhia antigravity:sess-learn-1]") ||
		!strings.Contains(cand.Evidence, "Always keep AGENTS.md general") {
		t.Fatalf("extracted general candidate = %+v", cand)
	}

	projCand, err := st.GetLearning(ctx, "bump-krakozhia-image")
	if err != nil {
		t.Fatalf("GetLearning bump-krakozhia-image: %v", err)
	}
	if projCand.Status != "candidate" || projCand.Project != "krakozhia" || !slices.Equal(projCand.Languages, []string{"go"}) {
		t.Fatalf("extracted project candidate = %+v, want status=candidate project=krakozhia languages=[go]", projCand)
	}

	// Tactical and assistant-quoted candidates must be filtered out before storage.
	for _, droppedID := range []string{"revert-php-883", "assistant-only"} {
		if got, err := st.GetLearning(ctx, droppedID); !errors.Is(err, store.ErrNotFound) {
			t.Fatalf("expected %s to be dropped, got %+v err=%v", droppedID, got, err)
		}
	}

	rej, err := st.GetLearning(ctx, "dismissed-rule")
	if err != nil || rej.Status != "rejected" || rej.Content != "Original rejected text." {
		t.Fatalf("rejected learning was modified: %+v, err=%v", rej, err)
	}

	// Re-queuing extract_learnings for an already-extracted session makes 0 extra LLM calls.
	if err := st.EnqueueJob(ctx, "extract_learnings", "chat", cs.ID); err != nil {
		t.Fatalf("EnqueueJob extract_learnings repeat: %v", err)
	}
	worked, err := w.ProcessOnce(ctx)
	if err != nil || !worked || inf.extractChatCalls != 1 {
		t.Fatalf("idempotent extract_learnings = worked:%v err:%v calls:%d", worked, err, inf.extractChatCalls)
	}
}

func TestParseGlobalInstructionRules(t *testing.T) {
	t.Parallel()

	md := strings.Join([]string{
		"## Tests",
		"- Write a failing test first.",
		"  Confirm the failure before implementing.",
		"- Use flat table tests.",
		"",
		"## Git",
		"* Sign every commit.",
		"```sh",
		"# comment inside fence",
		"git commit -s -S",
		"```",
		"",
		"Standalone rule under Git.",
	}, "\n")

	rules := store.ParseGlobalInstructionRules(md)
	if len(rules) != 4 {
		t.Fatalf("len(rules) = %d, want 4 (%+v)", len(rules), rules)
	}
	if rules[0].ID != "G01" || rules[0].Section != "Tests" || !strings.Contains(rules[0].Text, "Write a failing test first.") || !strings.Contains(rules[0].Text, "Confirm the failure") {
		t.Fatalf("rules[0] = %+v", rules[0])
	}
	if rules[1].ID != "G02" || rules[1].Section != "Tests" || rules[1].Text != "Use flat table tests." {
		t.Fatalf("rules[1] = %+v", rules[1])
	}
	if rules[2].ID != "G03" || rules[2].Section != "Git" || !strings.Contains(rules[2].Text, "Sign every commit.") {
		t.Fatalf("rules[2] = %+v", rules[2])
	}
	if rules[3].ID != "G04" || rules[3].Section != "Git" || rules[3].Text != "Standalone rule under Git." {
		t.Fatalf("rules[3] = %+v", rules[3])
	}
}

func TestCosineDistance(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name string
		a    []float32
		b    []float32
		want float64
	}{
		{name: "identical unit vectors", a: []float32{1, 0}, b: []float32{1, 0}, want: 0.0},
		{name: "orthogonal vectors", a: []float32{1, 0}, b: []float32{0, 1}, want: 1.0},
		{name: "opposite vectors", a: []float32{1, 0}, b: []float32{-1, 0}, want: 2.0},
		{name: "cos sim 0.8 gives distance 0.2", a: []float32{1, 0}, b: []float32{0.8, 0.6}, want: 0.2},
		{name: "zero vector defaults to 1.0", a: []float32{0, 0}, b: []float32{1, 0}, want: 1.0},
		{name: "length mismatch defaults to 1.0", a: []float32{1, 0}, b: []float32{1, 0, 0}, want: 1.0},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := store.CosineDistance(tc.a, tc.b)
			if math.Abs(got-tc.want) > 1e-6 {
				t.Fatalf("CosineDistance(%v, %v) = %f, want %f", tc.a, tc.b, got, tc.want)
			}
		})
	}
}

func TestParseLearningVerdict(t *testing.T) {
	t.Parallel()

	statuses := map[string]store.LearningStatus{
		"cand-1": store.LearningStatusCandidate,
		"act-1":  store.LearningStatusActive,
		"rej-1":  store.LearningStatusRejected,
	}

	cases := []struct {
		name        string
		raw         string
		wantVerdict string
		wantTarget  string
		wantErr     bool
	}{
		{
			name:        "keep verdict parsed cleanly",
			raw:         `{"verdict":"KEEP","reason":"novel rule"}`,
			wantVerdict: "KEEP",
		},
		{
			name:        "merge targeting existing candidate accepted",
			raw:         `{"verdict":"merge","target_id":"cand-1","reason":"same rule"}`,
			wantVerdict: "MERGE",
			wantTarget:  "cand-1",
		},
		{
			name:        "merge targeting active learning downgraded to drop_covered",
			raw:         `{"verdict":"MERGE","target_id":"act-1","reason":"same as active"}`,
			wantVerdict: "DROP_COVERED",
			wantTarget:  "act-1",
		},
		{
			name:        "merge targeting rejected learning downgraded to drop_rejected",
			raw:         `{"verdict":"MERGE","target_id":"rej-1","reason":"same as rejected"}`,
			wantVerdict: "DROP_REJECTED",
			wantTarget:  "rej-1",
		},
		{
			name:        "merge with hallucinated target falls back safely to keep",
			raw:         `{"verdict":"MERGE","target_id":"invented-slug","reason":"hallucinated"}`,
			wantVerdict: "KEEP",
		},
		{
			name:        "drop_tactical parsed cleanly",
			raw:         `{"verdict":"DROP_TACTICAL","reason":"single PR exception"}`,
			wantVerdict: "DROP_TACTICAL",
		},
		{
			name:        "drop_covered parsed cleanly",
			raw:         `{"verdict":"DROP_COVERED","target_id":"G01","reason":"already in global instructions"}`,
			wantVerdict: "DROP_COVERED",
			wantTarget:  "G01",
		},
		{
			name:        "drop_rejected parsed cleanly",
			raw:         `{"verdict":"DROP_REJECTED","target_id":"rej-1","reason":"previously rejected"}`,
			wantVerdict: "DROP_REJECTED",
			wantTarget:  "rej-1",
		},
		{
			name:    "unknown verdict fails",
			raw:     `{"verdict":"MAYBE","reason":"unsure"}`,
			wantErr: true,
		},
		{
			name:    "malformed json fails",
			raw:     `not json`,
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := enrich.ParseLearningVerdict(tc.raw, statuses)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got %+v", got)
				}
				return
			}
			if err != nil {
				t.Fatalf("ParseLearningVerdict() err = %v", err)
			}
			if got.Verdict != tc.wantVerdict || got.TargetID != tc.wantTarget {
				t.Fatalf("got %+v, want verdict=%q target=%q", got, tc.wantVerdict, tc.wantTarget)
			}
		})
	}
}

func TestEvaluateLearningFastPath(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name        string
		candID      string
		chatID      string
		neighbors   []store.SimilarLearning
		wantMatched bool
		wantVerdict string
		wantTarget  string
	}{
		{
			name:   "exact id match on active drops as covered",
			candID: "same-slug",
			chatID: "antigravity:s2",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "same-slug", Status: "active"}, Distance: 0.30},
			},
			wantMatched: true,
			wantVerdict: "DROP_COVERED",
			wantTarget:  "same-slug",
		},
		{
			name:   "exact id match on rejected drops as rejected",
			candID: "same-slug",
			chatID: "antigravity:s2",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "same-slug", Status: "rejected"}, Distance: 0.30},
			},
			wantMatched: true,
			wantVerdict: "DROP_REJECTED",
			wantTarget:  "same-slug",
		},
		{
			name:   "exact id match on candidate merges into existing candidate",
			candID: "same-slug",
			chatID: "antigravity:s2",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "same-slug", Status: "candidate"}, Distance: 0.30},
			},
			wantMatched: true,
			wantVerdict: "MERGE",
			wantTarget:  "same-slug",
		},
		{
			name:   "tight cosine match against active drops under different slug",
			candID: "new-slug",
			chatID: "antigravity:s2",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "existing-active", Status: "active"}, Distance: 0.08},
			},
			wantMatched: true,
			wantVerdict: "DROP_COVERED",
			wantTarget:  "existing-active",
		},
		{
			name:   "tight cosine match against rejected drops under different slug",
			candID: "new-slug",
			chatID: "antigravity:s2",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "existing-rejected", Status: "rejected"}, Distance: 0.09},
			},
			wantMatched: true,
			wantVerdict: "DROP_REJECTED",
			wantTarget:  "existing-rejected",
		},
		{
			name:   "tight cosine match against candidate merges under different slug",
			candID: "new-slug",
			chatID: "antigravity:s2",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "existing-cand", Status: "candidate"}, Distance: 0.10},
			},
			wantMatched: true,
			wantVerdict: "MERGE",
			wantTarget:  "existing-cand",
		},
		{
			name:   "same session paraphrase within 0.24 drops against rejected",
			candID: "new-slug",
			chatID: "antigravity:sess-9",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "prev-rej", Status: "rejected", Evidence: "[2026-12-01 rr antigravity:sess-9] quote"}, Distance: 0.20},
			},
			wantMatched: true,
			wantVerdict: "DROP_REJECTED",
			wantTarget:  "prev-rej",
		},
		{
			name:   "same session paraphrase within 0.24 merges against candidate",
			candID: "new-slug",
			chatID: "antigravity:sess-9",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "prev-cand", Status: "candidate", Evidence: "[2026-12-01 rr antigravity:sess-9] quote"}, Distance: 0.20},
			},
			wantMatched: true,
			wantVerdict: "MERGE",
			wantTarget:  "prev-cand",
		},
		{
			name:   "different session at medium distance 0.20 falls through to judge",
			candID: "new-slug",
			chatID: "antigravity:sess-2",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "other-cand", Status: "candidate", Evidence: "[2026-12-01 rr antigravity:sess-1] quote"}, Distance: 0.20},
			},
			wantMatched: false,
		},
		{
			name:   "same session beyond 0.24 falls through to judge",
			candID: "new-slug",
			chatID: "antigravity:sess-9",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "other-rule", Status: "active", Evidence: "[2026-12-01 rr antigravity:sess-9] other"}, Distance: 0.30},
			},
			wantMatched: false,
		},
		{
			name:   "prefix chat id does not match longer session id in evidence",
			candID: "new-slug",
			chatID: "antigravity:sess-1",
			neighbors: []store.SimilarLearning{
				{Learning: store.Learning{ID: "other-rej", Status: "rejected", Evidence: "[2026-12-01 rr antigravity:sess-10] quote"}, Distance: 0.20},
			},
			wantMatched: false,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, matched := enrich.EvaluateLearningFastPath(tc.candID, tc.chatID, tc.neighbors)
			if matched != tc.wantMatched {
				t.Fatalf("matched = %v, want %v (verdict=%+v)", matched, tc.wantMatched, got)
			}
			if matched && (got.Verdict != tc.wantVerdict || got.TargetID != tc.wantTarget) {
				t.Fatalf("got %+v, want verdict=%q target=%q", got, tc.wantVerdict, tc.wantTarget)
			}
		})
	}
}

func TestWorkerExtractLearningsStage2Verification(t *testing.T) {
	st := openEnrichTestStore(t)
	ctx := t.Context()

	if _, err := st.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD:   "## Tests\n- Write a failing test first before implementing any fix.\n\n## Git\n- Always sign commits with git commit -s -S.\n",
		SourceAgent: "antigravity",
	}); err != nil {
		t.Fatalf("SaveGlobalInstructions: %v", err)
	}

	// Seed existing learnings WITHOUT embeddings to confirm Stage 2 backfills them before lookup.
	if _, err := st.SaveLearning(ctx, store.SaveLearningInput{
		ID:       "rejected-dependabot-rule",
		Category: "workflow",
		Title:    "Combine Dependabot PRs",
		Content:  "Merge fixes into existing Dependabot PRs.",
		Status:   "rejected",
	}); err != nil {
		t.Fatalf("SaveLearning rejected: %v", err)
	}
	if _, _, err := st.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:          "existing-simplicity-cand",
		Project:     "redlamp.me",
		Category:    "engineering",
		Title:       "Prefer simple stacks",
		Content:     "Choose the simplest viable stack and avoid overengineering.",
		Evidence:    "[2026-12-01 redlamp.me antigravity:s-old] no need in overengineered solutions",
		SourceAgent: "antigravity",
	}); err != nil {
		t.Fatalf("SaveCandidateLearning existing: %v", err)
	}
	if _, _, err := st.SaveCandidateLearning(ctx, store.SaveLearningInput{
		ID:          "existing-medium-cand",
		Project:     "rapira",
		Category:    "workflow",
		Title:       "Clean ticket titles",
		Content:     "Do not append issue numbers to PR titles.",
		Evidence:    "[2026-12-01 rapira antigravity:s-prev] clean titles",
		SourceAgent: "antigravity",
	}); err != nil {
		t.Fatalf("SaveCandidateLearning medium: %v", err)
	}

	// Basis vectors:
	// axis 0: rejected dependabot cluster (fast-path <= 0.14)
	// axis 1: existing simplicity candidate cluster (fast-path <= 0.14)
	// axis 2: existing medium candidate (distance ~0.20 -> judge MERGE)
	// axis 3: global instruction Tests rule (distance ~0.20 -> judge DROP_COVERED)
	// axis 4: global instruction Git rule (orthogonal -> excluded from judge prompt)
	// axis 5: tactical rule (orthogonal -> judge DROP_TACTICAL)
	// axis 6: novel rule (orthogonal -> judge KEEP)
	vecFor := func(text string) []float32 {
		v := make([]float32, 1024)
		switch {
		case strings.Contains(text, "Combine Dependabot"):
			v[0] = 1.0
		case strings.Contains(text, "Consolidate Dependabot"):
			v[0] = 0.99
			v[10] = 0.14 // dist ~0.01 <= 0.14
		case strings.Contains(text, "Prefer simple stacks"):
			v[1] = 1.0
		case strings.Contains(text, "Avoid overengineered stacks"):
			v[1] = 0.99
			v[11] = 0.14 // dist ~0.01 <= 0.14
		case strings.Contains(text, "Clean ticket titles"):
			v[2] = 1.0
		case strings.Contains(text, "No issue suffix in titles"):
			v[2] = 0.8
			v[12] = 0.6 // dist = 0.20 (grey zone -> judge)
		case strings.Contains(text, "Write a failing test first"):
			v[3] = 1.0
		case strings.Contains(text, "Run failing tests first"):
			v[3] = 0.8
			v[13] = 0.6 // dist = 0.20 <= 0.34 GI cutoff
		case strings.Contains(text, "sign commits"):
			v[4] = 1.0
		case strings.Contains(text, "Revert PHP 8.6"):
			v[5] = 1.0
		case strings.Contains(text, "Use default GOBIN"):
			v[6] = 1.0
		default:
			v[7] = 1.0
		}
		return v
	}

	// Session 1 tests fast-path DROP_REJECTED, fast-path MERGE, and judge KEEP (3 items).
	chatTime := time.Date(2026, 12, 1, 10, 0, 0, 0, time.UTC)
	if _, err := st.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "antigravity",
		ExternalID:  "sess-s2-a",
		Project:     "krakozhia",
		Title:       "Stage 2 fast-path and keep",
		RawExcerpt: "User: Always consolidate Dependabot fixes into one PR. Always avoid overengineered stacks. Always use default GOBIN in fish.\n\n" +
			"Assistant: Understood.",
		UpdatedAt: &chatTime,
	}); err != nil {
		t.Fatalf("UpsertChatSession sess-s2-a: %v", err)
	}

	inf := &mockInference{
		embedFn: vecFor,
		extractJSONReply: `{"learnings":[` +
			`{"id":"consolidate-dependabot-new-slug","scope":"general","category":"workflow","trigger":"explicit_rule","applies_to":"standing_policy","title":"Consolidate Dependabot PRs","content":"Merge fixes into existing Dependabot PRs.","user_quote":"Always consolidate Dependabot fixes into one PR."},` +
			`{"id":"avoid-overengineered-new-slug","scope":"general","category":"engineering","trigger":"explicit_rule","applies_to":"standing_policy","title":"Avoid overengineered stacks","content":"Pick simple stacks and avoid overengineering.","user_quote":"Always avoid overengineered stacks."},` +
			`{"id":"use-default-gobin","scope":"general","category":"workflow","trigger":"explicit_rule","applies_to":"standing_policy","title":"Use default GOBIN","content":"Run go install with default GOBIN in fish.","user_quote":"Always use default GOBIN in fish."}` +
			`]}`,
		verifyReplyFn: func(userPrompt string) string {
			switch {
			case strings.Contains(userPrompt, "No issue suffix in titles"):
				return `{"verdict":"MERGE","target_id":"existing-medium-cand","reason":"matches existing candidate"}`
			case strings.Contains(userPrompt, "Run failing tests first"):
				// Even if the judge outputs MERGE targeting Global Instruction G01, Stage 2 must downgrade it to DROP_COVERED.
				return `{"verdict":"MERGE","target_id":"G01","reason":"covered by global instructions"}`
			case strings.Contains(userPrompt, "Revert PHP 8.6"):
				return `{"verdict":"DROP_TACTICAL","reason":"single PR dependency exception"}`
			default:
				return `{"verdict":"KEEP","reason":"novel durable preference"}`
			}
		},
	}

	w := enrich.New(enrich.Config{
		Store:        st,
		Inference:    inf,
		PollInterval: 10 * time.Millisecond,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})
	for i := range 10 {
		worked, err := w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("ProcessOnce batch A step %d: %v", i, err)
		}
		if !worked {
			break
		}
	}

	// Only use-default-gobin should hit the LLM judge; the other two must resolve on fast-path.
	if inf.verifyChatCalls != 1 {
		t.Fatalf("batch A verifyChatCalls = %d, want 1 (2 fast-path + 1 judge)", inf.verifyChatCalls)
	}
	if _, err := st.GetLearning(ctx, "consolidate-dependabot-new-slug"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("rejected duplicate should not be saved, err=%v", err)
	}
	if _, err := st.GetLearning(ctx, "avoid-overengineered-new-slug"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("merged duplicate should not create a second candidate row, err=%v", err)
	}
	mergedCand, err := st.GetLearning(ctx, "existing-simplicity-cand")
	if err != nil || mergedCand.Project != "redlamp.me" || !strings.Contains(mergedCand.Evidence, "antigravity:s-old") || !strings.Contains(mergedCand.Evidence, "antigravity:sess-s2-a") {
		t.Fatalf("fast-path merged candidate = %+v, err=%v", mergedCand, err)
	}
	keptCand, err := st.GetLearning(ctx, "use-default-gobin")
	if err != nil || keptCand.Status != "candidate" {
		t.Fatalf("kept candidate = %+v, err=%v", keptCand, err)
	}
	// Verify every learning now has an embedding stored (0 unembedded rows).
	if rem, err := st.ListUnembeddedLearnings(ctx, 10); err != nil || len(rem) != 0 {
		t.Fatalf("ListUnembeddedLearnings = %+v, err=%v; want 0", rem, err)
	}

	// Session 2 tests Stage 2 judge verdicts: MERGE, DROP_COVERED (with GI cutoff), and DROP_TACTICAL.
	inf.extractJSONReply = `{"learnings":[` +
		`{"id":"no-issue-suffix-slug","scope":"general","category":"workflow","trigger":"explicit_rule","applies_to":"standing_policy","title":"No issue suffix in titles","content":"Keep issue numbers out of titles.","user_quote":"Never put issue numbers in titles."},` +
		`{"id":"run-failing-tests","scope":"general","category":"engineering","trigger":"explicit_rule","applies_to":"standing_policy","title":"Run failing tests first","content":"Write a failing test before fixing bugs.","user_quote":"Always write a failing test before fixing bugs."},` +
		`{"id":"revert-php-judge","scope":"general","category":"engineering","trigger":"explicit_rule","applies_to":"standing_policy","title":"Revert PHP 8.6","content":"Revert PHP versions when SDK is incompatible.","user_quote":"Always revert PHP 8.6 in PR 883 for sdk-php."}` +
		`]}`
	if _, err := st.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "antigravity",
		ExternalID:  "sess-s2-b",
		Project:     "krakozhia",
		Title:       "Stage 2 judge verdicts",
		RawExcerpt: "User: Never put issue numbers in titles. Always write a failing test before fixing bugs. Always revert PHP 8.6 in PR 883 for sdk-php.\n\n" +
			"Assistant: Understood.",
		UpdatedAt: &chatTime,
	}); err != nil {
		t.Fatalf("UpsertChatSession sess-s2-b: %v", err)
	}
	for i := range 10 {
		worked, err := w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("ProcessOnce batch B step %d: %v", i, err)
		}
		if !worked {
			break
		}
	}

	if inf.verifyChatCalls != 4 {
		t.Fatalf("total verifyChatCalls = %d, want 4", inf.verifyChatCalls)
	}
	// Verify judge prompt for run-failing-tests included close GI rule G01 (Tests) and excluded distant G02 (Git).
	var giPrompt string
	for _, p := range inf.verifyPrompts {
		if strings.Contains(p, "Run failing tests first") {
			giPrompt = p
		}
	}
	if !strings.Contains(giPrompt, "Write a failing test first") || strings.Contains(giPrompt, "sign commits") {
		t.Fatalf("judge prompt GI filtering mismatch:\n%s", giPrompt)
	}

	// Medium candidate must be merged into existing-medium-cand; covered and tactical must not be saved.
	medCand, err := st.GetLearning(ctx, "existing-medium-cand")
	if err != nil || !strings.Contains(medCand.Evidence, "antigravity:sess-s2-b") {
		t.Fatalf("judge-merged candidate = %+v, err=%v", medCand, err)
	}
	for _, absent := range []string{"no-issue-suffix-slug", "run-failing-tests", "revert-php-judge"} {
		if got, err := st.GetLearning(ctx, absent); !errors.Is(err, store.ErrNotFound) {
			t.Fatalf("expected %s to not be inserted, got %+v err=%v", absent, got, err)
		}
	}

	// Session 3 tests global-instruction deterministic fast-path (cosine <= 0.14 -> DROP_COVERED without judge call).
	inf.embedFn = func(text string) []float32 {
		if strings.Contains(text, "Always GPG-sign commits") {
			v := make([]float32, 1024)
			v[4] = 0.99
			v[14] = 0.14 // dist ~0.01 <= 0.14 to GI rule "sign commits"
			return v
		}
		return vecFor(text)
	}
	inf.extractJSONReply = `{"learnings":[{"id":"gpg-sign-commits-gi","scope":"general","category":"workflow","trigger":"explicit_rule","applies_to":"standing_policy","title":"Always GPG-sign commits","content":"Sign every commit with git commit -s -S.","user_quote":"Always GPG-sign every commit."}]}`
	if _, err := st.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "antigravity",
		ExternalID:  "sess-s2-c",
		Project:     "krakozhia",
		Title:       "Global instruction fast-path",
		RawExcerpt:  "User: Always GPG-sign every commit.\n\nAssistant: Done.",
		UpdatedAt:   new(time.Date(2026, 12, 1, 14, 0, 0, 0, time.UTC)),
	}); err != nil {
		t.Fatalf("UpsertChatSession sess-s2-c: %v", err)
	}
	if err := st.Exec(ctx, `DELETE FROM enrichment_jobs WHERE job_type <> 'extract_learnings'`); err != nil {
		t.Fatalf("prune jobs batch C: %v", err)
	}
	verifyCallsBeforeC := inf.verifyChatCalls
	if worked, err := w.ProcessOnce(ctx); err != nil || !worked {
		t.Fatalf("ProcessOnce batch C = worked:%v err:%v", worked, err)
	}
	if inf.verifyChatCalls != verifyCallsBeforeC {
		t.Fatalf("global instruction fast-path called LLM judge: before=%d after=%d", verifyCallsBeforeC, inf.verifyChatCalls)
	}
	if got, err := st.GetLearning(ctx, "gpg-sign-commits-gi"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected GI-covered candidate dropped, got %+v err=%v", got, err)
	}
}

func TestWorkerLiveGPU(t *testing.T) {
	infURL := os.Getenv("KRAKOZHIA_TEST_INFERENCE_URL")
	if infURL == "" {
		t.Skip("KRAKOZHIA_TEST_INFERENCE_URL is not set")
	}
	st := openEnrichTestStore(t)
	ctx := context.Background()

	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "krakozhia",
		Name:    "gpu-design",
		DocType: "spec",
		Title:   "Krakozhia Knowledge Base",
		Content: "# Krakozhia Knowledge Base\n\n## Storage\nUses PostgreSQL 18.7 with pgvector 0.8.7 on CloudNativePG.\n",
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Krakozhia Knowledge Base > Storage", Content: "Uses PostgreSQL 18.7 with pgvector 0.8.7 on CloudNativePG."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument: %v", err)
	}

	chatModel := os.Getenv("KRAKOZHIA_CHAT_MODEL")
	if chatModel == "" {
		chatModel = "gemma-4-12b-it"
	}
	inf := inference.New(inference.Config{
		BaseURL:     infURL,
		EmbedModel:  "qwen3-embedding-0.6b",
		ChatModel:   chatModel,
		RerankModel: "bge-reranker-v2-m3",
		Timeout:     180 * time.Second,
	})
	w := enrich.New(enrich.Config{
		Store:        st,
		Inference:    inf,
		PollInterval: 10 * time.Millisecond,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	start := time.Now()
	for i := 0; i < 10; i++ {
		worked, err := w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("live ProcessOnce step %d: %v", i, err)
		}
		if !worked {
			break
		}
	}
	elapsed := time.Since(start)

	doc, err := st.GetDocument(ctx, "krakozhia/gpu-design", 0)
	if err != nil || doc.Summary == "" || len(doc.Tags) == 0 {
		t.Fatalf("live enriched doc = %+v, err=%v", doc, err)
	}
	chunks, err := st.ListChunks(ctx, "krakozhia/gpu-design")
	if err != nil || len(chunks) != 1 || chunks[0].ContextPrefix == "" {
		t.Fatalf("live enriched chunks = %+v, err=%v", chunks, err)
	}
	brief, err := st.GetProjectBrief(ctx, "krakozhia")
	if err != nil || brief.BriefMD == "" {
		t.Fatalf("live brief = %+v, err=%v", brief, err)
	}
	t.Logf("live GPU enrichment elapsed=%s summary=%q tags=%v prefix=%q", elapsed, doc.Summary, doc.Tags, chunks[0].ContextPrefix)
}

func TestEnrichDocUsesNearestNeighborPeersAndWritesRelatedLinks(t *testing.T) {
	st := openEnrichTestStore(t)
	ctx := t.Context()

	vTopic := make([]float32, 1024)
	vTopic[7] = 1.0
	vRelated := make([]float32, 1024)
	vRelated[7] = 0.9
	vRelated[8] = 0.43589
	vNoise := make([]float32, 1024)
	vNoise[20] = 1.0

	oldTime := time.Now().UTC().Add(-200 * 24 * time.Hour)
	for _, seed := range []struct {
		name    string
		title   string
		summary string
		vec     []float32
	}{
		{name: "old-vector-spec", title: "Old S3 Vector Spec", summary: "Original S3 Vectors storage architecture.", vec: vTopic},
		{name: "related-vector-guide", title: "Vector Benchmark Guide", summary: "How to benchmark retrieval recall.", vec: vRelated},
	} {
		if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
			Project:       "krakozhia",
			Name:          seed.name,
			DocType:       "spec",
			Title:         seed.title,
			Summary:       seed.summary,
			Content:       "# " + seed.title + "\n\n" + seed.summary + "\n",
			UpdatedAt:     new(oldTime),
			SkipEnrichDoc: true,
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: seed.title, Content: seed.summary}, Embedding: seed.vec},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", seed.name, err)
		}
	}

	// Seed 15 newer unrelated documents so recency-only ListDocuments(..., 12) would never see the old topic docs.
	for i := range 15 {
		name := fmt.Sprintf("noise-%02d", i+1)
		if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
			Project:       "krakozhia",
			Name:          name,
			DocType:       "chat",
			Title:         "Unrelated Chat " + name,
			Summary:       "Discussed CSS grid spacing.",
			Content:       "# Unrelated\n\nDiscussed CSS grid spacing.\n",
			SkipEnrichDoc: true,
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: "Unrelated", Content: "Discussed CSS grid spacing."}, Embedding: vNoise},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", name, err)
		}
	}

	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "krakozhia",
		Name:             "new-vector-spec",
		DocType:          "spec",
		Title:            "PGVector Storage Spec",
		Content:          "# PGVector Storage Spec\n\nReplaced S3 Vectors with PostgreSQL pgvector.\n",
		SkipRefreshBrief: true,
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "PGVector Storage Spec", Content: "Replaced S3 Vectors with PostgreSQL pgvector."}, Embedding: vTopic},
		},
	}); err != nil {
		t.Fatalf("SaveDocument new-vector-spec: %v", err)
	}

	// Clear unrelated refresh_brief jobs so we only process enrich_doc for new-vector-spec.
	if err := st.Exec(ctx, `DELETE FROM enrichment_jobs WHERE job_type <> 'enrich_doc'`); err != nil {
		t.Fatalf("delete non-enrich_doc jobs: %v", err)
	}

	inf := &mockInference{
		docMetaReply: `{"summary":"PostgreSQL pgvector storage spec.","tags":["postgres","pgvector"],"possible_supersedes":[{"index":1,"reason":"replaces S3 Vectors"}],"related_docs":[{"index":2,"reason":"benchmark guide for retrieval"}]}`,
	}
	w := enrich.New(enrich.Config{
		Store:        st,
		Inference:    inf,
		PollInterval: 10 * time.Millisecond,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	worked, err := w.ProcessOnce(ctx)
	if err != nil || !worked {
		t.Fatalf("ProcessOnce enrich_doc = worked:%v err:%v", worked, err)
	}

	if inf.docMetaMaxTokens < 1024 {
		t.Fatalf("docMeta maxTokens = %d, want >= 1024", inf.docMetaMaxTokens)
	}
	if !strings.Contains(inf.docMetaPrompt, "- [1] ") || !strings.Contains(inf.docMetaPrompt, "Old S3 Vector Spec") || !strings.Contains(inf.docMetaPrompt, "Original S3 Vectors storage architecture.") {
		t.Fatalf("docMeta prompt missed numbered nearest-neighbor old doc or its summary:\n%s", inf.docMetaPrompt)
	}
	if !strings.Contains(inf.docMetaPrompt, "- [2] ") || !strings.Contains(inf.docMetaPrompt, "Vector Benchmark Guide") {
		t.Fatalf("docMeta prompt missed numbered nearest-neighbor related doc:\n%s", inf.docMetaPrompt)
	}
	if strings.Contains(inf.docMetaPrompt, "krakozhia/old-vector-spec") || strings.Contains(inf.docMetaPrompt, "krakozhia/related-vector-guide") {
		t.Fatalf("docMeta prompt should list peer indices instead of raw peer IDs:\n%s", inf.docMetaPrompt)
	}

	supLinks, err := st.ListRecordLinks(ctx, "doc", "krakozhia/old-vector-spec")
	if err != nil || len(supLinks) != 1 || supLinks[0].Relation != "possible_supersedes" || supLinks[0].SourceID != "krakozhia/new-vector-spec" {
		t.Fatalf("supersede links = %+v, err=%v", supLinks, err)
	}
	relLinks, err := st.ListRecordLinks(ctx, "doc", "krakozhia/related-vector-guide")
	if err != nil || len(relLinks) != 1 || relLinks[0].Relation != "related_to" || relLinks[0].SourceID != "krakozhia/new-vector-spec" {
		t.Fatalf("related_to links = %+v, err=%v", relLinks, err)
	}
}

func TestEnrichDocRevisionGuardStaleAutoLinkPruningAndTailVectorRecovery(t *testing.T) {
	st := openEnrichTestStore(t)
	ctx := t.Context()

	// Seed peer docs with deterministic recency order: [1]=peer-a, [2]=peer-b, [3]=peer-manual.
	baseTime := time.Now().UTC().Truncate(time.Second)
	for i, name := range []string{"peer-a", "peer-b", "peer-manual"} {
		if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
			Project:          "krakozhia",
			Name:             name,
			DocType:          "spec",
			Title:            name,
			Content:          "# " + name + "\n\nPeer body.\n",
			UpdatedAt:        new(baseTime.Add(-time.Duration(i+1) * time.Minute)),
			SkipEnrichDoc:    true,
			SkipRefreshBrief: true,
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: name, Content: "Peer body."}},
			},
		}); err != nil {
			t.Fatalf("SaveDocument %s: %v", name, err)
		}
	}

	// 1. Stale auto link pruning across revisions while preserving manual links.
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "krakozhia",
		Name:             "evolving-doc",
		DocType:          "spec",
		Title:            "Evolving Doc",
		Content:          "# Evolving Doc\n\nRevision one references peer-a.\n",
		UpdatedAt:        new(baseTime.Add(-10 * time.Minute)),
		SkipRefreshBrief: true,
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Evolving Doc", Content: "Revision one references peer-a."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument rev1: %v", err)
	}
	if err := st.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc",
		SourceID:   "krakozhia/evolving-doc",
		TargetKind: "doc",
		TargetID:   "krakozhia/peer-manual",
		Relation:   "implements",
		Note:       "manual link",
	}); err != nil {
		t.Fatalf("AddRecordLink manual: %v", err)
	}

	inf := &mockInference{
		docMetaReply: `{"summary":"Rev 1 summary.","tags":["v1"],"possible_supersedes":[],"related_docs":[{"index":1,"reason":"rev1 peer"}]}`,
	}
	w := enrich.New(enrich.Config{
		Store:           st,
		Inference:       inf,
		MaxChunksPerDoc: 3,
		PollInterval:    10 * time.Millisecond,
		Logger:          slog.New(slog.NewTextHandler(io.Discard, nil)),
	})
	if worked, err := w.ProcessOnce(ctx); err != nil || !worked {
		t.Fatalf("ProcessOnce rev1 = worked:%v err:%v", worked, err)
	}
	if links, err := st.ListRecordLinks(ctx, "doc", "krakozhia/peer-a"); err != nil || len(links) != 1 || links[0].Source != "auto" {
		t.Fatalf("rev1 auto link peer-a = %+v, err=%v", links, err)
	}

	// Save rev 2 and enrich with peer-b only: stale peer-a auto link must be pruned, manual peer-manual must remain.
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "krakozhia",
		Name:             "evolving-doc",
		DocType:          "spec",
		Title:            "Evolving Doc",
		Content:          "# Evolving Doc\n\nRevision two references peer-b.\n",
		UpdatedAt:        new(baseTime.Add(-10 * time.Minute)),
		SkipRefreshBrief: true,
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Evolving Doc", Content: "Revision two references peer-b."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument rev2: %v", err)
	}
	inf.docMetaReply = `{"summary":"Rev 2 summary.","tags":["v2"],"possible_supersedes":[],"related_docs":[{"index":2,"reason":"rev2 peer"}]}`
	if worked, err := w.ProcessOnce(ctx); err != nil || !worked {
		t.Fatalf("ProcessOnce rev2 = worked:%v err:%v", worked, err)
	}
	if links, err := st.ListRecordLinks(ctx, "doc", "krakozhia/peer-a"); err != nil || len(links) != 0 {
		t.Fatalf("stale auto link peer-a not pruned: %+v, err=%v", links, err)
	}
	if links, err := st.ListRecordLinks(ctx, "doc", "krakozhia/peer-b"); err != nil || len(links) != 1 {
		t.Fatalf("new auto link peer-b missing: %+v, err=%v", links, err)
	}
	if links, err := st.ListRecordLinks(ctx, "doc", "krakozhia/peer-manual"); err != nil || len(links) != 1 || links[0].Source != "manual" {
		t.Fatalf("manual link peer-manual lost: %+v, err=%v", links, err)
	}

	// 2. Tail chunk vector recovery beyond MaxChunksPerDoc (3 prefix chunks + 3 tail chunks with nil embeddings).
	sixChunks := make([]store.ChunkInput, 6)
	for i := range 6 {
		sixChunks[i] = store.ChunkInput{
			Section: chunk.Section{Index: i, HeadingPath: fmt.Sprintf("Big Doc > Sec %d", i), Content: fmt.Sprintf("Body section %d.", i)},
		}
	}
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "krakozhia",
		Name:             "tail-recovery",
		DocType:          "spec",
		Title:            "Tail Recovery",
		Content:          "# Tail Recovery\n\nSix sections saved during inference outage.\n",
		UpdatedAt:        new(baseTime.Add(-20 * time.Minute)),
		SkipRefreshBrief: true,
		Chunks:           sixChunks,
	}); err != nil {
		t.Fatalf("SaveDocument tail-recovery: %v", err)
	}
	inf.docMetaReply = `{"summary":"Tail recovery summary.","tags":["recovery"],"possible_supersedes":[],"related_docs":[]}`
	if worked, err := w.ProcessOnce(ctx); err != nil || !worked {
		t.Fatalf("ProcessOnce tail-recovery = worked:%v err:%v", worked, err)
	}
	gotChunks, err := st.ListChunks(ctx, "krakozhia/tail-recovery")
	if err != nil || len(gotChunks) != 6 {
		t.Fatalf("ListChunks tail-recovery = %d, err=%v", len(gotChunks), err)
	}
	for i, ch := range gotChunks {
		if !ch.HasEmbedding {
			t.Fatalf("chunk %d still missing embedding after enrich_doc recovery", i)
		}
		if i < 3 && ch.ContextPrefix == "" {
			t.Fatalf("chunk %d missing context_prefix within MaxChunksPerDoc", i)
		}
		if i >= 3 && ch.ContextPrefix != "" {
			t.Fatalf("chunk %d unexpectedly generated context_prefix past MaxChunksPerDoc: %q", i, ch.ContextPrefix)
		}
	}

	// 3. Revision guard: if rev 2 lands while rev 1 enrich_doc is running, rev 1 must not overwrite rev 2 metadata or chunks.
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "krakozhia",
		Name:             "race-doc",
		DocType:          "spec",
		Title:            "Race Doc",
		Content:          "# Race Doc\n\nRevision one text.\n",
		SkipRefreshBrief: true,
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Race Doc", Content: "Revision one text."}},
		},
	}); err != nil {
		t.Fatalf("SaveDocument race-doc rev1: %v", err)
	}
	raced := false
	inf.onDocMetaChat = func() {
		if raced {
			return
		}
		raced = true
		_, _ = st.SaveDocument(ctx, store.SaveDocumentInput{
			Project:          "krakozhia",
			Name:             "race-doc",
			DocType:          "spec",
			Title:            "Race Doc",
			Summary:          "Authoritative rev 2 summary.",
			Content:          "# Race Doc\n\nRevision two text.\n",
			SkipEnrichDoc:    true,
			SkipRefreshBrief: true,
			Chunks: []store.ChunkInput{
				{Section: chunk.Section{Index: 0, HeadingPath: "Race Doc", Content: "Revision two text."}},
			},
		})
	}
	inf.docMetaReply = `{"summary":"Stale rev 1 summary.","tags":["stale"],"possible_supersedes":[],"related_docs":[{"index":1,"reason":"stale rev1"}]}`
	if worked, err := w.ProcessOnce(ctx); err != nil || !worked {
		t.Fatalf("ProcessOnce race-doc = worked:%v err:%v", worked, err)
	}
	inf.onDocMetaChat = nil
	afterRace, err := st.GetDocument(ctx, "krakozhia/race-doc", 0)
	if err != nil {
		t.Fatalf("GetDocument race-doc: %v", err)
	}
	if afterRace.CurrentRevision != 2 || afterRace.Summary != "Authoritative rev 2 summary." {
		t.Fatalf("stale rev 1 overwrote rev 2: %+v", afterRace)
	}
	raceChunks, err := st.ListChunks(ctx, "krakozhia/race-doc")
	if err != nil || len(raceChunks) != 1 || raceChunks[0].ContextPrefix != "" {
		t.Fatalf("stale rev 1 wrote context_prefix onto rev 2 chunk: %+v", raceChunks)
	}
	if links, err := st.ListRecordLinks(ctx, "doc", "krakozhia/peer-a"); err != nil || len(links) != 0 {
		t.Fatalf("stale rev 1 wrote record_link after rev 2 landed: %+v", links)
	}
}

func TestDistillChatLinksToProjectPeers(t *testing.T) {
	st := openEnrichTestStore(t)
	ctx := t.Context()

	vec := make([]float32, 1024)
	vec[0] = 1.0
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "krakozhia",
		Name:             "legacy-cache-spec",
		DocType:          "spec",
		Title:            "Legacy Cache Spec",
		Summary:          "Original in-memory cache design.",
		Content:          "# Legacy Cache Spec\n\nOriginal in-memory cache design.\n",
		SkipEnrichDoc:    true,
		SkipRefreshBrief: true,
		Chunks: []store.ChunkInput{
			{Section: chunk.Section{Index: 0, HeadingPath: "Legacy Cache Spec", Content: "Original in-memory cache design."}, Embedding: vec},
		},
	}); err != nil {
		t.Fatalf("SaveDocument legacy-cache-spec: %v", err)
	}

	if _, err := st.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "antigravity",
		ExternalID:  "chat-link-test",
		Project:     "krakozhia",
		Title:       "Cache Replacement Discussion",
		RawExcerpt:  "User: Replace the legacy cache with PostgreSQL.\nAssistant: Migrated cache state to PostgreSQL.",
		UpdatedAt:   new(time.Date(2026, 12, 10, 12, 0, 0, 0, time.UTC)),
	}); err != nil {
		t.Fatalf("UpsertChatSession: %v", err)
	}
	if err := st.Exec(ctx, `DELETE FROM enrichment_jobs WHERE job_type <> 'distill_chat'`); err != nil {
		t.Fatalf("prune jobs: %v", err)
	}

	var briefPendingDuringLinks int
	inf := &mockInference{
		docLinksReply: `{"possible_supersedes":[{"index":1,"reason":"chat decides to replace legacy cache"}],"related_docs":[]}`,
		onDocLinksChat: func() {
			jobs, err := st.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Project: "krakozhia", Status: "pending", Limit: 10})
			if err != nil {
				return
			}
			for _, j := range jobs {
				if j.JobType == "refresh_brief" {
					briefPendingDuringLinks++
				}
			}
		},
	}
	w := enrich.New(enrich.Config{
		Store:        st,
		Inference:    inf,
		PollInterval: 10 * time.Millisecond,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})
	if worked, err := w.ProcessOnce(ctx); err != nil || !worked {
		t.Fatalf("ProcessOnce distill_chat = worked:%v err:%v", worked, err)
	}
	if inf.docLinksMaxTokens < 1024 {
		t.Fatalf("docLinks maxTokens = %d, want >= 1024", inf.docLinksMaxTokens)
	}
	if !strings.Contains(inf.docLinksPrompt, "- [1] ") || !strings.Contains(inf.docLinksPrompt, "Legacy Cache Spec") {
		t.Fatalf("docLinks prompt missed numbered peer entry:\n%s", inf.docLinksPrompt)
	}
	if strings.Contains(inf.docLinksPrompt, "krakozhia/legacy-cache-spec") {
		t.Fatalf("docLinks prompt should omit raw peer IDs:\n%s", inf.docLinksPrompt)
	}
	if briefPendingDuringLinks != 0 {
		t.Fatalf("refresh_brief was enqueued before linkDocumentPeers finished (count=%d)", briefPendingDuringLinks)
	}
	allPending, err := st.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Project: "krakozhia", Status: "pending", Limit: 10})
	if err != nil {
		t.Fatalf("ListEnrichmentJobs: %v", err)
	}
	var briefJobs []store.EnrichmentJob
	for _, j := range allPending {
		if j.JobType == "refresh_brief" {
			briefJobs = append(briefJobs, j)
		}
	}
	if len(briefJobs) != 1 || briefJobs[0].TargetID != "krakozhia" {
		t.Fatalf("expected refresh_brief queued after linkDocumentPeers, got %+v", briefJobs)
	}

	links, err := st.ListRecordLinks(ctx, "doc", "krakozhia/legacy-cache-spec")
	if err != nil || len(links) != 1 {
		t.Fatalf("expected 1 auto link from distilled chat to legacy-cache-spec, got %+v (err=%v)", links, err)
	}
	if links[0].SourceKind != "doc" || !strings.HasPrefix(links[0].SourceID, "krakozhia/chat-antigravity-") || links[0].Relation != "possible_supersedes" || links[0].Source != "auto" {
		t.Fatalf("unexpected distilled chat link: %+v", links[0])
	}
	chatChunks, err := st.ListChunks(ctx, links[0].SourceID)
	if err != nil || len(chatChunks) == 0 || chatChunks[0].ContextPrefix != "" {
		t.Fatalf("distilled chat should not generate per-chunk context prefixes: %+v, err=%v", chatChunks, err)
	}
}

func TestRefreshBriefStratificationHashAndDeletionCleanup(t *testing.T) {
	st := openEnrichTestStore(t)
	ctx := t.Context()

	// 1. Stratification: old foundational spec survives 25 newer chats in brief prompt.
	oldTime := time.Now().UTC().Add(-200 * 24 * time.Hour)
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "strat-proj",
		Name:             "core-arch-spec",
		DocType:          "spec",
		Title:            "Core Architecture Spec",
		Summary:          "Foundational PostgreSQL storage architecture.",
		Content:          "# Core Architecture Spec\n\nFoundational architecture.\n",
		UpdatedAt:        new(oldTime),
		SkipEnrichDoc:    true,
		SkipRefreshBrief: true,
		Chunks:           []store.ChunkInput{{Section: chunk.Section{Index: 0, HeadingPath: "Core", Content: "Foundational."}}},
	}); err != nil {
		t.Fatalf("SaveDocument core-arch-spec: %v", err)
	}
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "strat-proj",
		Name:             "new-arch-spec",
		DocType:          "spec",
		Title:            "Updated Architecture Spec",
		Summary:          "Replaces older architecture.",
		Content:          "# Updated Architecture Spec\n\nNew architecture.\n",
		SkipEnrichDoc:    true,
		SkipRefreshBrief: true,
		Chunks:           []store.ChunkInput{{Section: chunk.Section{Index: 0, HeadingPath: "Updated", Content: "New."}}},
	}); err != nil {
		t.Fatalf("SaveDocument new-arch-spec: %v", err)
	}
	for i := range 25 {
		if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
			Project:          "strat-proj",
			Name:             fmt.Sprintf("chat-%02d", i+1),
			DocType:          "chat",
			Title:            fmt.Sprintf("Recent Chat %02d", i+1),
			Summary:          "Recent chat outcome.",
			Content:          "# Recent Chat\n\nOutcome.\n",
			SkipEnrichDoc:    true,
			SkipRefreshBrief: true,
			Chunks:           []store.ChunkInput{{Section: chunk.Section{Index: 0, HeadingPath: "Chat", Content: "Outcome."}}},
		}); err != nil {
			t.Fatalf("SaveDocument chat-%02d: %v", i+1, err)
		}
	}

	if err := st.EnqueueJob(ctx, "refresh_brief", "project", "strat-proj"); err != nil {
		t.Fatalf("EnqueueJob refresh_brief 1: %v", err)
	}
	inf := &mockInference{}
	w := enrich.New(enrich.Config{
		Store:        st,
		Inference:    inf,
		PollInterval: 10 * time.Millisecond,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})
	if worked, err := w.ProcessOnce(ctx); err != nil || !worked {
		t.Fatalf("ProcessOnce brief 1 = worked:%v err:%v", worked, err)
	}
	if inf.briefMaxTokens < 2048 {
		t.Fatalf("brief maxTokens = %d, want >= 2048", inf.briefMaxTokens)
	}
	if len(inf.briefPrompts) != 1 || !strings.Contains(inf.briefPrompts[0], "strat-proj/core-arch-spec") {
		t.Fatalf("stratified brief prompt dropped old foundational spec:\n%v", inf.briefPrompts)
	}

	// 2. Adding a supersedes link invalidates source_hash and forces brief regeneration.
	if err := st.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc",
		SourceID:   "strat-proj/new-arch-spec",
		TargetKind: "doc",
		TargetID:   "strat-proj/core-arch-spec",
		Relation:   "supersedes",
	}); err != nil {
		t.Fatalf("AddRecordLink supersedes: %v", err)
	}
	if err := st.EnqueueJob(ctx, "refresh_brief", "project", "strat-proj"); err != nil {
		t.Fatalf("EnqueueJob refresh_brief 2: %v", err)
	}
	if worked, err := w.ProcessOnce(ctx); err != nil || !worked {
		t.Fatalf("ProcessOnce brief 2 = worked:%v err:%v", worked, err)
	}
	if len(inf.briefPrompts) != 2 || !strings.Contains(inf.briefPrompts[1], "[superseded by strat-proj/new-arch-spec]") {
		t.Fatalf("supersession link did not invalidate brief source_hash (calls=%d)", len(inf.briefPrompts))
	}

	// 3. Deleting the only note queues refresh_brief and clears the stale brief when inputs become empty.
	if err := st.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          "ephemeral/only-note",
		Project:     "ephemeral",
		NoteType:    "reference",
		Name:        "Only Note",
		Description: "Single fact",
		Content:     "Temporary fact.",
	}); err != nil {
		t.Fatalf("UpsertNote ephemeral: %v", err)
	}
	for range 5 {
		worked, err := w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("drain ephemeral jobs: %v", err)
		}
		if !worked {
			break
		}
	}
	if _, err := st.GetProjectBrief(ctx, "ephemeral"); err != nil {
		t.Fatalf("expected brief for ephemeral project before delete, got %v", err)
	}
	if err := st.DeleteNotes(ctx, []string{"ephemeral/only-note"}); err != nil {
		t.Fatalf("DeleteNotes ephemeral: %v", err)
	}
	worked, err := w.ProcessOnce(ctx)
	if err != nil || !worked {
		t.Fatalf("expected DeleteNotes to enqueue refresh_brief for ephemeral, got worked=%v err=%v", worked, err)
	}
	if _, err := st.GetProjectBrief(ctx, "ephemeral"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected stale brief deleted when all inputs disappear, got err=%v", err)
	}
}

func TestEnrichmentRetryRefreshesProjectBrief(t *testing.T) {
	st := openEnrichTestStore(t)
	ctx := t.Context()

	// Seed revision 1 with an initial summary so revision 2 inherits it until enrich_doc succeeds.
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          "brief-retry",
		Name:             "spec",
		DocType:          "spec",
		Title:            "Storage Spec",
		Summary:          "Old v1 summary.",
		Content:          "# Storage Spec\n\nVersion 1.\n",
		SkipEnrichDoc:    true,
		SkipRefreshBrief: true,
		Chunks:           []store.ChunkInput{{Section: chunk.Section{Index: 0, HeadingPath: "Storage Spec", Content: "Version 1."}}},
	}); err != nil {
		t.Fatalf("SaveDocument rev 1: %v", err)
	}

	// Save revision 2 without explicit summary; queues enrich_doc and refresh_brief.
	if _, err := st.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "brief-retry",
		Name:    "spec",
		DocType: "spec",
		Title:   "Storage Spec",
		Content: "# Storage Spec\n\nVersion 2 replaces storage engine.\n",
		Chunks:  []store.ChunkInput{{Section: chunk.Section{Index: 0, HeadingPath: "Storage Spec", Content: "Version 2 replaces storage engine."}}},
	}); err != nil {
		t.Fatalf("SaveDocument rev 2: %v", err)
	}

	failDocOnce := true
	inf := &mockInference{
		docMetaReply: `{"summary":"Updated v2 architecture summary.","tags":["storage"]}`,
		docMetaErr: func() error {
			if failDocOnce {
				failDocOnce = false
				return errors.New("temporary gpu timeout")
			}
			return nil
		},
		briefReplyFn: func(userPrompt string) string {
			switch {
			case strings.Contains(userPrompt, "Concurrent v3 summary."):
				return "# brief-retry\n\nReflects Concurrent v3 summary."
			case strings.Contains(userPrompt, "Updated v2 architecture summary."):
				return "# brief-retry\n\nReflects Updated v2 architecture summary."
			default:
				return "# brief-retry\n\nReflects Old v1 summary."
			}
		},
	}
	w := enrich.New(enrich.Config{
		Store:        st,
		Inference:    inf,
		PollInterval: 10 * time.Millisecond,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	// 1. First enrich_doc fails and enters retry backoff.
	worked, err := w.ProcessOnce(ctx)
	if !worked || err == nil {
		t.Fatalf("expected failed enrich_doc attempt, got worked=%v err=%v", worked, err)
	}

	// 2. refresh_brief runs during the retry delay using the inherited v1 summary.
	worked, err = w.ProcessOnce(ctx)
	if !worked || err != nil {
		t.Fatalf("ProcessOnce refresh_brief during backoff = (%v, %v)", worked, err)
	}
	earlyBrief, err := st.GetProjectBrief(ctx, "brief-retry")
	if err != nil || !strings.Contains(earlyBrief.BriefMD, "Old v1 summary.") {
		t.Fatalf("early brief = %+v, err=%v", earlyBrief, err)
	}

	// 3. Make the delayed enrich_doc ready, then drain the queue.
	if err := st.Exec(ctx, `UPDATE enrichment_jobs SET run_after = NOW() - INTERVAL '1 second' WHERE status = 'pending'`); err != nil {
		t.Fatalf("make retry runnable: %v", err)
	}
	for range 10 {
		worked, err = w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("drain after retry: %v", err)
		}
		if !worked {
			break
		}
	}
	finalBrief, err := st.GetProjectBrief(ctx, "brief-retry")
	if err != nil {
		t.Fatalf("GetProjectBrief final: %v", err)
	}
	if !strings.Contains(finalBrief.BriefMD, "Updated v2 architecture summary.") {
		t.Fatalf("brief after enrich_doc retry stayed stale: %q", finalBrief.BriefMD)
	}

	// 4. Verify refreshBrief discards stale output when enrichment commits concurrently mid-synthesis.
	if err := st.EnqueueJob(ctx, "refresh_brief", "project", "brief-retry"); err != nil {
		t.Fatalf("EnqueueJob refresh_brief: %v", err)
	}
	// Trigger a real source hash change before calling refreshBrief by updating a note summary concurrently during synthesis.
	if err := st.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          "brief-retry/note",
		Project:     "brief-retry",
		NoteType:    "reference",
		Name:        "Storage Note",
		Description: "Initial note",
		Content:     "Initial note content.",
	}); err != nil {
		t.Fatalf("UpsertNote: %v", err)
	}
	// Fail enrich_note once so refresh_brief runs while note enrichment is in backoff.
	failNoteOnce := true
	inf.noteMetaReply = `{"summary":"Fresh note summary.","tags":["storage"]}`
	inf.noteMetaErr = func() error {
		if failNoteOnce {
			failNoteOnce = false
			return errors.New("temporary note gpu timeout")
		}
		return nil
	}
	worked, err = w.ProcessOnce(ctx)
	if !worked || err == nil {
		t.Fatalf("expected failed enrich_note attempt, got worked=%v err=%v", worked, err)
	}

	mutatedOnce := false
	inf.briefReplyFn = func(userPrompt string) string {
		if !mutatedOnce {
			mutatedOnce = true
			if _, uErr := st.UpdateDocumentEnrichment(ctx, "brief-retry/spec", 2, "Concurrent v3 summary.", []string{"storage"}); uErr != nil {
				t.Errorf("concurrent UpdateDocumentEnrichment: %v", uErr)
			}
			return "# brief-retry\n\nStale pre-v3 brief."
		}
		if strings.Contains(userPrompt, "Concurrent v3 summary.") && strings.Contains(userPrompt, "Fresh note summary.") {
			return "# brief-retry\n\nReflects Concurrent v3 summary and Fresh note summary."
		}
		if strings.Contains(userPrompt, "Concurrent v3 summary.") {
			return "# brief-retry\n\nReflects Concurrent v3 summary."
		}
		return "# brief-retry\n\nUnexpected prompt."
	}

	// Run the interrupted refresh_brief first: it must NOT overwrite the brief with "Stale pre-v3 brief.".
	worked, err = w.ProcessOnce(ctx)
	if !worked || err != nil {
		t.Fatalf("ProcessOnce interrupted refresh_brief = (%v, %v)", worked, err)
	}
	midBrief, err := st.GetProjectBrief(ctx, "brief-retry")
	if err != nil {
		t.Fatalf("GetProjectBrief mid: %v", err)
	}
	if strings.Contains(midBrief.BriefMD, "Stale pre-v3 brief.") {
		t.Fatalf("refreshBrief published stale brief despite concurrent input change: %q", midBrief.BriefMD)
	}

	// Now make enrich_note retry runnable and drain queue; final brief must reflect both v3 and Fresh note summary.
	if err := st.Exec(ctx, `UPDATE enrichment_jobs SET run_after = NOW() - INTERVAL '1 second' WHERE status = 'pending'`); err != nil {
		t.Fatalf("make note retry runnable: %v", err)
	}
	for range 10 {
		worked, err = w.ProcessOnce(ctx)
		if err != nil {
			t.Fatalf("drain after note retry: %v", err)
		}
		if !worked {
			break
		}
	}
	afterNoteBrief, err := st.GetProjectBrief(ctx, "brief-retry")
	if err != nil {
		t.Fatalf("GetProjectBrief after note retry: %v", err)
	}
	if !strings.Contains(afterNoteBrief.BriefMD, "Concurrent v3 summary") || !strings.Contains(afterNoteBrief.BriefMD, "Fresh note summary.") {
		t.Fatalf("final brief = %q, want both Concurrent v3 summary and Fresh note summary", afterNoteBrief.BriefMD)
	}
}

func TestEmbedGitHubItemRejectsStaleHashOnConcurrentEdit(t *testing.T) {
	st := openEnrichTestStore(t)
	ctx := t.Context()

	now := time.Date(2026, 12, 12, 13, 0, 0, 0, time.UTC)
	if err := st.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "rustatian/krakozhia",
		Owner:    "rustatian",
		Name:     "krakozhia",
		Project:  "krakozhia",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}

	item := store.GitHubItem{
		ID:              "rustatian/krakozhia#issue:77",
		RepoFullName:    "rustatian/krakozhia",
		Owner:           "rustatian",
		Project:         "krakozhia",
		Kind:            "issue",
		Number:          77,
		State:           "open",
		Title:           "V1 alpha issue",
		Body:            "Alpha body.",
		URL:             "https://github.com/rustatian/krakozhia/issues/77",
		GitHubCreatedAt: now,
		GitHubUpdatedAt: now,
	}
	if _, err := st.UpsertGitHubItem(ctx, item); err != nil {
		t.Fatalf("UpsertGitHubItem v1: %v", err)
	}

	vec1 := make([]float32, 1024)
	vec1[4] = 1.0
	vec2 := make([]float32, 1024)
	vec2[8] = 1.0

	mutated := false
	inf := &mockInference{
		embedFn: func(text string) []float32 {
			if strings.Contains(text, "V1 alpha issue") && !mutated {
				mutated = true
				updated := item
				updated.Title = "V2 beta issue"
				updated.Body = "Beta body."
				updated.GitHubUpdatedAt = now.Add(time.Minute)
				if _, err := st.UpsertGitHubItem(ctx, updated); err != nil {
					t.Errorf("concurrent UpsertGitHubItem v2: %v", err)
				}
				v2, err := st.GetGitHubItem(ctx, item.ID)
				if err != nil {
					t.Errorf("GetGitHubItem v2: %v", err)
				} else if ok, err := st.UpdateGitHubItemEmbedding(ctx, v2.ID, v2.ContentHash, vec2); err != nil || !ok {
					t.Errorf("concurrent UpdateGitHubItemEmbedding v2 = (%v, %v)", ok, err)
				}
				return vec1
			}
			return vec2
		},
	}
	w := enrich.New(enrich.Config{
		Store:        st,
		Inference:    inf,
		PollInterval: 10 * time.Millisecond,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})

	if worked, err := w.ProcessOnce(ctx); err != nil || !worked {
		t.Fatalf("ProcessOnce stale embed_github_item = (%v, %v)", worked, err)
	}

	hits, err := st.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormVector,
		QueryVector: vec2,
		Kind:        "github",
		Project:     "krakozhia",
		Limit:       5,
	})
	if err != nil || len(hits) != 1 || hits[0].ID != item.ID || hits[0].Distance == nil || *hits[0].Distance > 0.01 {
		t.Fatalf("expected v2 embedding preserved (dist ~0), got %+v, err=%v", hits, err)
	}
}
