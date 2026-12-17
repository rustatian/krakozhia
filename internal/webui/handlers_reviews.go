package webui

import (
	"bytes"
	"context"
	"fmt"
	"html"
	"net/http"
	"net/url"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/a-h/templ"

	"github.com/rustatian/krakozhia/internal/store"
)

type reviewFileIndexDTO struct {
	ID               int64  `json:"id"`
	Path             string `json:"path"`
	OldPath          string `json:"old_path,omitempty"`
	ChangeType       string `json:"change_type"`
	AddedLines       int    `json:"added_lines"`
	DeletedLines     int    `json:"deleted_lines"`
	OmittedReason    string `json:"omitted_reason,omitempty"`
	Viewed           bool   `json:"viewed"`
	FindingCount     int    `json:"finding_count"`
	OpenCommentCount int    `json:"open_comment_count"`
}

type annotationDescriptorDTO struct {
	ID       string `json:"id"`
	Kind     string `json:"kind"`
	FilePath string `json:"file_path"`
	Side     string `json:"side"`
	Line     int    `json:"line"`
	Category string `json:"category,omitempty"`
	HTML     string `json:"html"`
}

type reviewConfigDTO struct {
	ReviewID        string                    `json:"review_id"`
	Revision        int                       `json:"revision"`
	RevisionStatus  string                    `json:"revision_status"`
	CompareRevision int                       `json:"compare_revision"`
	CompareMode     bool                      `json:"compare_mode"`
	Files           []reviewFileIndexDTO      `json:"files"`
	Annotations     []annotationDescriptorDTO `json:"annotations"`
	InitialTab      string                    `json:"initial_tab,omitempty"`
	InitialFile     string                    `json:"initial_file,omitempty"`
	InitialView     string                    `json:"initial_view,omitempty"`
	InitialDiff     string                    `json:"initial_diff,omitempty"`
}

type reviewAnnotationsResponseDTO struct {
	Annotations     []annotationDescriptorDTO `json:"annotations"`
	Files           []reviewFileIndexDTO      `json:"files"`
	ActionableCount int                       `json:"actionable_count"`
	DiscussionCount int                       `json:"discussion_count"`
}

type hxRefreshAnnotationsEvent struct {
	File          string `json:"file,omitempty"`
	CloseComposer string `json:"closeComposer,omitempty"`
}

type hxReviewTriggers struct {
	RefreshAnnotations *hxRefreshAnnotationsEvent `json:"krakozhia:refresh-annotations,omitzero"`
}

func (h *Handler) registerReviewRoutes() {
	h.mux.HandleFunc("GET /reviews", h.handleReviewsInboxPage)
	h.mux.HandleFunc("GET /reviews/{id}", h.handleReviewWorkbenchPage)

	h.mux.HandleFunc("GET /reviews/{id}/partials/header", h.handleReviewPartialHeader)
	h.mux.HandleFunc("GET /reviews/{id}/partials/audit", h.handleReviewPartialAudit)
	h.mux.HandleFunc("GET /reviews/{id}/partials/fix-queue", h.handleReviewPartialFixQueue)
	h.mux.HandleFunc("GET /reviews/{id}/partials/findings", h.handleReviewPartialFindings)
	h.mux.HandleFunc("GET /reviews/{id}/partials/discussion", h.handleReviewPartialDiscussion)
	h.mux.HandleFunc("GET /reviews/{id}/partials/annotations", h.handleReviewPartialAnnotations)
	h.mux.HandleFunc("GET /reviews/{id}/partials/audit-prompts", h.handleReviewPartialAuditPrompts)

	h.mux.HandleFunc("POST /reviews/{id}/htmx/status", h.handleHTMXReviewStatus)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/inbox-status", h.handleHTMXReviewInboxStatus)
	h.mux.HandleFunc("DELETE /reviews/{id}/htmx", h.handleHTMXDeleteReview)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/sync", h.handleHTMXSyncReview)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/learn-pr", h.handleHTMXLearnPR)

	h.mux.HandleFunc("POST /reviews/{id}/htmx/comments", h.handleHTMXCreateReviewComment)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/comments/{commentID}/status", h.handleHTMXReviewCommentStatus)

	h.mux.HandleFunc("POST /reviews/{id}/htmx/audits/start", h.handleHTMXStartReviewAudit)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/audits/{auditID}/cancel", h.handleHTMXCancelReviewAudit)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/audits/{auditID}/runs/{reviewer}/retry", h.handleHTMXRetryReviewAuditRun)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/audits/{auditID}/findings/{findingID}/decision", h.handleHTMXFindingDecision)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/audits/{auditID}/findings/{findingID}/ask", h.handleHTMXAskFinding)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/audits/{auditID}/stage-confirmed", h.handleHTMXStageConfirmed)
	h.mux.HandleFunc("POST /reviews/{id}/htmx/audits/{auditID}/fix-plan", h.handleHTMXSubmitFixPlan)
}

