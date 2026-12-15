package store_test

import (
	"errors"
	"slices"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestValidateProjectName(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		input   string
		want    string
		wantErr bool
	}{
		{name: "simple short name", input: "rapira", want: "rapira"},
		{name: "dotted github repo name", input: ".github", want: ".github"},
		{name: "pages repo name", input: "rapira-rs.github.io", want: "rapira-rs.github.io"},
		{name: "legacy claude folder slug", input: "-home-valery-projects-rapira-core", want: "-home-valery-projects-rapira-core"},
		{name: "trims surrounding spaces", input: "  rapira-core  ", want: "rapira-core"},
		{name: "empty rejected", input: "", wantErr: true},
		{name: "whitespace only rejected", input: "   \t ", wantErr: true},
		{name: "slash rejected", input: "rapira/core", wantErr: true},
		{name: "hash rejected", input: "rapira#1", wantErr: true},
		{name: "embedded space rejected", input: "rapira core", wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.ValidateProjectName(tc.input)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("ValidateProjectName(%q) err = %v, want ErrInvalidInput", tc.input, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("ValidateProjectName(%q) unexpected err: %v", tc.input, err)
			}
			if got != tc.want {
				t.Fatalf("ValidateProjectName(%q) = %q, want %q", tc.input, got, tc.want)
			}
		})
	}
}

func TestProjectAliasLifecycleAndChains(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	invalidCases := []struct {
		name      string
		alias     string
		canonical string
	}{
		{name: "empty alias", alias: "", canonical: "rapira"},
		{name: "empty canonical", alias: "core", canonical: ""},
		{name: "self alias", alias: "rapira", canonical: "rapira"},
		{name: "slash in alias", alias: "rapira/core", canonical: "rapira"},
		{name: "hash in canonical", alias: "core", canonical: "rapira#1"},
	}
	for _, tc := range invalidCases {
		t.Run("invalid/"+tc.name, func(t *testing.T) {
			if _, err := s.SetProjectAlias(ctx, tc.alias, tc.canonical); !errors.Is(err, store.ErrInvalidInput) {
				t.Fatalf("SetProjectAlias(%q, %q) err = %v, want ErrInvalidInput", tc.alias, tc.canonical, err)
			}
		})
	}

	pa, err := s.SetProjectAlias(ctx, "core", "rapira")
	if err != nil {
		t.Fatalf("SetProjectAlias(core, rapira): %v", err)
	}
	if pa.Alias != "core" || pa.Canonical != "rapira" {
		t.Fatalf("SetProjectAlias returned %+v, want core -> rapira", pa)
	}

	// Idempotent repeat succeeds.
	if _, err := s.SetProjectAlias(ctx, "core", "rapira"); err != nil {
		t.Fatalf("repeat SetProjectAlias: %v", err)
	}

	// Reverse alias creates a cycle and fails validation.
	if _, err := s.SetProjectAlias(ctx, "rapira", "core"); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("reverse SetProjectAlias(rapira, core) err = %v, want ErrInvalidInput", err)
	}

	// Aliasing the canonical target flattens existing aliases to single hop.
	if _, err := s.SetProjectAlias(ctx, "rapira", "rapira-runtime"); err != nil {
		t.Fatalf("SetProjectAlias(rapira, rapira-runtime): %v", err)
	}
	// Aliasing through an alias resolves to the final canonical project.
	pa2, err := s.SetProjectAlias(ctx, "rapira-core", "core")
	if err != nil {
		t.Fatalf("SetProjectAlias(rapira-core, core): %v", err)
	}
	if pa2.Canonical != "rapira-runtime" {
		t.Fatalf("resolved canonical = %q, want rapira-runtime", pa2.Canonical)
	}

	aliases, err := s.ListProjectAliases(ctx)
	if err != nil {
		t.Fatalf("ListProjectAliases: %v", err)
	}
	wantPairs := []string{
		"core->rapira-runtime",
		"rapira->rapira-runtime",
		"rapira-core->rapira-runtime",
	}
	var gotPairs []string
	for _, a := range aliases {
		gotPairs = append(gotPairs, a.Alias+"->"+a.Canonical)
	}
	if !slices.Equal(gotPairs, wantPairs) {
		t.Fatalf("ListProjectAliases = %v, want %v", gotPairs, wantPairs)
	}

	for _, tc := range []struct {
		name string
		in   string
		want string
	}{
		{name: "flattened alias", in: "core", want: "rapira-runtime"},
		{name: "direct alias", in: "rapira", want: "rapira-runtime"},
		{name: "canonical unchanged", in: "rapira-runtime", want: "rapira-runtime"},
		{name: "unknown unchanged", in: "krakozhia", want: "krakozhia"},
		{name: "empty unchanged", in: " ", want: ""},
	} {
		t.Run("resolve/"+tc.name, func(t *testing.T) {
			got, err := s.ResolveProjectAlias(ctx, tc.in)
			if err != nil {
				t.Fatalf("ResolveProjectAlias(%q): %v", tc.in, err)
			}
			if got != tc.want {
				t.Fatalf("ResolveProjectAlias(%q) = %q, want %q", tc.in, got, tc.want)
			}
		})
	}

	if err := s.DeleteProjectAlias(ctx, "core"); err != nil {
		t.Fatalf("DeleteProjectAlias(core): %v", err)
	}
	if err := s.DeleteProjectAlias(ctx, "core"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("second DeleteProjectAlias(core) err = %v, want ErrNotFound", err)
	}
	got, err := s.ResolveProjectAlias(ctx, "core")
	if err != nil {
		t.Fatalf("ResolveProjectAlias after delete: %v", err)
	}
	if got != "core" {
		t.Fatalf("ResolveProjectAlias(core) after delete = %q, want core", got)
	}
}

