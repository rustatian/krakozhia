// Package webui renders an HTMX HTML browser for projects, live jobs, instructions, and learnings.
package webui

import (
	"bytes"
	"cmp"
	"context"
	"crypto/sha256"
	"embed"
	"errors"
	"fmt"
	"html/template"
	"math"
	"net/http"
	"net/url"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/store"
)

//go:embed static/htmx.min.js static/style.css templates/*.html
var assetsFS embed.FS

var (
	htmxJS      []byte
	styleCSS    []byte
	htmxVersion string
	cssVersion  string
)

func init() {
	var err error
	if htmxJS, err = assetsFS.ReadFile("static/htmx.min.js"); err != nil {
		panic(err)
	}
	if styleCSS, err = assetsFS.ReadFile("static/style.css"); err != nil {
		panic(err)
	}
	htmxSum := sha256.Sum256(htmxJS)
	htmxVersion = fmt.Sprintf("%x", htmxSum[:6])
	cssSum := sha256.Sum256(styleCSS)
	cssVersion = fmt.Sprintf("%x", cssSum[:6])
}

// Store provides knowledge base queries and learning review updates for the HTML UI.
type Store interface {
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
	UpdateLearningStatus(ctx context.Context, id, status string) (store.Learning, error)
	UpdateLearningProject(ctx context.Context, id, project string) (store.Learning, error)
	UpdateLearningLanguages(ctx context.Context, id string, languages []string) (store.Learning, error)
	ListLearningLanguages(ctx context.Context) ([]string, error)
	FindSimilarLearningsBatch(ctx context.Context, ids []string, maxDistance float64, perIDLimit int) (map[string][]store.SimilarLearningRef, error)
	MergeAndDeleteCandidateLearning(ctx context.Context, sourceID, targetID string) (store.Learning, error)
	ListResources(ctx context.Context, filter *store.ResourceFilter) ([]store.Resource, error)
	GetResource(ctx context.Context, id string) (store.Resource, error)
	SaveResource(ctx context.Context, in *store.SaveResourceInput) (store.Resource, error)
	DeleteResource(ctx context.Context, id string) error
	ListResourceLanguages(ctx context.Context) ([]string, error)
	ListResourceTopics(ctx context.Context) ([]string, error)
	ListReviews(ctx context.Context, filter *store.ReviewFilter) ([]store.ReviewSummary, error)
	ListTutorials(ctx context.Context, filter *store.TutorialFilter) ([]store.TutorialSummary, error)
}

// Embedder optionally computes document embeddings for Web UI writes.
type Embedder interface {
	EmbedDocument(ctx context.Context, text string) ([]float32, error)
}

// UI serves HTML pages, HTMX fragments, and learning/resource management actions for the knowledge base.
type UI struct {
	store    Store
	embedder Embedder
	handler  http.Handler
	tmpl     *template.Template
}