func (h *Handler) reviewAgentOnline(reviewID string) bool {
	if h.actions.ReviewPresence == nil {
		return false
	}
	return h.actions.ReviewPresence(reviewID)
}

func (h *Handler) handleReviewsInboxPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	projectFilter := strings.TrimSpace(r.URL.Query().Get("project"))
	statusFilter := strings.TrimSpace(r.URL.Query().Get("status"))

	reviews, err := h.actions.Store.ListReviews(ctx, &store.ReviewFilter{
		Project: projectFilter,
		Status:  statusFilter,
		Limit:   100,
	})
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	data := ReviewsInboxData{
		ProjectFilter: projectFilter,
		StatusFilter:  statusFilter,
		Projects:      h.listProjectNames(ctx),
		Reviews:       reviews,
		Now:           time.Now().UTC(),
	}
	meta := h.pageMeta("Reviews", "reviews", []Breadcrumb{{Label: "Reviews"}})
	renderOK(w, r, ReviewsInboxPage(meta, data))
}

func buildCompareFilesMeta(baseFiles, headFiles []store.ReviewFileMeta) []store.ReviewFileMeta {
	baseByPath := make(map[string]store.ReviewFileMeta, len(baseFiles))
	for i := range baseFiles {
		baseByPath[baseFiles[i].Path] = baseFiles[i]
	}
	headByPath := make(map[string]store.ReviewFileMeta, len(headFiles))
	out := make([]store.ReviewFileMeta, 0, len(headFiles))
	for i := range headFiles {
		hf := headFiles[i]
		headByPath[hf.Path] = hf
		bf, existed := baseByPath[hf.Path]
		if !existed {
			hf.AddedLines = 0
			hf.DeletedLines = 0
			out = append(out, hf)
			continue
		}
		// When AfterSHA is missing in both revisions, treat the file as potentially changed so compare never drops edits.
		sameContent := bf.AfterSHA != "" && hf.AfterSHA != "" && bf.AfterSHA == hf.AfterSHA && bf.ChangeType == hf.ChangeType
		if sameContent {
			continue
		}
		switch {
		case bf.ChangeType == store.FileChangeDeleted && hf.ChangeType != store.FileChangeDeleted:
			hf.ChangeType = store.FileChangeAdded
		case bf.ChangeType != store.FileChangeDeleted && hf.ChangeType == store.FileChangeDeleted:
			hf.ChangeType = store.FileChangeDeleted
		default:
			hf.ChangeType = store.FileChangeModified
		}
		hf.AddedLines = 0
		hf.DeletedLines = 0
		out = append(out, hf)
	}
	for i := range baseFiles {
		bf := baseFiles[i]
		if _, exists := headByPath[bf.Path]; exists {
			continue
		}
		// File was changed in baseRev and reverted to base_sha in headRev.
		switch bf.ChangeType {
		case store.FileChangeAdded:
			bf.ChangeType = store.FileChangeDeleted
		case store.FileChangeDeleted:
			bf.ChangeType = store.FileChangeAdded
		default:
			bf.ChangeType = store.FileChangeModified
		}
		bf.AddedLines = 0
		bf.DeletedLines = 0
		out = append(out, bf)
	}
	slices.SortFunc(out, func(a, b store.ReviewFileMeta) int {
		return strings.Compare(a.Path, b.Path)
	})
	return out
}

func renderComponentToString(ctx context.Context, c templ.Component) string {
	var buf bytes.Buffer
	if err := c.Render(ctx, &buf); err != nil {
		return ""
	}
	return buf.String()
}

