package server

import (
	"bytes"
	"context"
	"encoding/json"
	jsonv2 "encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

type fakeUIStore struct {
	stats        store.StoreStats
	projects     []store.ProjectSummary
	aliases      map[string]string
	briefs       map[string]store.ProjectBrief
	docs         map[string]store.Document
	chunks       map[string][]store.Chunk
	links        map[string][]store.RecordLink
	notes        map[string]store.Note
	benchmarks   []store.Benchmark
	repos        map[string][]store.GitHubRepo
	ghItems      []store.GitHubItem
	jobs         []store.EnrichmentJob
	jobCounts    map[string]int64
	instructions *store.GlobalInstructions
	learnings    map[string]store.Learning
	overlaps     map[string][]store.SimilarLearningRef
	resources    map[string]store.Resource
	reviews      []store.ReviewSummary
	tutorials    []store.TutorialSummary
}

func newFakeUIStore() *fakeUIStore {
	now := time.Date(2026, 12, 14, 10, 0, 0, 0, time.UTC)
	return &fakeUIStore{
		stats: store.StoreStats{
			Documents:          2,
			Chunks:             4,
			Notes:              1,
			Learnings:          1,
			CandidateLearnings: 1,
			Resources:          1,
			Reviews:            1,
			JobsByStatus:       map[string]int64{"running": 1, "pending": 2, "failed": 0, "done": 5},
		},
		projects: []store.ProjectSummary{
			{Project: "krakozhia", Documents: 2, Notes: 1, ActiveJobs: 1, HasBrief: true, LastUpdatedAt: now},
			{Project: "rapira", Documents: 1, Notes: 0, ActiveJobs: 0, HasBrief: false, LastUpdatedAt: now},
		},
		aliases: map[string]string{
			"krak-alias": "krakozhia",
		},
		briefs: map[string]store.ProjectBrief{
			"krakozhia": {Project: "krakozhia", BriefMD: "# Brief", UpdatedAt: now},
		},
		docs: map[string]store.Document{
			"krakozhia/design": {
				ID:              "krakozhia/design",
				Project:         "krakozhia",
				Name:            "design",
				DocType:         "spec",
				Title:           "Design Spec",
				Summary:         "Core spec",
				Tags:            []string{"go"},
				CurrentRevision: 2,
				Revision:        2,
				ContentMD:       "# Design\n\nBody text",
				SourceAgent:     "opencode",
				CreatedAt:       now,
				UpdatedAt:       now,
			},
		},
		chunks: map[string][]store.Chunk{
			"krakozhia/design": {
				{ID: "krakozhia/design#0", DocumentID: "krakozhia/design", SectionIndex: 0, HeadingPath: "Design", Content: "Body text", UpdatedAt: now},
			},
		},
		links: map[string][]store.RecordLink{
			"doc:krakozhia/design": {
				{ID: 1, SourceKind: "note", SourceID: "krakozhia/ops", TargetKind: "doc", TargetID: "krakozhia/design", Relation: "related_to", Note: "ops"},
			},
		},
		notes: map[string]store.Note{
			"krakozhia/ops": {
				ID:          "krakozhia/ops",
				Project:     "krakozhia",
				NoteType:    "project",
				Name:        "ops",
				Description: "Ops note",
				Summary:     "Ops summary",
				Content:     "Run on wodka",
				UpdatedAt:   now,
			},
		},
		jobs: []store.EnrichmentJob{
			{ID: 11, JobType: "enrich_doc", TargetKind: "doc", TargetID: "krakozhia/design", Project: "krakozhia", Status: "running", Attempts: 1, UpdatedAt: now},
			{ID: 12, JobType: "refresh_brief", TargetKind: "project", TargetID: "krakozhia", Project: "krakozhia", Status: "done", Attempts: 1, UpdatedAt: now},
		},
		jobCounts: map[string]int64{"running": 1, "pending": 0, "failed": 0, "done": 1},
		instructions: &store.GlobalInstructions{
			Revision:    3,
			ContentMD:   "# Global rules",
			SourceAgent: "opencode",
			CreatedAt:   now,
		},
		learnings: map[string]store.Learning{
			"cand-1": {
				ID:        "cand-1",
				Project:   "krakozhia",
				Languages: []string{"go"},
				Category:  "style",
				Title:     "Candidate rule",
				Content:   "Use switch",
				Status:    "candidate",
				UpdatedAt: now,
			},
			"cand-2": {
				ID:        "cand-2",
				Project:   "krakozhia",
				Languages: []string{"go"},
				Category:  "style",
				Title:     "Duplicate candidate",
				Content:   "Use switch cases",
				Status:    "candidate",
				UpdatedAt: now,
			},
			"act-1": {
				ID:        "act-1",
				Project:   "",
				Languages: []string{"rust"},
				Category:  "engineering",
				Title:     "Active rule",
				Content:   "Avoid unwrap",
				Status:    "active",
				UpdatedAt: now,
			},
			"rej-1": {
				ID:        "rej-1",
				Project:   "",
				Category:  "workflow",
				Title:     "Rejected rule",
				Content:   "Old rule",
				Status:    "rejected",
				UpdatedAt: now,
			},
		},
		overlaps: map[string][]store.SimilarLearningRef{
			"cand-1": {{ID: "cand-2", Project: "krakozhia", Status: "candidate", Title: "Duplicate candidate", Distance: 0.12}},
		},
		resources: map[string]store.Resource{
			"go-doc": {
				ID:         "go-doc",
				Project:    "",
				Languages:  []string{"go"},
				Topics:     []string{"testing"},
				Title:      "Go Testing Guide",
				URL:        "https://go.dev/doc/tutorial/add-a-test",
				WhenToRead: "Before writing Go tests",
				UpdatedAt:  now,
			},
		},
		reviews: []store.ReviewSummary{
			{ID: "rev_1", Project: "krakozhia", Title: "UI overhaul", Status: "open", CurrentRevision: 1, UpdatedAt: now, AddedLines: 10, DeletedLines: 2},
		},
		tutorials: []store.TutorialSummary{
			{ID: "tut_1", Project: "krakozhia", Title: "Mini VFS", Status: "ready", UpdatedAt: now, StepCount: 3, CompletedStepCount: 1},
		},
	}
}

func (f *fakeUIStore) Stats(context.Context) (store.StoreStats, error) { return f.stats, nil }
func (f *fakeUIStore) ResolveProjectAlias(_ context.Context, project string) (string, error) {
	if c, ok := f.aliases[project]; ok {
		return c, nil
	}
	return project, nil
}
func (f *fakeUIStore) ListProjectSummaries(context.Context) ([]store.ProjectSummary, error) {
	return slices.Clone(f.projects), nil
}
func (f *fakeUIStore) ListDocuments(_ context.Context, project, docType string, _ int) ([]store.Document, error) {
	var out []store.Document
	for _, d := range f.docs {
		if project != "" && d.Project != project {
			continue
		}
		if docType != "" && d.DocType != docType {
			continue
		}
		out = append(out, d)
	}
	return out, nil
}
func (f *fakeUIStore) GetDocument(_ context.Context, id string, rev int) (store.Document, error) {
	d, ok := f.docs[id]
	if !ok {
		return store.Document{}, store.ErrNotFound
	}
	if rev > 0 {
		d.Revision = rev
	}
	return d, nil
}
func (f *fakeUIStore) ListChunks(_ context.Context, docID string) ([]store.Chunk, error) {
	return slices.Clone(f.chunks[docID]), nil
}
func (f *fakeUIStore) ListNotes(_ context.Context, project, _ string, _ int) ([]store.Note, error) {
	var out []store.Note
	for _, n := range f.notes {
		if project != "" && n.Project != project {
			continue
		}
		out = append(out, n)
	}
	return out, nil
}
func (f *fakeUIStore) GetNote(_ context.Context, id string) (store.Note, error) {
	n, ok := f.notes[id]
	if !ok {
		return store.Note{}, store.ErrNotFound
	}
	return n, nil
}
func (f *fakeUIStore) QueryBenchmarks(_ context.Context, filter store.BenchmarkFilter) ([]store.Benchmark, error) {
	var out []store.Benchmark
	for _, b := range f.benchmarks {
		if filter.Project != "" && b.Project != filter.Project {
			continue
		}
		out = append(out, b)
	}
	return out, nil
}
func (f *fakeUIStore) GetProjectBrief(_ context.Context, project string) (store.ProjectBrief, error) {
	b, ok := f.briefs[project]
	if !ok {
		return store.ProjectBrief{}, store.ErrNotFound
	}
	return b, nil
}
func (f *fakeUIStore) ListRecordLinks(_ context.Context, targetKind, targetID string) ([]store.RecordLink, error) {
	return slices.Clone(f.links[targetKind+":"+targetID]), nil
}
func (f *fakeUIStore) ListReposForProject(_ context.Context, project string) ([]store.GitHubRepo, error) {
	return slices.Clone(f.repos[project]), nil
}
func (f *fakeUIStore) ListGitHubItems(_ context.Context, filter store.GitHubItemFilter) ([]store.GitHubItem, error) {
	var out []store.GitHubItem
	for _, item := range f.ghItems {
		if filter.Project != "" && item.Project != filter.Project {
			continue
		}
		out = append(out, item)
	}
	return out, nil
}
func (f *fakeUIStore) ListEnrichmentJobs(_ context.Context, filter store.EnrichmentJobFilter) ([]store.EnrichmentJob, error) {
	var out []store.EnrichmentJob
	for _, j := range f.jobs {
		if filter.Project != "" && j.Project != filter.Project {
			continue
		}
		if filter.Status != "" && j.Status != filter.Status {
			continue
		}
		out = append(out, j)
	}
	return out, nil
}
func (f *fakeUIStore) JobStats(_ context.Context, project string) (map[string]int64, error) {
	out := map[string]int64{"running": 0, "pending": 0, "failed": 0, "done": 0}
	for _, j := range f.jobs {
		if project != "" && j.Project != project {
			continue
		}
		out[j.Status]++
	}
	return out, nil
}
func (f *fakeUIStore) GetGlobalInstructions(_ context.Context, rev int) (store.GlobalInstructions, error) {
	if f.instructions == nil || (rev > 0 && rev != f.instructions.Revision) {
		return store.GlobalInstructions{}, store.ErrNotFound
	}
	return *f.instructions, nil
}
func (f *fakeUIStore) ListLearnings(_ context.Context, filter store.LearningFilter) ([]store.Learning, error) {
	var out []store.Learning
	for _, l := range f.learnings {
		if filter.Status != "" && l.Status != filter.Status {
			continue
		}
		if filter.GeneralOnly && l.Project != "" {
			continue
		}
		if filter.Project != "" && l.Project != filter.Project {
			continue
		}
		if filter.LanguageAgnosticOnly && len(l.Languages) > 0 {
			continue
		}
		if len(filter.Languages) > 0 && !slices.Contains(l.Languages, filter.Languages[0]) {
			continue
		}
		if filter.Query != "" && !strings.Contains(strings.ToLower(l.Title+" "+l.Content), strings.ToLower(filter.Query)) {
			continue
		}
		out = append(out, l)
	}
	return out, nil
}
func (f *fakeUIStore) GetLearning(_ context.Context, id string) (store.Learning, error) {
	l, ok := f.learnings[id]
	if !ok {
		return store.Learning{}, store.ErrNotFound
	}
	return l, nil
}
func (f *fakeUIStore) UpdateLearningStatus(_ context.Context, id string, status store.LearningStatus) (store.Learning, error) {
	l, ok := f.learnings[id]
	if !ok {
		return store.Learning{}, store.ErrNotFound
	}
	l.Status = status
	f.learnings[id] = l
	return l, nil
}
func (f *fakeUIStore) UpdateLearningProject(_ context.Context, id, project string) (store.Learning, error) {
	l, ok := f.learnings[id]
	if !ok {
		return store.Learning{}, store.ErrNotFound
	}
	l.Project = project
	f.learnings[id] = l
	return l, nil
}
func (f *fakeUIStore) UpdateLearningLanguages(_ context.Context, id string, languages []string) (store.Learning, error) {
	l, ok := f.learnings[id]
	if !ok {
		return store.Learning{}, store.ErrNotFound
	}
	l.Languages = slices.Clone(languages)
	f.learnings[id] = l
	return l, nil
}
func (f *fakeUIStore) ListLearningLanguages(context.Context) ([]string, error) {
	return []string{"go", "rust"}, nil
}
func (f *fakeUIStore) FindSimilarLearningsBatch(_ context.Context, ids []string, _ float64, perIDLimit int, targetStatuses ...store.LearningStatus) (map[string][]store.SimilarLearningRef, error) {
	if perIDLimit <= 0 {
		perIDLimit = 2
	}
	out := map[string][]store.SimilarLearningRef{}
	for _, id := range ids {
		refs, ok := f.overlaps[id]
		if !ok {
			continue
		}
		var matched []store.SimilarLearningRef
		for _, ref := range refs {
			if len(targetStatuses) > 0 && !slices.Contains(targetStatuses, ref.Status) {
				continue
			}
			matched = append(matched, ref)
			if len(matched) == perIDLimit {
				break
			}
		}
		if len(matched) > 0 {
			out[id] = matched
		}
	}
	return out, nil
}
func (f *fakeUIStore) ConsolidateLearnings(_ context.Context, in *store.ConsolidateLearningsInput) (store.ConsolidateLearningsResult, error) {
	sourceIDs, err := store.NormalizeMergeSourceIDs(in.SourceIDs)
	if err != nil {
		return store.ConsolidateLearningsResult{}, err
	}
	targetID := strings.TrimSpace(in.Target.ID)
	for _, srcID := range sourceIDs {
		src, ok := f.learnings[srcID]
		if !ok {
			return store.ConsolidateLearningsResult{}, store.ErrNotFound
		}
		if src.Status != store.LearningStatusCandidate && src.Status != store.LearningStatusActive {
			return store.ConsolidateLearningsResult{}, store.ErrConflict
		}
	}
	if !slices.Contains(sourceIDs, targetID) {
		if _, exists := f.learnings[targetID]; exists {
			return store.ConsolidateLearningsResult{}, store.ErrConflict
		}
	}
	project, err := store.NormalizeLearningProject(in.Target.Project)
	if err != nil {
		return store.ConsolidateLearningsResult{}, err
	}
	langs, err := store.NormalizeLearningLanguages(in.Target.Languages)
	if err != nil {
		return store.ConsolidateLearningsResult{}, err
	}
	saved := store.Learning{
		ID:          targetID,
		Project:     project,
		Languages:   langs,
		Category:    strings.ToLower(strings.TrimSpace(in.Target.Category)),
		Title:       strings.TrimSpace(in.Target.Title),
		Content:     strings.TrimSpace(in.Target.Content),
		Status:      in.Target.Status.TrimSpace(),
		SourceAgent: in.Target.SourceAgent,
	}
	f.learnings[targetID] = saved
	var deletedIDs []string
	for _, srcID := range sourceIDs {
		if srcID == targetID {
			continue
		}
		delete(f.learnings, srcID)
		deletedIDs = append(deletedIDs, srcID)
	}
	return store.ConsolidateLearningsResult{Learning: saved, DeletedIDs: deletedIDs}, nil
}
func (f *fakeUIStore) ListResources(_ context.Context, filter *store.ResourceFilter) ([]store.Resource, error) {
	var out []store.Resource
	for _, r := range f.resources {
		if filter != nil {
			if filter.GeneralOnly && r.Project != "" {
				continue
			}
			if filter.Project != "" && r.Project != filter.Project {
				continue
			}
			if len(filter.Topics) > 0 && !slices.Contains(r.Topics, filter.Topics[0]) {
				continue
			}
		}
		out = append(out, r)
	}
	return out, nil
}
func (f *fakeUIStore) GetResource(_ context.Context, id string) (store.Resource, error) {
	r, ok := f.resources[id]
	if !ok {
		return store.Resource{}, store.ErrNotFound
	}
	return r, nil
}
func (f *fakeUIStore) SaveResource(_ context.Context, in *store.SaveResourceInput) (store.Resource, error) {
	r := store.Resource{
		ID:         in.ID,
		Project:    in.Project,
		Languages:  slices.Clone(in.Languages),
		Topics:     slices.Clone(in.Topics),
		Title:      in.Title,
		URL:        in.URL,
		WhenToRead: in.WhenToRead,
		Notes:      in.Notes,
	}
	f.resources[r.ID] = r
	return r, nil
}
func (f *fakeUIStore) DeleteResource(_ context.Context, id string) error {
	if _, ok := f.resources[id]; !ok {
		return store.ErrNotFound
	}
	delete(f.resources, id)
	return nil
}
func (f *fakeUIStore) ListResourceLanguages(context.Context) ([]string, error) {
	return []string{"go"}, nil
}
func (f *fakeUIStore) ListResourceTopics(context.Context) ([]string, error) {
	return []string{"testing"}, nil
}
func (f *fakeUIStore) ListReviews(_ context.Context, filter *store.ReviewFilter) ([]store.ReviewSummary, error) {
	var out []store.ReviewSummary
	for _, r := range f.reviews {
		if filter != nil && filter.Project != "" && r.Project != filter.Project {
			continue
		}
		out = append(out, r)
	}
	return out, nil
}
func (f *fakeUIStore) ListTutorials(_ context.Context, filter *store.TutorialFilter) ([]store.TutorialSummary, error) {
	var out []store.TutorialSummary
	for _, t := range f.tutorials {
		if filter != nil && filter.Project != "" && t.Project != filter.Project {
			continue
		}
		out = append(out, t)
	}
	return out, nil
}

func TestUIAPIGetEndpoints(t *testing.T) {
	t.Parallel()

	tests := []struct {
		name         string
		target       string
		wantStatus   int
		wantContains []string
	}{
		{
			name:         "projects list filters by query",
			target:       "/ui/api/projects?q=krak",
			wantStatus:   http.StatusOK,
			wantContains: []string{`"total_projects":2`, `"project":"krakozhia"`, `"active_jobs":3`},
		},
		{
			name:         "project detail resolves alias to canonical project",
			target:       "/ui/api/projects/krak-alias",
			wantStatus:   http.StatusOK,
			wantContains: []string{`"project":"krakozhia"`, `"requested_project":"krak-alias"`, `"Design Spec"`, `"Mini VFS"`},
		},
		{
			name:       "unknown project returns 404",
			target:     "/ui/api/projects/does-not-exist",
			wantStatus: http.StatusNotFound,
		},
		{
			name:         "document returns content chunks and links",
			target:       "/ui/api/document?id=krakozhia/design",
			wantStatus:   http.StatusOK,
			wantContains: []string{`"title":"Design Spec"`, `"heading_path":"Design"`, `"source_id":"krakozhia/ops"`},
		},
		{
			name:       "document requires id",
			target:     "/ui/api/document",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:         "note returns content",
			target:       "/ui/api/note?id=krakozhia/ops",
			wantStatus:   http.StatusOK,
			wantContains: []string{`"name":"ops"`, `"Run on wodka"`},
		},
		{
			name:         "jobs filters by status",
			target:       "/ui/api/jobs?status=running",
			wantStatus:   http.StatusOK,
			wantContains: []string{`"status":"running"`, `"job_type":"enrich_doc"`},
		},
		{
			name:         "instructions returns latest revision",
			target:       "/ui/api/instructions",
			wantStatus:   http.StatusOK,
			wantContains: []string{`"revision":3`, `"# Global rules"`},
		},
		{
			name:       "instructions missing explicit revision returns 404",
			target:     "/ui/api/instructions?revision=99",
			wantStatus: http.StatusNotFound,
		},
		{
			name:         "learnings candidate filter includes overlaps",
			target:       "/ui/api/learnings?status=candidate&language=go",
			wantStatus:   http.StatusOK,
			wantContains: []string{`"id":"cand-1"`, `"cand-2"`, `"distance":0.12`},
		},
		{
			name:       "learnings invalid language returns 400",
			target:     "/ui/api/learnings?language=bad/lang",
			wantStatus: http.StatusBadRequest,
		},
		{
			name:         "resources filters by topic",
			target:       "/ui/api/resources?topic=testing",
			wantStatus:   http.StatusOK,
			wantContains: []string{`"id":"go-doc"`, `"Go Testing Guide"`},
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			api := newUIAPI(newFakeUIStore(), nil)
			req := httptest.NewRequest(http.MethodGet, tc.target, http.NoBody)
			rec := httptest.NewRecorder()
			api.ServeHTTP(rec, req)

			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			body := rec.Body.String()
			for _, sub := range tc.wantContains {
				if !strings.Contains(body, sub) {
					t.Fatalf("body = %s, want substring %q", body, sub)
				}
			}
		})
	}
}

