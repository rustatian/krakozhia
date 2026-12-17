package server

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"maps"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/store"
)

const uiResourceEmbedTimeout = 5 * time.Second

type uiStore interface {
	Stats(ctx context.Context) (store.StoreStats, error)
	ResolveProjectAlias(ctx context.Context, project string) (string, error)
	ListProjectSummaries(ctx context.Context) ([]store.ProjectSummary, error)
	ListDocuments(ctx context.Context, project, docType string, limit int) ([]store.Document, error)
	GetDocument(ctx context.Context, id string, revision int) (store.Document, error)
	ListChunks(ctx context.Context, docID string) ([]store.Chunk, error)
	ListNotes(ctx context.Context, project, noteType string, limit int) ([]store.Note, error)
	GetNote(ctx context.Context, id string) (store.Note, error)
	QueryBenchmarks(ctx context.Context, filter store.BenchmarkFilter) ([]store.Benchmark, error)
	GetProjectBrief(ctx context.Context, project string) (store.ProjectBrief, error)
	ListRecordLinks(ctx context.Context, targetKind, targetID string) ([]store.RecordLink, error)
	ListReposForProject(ctx context.Context, project string) ([]store.GitHubRepo, error)
	ListGitHubItems(ctx context.Context, filter store.GitHubItemFilter) ([]store.GitHubItem, error)
	ListEnrichmentJobs(ctx context.Context, filter store.EnrichmentJobFilter) ([]store.EnrichmentJob, error)
	JobStats(ctx context.Context, project string) (map[string]int64, error)
	GetGlobalInstructions(ctx context.Context, revision int) (store.GlobalInstructions, error)
	ListLearnings(ctx context.Context, filter store.LearningFilter) ([]store.Learning, error)
	GetLearning(ctx context.Context, id string) (store.Learning, error)
	UpdateLearningStatus(ctx context.Context, id string, status store.LearningStatus) (store.Learning, error)
	UpdateLearningProject(ctx context.Context, id, project string) (store.Learning, error)
	UpdateLearningLanguages(ctx context.Context, id string, languages []string) (store.Learning, error)
	ListLearningLanguages(ctx context.Context) ([]string, error)
	FindSimilarLearningsBatch(ctx context.Context, ids []string, maxDistance float64, perIDLimit int, targetStatuses ...store.LearningStatus) (map[string][]store.SimilarLearningRef, error)
	ConsolidateLearnings(ctx context.Context, in *store.ConsolidateLearningsInput) (store.ConsolidateLearningsResult, error)
	ListResources(ctx context.Context, filter *store.ResourceFilter) ([]store.Resource, error)
	GetResource(ctx context.Context, id string) (store.Resource, error)
	SaveResource(ctx context.Context, in *store.SaveResourceInput) (store.Resource, error)
	DeleteResource(ctx context.Context, id string) error
	ListResourceLanguages(ctx context.Context) ([]string, error)
	ListResourceTopics(ctx context.Context) ([]string, error)
	ListReviews(ctx context.Context, filter *store.ReviewFilter) ([]store.ReviewSummary, error)
	ListTutorials(ctx context.Context, filter *store.TutorialFilter) ([]store.TutorialSummary, error)
}

type uiInference interface {
	EmbedDocument(ctx context.Context, text string) ([]float32, error)
	ChatJSON(ctx context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error)
}

type uiAPI struct {
	store   uiStore
	inf     uiInference
	handler http.Handler
}