func buildReviewAnnotations(ctx context.Context, page *store.ReviewPageData, compareRev int, agentOnline bool, onlyFile string) []annotationDescriptorDTO {
	out := []annotationDescriptorDTO{}
	audit := page.LatestAudit
	eligible := countAllEligibleFindings(audit)
	canDecide := audit != nil && CanInteractWithFixQueue(page.Review.Status, audit.Audit.Status, eligible, agentOnline)

	// Scope inline diff findings strictly to audits matching the currently viewed revision.
	if audit != nil && audit.Audit.Revision == page.Revision.Revision {
		for i := range audit.Findings {
			f := &audit.Findings[i]
			if f.FilePath == "" || f.DuplicateOfID != nil {
				continue
			}
			if f.TriageStatus == store.FindingTriageDismissed && f.HumanDecision != store.FindingHumanApproved {
				continue
			}
			if onlyFile != "" && f.FilePath != onlyFile {
				continue
			}
			line := max(f.EndLine, f.StartLine)
			rendered := renderComponentToString(ctx, ReviewFindingCard(page.Review.ID, audit.Audit.ID, audit.Audit.Status, page.Revision.Revision, compareRev, *f, canDecide && f.FixedInRevision == 0, false))
			out = append(out, annotationDescriptorDTO{
				ID:       fmt.Sprintf("finding-%d", f.ID),
				Kind:     "finding",
				FilePath: f.FilePath,
				Side:     f.Side,
				Line:     line,
				Category: f.Category,
				HTML:     rendered,
			})
		}
	}

	// Scope inline diff comments to the viewed revision so line anchors stay exact.
	for i := range page.Comments {
		th := &page.Comments[i]
		if th.Root.FilePath == "" || th.Root.Side == store.SideGeneral {
			continue
		}
		if th.Root.Revision > 0 && th.Root.Revision != page.Revision.Revision {
			continue
		}
		if onlyFile != "" && th.Root.FilePath != onlyFile {
			continue
		}
		line := max(th.Root.EndLine, th.Root.StartLine)
		rendered := renderComponentToString(ctx, ReviewCommentThreadCard(page.Review.ID, page.Revision.Revision, compareRev, *th, false))
		out = append(out, annotationDescriptorDTO{
			ID:       fmt.Sprintf("comment-%d", th.Root.ID),
			Kind:     "comment",
			FilePath: th.Root.FilePath,
			Side:     th.Root.Side,
			Line:     line,
			HTML:     rendered,
		})
	}
	return out
}

func buildReviewFileIndex(files []store.ReviewFileMeta, page *store.ReviewPageData) []reviewFileIndexDTO {
	findingCounts := make(map[string]int)
	if page.LatestAudit != nil && page.LatestAudit.Audit.Revision == page.Revision.Revision {
		for i := range page.LatestAudit.Findings {
			f := &page.LatestAudit.Findings[i]
			if f.FilePath == "" || f.DuplicateOfID != nil || f.FixedInRevision > 0 {
				continue
			}
			if f.TriageStatus == store.FindingTriageDismissed && f.HumanDecision != store.FindingHumanApproved {
				continue
			}
			findingCounts[f.FilePath]++
		}
	}
	openComments := make(map[string]int)
	for i := range page.Comments {
		th := &page.Comments[i]
		if th.Root.FilePath != "" && th.Root.Status == store.CommentStatusOpen {
			if th.Root.Revision == 0 || th.Root.Revision == page.Revision.Revision {
				openComments[th.Root.FilePath]++
			}
		}
	}

	out := make([]reviewFileIndexDTO, 0, len(files))
	for i := range files {
		f := &files[i]
		out = append(out, reviewFileIndexDTO{
			ID:               f.ID,
			Path:             f.Path,
			OldPath:          f.OldPath,
			ChangeType:       f.ChangeType,
			AddedLines:       f.AddedLines,
			DeletedLines:     f.DeletedLines,
			OmittedReason:    f.OmittedReason,
			Viewed:           f.Viewed,
			FindingCount:     findingCounts[f.Path],
			OpenCommentCount: openComments[f.Path],
		})
	}
	return out
}