// New builds a Web UI handler with cross-origin protection for state-changing requests.
func New(st Store, emb Embedder) http.Handler {
	funcs := template.FuncMap{
		"fmtDate": func(t time.Time) string {
			if t.IsZero() {
				return "-"
			}
			return t.UTC().Format(time.DateOnly)
		},
		"fmtTime": func(t time.Time) string {
			if t.IsZero() {
				return "-"
			}
			return t.UTC().Format("2006-01-02 15:04:05")
		},
		"fmtDelta": func(d *float64) string {
			if d == nil {
				return "-"
			}
			return fmt.Sprintf("%+.2f%%", *d)
		},
		"fmtSimPct": func(dist float64) string {
			pct := int(math.Round((1.0 - dist) * 100))
			return fmt.Sprintf("%d%%", max(0, min(100, pct)))
		},
		"pathEscape":       url.PathEscape,
		"queryEscape":      url.QueryEscape,
		"join":             strings.Join,
		"learningsURL":     buildLearningsURL,
		"resourcesURL":     buildResourcesURL,
		"resourcesEditURL": buildResourcesEditURL,
		"styleURL":         func() string { return "/static/style.css?v=" + cssVersion },
		"htmxURL":          func() string { return "/static/htmx.min.js?v=" + htmxVersion },
		"add": func(a, b int64) int64 {
			return a + b
		},
	}
	tmpl := template.Must(template.New("ui").Funcs(funcs).ParseFS(assetsFS, "templates/*.html"))
	mux := http.NewServeMux()
	u := &UI{
		store:    st,
		embedder: emb,
		handler:  http.NewCrossOriginProtection().Handler(mux),
		tmpl:     tmpl,
	}
	mux.HandleFunc("GET /static/htmx.min.js", u.handleStatic(htmxJS, "application/javascript; charset=utf-8"))
	mux.HandleFunc("GET /static/style.css", u.handleStatic(styleCSS, "text/css; charset=utf-8"))
	mux.HandleFunc("GET /{$}", u.handleProjects)
	mux.HandleFunc("GET /projects/{project}", u.handleProject)
	mux.HandleFunc("GET /document", u.handleDocument)
	mux.HandleFunc("GET /note", u.handleNote)
	mux.HandleFunc("GET /jobs", u.handleJobs)
	mux.HandleFunc("GET /instructions", u.handleInstructions)
	mux.HandleFunc("GET /learnings", u.handleLearnings)
	mux.HandleFunc("POST /learnings/status", u.handleLearningStatus)
	mux.HandleFunc("POST /learnings/project", u.handleLearningProject)
	mux.HandleFunc("POST /learnings/languages", u.handleLearningLanguages)
	mux.HandleFunc("POST /learnings/merge", u.handleLearningMerge)
	mux.HandleFunc("GET /resources", u.handleResources)
	mux.HandleFunc("POST /resources", u.handleResourceSave)
	mux.HandleFunc("POST /resources/delete", u.handleResourceDelete)
	return u
}

func (u *UI) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	u.handler.ServeHTTP(w, r)
}

func (u *UI) handleStatic(data []byte, contentType string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", contentType)
		w.Header().Set("Cache-Control", "public, max-age=86400")
		if r.Method == http.MethodHead {
			w.Header().Set("Content-Length", strconv.Itoa(len(data)))
			w.WriteHeader(http.StatusOK)
			return
		}
		_, _ = w.Write(data)
	}
}

func isHTMX(r *http.Request) bool {
	if strings.EqualFold(r.Header.Get("HX-History-Restore-Request"), "true") {
		return false
	}
	return strings.EqualFold(r.Header.Get("HX-Request"), "true")
}

func normalizeJobStatus(raw string) string {
	switch strings.TrimSpace(raw) {
	case "running", "pending", "failed", "done":
		return strings.TrimSpace(raw)
	default:
		return ""
	}
}

func (u *UI) handleProjects(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	query := strings.TrimSpace(r.URL.Query().Get("q"))
	allProjects, err := u.store.ListProjectSummaries(ctx)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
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
	if isHTMX(r) {
		u.render(w, "projects_list", map[string]any{
			"Query":    query,
			"Projects": filtered,
		})
		return
	}

	stats, err := u.store.Stats(ctx)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	u.render(w, "projects", map[string]any{
		"Title":         "Projects - krakozhia",
		"Nav":           "projects",
		"Query":         query,
		"Stats":         stats,
		"TotalProjects": len(allProjects),
		"Projects":      filtered,
	})
}