func newUIAPI(st uiStore, inf uiInference) *uiAPI {
	mux := http.NewServeMux()
	api := &uiAPI{
		store:   st,
		inf:     inf,
		handler: http.NewCrossOriginProtection().Handler(mux),
	}
	mux.HandleFunc("GET /ui/api/projects", api.handleProjects)
	mux.HandleFunc("GET /ui/api/projects/{project}", api.handleProject)
	mux.HandleFunc("GET /ui/api/document", api.handleDocument)
	mux.HandleFunc("GET /ui/api/note", api.handleNote)
	mux.HandleFunc("GET /ui/api/jobs", api.handleJobs)
	mux.HandleFunc("GET /ui/api/instructions", api.handleInstructions)
	mux.HandleFunc("GET /ui/api/learnings", api.handleLearnings)
	mux.HandleFunc("POST /ui/api/learnings/status", api.handleLearningStatus)
	mux.HandleFunc("POST /ui/api/learnings/project", api.handleLearningProject)
	mux.HandleFunc("POST /ui/api/learnings/languages", api.handleLearningLanguages)
	mux.HandleFunc("POST /ui/api/learnings/merge/draft", api.handleLearningMergeDraft)
	mux.HandleFunc("POST /ui/api/learnings/merge/apply", api.handleLearningMergeApply)
	mux.HandleFunc("GET /ui/api/resources", api.handleResources)
	mux.HandleFunc("POST /ui/api/resources", api.handleResourceSave)
	mux.HandleFunc("DELETE /ui/api/resources/{id}", api.handleResourceDelete)
	return api
}

func (a *uiAPI) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	a.handler.ServeHTTP(w, r)
}

type uiStatsDTO struct {
	Documents          int64            `json:"documents"`
	Chunks             int64            `json:"chunks"`
	Notes              int64            `json:"notes"`
	Benchmarks         int64            `json:"benchmarks"`
	GitHubRepos        int64            `json:"github_repos"`
	GitHubItems        int64            `json:"github_items"`
	Learnings          int64            `json:"learnings"`
	CandidateLearnings int64            `json:"candidate_learnings"`
	Resources          int64            `json:"resources"`
	Reviews            int64            `json:"reviews"`
	ActiveJobs         int64            `json:"active_jobs"`
	JobsByStatus       map[string]int64 `json:"jobs_by_status"`
}

func toUIStatsDTO(st store.StoreStats) uiStatsDTO {
	byStatus := st.JobsByStatus
	if byStatus == nil {
		byStatus = map[string]int64{}
	}
	return uiStatsDTO{
		Documents:          st.Documents,
		Chunks:             st.Chunks,
		Notes:              st.Notes,
		Benchmarks:         st.Benchmarks,
		GitHubRepos:        st.GitHubRepos,
		GitHubItems:        st.GitHubItems,
		Learnings:          st.Learnings,
		CandidateLearnings: st.CandidateLearnings,
		Resources:          st.Resources,
		Reviews:            st.Reviews,
		ActiveJobs:         byStatus["running"] + byStatus["pending"],
		JobsByStatus:       byStatus,
	}
}

func normalizeUIJobStatus(raw string) string {
	trimmed := strings.TrimSpace(raw)
	switch trimmed {
	case "running", "pending", "failed", "done":
		return trimmed
	default:
		return ""
	}
}

func normalizeUILearningStatusFilter(raw string) (string, store.LearningStatus) {
	trimmed := cmp.Or(strings.TrimSpace(raw), string(store.LearningStatusActive))
	if trimmed == "all" {
		return "all", ""
	}
	status := store.LearningStatus(trimmed)
	if err := store.ValidateLearningStatus(status); err != nil {
		return string(store.LearningStatusActive), store.LearningStatusActive
	}
	return trimmed, status
}

func (a *uiAPI) resolveProjectFilter(ctx context.Context, raw string) (viewProject, filterProject string, generalOnly bool, err error) {
	p := strings.TrimSpace(raw)
	switch {
	case p == "" || strings.EqualFold(p, "all"):
		return "", "", false, nil
	case strings.EqualFold(p, "general"):
		return "general", "", true, nil
	default:
		canonical, err := a.store.ResolveProjectAlias(ctx, p)
		if err != nil {
			return "", "", false, err
		}
		if canonical == "" || strings.EqualFold(canonical, "general") {
			return "general", "", true, nil
		}
		return canonical, canonical, false, nil
	}
}

func resolveUILanguageFilter(raw string) (viewLang string, filterLangs []string, agnosticOnly bool, err error) {
	lang := strings.TrimSpace(raw)
	switch {
	case lang == "" || strings.EqualFold(lang, "all"):
		return "", nil, false, nil
	case strings.EqualFold(lang, "none"):
		return "none", nil, true, nil
	default:
		normalized, err := store.NormalizeLearningLanguage(lang)
		if err != nil {
			return "", nil, false, err
		}
		return normalized, []string{normalized}, false, nil
	}
}