func (h *Handler) handleReviewWorkbenchPage(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	reviewID := strings.TrimSpace(r.PathValue("id"))
	revision := parseIntQuery(r, "revision")
	compareRev := parseIntQuery(r, "compare")
	initialTab := strings.TrimSpace(r.URL.Query().Get("tab"))
	initialFile := strings.TrimSpace(r.URL.Query().Get("file"))

	page, err := h.actions.Store.GetReviewPageData(ctx, reviewID, revision)
	if err != nil {
		writeHTMXError(w, err)
		return
	}

	files := page.Files
	compareMode := compareRev > 0 && compareRev < page.Revision.Revision
	if compareMode {
		baseFiles, err := h.actions.Store.GetReviewFilesMeta(ctx, reviewID, compareRev)
		if err == nil {
			files = buildCompareFilesMeta(baseFiles, page.Files)
		} else {
			compareMode = false
			compareRev = 0
		}
	}

	agentOnline := h.reviewAgentOnline(page.Review.ID)
	annotations := []annotationDescriptorDTO{}
	if !compareMode {
		annotations = buildReviewAnnotations(ctx, &page, compareRev, agentOnline, "")
	}

	initialView := strings.TrimSpace(r.URL.Query().Get("view"))
	if initialView != "focused" && initialView != "stream" {
		initialView = ""
	}
	initialDiff := strings.TrimSpace(r.URL.Query().Get("diff"))
	if initialDiff != "unified" && initialDiff != "split" {
		initialDiff = ""
	}

	cfg := reviewConfigDTO{
		ReviewID:        page.Review.ID,
		Revision:        page.Revision.Revision,
		RevisionStatus:  page.Revision.Status,
		CompareRevision: compareRev,
		CompareMode:     compareMode,
		Files:           buildReviewFileIndex(files, &page),
		Annotations:     annotations,
		InitialTab:      initialTab,
		InitialFile:     initialFile,
		InitialView:     initialView,
		InitialDiff:     initialDiff,
	}

	viewData := ReviewWorkbenchViewData{
		Page:            page,
		Files:           files,
		CompareRevision: compareRev,
		CompareMode:     compareMode,
		AgentOnline:     agentOnline,
		InitialTab:      initialTab,
		InitialFile:     initialFile,
		Config:          cfg,
		Now:             time.Now().UTC(),
	}

	meta := PageMeta{
		Title:     page.Review.Title,
		ActiveNav: "reviews",
		Breadcrumbs: []Breadcrumb{
			{Label: "Reviews", Href: "/reviews"},
			{Label: page.Review.Project, Href: "/projects/" + url.PathEscape(page.Review.Project)},
			{Label: page.Review.Title},
		},
		Assets:         h.assets,
		Workbench:      true,
		LoadDiffIsland: true,
	}
	renderOK(w, r, ReviewWorkbenchPage(meta, viewData))
}

func (h *Handler) handleReviewPartialHeader(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, parseIntQuery(r, "revision"))
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, ReviewHeaderActions(page, parseIntQuery(r, "compare")))
}

func (h *Handler) handleReviewPartialAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, parseIntQuery(r, "revision"))
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, ReviewAuditStrip(page, parseIntQuery(r, "compare"), h.reviewAgentOnline(reviewID)))
}

func (h *Handler) handleReviewPartialAuditPrompts(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.URL.Query().Get("audit"))
	runs, err := h.actions.Store.ListReviewAuditRunPrompts(r.Context(), reviewID, auditID)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, AuditPromptsPartial(auditID, runs))
}

func (h *Handler) handleReviewPartialFixQueue(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, parseIntQuery(r, "revision"))
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, ReviewFixQueueBar(page, parseIntQuery(r, "compare"), h.reviewAgentOnline(reviewID)))
}

func (h *Handler) handleReviewPartialFindings(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, parseIntQuery(r, "revision"))
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, ReviewFindingsPanel(page, parseIntQuery(r, "compare"), h.reviewAgentOnline(reviewID)))
}

func (h *Handler) handleReviewPartialDiscussion(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, parseIntQuery(r, "revision"))
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, ReviewDiscussionPanel(page, parseIntQuery(r, "compare")))
}

