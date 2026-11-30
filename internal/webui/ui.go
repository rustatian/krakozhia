// Package webui renders a read-only HTMX HTML browser for projects, live jobs, instructions, and learnings.
package webui

import (
	"bytes"
	"cmp"
	"context"
	"embed"
	"errors"
	"fmt"
	"html/template"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

//go:embed static/htmx.min.js static/style.css templates/*.html
var assetsFS embed.FS

var (
	htmxJS   []byte
	styleCSS []byte
)

func init() {
	var err error
	if htmxJS, err = assetsFS.ReadFile("static/htmx.min.js"); err != nil {
		panic(err)
	}
	if styleCSS, err = assetsFS.ReadFile("static/style.css"); err != nil {
		panic(err)
	}
}

// Reader provides read-only queries required by the HTML UI.
type Reader interface {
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
}

// UI serves read-only HTML pages and HTMX fragments for browsing knowledge base records.
type UI struct {
	reader Reader
	mux    *http.ServeMux
	tmpl   *template.Template
}

// New builds a read-only Web UI handler.
func New(reader Reader) http.Handler {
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
		"pathEscape":  url.PathEscape,
		"queryEscape": url.QueryEscape,
		"add": func(a, b int64) int64 {
			return a + b
		},
	}
	tmpl := template.Must(template.New("ui").Funcs(funcs).ParseFS(assetsFS, "templates/*.html"))
	u := &UI{
		reader: reader,
		mux:    http.NewServeMux(),
		tmpl:   tmpl,
	}
	u.mux.HandleFunc("GET /static/htmx.min.js", u.handleStatic(htmxJS, "application/javascript; charset=utf-8"))
	u.mux.HandleFunc("GET /static/style.css", u.handleStatic(styleCSS, "text/css; charset=utf-8"))
	u.mux.HandleFunc("GET /{$}", u.handleProjects)
	u.mux.HandleFunc("GET /projects/{project}", u.handleProject)
	u.mux.HandleFunc("GET /document", u.handleDocument)
	u.mux.HandleFunc("GET /note", u.handleNote)
	u.mux.HandleFunc("GET /jobs", u.handleJobs)
	u.mux.HandleFunc("GET /instructions", u.handleInstructions)
	u.mux.HandleFunc("GET /learnings", u.handleLearnings)
	return u
}

func (u *UI) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet && r.Method != http.MethodHead {
		w.Header().Set("Allow", "GET, HEAD")
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	u.mux.ServeHTTP(w, r)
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
	allProjects, err := u.reader.ListProjectSummaries(ctx)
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

	stats, err := u.reader.Stats(ctx)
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
	canonical, err := u.reader.ResolveProjectAlias(ctx, project)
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
	case "overview", "jobs", "documents", "notes", "github", "benchmarks":
	default:
		tab = "overview"
	}
	jobStatus := normalizeJobStatus(q.Get("status"))
	docType := strings.TrimSpace(q.Get("type"))

	// Fast path for HTMX live polling inside the project Jobs tab.
	if isHTMX(r) && r.Header.Get("HX-Target") == "project-jobs-live" {
		jobCounts, err := u.reader.JobStats(ctx, project)
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
			return
		}
		jobs, err := u.reader.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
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
	if b, err := u.reader.GetProjectBrief(ctx, project); err == nil {
		brief = &b
	} else if !errors.Is(err, store.ErrNotFound) {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	allDocs, err := u.reader.ListDocuments(ctx, project, "", 100)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	docs := allDocs
	if docType != "" {
		docs, err = u.reader.ListDocuments(ctx, project, docType, 100)
		if err != nil {
			http.Error(w, err.Error(), http.StatusInternalServerError)
			return
		}
	}
	notes, err := u.reader.ListNotes(ctx, project, "", 100)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	benches, err := u.reader.QueryBenchmarks(ctx, store.BenchmarkFilter{Project: project, LatestOnly: true, Limit: 30})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	repos, err := u.reader.ListReposForProject(ctx, project)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	ghItems, err := u.reader.ListGitHubItems(ctx, store.GitHubItemFilter{Project: project, State: "open", Limit: 50})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	jobCounts, err := u.reader.JobStats(ctx, project)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	jobs, err := u.reader.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
		Project: project,
		Status:  jobStatus,
		Limit:   100,
	})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}

	totalJobs := jobCounts["running"] + jobCounts["pending"] + jobCounts["failed"] + jobCounts["done"]
	if brief == nil && len(allDocs) == 0 && len(notes) == 0 && len(benches) == 0 && len(repos) == 0 && len(ghItems) == 0 && totalJobs == 0 {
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
	doc, err := u.reader.GetDocument(ctx, id, rev)
	if errors.Is(err, store.ErrNotFound) {
		http.NotFound(w, r)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	chunks, err := u.reader.ListChunks(ctx, doc.ID)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	links, err := u.reader.ListRecordLinks(ctx, "doc", doc.ID)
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
	n, err := u.reader.GetNote(r.Context(), id)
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
	counts, err := u.reader.JobStats(ctx, "")
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	jobs, err := u.reader.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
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
	if gi, err := u.reader.GetGlobalInstructions(r.Context(), rev); err == nil {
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

func (u *UI) handleLearnings(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	category := strings.TrimSpace(q.Get("category"))
	status := cmp.Or(strings.TrimSpace(q.Get("status")), "active")
	filterStatus := status
	switch status {
	case "active", "candidate", "promoted", "archived", "rejected":
	case "all":
		filterStatus = ""
	default:
		status = "active"
		filterStatus = "active"
	}
	rows, err := u.reader.ListLearnings(r.Context(), store.LearningFilter{
		Category: category,
		Status:   filterStatus,
		Limit:    200,
	})
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	data := map[string]any{
		"Title":     "Learnings - krakozhia",
		"Nav":       "learnings",
		"Category":  category,
		"Status":    status,
		"Learnings": rows,
	}
	if isHTMX(r) {
		u.render(w, "learnings_live", data)
		return
	}
	u.render(w, "learnings", data)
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