func TestUIAPILearningsOverlapsByStatus(t *testing.T) {
	t.Parallel()

	newStore := func() *fakeUIStore {
		fs := newFakeUIStore()
		fs.overlaps = map[string][]store.SimilarLearningRef{
			"act-1": {
				{ID: "rej-1", Status: "rejected", Title: "Rejected rule", Distance: 0.08},
				{ID: "arch-1", Status: "archived", Title: "Archived rule", Distance: 0.10},
				{ID: "prom-1", Status: "promoted", Title: "Promoted rule", Distance: 0.11},
				{ID: "act-2", Status: "active", Title: "Active peer", Distance: 0.15},
				{ID: "cand-1", Status: "candidate", Title: "Candidate rule", Distance: 0.20},
			},
			"cand-1": {
				{ID: "rej-1", Status: "rejected", Title: "Rejected rule", Distance: 0.09},
				{ID: "cand-2", Status: "candidate", Title: "Duplicate candidate", Distance: 0.12},
			},
			"rej-1": {
				{ID: "act-1", Status: "active", Title: "Active rule", Distance: 0.08},
			},
		}
		return fs
	}

	tests := []struct {
		name         string
		target       string
		wantStatus   string
		wantOverlaps map[string][]string
	}{
		{
			name:       "active tab filters active card neighbors to active and candidate",
			target:     "/ui/api/learnings?status=active",
			wantStatus: "active",
			wantOverlaps: map[string][]string{
				"act-1": {"act-2", "cand-1"},
			},
		},
		{
			name:       "default status returns active card overlaps",
			target:     "/ui/api/learnings",
			wantStatus: "active",
			wantOverlaps: map[string][]string{
				"act-1": {"act-2", "cand-1"},
			},
		},
		{
			name:       "candidate tab keeps rejected neighbors as warnings",
			target:     "/ui/api/learnings?status=candidate",
			wantStatus: "candidate",
			wantOverlaps: map[string][]string{
				"cand-1": {"rej-1", "cand-2"},
			},
		},
		{
			name:       "all tab merges filtered active overlaps with unfiltered candidate overlaps",
			target:     "/ui/api/learnings?status=all",
			wantStatus: "all",
			wantOverlaps: map[string][]string{
				"act-1":  {"act-2", "cand-1"},
				"cand-1": {"rej-1", "cand-2"},
			},
		},
		{
			name:         "rejected tab does not query overlaps",
			target:       "/ui/api/learnings?status=rejected",
			wantStatus:   "rejected",
			wantOverlaps: map[string][]string{},
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			api := newUIAPI(newStore(), nil)
			req := httptest.NewRequest(http.MethodGet, tc.target, http.NoBody)
			rec := httptest.NewRecorder()
			api.ServeHTTP(rec, req)

			if rec.Code != http.StatusOK {
				t.Fatalf("status = %d, want %d (body=%s)", rec.Code, http.StatusOK, rec.Body.String())
			}
			var payload uiLearningsResponse
			if err := jsonv2.Unmarshal(rec.Body.Bytes(), &payload); err != nil {
				t.Fatalf("unmarshal response: %v", err)
			}
			if payload.Status != tc.wantStatus {
				t.Fatalf("status field = %q, want %q", payload.Status, tc.wantStatus)
			}
			if payload.Projects == nil || payload.Languages == nil || payload.Learnings == nil || payload.Overlaps == nil {
				t.Fatalf("nil collection field in uiLearningsResponse: %+v", payload)
			}
			if len(payload.Overlaps) != len(tc.wantOverlaps) {
				t.Fatalf("overlaps keys = %v, want %v", payload.Overlaps, tc.wantOverlaps)
			}
			for srcID, wantIDs := range tc.wantOverlaps {
				refs := payload.Overlaps[srcID]
				gotIDs := make([]string, 0, len(refs))
				for _, ref := range refs {
					gotIDs = append(gotIDs, ref.ID)
				}
				if !slices.Equal(gotIDs, wantIDs) {
					t.Fatalf("overlaps[%q] = %v, want %v", srcID, gotIDs, wantIDs)
				}
			}
		})
	}
}

