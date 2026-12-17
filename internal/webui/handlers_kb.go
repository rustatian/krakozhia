package webui

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"html"
	"net/http"
	"net/url"
	"slices"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/store"
)

func (h *Handler) registerKBRoutes() {
	h.mux.HandleFunc("GET /{$}", h.handleProjectsPage)
	h.mux.HandleFunc("GET /projects", h.handleProjectsPage)
	h.mux.HandleFunc("GET /projects/{project}", h.handleProjectDetailPage)
	h.mux.HandleFunc("GET /documents/{id}", h.handleDocumentPage)
	h.mux.HandleFunc("GET /notes/{id}", h.handleNotePage)
	h.mux.HandleFunc("GET /learnings", h.handleLearningsPage)
	h.mux.HandleFunc("GET /resources", h.handleResourcesPage)
	h.mux.HandleFunc("GET /instructions", h.handleInstructionsPage)
	h.mux.HandleFunc("GET /prompts", h.handlePromptsPage)
	h.mux.HandleFunc("GET /jobs", h.handleJobsPage)

	h.mux.HandleFunc("POST /ui/htmx/search", h.handleHTMXSearch)
	h.mux.HandleFunc("POST /ui/htmx/instructions", h.handleHTMXSaveInstructions)
	h.mux.HandleFunc("POST /ui/htmx/learnings", h.handleHTMXCreateLearning)
	h.mux.HandleFunc("POST /ui/htmx/learnings/{id}/status", h.handleHTMXLearningStatus)
	h.mux.HandleFunc("POST /ui/htmx/learnings/{id}/meta", h.handleHTMXLearningMeta)
	h.mux.HandleFunc("DELETE /ui/htmx/learnings/{id}", h.handleHTMXDeleteLearning)
	h.mux.HandleFunc("POST /ui/htmx/learnings/merge-draft", h.handleHTMXMergeLearningsDraft)
	h.mux.HandleFunc("POST /ui/htmx/learnings/merge-apply", h.handleHTMXMergeLearningsApply)
	h.mux.HandleFunc("POST /ui/htmx/resources", h.handleHTMXSaveResource)
	h.mux.HandleFunc("DELETE /ui/htmx/resources/{id}", h.handleHTMXDeleteResource)
	h.mux.HandleFunc("GET /ui/htmx/jobs/table", h.handleHTMXJobsTable)
}

func (h *Handler) pageMeta(title, activeNav string, crumbs []Breadcrumb) PageMeta {
	return PageMeta{
		Title:       title,
		ActiveNav:   activeNav,
		Breadcrumbs: crumbs,
		Assets:      h.assets,
	}
}

func ensureProjectOption(projects []string, current string) []string {
	if current == "" || slices.Contains(projects, current) {
		return projects
	}
	out := make([]string, 0, len(projects)+1)
	out = append(out, projects...)
	out = append(out, current)
	slices.Sort(out)
	return out
}

func (h *Handler) listProjectNames(ctx context.Context) []string {
	seen := make(map[string]struct{})
	var out []string
	add := func(p string) {
		if p == "" {
			return
		}
		if _, ok := seen[p]; !ok {
			seen[p] = struct{}{}
			out = append(out, p)
		}
	}
	if summaries, err := h.actions.Store.ListProjectSummaries(ctx); err == nil {
		for _, s := range summaries {
			add(s.Project)
		}
	}
	if lProjects, err := h.actions.Store.ListLearningProjects(ctx); err == nil {
		for _, p := range lProjects {
			add(p)
		}
	}
	slices.Sort(out)
	return out
}

func (h *Handler) handleProjectsPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	stats, err := h.actions.Store.Stats(ctx)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	projects, err := h.actions.Store.ListProjectSummaries(ctx)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	meta := h.pageMeta("Projects", "projects", []Breadcrumb{{Label: "Projects", Href: "/projects"}})
	renderOK(w, r, ProjectsPage(meta, stats, projects, time.Now().UTC()))
}

