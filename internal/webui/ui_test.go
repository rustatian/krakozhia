package webui_test

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/webui"
)

type fakeReader struct{}

func (fakeReader) Stats(context.Context) (store.StoreStats, error) {
	return store.StoreStats{
		Documents:    1,
		Chunks:       1,
		Notes:        1,
		Benchmarks:   1,
		GitHubRepos:  2,
		GitHubItems:  3,
		Learnings:    1,
		JobsByStatus: map[string]int64{"done": 2},
	}, nil
}

func (fakeReader) GetGlobalInstructions(_ context.Context, revision int) (store.GlobalInstructions, error) {
	if revision > 0 && revision != 2 {
		return store.GlobalInstructions{}, store.ErrNotFound
	}
	return store.GlobalInstructions{
		Revision:    2,
		ContentMD:   "## Global Rules\n<script>inst()</script>\n",
		ContentHash: "abc123",
		SourceAgent: "antigravity",
		CreatedAt:   time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
	}, nil
}

func (fakeReader) ListLearnings(_ context.Context, filter store.LearningFilter) ([]store.Learning, error) {
	rows := []store.Learning{
		{
			ID:        "prefer-proven-answers",
			Category:  "discussion",
			Title:     "Prefer proven answers <script>learn()</script>",
			Content:   "Verify claims before answering.",
			Evidence:  "Direct user feedback",
			Status:    "active",
			UpdatedAt: time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
		},
		{
			ID:        "old-promoted",
			Category:  "workflow",
			Title:     "Old promoted item",
			Content:   "Moved to global instructions.",
			Status:    "promoted",
			UpdatedAt: time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
		},
		{
			ID:        "pending-candidate",
			Category:  "workflow",
			Title:     "Pending candidate item",
			Content:   "Awaiting review.",
			Status:    "candidate",
			UpdatedAt: time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
		},
		{
			ID:        "dismissed-rejected",
			Category:  "style",
			Title:     "Dismissed rejected item",
			Content:   "Not a durable rule.",
			Status:    "rejected",
			UpdatedAt: time.Date(2026, 11, 27, 0, 0, 0, 0, time.UTC),
		},
	}
	var out []store.Learning
	for _, r := range rows {
		if filter.Status != "" && r.Status != filter.Status {
			continue
		}
		if filter.Category != "" && r.Category != strings.ToLower(filter.Category) {
			continue
		}
		out = append(out, r)
	}
	return out, nil
}

func (fakeReader) ListProjects(context.Context) ([]string, error) {
	return []string{"alpha", "beta"}, nil
}

func (fakeReader) ListDocuments(_ context.Context, project, docType string, _ int) ([]store.Document, error) {
	if docType == "roadmap" {
		return []store.Document{{
			ID:              "rapira-rs/org-roadmap",
			Project:         "rapira-rs",
			Name:            "org-roadmap",
			DocType:         "roadmap",
			Title:           "rapira-rs Organization Roadmap",
			Summary:         "Unified broker and stream transport plans",
			CurrentRevision: 1,
			Revision:        1,
			UpdatedAt:       time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
		}}, nil
	}
	if project == "beta" {
		return []store.Document{{
			ID:              "beta/chat-claude-1234",
			Project:         "beta",
			Name:            "chat-claude-1234",
			DocType:         "chat",
			Title:           "Beta Session",
			Summary:         "Discussed architecture",
			CurrentRevision: 1,
			Revision:        1,
			UpdatedAt:       time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
		}}, nil
	}
	if project != "" && project != "alpha" {
		return nil, nil
	}
	return []store.Document{{
		ID:              "alpha/spec",
		Project:         "alpha",
		Name:            "spec",
		DocType:         "spec",
		Title:           "Alpha <script>alert(1)</script>",
		Summary:         "Doc summary",
		Tags:            []string{"design"},
		CurrentRevision: 1,
		Revision:        1,
		UpdatedAt:       time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
	}}, nil
}

func (fakeReader) GetDocument(_ context.Context, id string, _ int) (store.Document, error) {
	if id != "alpha/spec" {
		return store.Document{}, store.ErrNotFound
	}
	return store.Document{
		ID:              "alpha/spec",
		Project:         "alpha",
		Name:            "spec",
		DocType:         "spec",
		Title:           "Alpha <script>alert(1)</script>",
		Summary:         "Doc summary",
		Tags:            []string{"design"},
		CurrentRevision: 1,
		Revision:        1,
		ContentMD:       "# Heading\n<script>xss()</script>\n",
		UpdatedAt:       time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
	}, nil
}

