package webui

import (
	"context"
	"fmt"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

type tutorialFileConfigDTO struct {
	Path        string `json:"path"`
	ChangeType  string `json:"change_type"`
	StartLine   int    `json:"start_line,omitzero"`
	EndLine     int    `json:"end_line,omitzero"`
	Explanation string `json:"explanation,omitempty"`
}

type hxTutorialTriggers struct {
	RefreshAnnotations *hxRefreshAnnotationsEvent `json:"krakozhia:refresh-tutorial-annotations,omitzero"`
}

type tutorialConfigDTO struct {
	TutorialID  string                    `json:"tutorial_id"`
	StepIndex   int                       `json:"step_index"`
	ViewMode    string                    `json:"view_mode"`
	BuildMode   bool                      `json:"build_mode"`
	InitialFile string                    `json:"initial_file,omitempty"`
	InitialLine int                       `json:"initial_line,omitzero"`
	Files       []tutorialFileConfigDTO   `json:"files"`
	Annotations []annotationDescriptorDTO `json:"annotations"`
}

func (h *Handler) registerTutorialRoutes() {
	h.mux.HandleFunc("GET /tutorials", h.handleTutorialsInboxPage)
	h.mux.HandleFunc("GET /tutorials/{id}", h.handleTutorialWorkbenchPage)
	h.mux.HandleFunc("GET /tutorials/{id}/partials/annotations", h.handleTutorialPartialAnnotations)
	h.mux.HandleFunc("GET /tutorials/{id}/partials/questions", h.handleTutorialPartialQuestions)

	h.mux.HandleFunc("POST /tutorials/{id}/htmx/retry", h.handleHTMXRetryTutorial)
	h.mux.HandleFunc("POST /tutorials/{id}/htmx/cancel", h.handleHTMXCancelTutorial)
	h.mux.HandleFunc("POST /tutorials/{id}/htmx/steps/{stepIndex}/completed", h.handleHTMXTutorialStepCompleted)
	h.mux.HandleFunc("POST /tutorials/{id}/htmx/comments", h.handleHTMXCreateTutorialComment)
	h.mux.HandleFunc("POST /tutorials/{id}/htmx/comments/{commentID}/status", h.handleHTMXTutorialCommentStatus)
}

func filterStepComments(threads []store.TutorialCommentThread, stepIndex int, isOverview bool) []store.TutorialCommentThread {
	var out []store.TutorialCommentThread
	for i := range threads {
		th := threads[i]
		if isOverview {
			if th.Root.StepIndex == 0 && th.Root.Side == store.SideGeneral {
				out = append(out, th)
			}
			continue
		}
		if th.Root.StepIndex == stepIndex {
			out = append(out, th)
		}
	}
	return out
}

func buildTutorialAnnotations(ctx context.Context, page *store.TutorialPageData, stepIndex int) []annotationDescriptorDTO {
	out := []annotationDescriptorDTO{}
	for i := range page.Notes {
		n := &page.Notes[i]
		if n.StepIndex != stepIndex || n.FilePath == "" {
			continue
		}
		line := max(n.EndLine, n.StartLine)
		out = append(out, annotationDescriptorDTO{
			ID:       fmt.Sprintf("note-%d", n.ID),
			Kind:     "note",
			FilePath: n.FilePath,
			Side:     store.SideAfter,
			Line:     line,
			Category: n.Category,
			HTML:     renderComponentToString(ctx, TutorialNoteCard(*n)),
		})
	}
	for i := range page.Comments {
		th := &page.Comments[i]
		if th.Root.StepIndex != stepIndex || th.Root.FilePath == "" || th.Root.Side == store.SideGeneral {
			continue
		}
		line := max(th.Root.EndLine, th.Root.StartLine)
		out = append(out, annotationDescriptorDTO{
			ID:       fmt.Sprintf("tut-comment-%d", th.Root.ID),
			Kind:     "comment",
			FilePath: th.Root.FilePath,
			Side:     th.Root.Side,
			Line:     line,
			HTML:     renderComponentToString(ctx, TutorialCommentThreadCard(page.Tutorial.ID, stepIndex, false, *th)),
		})
	}
	return out
}

func (h *Handler) handleTutorialsInboxPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	projectFilter := strings.TrimSpace(r.URL.Query().Get("project"))
	statusFilter := strings.TrimSpace(r.URL.Query().Get("status"))

	tuts, err := h.actions.Store.ListTutorials(ctx, &store.TutorialFilter{
		Project: projectFilter,
		Status:  statusFilter,
		Limit:   100,
	})
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	data := TutorialsInboxData{
		ProjectFilter: projectFilter,
		StatusFilter:  statusFilter,
		Projects:      h.listProjectNames(ctx),
		Tutorials:     tuts,
		Now:           time.Now().UTC(),
	}
	meta := h.pageMeta("Tutorials", "tutorials", []Breadcrumb{{Label: "Tutorials"}})
	renderOK(w, r, TutorialsInboxPage(meta, data))
}

func (h *Handler) handleTutorialWorkbenchPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	page, err := h.actions.Store.GetTutorialPageData(ctx, tutorialID)
	if err != nil {
		writeHTMXError(w, err)
		return
	}

	rawStep := strings.TrimSpace(r.URL.Query().Get("step"))
	isOverview := rawStep == "" || strings.EqualFold(rawStep, "overview")
	activeStep := -1
	if !isOverview {
		if parsed, err := strconv.Atoi(rawStep); err == nil && parsed >= 0 {
			activeStep = parsed
		} else {
			isOverview = true
		}
	}

	viewMode := strings.TrimSpace(r.URL.Query().Get("mode"))
	switch viewMode {
	case "diff", "full":
	default:
		viewMode = "guided"
	}
	buildMode := r.URL.Query().Get("build") == "1"

	var currentStep *store.TutorialStep
	if !isOverview {
		for i := range page.Steps {
			if page.Steps[i].StepIndex == activeStep {
				currentStep = &page.Steps[i]
				break
			}
		}
		if currentStep == nil {
			isOverview = true
			activeStep = -1
		}
	}

	// Build file-to-first-step map across the whole tutorial for diagram navigation.
	fileToStep := make(map[string]int, len(page.Files))
	for i := range page.Files {
		f := &page.Files[i]
		if _, exists := fileToStep[f.Path]; !exists {
			fileToStep[f.Path] = f.StepIndex
		}
	}

	stepFiles := []tutorialFileConfigDTO{}
	currentStepFileSet := make(map[string]struct{})
	if currentStep != nil {
		stepFileMetaByPath := make(map[string]store.TutorialFileMeta)
		var orderedStepFiles []store.TutorialFileMeta
		for i := range page.Files {
			f := &page.Files[i]
			if f.StepIndex != activeStep {
				continue
			}
			stepFileMetaByPath[f.Path] = *f
			orderedStepFiles = append(orderedStepFiles, *f)
			currentStepFileSet[f.Path] = struct{}{}
		}

		// Emit every guided section in order (including multiple sections per file),
		// then append remaining step files not referenced by any explicit section.
		coveredPaths := make(map[string]struct{}, len(currentStep.Sections))
		for i := range currentStep.Sections {
			sec := currentStep.Sections[i]
			if sec.FilePath == "" {
				continue
			}
			fm, ok := stepFileMetaByPath[sec.FilePath]
			if !ok {
				continue
			}
			coveredPaths[sec.FilePath] = struct{}{}
			stepFiles = append(stepFiles, tutorialFileConfigDTO{
				Path:        fm.Path,
				ChangeType:  fm.ChangeType,
				StartLine:   sec.StartLine,
				EndLine:     sec.EndLine,
				Explanation: sec.Title,
			})
		}
		for i := range orderedStepFiles {
			fm := orderedStepFiles[i]
			if _, done := coveredPaths[fm.Path]; done {
				continue
			}
			stepFiles = append(stepFiles, tutorialFileConfigDTO{
				Path:       fm.Path,
				ChangeType: fm.ChangeType,
			})
		}
	}

	diagramRefHref := func(filePath string, line int) string {
		if !isOverview {
			if _, onCurrentStep := currentStepFileSet[filePath]; onCurrentStep {
				return ""
			}
		}
		if stepIdx, ok := fileToStep[filePath]; ok {
			return tutorialStepFileURL(page.Tutorial.ID, stepIdx, viewMode, buildMode, filePath, line)
		}
		if page.Tutorial.ReviewID != nil && *page.Tutorial.ReviewID != "" && filePath != "" {
			return fmt.Sprintf("/reviews/%s?file=%s", url.PathEscape(*page.Tutorial.ReviewID), url.QueryEscape(filePath))
		}
		return ""
	}

	cfg := tutorialConfigDTO{
		TutorialID:  page.Tutorial.ID,
		StepIndex:   activeStep,
		ViewMode:    viewMode,
		BuildMode:   buildMode,
		InitialFile: strings.TrimSpace(r.URL.Query().Get("file")),
		InitialLine: parseIntQuery(r, "line"),
		Files:       stepFiles,
		Annotations: []annotationDescriptorDTO{},
	}
	if !isOverview && currentStep != nil {
		cfg.Annotations = buildTutorialAnnotations(ctx, &page, activeStep)
	}

	workerOnline := false
	if h.actions.TutorialPresence != nil {
		workerOnline = h.actions.TutorialPresence(page.Tutorial.ID)
	}

	viewData := TutorialWorkbenchViewData{
		Page:           page,
		IsOverview:     isOverview,
		ActiveStep:     activeStep,
		CurrentStep:    currentStep,
		ViewMode:       viewMode,
		BuildMode:      buildMode,
		WorkerOnline:   workerOnline,
		DiagramRefHref: diagramRefHref,
		Config:         cfg,
	}

	meta := PageMeta{
		Title:     page.Tutorial.Title,
		ActiveNav: "tutorials",
		Breadcrumbs: []Breadcrumb{
			{Label: "Tutorials", Href: "/tutorials"},
			{Label: page.Tutorial.Project, Href: "/projects/" + url.PathEscape(page.Tutorial.Project)},
			{Label: page.Tutorial.Title},
		},
		Assets:         h.assets,
		Workbench:      true,
		LoadDiffIsland: !isOverview && currentStep != nil,
	}
	renderOK(w, r, TutorialWorkbenchPage(meta, viewData))
}