func (h *Handler) handleReviewPartialAnnotations(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	onlyFile := strings.TrimSpace(r.URL.Query().Get("file"))
	compareRev := parseIntQuery(r, "compare")
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, parseIntQuery(r, "revision"))
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	agentOnline := h.reviewAgentOnline(reviewID)
	anns := buildReviewAnnotations(r.Context(), &page, compareRev, agentOnline, onlyFile)
	actionable, _, _ := countActionableFindings(page.LatestAudit)
	writeJSON(w, reviewAnnotationsResponseDTO{
		Annotations:     anns,
		Files:           buildReviewFileIndex(page.Files, &page),
		ActionableCount: actionable,
		DiscussionCount: len(page.Comments),
	})
}

func (h *Handler) writeReviewOOBRefresh(w http.ResponseWriter, r *http.Request, reviewID string, viewRev, compareRev int, filePath, closeComposer string) {
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, viewRev)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	setHXTrigger(w, hxReviewTriggers{
		RefreshAnnotations: &hxRefreshAnnotationsEvent{
			File:          filePath,
			CloseComposer: closeComposer,
		},
	})
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)

	ctx := r.Context()
	online := h.reviewAgentOnline(reviewID)
	parts := []templ.Component{
		ReviewHeaderActions(page, compareRev),
		ReviewAuditStrip(page, compareRev, online),
		ReviewFindingsPanel(page, compareRev, online),
		ReviewDiscussionPanel(page, compareRev),
		ReviewFixQueueBar(page, compareRev, online),
	}
	for _, p := range parts {
		htmlStr := renderComponentToString(ctx, p)
		if idx := strings.IndexByte(htmlStr, '>'); idx > 0 {
			_, _ = w.Write([]byte(htmlStr[:idx] + ` hx-swap-oob="true"` + htmlStr[idx:]))
		}
	}
}

func (h *Handler) handleHTMXReviewStatus(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	status := strings.TrimSpace(r.FormValue("status"))
	expectedRev := parseIntForm(r, "expected_revision")
	viewRev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")

	var err error
	if h.actions.UpdateReviewStatus != nil {
		_, err = h.actions.UpdateReviewStatus(r.Context(), reviewID, status, expectedRev)
	} else {
		_, err = h.actions.Store.UpdateReviewStatus(r.Context(), reviewID, status, expectedRev)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, viewRev)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	setHXTrigger(w, hxReviewTriggers{
		RefreshAnnotations: &hxRefreshAnnotationsEvent{},
	})
	ctx := r.Context()
	online := h.reviewAgentOnline(reviewID)
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)
	_ = ReviewHeaderActions(page, compareRev).Render(ctx, w)
	for _, p := range []templ.Component{
		ReviewAuditStrip(page, compareRev, online),
		ReviewFindingsPanel(page, compareRev, online),
		ReviewFixQueueBar(page, compareRev, online),
	} {
		htmlStr := renderComponentToString(ctx, p)
		if idx := strings.IndexByte(htmlStr, '>'); idx > 0 {
			_, _ = w.Write([]byte(htmlStr[:idx] + ` hx-swap-oob="true"` + htmlStr[idx:]))
		}
	}
}