func (h *Handler) handleProjectDetailPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	project := strings.TrimSpace(r.PathValue("project"))
	if resolved, err := h.actions.Store.ResolveProjectAlias(ctx, project); err == nil && resolved != "" {
		project = resolved
	}

	var briefPtr *store.ProjectBrief
	if brief, err := h.actions.Store.GetProjectBrief(ctx, project); err == nil {
		briefPtr = &brief
	} else if !errors.Is(err, store.ErrNotFound) {
		writeHTMXError(w, err)
		return
	}
	docs, err := h.actions.Store.ListDocuments(ctx, project, "", 100)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	notes, err := h.actions.Store.ListNotes(ctx, project, "", 100)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	benches, err := h.actions.Store.QueryBenchmarks(ctx, store.BenchmarkFilter{Project: project, LatestOnly: true, Limit: 30})
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	repos, err := h.actions.Store.ListReposForProject(ctx, project)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	ghItems, err := h.actions.Store.ListGitHubItems(ctx, store.GitHubItemFilter{Project: project, State: "open", Limit: 50})
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	reviews, err := h.actions.Store.ListReviews(ctx, &store.ReviewFilter{Project: project, Status: "all", Limit: 50})
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	tutorials, err := h.actions.Store.ListTutorials(ctx, &store.TutorialFilter{Project: project, Limit: 50})
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	resources, err := h.actions.Store.ListResources(ctx, &store.ResourceFilter{Project: project, Limit: 50})
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	jobs, err := h.actions.Store.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Project: project, Limit: 25})
	if err != nil {
		writeHTMXError(w, err)
		return
	}

	if briefPtr == nil && len(docs) == 0 && len(notes) == 0 && len(benches) == 0 &&
		len(repos) == 0 && len(ghItems) == 0 && len(reviews) == 0 &&
		len(tutorials) == 0 && len(resources) == 0 && len(jobs) == 0 {
		writeHTMXError(w, fmt.Errorf("%w: project %q not found", store.ErrNotFound, project))
		return
	}

	data := ProjectDetailData{
		Project:     project,
		Brief:       briefPtr,
		Documents:   docs,
		Notes:       notes,
		Benchmarks:  benches,
		Repos:       repos,
		GitHubItems: ghItems,
		Reviews:     reviews,
		Tutorials:   tutorials,
		Resources:   resources,
		Jobs:        jobs,
		Now:         time.Now().UTC(),
	}
	meta := h.pageMeta(project, "projects", []Breadcrumb{
		{Label: "Projects", Href: "/projects"},
		{Label: project},
	})
	renderOK(w, r, ProjectDetailPage(meta, data))
}

func (h *Handler) handleDocumentPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	id := strings.TrimSpace(r.PathValue("id"))
	rev := parseIntQuery(r, "revision")
	doc, err := h.actions.Store.GetDocument(ctx, id, rev)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	chunkCount := 0
	if doc.Revision == doc.CurrentRevision {
		if chunks, err := h.actions.Store.ListChunks(ctx, doc.ID); err == nil {
			chunkCount = len(chunks)
		}
	} else {
		chunkCount = len(chunk.Split(doc.ContentMD, doc.Title))
	}
	links, _ := h.actions.Store.ListRecordLinks(ctx, "doc", doc.ID)
	meta := h.pageMeta(doc.Title, "projects", []Breadcrumb{
		{Label: "Projects", Href: "/projects"},
		{Label: doc.Project, Href: "/projects/" + url.PathEscape(doc.Project)},
		{Label: doc.Title},
	})
	renderOK(w, r, DocumentPage(meta, doc, chunkCount, links))
}

func (h *Handler) handleNotePage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	id := strings.TrimSpace(r.PathValue("id"))
	note, err := h.actions.Store.GetNote(ctx, id)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	meta := h.pageMeta(note.Name, "projects", []Breadcrumb{
		{Label: "Projects", Href: "/projects"},
		{Label: note.Project, Href: "/projects/" + url.PathEscape(note.Project)},
		{Label: note.Name},
	})
	renderOK(w, r, NotePage(meta, note))
}