func TestAliasResolutionAcrossReadsAndWrites(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	if _, err := s.SetProjectAlias(ctx, "core", "rapira"); err != nil {
		t.Fatalf("SetProjectAlias(core): %v", err)
	}
	if _, err := s.SetProjectAlias(ctx, "rapira-core", "rapira"); err != nil {
		t.Fatalf("SetProjectAlias(rapira-core): %v", err)
	}

	vec := unitVec(1024, 0, 1.0)
	docContent := "# Engine Architecture\n\nRapira ring buffer design details."
	sections := chunk.Split(docContent, "Engine Architecture")
	chunks := make([]store.ChunkInput, len(sections))
	for i, sec := range sections {
		chunks[i] = store.ChunkInput{Section: sec, Embedding: vec}
	}

	saved, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project:     "rapira-core",
		Name:        "arch",
		DocType:     "spec",
		Title:       "Engine Architecture",
		Content:     docContent,
		SourceAgent: "claude",
		Chunks:      chunks,
	})
	if err != nil {
		t.Fatalf("SaveDocument: %v", err)
	}
	if saved.ID != "rapira/arch" {
		t.Fatalf("SaveDocument ID = %q, want rapira/arch", saved.ID)
	}

	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          "-home-valery-rapira-core/ring-note",
		Project:     "core",
		NoteType:    "project",
		Name:        "ring-note",
		Description: "Ring buffer note",
		Content:     "Rapira ring buffer sizing note.",
		Embedding:   vec,
	}); err != nil {
		t.Fatalf("UpsertNote: %v", err)
	}

	if _, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent:  "claude",
		ExternalID:   "sess-1",
		Project:      "core",
		RepoFullName: "rapira-rs/rapira",
		Title:        "Ring buffer chat",
		RawExcerpt:   "Discussed ring buffer layout.",
	}); err != nil {
		t.Fatalf("UpsertChatSession: %v", err)
	}
	cs, err := s.GetChatSession(ctx, "claude:sess-1")
	if err != nil {
		t.Fatalf("GetChatSession: %v", err)
	}
	if cs.Project != "rapira" {
		t.Fatalf("chat session project = %q, want rapira", cs.Project)
	}

	bench, err := s.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project:    "rapira-core",
		Suite:      "ring",
		Metric:     "throughput",
		Value:      120000,
		Unit:       "ops/s",
		DocumentID: new("rapira-core/arch"),
	})
	if err != nil {
		t.Fatalf("RecordBenchmark: %v", err)
	}
	if bench.Project != "rapira" {
		t.Fatalf("benchmark project = %q, want rapira", bench.Project)
	}
	if bench.DocumentID == nil || *bench.DocumentID != "rapira/arch" {
		t.Fatalf("benchmark document_id = %v, want rapira/arch", bench.DocumentID)
	}

	if err := s.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "rapira-rs/rapira",
		Project:  "core",
		SyncHash: "h1",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepo: %v", err)
	}
	repo, err := s.GetGitHubRepo(ctx, "rapira-rs/rapira")
	if err != nil {
		t.Fatalf("GetGitHubRepo: %v", err)
	}
	if repo.Project != "rapira" {
		t.Fatalf("github repo project = %q, want rapira", repo.Project)
	}

	if _, err := s.UpsertGitHubItem(ctx, store.GitHubItem{
		RepoFullName: "rapira-rs/rapira",
		Project:      "core",
		Kind:         "issue",
		Number:       42,
		State:        "open",
		Title:        "Ring buffer issue",
		Body:         "Rapira ring buffer issue details.",
	}); err != nil {
		t.Fatalf("UpsertGitHubItem: %v", err)
	}
	if updated, err := s.UpdateGitHubItemEmbedding(ctx, "rapira-rs/rapira#issue:42", "", vec); err != nil || !updated {
		t.Fatalf("UpdateGitHubItemEmbedding = (%v, %v)", updated, err)
	}

	if err := s.UpsertProjectBrief(ctx, "core", "# Rapira Brief", "briefhash"); err != nil {
		t.Fatalf("UpsertProjectBrief: %v", err)
	}

	if err := s.EnqueueJob(ctx, "distill_project_roadmap", "project", "core"); err != nil {
		t.Fatalf("EnqueueJob: %v", err)
	}

	// Read paths resolve alias names transparently.
	if doc, err := s.GetDocument(ctx, "rapira-core/arch", 0); err != nil || doc.ID != "rapira/arch" {
		t.Fatalf("GetDocument(rapira-core/arch) = (%q, %v), want (rapira/arch, nil)", doc.ID, err)
	}
	if ch, err := s.GetChunk(ctx, "rapira-core/arch#0"); err != nil || ch.ID != "rapira/arch#0" {
		t.Fatalf("GetChunk(rapira-core/arch#0) = (%q, %v), want (rapira/arch#0, nil)", ch.ID, err)
	}
	if docs, err := s.ListDocuments(ctx, "core", "", 10); err != nil || len(docs) != 1 || docs[0].ID != "rapira/arch" {
		t.Fatalf("ListDocuments(core) = (%v, %v), want [rapira/arch]", docs, err)
	}
	if notes, err := s.ListNotes(ctx, "rapira-core", "", 10); err != nil || len(notes) != 1 || notes[0].Project != "rapira" {
		t.Fatalf("ListNotes(rapira-core) = (%v, %v), want 1 note under rapira", notes, err)
	}
	if benches, err := s.QueryBenchmarks(ctx, store.BenchmarkFilter{Project: "core"}); err != nil || len(benches) != 1 {
		t.Fatalf("QueryBenchmarks(core) = (%d, %v), want 1", len(benches), err)
	}
	if cmpRows, err := s.CompareBenchmarks(ctx, "rapira-core", "ring", "throughput", 10); err != nil || len(cmpRows) != 1 {
		t.Fatalf("CompareBenchmarks(rapira-core) = (%d, %v), want 1", len(cmpRows), err)
	}
	if brief, err := s.GetProjectBrief(ctx, "rapira-core"); err != nil || brief.Project != "rapira" {
		t.Fatalf("GetProjectBrief(rapira-core) = (%+v, %v), want project=rapira", brief, err)
	}
	if repos, err := s.ListReposForProject(ctx, "rapira-core"); err != nil || len(repos) != 1 {
		t.Fatalf("ListReposForProject(rapira-core) = (%d, %v), want 1", len(repos), err)
	}
	if owners, err := s.ListOwnersForProject(ctx, "core"); err != nil || !slices.Equal(owners, []string{"rapira-rs"}) {
		t.Fatalf("ListOwnersForProject(core) = (%v, %v), want [rapira-rs]", owners, err)
	}
	if items, err := s.ListGitHubItems(ctx, store.GitHubItemFilter{Project: "core"}); err != nil || len(items) != 1 {
		t.Fatalf("ListGitHubItems(core) = (%d, %v), want 1", len(items), err)
	}
	if jobs, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Project: "core"}); err != nil || len(jobs) == 0 {
		t.Fatalf("ListEnrichmentJobs(core) = (%d, %v), want >0", len(jobs), err)
	}
	if stats, err := s.JobStats(ctx, "core"); err != nil || stats["pending"] == 0 {
		t.Fatalf("JobStats(core) = (%v, %v), want pending > 0", stats, err)
	}

	hits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormHybrid,
		Text:        "ring buffer",
		QueryVector: vec,
		Project:     "core",
		Limit:       10,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge(project=core): %v", err)
	}
	kinds := map[string]bool{}
	for _, h := range hits {
		kinds[h.Kind] = true
	}
	if !kinds["doc"] || !kinds["note"] || !kinds["github"] {
		t.Fatalf("SearchKnowledge(project=core) kinds = %v, want doc, note, github", kinds)
	}

	excludedHits, err := s.SearchKnowledge(ctx, store.SearchQuery{
		Form:               store.FormHybrid,
		Text:               "ring buffer",
		QueryVector:        vec,
		Kind:               "note",
		ExcludeNoteProject: "core",
		Limit:              10,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge(exclude=core): %v", err)
	}
	if len(excludedHits) != 0 {
		t.Fatalf("SearchKnowledge(exclude=core) returned %d notes, want 0", len(excludedHits))
	}
}

