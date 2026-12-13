package webui_test

import (
	"cmp"
	"context"
	"maps"
	"net/http"
	"net/http/httptest"
	"net/url"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/webui"
)

type fakeStore struct {
	mu               sync.RWMutex
	learnings        []store.Learning
	learningOverlaps map[string][]store.SimilarLearningRef
	resources        []store.Resource
	reviews          []store.ReviewSummary
	tutorials        []store.TutorialSummary
	lastResEmbedLen  int
}

func newFakeStore() *fakeStore {
	return &fakeStore{
		reviews: []store.ReviewSummary{
			{
				Review: store.Review{
					ID:              "rev_alpha1",
					Project:         "alpha",
					Title:           "Add interactive review UI",
					Branch:          "feat/review-ui",
					BaseRef:         "main",
					Status:          store.ReviewStatusOpen,
					CurrentRevision: 2,
					UpdatedAt:       time.Date(2026, 12, 6, 10, 0, 0, 0, time.UTC),
				},
				FileCount:            4,
				AddedLines:           120,
				DeletedLines:         15,
				OpenCommentCount:     1,
				LatestRevisionStatus: store.RevisionStatusReady,
			},
		},
		tutorials: []store.TutorialSummary{
			{
				Tutorial: store.Tutorial{
					ID:        "tut_alpha1",
					ReviewID:  new("rev_alpha1"),
					Project:   "alpha",
					Title:     "Learn: Add interactive review UI",
					Status:    store.TutorialStatusReady,
					UpdatedAt: time.Date(2026, 12, 11, 10, 0, 0, 0, time.UTC),
				},
				StepCount:          4,
				CompletedStepCount: 2,
				OpenCommentCount:   1,
			},
		},
		learnings: []store.Learning{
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
				Project:   "alpha",
				Category:  "workflow",
				Title:     "Old promoted item",
				Content:   "Moved to global instructions.",
				Status:    "promoted",
				UpdatedAt: time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
			},
			{
				ID:        "pending-candidate",
				Project:   "alpha",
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
		},
		resources: []store.Resource{
			{
				ID:         "rust-perf-book-benchmarking",
				Languages:  []string{"rust"},
				Topics:     []string{"benchmarking", "performance"},
				Title:      "The Rust Performance Book <script>res()</script>",
				URL:        "https://nnethercote.github.io/perf-book/benchmarking.html",
				WhenToRead: "Read before writing or interpreting Rust benchmarks.",
				Notes:      "Check instruction counts.",
				UpdatedAt:  time.Date(2026, 12, 5, 0, 0, 0, 0, time.UTC),
			},
			{
				ID:         "alpha-guide",
				Project:    "alpha",
				Languages:  []string{"go"},
				Topics:     []string{"sql"},
				Title:      "Alpha SQL Guide",
				URL:        "https://example.com/alpha-sql",
				WhenToRead: "Read before modifying alpha queries.",
				UpdatedAt:  time.Date(2026, 12, 4, 0, 0, 0, 0, time.UTC),
			},
		},
	}
}

func (*fakeStore) ResolveProjectAlias(_ context.Context, project string) (string, error) {
	trimmed := strings.TrimSpace(project)
	if trimmed == "alpha-old" {
		return "alpha", nil
	}
	return trimmed, nil
}

func (*fakeStore) Stats(context.Context) (store.StoreStats, error) {
	return store.StoreStats{
		Documents:          2,
		Chunks:             3,
		Notes:              1,
		Benchmarks:         1,
		GitHubRepos:        2,
		GitHubItems:        3,
		Learnings:          1,
		CandidateLearnings: 1,
		Resources:          2,
		JobsByStatus: map[string]int64{
			"running": 1,
			"pending": 1,
			"failed":  1,
			"done":    2,
		},
	}, nil
}

func (*fakeStore) ListProjectSummaries(context.Context) ([]store.ProjectSummary, error) {
	return []store.ProjectSummary{
		{
			Project:       "alpha",
			Documents:     1,
			Notes:         1,
			ActiveJobs:    1,
			FailedJobs:    1,
			HasBrief:      true,
			LastUpdatedAt: time.Date(2026, 11, 29, 12, 0, 0, 0, time.UTC),
		},
		{
			Project:       "beta",
			Documents:     1,
			Notes:         0,
			ActiveJobs:    0,
			FailedJobs:    0,
			HasBrief:      false,
			LastUpdatedAt: time.Date(2026, 11, 28, 10, 0, 0, 0, time.UTC),
		},
		{
			Project:       "gamma",
			Documents:     0,
			Notes:         0,
			ActiveJobs:    1,
			FailedJobs:    0,
			HasBrief:      false,
			LastUpdatedAt: time.Date(2026, 11, 29, 13, 0, 0, 0, time.UTC),
		},
	}, nil
}