func resolveUITopicFilter(raw string) (viewTopic string, filterTopics []string, err error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" || strings.EqualFold(trimmed, "all") {
		return "", nil, nil
	}
	canonical, err := store.NormalizeResourceTopic(trimmed)
	if err != nil {
		return "", nil, err
	}
	return canonical, []string{canonical}, nil
}

func (a *uiAPI) handleProjects(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	query := strings.TrimSpace(r.URL.Query().Get("q"))
	allProjects, err := a.store.ListProjectSummaries(ctx)
	if err != nil {
		writeError(w, err)
		return
	}
	filtered := allProjects
	if query != "" {
		needle := strings.ToLower(query)
		filtered = make([]store.ProjectSummary, 0, len(allProjects))
		for _, p := range allProjects {
			if strings.Contains(strings.ToLower(p.Project), needle) {
				filtered = append(filtered, p)
			}
		}
	}
	if filtered == nil {
		filtered = []store.ProjectSummary{}
	}
	stats, err := a.store.Stats(ctx)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"query":          query,
		"stats":          toUIStatsDTO(stats),
		"total_projects": len(allProjects),
		"projects":       filtered,
	})
}

func (a *uiAPI) handleProject(w http.ResponseWriter, r *http.Request) {
	requested := strings.TrimSpace(r.PathValue("project"))
	if requested == "" {
		writeError(w, store.ErrNotFound)
		return
	}
	ctx := r.Context()
	project, err := a.store.ResolveProjectAlias(ctx, requested)
	if err != nil {
		writeError(w, err)
		return
	}
	if project == "" {
		writeError(w, store.ErrNotFound)
		return
	}

	q := r.URL.Query()
	docType := strings.TrimSpace(q.Get("type"))
	jobStatus := normalizeUIJobStatus(q.Get("status"))

	var brief *store.ProjectBrief
	if b, err := a.store.GetProjectBrief(ctx, project); err == nil {
		brief = &b
	} else if !errors.Is(err, store.ErrNotFound) {
		writeError(w, err)
		return
	}
	allDocs, err := a.store.ListDocuments(ctx, project, "", 100)
	if err != nil {
		writeError(w, err)
		return
	}
	docs := allDocs
	if docType != "" {
		docs, err = a.store.ListDocuments(ctx, project, docType, 100)
		if err != nil {
			writeError(w, err)
			return
		}
	}
	notes, err := a.store.ListNotes(ctx, project, "", 100)
	if err != nil {
		writeError(w, err)
		return
	}
	benchmarks, err := a.store.QueryBenchmarks(ctx, store.BenchmarkFilter{Project: project, LatestOnly: true, Limit: 30})
	if err != nil {
		writeError(w, err)
		return
	}
	resources, err := a.store.ListResources(ctx, &store.ResourceFilter{Project: project, Limit: 100})
	if err != nil {
		writeError(w, err)
		return
	}
	reviews, err := a.store.ListReviews(ctx, &store.ReviewFilter{Project: project, Status: "all", Limit: 50})
	if err != nil {
		writeError(w, err)
		return
	}
	tutorials, err := a.store.ListTutorials(ctx, &store.TutorialFilter{Project: project, Status: "all", Limit: 50})
	if err != nil {
		writeError(w, err)
		return
	}
	repos, err := a.store.ListReposForProject(ctx, project)
	if err != nil {
		writeError(w, err)
		return
	}
	ghItems, err := a.store.ListGitHubItems(ctx, store.GitHubItemFilter{Project: project, State: "open", Limit: 50})
	if err != nil {
		writeError(w, err)
		return
	}
	jobCounts, err := a.store.JobStats(ctx, project)
	if err != nil {
		writeError(w, err)
		return
	}
	jobs, err := a.store.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
		Project: project,
		Status:  jobStatus,
		Limit:   100,
	})
	if err != nil {
		writeError(w, err)
		return
	}

	totalJobs := jobCounts["running"] + jobCounts["pending"] + jobCounts["failed"] + jobCounts["done"]
	if brief == nil && len(allDocs) == 0 && len(notes) == 0 && len(benchmarks) == 0 && len(resources) == 0 && len(reviews) == 0 && len(tutorials) == 0 && len(repos) == 0 && len(ghItems) == 0 && totalJobs == 0 {
		writeError(w, store.ErrNotFound)
		return
	}

	writeJSON(w, http.StatusOK, map[string]any{
		"project":           project,
		"requested_project": requested,
		"brief":             brief,
		"documents":         nonNilSlice(docs),
		"doc_count":         len(allDocs),
		"doc_type":          docType,
		"doc_types":         []string{"chat", "spec", "plan", "report", "roadmap", "decision", "guide"},
		"notes":             nonNilSlice(notes),
		"benchmarks":        nonNilSlice(benchmarks),
		"resources":         nonNilSlice(resources),
		"reviews":           nonNilSlice(reviews),
		"tutorials":         nonNilSlice(tutorials),
		"github_repos":      nonNilSlice(repos),
		"github_items":      nonNilSlice(ghItems),
		"jobs":              nonNilSlice(jobs),
		"job_status":        jobStatus,
		"job_counts":        jobCounts,
		"rendered_at":       time.Now().UTC(),
	})
}