func (u *UI) handleProject(w http.ResponseWriter, r *http.Request) {
	project := r.PathValue("project")
	if project == "" {
		http.NotFound(w, r)
		return
	}
	ctx := r.Context()
	canonical, err := u.store.ResolveProjectAlias(ctx, project)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	if canonical == "" {
		http.NotFound(w, r)
		return
	}
	if canonical != project {
		target := "/projects/" + url.PathEscape(canonical)
		if r.URL.RawQuery != "" {
			target += "?" + r.URL.RawQuery
		}
		http.Redirect(w, r, target, http.StatusFound)
		return
	}
	q := r.URL.Query()
	tab := cmp.Or(strings.TrimSpace(q.Get("tab")), "overview")
	switch tab {
	case "overview", "jobs", "documents", "notes", "github", "benchmarks", "resources", "reviews", "tutorials":
	default:
		tab = "overview"
	}
	jobStatus := normalizeJobStatus(q.Get("status"))
	docType := strings.TrimSpace(q.Get("type"))

	// Fast path for HTMX live polling inside the project Jobs tab.
	if isHTMX(r) && r.Header.Get("HX-Target") == "project-jobs-live" {
		jobCounts, err := u.store.JobStats(ctx, project)
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
			return
		}
		jobs, err := u.store.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
			Project: project,
			Status:  jobStatus,
			Limit:   100,
		})
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
			return
		}
		u.render(w, "project_jobs_live", map[string]any{
			"Project":    project,
			"JobStatus":  jobStatus,
			"JobCounts":  jobCounts,
			"Jobs":       jobs,
			"RenderedAt": time.Now().UTC(),
		})
		return
	}

	var brief *store.ProjectBrief
	if b, err := u.store.GetProjectBrief(ctx, project); err == nil {
		brief = &b
	} else if !errors.Is(err, store.ErrNotFound) {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	allDocs, err := u.store.ListDocuments(ctx, project, "", 100)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	docs := allDocs
	if docType != "" {
		docs, err = u.store.ListDocuments(ctx, project, docType, 100)
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
			return
		}
	}
	notes, err := u.store.ListNotes(ctx, project, "", 100)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	benches, err := u.store.QueryBenchmarks(ctx, store.BenchmarkFilter{Project: project, LatestOnly: true, Limit: 30})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	resources, err := u.store.ListResources(ctx, &store.ResourceFilter{Project: project, Limit: 100})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	reviews, err := u.store.ListReviews(ctx, &store.ReviewFilter{Project: project, Status: "all", Limit: 50})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	tutorials, err := u.store.ListTutorials(ctx, &store.TutorialFilter{Project: project, Status: "all", Limit: 50})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	repos, err := u.store.ListReposForProject(ctx, project)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	ghItems, err := u.store.ListGitHubItems(ctx, store.GitHubItemFilter{Project: project, State: "open", Limit: 50})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	jobCounts, err := u.store.JobStats(ctx, project)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	jobs, err := u.store.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
		Project: project,
		Status:  jobStatus,
		Limit:   100,
	})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	totalJobs := jobCounts["running"] + jobCounts["pending"] + jobCounts["failed"] + jobCounts["done"]
	if brief == nil && len(allDocs) == 0 && len(notes) == 0 && len(benches) == 0 && len(resources) == 0 && len(reviews) == 0 && len(tutorials) == 0 && len(repos) == 0 && len(ghItems) == 0 && totalJobs == 0 {
		http.NotFound(w, r)
		return
	}

	recentJobs := jobs
	if len(recentJobs) > 8 {
		recentJobs = recentJobs[:8]
	}

	data := map[string]any{
		"Title":          project + " - krakozhia",
		"Nav":            "projects",
		"Project":        project,
		"Tab":            tab,
		"Brief":          brief,
		"Documents":      docs,
		"DocCount":       len(allDocs),
		"DocType":        docType,
		"DocTypes":       []string{"chat", "spec", "plan", "report", "roadmap", "decision", "guide"},
		"Notes":          notes,
		"NoteCount":      len(notes),
		"Benchmarks":     benches,
		"Resources":      resources,
		"Reviews":        reviews,
		"Tutorials":      tutorials,
		"GitHubRepos":    repos,
		"GitHubItems":    ghItems,
		"Jobs":           jobs,
		"RecentJobs":     recentJobs,
		"JobStatus":      jobStatus,
		"JobCounts":      jobCounts,
		"ActiveJobCount": jobCounts["running"] + jobCounts["pending"],
		"FailedJobCount": jobCounts["failed"],
		"RenderedAt":     time.Now().UTC(),
	}
	if isHTMX(r) {
		u.render(w, "project_shell", data)
		return
	}
	u.render(w, "project", data)
}