func (h *Handler) handleHTMXSearch(w http.ResponseWriter, r *http.Request) {
	query := strings.TrimSpace(r.FormValue("q"))
	kind := strings.TrimSpace(r.FormValue("kind"))
	if query == "" {
		renderOK(w, r, SearchResultsPartial("", kind, nil, ""))
		return
	}
	var (
		hits []store.SearchHit
		err  error
	)
	if h.actions.SearchKnowledge != nil {
		hits, err = h.actions.SearchKnowledge(r.Context(), query, kind, "", 20)
	} else {
		hits, err = h.actions.Store.SearchKnowledge(r.Context(), store.SearchQuery{
			Text:       query,
			Kind:       kind,
			Limit:      20,
			DedupeDocs: true,
		})
	}
	if err != nil {
		renderOK(w, r, SearchResultsPartial(query, kind, nil, err.Error()))
		return
	}
	renderOK(w, r, SearchResultsPartial(query, kind, hits, ""))
}

func (h *Handler) handleLearningsPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	q := r.URL.Query()
	statusFilter := strings.TrimSpace(q.Get("status"))
	projectFilter := strings.TrimSpace(q.Get("project"))
	langFilter := strings.TrimSpace(q.Get("language"))
	catFilter := strings.TrimSpace(q.Get("category"))
	searchQuery := strings.TrimSpace(q.Get("q"))

	filter := store.LearningFilter{
		Category: catFilter,
		Query:    searchQuery,
		Limit:    200,
	}
	if statusFilter != "" {
		filter.Status = store.LearningStatus(statusFilter)
	}
	switch projectFilter {
	case "__general__":
		filter.GeneralOnly = true
	case "":
		filter.IncludeGeneral = true
	default:
		filter.Project = projectFilter
	}
	if langFilter != "" {
		filter.Languages = []string{langFilter}
	}

	learnings, err := h.actions.Store.ListLearnings(ctx, filter)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	ids := make([]string, 0, len(learnings))
	for i := range learnings {
		ids = append(ids, learnings[i].ID)
	}
	overlaps, _ := h.actions.Store.FindSimilarLearningsBatch(
		ctx,
		ids,
		store.LearningOverlapMaxDistance,
		3,
		store.LearningStatusActive,
		store.LearningStatusCandidate,
	)
	languages, _ := h.actions.Store.ListLearningLanguages(ctx)

	data := LearningsPageData{
		StatusFilter:   statusFilter,
		ProjectFilter:  projectFilter,
		LanguageFilter: langFilter,
		CategoryFilter: catFilter,
		Query:          searchQuery,
		Projects:       h.listProjectNames(ctx),
		Languages:      languages,
		Learnings:      learnings,
		Overlaps:       overlaps,
		Now:            time.Now().UTC(),
	}
	meta := h.pageMeta("Learnings", "learnings", []Breadcrumb{{Label: "Learnings"}})
	renderOK(w, r, LearningsPage(meta, data))
}