func (a *uiAPI) handleDocument(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if id == "" {
		writeError(w, badRequestError{msg: "id is required"})
		return
	}
	rev := 0
	if raw := strings.TrimSpace(r.URL.Query().Get("revision")); raw != "" {
		rev, _ = strconv.Atoi(raw)
	}
	ctx := r.Context()
	doc, err := a.store.GetDocument(ctx, id, rev)
	if err != nil {
		writeError(w, err)
		return
	}
	var chunks []store.Chunk
	if doc.Revision == doc.CurrentRevision {
		chunks, err = a.store.ListChunks(ctx, doc.ID)
		if err != nil {
			writeError(w, err)
			return
		}
	} else {
		sections := chunk.Split(doc.ContentMD, doc.Title)
		chunks = make([]store.Chunk, len(sections))
		for i, sec := range sections {
			chunks[i] = store.Chunk{
				ID:           fmt.Sprintf("%s#%d", doc.ID, sec.Index),
				DocumentID:   doc.ID,
				SectionIndex: sec.Index,
				HeadingPath:  sec.HeadingPath,
				Content:      sec.Content,
				UpdatedAt:    doc.UpdatedAt,
			}
		}
	}
	links, err := a.store.ListRecordLinks(ctx, "doc", doc.ID)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"document": doc,
		"chunks":   nonNilSlice(chunks),
		"links":    nonNilSlice(links),
	})
}

func (a *uiAPI) handleNote(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if id == "" {
		writeError(w, badRequestError{msg: "id is required"})
		return
	}
	note, err := a.store.GetNote(r.Context(), id)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"note": note})
}

func (a *uiAPI) handleJobs(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	status := normalizeUIJobStatus(q.Get("status"))
	project := strings.TrimSpace(q.Get("project"))
	ctx := r.Context()
	counts, err := a.store.JobStats(ctx, project)
	if err != nil {
		writeError(w, err)
		return
	}
	jobs, err := a.store.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
		Project: project,
		Status:  status,
		Limit:   100,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"status":      status,
		"project":     project,
		"job_counts":  counts,
		"jobs":        nonNilSlice(jobs),
		"rendered_at": time.Now().UTC(),
	})
}

func (a *uiAPI) handleInstructions(w http.ResponseWriter, r *http.Request) {
	rev := 0
	if raw := strings.TrimSpace(r.URL.Query().Get("revision")); raw != "" {
		rev, _ = strconv.Atoi(raw)
	}
	gi, err := a.store.GetGlobalInstructions(r.Context(), rev)
	if errors.Is(err, store.ErrNotFound) {
		if rev > 0 {
			writeError(w, err)
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"instructions": nil})
		return
	}
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"instructions": &gi})
}

type uiLearningsResponse struct {
	Status    string                                `json:"status"`
	Project   string                                `json:"project"`
	Projects  []string                              `json:"projects"`
	Language  string                                `json:"language"`
	Languages []string                              `json:"languages"`
	Category  string                                `json:"category"`
	Query     string                                `json:"query"`
	Learnings []store.Learning                      `json:"learnings"`
	Overlaps  map[string][]store.SimilarLearningRef `json:"overlaps"`
}