func (h *Handler) handleTutorialPartialAnnotations(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	stepIndex := parseIntQuery(r, "step")
	page, err := h.actions.Store.GetTutorialPageData(r.Context(), tutorialID)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	anns := buildTutorialAnnotations(r.Context(), &page, stepIndex)
	if anns == nil {
		anns = []annotationDescriptorDTO{}
	}
	writeJSON(w, anns)
}

func (h *Handler) handleTutorialPartialQuestions(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	isOverview := strings.EqualFold(strings.TrimSpace(r.URL.Query().Get("view")), "overview")
	stepIndex := parseIntQuery(r, "step")
	if isOverview {
		stepIndex = 0
	}
	page, err := h.actions.Store.GetTutorialPageData(r.Context(), tutorialID)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, TutorialQuestionsPanel(tutorialID, stepIndex, isOverview, filterStepComments(page.Comments, stepIndex, isOverview)))
}

func (h *Handler) handleHTMXRetryTutorial(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var err error
	if h.actions.RetryTutorial != nil {
		_, err = h.actions.RetryTutorial(r.Context(), tutorialID)
	} else {
		_, err = h.actions.Store.RetryTutorial(r.Context(), tutorialID)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	w.Header().Set("Hx-Redirect", "/tutorials/"+url.PathEscape(tutorialID))
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleHTMXCancelTutorial(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var err error
	if h.actions.CancelTutorial != nil {
		_, err = h.actions.CancelTutorial(r.Context(), tutorialID)
	} else {
		_, err = h.actions.Store.CancelTutorial(r.Context(), tutorialID)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	w.Header().Set("Hx-Redirect", "/tutorials/"+url.PathEscape(tutorialID))
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleHTMXTutorialStepCompleted(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	stepIdx64, err := parseInt64Path(r, "stepIndex")
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	completed := strings.EqualFold(strings.TrimSpace(r.FormValue("completed")), "true")
	if h.actions.SetTutorialStepCompleted != nil {
		_, err = h.actions.SetTutorialStepCompleted(r.Context(), tutorialID, int(stepIdx64), completed)
	} else {
		_, err = h.actions.Store.SetTutorialStepCompleted(r.Context(), tutorialID, int(stepIdx64), completed)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	mode := strings.TrimSpace(r.FormValue("mode"))
	if mode == "" {
		mode = "guided"
	}
	build := strings.EqualFold(strings.TrimSpace(r.FormValue("build")), "true")
	w.Header().Set("Hx-Redirect", tutorialStepURL(tutorialID, int(stepIdx64), mode, build))
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) writeTutorialQuestionsOOB(w http.ResponseWriter, r *http.Request, tutorialID string, viewStepIndex int, viewIsOverview bool, closeComposer string) {
	page, err := h.actions.Store.GetTutorialPageData(r.Context(), tutorialID)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	setHXTrigger(w, hxTutorialTriggers{
		RefreshAnnotations: &hxRefreshAnnotationsEvent{CloseComposer: closeComposer},
	})
	htmlStr := renderComponentToString(r.Context(), TutorialQuestionsPanel(tutorialID, viewStepIndex, viewIsOverview, filterStepComments(page.Comments, viewStepIndex, viewIsOverview)))
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)
	if idx := strings.IndexByte(htmlStr, '>'); idx > 0 {
		_, _ = w.Write([]byte(htmlStr[:idx] + ` hx-swap-oob="true"` + htmlStr[idx:]))
	}
}

func parseTutorialViewContext(r *http.Request, fallbackStep int) (viewStep int, viewOverview bool) {
	viewOverview = strings.EqualFold(strings.TrimSpace(r.FormValue("view_overview")), "true") ||
		strings.TrimSpace(r.FormValue("view_overview")) == "1"
	if viewOverview {
		return 0, true
	}
	if raw := strings.TrimSpace(r.FormValue("view_step")); raw != "" {
		if v, err := strconv.Atoi(raw); err == nil && v >= 0 {
			return v, false
		}
	}
	return fallbackStep, false
}

func (h *Handler) handleHTMXCreateTutorialComment(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	stepIndex := parseIntForm(r, "step_index")
	filePath := strings.TrimSpace(r.FormValue("file_path"))
	side := strings.TrimSpace(r.FormValue("side"))
	if side == "" {
		if filePath == "" {
			side = store.SideGeneral
		} else {
			side = store.TutorialCommentSideFile
		}
	}
	var parentID *int64
	if rawParent := strings.TrimSpace(r.FormValue("parent_id")); rawParent != "" {
		if v, err := strconv.ParseInt(rawParent, 10, 64); err == nil && v > 0 {
			parentID = new(v)
		}
	}
	in := &store.AddTutorialCommentInput{
		TutorialID: tutorialID,
		StepIndex:  stepIndex,
		ParentID:   parentID,
		FilePath:   filePath,
		Side:       side,
		StartLine:  parseIntForm(r, "start_line"),
		EndLine:    parseIntForm(r, "end_line"),
		Author:     store.CommentAuthorHuman,
		Body:       strings.TrimSpace(r.FormValue("body")),
	}
	var err error
	if h.actions.CreateTutorialComment != nil {
		_, err = h.actions.CreateTutorialComment(r.Context(), in)
	} else {
		_, err = h.actions.Store.AddTutorialComment(r.Context(), in)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	viewStep, viewOverview := parseTutorialViewContext(r, stepIndex)
	h.writeTutorialQuestionsOOB(w, r, tutorialID, viewStep, viewOverview, filePath)
}

func (h *Handler) handleHTMXTutorialCommentStatus(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	commentID, err := parseInt64Path(r, "commentID")
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	status := strings.TrimSpace(r.FormValue("status"))
	var updated store.TutorialComment
	if h.actions.UpdateTutorialCommentStatus != nil {
		updated, err = h.actions.UpdateTutorialCommentStatus(r.Context(), tutorialID, commentID, status)
	} else {
		updated, err = h.actions.Store.UpdateTutorialCommentStatus(r.Context(), tutorialID, commentID, status)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	viewStep, viewOverview := parseTutorialViewContext(r, updated.StepIndex)
	h.writeTutorialQuestionsOOB(w, r, tutorialID, viewStep, viewOverview, "")
}