func (fakeReader) ListChunks(context.Context, string) ([]store.Chunk, error) {
	return []store.Chunk{{
		ID:            "alpha/spec#0",
		DocumentID:    "alpha/spec",
		SectionIndex:  0,
		HeadingPath:   "Heading",
		Content:       "Chunk body",
		ContextPrefix: "Context prefix",
	}}, nil
}

func (fakeReader) ListNotes(_ context.Context, project, _ string, _ int) ([]store.Note, error) {
	if project != "" && project != "alpha" {
		return nil, nil
	}
	return []store.Note{{
		ID:          "alpha/mem",
		Project:     "alpha",
		NoteType:    "reference",
		Name:        "mem",
		Description: "Note desc",
		Summary:     "Note sum",
		Tags:        []string{"ops"},
		Content:     "Note content <img src=x onerror=alert(1)>",
		UpdatedAt:   time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
	}}, nil
}

func (fakeReader) GetNote(_ context.Context, id string) (store.Note, error) {
	if id != "alpha/mem" {
		return store.Note{}, store.ErrNotFound
	}
	return store.Note{
		ID:        "alpha/mem",
		Project:   "alpha",
		NoteType:  "reference",
		Name:      "mem",
		Summary:   "Note sum",
		Tags:      []string{"ops"},
		Content:   "Note content <img src=x onerror=alert(1)>",
		UpdatedAt: time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
	}, nil
}

func (fakeReader) QueryBenchmarks(_ context.Context, filter store.BenchmarkFilter) ([]store.Benchmark, error) {
	if filter.Project == "beta" {
		return nil, nil
	}
	d := -12.5
	return []store.Benchmark{{
		ID:          1,
		Project:     "alpha",
		Suite:       "recall",
		Metric:      "p95_ms",
		Value:       42.5,
		Unit:        "ms",
		DeltaPct:    &d,
		Status:      "kept",
		GitCommit:   "abc1234",
		Branch:      "main",
		Environment: "wodka",
		Notes:       "good",
		RecordedAt:  time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
	}}, nil
}

func (fakeReader) GetProjectBrief(_ context.Context, project string) (store.ProjectBrief, error) {
	if project != "alpha" {
		return store.ProjectBrief{}, store.ErrNotFound
	}
	return store.ProjectBrief{
		Project:   "alpha",
		BriefMD:   "# Alpha\nBrief text",
		UpdatedAt: time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
	}, nil
}

func (fakeReader) ListRecordLinks(context.Context, string, string) ([]store.RecordLink, error) {
	return []store.RecordLink{{
		SourceKind: "doc",
		SourceID:   "alpha/new",
		TargetKind: "doc",
		TargetID:   "alpha/spec",
		Relation:   "possible_supersedes",
		Note:       "newer design",
	}}, nil
}

func (fakeReader) ListReposForProject(_ context.Context, project string) ([]store.GitHubRepo, error) {
	if project != "alpha" {
		return nil, nil
	}
	return []store.GitHubRepo{{
		FullName:    "rapira-rs/rapira",
		Owner:       "rapira-rs",
		Name:        "rapira",
		Project:     "alpha",
		Description: "Rust PHP server",
	}}, nil
}

func (fakeReader) ListGitHubItems(_ context.Context, filter store.GitHubItemFilter) ([]store.GitHubItem, error) {
	if filter.Project != "alpha" {
		return nil, nil
	}
	return []store.GitHubItem{{
		ID:                 "rapira-rs/rapira#issue:37",
		RepoFullName:       "rapira-rs/rapira",
		Owner:              "rapira-rs",
		Project:            "alpha",
		Kind:               "issue",
		Number:             37,
		State:              "open",
		Title:              "Unified broker interface",
		MilestoneTitle:     "v1.0",
		SubIssuesTotal:     8,
		SubIssuesCompleted: 5,
		URL:                "https://github.com/rapira-rs/rapira/issues/37",
		GitHubUpdatedAt:    time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
	}}, nil
}

