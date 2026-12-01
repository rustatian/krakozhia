package enrich_test

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"log/slog"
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

	valid := map[string]bool{
		"krakozhia/old-spec": true,
		"krakozhia/self-doc": true,
	}

	cases := []struct {
		name      string
		raw       string
		wantSum   string
		wantTags  []string
		wantLinks int
		wantErr   bool
	}{
		{
			name:      "raw json normalizes tags and filters hallucinated supersedes",
			raw:       `{"summary":"  pgvector design  ","tags":["Postgres","pgvector","postgres","  Go "],"possible_supersedes":[{"id":"krakozhia/old-spec","reason":"replaces S3 Vectors"},{"id":"krakozhia/self-doc","reason":"self"},{"id":"krakozhia/invented","reason":"fake"}]}`,
			wantSum:   "pgvector design",
			wantTags:  []string{"postgres", "pgvector", "go"},
			wantLinks: 1,
		},
		{
			name:      "fenced json block accepted",
			raw:       "```json\n{\"summary\":\"Brief summary.\",\"tags\":[\"k8s\"]}\n```",
			wantSum:   "Brief summary.",
			wantTags:  []string{"k8s"},
			wantLinks: 0,
		},
		{
			name:      "string tags normalized",
			raw:       `{"summary":"String tags summary.","tags":"Go, Postgres - pgvector"}`,
			wantSum:   "String tags summary.",
			wantTags:  []string{"go", "postgres", "pgvector"},
			wantLinks: 0,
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
			got, err := enrich.ParseDocMeta(tc.raw, valid, "krakozhia/self-doc")
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got %+v", got)
				}
				return
			}
			if err != nil {
				t.Fatalf("ParseDocMeta() = %v", err)
			}
			if got.Summary != tc.wantSum || !slices.Equal(got.Tags, tc.wantTags) || len(got.PossibleSupersedes) != tc.wantLinks {
				t.Fatalf("got %+v, want sum=%q tags=%v links=%d", got, tc.wantSum, tc.wantTags, tc.wantLinks)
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
	chatCalls          int
	embedCalls         int
	failChat           bool
	extractPrompt      string
	extractJSONReply   string
	extractChatCalls   int
}

func (m *mockInference) EmbedDocument(_ context.Context, _ string) ([]float32, error) {
	m.embedCalls++
	v := make([]float32, 1024)
	v[0] = 1.0
	return v, nil
}

func (m *mockInference) ChatJSON(ctx context.Context, sys, user string, maxTokens int) (string, error) {
	return m.Chat(ctx, sys, user, maxTokens)
}