func (*fakeStore) GetGlobalInstructions(_ context.Context, revision int) (store.GlobalInstructions, error) {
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

func (f *fakeStore) ListLearnings(ctx context.Context, filter store.LearningFilter) ([]store.Learning, error) {
	f.mu.RLock()
	rows := slices.Clone(f.learnings)
	f.mu.RUnlock()
	project := strings.TrimSpace(filter.Project)
	if project != "" && !filter.GeneralOnly {
		resolved, err := f.ResolveProjectAlias(ctx, project)
		if err != nil {
			return nil, err
		}
		project = resolved
	}
	var out []store.Learning
	for _, r := range rows {
		if filter.Status != "" && r.Status != filter.Status {
			continue
		}
		if filter.Category != "" && r.Category != strings.ToLower(filter.Category) {
			continue
		}
		if filter.GeneralOnly {
			if r.Project != "" {
				continue
			}
		} else if project != "" {
			if filter.IncludeGeneral {
				if r.Project != "" && r.Project != project {
					continue
				}
			} else if r.Project != project {
				continue
			}
		}
		if filter.LanguageAgnosticOnly {
			if len(r.Languages) > 0 {
				continue
			}
		} else if len(filter.Languages) > 0 {
			langs, err := store.NormalizeLearningLanguages(filter.Languages)
			if err != nil {
				return nil, err
			}
			if len(langs) > 0 {
				matchedLang := false
				for _, want := range langs {
					if slices.Contains(r.Languages, want) {
						matchedLang = true
						break
					}
				}
				if !matchedLang && (!filter.IncludeLanguageAgnostic || len(r.Languages) > 0) {
					continue
				}
			}
		}
		if filter.Query != "" {
			haystack := strings.ToLower(strings.Join([]string{
				r.ID, r.Project, strings.Join(r.Languages, " "), r.Category, r.Title, r.Content, r.Evidence, r.SourceAgent,
			}, " "))
			matched := true
			for term := range strings.FieldsSeq(strings.ToLower(filter.Query)) {
				if !strings.Contains(haystack, term) {
					matched = false
					break
				}
			}
			if !matched {
				continue
			}
		}
		out = append(out, r)
	}
	return out, nil
}

func (f *fakeStore) GetLearning(_ context.Context, id string) (store.Learning, error) {
	f.mu.RLock()
	defer f.mu.RUnlock()
	trimmed := strings.TrimSpace(id)
	for _, r := range f.learnings {
		if r.ID == trimmed {
			return r, nil
		}
	}
	return store.Learning{}, store.ErrNotFound
}

func (f *fakeStore) UpdateLearningStatus(_ context.Context, id, status string) (store.Learning, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	trimmed := strings.TrimSpace(id)
	for i := range f.learnings {
		if f.learnings[i].ID == trimmed {
			f.learnings[i].Status = strings.TrimSpace(status)
			f.learnings[i].UpdatedAt = time.Date(2026, 11, 30, 0, 0, 0, 0, time.UTC)
			return f.learnings[i], nil
		}
	}
	return store.Learning{}, store.ErrNotFound
}

func (f *fakeStore) UpdateLearningProject(ctx context.Context, id, project string) (store.Learning, error) {
	normalized, err := store.NormalizeLearningProject(project)
	if err != nil {
		return store.Learning{}, err
	}
	if normalized != "" {
		normalized, err = f.ResolveProjectAlias(ctx, normalized)
		if err != nil {
			return store.Learning{}, err
		}
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	trimmed := strings.TrimSpace(id)
	for i := range f.learnings {
		if f.learnings[i].ID == trimmed {
			f.learnings[i].Project = normalized
			f.learnings[i].UpdatedAt = time.Date(2026, 11, 30, 0, 0, 0, 0, time.UTC)
			return f.learnings[i], nil
		}
	}
	return store.Learning{}, store.ErrNotFound
}

func (f *fakeStore) UpdateLearningLanguages(_ context.Context, id string, languages []string) (store.Learning, error) {
	normalized, err := store.NormalizeLearningLanguages(languages)
	if err != nil {
		return store.Learning{}, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	trimmed := strings.TrimSpace(id)
	for i := range f.learnings {
		if f.learnings[i].ID == trimmed {
			f.learnings[i].Languages = normalized
			f.learnings[i].UpdatedAt = time.Date(2026, 11, 30, 0, 0, 0, 0, time.UTC)
			return f.learnings[i], nil
		}
	}
	return store.Learning{}, store.ErrNotFound
}

func (f *fakeStore) ListLearningLanguages(_ context.Context) ([]string, error) {
	f.mu.RLock()
	defer f.mu.RUnlock()
	seen := make(map[string]struct{})
	for _, r := range f.learnings {
		for _, lang := range r.Languages {
			if lang != "" {
				seen[lang] = struct{}{}
			}
		}
	}
	if len(seen) == 0 {
		return []string{}, nil
	}
	return slices.Sorted(maps.Keys(seen)), nil
}

func (f *fakeStore) FindSimilarLearningsBatch(_ context.Context, ids []string, _ float64, _ int) (map[string][]store.SimilarLearningRef, error) {
	f.mu.RLock()
	defer f.mu.RUnlock()
	out := make(map[string][]store.SimilarLearningRef, len(ids))
	for _, id := range ids {
		if refs, ok := f.learningOverlaps[id]; ok {
			out[id] = slices.Clone(refs)
		}
	}
	return out, nil
}

func (f *fakeStore) MergeAndDeleteCandidateLearning(_ context.Context, sourceID, targetID string) (store.Learning, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	srcID := strings.TrimSpace(sourceID)
	dstID := strings.TrimSpace(targetID)
	if srcID == "" || dstID == "" || srcID == dstID {
		return store.Learning{}, store.ErrInvalidInput
	}
	srcIdx, dstIdx := -1, -1
	for i := range f.learnings {
		switch f.learnings[i].ID {
		case srcID:
			srcIdx = i
		case dstID:
			dstIdx = i
		}
	}
	if srcIdx < 0 || dstIdx < 0 {
		return store.Learning{}, store.ErrNotFound
	}
	if f.learnings[srcIdx].Status != "candidate" || f.learnings[dstIdx].Status != "candidate" {
		return store.Learning{}, store.ErrConflict
	}
	src := f.learnings[srcIdx]
	if src.Evidence != "" {
		if f.learnings[dstIdx].Evidence == "" {
			f.learnings[dstIdx].Evidence = src.Evidence
		} else if !strings.Contains(f.learnings[dstIdx].Evidence, src.Evidence) {
			f.learnings[dstIdx].Evidence += "\n" + src.Evidence
		}
	}
	updated := f.learnings[dstIdx]
	f.learnings = slices.Delete(f.learnings, srcIdx, srcIdx+1)
	return updated, nil
}

func (*fakeStore) ListDocuments(_ context.Context, project, docType string, _ int) ([]store.Document, error) {
	all := []store.Document{
		{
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
		},
		{
			ID:              "alpha/chat-claude-1",
			Project:         "alpha",
			Name:            "chat-claude-1",
			DocType:         "chat",
			Title:           "Alpha Chat",
			Summary:         "Chat outcome",
			Tags:            []string{"chat"},
			CurrentRevision: 1,
			Revision:        1,
			UpdatedAt:       time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
		},
		{
			ID:              "beta/chat-claude-1234",
			Project:         "beta",
			Name:            "chat-claude-1234",
			DocType:         "chat",
			Title:           "Beta Session",
			Summary:         "Discussed architecture",
			CurrentRevision: 1,
			Revision:        1,
			UpdatedAt:       time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
		},
	}
	project = strings.TrimSpace(project)
	var out []store.Document
	for _, d := range all {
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

func (*fakeStore) GetDocument(_ context.Context, id string, rev int) (store.Document, error) {
	if id == "alpha/hist" && rev == 1 {
		return store.Document{
			ID:              "alpha/hist",
			Project:         "alpha",
			Name:            "hist",
			DocType:         "spec",
			Title:           "Historical Spec",
			Summary:         "Historical summary",
			CurrentRevision: 2,
			Revision:        1,
			ContentMD:       "# Historical Spec\n\n## Rev One Only\nOriginal revision one section.\n",
			UpdatedAt:       time.Date(2026, 11, 20, 0, 0, 0, 0, time.UTC),
		}, nil
	}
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

func (*fakeStore) ListChunks(context.Context, string) ([]store.Chunk, error) {
	return []store.Chunk{{
		ID:            "alpha/spec#0",
		DocumentID:    "alpha/spec",
		SectionIndex:  0,
		HeadingPath:   "Heading",
		Content:       "Chunk body",
		ContextPrefix: "Context prefix",
	}}, nil
}

func (*fakeStore) ListNotes(_ context.Context, project, _ string, _ int) ([]store.Note, error) {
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

func (*fakeStore) GetNote(_ context.Context, id string) (store.Note, error) {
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

func (*fakeStore) QueryBenchmarks(_ context.Context, filter store.BenchmarkFilter) ([]store.Benchmark, error) {
	if filter.Project != "" && filter.Project != "alpha" {
		return nil, nil
	}
	return []store.Benchmark{{
		ID:          1,
		Project:     "alpha",
		Suite:       "recall",
		Metric:      "p95_ms",
		Value:       42.5,
		Unit:        "ms",
		DeltaPct:    new(-12.5),
		Status:      "kept",
		GitCommit:   "abc1234",
		Branch:      "main",
		Environment: "wodka",
		Notes:       "good",
		RecordedAt:  time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
	}}, nil
}

func (*fakeStore) GetProjectBrief(_ context.Context, project string) (store.ProjectBrief, error) {
	if project != "alpha" {
		return store.ProjectBrief{}, store.ErrNotFound
	}
	return store.ProjectBrief{
		Project:   "alpha",
		BriefMD:   "# Alpha\nBrief text",
		UpdatedAt: time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
	}, nil
}

func (*fakeStore) ListRecordLinks(context.Context, string, string) ([]store.RecordLink, error) {
	return []store.RecordLink{{
		SourceKind: "doc",
		SourceID:   "alpha/new",
		TargetKind: "doc",
		TargetID:   "alpha/spec",
		Relation:   "possible_supersedes",
		Note:       "newer design",
	}}, nil
}

func (*fakeStore) ListReposForProject(_ context.Context, project string) ([]store.GitHubRepo, error) {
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

func (f *fakeStore) ListResources(_ context.Context, filter *store.ResourceFilter) ([]store.Resource, error) {
	if filter == nil {
		filter = &store.ResourceFilter{}
	}
	f.mu.RLock()
	defer f.mu.RUnlock()

	terms := strings.Fields(strings.ToLower(filter.Query))
	var out []store.Resource
	for _, r := range f.resources {
		switch {
		case filter.GeneralOnly:
			if r.Project != "" {
				continue
			}
		case filter.Project != "":
			if filter.IncludeGeneral {
				if r.Project != "" && r.Project != filter.Project {
					continue
				}
			} else if r.Project != filter.Project {
				continue
			}
		}
		switch {
		case filter.LanguageAgnosticOnly:
			if len(r.Languages) > 0 {
				continue
			}
		case len(filter.Languages) > 0:
			matched := slices.ContainsFunc(filter.Languages, func(want string) bool {
				return slices.Contains(r.Languages, want)
			})
			if !matched && (!filter.IncludeLanguageAgnostic || len(r.Languages) > 0) {
				continue
			}
		}
		if len(filter.Topics) > 0 {
			matched := slices.ContainsFunc(filter.Topics, func(want string) bool {
				return slices.Contains(r.Topics, want)
			})
			if !matched {
				continue
			}
		}
		if len(terms) > 0 {
			haystack := strings.ToLower(strings.Join([]string{
				r.ID, r.Project, strings.Join(r.Languages, " "), strings.Join(r.Topics, " "),
				r.Title, r.URL, r.WhenToRead, r.Notes,
			}, " "))
			allMatch := true
			for _, term := range terms {
				if !strings.Contains(haystack, term) {
					allMatch = false
					break
				}
			}
			if !allMatch {
				continue
			}
		}
		out = append(out, r)
	}
	return out, nil
}

func (f *fakeStore) GetResource(_ context.Context, id string) (store.Resource, error) {
	id = strings.TrimSpace(id)
	f.mu.RLock()
	defer f.mu.RUnlock()
	for _, r := range f.resources {
		if r.ID == id {
			return r, nil
		}
	}
	return store.Resource{}, store.ErrNotFound
}

func (f *fakeStore) SaveResource(_ context.Context, in *store.SaveResourceInput) (store.Resource, error) {
	if err := store.ValidateResourceInput(in); err != nil {
		return store.Resource{}, err
	}
	proj, err := store.NormalizeLearningProject(in.Project)
	if err != nil {
		return store.Resource{}, err
	}
	langs, err := store.NormalizeLearningLanguages(in.Languages)
	if err != nil {
		return store.Resource{}, err
	}
	topics, err := store.NormalizeResourceTopics(in.Topics)
	if err != nil {
		return store.Resource{}, err
	}
	normURL, err := store.NormalizeResourceURL(in.URL)
	if err != nil {
		return store.Resource{}, err
	}
	now := time.Date(2026, 12, 5, 12, 0, 0, 0, time.UTC)
	item := store.Resource{
		ID:          strings.TrimSpace(in.ID),
		Project:     proj,
		Languages:   langs,
		Topics:      topics,
		Title:       strings.TrimSpace(in.Title),
		URL:         normURL,
		WhenToRead:  strings.TrimSpace(in.WhenToRead),
		Notes:       strings.TrimSpace(in.Notes),
		SourceAgent: strings.TrimSpace(in.SourceAgent),
		CreatedAt:   now,
		UpdatedAt:   now,
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	f.lastResEmbedLen = len(in.Embedding)
	for i := range f.resources {
		if f.resources[i].ID == item.ID {
			f.resources[i] = item
			return item, nil
		}
	}
	f.resources = append([]store.Resource{item}, f.resources...)
	return item, nil
}

func (f *fakeStore) DeleteResource(_ context.Context, id string) error {
	id = strings.TrimSpace(id)
	f.mu.Lock()
	defer f.mu.Unlock()
	idx := slices.IndexFunc(f.resources, func(r store.Resource) bool { return r.ID == id })
	if idx < 0 {
		return store.ErrNotFound
	}
	f.resources = slices.Delete(f.resources, idx, idx+1)
	return nil
}

func (f *fakeStore) ListReviews(ctx context.Context, filter *store.ReviewFilter) ([]store.ReviewSummary, error) {
	if filter == nil {
		filter = &store.ReviewFilter{}
	}
	project := strings.TrimSpace(filter.Project)
	if project != "" {
		resolved, err := f.ResolveProjectAlias(ctx, project)
		if err != nil {
			return nil, err
		}
		project = resolved
	}
	status := strings.TrimSpace(filter.Status)
	f.mu.RLock()
	rows := slices.Clone(f.reviews)
	f.mu.RUnlock()
	var out []store.ReviewSummary
	for _, r := range rows {
		if project != "" && r.Project != project {
			continue
		}
		switch status {
		case "all":
		case "":
			if r.Status == store.ReviewStatusArchived {
				continue
			}
		default:
			if r.Status != status {
				continue
			}
		}
		out = append(out, r)
	}
	return out, nil
}

func (f *fakeStore) ListTutorials(ctx context.Context, filter *store.TutorialFilter) ([]store.TutorialSummary, error) {
	if filter == nil {
		filter = &store.TutorialFilter{}
	}
	project := strings.TrimSpace(filter.Project)
	if project != "" {
		resolved, err := f.ResolveProjectAlias(ctx, project)
		if err != nil {
			return nil, err
		}
		project = resolved
	}
	status := strings.TrimSpace(filter.Status)
	f.mu.RLock()
	rows := slices.Clone(f.tutorials)
	f.mu.RUnlock()
	var out []store.TutorialSummary
	for _, item := range rows {
		if project != "" && item.Project != project {
			continue
		}
		if status != "" && status != "all" && item.Status != status {
			continue
		}
		out = append(out, item)
	}
	return out, nil
}

func (f *fakeStore) ListResourceLanguages(context.Context) ([]string, error) {
	f.mu.RLock()
	defer f.mu.RUnlock()
	seen := map[string]struct{}{}
	for _, r := range f.resources {
		for _, lang := range r.Languages {
			seen[lang] = struct{}{}
		}
	}
	return slices.Sorted(maps.Keys(seen)), nil
}

func (f *fakeStore) ListResourceTopics(context.Context) ([]string, error) {
	f.mu.RLock()
	defer f.mu.RUnlock()
	seen := map[string]struct{}{}
	for _, r := range f.resources {
		for _, topic := range r.Topics {
			seen[topic] = struct{}{}
		}
	}
	return slices.Sorted(maps.Keys(seen)), nil
}

func (*fakeStore) ListGitHubItems(_ context.Context, filter store.GitHubItemFilter) ([]store.GitHubItem, error) {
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

func (*fakeStore) ListEnrichmentJobs(_ context.Context, filter store.EnrichmentJobFilter) ([]store.EnrichmentJob, error) {
	ts := time.Date(2026, 11, 28, 12, 30, 0, 0, time.UTC)
	jobs := []store.EnrichmentJob{
		{ID: 43, JobType: "extract_learnings", TargetKind: "chat", TargetID: "antigravity:s1", Project: "gamma", Status: "pending", Attempts: 0, CreatedAt: ts, UpdatedAt: ts},
		{ID: 42, JobType: "refresh_brief", TargetKind: "project", TargetID: "alpha", Project: "alpha", Status: "running", Attempts: 1, CreatedAt: ts, UpdatedAt: ts},
		{ID: 41, JobType: "enrich_doc", TargetKind: "doc", TargetID: "alpha/spec", Project: "alpha", Status: "failed", Attempts: 5, LastError: "err <script>bad()</script>", CreatedAt: ts, UpdatedAt: ts},
	}
	var out []store.EnrichmentJob
	for _, j := range jobs {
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

func (*fakeStore) JobStats(_ context.Context, project string) (map[string]int64, error) {
	switch project {
	case "":
		return map[string]int64{"running": 1, "pending": 1, "failed": 1, "done": 2}, nil
	case "alpha":
		return map[string]int64{"running": 1, "pending": 0, "failed": 1, "done": 0}, nil
	case "gamma":
		return map[string]int64{"running": 0, "pending": 1, "failed": 0, "done": 0}, nil
	default:
		return map[string]int64{"running": 0, "pending": 0, "failed": 0, "done": 0}, nil
	}
}

func TestWebUIRoutesAndMethodEnforcement(t *testing.T) {
	t.Parallel()

	ui := webui.New(newFakeStore(), nil)

	cases := []struct {
		name             string
		method           string
		target           string
		hxRequest        bool
		hxHistoryRestore bool
		hxTarget         string
		wantStatus       int
		wantCTPrefix     string
		wantContains     []string
		wantNotContain   []string
	}{
		{
			name:         "static htmx bundle served from embed",
			method:       http.MethodGet,
			target:       "/static/htmx.min.js",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "application/javascript",
			wantContains: []string{"htmx"},
		},
		{
			name:         "static stylesheet served from embed",
			method:       http.MethodGet,
			target:       "/static/style.css",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/css",
			wantContains: []string{":root", ".learning-card", ".learning-actions", ".btn-icon", "overflow-wrap: anywhere"},
		},
		{
			name:       "home page lists projects navigation without search",
			method:     http.MethodGet,
			target:     "/",
			wantStatus: http.StatusOK,
			wantContains: []string{
				`href="/static/style.css?v=`,
				`src="/static/htmx.min.js?v=`,
				`href="/"`,
				`href="/jobs"`,
				`href="/instructions"`,
				`href="/learnings"`,
				`href="/reviews"`,
				`href="/tutorials"`,
				`href="/projects/alpha"`,
				`href="/projects/beta"`,
				`href="/projects/gamma"`,
				`href="/learnings?status=candidate"`,
				`id="projects-list"`,
			},
			wantNotContain: []string{
				`action="/search"`,
				`href="/roadmaps"`,
				`href="/documents"`,
				`href="/notes"`,
				`href="/benchmarks"`,
			},
		},
		{
			name:       "projects htmx filter swaps partial without full document shell",
			method:     http.MethodGet,
			target:     "/?q=alp",
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				`id="projects-list"`,
				`href="/projects/alpha"`,
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				`href="/projects/beta"`,
				`href="/projects/gamma"`,
			},
		},
		{
			name:       "removed search route returns 404",
			method:     http.MethodGet,
			target:     "/search?q=pgvector",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "project overview renders brief linked repos and htmx tabs",
			method:     http.MethodGet,
			target:     "/projects/alpha",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Brief text",
				"rapira-rs/rapira",
				`href="/projects/alpha?tab=jobs"`,
				`href="/projects/alpha?tab=documents"`,
				`href="/projects/alpha?tab=notes"`,
				`href="/projects/alpha?tab=github"`,
				`href="/projects/alpha?tab=benchmarks"`,
				`href="/projects/alpha?tab=reviews"`,
				`href="/projects/alpha?tab=tutorials"`,
			},
		},
		{
			name:       "project jobs tab lists only that project jobs with htmx polling and escaped errors",
			method:     http.MethodGet,
			target:     "/projects/alpha?tab=jobs",
			wantStatus: http.StatusOK,
			wantContains: []string{
				`id="project-jobs-live"`,
				`hx-trigger="every 3s`,
				"refresh_brief",
				"enrich_doc",
				"err &lt;script&gt;bad()&lt;/script&gt;",
			},
			wantNotContain: []string{
				"<script>bad()</script>",
				"extract_learnings",
			},
		},
		{
			name:       "project jobs htmx poll returns only live jobs fragment",
			method:     http.MethodGet,
			target:     "/projects/alpha?tab=jobs&status=running",
			hxRequest:  true,
			hxTarget:   "project-jobs-live",
			wantStatus: http.StatusOK,
			wantContains: []string{
				`id="project-jobs-live"`,
				"refresh_brief",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				"enrich_doc",
			},
		},
		{
			name:       "project documents tab filters by doc type and escapes html",
			method:     http.MethodGet,
			target:     "/projects/alpha?tab=documents&type=spec",
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				"alpha/spec",
				"&lt;script&gt;alert(1)&lt;/script&gt;",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				"<script>alert(1)</script>",
				"alpha/chat-claude-1",
			},
		},
		{
			name:       "project notes tab renders notes",
			method:     http.MethodGet,
			target:     "/projects/alpha?tab=notes",
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				"alpha/mem",
				"Note sum",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
			},
		},
		{
			name:       "project tutorials tab renders tutorials linking to SPA",
			method:     http.MethodGet,
			target:     "/projects/alpha?tab=tutorials",
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Learn: Add interactive review UI",
				`href="/tutorials/tut_alpha1"`,
				`href="/reviews/rev_alpha1"`,
				"2/4",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
			},
		},
		{
			name:             "htmx history restore returns full html page instead of partial fragment",
			method:           http.MethodGet,
			target:           "/jobs?status=running",
			hxRequest:        true,
			hxHistoryRestore: true,
			wantStatus:       http.StatusOK,
			wantContains: []string{
				"<!DOCTYPE html>",
				`id="jobs-live"`,
				"refresh_brief",
			},
		},
		{
			name:       "project github tab renders open items with sub-issue progress",
			method:     http.MethodGet,
			target:     "/projects/alpha?tab=github",
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Unified broker interface",
				"5/8",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
			},
		},
		{
			name:       "project benchmarks tab renders latest benchmarks",
			method:     http.MethodGet,
			target:     "/projects/alpha?tab=benchmarks",
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				"p95_ms",
				"42.5 ms",
				"-12.50%",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
			},
		},
		{
			name:       "project page hides benchmarks tab when none recorded",
			method:     http.MethodGet,
			target:     "/projects/beta",
			wantStatus: http.StatusOK,
			wantNotContain: []string{
				`tab=benchmarks`,
				`tab=reviews`,
				`tab=tutorials`,
			},
		},
		{
			name:       "project reviews tab renders reviews linking to SPA",
			method:     http.MethodGet,
			target:     "/projects/alpha?tab=reviews",
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Add interactive review UI",
				"feat/review-ui",
				`href="/reviews/rev_alpha1"`,
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
			},
		},
		{
			name:       "project with only queued jobs resolves instead of 404",
			method:     http.MethodGet,
			target:     "/projects/gamma?tab=jobs",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"extract_learnings",
			},
		},
		{
			name:       "missing project returns 404",
			method:     http.MethodGet,
			target:     "/projects/does-not-exist",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "document page renders escaped markdown chunks and project link",
			method:     http.MethodGet,
			target:     "/document?id=alpha/spec",
			wantStatus: http.StatusOK,
			wantContains: []string{
				`href="/projects/alpha"`,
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
				`href="/projects/alpha"`,
				"Note sum",
				"&lt;img src=x onerror=alert(1)&gt;",
			},
			wantNotContain: []string{
				"<img src=x onerror=alert(1)>",
			},
		},
		{
			name:       "global jobs page uses htmx live polling and links project jobs",
			method:     http.MethodGet,
			target:     "/jobs",
			wantStatus: http.StatusOK,
			wantContains: []string{
				`id="jobs-live"`,
				`hx-trigger="every 3s`,
				"refresh_brief",
				"extract_learnings",
				`href="/projects/alpha?tab=jobs"`,
				`href="/document?id=alpha%2fspec"`,
				"err &lt;script&gt;bad()&lt;/script&gt;",
			},
			wantNotContain: []string{
				"<script>bad()</script>",
				"DOMParser",
				"%252",
			},
		},
		{
			name:       "global jobs htmx partial filters by status without page shell",
			method:     http.MethodGet,
			target:     "/jobs?status=running",
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				`id="jobs-live"`,
				"refresh_brief",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				"enrich_doc",
				"extract_learnings",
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
			name:       "learnings page defaults to active with reject mark only and escapes HTML",
			method:     http.MethodGet,
			target:     "/learnings",
			wantStatus: http.StatusOK,
			wantContains: []string{
				`class="learning-card"`,
				`class="learning-actions"`,
				"prefer-proven-answers",
				"Prefer proven answers &lt;script&gt;learn()&lt;/script&gt;",
				`class="learning-evidence"`,
				"Direct user feedback",
				"2026-11-29",
				`action="/learnings/status"`,
				`name="id" value="prefer-proven-answers"`,
				`name="status" value="rejected"`,
				`aria-label="Reject"`,
				"&#10005;",
			},
			wantNotContain: []string{
				"<table",
				`class="table-wrap"`,
				"<script>learn()</script>",
				"old-promoted",
				"pending-candidate",
				"dismissed-rejected",
				`aria-label="Approve"`,
				"&#10003;",
			},
		},
		{
			name:       "learnings htmx candidate filter returns partial card fragment with approve and reject marks",
			method:     http.MethodGet,
			target:     "/learnings?status=candidate",
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				`id="learnings-live"`,
				`class="learning-card"`,
				`class="learning-actions"`,
				"pending-candidate",
				"2026-11-29",
				`href="/learnings?status=candidate"`,
				`href="/learnings?status=rejected"`,
				`action="/learnings/status"`,
				`name="id" value="pending-candidate"`,
				`name="status" value="active"`,
				`name="status" value="rejected"`,
				`aria-label="Approve"`,
				`aria-label="Reject"`,
				"&#10003;",
				"&#10005;",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				"<table",
				`class="table-wrap"`,
				`class="learning-evidence"`,
				"prefer-proven-answers",
				"dismissed-rejected",
			},
		},
		{
			name:       "learnings rejected filter shows rejected items without actions",
			method:     http.MethodGet,
			target:     "/learnings?status=rejected",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"dismissed-rejected",
			},
			wantNotContain: []string{
				"prefer-proven-answers",
				"pending-candidate",
				`class="learning-actions"`,
				`action="/learnings/status"`,
				`aria-label="Approve"`,
				`aria-label="Reject"`,
			},
		},
		{
			name:       "learnings all filter shows actions for candidate and active rows only",
			method:     http.MethodGet,
			target:     "/learnings?status=all",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"prefer-proven-answers",
				"pending-candidate",
				`class="learning-actions"`,
				`action="/learnings/status"`,
				`name="id" value="pending-candidate"`,
				`name="id" value="prefer-proven-answers"`,
				`aria-label="Approve"`,
				`aria-label="Reject"`,
			},
			wantNotContain: []string{
				`name="id" value="old-promoted"`,
				`name="id" value="dismissed-rejected"`,
			},
		},
		{
			name:       "learnings category filter preserves query without double escaping",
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
			name:       "POST learnings rejected with 405",
			method:     http.MethodPost,
			target:     "/learnings",
			wantStatus: http.StatusMethodNotAllowed,
		},
		{
			name:       "learnings project filter shows project learnings and preserves project in pill links",
			method:     http.MethodGet,
			target:     "/learnings?status=candidate&project=alpha",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"pending-candidate",
				`action="/learnings/project"`,
				`href="/learnings?status=active&amp;project=alpha"`,
				`<option value="alpha" selected>alpha</option>`,
				`<option value="beta">beta</option>`,
			},
			wantNotContain: []string{
				"prefer-proven-answers",
			},
		},
		{
			name:       "learnings project general filter excludes project-scoped candidates",
			method:     http.MethodGet,
			target:     "/learnings?status=candidate&project=general",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"No matching learnings.",
				`<option value="general" selected>General</option>`,
			},
			wantNotContain: []string{
				"pending-candidate",
			},
		},
		{
			name:       "learnings project alias filter resolves canonical project",
			method:     http.MethodGet,
			target:     "/learnings?status=all&project=alpha-old",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"pending-candidate",
				"old-promoted",
				`href="/learnings?status=active&amp;project=alpha"`,
			},
			wantNotContain: []string{
				"prefer-proven-answers",
				"dismissed-rejected",
			},
		},
		{
			name:       "GET learnings status rejected with 405",
			method:     http.MethodGet,
			target:     "/learnings/status",
			wantStatus: http.StatusMethodNotAllowed,
		},
		{
			name:       "GET learnings project rejected with 405",
			method:     http.MethodGet,
			target:     "/learnings/project",
			wantStatus: http.StatusMethodNotAllowed,
		},
		{
			name:       "GET learnings languages rejected with 405",
			method:     http.MethodGet,
			target:     "/learnings/languages",
			wantStatus: http.StatusMethodNotAllowed,
		},
		{
			name:       "historical document revision renders split sections not latest chunks",
			method:     http.MethodGet,
			target:     "/document?id=alpha/hist&revision=1",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"Rev One Only",
				"Original revision one section.",
			},
			wantNotContain: []string{
				"Context prefix",
				"Chunk body",
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(tc.method, tc.target, nil)
			if tc.hxRequest {
				req.Header.Set("HX-Request", "true")
			}
			if tc.hxHistoryRestore {
				req.Header.Set("HX-History-Restore-Request", "true")
			}
			if tc.hxTarget != "" {
				req.Header.Set("HX-Target", tc.hxTarget)
			}
			rec := httptest.NewRecorder()
			ui.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("%s %s status = %d, want %d (body=%s)", tc.method, tc.target, rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantCTPrefix != "" {
				if ct := rec.Header().Get("Content-Type"); !strings.HasPrefix(ct, tc.wantCTPrefix) {
					t.Fatalf("%s %s Content-Type = %q, want prefix %q", tc.method, tc.target, ct, tc.wantCTPrefix)
				}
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

func TestUIProjectAliasRedirect(t *testing.T) {
	t.Parallel()

	ui := webui.New(newFakeStore(), nil)
	cases := []struct {
		name         string
		target       string
		wantStatus   int
		wantLocation string
	}{
		{
			name:         "alias redirects to canonical project",
			target:       "/projects/alpha-old",
			wantStatus:   http.StatusFound,
			wantLocation: "/projects/alpha",
		},
		{
			name:         "alias redirect preserves query string",
			target:       "/projects/alpha-old?tab=notes",
			wantStatus:   http.StatusFound,
			wantLocation: "/projects/alpha?tab=notes",
		},
		{
			name:       "canonical project serves 200 without redirect",
			target:     "/projects/alpha",
			wantStatus: http.StatusOK,
		},
		{
			name:       "whitespace-only project returns 404 instead of all projects",
			target:     "/projects/%20",
			wantStatus: http.StatusNotFound,
		},
		{
			name:         "padded project redirects to trimmed canonical project",
			target:       "/projects/%20alpha%20",
			wantStatus:   http.StatusFound,
			wantLocation: "/projects/alpha",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(http.MethodGet, tc.target, nil)
			rec := httptest.NewRecorder()
			ui.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("GET %s status = %d, want %d", tc.target, rec.Code, tc.wantStatus)
			}
			if tc.wantLocation != "" {
				if got := rec.Header().Get("Location"); got != tc.wantLocation {
					t.Fatalf("GET %s Location = %q, want %q", tc.target, got, tc.wantLocation)
				}
			}
		})
	}
}

func TestWebUILearningActions(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name             string
		target           string
		form             url.Values
		hxRequest        bool
		secFetchSite     string
		origin           string
		wantStatus       int
		wantLocation     string
		wantContains     []string
		wantNotContain   []string
		wantStoredStatus map[string]string
	}{
		{
			name: "approve candidate via HTMX updates status to active and removes row from candidate list",
			form: url.Values{
				"id":            {"pending-candidate"},
				"status":        {"active"},
				"filter_status": {"candidate"},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				`id="learnings-live"`,
				"No matching learnings.",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				"pending-candidate",
			},
			wantStoredStatus: map[string]string{
				"pending-candidate": "active",
			},
		},
		{
			name: "reject candidate via HTMX updates status to rejected and removes row from candidate list",
			form: url.Values{
				"id":            {"pending-candidate"},
				"status":        {"rejected"},
				"filter_status": {"candidate"},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				`id="learnings-live"`,
				"No matching learnings.",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				"pending-candidate",
			},
			wantStoredStatus: map[string]string{
				"pending-candidate": "rejected",
			},
		},
		{
			name: "approve candidate from all tab keeps row with active badge and reject mark only",
			form: url.Values{
				"id":            {"pending-candidate"},
				"status":        {"active"},
				"filter_status": {"all"},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				"pending-candidate",
				"st-active",
				`aria-label="Reject"`,
			},
			wantNotContain: []string{
				`name="status" value="active"`,
				`aria-label="Approve"`,
			},
			wantStoredStatus: map[string]string{
				"pending-candidate": "active",
			},
		},
		{
			name: "approve candidate preserves category filter in HTMX response",
			form: url.Values{
				"id":            {"pending-candidate"},
				"status":        {"active"},
				"filter_status": {"all"},
				"category":      {"workflow"},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				"pending-candidate",
				"old-promoted",
				`value="workflow"`,
			},
			wantNotContain: []string{
				"prefer-proven-answers",
			},
			wantStoredStatus: map[string]string{
				"pending-candidate": "active",
			},
		},
		{
			name: "non-HTMX approve redirects with 303 preserving status project and category",
			form: url.Values{
				"id":             {"pending-candidate"},
				"status":         {"active"},
				"filter_status":  {"candidate"},
				"filter_project": {"alpha"},
				"category":       {"workflow"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusSeeOther,
			wantLocation: "/learnings?status=candidate&project=alpha&category=workflow",
			wantStoredStatus: map[string]string{
				"pending-candidate": "active",
			},
		},
		{
			name: "non-HTMX reject without category redirects with 303 to candidate view",
			form: url.Values{
				"id":            {"pending-candidate"},
				"status":        {"rejected"},
				"filter_status": {"candidate"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusSeeOther,
			wantLocation: "/learnings?status=candidate",
			wantStoredStatus: map[string]string{
				"pending-candidate": "rejected",
			},
		},
		{
			name: "missing id returns 400",
			form: url.Values{
				"status": {"active"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusBadRequest,
		},
		{
			name:         "query params without POST form body return 400",
			target:       "/learnings/status?id=pending-candidate&status=active",
			secFetchSite: "same-origin",
			wantStatus:   http.StatusBadRequest,
			wantStoredStatus: map[string]string{
				"pending-candidate": "candidate",
			},
		},
		{
			name: "disallowed target status promoted returns 400",
			form: url.Values{
				"id":     {"pending-candidate"},
				"status": {"promoted"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusBadRequest,
			wantStoredStatus: map[string]string{
				"pending-candidate": "candidate",
			},
		},
		{
			name: "candidate cannot be archived and returns 409",
			form: url.Values{
				"id":     {"pending-candidate"},
				"status": {"archived"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusConflict,
			wantStoredStatus: map[string]string{
				"pending-candidate": "candidate",
			},
		},
		{
			name: "archive active learning via HTMX updates status to archived and removes row from active list",
			form: url.Values{
				"id":            {"prefer-proven-answers"},
				"status":        {"archived"},
				"filter_status": {"active"},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				`id="learnings-live"`,
				"No matching learnings.",
			},
			wantStoredStatus: map[string]string{
				"prefer-proven-answers": "archived",
			},
		},
		{
			name: "unknown learning id returns 404",
			form: url.Values{
				"id":     {"does-not-exist"},
				"status": {"active"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusNotFound,
		},
		{
			name: "reject active learning via HTMX updates status to rejected and removes row from active list",
			form: url.Values{
				"id":            {"prefer-proven-answers"},
				"status":        {"rejected"},
				"filter_status": {"active"},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				`id="learnings-live"`,
				"No matching learnings.",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				"prefer-proven-answers",
			},
			wantStoredStatus: map[string]string{
				"prefer-proven-answers": "rejected",
			},
		},
		{
			name: "active learning cannot be approved again and returns 409",
			form: url.Values{
				"id":     {"prefer-proven-answers"},
				"status": {"active"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusConflict,
			wantStoredStatus: map[string]string{
				"prefer-proven-answers": "active",
			},
		},
		{
			name: "promoted learning cannot be rejected and returns 409",
			form: url.Values{
				"id":     {"old-promoted"},
				"status": {"rejected"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusConflict,
			wantStoredStatus: map[string]string{
				"old-promoted": "promoted",
			},
		},
		{
			name: "rejected learning cannot be approved through web ui and returns 409",
			form: url.Values{
				"id":     {"dismissed-rejected"},
				"status": {"active"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusConflict,
			wantStoredStatus: map[string]string{
				"dismissed-rejected": "rejected",
			},
		},
		{
			name: "cross-site Sec-Fetch-Site header rejected with 403",
			form: url.Values{
				"id":     {"pending-candidate"},
				"status": {"active"},
			},
			secFetchSite: "cross-site",
			wantStatus:   http.StatusForbidden,
			wantStoredStatus: map[string]string{
				"pending-candidate": "candidate",
			},
		},
		{
			name: "mismatched Origin header rejected with 403",
			form: url.Values{
				"id":     {"pending-candidate"},
				"status": {"active"},
			},
			origin:     "https://evil.example",
			wantStatus: http.StatusForbidden,
			wantStoredStatus: map[string]string{
				"pending-candidate": "candidate",
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			st := newFakeStore()
			ui := webui.New(st, nil)

			target := cmp.Or(tc.target, "/learnings/status")
			req := httptest.NewRequest(http.MethodPost, target, strings.NewReader(tc.form.Encode()))
			req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
			if tc.hxRequest {
				req.Header.Set("HX-Request", "true")
			}
			if tc.secFetchSite != "" {
				req.Header.Set("Sec-Fetch-Site", tc.secFetchSite)
			}
			if tc.origin != "" {
				req.Header.Set("Origin", tc.origin)
			}

			rec := httptest.NewRecorder()
			ui.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("POST /learnings/status status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantLocation != "" {
				if got := rec.Header().Get("Location"); got != tc.wantLocation {
					t.Fatalf("Location = %q, want %q", got, tc.wantLocation)
				}
			}
			body := rec.Body.String()
			for _, w := range tc.wantContains {
				if !strings.Contains(body, w) {
					t.Fatalf("response missing %q (body=%s)", w, body)
				}
			}
			for _, nw := range tc.wantNotContain {
				if strings.Contains(body, nw) {
					t.Fatalf("response unexpectedly contained %q (body=%s)", nw, body)
				}
			}
			for id, wantSt := range tc.wantStoredStatus {
				got, err := st.GetLearning(t.Context(), id)
				if err != nil {
					t.Fatalf("GetLearning(%q): %v", id, err)
				}
				if got.Status != wantSt {
					t.Fatalf("stored status for %q = %q, want %q", id, got.Status, wantSt)
				}
			}
		})
	}
}

func TestLearningsCandidateOverlapsAndMerge(t *testing.T) {
	t.Parallel()

	st := newFakeStore()
	st.learnings = append(st.learnings, store.Learning{
		ID:        "pending-candidate-dup",
		Project:   "alpha",
		Category:  "workflow",
		Title:     "Duplicate candidate",
		Content:   "Overlapping rule.",
		Evidence:  "Second user quote",
		Status:    "candidate",
		UpdatedAt: time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
	})
	st.learningOverlaps = map[string][]store.SimilarLearningRef{
		"pending-candidate-dup": {
			{ID: "pending-candidate", Status: "candidate", Title: "Pending candidate", Distance: 0.18},
			{ID: "prefer-proven-answers", Status: "active", Title: "Prefer proven answers", Distance: 0.29},
		},
	}
	ui := webui.New(st, nil)

	// 1. Candidate list renders overlap hints and merge button only for candidate neighbors.
	getReq := httptest.NewRequest(http.MethodGet, "/learnings?status=candidate", nil)
	getRec := httptest.NewRecorder()
	ui.ServeHTTP(getRec, getReq)
	if getRec.Code != http.StatusOK {
		t.Fatalf("GET /learnings?status=candidate = %d", getRec.Code)
	}
	body := getRec.Body.String()
	for _, want := range []string{
		`class="learning-overlaps"`,
		"82% similar",
		"71% similar",
		`action="/learnings/merge"`,
		`name="source_id" value="pending-candidate-dup"`,
		`name="target_id" value="pending-candidate"`,
	} {
		if !strings.Contains(body, want) {
			t.Fatalf("candidate page missing %q:\n%s", want, body)
		}
	}
	if strings.Contains(body, `name="target_id" value="prefer-proven-answers"`) {
		t.Fatalf("non-candidate overlap should not render merge button")
	}

	// 2. POST /learnings/merge merges duplicate candidate into target candidate via HTMX.
	form := url.Values{
		"source_id":     {"pending-candidate-dup"},
		"target_id":     {"pending-candidate"},
		"filter_status": {"candidate"},
	}
	mergeReq := httptest.NewRequest(http.MethodPost, "/learnings/merge", strings.NewReader(form.Encode()))
	mergeReq.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	mergeReq.Header.Set("HX-Request", "true")
	mergeReq.Header.Set("Sec-Fetch-Site", "same-origin")
	mergeRec := httptest.NewRecorder()
	ui.ServeHTTP(mergeRec, mergeReq)
	if mergeRec.Code != http.StatusOK {
		t.Fatalf("POST /learnings/merge = %d (%s), want 200", mergeRec.Code, mergeRec.Body.String())
	}
	if strings.Contains(mergeRec.Body.String(), "pending-candidate-dup") {
		t.Fatalf("merged duplicate candidate still shown:\n%s", mergeRec.Body.String())
	}
	gotTarget, err := st.GetLearning(t.Context(), "pending-candidate")
	if err != nil || !strings.Contains(gotTarget.Evidence, "Second user quote") {
		t.Fatalf("merged target = %+v, err=%v", gotTarget, err)
	}

	// 3. GET /learnings/merge returns 405 and cross-site POST /learnings/merge returns 403.
	getMergeRec := httptest.NewRecorder()
	ui.ServeHTTP(getMergeRec, httptest.NewRequest(http.MethodGet, "/learnings/merge", nil))
	if getMergeRec.Code != http.StatusMethodNotAllowed {
		t.Fatalf("GET /learnings/merge = %d, want 405", getMergeRec.Code)
	}
	crossReq := httptest.NewRequest(http.MethodPost, "/learnings/merge", strings.NewReader(form.Encode()))
	crossReq.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	crossReq.Header.Set("Sec-Fetch-Site", "cross-site")
	crossRec := httptest.NewRecorder()
	ui.ServeHTTP(crossRec, crossReq)
	if crossRec.Code != http.StatusForbidden {
		t.Fatalf("cross-site POST /learnings/merge = %d, want 403", crossRec.Code)
	}
}

func TestWebUILearningProjectAssignment(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name              string
		form              url.Values
		hxRequest         bool
		secFetchSite      string
		origin            string
		wantStatus        int
		wantLocation      string
		wantContains      []string
		wantNotContain    []string
		wantStoredProject map[string]string
	}{
		{
			name: "assign candidate to beta via HTMX updates project and removes row from alpha filter",
			form: url.Values{
				"id":             {"pending-candidate"},
				"project":        {"beta"},
				"filter_status":  {"candidate"},
				"filter_project": {"alpha"},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				`id="learnings-live"`,
				"No matching learnings.",
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				"pending-candidate",
			},
			wantStoredProject: map[string]string{
				"pending-candidate": "beta",
			},
		},
		{
			name: "assign active learning to alias project resolves canonical project",
			form: url.Values{
				"id":             {"prefer-proven-answers"},
				"project":        {"alpha-old"},
				"filter_status":  {"active"},
				"filter_project": {""},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				"prefer-proven-answers",
				`<option value="alpha" selected>alpha</option>`,
			},
			wantStoredProject: map[string]string{
				"prefer-proven-answers": "alpha",
			},
		},
		{
			name: "assign candidate back to general via empty project",
			form: url.Values{
				"id":             {"pending-candidate"},
				"project":        {""},
				"filter_status":  {"candidate"},
				"filter_project": {"general"},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				"pending-candidate",
				`<option value="" selected>general</option>`,
			},
			wantStoredProject: map[string]string{
				"pending-candidate": "",
			},
		},
		{
			name: "non-HTMX project assignment redirects with 303 preserving filters",
			form: url.Values{
				"id":             {"pending-candidate"},
				"project":        {"beta"},
				"filter_status":  {"candidate"},
				"filter_project": {"alpha"},
				"category":       {"workflow"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusSeeOther,
			wantLocation: "/learnings?status=candidate&project=alpha&category=workflow",
			wantStoredProject: map[string]string{
				"pending-candidate": "beta",
			},
		},
		{
			name: "missing id returns 400",
			form: url.Values{
				"project": {"beta"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusBadRequest,
		},
		{
			name: "invalid project containing slash returns 400",
			form: url.Values{
				"id":      {"pending-candidate"},
				"project": {"bad/project"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusBadRequest,
			wantStoredProject: map[string]string{
				"pending-candidate": "alpha",
			},
		},
		{
			name: "unknown learning returns 404",
			form: url.Values{
				"id":      {"does-not-exist"},
				"project": {"beta"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusNotFound,
		},
		{
			name: "rejected learning cannot change project and returns 409",
			form: url.Values{
				"id":      {"dismissed-rejected"},
				"project": {"alpha"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusConflict,
			wantStoredProject: map[string]string{
				"dismissed-rejected": "",
			},
		},
		{
			name: "promoted learning cannot change project and returns 409",
			form: url.Values{
				"id":      {"old-promoted"},
				"project": {"beta"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusConflict,
			wantStoredProject: map[string]string{
				"old-promoted": "alpha",
			},
		},
		{
			name: "cross-site project assignment rejected with 403",
			form: url.Values{
				"id":      {"pending-candidate"},
				"project": {"beta"},
			},
			secFetchSite: "cross-site",
			wantStatus:   http.StatusForbidden,
			wantStoredProject: map[string]string{
				"pending-candidate": "alpha",
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			st := newFakeStore()
			ui := webui.New(st, nil)

			req := httptest.NewRequest(http.MethodPost, "/learnings/project", strings.NewReader(tc.form.Encode()))
			req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
			if tc.hxRequest {
				req.Header.Set("HX-Request", "true")
			}
			if tc.secFetchSite != "" {
				req.Header.Set("Sec-Fetch-Site", tc.secFetchSite)
			}
			if tc.origin != "" {
				req.Header.Set("Origin", tc.origin)
			}

			rec := httptest.NewRecorder()
			ui.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("POST /learnings/project status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantLocation != "" {
				if got := rec.Header().Get("Location"); got != tc.wantLocation {
					t.Fatalf("Location = %q, want %q", got, tc.wantLocation)
				}
			}
			body := rec.Body.String()
			for _, w := range tc.wantContains {
				if !strings.Contains(body, w) {
					t.Fatalf("response missing %q (body=%s)", w, body)
				}
			}
			for _, nw := range tc.wantNotContain {
				if strings.Contains(body, nw) {
					t.Fatalf("response unexpectedly contained %q (body=%s)", nw, body)
				}
			}
			for id, wantProj := range tc.wantStoredProject {
				got, err := st.GetLearning(t.Context(), id)
				if err != nil {
					t.Fatalf("GetLearning(%q): %v", id, err)
				}
				if got.Project != wantProj {
					t.Fatalf("stored project for %q = %q, want %q", id, got.Project, wantProj)
				}
			}
		})
	}
}

func TestWebUILearningsSearch(t *testing.T) {
	t.Parallel()

	newSearchStore := func() *fakeStore {
		return &fakeStore{
			learnings: []store.Learning{
				{
					ID:          "active-coderabbit",
					Category:    "communication",
					Title:       "Evaluate AI review comments",
					Content:     "Do not auto-apply CodeRabbit suggestions.",
					Evidence:    "User asked to check Coderabbit output first.",
					Status:      "active",
					SourceAgent: "antigravity",
					UpdatedAt:   time.Date(2026, 12, 1, 0, 0, 0, 0, time.UTC),
				},
				{
					ID:          "candidate-coderabbit",
					Project:     "alpha",
					Category:    "workflow",
					Title:       "Triage CodeRabbit threads",
					Content:     "Resolve minor bot threads without replying.",
					Evidence:    "PR #348 review triage",
					Status:      "candidate",
					SourceAgent: "claude",
					UpdatedAt:   time.Date(2026, 12, 1, 0, 0, 0, 0, time.UTC),
				},
				{
					ID:          "rejected-coderabbit",
					Project:     "beta",
					Category:    "style",
					Title:       "Ignore all bots",
					Content:     "Skip CodeRabbit completely.",
					Status:      "rejected",
					SourceAgent: "codex",
					UpdatedAt:   time.Date(2026, 11, 30, 0, 0, 0, 0, time.UTC),
				},
				{
					ID:          "active-gobin",
					Project:     "alpha",
					Category:    "workflow",
					Title:       "Use default GOBIN in fish",
					Content:     "Run go install with default GOBIN.",
					Status:      "active",
					SourceAgent: "antigravity",
					UpdatedAt:   time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
				},
			},
		}
	}

	getCases := []struct {
		name           string
		target         string
		hxRequest      bool
		wantContains   []string
		wantNotContain []string
	}{
		{
			name:   "learnings page renders search input instead of category text box",
			target: "/learnings",
			wantContains: []string{
				`type="search"`,
				`name="q"`,
				`placeholder="Search learnings..."`,
			},
			wantNotContain: []string{
				`type="text" name="category"`,
				`placeholder="Category (style, workflow, ...)"`,
			},
		},
		{
			name:   "lowercase query matches mixed-case CodeRabbit in active tab only",
			target: "/learnings?status=active&q=coderabbit",
			wantContains: []string{
				"active-coderabbit",
				`name="q" value="coderabbit"`,
				`href="/learnings?status=candidate&amp;q=coderabbit"`,
				`href="/learnings?status=all&amp;q=coderabbit"`,
				`<input type="hidden" name="q" value="coderabbit">`,
			},
			wantNotContain: []string{
				"candidate-coderabbit",
				"rejected-coderabbit",
				"active-gobin",
			},
		},
		{
			name:      "HTMX search in candidate tab returns matching candidates only",
			target:    "/learnings?status=candidate&q=CODERABBIT",
			hxRequest: true,
			wantContains: []string{
				`id="learnings-live"`,
				"candidate-coderabbit",
				`href="/learnings?status=active&amp;q=CODERABBIT"`,
			},
			wantNotContain: []string{
				"<!DOCTYPE html>",
				"active-coderabbit",
				"rejected-coderabbit",
				"active-gobin",
			},
		},
		{
			name:   "search in all tab returns matching learnings across statuses",
			target: "/learnings?status=all&q=coderabbit",
			wantContains: []string{
				"active-coderabbit",
				"candidate-coderabbit",
				"rejected-coderabbit",
			},
			wantNotContain: []string{
				"active-gobin",
			},
		},
		{
			name:   "multi-word query matches across fields and respects project filter",
			target: "/learnings?status=all&project=alpha&q=CodeRabbit+%23348",
			wantContains: []string{
				"candidate-coderabbit",
				`href="/learnings?status=candidate&amp;project=alpha&amp;q=CodeRabbit&#43;%23348"`,
			},
			wantNotContain: []string{
				"active-coderabbit",
				"rejected-coderabbit",
				"active-gobin",
				"%25",
			},
		},
		{
			name:   "query matching no learnings renders empty state",
			target: "/learnings?status=all&q=nonexistent-term",
			wantContains: []string{
				"No matching learnings.",
				`name="q" value="nonexistent-term"`,
			},
			wantNotContain: []string{
				"active-coderabbit",
				"candidate-coderabbit",
			},
		},
	}

	for _, tc := range getCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			ui := webui.New(newSearchStore(), nil)
			req := httptest.NewRequest(http.MethodGet, tc.target, nil)
			if tc.hxRequest {
				req.Header.Set("HX-Request", "true")
			}
			rec := httptest.NewRecorder()
			ui.ServeHTTP(rec, req)
			if rec.Code != http.StatusOK {
				t.Fatalf("GET %s status = %d, want 200 (body=%s)", tc.target, rec.Code, rec.Body.String())
			}
			body := rec.Body.String()
			for _, w := range tc.wantContains {
				if !strings.Contains(body, w) {
					t.Fatalf("GET %s missing %q (body=%s)", tc.target, w, body)
				}
			}
			for _, nw := range tc.wantNotContain {
				if strings.Contains(body, nw) {
					t.Fatalf("GET %s unexpectedly contained %q (body=%s)", tc.target, nw, body)
				}
			}
		})
	}

	postCases := []struct {
		name           string
		target         string
		form           url.Values
		hxRequest      bool
		wantStatus     int
		wantLocation   string
		wantContains   []string
		wantNotContain []string
	}{
		{
			name:   "HTMX approve preserves search query filter",
			target: "/learnings/status",
			form: url.Values{
				"id":            {"candidate-coderabbit"},
				"status":        {"active"},
				"filter_status": {"all"},
				"q":             {"coderabbit"},
			},
			hxRequest:  true,
			wantStatus: http.StatusOK,
			wantContains: []string{
				"candidate-coderabbit",
				"active-coderabbit",
				`name="q" value="coderabbit"`,
				`href="/learnings?status=active&amp;q=coderabbit"`,
			},
			wantNotContain: []string{
				"active-gobin",
			},
		},
		{
			name:   "non-HTMX approve redirect preserves search query filter",
			target: "/learnings/status",
			form: url.Values{
				"id":             {"candidate-coderabbit"},
				"status":         {"active"},
				"filter_status":  {"candidate"},
				"filter_project": {"alpha"},
				"q":              {"coderabbit"},
			},
			wantStatus:   http.StatusSeeOther,
			wantLocation: "/learnings?status=candidate&project=alpha&q=coderabbit",
		},
		{
			name:   "non-HTMX project assignment redirect preserves search query filter",
			target: "/learnings/project",
			form: url.Values{
				"id":             {"candidate-coderabbit"},
				"project":        {"beta"},
				"filter_status":  {"all"},
				"filter_project": {"alpha"},
				"q":              {"coderabbit"},
			},
			wantStatus:   http.StatusSeeOther,
			wantLocation: "/learnings?status=all&project=alpha&q=coderabbit",
		},
	}

	for _, tc := range postCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			ui := webui.New(newSearchStore(), nil)
			req := httptest.NewRequest(http.MethodPost, tc.target, strings.NewReader(tc.form.Encode()))
			req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
			req.Header.Set("Sec-Fetch-Site", "same-origin")
			if tc.hxRequest {
				req.Header.Set("HX-Request", "true")
			}
			rec := httptest.NewRecorder()
			ui.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("POST %s status = %d, want %d (body=%s)", tc.target, rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantLocation != "" {
				if got := rec.Header().Get("Location"); got != tc.wantLocation {
					t.Fatalf("Location = %q, want %q", got, tc.wantLocation)
				}
			}
			body := rec.Body.String()
			for _, w := range tc.wantContains {
				if !strings.Contains(body, w) {
					t.Fatalf("POST %s missing %q (body=%s)", tc.target, w, body)
				}
			}
			for _, nw := range tc.wantNotContain {
				if strings.Contains(body, nw) {
					t.Fatalf("POST %s unexpectedly contained %q (body=%s)", tc.target, nw, body)
				}
			}
		})
	}
}

func TestWebUILearningLanguages(t *testing.T) {
	t.Parallel()

	newLangStore := func() *fakeStore {
		st := newFakeStore()
		st.learnings = []store.Learning{
			{
				ID:        "global-ste",
				Category:  "style",
				Title:     "Use STE",
				Content:   "Use short active-voice sentences.",
				Status:    "active",
				UpdatedAt: time.Date(2026, 12, 3, 0, 0, 0, 0, time.UTC),
			},
			{
				ID:        "go-named-structs",
				Category:  "engineering",
				Languages: []string{"go"},
				Title:     "Return named structs",
				Content:   "Avoid opaque callback returns.",
				Status:    "active",
				UpdatedAt: time.Date(2026, 12, 3, 0, 0, 0, 0, time.UTC),
			},
			{
				ID:        "rust-cand",
				Project:   "alpha",
				Category:  "engineering",
				Languages: []string{"rust"},
				Title:     "Avoid unwrap",
				Content:   "Propagate errors.",
				Status:    "candidate",
				UpdatedAt: time.Date(2026, 12, 3, 0, 0, 0, 0, time.UTC),
			},
			{
				ID:        "rejected-php",
				Category:  "engineering",
				Languages: []string{"php"},
				Title:     "Old PHP rule",
				Content:   "Rejected.",
				Status:    "rejected",
				UpdatedAt: time.Date(2026, 12, 3, 0, 0, 0, 0, time.UTC),
			},
		}
		return st
	}

	getCases := []struct {
		name           string
		target         string
		wantStatus     int
		wantContains   []string
		wantNotContain []string
	}{
		{
			name:       "filter by go shows go learning and preserves language in pill links",
			target:     "/learnings?status=active&language=go",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"go-named-structs",
				`action="/learnings/languages"`,
				`href="/learnings?status=candidate&amp;language=go"`,
				`<option value="go" selected>go</option>`,
			},
			wantNotContain: []string{
				"global-ste",
				"rust-cand",
			},
		},
		{
			name:       "filter by none shows language-agnostic learnings only",
			target:     "/learnings?status=active&language=none",
			wantStatus: http.StatusOK,
			wantContains: []string{
				"global-ste",
				`<option value="none" selected>No language</option>`,
			},
			wantNotContain: []string{
				"go-named-structs",
			},
		},
		{
			name:       "invalid language filter returns 400",
			target:     "/learnings?language=bad/lang",
			wantStatus: http.StatusBadRequest,
		},
	}

	for _, tc := range getCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			ui := webui.New(newLangStore(), nil)
			req := httptest.NewRequest(http.MethodGet, tc.target, nil)
			rec := httptest.NewRecorder()
			ui.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("GET %s status = %d, want %d (body=%s)", tc.target, rec.Code, tc.wantStatus, rec.Body.String())
			}
			body := rec.Body.String()
			for _, w := range tc.wantContains {
				if !strings.Contains(body, w) {
					t.Fatalf("GET %s missing %q (body=%s)", tc.target, w, body)
				}
			}
			for _, nw := range tc.wantNotContain {
				if strings.Contains(body, nw) {
					t.Fatalf("GET %s unexpectedly contained %q (body=%s)", tc.target, nw, body)
				}
			}
		})
	}

	postCases := []struct {
		name           string
		form           url.Values
		hxRequest      bool
		secFetchSite   string
		wantStatus     int
		wantLocation   string
		wantContains   []string
		wantNotContain []string
		wantID         string
		wantLangs      []string
	}{
		{
			name: "HTMX language update normalizes aliases and preserves language filter",
			form: url.Values{
				"id":              {"go-named-structs"},
				"languages":       {"Golang, c"},
				"filter_status":   {"active"},
				"filter_language": {"go"},
			},
			hxRequest:    true,
			secFetchSite: "same-origin",
			wantStatus:   http.StatusOK,
			wantContains: []string{
				"go-named-structs",
				`value="c,go"`,
			},
			wantID:    "go-named-structs",
			wantLangs: []string{"c", "go"},
		},
		{
			name: "non-HTMX clear languages redirects preserving filters",
			form: url.Values{
				"id":              {"rust-cand"},
				"languages":       {""},
				"filter_status":   {"candidate"},
				"filter_language": {"rust"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusSeeOther,
			wantLocation: "/learnings?status=candidate&language=rust",
			wantID:       "rust-cand",
			wantLangs:    []string{},
		},
		{
			name: "invalid language token rejected with 400",
			form: url.Values{
				"id":        {"go-named-structs"},
				"languages": {"go, bad/lang"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusBadRequest,
			wantID:       "go-named-structs",
			wantLangs:    []string{"go"},
		},
		{
			name: "rejected learning cannot edit languages and returns 409",
			form: url.Values{
				"id":        {"rejected-php"},
				"languages": {"go"},
			},
			secFetchSite: "same-origin",
			wantStatus:   http.StatusConflict,
			wantID:       "rejected-php",
			wantLangs:    []string{"php"},
		},
		{
			name: "cross-site language POST rejected with 403",
			form: url.Values{
				"id":        {"go-named-structs"},
				"languages": {"rust"},
			},
			secFetchSite: "cross-site",
			wantStatus:   http.StatusForbidden,
			wantID:       "go-named-structs",
			wantLangs:    []string{"go"},
		},
	}

	for _, tc := range postCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			st := newLangStore()
			ui := webui.New(st, nil)
			req := httptest.NewRequest(http.MethodPost, "/learnings/languages", strings.NewReader(tc.form.Encode()))
			req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
			if tc.hxRequest {
				req.Header.Set("HX-Request", "true")
			}
			if tc.secFetchSite != "" {
				req.Header.Set("Sec-Fetch-Site", tc.secFetchSite)
			}
			rec := httptest.NewRecorder()
			ui.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("POST /learnings/languages status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantLocation != "" {
				if got := rec.Header().Get("Location"); got != tc.wantLocation {
					t.Fatalf("Location = %q, want %q", got, tc.wantLocation)
				}
			}
			body := rec.Body.String()
			for _, w := range tc.wantContains {
				if !strings.Contains(body, w) {
					t.Fatalf("response missing %q (body=%s)", w, body)
				}
			}
			for _, nw := range tc.wantNotContain {
				if strings.Contains(body, nw) {
					t.Fatalf("response unexpectedly contained %q (body=%s)", nw, body)
				}
			}
			if tc.wantID != "" {
				got, err := st.GetLearning(t.Context(), tc.wantID)
				if err != nil {
					t.Fatalf("GetLearning(%q): %v", tc.wantID, err)
				}
				if !slices.Equal(got.Languages, tc.wantLangs) {
					t.Fatalf("stored languages for %q = %v, want %v", tc.wantID, got.Languages, tc.wantLangs)
				}
			}
		})
	}
}