func (fakeReader) ListEnrichmentJobs(_ context.Context, status string, _ int) ([]store.EnrichmentJob, error) {
	ts := time.Date(2026, 11, 28, 12, 30, 0, 0, time.UTC)
	jobs := []store.EnrichmentJob{
		{ID: 42, JobType: "refresh_brief", TargetKind: "project", TargetID: "alpha", Status: "running", Attempts: 1, CreatedAt: ts, UpdatedAt: ts},
		{ID: 41, JobType: "enrich_doc", TargetKind: "doc", TargetID: "alpha/spec", Status: "failed", Attempts: 5, LastError: "err <script>bad()</script>", CreatedAt: ts, UpdatedAt: ts},
	}
	if status == "" {
		return jobs, nil
	}
	var out []store.EnrichmentJob
	for _, j := range jobs {
		if j.Status == status {
			out = append(out, j)
		}
	}
	return out, nil
}

func TestWebUIRoutesAndReadOnlyEnforcement(t *testing.T) {
	t.Parallel()

	ui := webui.New(fakeReader{}, func(_ context.Context, p webui.SearchParams) ([]store.SearchHit, bool, error) {
		return []store.SearchHit{
			{
				Kind:       "doc",
				ID:         "alpha/spec#0",
				DocumentID: "alpha/spec",
				Project:    "alpha",
				Type:       "spec",
				Title:      "Alpha Search Hit",
				Snippet:    "Matched snippet for " + p.Query,
			},
			{
				Kind:        "github",
				ID:          "rapira-rs/rapira#issue:37",
				Project:     "alpha",
				Type:        "issue",
				Title:       "Unified broker interface",
				HeadingPath: "rapira-rs/rapira#37 [open]",
				URL:         "https://github.com/rapira-rs/rapira/issues/37",
				Snippet:     "Broker and stream architecture",
			},
		}, false, nil
	})

	cases := []struct {
		name           string
		method         string
		target         string
		wantStatus     int
		wantContains   []string
		wantNotContain []string
	}{
		{
			name:       "home page lists projects docs notes and omits benchmarks",
			method:     http.MethodGet,
			target:     "/",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"krakozhia",
				`class="projects"`,
				`href="/roadmaps"`,
				`href="/documents"`,
				`href="/notes"`,
				`href="/instructions"`,
				`href="/learnings"`,
				`href="/jobs"`,
				`href="/document?id=alpha%2fspec"`,
				`href="/note?id=alpha%2fmem"`,
				"alpha/spec",
				"alpha/mem",
				"3</strong> GitHub items",
				"&lt;script&gt;alert(1)&lt;/script&gt;",
			},
			wantNotContain: []string{
				"<script>alert(1)</script>",
				"Recent Benchmarks",
				`href="/benchmarks"`,
			},
		},
		{
			name:       "roadmaps page lists org and project roadmaps",
			method:     http.MethodGet,
			target:     "/roadmaps",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"rapira-rs/org-roadmap",
				"Unified broker and stream transport plans",
			},
		},
		{
			name:       "documents browse page renders documents",
			method:     http.MethodGet,
			target:     "/documents?project=beta",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"beta/chat-claude-1234",
				"Beta Session",
			},
		},
		{
			name:       "notes browse page renders notes",
			method:     http.MethodGet,
			target:     "/notes?project=alpha",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"alpha/mem",
				"Note sum",
			},
		},
		{
			name:       "search page renders results",
			method:     http.MethodGet,
			target:     "/search?q=pgvector",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Alpha Search Hit",
				"Matched snippet for pgvector",
				"https://github.com/rapira-rs/rapira/issues/37",
			},
		},
		{
			name:       "project page renders brief linked repos open tickets docs notes and benchmarks",
			method:     http.MethodGet,
			target:     "/projects/alpha",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Brief text",
				"Linked GitHub Repositories",
				"rapira-rs/rapira",
				"Unified broker interface",
				"5/8",
				"alpha/mem",
				"Latest Benchmarks",
				"42.5",
			},
		},
		{
			name:       "project page hides benchmarks section when none recorded",
			method:     http.MethodGet,
			target:     "/projects/beta",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Beta Session",
			},
			wantNotContain: []string{
				"Latest Benchmarks",
			},
		},
		{
			name:       "document page renders escaped markdown chunks and links",
			method:     http.MethodGet,
			target:     "/document?id=alpha/spec",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Context prefix",
				"possible_supersedes",
				"&lt;script&gt;xss()&lt;/script&gt;",
			},
			wantNotContain: []string{
				"<script>xss()</script>",
			},
		},
		{
			name:       "note page escapes HTML in content",
			method:     http.MethodGet,
			target:     "/note?id=alpha/mem",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Note sum",
				"&lt;img src=x onerror=alert(1)&gt;",
			},
			wantNotContain: []string{
				"<img src=x onerror=alert(1)>",
			},
		},
		{
			name:       "jobs page renders live queue with escaped errors and target links",
			method:     http.MethodGet,
			target:     "/jobs",
			wantStatus: http.StatusOK,
			wantContains: []string{
				`id="jobs-live"`,
				"refresh_brief",
				`href="/projects/alpha"`,
				`href="/document?id=alpha%2fspec"`,
				"err &lt;script&gt;bad()&lt;/script&gt;",
			},
			wantNotContain: []string{
				"<script>bad()</script>",
				"%252",
			},
		},
		{
			name:       "jobs page filters by status",
			method:     http.MethodGet,
			target:     "/jobs?status=running",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"refresh_brief",
			},
			wantNotContain: []string{
				"enrich_doc",
			},
		},
		{
			name:       "instructions page renders revision and escaped markdown",
			method:     http.MethodGet,
			target:     "/instructions",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Global Instructions",
				"Revision: 2",
				"&lt;script&gt;inst()&lt;/script&gt;",
			},
			wantNotContain: []string{
				"<script>inst()</script>",
			},
		},
		{
			name:       "instructions missing explicit revision returns 404",
			method:     http.MethodGet,
			target:     "/instructions?revision=99",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "learnings page defaults to active and escapes HTML",
			method:     http.MethodGet,
			target:     "/learnings",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"prefer-proven-answers",
				"Prefer proven answers &lt;script&gt;learn()&lt;/script&gt;",
			},
			wantNotContain: []string{
				"<script>learn()</script>",
				"old-promoted",
				"pending-candidate",
				"dismissed-rejected",
			},
		},
		{
			name:       "learnings page renders candidate filter tab and rows",
			method:     http.MethodGet,
			target:     "/learnings?status=candidate",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"pending-candidate",
				`href="/learnings?status=candidate"`,
				`href="/learnings?status=rejected"`,
			},
			wantNotContain: []string{
				"prefer-proven-answers",
				"dismissed-rejected",
			},
		},
		{
			name:       "learnings page renders rejected filter rows",
			method:     http.MethodGet,
			target:     "/learnings?status=rejected",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"dismissed-rejected",
			},
			wantNotContain: []string{
				"prefer-proven-answers",
				"pending-candidate",
			},
		},
		{
			name:       "learnings page filters by category without double-escaping query link",
			method:     http.MethodGet,
			target:     "/learnings?status=all&category=discussion",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"prefer-proven-answers",
				`href="/learnings?status=active&amp;category=discussion"`,
			},
			wantNotContain: []string{
				"old-promoted",
				"%25",
			},
		},
		{
			name:       "learnings page shows all statuses when status=all",
			method:     http.MethodGet,
			target:     "/learnings?status=all",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"prefer-proven-answers",
				"old-promoted",
			},
		},
		{
			name:       "benchmarks page renders comparison table",
			method:     http.MethodGet,
			target:     "/benchmarks?project=alpha",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"p95_ms",
				"-12.50%",
			},
		},
		{
			name:       "unknown route returns 404",
			method:     http.MethodGet,
			target:     "/unknown/path",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "POST rejected with 405",
			method:     http.MethodPost,
			target:     "/",
			wantStatus: http.StatusMethodNotAllowed,
		},
		{
			name:       "DELETE rejected with 405",
			method:     http.MethodDelete,
			target:     "/document?id=alpha/spec",
			wantStatus: http.StatusMethodNotAllowed,
		},
		{
			name:       "POST instructions rejected with 405",
			method:     http.MethodPost,
			target:     "/instructions",
			wantStatus: http.StatusMethodNotAllowed,
		},
		{
			name:       "POST learnings rejected with 405",
			method:     http.MethodPost,
			target:     "/learnings",
			wantStatus: http.StatusMethodNotAllowed,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(tc.method, tc.target, nil)
			rec := httptest.NewRecorder()
			ui.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("%s %s status = %d, want %d (body=%s)", tc.method, tc.target, rec.Code, tc.wantStatus, rec.Body.String())
			}
			body := rec.Body.String()
			for _, w := range tc.wantContains {
				if !strings.Contains(body, w) {
					t.Fatalf("%s %s missing %q", tc.method, tc.target, w)
				}
			}
			for _, nw := range tc.wantNotContain {
				if strings.Contains(body, nw) {
					t.Fatalf("%s %s unexpectedly contained %q", tc.method, tc.target, nw)
				}
			}
		})
	}
}