func (m *mockInference) Chat(_ context.Context, sys, user string, _ int) (string, error) {
	m.chatCalls++
	if m.failChat {
		return "", errors.New("gpu offline")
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
		return "This section covers storage details in Vector Design.", nil
	}
	if strings.Contains(sys, "project brief") {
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
		return `{"title":"Chat History Design","summary":"Decided to distill transcripts asynchronously on RX 9070 XT.","tags":["chat","gpu","postgres"],"markdown":"## Context and Goal\nStore cross-model chat history.\n\n## Decisions Made\nDistill transcripts into versioned chat documents.\n\n## Changes and Outcomes\nAdded chat_sessions table.\n\n## Open Questions\nNone."}`, nil
	}
	if strings.Contains(user, "Existing documents") {
		return `{"summary":"Vector storage architecture.","tags":["PostgreSQL","pgvector"],"possible_supersedes":[{"id":"krakozhia/old-spec","reason":"replaces old spec"}]}`, nil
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
	if err != nil || len(chunks) != 1 || chunks[0].ContextPrefix == "" {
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
	// flows into the project brief for a local project alias ("core" -> "rapira-rs/rapira").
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
		wantErr   bool
	}{
		{
			name:      "parses structured json response",
			raw:       `{"title":"GPU Setup","summary":"Passed RX 9070 XT through to wodka-3.","tags":["GPU","Talos"],"markdown":"## Decisions Made\nUse VFIO."}`,
			fallback:  "Fallback",
			wantTitle: "GPU Setup",
			wantSum:   "Passed RX 9070 XT through to wodka-3.",
			wantTags:  []string{"gpu", "talos"},
		},
		{
			name:      "parses hyphen-separated string tags",
			raw:       `{"title":"Editorial Review","summary":"Checked cost analysis.","tags":"rust - python - cost-analysis - review","markdown":"## Context and Goal\nVerify editorial."}`,
			fallback:  "Fallback",
			wantTitle: "Editorial Review",
			wantSum:   "Checked cost analysis.",
			wantTags:  []string{"rust", "python", "cost-analysis", "review"},
		},
		{
			name:      "parses space-and-comma-separated string tags",
			raw:       `{"title":"Fixer Pass","summary":"Fixed claims.","tags":"rust, html python","markdown":"## Changes and Outcomes\nUpdated claims."}`,
			fallback:  "Fallback",
			wantTitle: "Fixer Pass",
			wantSum:   "Fixed claims.",
			wantTags:  []string{"rust", "html", "python"},
		},
		{
			name:     "malformed json object fails instead of embedding raw json",
			raw:      `{"title":"Truncated","markdown":"## Context`,
			fallback: "Fallback",
			wantErr:  true,
		},
		{
			name:      "strips think block and preamble before json",
			raw:       "<think>reasoning here</think>\nHere is the JSON:\n{\"title\":\"GPU Setup\",\"summary\":\"Switched to Gemma 4 12B.\",\"tags\":[\"gpu\",\"gemma4\"],\"markdown\":\"## Decisions Made\\nUse Gemma 4.\"}",
			fallback:  "Fallback",
			wantTitle: "GPU Setup",
			wantSum:   "Switched to Gemma 4 12B.",
			wantTags:  []string{"gpu", "gemma4"},
		},
		{
			name:     "non-json markdown rejected for retry",
			raw:      "# Plain Markdown Title\n\n## Decisions Made\nKept simple config.\n",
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
			if got.Title != tc.wantTitle || got.Summary != tc.wantSum || !slices.Equal(got.Tags, tc.wantTags) || got.Markdown == "" {
				t.Fatalf("ParseChatDistill() = %+v, want title=%q sum=%q tags=%v", got, tc.wantTitle, tc.wantSum, tc.wantTags)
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
			name:       "normalizes slug category scope trigger applies_to and strips think fence",
			raw:        "<think>checking feedback</think>\n```json\n{\"learnings\":[{\"id\":\"Prefer Small/PRs!\",\"scope\":\"General\",\"category\":\"Workflow\",\"trigger\":\"Explicit_Rule\",\"applies_to\":\"Standing_Policy\",\"title\":\"Prefer small pull requests\",\"content\":\"Keep one feature per pull request.\",\"user_quote\":\"Always keep PRs small.\"}]}\n```",
			wantIDs:    []string{"prefer-small-prs"},
			wantCats:   []string{"workflow"},
			wantScopes: []string{"general"},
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
			name:       "empty category defaults to workflow empty scope defaults to project and punctuation-only id dropped",
			raw:        `{"learnings":[{"id":"!!!","category":"style","trigger":"explicit_rule","applies_to":"standing_policy","title":"Drop me","content":"Invalid slug.","user_quote":"Always drop punctuation."},{"id":"default-cat","category":"","trigger":"explicit_rule","applies_to":"standing_policy","title":"Default category","content":"Uses workflow.","user_quote":"Always use workflow."}]}`,
			wantIDs:    []string{"default-cat"},
			wantCats:   []string{"workflow"},
			wantScopes: []string{"project"},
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
		extractJSONReply: `{"learnings":[` +
			`{"id":"keep-agents-general","scope":"general","category":"workflow","trigger":"explicit_rule","applies_to":"standing_policy","title":"Keep AGENTS.md general","content":"Store concrete rules in krakozhia instead of AGENTS.md.","user_quote":"Always keep AGENTS.md general and store concrete rules in the KB."},` +
			`{"id":"bump-krakozhia-image","scope":"project","category":"workflow","trigger":"explicit_rule","applies_to":"standing_policy","title":"Bump krakozhia image","content":"Bump the krakozhia image in infrastructure after pushing to main.","user_quote":"remember to bump the image in infrastructure after pushing to main"},` +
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
	if cand.Status != "candidate" || cand.Project != "" || cand.SourceAgent != "antigravity" ||
		!strings.Contains(cand.Evidence, "[2026-11-29 krakozhia antigravity:sess-learn-1]") ||
		!strings.Contains(cand.Evidence, "Always keep AGENTS.md general") {
		t.Fatalf("extracted general candidate = %+v", cand)
	}

	projCand, err := st.GetLearning(ctx, "bump-krakozhia-image")
	if err != nil {
		t.Fatalf("GetLearning bump-krakozhia-image: %v", err)
	}
	if projCand.Status != "candidate" || projCand.Project != "krakozhia" {
		t.Fatalf("extracted project candidate = %+v, want status=candidate project=krakozhia", projCand)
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