func (h *Handler) handleHTMXCreateLearning(w http.ResponseWriter, r *http.Request) {
	title := strings.TrimSpace(r.FormValue("title"))
	id := strings.TrimSpace(r.FormValue("id"))
	if id == "" {
		id = SlugifyLearningID(title)
		if id == "" {
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			_, _ = fmt.Fprint(w, `<div class="banner banner--danger">Title has no ASCII slug characters. Provide an explicit ASCII ID slug.</div>`)
			return
		}
	}
	status := cmp.Or(store.LearningStatus(strings.TrimSpace(r.FormValue("status"))), store.LearningStatusActive)
	in := store.SaveLearningInput{
		ID:          id,
		Project:     strings.TrimSpace(r.FormValue("project")),
		Languages:   ParseCSVTokens(r.FormValue("languages")),
		Category:    strings.TrimSpace(r.FormValue("category")),
		Title:       title,
		Content:     strings.TrimSpace(r.FormValue("content")),
		Evidence:    strings.TrimSpace(r.FormValue("evidence")),
		Status:      status,
		SourceAgent: "human",
		CreateOnly:  true,
	}

	var (
		outcome LearningSaveOutcome
		err     error
	)
	if h.actions.SaveLearning != nil {
		outcome, err = h.actions.SaveLearning(r.Context(), in)
	} else {
		var saved store.Learning
		saved, err = h.actions.Store.SaveLearning(r.Context(), in)
		outcome = LearningSaveOutcome{Learning: saved}
	}
	if err != nil {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = fmt.Fprintf(w, `<div class="banner banner--danger">%s</div>`, html.EscapeString(err.Error()))
		return
	}
	if len(outcome.Warnings) > 0 {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = fmt.Fprintf(w, `<div class="banner banner--warn">Saved <code>%s</code>. Warnings: %s <a class="btn btn--xs" href="/learnings">Refresh list</a></div>`,
			html.EscapeString(outcome.Learning.ID), html.EscapeString(strings.Join(outcome.Warnings, " ")))
		return
	}
	w.Header().Set("Hx-Redirect", "/learnings")
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleHTMXLearningStatus(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	status := store.LearningStatus(strings.TrimSpace(r.FormValue("status")))
	var (
		updated store.Learning
		err     error
	)
	if h.actions.UpdateLearningStatus != nil {
		updated, err = h.actions.UpdateLearningStatus(r.Context(), id, status)
	} else {
		updated, err = h.actions.Store.UpdateLearningStatus(r.Context(), id, status)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	overlaps, _ := h.actions.Store.FindSimilarLearningsBatch(
		r.Context(),
		[]string{updated.ID},
		store.LearningOverlapMaxDistance,
		3,
		store.LearningStatusActive,
		store.LearningStatusCandidate,
	)
	renderOK(w, r, LearningCard(updated, overlaps[updated.ID], h.listProjectNames(r.Context()), time.Now().UTC()))
}

func (h *Handler) handleHTMXLearningMeta(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	id := strings.TrimSpace(r.PathValue("id"))
	project := strings.TrimSpace(r.FormValue("project"))
	langs := ParseCSVTokens(r.FormValue("languages"))

	var (
		updated store.Learning
		err     error
	)
	if h.actions.UpdateLearningScope != nil {
		updated, err = h.actions.UpdateLearningScope(ctx, id, project, langs)
	} else {
		updated, err = h.actions.Store.UpdateLearningScope(ctx, id, project, langs)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	overlaps, _ := h.actions.Store.FindSimilarLearningsBatch(
		ctx,
		[]string{updated.ID},
		store.LearningOverlapMaxDistance,
		3,
		store.LearningStatusActive,
		store.LearningStatusCandidate,
	)
	renderOK(w, r, LearningCard(updated, overlaps[updated.ID], h.listProjectNames(ctx), time.Now().UTC()))
}

func (h *Handler) handleHTMXDeleteLearning(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	var err error
	if h.actions.DeleteLearning != nil {
		err = h.actions.DeleteLearning(r.Context(), id)
	} else {
		err = h.actions.Store.DeleteLearning(r.Context(), id)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleHTMXMergeLearningsDraft(w http.ResponseWriter, r *http.Request) {
	if err := r.ParseForm(); err != nil {
		writeHTMXError(w, err)
		return
	}
	sourceIDs := r.Form["source_ids"]
	if len(sourceIDs) < 2 || len(sourceIDs) > store.MaxMergeLearnings {
		writeHTMXError(w, fmt.Errorf("%w: select between 2 and %d learnings to merge", store.ErrInvalidInput, store.MaxMergeLearnings))
		return
	}
	if h.actions.DraftLearningMerge == nil {
		writeHTMXError(w, fmt.Errorf("%w: AI learning merge is not configured", ErrServiceUnavailable))
		return
	}
	draft, err := h.actions.DraftLearningMerge(r.Context(), sourceIDs)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, MergeLearningDraftPartial(draft, h.listProjectNames(r.Context())))
}

func (h *Handler) handleHTMXMergeLearningsApply(w http.ResponseWriter, r *http.Request) {
	if err := r.ParseForm(); err != nil {
		writeHTMXError(w, err)
		return
	}
	sourceIDs := r.Form["source_ids"]
	if len(sourceIDs) < 2 || len(sourceIDs) > store.MaxMergeLearnings {
		writeHTMXError(w, fmt.Errorf("%w: select between 2 and %d learnings", store.ErrInvalidInput, store.MaxMergeLearnings))
		return
	}
	targetStatus := cmp.Or(store.LearningStatus(strings.TrimSpace(r.FormValue("status"))), store.LearningStatusActive)
	if targetStatus != store.LearningStatusActive && targetStatus != store.LearningStatusCandidate {
		targetStatus = store.LearningStatusActive
	}
	in := store.ConsolidateLearningsInput{
		SourceIDs: sourceIDs,
		Target: store.SaveLearningInput{
			ID:          strings.TrimSpace(r.FormValue("id")),
			Project:     strings.TrimSpace(r.FormValue("project")),
			Languages:   ParseCSVTokens(r.FormValue("languages")),
			Category:    strings.TrimSpace(r.FormValue("category")),
			Title:       strings.TrimSpace(r.FormValue("title")),
			Content:     strings.TrimSpace(r.FormValue("content")),
			Evidence:    strings.TrimSpace(r.FormValue("evidence")),
			Status:      targetStatus,
			SourceAgent: "human",
		},
	}
	var err error
	if h.actions.ApplyLearningMerge != nil {
		_, err = h.actions.ApplyLearningMerge(r.Context(), in)
	} else {
		_, err = h.actions.Store.ConsolidateLearnings(r.Context(), &in)
	}
	if err != nil {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = fmt.Fprintf(w, `<div class="banner banner--danger">%s</div>`, html.EscapeString(err.Error()))
		return
	}
	w.Header().Set("Hx-Redirect", "/learnings")
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleResourcesPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	q := r.URL.Query()
	projectFilter := strings.TrimSpace(q.Get("project"))
	langFilter := strings.TrimSpace(q.Get("language"))
	topicFilter := strings.TrimSpace(q.Get("topic"))
	searchQuery := strings.TrimSpace(q.Get("q"))

	filter := &store.ResourceFilter{
		Project:        projectFilter,
		Query:          searchQuery,
		IncludeGeneral: projectFilter == "",
		Limit:          200,
	}
	if langFilter != "" {
		filter.Languages = []string{langFilter}
	}
	if topicFilter != "" {
		filter.Topics = []string{topicFilter}
	}

	resources, err := h.actions.Store.ListResources(ctx, filter)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	langs, _ := h.actions.Store.ListResourceLanguages(ctx)
	topics, _ := h.actions.Store.ListResourceTopics(ctx)

	data := ResourcesPageData{
		ProjectFilter:  projectFilter,
		LanguageFilter: langFilter,
		TopicFilter:    topicFilter,
		Query:          searchQuery,
		Projects:       h.listProjectNames(ctx),
		Languages:      langs,
		Topics:         topics,
		Resources:      resources,
	}
	meta := h.pageMeta("Resources", "resources", []Breadcrumb{{Label: "Resources"}})
	renderOK(w, r, ResourcesPage(meta, data))
}

func (h *Handler) handleHTMXSaveResource(w http.ResponseWriter, r *http.Request) {
	in := store.SaveResourceInput{
		ID:          strings.TrimSpace(r.FormValue("id")),
		Project:     strings.TrimSpace(r.FormValue("project")),
		Languages:   ParseCSVTokens(r.FormValue("languages")),
		Topics:      ParseCSVTokens(r.FormValue("topics")),
		Title:       strings.TrimSpace(r.FormValue("title")),
		URL:         strings.TrimSpace(r.FormValue("url")),
		WhenToRead:  strings.TrimSpace(r.FormValue("when_to_read")),
		Notes:       strings.TrimSpace(r.FormValue("notes")),
		SourceAgent: "human",
	}
	var err error
	if h.actions.SaveResource != nil {
		_, err = h.actions.SaveResource(r.Context(), in)
	} else {
		_, err = h.actions.Store.SaveResource(r.Context(), &in)
	}
	if err != nil {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = fmt.Fprintf(w, `<div class="banner banner--danger">%s</div>`, html.EscapeString(err.Error()))
		return
	}
	w.Header().Set("Hx-Redirect", "/resources")
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleHTMXDeleteResource(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	var err error
	if h.actions.DeleteResource != nil {
		err = h.actions.DeleteResource(r.Context(), id)
	} else {
		err = h.actions.Store.DeleteResource(r.Context(), id)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleInstructionsPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	requestedRev := parseIntQuery(r, "revision")
	mode := strings.TrimSpace(r.URL.Query().Get("mode"))
	switch mode {
	case "raw", "edit":
	default:
		mode = "rendered"
	}

	latest, latestErr := h.actions.Store.GetGlobalInstructions(ctx, 0)
	current := latest
	loadErr := ""
	if latestErr != nil && !errors.Is(latestErr, store.ErrNotFound) {
		loadErr = latestErr.Error()
	} else if requestedRev > 0 && requestedRev != latest.Revision {
		if hist, err := h.actions.Store.GetGlobalInstructions(ctx, requestedRev); err == nil {
			current = hist
		} else {
			loadErr = err.Error()
		}
	}

	data := InstructionsPageData{
		Current:   current,
		LatestRev: latest.Revision,
		Mode:      mode,
		LoadErr:   loadErr,
		CanEdit:   CanEditInstructions(loadErr != "", current.Revision, latest.Revision),
	}
	meta := h.pageMeta("AGENTS.md", "instructions", []Breadcrumb{{Label: "AGENTS.md"}})
	renderOK(w, r, InstructionsPage(meta, data))
}

func (h *Handler) handleHTMXSaveInstructions(w http.ResponseWriter, r *http.Request) {
	contentMD := r.FormValue("content_md")
	var (
		res store.SaveGlobalInstructionsResult
		err error
	)
	if h.actions.SaveGlobalInstructions != nil {
		res, err = h.actions.SaveGlobalInstructions(r.Context(), contentMD)
	} else {
		res, err = h.actions.Store.SaveGlobalInstructions(r.Context(), store.SaveGlobalInstructionsInput{
			ContentMD:   contentMD,
			SourceAgent: "human",
		})
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	if err != nil {
		_, _ = fmt.Fprintf(w, `<div class="banner banner--danger">%s</div>`, html.EscapeString(err.Error()))
		return
	}
	if res.Unchanged {
		_, _ = fmt.Fprintf(w, `<div class="banner banner--info">No changes detected. Global instructions remain at r%d.</div>`, res.Revision)
		return
	}
	w.Header().Set("Hx-Redirect", fmt.Sprintf("/instructions?revision=%d&mode=edit", res.Revision))
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) buildJobsPageData(r *http.Request, includeProjects bool) (JobsPageData, error) {
	ctx := r.Context()
	q := r.URL.Query()
	projectFilter := strings.TrimSpace(q.Get("project"))
	statusFilter := strings.TrimSpace(q.Get("status"))
	paused := q.Get("paused") == "1"

	stats, err := h.actions.Store.JobStats(ctx, projectFilter)
	if err != nil {
		return JobsPageData{}, err
	}
	jobs, err := h.actions.Store.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
		Project: projectFilter,
		Status:  statusFilter,
		Limit:   100,
	})
	if err != nil {
		return JobsPageData{}, err
	}
	var projects []string
	if includeProjects {
		projects = h.listProjectNames(ctx)
	}
	return JobsPageData{
		ProjectFilter: projectFilter,
		StatusFilter:  statusFilter,
		Paused:        paused,
		Projects:      projects,
		Stats:         stats,
		Jobs:          jobs,
		Now:           time.Now().UTC(),
	}, nil
}

func (h *Handler) handlePromptsPage(w http.ResponseWriter, r *http.Request) {
	meta := h.pageMeta("Agent Prompts", "prompts", []Breadcrumb{{Label: "Prompts"}})
	renderOK(w, r, PromptsPage(meta, reviewwf.BasePromptTemplates(), reviewwf.BuiltinInjectedSkills()))
}

func (h *Handler) handleJobsPage(w http.ResponseWriter, r *http.Request) {
	data, err := h.buildJobsPageData(r, true)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	meta := h.pageMeta("Jobs", "jobs", []Breadcrumb{{Label: "Jobs"}})
	renderOK(w, r, JobsPage(meta, data))
}

func (h *Handler) handleHTMXJobsTable(w http.ResponseWriter, r *http.Request) {
	data, err := h.buildJobsPageData(r, false)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, JobsTablePartial(data))
}