func (a *uiAPI) handleLearnings(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	q := r.URL.Query()
	category := strings.TrimSpace(q.Get("category"))
	query := strings.TrimSpace(q.Get("q"))
	viewStatus, filterStatus := normalizeUILearningStatusFilter(q.Get("status"))

	viewProject, filterProject, generalOnly, err := a.resolveProjectFilter(ctx, q.Get("project"))
	if err != nil {
		writeError(w, err)
		return
	}
	viewLang, filterLangs, agnosticOnly, err := resolveUILanguageFilter(q.Get("language"))
	if err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}

	rows, err := a.store.ListLearnings(ctx, store.LearningFilter{
		Category:             category,
		Status:               filterStatus,
		Project:              filterProject,
		Languages:            filterLangs,
		Query:                query,
		GeneralOnly:          generalOnly,
		LanguageAgnosticOnly: agnosticOnly,
		Limit:                200,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	summaries, err := a.store.ListProjectSummaries(ctx)
	if err != nil {
		writeError(w, err)
		return
	}
	storedLanguages, err := a.store.ListLearningLanguages(ctx)
	if err != nil {
		writeError(w, err)
		return
	}

	projects := collectDistinctProjects(summaries, rows, nil, filterProject)
	languages := slices.Clone(storedLanguages)
	if viewLang != "" && viewLang != "none" {
		languages = append(languages, viewLang)
	}
	slices.Sort(languages)
	languages = slices.Compact(languages)

	var candIDs, activeIDs []string
	for i := range rows {
		l := &rows[i]
		switch l.Status {
		case store.LearningStatusCandidate:
			candIDs = append(candIDs, l.ID)
		case store.LearningStatusActive:
			activeIDs = append(activeIDs, l.ID)
		case store.LearningStatusPromoted, store.LearningStatusArchived, store.LearningStatusRejected:
			// Overlap badges are computed only for candidate and active learnings.
		}
	}
	overlaps := map[string][]store.SimilarLearningRef{}
	if len(candIDs) > 0 {
		found, err := a.store.FindSimilarLearningsBatch(ctx, candIDs, store.LearningOverlapMaxDistance, 2)
		if err != nil {
			writeError(w, err)
			return
		}
		maps.Copy(overlaps, found)
	}
	if len(activeIDs) > 0 {
		found, err := a.store.FindSimilarLearningsBatch(ctx, activeIDs, store.LearningOverlapMaxDistance, 2, store.LearningStatusActive, store.LearningStatusCandidate)
		if err != nil {
			writeError(w, err)
			return
		}
		maps.Copy(overlaps, found)
	}

	writeJSON(w, http.StatusOK, uiLearningsResponse{
		Status:    viewStatus,
		Project:   viewProject,
		Projects:  nonNilSlice(projects),
		Language:  viewLang,
		Languages: nonNilSlice(languages),
		Category:  category,
		Query:     query,
		Learnings: nonNilSlice(rows),
		Overlaps:  overlaps,
	})
}

func (a *uiAPI) handleLearningStatus(w http.ResponseWriter, r *http.Request) {
	var req struct {
		ID     string               `json:"id"`
		Status store.LearningStatus `json:"status"`
	}
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	id := strings.TrimSpace(req.ID)
	status := req.Status.TrimSpace()
	if id == "" || (status != store.LearningStatusActive && status != store.LearningStatusRejected && status != store.LearningStatusArchived) {
		writeError(w, badRequestError{msg: "id and status (active, archived, or rejected) are required"})
		return
	}
	ctx := r.Context()
	current, err := a.store.GetLearning(ctx, id)
	if err != nil {
		writeError(w, err)
		return
	}
	if err := validateLearningStatusTransition(current.Status, status); err != nil {
		writeError(w, err)
		return
	}
	updated, err := a.store.UpdateLearningStatus(ctx, id, status)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, updated)
}