func TestMergeProjectAllTablesAndCollisions(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	vec := unitVec(1024, 0, 1.0)
	makeChunks := func(title, body string) []store.ChunkInput {
		secs := chunk.Split(body, title)
		out := make([]store.ChunkInput, len(secs))
		for i, sec := range secs {
			out[i] = store.ChunkInput{Section: sec, Embedding: vec}
		}
		return out
	}

	// Pre-existing alias pointing to core verifies chain flattening during merge.
	if _, err := s.SetProjectAlias(ctx, "legacy-core", "core"); err != nil {
		t.Fatalf("SetProjectAlias(legacy-core, core): %v", err)
	}

	// Seed target project "rapira".
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "rapira", Name: "roadmap", DocType: "roadmap", Title: "Rapira Roadmap", SourceAgent: "githubsync",
		Content: "# Rapira Roadmap\n\nExisting roadmap.", Chunks: makeChunks("Rapira Roadmap", "# Rapira Roadmap\n\nExisting roadmap."),
	}); err != nil {
		t.Fatalf("seed rapira/roadmap: %v", err)
	}
	sameBody := "# Identical Doc\n\nExact same body."
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "rapira", Name: "same-doc", DocType: "spec", Title: "Identical Doc",
		Content: sameBody, Chunks: makeChunks("Identical Doc", sameBody),
	}); err != nil {
		t.Fatalf("seed rapira/same-doc: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "rapira", Name: "shared-diff", DocType: "spec", Title: "Rapira Diff",
		Content: "# Rapira Diff\n\nTarget version.", Chunks: makeChunks("Rapira Diff", "# Rapira Diff\n\nTarget version."),
	}); err != nil {
		t.Fatalf("seed rapira/shared-diff: %v", err)
	}
	if err := s.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "rapira-rs/rapira", Project: "rapira", SyncHash: "sync1",
	}); err != nil {
		t.Fatalf("seed rapira github repo: %v", err)
	}

	// Seed source project "core" with unique doc (2 revisions), colliding roadmap, identical doc, differing doc, and existing suffixed doc.
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "core", Name: "design", DocType: "spec", Title: "Core Design v1",
		Content: "# Core Design\n\nRevision 1.", Chunks: makeChunks("Core Design v1", "# Core Design\n\nRevision 1."),
	}); err != nil {
		t.Fatalf("seed core/design rev1: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "core", Name: "design", DocType: "spec", Title: "Core Design v2",
		Content: "# Core Design\n\nRevision 2.", Chunks: makeChunks("Core Design v2", "# Core Design\n\nRevision 2."),
	}); err != nil {
		t.Fatalf("seed core/design rev2: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "core", Name: "roadmap", DocType: "roadmap", Title: "Core Roadmap", SourceAgent: "githubsync",
		Content: "# Core Roadmap\n\nOld roadmap.", Chunks: makeChunks("Core Roadmap", "# Core Roadmap\n\nOld roadmap."),
	}); err != nil {
		t.Fatalf("seed core/roadmap: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "core", Name: "same-doc", DocType: "spec", Title: "Identical Doc",
		Content: sameBody, Chunks: makeChunks("Identical Doc", sameBody),
	}); err != nil {
		t.Fatalf("seed core/same-doc: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "core", Name: "shared-diff", DocType: "spec", Title: "Core Diff",
		Content: "# Core Diff\n\nSource version.", Chunks: makeChunks("Core Diff", "# Core Diff\n\nSource version."),
	}); err != nil {
		t.Fatalf("seed core/shared-diff: %v", err)
	}
	if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
		Project: "core", Name: "shared-diff-core", DocType: "spec", Title: "Core Already Suffixed",
		Content: "# Core Suffixed\n\nSeparate doc.", Chunks: makeChunks("Core Suffixed", "# Core Suffixed\n\nSeparate doc."),
	}); err != nil {
		t.Fatalf("seed core/shared-diff-core: %v", err)
	}
	if err := s.EnqueueJob(ctx, "distill_org_roadmap", "org", "core"); err != nil {
		t.Fatalf("seed org roadmap job: %v", err)
	}
	if err := s.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "doc", SourceID: "core/design",
		TargetKind: "doc", TargetID: "core/shared-diff",
		Relation: "possible_supersedes", Note: "design supersedes diff",
	}); err != nil {
		t.Fatalf("seed record link: %v", err)
	}

	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID: "-home-valery-rapira-core/note-1", Project: "core", NoteType: "project",
		Name: "note-1", Description: "Core note", Content: "Core note body.",
	}); err != nil {
		t.Fatalf("seed core note: %v", err)
	}

	bDesign, err := s.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project: "core", Suite: "ipc", Metric: "latency", Value: 12.5, Unit: "us",
		DocumentID: new("core/design"),
	})
	if err != nil {
		t.Fatalf("seed core benchmark on design: %v", err)
	}
	bSame, err := s.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project: "core", Suite: "ipc", Metric: "throughput", Value: 50000, Unit: "ops/s",
		DocumentID: new("core/same-doc"),
	})
	if err != nil {
		t.Fatalf("seed core benchmark on same-doc: %v", err)
	}

	now := time.Now().UTC()
	if _, err := s.UpsertChatSession(ctx, store.IngestChatInput{
		SourceAgent: "claude", ExternalID: "core-chat-1", Project: "core",
		RepoFullName: "rapira-rs/rapira", Title: "Core chat", TranscriptHash: "h1", RawExcerpt: "Chat excerpt.",
		UpdatedAt: &now,
	}); err != nil {
		t.Fatalf("seed core chat: %v", err)
	}
	if err := s.MarkChatDistilled(ctx, "claude:core-chat-1", "core/design", "h1"); err != nil {
		t.Fatalf("MarkChatDistilled: %v", err)
	}

	if err := s.UpsertGitHubRepo(ctx, store.GitHubRepo{
		FullName: "rapira-rs/extra", Project: "core", SyncHash: "sync2",
	}); err != nil {
		t.Fatalf("seed extra github repo: %v", err)
	}
	if _, err := s.UpsertGitHubItem(ctx, store.GitHubItem{
		RepoFullName: "rapira-rs/extra", Project: "core", Kind: "issue", Number: 7,
		State: "open", Title: "Extra issue",
	}); err != nil {
		t.Fatalf("seed extra github item: %v", err)
	}
	if err := s.UpsertProjectBrief(ctx, "core", "# Core Brief", "corehash"); err != nil {
		t.Fatalf("seed core brief: %v", err)
	}

	// Merge core -> rapira.
	res, err := s.MergeProject(ctx, "core", "rapira")
	if err != nil {
		t.Fatalf("MergeProject(core, rapira): %v", err)
	}
	if res.From != "core" || res.To != "rapira" {
		t.Fatalf("MergeProject From/To = %q -> %q, want core -> rapira", res.From, res.To)
	}
	if res.DocumentsMoved != 3 || res.DocumentsDeduplicated != 1 || res.RoadmapsDropped != 1 {
		t.Fatalf("doc counts = moved:%d dedup:%d roadmaps:%d, want 3, 1, 1",
			res.DocumentsMoved, res.DocumentsDeduplicated, res.RoadmapsDropped)
	}
	if len(res.DocumentsRenamed) != 1 || res.DocumentsRenamed[0].FromID != "core/shared-diff" || res.DocumentsRenamed[0].ToID != "rapira/shared-diff-core-2" {
		t.Fatalf("DocumentsRenamed = %+v, want [core/shared-diff -> rapira/shared-diff-core-2]", res.DocumentsRenamed)
	}
	if res.NotesMoved != 1 || res.BenchmarksMoved != 2 || res.ChatsMoved != 1 ||
		res.GitHubReposMoved != 1 || res.ProjectReposMoved != 2 || res.GitHubItemsMoved != 1 || !res.BriefDeleted {
		t.Fatalf("unexpected merge counts: %+v", res)
	}

	// Source project disappears from summaries.
	summaries, err := s.ListProjectSummaries(ctx)
	if err != nil {
		t.Fatalf("ListProjectSummaries: %v", err)
	}
	for _, ps := range summaries {
		if ps.Project == "core" {
			t.Fatalf("merged project core still present in ListProjectSummaries: %+v", ps)
		}
	}

	// Revisions, chunks, record_links, chat_sessions, and benchmarks all point to canonical IDs.
	rev1, err := s.GetDocument(ctx, "rapira/design", 1)
	if err != nil || rev1.ContentMD != "# Core Design\n\nRevision 1." {
		t.Fatalf("rapira/design rev1 = (%q, %v)", rev1.ContentMD, err)
	}
	rev2, err := s.GetDocument(ctx, "core/design", 0) // alias fallback lookup
	if err != nil || rev2.ID != "rapira/design" || rev2.Revision != 2 {
		t.Fatalf("alias lookup core/design = (%+v, %v)", rev2, err)
	}
	ch, err := s.GetChunk(ctx, "rapira/design#0")
	if err != nil || ch.DocumentID != "rapira/design" {
		t.Fatalf("GetChunk(rapira/design#0) = (%+v, %v)", ch, err)
	}
	renamedDoc, err := s.GetDocument(ctx, "rapira/shared-diff-core-2", 0)
	if err != nil || renamedDoc.ContentMD != "# Core Diff\n\nSource version." {
		t.Fatalf("renamed doc = (%q, %v)", renamedDoc.ContentMD, err)
	}
	suffixedDoc, err := s.GetDocument(ctx, "rapira/shared-diff-core", 0)
	if err != nil || suffixedDoc.ContentMD != "# Core Suffixed\n\nSeparate doc." {
		t.Fatalf("existing suffixed doc = (%q, %v)", suffixedDoc.ContentMD, err)
	}
	origDoc, err := s.GetDocument(ctx, "rapira/shared-diff", 0)
	if err != nil || origDoc.ContentMD != "# Rapira Diff\n\nTarget version." {
		t.Fatalf("target doc overwritten: (%q, %v)", origDoc.ContentMD, err)
	}
	links, err := s.ListRecordLinks(ctx, "doc", "rapira/shared-diff-core-2")
	if err != nil || len(links) != 1 || links[0].SourceID != "rapira/design" {
		t.Fatalf("ListRecordLinks(rapira/shared-diff-core-2) = (%+v, %v), want source rapira/design", links, err)
	}
	// Org roadmap jobs are untouched by project merge.
	rapiraJobs, err := s.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Project: "rapira", Limit: 50})
	if err != nil {
		t.Fatalf("ListEnrichmentJobs(rapira): %v", err)
	}
	for _, j := range rapiraJobs {
		if j.TargetKind == "org" {
			t.Fatalf("org job unexpectedly moved to rapira: %+v", j)
		}
	}
	cs, err := s.GetChatSession(ctx, "claude:core-chat-1")
	if err != nil || cs.Project != "rapira" || cs.DocumentID == nil || *cs.DocumentID != "rapira/design" {
		t.Fatalf("merged chat session = (%+v, %v)", cs, err)
	}
	benches, err := s.QueryBenchmarks(ctx, store.BenchmarkFilter{Project: "rapira", Limit: 10})
	if err != nil || len(benches) != 2 {
		t.Fatalf("QueryBenchmarks(rapira) = (%d, %v), want 2", len(benches), err)
	}
	benchDocs := map[int64]string{}
	for _, b := range benches {
		if b.DocumentID != nil {
			benchDocs[b.ID] = *b.DocumentID
		}
	}
	if benchDocs[bDesign.ID] != "rapira/design" || benchDocs[bSame.ID] != "rapira/same-doc" {
		t.Fatalf("benchmark document_ids = %v, want %d->rapira/design and %d->rapira/same-doc", benchDocs, bDesign.ID, bSame.ID)
	}

	// Alias table contains both core -> rapira and flattened legacy-core -> rapira.
	for _, alias := range []string{"core", "legacy-core"} {
		got, err := s.ResolveProjectAlias(ctx, alias)
		if err != nil || got != "rapira" {
			t.Fatalf("ResolveProjectAlias(%q) = (%q, %v), want rapira", alias, got, err)
		}
	}

	// Merging another project into an alias ("core") resolves to "rapira".
	if err := s.UpsertNote(ctx, store.UpsertNoteInput{
		ID: "rapira-core/note-2", Project: "rapira-core", NoteType: "project",
		Name: "note-2", Description: "Second note", Content: "Second note body.",
	}); err != nil {
		t.Fatalf("seed rapira-core note: %v", err)
	}
	res2, err := s.MergeProject(ctx, "rapira-core", "core")
	if err != nil {
		t.Fatalf("MergeProject(rapira-core, core): %v", err)
	}
	if res2.To != "rapira" || res2.NotesMoved != 1 {
		t.Fatalf("MergeProject(rapira-core, core) = %+v, want To=rapira, NotesMoved=1", res2)
	}

	// Invalid merges return ErrInvalidInput.
	for _, tc := range []struct {
		name string
		from string
		to   string
	}{
		{name: "self merge", from: "rapira", to: "rapira"},
		{name: "cycle merge into own alias", from: "rapira", to: "core"},
		{name: "empty from", from: "", to: "rapira"},
		{name: "slash in to", from: "a", to: "b/c"},
	} {
		t.Run("invalid-merge/"+tc.name, func(t *testing.T) {
			if _, err := s.MergeProject(ctx, tc.from, tc.to); !errors.Is(err, store.ErrInvalidInput) {
				t.Fatalf("MergeProject(%q, %q) err = %v, want ErrInvalidInput", tc.from, tc.to, err)
			}
		})
	}
}