func (u *UI) handleDocument(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if id == "" {
		http.Error(w, "id is required", http.StatusBadRequest)
		return
	}
	rev := 0
	if raw := r.URL.Query().Get("revision"); raw != "" {
		rev, _ = strconv.Atoi(raw)
	}
	ctx := r.Context()
	doc, err := u.store.GetDocument(ctx, id, rev)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	var chunks []store.Chunk
	if doc.Revision == doc.CurrentRevision {
		chunks, err = u.store.ListChunks(ctx, doc.ID)
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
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
	links, err := u.store.ListRecordLinks(ctx, "doc", doc.ID)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	u.render(w, "document", map[string]any{
		"Title":    doc.Title + " - krakozhia",
		"Nav":      "projects",
		"Document": doc,
		"Chunks":   chunks,
		"Links":    links,
	})
}

func (u *UI) handleNote(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if id == "" {
		http.Error(w, "id is required", http.StatusBadRequest)
		return
	}
	n, err := u.store.GetNote(r.Context(), id)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	u.render(w, "note", map[string]any{
		"Title": n.Name + " - krakozhia",
		"Nav":   "projects",
		"Note":  n,
	})
}

func (u *UI) handleJobs(w http.ResponseWriter, r *http.Request) {
	status := normalizeJobStatus(r.URL.Query().Get("status"))
	ctx := r.Context()
	counts, err := u.store.JobStats(ctx, "")
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	jobs, err := u.store.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
		Status: status,
		Limit:  100,
	})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	data := map[string]any{
		"Title":      "Live Jobs - krakozhia",
		"Nav":        "jobs",
		"Status":     status,
		"JobCounts":  counts,
		"Jobs":       jobs,
		"RenderedAt": time.Now().UTC(),
	}
	if isHTMX(r) {
		u.render(w, "jobs_live", data)
		return
	}
	u.render(w, "jobs", data)
}