func (a *uiAPI) handleLearningProject(w http.ResponseWriter, r *http.Request) {
	var req struct {
		ID      string `json:"id"`
		Project string `json:"project"`
	}
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	id := strings.TrimSpace(req.ID)
	if id == "" {
		writeError(w, badRequestError{msg: "id is required"})
		return
	}
	project, err := store.NormalizeLearningProject(req.Project)
	if err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}
	ctx := r.Context()
	current, err := a.store.GetLearning(ctx, id)
	if err != nil {
		writeError(w, err)
		return
	}
	if current.Status != store.LearningStatusCandidate && current.Status != store.LearningStatusActive {
		writeError(w, fmt.Errorf("only candidate or active learnings can change project: %w", store.ErrConflict))
		return
	}
	updated, err := a.store.UpdateLearningProject(ctx, id, project)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, updated)
}

func (a *uiAPI) handleLearningLanguages(w http.ResponseWriter, r *http.Request) {
	var req struct {
		ID        string   `json:"id"`
		Languages []string `json:"languages"`
	}
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	id := strings.TrimSpace(req.ID)
	if id == "" {
		writeError(w, badRequestError{msg: "id is required"})
		return
	}
	langs, err := store.NormalizeLearningLanguages(req.Languages)
	if err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}
	ctx := r.Context()
	current, err := a.store.GetLearning(ctx, id)
	if err != nil {
		writeError(w, err)
		return
	}
	if current.Status != store.LearningStatusCandidate && current.Status != store.LearningStatusActive {
		writeError(w, fmt.Errorf("only candidate or active learnings can change languages: %w", store.ErrConflict))
		return
	}
	updated, err := a.store.UpdateLearningLanguages(ctx, id, langs)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, updated)
}