func TestUIAPIMutationsAndValidation(t *testing.T) {
	t.Parallel()

	tests := []struct {
		name       string
		method     string
		target     string
		body       any
		origin     string
		wantStatus int
	}{
		{
			name:       "approve candidate learning succeeds",
			method:     http.MethodPost,
			target:     "/ui/api/learnings/status",
			body:       map[string]any{"id": "cand-1", "status": "active"},
			wantStatus: http.StatusOK,
		},
		{
			name:       "archive active learning succeeds",
			method:     http.MethodPost,
			target:     "/ui/api/learnings/status",
			body:       map[string]any{"id": "act-1", "status": "archived"},
			wantStatus: http.StatusOK,
		},
		{
			name:       "invalid learning status transition returns 409",
			method:     http.MethodPost,
			target:     "/ui/api/learnings/status",
			body:       map[string]any{"id": "rej-1", "status": "active"},
			wantStatus: http.StatusConflict,
		},
		{
			name:       "assign project to rejected learning returns 409",
			method:     http.MethodPost,
			target:     "/ui/api/learnings/project",
			body:       map[string]any{"id": "rej-1", "project": "krakozhia"},
			wantStatus: http.StatusConflict,
		},
		{
			name:       "update learning languages succeeds",
			method:     http.MethodPost,
			target:     "/ui/api/learnings/languages",
			body:       map[string]any{"id": "act-1", "languages": []string{"go", "rust"}},
			wantStatus: http.StatusOK,
		},
		{
			name:   "create resource auto-generates slug id",
			method: http.MethodPost,
			target: "/ui/api/resources",
			body: map[string]any{
				"title":        "Rust Nomicon",
				"url":          "https://doc.rust-lang.org/nomicon/",
				"when_to_read": "Before writing unsafe Rust",
				"languages":    []string{"rust"},
				"topics":       []string{"unsafe"},
			},
			wantStatus: http.StatusOK,
		},
		{
			name:   "resource containing secret returns 422",
			method: http.MethodPost,
			target: "/ui/api/resources",
			body: map[string]any{
				"title":        "Leaked token",
				"url":          "https://example.com/docs",
				"when_to_read": "Never",
				"notes":        "ghp_" + "1234567890abcdefghijklmnopqrstuvwxyz",
			},
			wantStatus: http.StatusUnprocessableEntity,
		},
		{
			name:       "delete existing resource returns 200",
			method:     http.MethodDelete,
			target:     "/ui/api/resources/go-doc",
			wantStatus: http.StatusOK,
		},
		{
			name:       "delete missing resource returns 404",
			method:     http.MethodDelete,
			target:     "/ui/api/resources/missing",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "cross-origin post is rejected",
			method:     http.MethodPost,
			target:     "/ui/api/learnings/status",
			body:       map[string]any{"id": "cand-1", "status": "active"},
			origin:     "https://evil.example",
			wantStatus: http.StatusForbidden,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			api := newUIAPI(newFakeUIStore(), nil)
			var bodyReader *bytes.Reader
			if tc.body != nil {
				raw, err := json.Marshal(tc.body)
				if err != nil {
					t.Fatalf("marshal body: %v", err)
				}
				bodyReader = bytes.NewReader(raw)
			} else {
				bodyReader = bytes.NewReader(nil)
			}
			req := httptest.NewRequest(tc.method, tc.target, bodyReader)
			req.Host = "krakozhia.local"
			if tc.body != nil {
				req.Header.Set("Content-Type", "application/json")
			}
			if tc.origin != "" {
				req.Header.Set("Origin", tc.origin)
				req.Header.Set("Sec-Fetch-Site", "cross-site")
			}
			rec := httptest.NewRecorder()
			api.ServeHTTP(rec, req)

			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
		})
	}
}