func (u *UI) handleInstructions(w http.ResponseWriter, r *http.Request) {
	rev := 0
	if raw := strings.TrimSpace(r.URL.Query().Get("revision")); raw != "" {
		rev, _ = strconv.Atoi(raw)
	}
	var inst *store.GlobalInstructions
	if gi, err := u.store.GetGlobalInstructions(r.Context(), rev); err == nil {
		inst = &gi
	} else if errors.Is(err, store.ErrNotFound) {
		if rev > 0 {
			http.NotFound(w, r)
			return
		}
	} else {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	u.render(w, "instructions", map[string]any{
		"Title":        "Global Instructions - krakozhia",
		"Nav":          "instructions",
		"Instructions": inst,
	})
}

func buildLearningsURL(status, project, language, category, query string) string {
	var b strings.Builder
	b.WriteString("/learnings?status=")
	b.WriteString(url.QueryEscape(status))
	if project != "" {
		b.WriteString("&project=")
		b.WriteString(url.QueryEscape(project))
	}
	if language != "" {
		b.WriteString("&language=")
		b.WriteString(url.QueryEscape(language))
	}
	if category != "" {
		b.WriteString("&category=")
		b.WriteString(url.QueryEscape(category))
	}
	if query != "" {
		b.WriteString("&q=")
		b.WriteString(url.QueryEscape(query))
	}
	return b.String()
}

func normalizeLearningStatusFilter(raw string) (string, string) {
	status := cmp.Or(strings.TrimSpace(raw), "active")
	switch status {
	case "active", "candidate", "promoted", "archived", "rejected":
		return status, status
	case "all":
		return "all", ""
	default:
		return "active", "active"
	}
}

func (u *UI) resolveLearningProjectFilter(ctx context.Context, raw string) (viewProject, filterProject string, generalOnly bool, err error) {
	p := strings.TrimSpace(raw)
	if p == "" || strings.EqualFold(p, "all") {
		return "", "", false, nil
	}
	if strings.EqualFold(p, "general") {
		return "general", "", true, nil
	}
	canonical, err := u.store.ResolveProjectAlias(ctx, p)
	if err != nil {
		return "", "", false, err
	}
	if canonical == "" || strings.EqualFold(canonical, "general") {
		return "general", "", true, nil
	}
	return canonical, canonical, false, nil
}

func resolveLearningLanguageFilter(raw string) (viewLang string, filterLangs []string, agnosticOnly bool, err error) {
	lang := strings.TrimSpace(raw)
	if lang == "" || strings.EqualFold(lang, "all") {
		return "", nil, false, nil
	}
	if strings.EqualFold(lang, "none") {
		return "none", nil, true, nil
	}
	normalized, err := store.NormalizeLearningLanguage(lang)
	if err != nil {
		return "", nil, false, err
	}
	return normalized, []string{normalized}, false, nil
}

func (u *UI) renderLearnings(w http.ResponseWriter, r *http.Request, viewStatus, filterStatus, rawProject, rawLanguage, category, query string, partial bool) {
	ctx := r.Context()
	viewProject, filterProject, generalOnly, err := u.resolveLearningProjectFilter(ctx, rawProject)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	viewLang, filterLangs, agnosticOnly, err := resolveLearningLanguageFilter(rawLanguage)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	rows, err := u.store.ListLearnings(ctx, store.LearningFilter{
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
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	summaries, err := u.store.ListProjectSummaries(ctx)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	storedLanguages, err := u.store.ListLearningLanguages(ctx)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	projects := make([]string, 0, len(summaries)+len(rows)+1)
	for _, s := range summaries {
		if p := strings.TrimSpace(s.Project); p != "" && !strings.EqualFold(p, "general") {
			projects = append(projects, p)
		}
	}
	for _, l := range rows {
		if p := strings.TrimSpace(l.Project); p != "" && !strings.EqualFold(p, "general") {
			projects = append(projects, p)
		}
	}
	if filterProject != "" && !strings.EqualFold(filterProject, "general") {
		projects = append(projects, filterProject)
	}
	slices.Sort(projects)
	projects = slices.Compact(projects)

	languages := slices.Clone(storedLanguages)
	if viewLang != "" && viewLang != "none" {
		languages = append(languages, viewLang)
	}
	slices.Sort(languages)
	languages = slices.Compact(languages)

	var candIDs []string
	for _, l := range rows {
		if l.Status == "candidate" {
			candIDs = append(candIDs, l.ID)
		}
	}
	var overlaps map[string][]store.SimilarLearningRef
	if len(candIDs) > 0 {
		overlaps, err = u.store.FindSimilarLearningsBatch(ctx, candIDs, store.LearningOverlapMaxDistance, 2)
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
			return
		}
	}

	hasActions := slices.ContainsFunc(rows, func(l store.Learning) bool {
		return l.Status == "candidate" || l.Status == "active"
	})
	data := map[string]any{
		"Title":      "Learnings - krakozhia",
		"Nav":        "learnings",
		"Category":   category,
		"Query":      query,
		"Status":     viewStatus,
		"Project":    viewProject,
		"Projects":   projects,
		"Language":   viewLang,
		"Languages":  languages,
		"Learnings":  rows,
		"Overlaps":   overlaps,
		"HasActions": hasActions,
	}
	if partial {
		u.render(w, "learnings_live", data)
		return
	}
	u.render(w, "learnings", data)
}

func (u *UI) handleLearnings(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	category := strings.TrimSpace(q.Get("category"))
	query := strings.TrimSpace(q.Get("q"))
	viewStatus, filterStatus := normalizeLearningStatusFilter(q.Get("status"))
	u.renderLearnings(w, r, viewStatus, filterStatus, q.Get("project"), q.Get("language"), category, query, isHTMX(r))
}

func (u *UI) parseLearningForm(w http.ResponseWriter, r *http.Request) bool {
	r.Body = http.MaxBytesReader(w, r.Body, 1<<16)
	if err := r.ParseForm(); err != nil {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			http.Error(w, "request body too large", http.StatusRequestEntityTooLarge)
			return false
		}
		http.Error(w, "invalid form body", http.StatusBadRequest)
		return false
	}
	return true
}

func (u *UI) respondLearningsPost(w http.ResponseWriter, r *http.Request) {
	viewStatus, filterStatus := normalizeLearningStatusFilter(r.PostFormValue("filter_status"))
	rawProject := r.PostFormValue("filter_project")
	rawLanguage := r.PostFormValue("filter_language")
	category := strings.TrimSpace(r.PostFormValue("category"))
	query := strings.TrimSpace(r.PostFormValue("q"))
	if isHTMX(r) {
		u.renderLearnings(w, r, viewStatus, filterStatus, rawProject, rawLanguage, category, query, true)
		return
	}
	viewProject, _, _, err := u.resolveLearningProjectFilter(r.Context(), rawProject)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	viewLang, _, _, err := resolveLearningLanguageFilter(rawLanguage)
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	http.Redirect(w, r, buildLearningsURL(viewStatus, viewProject, viewLang, category, query), http.StatusSeeOther)
}

func (u *UI) handleLearningStatus(w http.ResponseWriter, r *http.Request) {
	if !u.parseLearningForm(w, r) {
		return
	}
	id := strings.TrimSpace(r.PostFormValue("id"))
	status := strings.TrimSpace(r.PostFormValue("status"))
	if id == "" || (status != "active" && status != "rejected" && status != "archived") {
		http.Error(w, "id and status (active, archived, or rejected) are required", http.StatusBadRequest)
		return
	}

	ctx := r.Context()
	current, err := u.store.GetLearning(ctx, id)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	allowed := (current.Status == "candidate" && (status == "active" || status == "rejected")) ||
		(current.Status == "active" && (status == "archived" || status == "rejected"))
	if !allowed {
		http.Error(w, "invalid learning status transition", http.StatusConflict)
		return
	}
	_, err = u.store.UpdateLearningStatus(ctx, id, status)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	u.respondLearningsPost(w, r)
}

func (u *UI) handleLearningMerge(w http.ResponseWriter, r *http.Request) {
	if !u.parseLearningForm(w, r) {
		return
	}
	sourceID := strings.TrimSpace(r.PostFormValue("source_id"))
	targetID := strings.TrimSpace(r.PostFormValue("target_id"))
	_, err := u.store.MergeAndDeleteCandidateLearning(r.Context(), sourceID, targetID)
	switch {
	case errors.Is(err, store.ErrInvalidInput):
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	case errors.Is(err, store.ErrNotFound):
		http.NotFound(w, r)
		return
	case errors.Is(err, store.ErrConflict):
		http.Error(w, err.Error(), http.StatusConflict)
		return
	case err != nil:
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	u.respondLearningsPost(w, r)
}

func (u *UI) handleLearningProject(w http.ResponseWriter, r *http.Request) {
	if !u.parseLearningForm(w, r) {
		return
	}
	id := strings.TrimSpace(r.PostFormValue("id"))
	if id == "" {
		http.Error(w, "id is required", http.StatusBadRequest)
		return
	}
	project, err := store.NormalizeLearningProject(r.PostFormValue("project"))
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}

	ctx := r.Context()
	current, err := u.store.GetLearning(ctx, id)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	if current.Status != "candidate" && current.Status != "active" {
		http.Error(w, "only candidate or active learnings can change project", http.StatusConflict)
		return
	}
	_, err = u.store.UpdateLearningProject(ctx, id, project)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if errors.Is(err, store.ErrInvalidInput) {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	u.respondLearningsPost(w, r)
}

func (u *UI) handleLearningLanguages(w http.ResponseWriter, r *http.Request) {
	if !u.parseLearningForm(w, r) {
		return
	}
	id := strings.TrimSpace(r.PostFormValue("id"))
	if id == "" {
		http.Error(w, "id is required", http.StatusBadRequest)
		return
	}
	rawLangs := strings.TrimSpace(r.PostFormValue("languages"))
	var (
		langs []string
		err   error
	)
	if rawLangs != "" && !strings.EqualFold(rawLangs, "none") {
		langs, err = store.ParseLearningLanguages(rawLangs)
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
	}

	ctx := r.Context()
	current, err := u.store.GetLearning(ctx, id)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	if current.Status != "candidate" && current.Status != "active" {
		http.Error(w, "only candidate or active learnings can change languages", http.StatusConflict)
		return
	}
	_, err = u.store.UpdateLearningLanguages(ctx, id, langs)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if errors.Is(err, store.ErrInvalidInput) {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	u.respondLearningsPost(w, r)
}

func (u *UI) render(w http.ResponseWriter, name string, data any) {
	var buf bytes.Buffer
	if err := u.tmpl.ExecuteTemplate(&buf, name, data); err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	_, _ = buf.WriteTo(w)
}