func TestMergeProjectPreservesHistoryAuthorshipAndUserRoadmaps(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	t.Run("preserves_unique_revision_history_and_authorship_while_deduplicating_true_duplicate", func(t *testing.T) {
		bodyA := "# Spec\n\nRevision A details."
		bodyB := "# Spec\n\nRevision B details."

		// Source doc has revisions A -> B; target has only B.
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "src-hist", Name: "design", DocType: "spec", Title: "Design", SourceAgent: "claude", Content: bodyA,
		}); err != nil {
			t.Fatalf("seed src design rev1: %v", err)
		}
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "src-hist", Name: "design", DocType: "spec", Title: "Design", SourceAgent: "claude", Content: bodyB,
		}); err != nil {
			t.Fatalf("seed src design rev2: %v", err)
		}
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "dst-hist", Name: "design", DocType: "spec", Title: "Design", SourceAgent: "claude", Content: bodyB,
		}); err != nil {
			t.Fatalf("seed dst design rev1: %v", err)
		}

		// Same content B, different authorship (claude vs codex) must rename instead of dropping.
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "src-hist", Name: "authored", DocType: "spec", Title: "Authored", SourceAgent: "claude", Content: bodyB,
		}); err != nil {
			t.Fatalf("seed src authored: %v", err)
		}
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "dst-hist", Name: "authored", DocType: "spec", Title: "Authored", SourceAgent: "codex", Content: bodyB,
		}); err != nil {
			t.Fatalf("seed dst authored: %v", err)
		}

		// True duplicate control: identical single-revision history, type, title, and author.
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "src-hist", Name: "exact-dup", DocType: "spec", Title: "Exact Dup", SourceAgent: "claude", Content: bodyA,
		}); err != nil {
			t.Fatalf("seed src exact-dup: %v", err)
		}
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "dst-hist", Name: "exact-dup", DocType: "spec", Title: "Exact Dup", SourceAgent: "claude", Content: bodyA,
		}); err != nil {
			t.Fatalf("seed dst exact-dup: %v", err)
		}

		res, err := s.MergeProject(ctx, "src-hist", "dst-hist")
		if err != nil {
			t.Fatalf("MergeProject: %v", err)
		}
		if res.DocumentsDeduplicated != 1 || res.DocumentsMoved != 2 || len(res.DocumentsRenamed) != 2 {
			t.Fatalf("merge counts = dedup:%d moved:%d renamed:%+v, want dedup:1 moved:2 renamed:2",
				res.DocumentsDeduplicated, res.DocumentsMoved, res.DocumentsRenamed)
		}

		// Both original revisions A and B of src-hist/design remain readable under the renamed ID.
		rev1, err := s.GetDocument(ctx, "dst-hist/design-src-hist", 1)
		if err != nil || rev1.ContentMD != bodyA {
			t.Fatalf("renamed design rev1 = (%q, %v), want bodyA", rev1.ContentMD, err)
		}
		rev2, err := s.GetDocument(ctx, "dst-hist/design-src-hist", 2)
		if err != nil || rev2.ContentMD != bodyB {
			t.Fatalf("renamed design rev2 = (%q, %v), want bodyB", rev2.ContentMD, err)
		}
		dstDesign, err := s.GetDocument(ctx, "dst-hist/design", 1)
		if err != nil || dstDesign.ContentMD != bodyB {
			t.Fatalf("target design rev1 = (%q, %v), want bodyB", dstDesign.ContentMD, err)
		}

		// Authorship-differing document is renamed and retains its author.
		renamedAuth, err := s.GetDocument(ctx, "dst-hist/authored-src-hist", 1)
		if err != nil || renamedAuth.SourceAgent != "claude" {
			t.Fatalf("renamed authored = (%+v, %v), want source_agent=claude", renamedAuth, err)
		}
		dstAuth, err := s.GetDocument(ctx, "dst-hist/authored", 1)
		if err != nil || dstAuth.SourceAgent != "codex" {
			t.Fatalf("target authored = (%+v, %v), want source_agent=codex", dstAuth, err)
		}
	})

	t.Run("renames_user_plan_named_roadmap_instead_of_dropping", func(t *testing.T) {
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "src-plan", Name: "roadmap", DocType: "plan", Title: "Source Plan Roadmap",
			SourceAgent: "claude", Content: "# Q1 Plan\n\nSource user plan.",
		}); err != nil {
			t.Fatalf("seed src plan roadmap: %v", err)
		}
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "dst-plan", Name: "roadmap", DocType: "plan", Title: "Target Plan Roadmap",
			SourceAgent: "claude", Content: "# Q2 Plan\n\nTarget user plan.",
		}); err != nil {
			t.Fatalf("seed dst plan roadmap: %v", err)
		}

		res, err := s.MergeProject(ctx, "src-plan", "dst-plan")
		if err != nil {
			t.Fatalf("MergeProject user roadmaps: %v", err)
		}
		if res.RoadmapsDropped != 0 || res.DocumentsMoved != 1 || len(res.DocumentsRenamed) != 1 {
			t.Fatalf("user roadmap merge = %+v, want RoadmapsDropped=0 DocumentsMoved=1 Renamed=1", res)
		}
		srcSaved, err := s.GetDocument(ctx, "dst-plan/roadmap-src-plan", 1)
		if err != nil || srcSaved.ContentMD != "# Q1 Plan\n\nSource user plan." {
			t.Fatalf("renamed user roadmap = (%q, %v)", srcSaved.ContentMD, err)
		}
		dstSaved, err := s.GetDocument(ctx, "dst-plan/roadmap", 1)
		if err != nil || dstSaved.ContentMD != "# Q2 Plan\n\nTarget user plan." {
			t.Fatalf("target user roadmap = (%q, %v)", dstSaved.ContentMD, err)
		}
	})

	t.Run("drops_colliding_generated_githubsync_roadmaps_control", func(t *testing.T) {
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "src-gen", Name: "roadmap", DocType: "roadmap", Title: "Generated Source Roadmap",
			SourceAgent: "githubsync", Content: "# Generated\n\nOld roadmap.",
		}); err != nil {
			t.Fatalf("seed src generated roadmap: %v", err)
		}
		if _, err := s.SaveDocument(ctx, store.SaveDocumentInput{
			Project: "dst-gen", Name: "roadmap", DocType: "roadmap", Title: "Generated Target Roadmap",
			SourceAgent: "githubsync", Content: "# Generated\n\nTarget roadmap.",
		}); err != nil {
			t.Fatalf("seed dst generated roadmap: %v", err)
		}

		res, err := s.MergeProject(ctx, "src-gen", "dst-gen")
		if err != nil {
			t.Fatalf("MergeProject generated roadmaps: %v", err)
		}
		if res.RoadmapsDropped != 1 || res.DocumentsMoved != 0 {
			t.Fatalf("generated roadmap merge = %+v, want RoadmapsDropped=1 DocumentsMoved=0", res)
		}
	})
}