func (h *Handler) handleHTMXReviewInboxStatus(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	status := strings.TrimSpace(r.FormValue("status"))
	expectedRev := parseIntForm(r, "expected_revision")

	var err error
	if h.actions.UpdateReviewStatus != nil {
		_, err = h.actions.UpdateReviewStatus(r.Context(), reviewID, status, expectedRev)
	} else {
		_, err = h.actions.Store.UpdateReviewStatus(r.Context(), reviewID, status, expectedRev)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	summaries, err := h.actions.Store.ListReviews(r.Context(), &store.ReviewFilter{Status: "all", Limit: 200})
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	for i := range summaries {
		if summaries[i].ID == reviewID {
			renderOK(w, r, ReviewInboxRow(summaries[i], time.Now().UTC()))
			return
		}
	}
	w.Header().Set("Hx-Redirect", "/reviews")
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleHTMXDeleteReview(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	var err error
	if h.actions.DeleteReview != nil {
		err = h.actions.DeleteReview(r.Context(), reviewID)
	} else {
		err = h.actions.Store.DeleteReview(r.Context(), reviewID)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	w.Header().Set("Hx-Redirect", "/reviews")
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleHTMXSyncReview(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	if h.actions.SyncReviewBranch == nil {
		writeHTMXError(w, fmt.Errorf("%w: branch sync is not configured", ErrServiceUnavailable))
		return
	}
	newRev, err := h.actions.SyncReviewBranch(r.Context(), reviewID)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	w.Header().Set("Hx-Redirect", fmt.Sprintf("/reviews/%s?revision=%d", url.PathEscape(reviewID), newRev))
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleHTMXLearnPR(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	focus := strings.TrimSpace(r.FormValue("focus_prompt"))
	var (
		tut store.Tutorial
		err error
	)
	if h.actions.RequestTutorial != nil {
		tut, err = h.actions.RequestTutorial(r.Context(), reviewID, focus)
	} else {
		tut, err = h.actions.Store.RequestTutorialFromReview(r.Context(), reviewID, focus)
	}
	if err != nil {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = fmt.Fprintf(w, `<div class="banner banner--danger">%s</div>`, html.EscapeString(err.Error()))
		return
	}
	w.Header().Set("Hx-Redirect", "/tutorials/"+url.PathEscape(tut.ID))
	w.WriteHeader(http.StatusOK)
}

func (h *Handler) handleHTMXCreateReviewComment(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	body := strings.TrimSpace(r.FormValue("body"))
	filePath := strings.TrimSpace(r.FormValue("file_path"))
	side := strings.TrimSpace(r.FormValue("side"))
	if side == "" {
		if filePath == "" {
			side = store.SideGeneral
		} else {
			side = store.SideAfter
		}
	}
	viewRev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")
	var parentID *int64
	if rawParent := strings.TrimSpace(r.FormValue("parent_id")); rawParent != "" {
		if v, err := strconv.ParseInt(rawParent, 10, 64); err == nil && v > 0 {
			parentID = new(v)
		}
	}
	in := &store.AddReviewCommentInput{
		ReviewID:  reviewID,
		Revision:  viewRev,
		ParentID:  parentID,
		FilePath:  filePath,
		Side:      side,
		StartLine: parseIntForm(r, "start_line"),
		EndLine:   parseIntForm(r, "end_line"),
		Author:    store.CommentAuthorHuman,
		Body:      body,
	}
	var err error
	if h.actions.CreateReviewComment != nil {
		_, err = h.actions.CreateReviewComment(r.Context(), in)
	} else {
		_, err = h.actions.Store.AddReviewComment(r.Context(), in)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	h.writeReviewOOBRefresh(w, r, reviewID, viewRev, compareRev, filePath, filePath)
}

func (h *Handler) handleHTMXReviewCommentStatus(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	viewRev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")
	commentID, err := parseInt64Path(r, "commentID")
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	status := strings.TrimSpace(r.FormValue("status"))
	var updated store.ReviewComment
	if h.actions.UpdateReviewCommentStatus != nil {
		updated, err = h.actions.UpdateReviewCommentStatus(r.Context(), reviewID, commentID, status)
	} else {
		updated, err = h.actions.Store.UpdateReviewCommentStatus(r.Context(), reviewID, commentID, status)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	h.writeReviewOOBRefresh(w, r, reviewID, viewRev, compareRev, updated.FilePath, "")
}

func (h *Handler) handleHTMXStartReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	if h.actions.StartReviewAudit == nil {
		writeHTMXError(w, fmt.Errorf("%w: review audits are not configured", ErrServiceUnavailable))
		return
	}
	rev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")
	mode := strings.TrimSpace(r.FormValue("mode"))
	if _, err := h.actions.StartReviewAudit(r.Context(), reviewID, rev, mode, nil); err != nil {
		writeHTMXError(w, err)
		return
	}
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, rev)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, ReviewAuditStrip(page, compareRev, h.reviewAgentOnline(reviewID)))
}

func (h *Handler) handleHTMXCancelReviewAudit(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	viewRev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")
	if h.actions.CancelReviewAudit == nil {
		writeHTMXError(w, fmt.Errorf("%w: review audits are not configured", ErrServiceUnavailable))
		return
	}
	if _, err := h.actions.CancelReviewAudit(r.Context(), reviewID, auditID, "cancelled from web ui"); err != nil {
		writeHTMXError(w, err)
		return
	}
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, viewRev)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, ReviewAuditStrip(page, compareRev, h.reviewAgentOnline(reviewID)))
}

func (h *Handler) handleHTMXRetryReviewAuditRun(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	reviewer := strings.TrimSpace(r.PathValue("reviewer"))
	viewRev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")
	if h.actions.RetryReviewAuditRun == nil {
		writeHTMXError(w, fmt.Errorf("%w: review audits are not configured", ErrServiceUnavailable))
		return
	}
	if _, err := h.actions.RetryReviewAuditRun(r.Context(), reviewID, auditID, reviewer); err != nil {
		writeHTMXError(w, err)
		return
	}
	page, err := h.actions.Store.GetReviewPageData(r.Context(), reviewID, viewRev)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	renderOK(w, r, ReviewAuditStrip(page, compareRev, h.reviewAgentOnline(reviewID)))
}

func (h *Handler) handleHTMXFindingDecision(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	viewRev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")
	findingID, err := parseInt64Path(r, "findingID")
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	decision := strings.TrimSpace(r.FormValue("decision"))
	var detail store.ReviewAuditDetail
	if h.actions.SetReviewFindingDecision != nil {
		detail, err = h.actions.SetReviewFindingDecision(r.Context(), reviewID, auditID, findingID, decision)
	} else {
		detail, err = h.actions.Store.SetReviewFindingHumanDecision(r.Context(), &store.SetReviewFindingDecisionInput{
			ReviewID:  reviewID,
			AuditID:   auditID,
			FindingID: findingID,
			Decision:  decision,
		})
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	filePath := ""
	for i := range detail.Findings {
		if detail.Findings[i].ID == findingID {
			filePath = detail.Findings[i].FilePath
			break
		}
	}
	h.writeReviewOOBRefresh(w, r, reviewID, viewRev, compareRev, filePath, "")
}

func (h *Handler) handleHTMXAskFinding(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	viewRev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")
	findingID, err := parseInt64Path(r, "findingID")
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	bodyMD := strings.TrimSpace(r.FormValue("body_md"))
	if h.actions.AskReviewFinding == nil {
		writeHTMXError(w, fmt.Errorf("%w: finding Q&A is not configured", ErrServiceUnavailable))
		return
	}
	detail, err := h.actions.AskReviewFinding(r.Context(), reviewID, auditID, findingID, bodyMD)
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	filePath := ""
	for i := range detail.Findings {
		if detail.Findings[i].ID == findingID {
			filePath = detail.Findings[i].FilePath
			break
		}
	}
	h.writeReviewOOBRefresh(w, r, reviewID, viewRev, compareRev, filePath, "")
}

func (h *Handler) handleHTMXStageConfirmed(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	viewRev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")

	var err error
	if h.actions.StageConfirmedFindings != nil {
		_, err = h.actions.StageConfirmedFindings(r.Context(), reviewID, auditID)
	} else {
		_, err = h.actions.Store.StageConfirmedReviewFindings(r.Context(), reviewID, auditID)
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	h.writeReviewOOBRefresh(w, r, reviewID, viewRev, compareRev, "", "")
}

func (h *Handler) handleHTMXSubmitFixPlan(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	auditID := strings.TrimSpace(r.PathValue("auditID"))
	viewRev := parseIntForm(r, "revision")
	compareRev := parseIntForm(r, "compare")
	preset := strings.TrimSpace(r.FormValue("preset"))

	var (
		useQueued bool
		err       error
	)
	switch preset {
	case "queued":
		useQueued = true
	case "none":
		useQueued = false
	default:
		writeHTMXError(w, fmt.Errorf("%w: unknown fix plan preset %q", store.ErrInvalidInput, preset))
		return
	}

	switch {
	case h.actions.SubmitReviewFixPlan != nil:
		_, err = h.actions.SubmitReviewFixPlan(r.Context(), reviewID, auditID, nil, useQueued)
	case useQueued:
		_, err = h.actions.Store.SubmitQueuedReviewFixPlan(r.Context(), reviewID, auditID)
	default:
		_, err = h.actions.Store.SubmitReviewFixPlan(r.Context(), &store.SubmitReviewFixPlanInput{
			ReviewID:           reviewID,
			AuditID:            auditID,
			ApprovedFindingIDs: nil,
		})
	}
	if err != nil {
		writeHTMXError(w, err)
		return
	}
	h.writeReviewOOBRefresh(w, r, reviewID, viewRev, compareRev, "", "")
}