func (a *uiAPI) handleResources(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	q := r.URL.Query()
	query := strings.TrimSpace(q.Get("q"))

	viewProject, filterProject, generalOnly, err := a.resolveProjectFilter(ctx, q.Get("project"))
	if err != nil {
		writeError(w, err)
		return
	}
	viewLang, filterLangs, agnosticOnly, err := resolveUILanguageFilter(q.Get("language"))
	if err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}
	viewTopic, filterTopics, err := resolveUITopicFilter(q.Get("topic"))
	if err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}

	rows, err := a.store.ListResources(ctx, &store.ResourceFilter{
		Project:              filterProject,
		GeneralOnly:          generalOnly,
		Languages:            filterLangs,
		LanguageAgnosticOnly: agnosticOnly,
		Topics:               filterTopics,
		Query:                query,
		Limit:                500,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	summaries, err := a.store.ListProjectSummaries(ctx)
	if err != nil {
		writeError(w, err)
		return
	}
	storedLanguages, err := a.store.ListResourceLanguages(ctx)
	if err != nil {
		writeError(w, err)
		return
	}
	storedTopics, err := a.store.ListResourceTopics(ctx)
	if err != nil {
		writeError(w, err)
		return
	}

	projects := collectDistinctProjects(summaries, nil, rows, viewProject)
	languages := slices.Clone(storedLanguages)
	if viewLang != "" && viewLang != "none" {
		languages = append(languages, viewLang)
	}
	slices.Sort(languages)
	languages = slices.Compact(languages)

	topics := slices.Clone(storedTopics)
	if viewTopic != "" {
		topics = append(topics, viewTopic)
	}
	slices.Sort(topics)
	topics = slices.Compact(topics)

	writeJSON(w, http.StatusOK, map[string]any{
		"project":   viewProject,
		"projects":  nonNilSlice(projects),
		"language":  viewLang,
		"languages": nonNilSlice(languages),
		"topic":     viewTopic,
		"topics":    nonNilSlice(topics),
		"query":     query,
		"resources": nonNilSlice(rows),
	})
}

func validateLearningStatusTransition(current, next store.LearningStatus) error {
	allowed := (current == store.LearningStatusCandidate && (next == store.LearningStatusActive || next == store.LearningStatusRejected)) ||
		(current == store.LearningStatusActive && (next == store.LearningStatusArchived || next == store.LearningStatusRejected))
	if !allowed {
		return fmt.Errorf("invalid learning status transition: %w", store.ErrConflict)
	}
	return nil
}

func pickUniqueResourceID(ctx context.Context, st interface {
	GetResource(ctx context.Context, id string) (store.Resource, error)
}, base, normURL string) (string, error) {
	const maxSuffix = 100
	for n := 1; n <= maxSuffix; n++ {
		candidate := base
		if n > 1 {
			candidate = fmt.Sprintf("%s-%d", base, n)
		}
		existing, err := st.GetResource(ctx, candidate)
		if errors.Is(err, store.ErrNotFound) {
			return candidate, nil
		}
		if err != nil {
			return "", err
		}
		if existing.URL == normURL {
			return candidate, nil
		}
	}
	return fmt.Sprintf("%s-%d", base, time.Now().UTC().Unix()), nil
}

func (a *uiAPI) pickUniqueResourceID(ctx context.Context, base, normURL string) (string, error) {
	return pickUniqueResourceID(ctx, a.store, base, normURL)
}

func (a *uiAPI) handleResourceSave(w http.ResponseWriter, r *http.Request) {
	var req struct {
		ID         string   `json:"id"`
		Project    string   `json:"project"`
		Languages  []string `json:"languages"`
		Topics     []string `json:"topics"`
		Title      string   `json:"title"`
		URL        string   `json:"url"`
		WhenToRead string   `json:"when_to_read"`
		Notes      string   `json:"notes"`
	}
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	langs, err := store.NormalizeLearningLanguages(req.Languages)
	if err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}
	topics, err := store.NormalizeResourceTopics(req.Topics)
	if err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}
	rawTitle := strings.TrimSpace(req.Title)
	rawURL := strings.TrimSpace(req.URL)
	id := strings.TrimSpace(req.ID)
	if id == "" && rawTitle != "" && rawURL != "" {
		normURL, urlErr := store.NormalizeResourceURL(rawURL)
		if urlErr != nil {
			writeError(w, badRequestError{msg: urlErr.Error()})
			return
		}
		picked, pickErr := a.pickUniqueResourceID(r.Context(), store.SlugifyResourceID(rawTitle, normURL), normURL)
		if pickErr != nil {
			writeError(w, pickErr)
			return
		}
		id = picked
	}

	in := store.SaveResourceInput{
		ID:          id,
		Project:     req.Project,
		Languages:   langs,
		Topics:      topics,
		Title:       rawTitle,
		URL:         rawURL,
		WhenToRead:  req.WhenToRead,
		Notes:       req.Notes,
		SourceAgent: "webui",
	}
	if err := store.ValidateResourceInput(&in); err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}
	if err := store.CheckResourceSecrets(&in); err != nil {
		writeError(w, err)
		return
	}
	if a.inf != nil {
		embedCtx, cancel := context.WithTimeout(r.Context(), uiResourceEmbedTimeout)
		embedText := store.ResourceEmbedText(in.Title, langs, topics, in.WhenToRead, in.Notes)
		if vec, embedErr := a.inf.EmbedDocument(embedCtx, embedText); embedErr == nil {
			in.Embedding = vec
		}
		cancel()
	}

	saved, err := a.store.SaveResource(r.Context(), &in)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, saved)
}

func (a *uiAPI) handleResourceDelete(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	if id == "" {
		writeError(w, badRequestError{msg: "id is required"})
		return
	}
	if err := a.store.DeleteResource(r.Context(), id); err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"deleted": id})
}

func collectDistinctProjects(summaries []store.ProjectSummary, learnings []store.Learning, resources []store.Resource, extra string) []string {
	projects := make([]string, 0, len(summaries)+len(learnings)+len(resources)+1)
	add := func(raw string) {
		p := strings.TrimSpace(raw)
		if p != "" && !strings.EqualFold(p, "general") {
			projects = append(projects, p)
		}
	}
	for _, s := range summaries {
		add(s.Project)
	}
	for i := range learnings {
		add(learnings[i].Project)
	}
	for i := range resources {
		add(resources[i].Project)
	}
	add(extra)
	slices.Sort(projects)
	return slices.Compact(projects)
}

func nonNilSlice[T any](s []T) []T {
	if s == nil {
		return []T{}
	}
	return s
}
