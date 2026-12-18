package server_test

import (
	"compress/gzip"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestWebUIServerRoutingAndCSRF(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "test-token",
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	t.Cleanup(srv.Close)
	h := srv.Handler()

	cases := []struct {
		name       string
		method     string
		target     string
		secFetch   string
		origin     string
		wantStatus int
	}{
		{name: "unknown api returns 404", method: http.MethodGet, target: "/api/v1/nonexistent", wantStatus: http.StatusNotFound},
		{name: "unknown ui api returns 404", method: http.MethodGet, target: "/ui/api/nonexistent", wantStatus: http.StatusNotFound},
		{name: "unknown reviews api returns 404", method: http.MethodGet, target: "/reviews/api/nonexistent", wantStatus: http.StatusNotFound},
		{name: "unknown tutorials api returns 404", method: http.MethodGet, target: "/tutorials/api/nonexistent", wantStatus: http.StatusNotFound},
		{name: "missing static asset returns 404", method: http.MethodGet, target: "/assets/nonexistent.js", wantStatus: http.StatusNotFound},
		{name: "dotfile returns 404", method: http.MethodGet, target: "/.gitkeep", wantStatus: http.StatusNotFound},
		{name: "cross-site htmx mutation blocked", method: http.MethodPost, target: "/reviews/rev_1/htmx/status", secFetch: "cross-site", wantStatus: http.StatusForbidden},
		{name: "cross-origin review viewed blocked", method: http.MethodPost, target: "/reviews/api/reviews/rev_1/files/1/viewed", origin: "https://evil.example", wantStatus: http.StatusForbidden},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(tc.method, tc.target, http.NoBody)
			if tc.secFetch != "" {
				req.Header.Set("Sec-Fetch-Site", tc.secFetch)
			}
			if tc.origin != "" {
				req.Header.Set("Origin", tc.origin)
				req.Host = "127.0.0.1:8080"
			}
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%q)", rec.Code, tc.wantStatus, rec.Body.String())
			}
		})
	}
}

func TestWebUIServerEndToEndSSRAndHTMX(t *testing.T) {
	st := openServerTestStore(t)
	srv := server.New(server.Config{
		Store:     st,
		Inference: &fakeInference{},
		Token:     "test-token",
		PublicURL: "https://kb.example.com",
		Version:   "test",
	})
	t.Cleanup(srv.Close)
	h := srv.Handler()

	const sentinelBody = "SENTINEL_LARGE_FILE_BODY_MUST_NOT_BE_IN_HTML"
	rev, err := st.CreateReview(t.Context(), &store.CreateReviewInput{
		Project:      "demo",
		RepoFullName: "rustatian/demo",
		Title:        "HTMX Workbench Smoke Review",
		Branch:       "feat/htmx",
		BaseRef:      "main",
		BaseSHA:      "1111111",
		HeadSHA:      "2222222",
		Files: []store.ReviewFileInput{
			{
				Path:          "main.go",
				ChangeType:    store.FileChangeModified,
				AddedLines:    2,
				DeletedLines:  1,
				BeforeContent: "package main\n",
				AfterContent:  "package main\n// " + sentinelBody + "\n",
				UnifiedDiff:   "@@ -1 +1,2 @@\n package main\n+// " + sentinelBody + "\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := st.SaveReviewNotes(t.Context(), &store.SaveReviewNotesInput{
		ReviewID:  rev.ID,
		Revision:  1,
		SummaryMD: "Short summary.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}

	// Seed domain entities across KB pages so each route test verifies real domain output.
	if _, err := st.SaveDocument(t.Context(), store.SaveDocumentInput{
		Project: "demo",
		Name:    "doc-ssr-check",
		DocType: "spec",
		Title:   "SSR Architecture Spec",
		Content: "# Spec\n\nBody text.",
	}); err != nil {
		t.Fatalf("SaveDocument: %v", err)
	}
	if _, err := st.SaveLearning(t.Context(), store.SaveLearningInput{
		ID:       "learn-ssr-check",
		Project:  "demo",
		Category: "engineering",
		Title:    "Verify atomic learning scope",
		Content:  "Always validate languages before saving project scope.",
		Status:   store.LearningStatusCandidate,
	}); err != nil {
		t.Fatalf("SaveLearning: %v", err)
	}
	if _, err := st.SaveResource(t.Context(), &store.SaveResourceInput{
		ID:         "res-ssr-check",
		Title:      "Pierre Diffs Reference",
		URL:        "https://diffs.com",
		WhenToRead: "When modifying diff rendering.",
		Project:    "demo",
	}); err != nil {
		t.Fatalf("SaveResource: %v", err)
	}
	tut, err := st.CreateTutorial(t.Context(), &store.CreateTutorialInput{
		Project: "demo",
		Title:   "Step Zero Walkthrough",
		Manual:  true,
	})
	if err != nil {
		t.Fatalf("CreateTutorial: %v", err)
	}
	if _, err := st.ReplaceTutorialSteps(t.Context(), tut.ID, "", []store.TutorialStepUploadInput{
		{
			StepIndex: 0,
			Title:     "Bootstrap package",
			Files: []store.TutorialStepFileInput{
				{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"},
			},
		},
	}); err != nil {
		t.Fatalf("ReplaceTutorialSteps: %v", err)
	}

	// Verify invalid language input does not partially mutate learning project scope.
	scopeForm := url.Values{}
	scopeForm.Set("project", "other-proj")
	scopeForm.Set("languages", "go rust")
	scopeReq := httptest.NewRequest(http.MethodPost, "/ui/htmx/learnings/learn-ssr-check/meta", strings.NewReader(scopeForm.Encode()))
	scopeReq.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	scopeRec := httptest.NewRecorder()
	h.ServeHTTP(scopeRec, scopeReq)
	if scopeRec.Code != http.StatusBadRequest {
		t.Fatalf("POST invalid learning meta status = %d, want 400 (body=%q)", scopeRec.Code, scopeRec.Body.String())
	}
	gotLearning, err := st.GetLearning(t.Context(), "learn-ssr-check")
	if err != nil {
		t.Fatalf("GetLearning: %v", err)
	}
	if gotLearning.Project != "demo" {
		t.Fatalf("invalid language update must not commit project change: got %q, want %q", gotLearning.Project, "demo")
	}

	pageCases := []struct {
		name         string
		route        string
		wantSnippets []string
	}{
		{name: "home projects overview", route: "/", wantSnippets: []string{"<h1 class=\"page-title\">Projects</h1>", "Open Reviews", "Documents"}},
		{name: "projects list with stats", route: "/projects", wantSnippets: []string{"<h1 class=\"page-title\">Projects</h1>", "Learnings", "Resources"}},
		{name: "project detail with reviews tutorials resources", route: "/projects/demo", wantSnippets: []string{"SSR Architecture Spec", "HTMX Workbench Smoke Review", "Step Zero Walkthrough", "Pierre Diffs Reference"}},
		{name: "reviews inbox", route: "/reviews", wantSnippets: []string{"HTMX Workbench Smoke Review", `value="all"`}},
		{name: "tutorials overview renders step 0 and archive without step param", route: "/tutorials/" + tut.ID, wantSnippets: []string{"0. Bootstrap package", `archive.tar.gz"`}},
		{name: "tutorial step 0 loads diff island", route: "/tutorials/" + tut.ID + "?step=0", wantSnippets: []string{"Step 0: Bootstrap package", "data-tutorial-workbench", "tutorial-workbench-config"}},
		{name: "learnings page renders seeded candidate", route: "/learnings", wantSnippets: []string{"Verify atomic learning scope", "learnings-merge-form"}},
		{name: "resources page renders seeded resource", route: "/resources", wantSnippets: []string{"Pierre Diffs Reference"}},
		{name: "instructions page renders AGENTS.md controls", route: "/instructions", wantSnippets: []string{"AGENTS.md", "mode=edit"}},
		{name: "prompts page renders read-only base templates and bundled skill", route: "/prompts", wantSnippets: []string{"Agent Prompts &amp; Injected Skills", "full-audit", "krakozhia"}},
		{name: "jobs page renders polling table", route: "/jobs", wantSnippets: []string{`hx-get="/ui/htmx/jobs/table?`}},
	}
	for _, tc := range pageCases {
		t.Run(tc.name, func(t *testing.T) {
			req := httptest.NewRequest(http.MethodGet, tc.route, http.NoBody)
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != http.StatusOK {
				t.Fatalf("GET %s status = %d, want 200 (body=%q)", tc.route, rec.Code, rec.Body.String())
			}
			if !strings.Contains(rec.Header().Get("Content-Type"), "text/html") {
				t.Fatalf("GET %s Content-Type = %q, want text/html", tc.route, rec.Header().Get("Content-Type"))
			}
			body := rec.Body.String()
			for _, want := range tc.wantSnippets {
				if !strings.Contains(body, want) {
					t.Errorf("GET %s missing expected snippet %q", tc.route, want)
				}
			}
		})
	}

	// Verify Review Workbench is gzipped and omits raw file bodies from HTML.
	req := httptest.NewRequest(http.MethodGet, "/reviews/"+rev.ID, http.NoBody)
	req.Header.Set("Accept-Encoding", "gzip")
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET review workbench status = %d, want 200", rec.Code)
	}
	if rec.Header().Get("Content-Encoding") != "gzip" {
		t.Fatalf("expected gzip response, got %q", rec.Header().Get("Content-Encoding"))
	}
	gr, err := gzip.NewReader(rec.Body)
	if err != nil {
		t.Fatalf("gzip.NewReader: %v", err)
	}
	htmlBytes, err := io.ReadAll(gr)
	_ = gr.Close()
	if err != nil {
		t.Fatalf("read gzip html: %v", err)
	}
	htmlBody := string(htmlBytes)
	if !strings.Contains(htmlBody, "HTMX Workbench Smoke Review") || !strings.Contains(htmlBody, "data-review-workbench") {
		t.Fatalf("missing expected workbench markers in HTML")
	}
	if strings.Contains(htmlBody, sentinelBody) {
		t.Fatalf("workbench HTML must not embed raw file bodies")
	}

	// Verify HTMX status approval swaps header immediately to Reopen.
	form := url.Values{}
	form.Set("status", store.ReviewStatusApproved)
	form.Set("expected_revision", "1")
	postReq := httptest.NewRequest(http.MethodPost, "/reviews/"+rev.ID+"/htmx/status", strings.NewReader(form.Encode()))
	postReq.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	postRec := httptest.NewRecorder()
	h.ServeHTTP(postRec, postReq)
	if postRec.Code != http.StatusOK {
		t.Fatalf("POST htmx/status = %d, want 200 (body=%q)", postRec.Code, postRec.Body.String())
	}
	if !strings.Contains(postRec.Body.String(), "Reopen") || !strings.Contains(postRec.Body.String(), "approved") {
		t.Fatalf("expected approved header partial with Reopen button, got:\n%s", postRec.Body.String())
	}

	// Verify audit run prompt persistence and read-only partial rendering.
	createdAudit, err := st.CreateReviewAudit(t.Context(), &store.CreateReviewAuditInput{
		ReviewID:  rev.ID,
		Revision:  1,
		Mode:      store.AuditModeFull,
		Reviewers: []string{store.ReviewerAgy},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	if _, err := st.UpdateReviewAuditRunStatus(t.Context(), &store.UpdateReviewAuditRunInput{
		ReviewID:     rev.ID,
		AuditID:      createdAudit.Detail.Audit.ID,
		Reviewer:     store.ReviewerAgy,
		Status:       store.AuditRunStatusRunning,
		StageMessage: "Running agy",
		PromptMD:     "Review prompt snapshot for test.",
		InjectedContext: []store.InjectedContextItem{
			{Name: "LEARNINGS.md", Kind: "learnings", Description: "1 active rule", ContentMD: "- Rule A"},
		},
	}); err != nil {
		t.Fatalf("UpdateReviewAuditRunStatus: %v", err)
	}
	promptReq := httptest.NewRequest(http.MethodGet, "/reviews/"+rev.ID+"/partials/audit-prompts?audit="+createdAudit.Detail.Audit.ID, http.NoBody)
	promptRec := httptest.NewRecorder()
	h.ServeHTTP(promptRec, promptReq)
	if promptRec.Code != http.StatusOK {
		t.Fatalf("GET audit-prompts status = %d, want 200 (body=%q)", promptRec.Code, promptRec.Body.String())
	}
	promptBody := promptRec.Body.String()
	if !strings.Contains(promptBody, "Review prompt snapshot for test.") || !strings.Contains(promptBody, "LEARNINGS.md") {
		t.Fatalf("audit-prompts partial missing persisted prompt or injected context:\n%s", promptBody)
	}
}

func TestWebUILearningMergeHTMX(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()

	for _, in := range []store.SaveLearningInput{
		{ID: "cand-1", Project: "demo", Languages: []string{"go"}, Category: "style", Title: "Candidate 1", Content: "Prefer switch.", Status: store.LearningStatusCandidate},
		{ID: "act-1", Project: "demo", Languages: []string{"go"}, Category: "engineering", Title: "Active 1", Content: "Use early returns.", Status: store.LearningStatusActive},
		{ID: "rej-1", Project: "demo", Languages: []string{"go"}, Category: "style", Title: "Rejected 1", Content: "Old rule.", Status: store.LearningStatusRejected},
	} {
		if _, err := st.SaveLearning(ctx, in); err != nil {
			t.Fatalf("SaveLearning(%s): %v", in.ID, err)
		}
	}

	var lastPrompt string
	inf := &fakeInference{
		chatJSONFn: func(_, userPrompt string, _ int) (string, error) {
			lastPrompt = userPrompt
			return `{"id":"act-1","category":"engineering","project":"demo","languages":["go"],"title":"Unified Go style","content":"Prefer switch and use early returns."}`, nil
		},
	}
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     "test-token",
		Version:   "test",
	})
	t.Cleanup(srv.Close)
	h := srv.Handler()

	postForm := func(handler http.Handler, path string, form url.Values) *httptest.ResponseRecorder {
		t.Helper()
		req := httptest.NewRequest(http.MethodPost, path, strings.NewReader(form.Encode()))
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		rec := httptest.NewRecorder()
		handler.ServeHTTP(rec, req)
		return rec
	}

	// Draft merge returns HTMX form partial with consolidated fields.
	draftForm := url.Values{"source_ids": {"cand-1", "act-1"}}
	draftRec := postForm(h, "/ui/htmx/learnings/merge-draft", draftForm)
	if draftRec.Code != http.StatusOK {
		t.Fatalf("merge-draft status = %d, want 200 (body=%q)", draftRec.Code, draftRec.Body.String())
	}
	if !strings.Contains(draftRec.Body.String(), "Unified Go style") || !strings.Contains(lastPrompt, "cand-1") || !strings.Contains(lastPrompt, "act-1") {
		t.Fatalf("unexpected draft response or prompt: body=%q prompt=%q", draftRec.Body.String(), lastPrompt)
	}

	noInfSrv := server.New(server.Config{Store: st, Token: "test-token", Version: "test"})
	t.Cleanup(noInfSrv.Close)

	draftErrorCases := []struct {
		name       string
		handler    http.Handler
		chatErr    error
		chatRaw    string
		sourceIDs  []string
		wantStatus int
	}{
		{name: "fewer than two source IDs returns 400", handler: h, sourceIDs: []string{"cand-1"}, wantStatus: http.StatusBadRequest},
		{name: "missing source ID returns 404", handler: h, sourceIDs: []string{"cand-1", "does-not-exist"}, wantStatus: http.StatusNotFound},
		{name: "rejected learning returns 409", handler: h, sourceIDs: []string{"cand-1", "rej-1"}, wantStatus: http.StatusConflict},
		{name: "nil inference returns 503", handler: noInfSrv.Handler(), sourceIDs: []string{"cand-1", "act-1"}, wantStatus: http.StatusServiceUnavailable},
		{name: "chat JSON error returns 500", handler: h, chatErr: errors.New("llm unavailable"), sourceIDs: []string{"cand-1", "act-1"}, wantStatus: http.StatusInternalServerError},
		{name: "invalid model JSON returns 500", handler: h, chatRaw: "not-json", sourceIDs: []string{"cand-1", "act-1"}, wantStatus: http.StatusInternalServerError},
	}
	for _, tc := range draftErrorCases {
		inf.chatJSONErr = tc.chatErr
		if tc.chatRaw != "" {
			inf.chatJSONFn = func(_, _ string, _ int) (string, error) { return tc.chatRaw, nil }
		} else {
			inf.chatJSONFn = func(_, userPrompt string, _ int) (string, error) {
				lastPrompt = userPrompt
				return `{"id":"act-1","category":"engineering","project":"demo","languages":["go"],"title":"Unified Go style","content":"Prefer switch and use early returns."}`, nil
			}
		}
		rec := postForm(tc.handler, "/ui/htmx/learnings/merge-draft", url.Values{"source_ids": tc.sourceIDs})
		if rec.Code != tc.wantStatus {
			t.Fatalf("%s: status = %d, want %d (body=%q)", tc.name, rec.Code, tc.wantStatus, rec.Body.String())
		}
	}
	inf.chatJSONErr = nil

	// Validation, secret-before-embed, and non-mergeable error paths on merge-apply.
	applyErrorCases := []struct {
		name           string
		form           url.Values
		wantStatus     int
		wantSubstr     string
		wantEmbedCalls int64
	}{
		{
			name:           "fewer than two sources returns 400",
			form:           url.Values{"source_ids": {"cand-1"}, "id": {"act-1"}, "category": {"engineering"}, "title": {"T"}, "content": {"C"}},
			wantStatus:     http.StatusBadRequest,
			wantEmbedCalls: 0,
		},
		{
			name: "missing target title fails before embed",
			form: url.Values{
				"source_ids": {"cand-1", "act-1"},
				"id":         {"act-1"},
				"project":    {"demo"},
				"category":   {"engineering"},
				"title":      {""},
				"content":    {"Prefer switch."},
				"status":     {"active"},
			},
			wantStatus:     http.StatusOK,
			wantSubstr:     "banner--danger",
			wantEmbedCalls: 0,
		},
		{
			name: "secret rejected before embedding",
			form: url.Values{
				"source_ids": {"cand-1", "act-1"},
				"id":         {"act-1"},
				"project":    {"demo"},
				"languages":  {"go"},
				"category":   {"engineering"},
				"title":      {"Leaked secret"},
				"content":    {"ghp_" + "1234567890abcdefghijklmnopqrstuvwxyz"},
				"status":     {"active"},
			},
			wantStatus:     http.StatusOK,
			wantSubstr:     "secret",
			wantEmbedCalls: 0,
		},
		{
			name: "non-mergeable source fails consolidation",
			form: url.Values{
				"source_ids": {"cand-1", "rej-1"},
				"id":         {"act-1"},
				"project":    {"demo"},
				"languages":  {"go"},
				"category":   {"engineering"},
				"title":      {"Merged"},
				"content":    {"Prefer switch."},
				"status":     {"active"},
			},
			wantStatus:     http.StatusOK,
			wantSubstr:     "banner--danger",
			wantEmbedCalls: 1,
		},
	}
	for _, tc := range applyErrorCases {
		inf.embedCalls.Store(0)
		rec := postForm(h, "/ui/htmx/learnings/merge-apply", tc.form)
		if rec.Code != tc.wantStatus {
			t.Fatalf("%s: status = %d, want %d (body=%q)", tc.name, rec.Code, tc.wantStatus, rec.Body.String())
		}
		if tc.wantSubstr != "" && !strings.Contains(strings.ToLower(rec.Body.String()), tc.wantSubstr) {
			t.Fatalf("%s: body = %q, want substring %q", tc.name, rec.Body.String(), tc.wantSubstr)
		}
		if got := inf.embedCalls.Load(); got != tc.wantEmbedCalls {
			t.Fatalf("%s: embedCalls = %d, want %d", tc.name, got, tc.wantEmbedCalls)
		}
		if _, err := st.GetLearning(ctx, "cand-1"); err != nil {
			t.Fatalf("%s: expected cand-1 to remain stored after failed merge: %v", tc.name, err)
		}
	}

	// Best-effort EmbedDocument failure still allows merge-apply to consolidate sources.
	inf.embedCalls.Store(0)
	inf.embedErr = errors.New("embed backend offline")
	applyForm := url.Values{
		"source_ids": {"cand-1", "act-1"},
		"id":         {"act-1"},
		"project":    {"demo"},
		"languages":  {"go"},
		"category":   {"engineering"},
		"title":      {"Unified Go style"},
		"content":    {"Prefer switch and use early returns."},
		"status":     {"active"},
	}
	applyRec := postForm(h, "/ui/htmx/learnings/merge-apply", applyForm)
	if applyRec.Code != http.StatusOK || applyRec.Header().Get("Hx-Redirect") != "/learnings" {
		t.Fatalf("merge-apply status=%d Hx-Redirect=%q body=%q", applyRec.Code, applyRec.Header().Get("Hx-Redirect"), applyRec.Body.String())
	}
	if got := inf.embedCalls.Load(); got != 1 {
		t.Fatalf("valid merge-apply embedCalls = %d, want 1", got)
	}
	if _, err := st.GetLearning(ctx, "cand-1"); err == nil {
		t.Fatal("expected superseded source cand-1 to be deleted")
	}
	merged, err := st.GetLearning(ctx, "act-1")
	if err != nil || merged.Title != "Unified Go style" {
		t.Fatalf("expected consolidated act-1, got=%+v err=%v", merged, err)
	}
}

func TestWebUILearningStatusAndResourcesHTMX(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()

	for _, in := range []store.SaveLearningInput{
		{ID: "st-cand", Project: "demo", Category: "style", Title: "Cand", Content: "Rule 1.", Status: store.LearningStatusCandidate},
		{ID: "st-rej", Project: "demo", Category: "style", Title: "Rej", Content: "Rule 2.", Status: store.LearningStatusRejected},
	} {
		if _, err := st.SaveLearning(ctx, in); err != nil {
			t.Fatalf("SaveLearning(%s): %v", in.ID, err)
		}
	}

	inf := &fakeInference{}
	srv := server.New(server.Config{
		Store:     st,
		Inference: inf,
		Token:     "test-token",
		Version:   "test",
	})
	t.Cleanup(srv.Close)
	h := srv.Handler()

	statusCases := []struct {
		name           string
		id             string
		nextStatus     string
		wantCode       int
		wantStoredStat store.LearningStatus
	}{
		{name: "candidate to active succeeds", id: "st-cand", nextStatus: "active", wantCode: http.StatusOK, wantStoredStat: store.LearningStatusActive},
		{name: "active to archived succeeds", id: "st-cand", nextStatus: "archived", wantCode: http.StatusOK, wantStoredStat: store.LearningStatusArchived},
		{name: "archived to active returns 409", id: "st-cand", nextStatus: "active", wantCode: http.StatusConflict, wantStoredStat: store.LearningStatusArchived},
		{name: "rejected to active returns 409", id: "st-rej", nextStatus: "active", wantCode: http.StatusConflict, wantStoredStat: store.LearningStatusRejected},
		{name: "missing learning returns 404", id: "missing-id", nextStatus: "active", wantCode: http.StatusNotFound},
	}
	for _, tc := range statusCases {
		form := url.Values{"status": {tc.nextStatus}}
		req := httptest.NewRequest(http.MethodPost, "/ui/htmx/learnings/"+tc.id+"/status", strings.NewReader(form.Encode()))
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, req)
		if rec.Code != tc.wantCode {
			t.Fatalf("%s: status = %d, want %d (body=%q)", tc.name, rec.Code, tc.wantCode, rec.Body.String())
		}
		if tc.wantStoredStat != "" {
			got, err := st.GetLearning(ctx, tc.id)
			if err != nil || got.Status != tc.wantStoredStat {
				t.Fatalf("%s: stored status = %q err=%v, want %q", tc.name, got.Status, err, tc.wantStoredStat)
			}
		}
	}

	postResource := func(form url.Values) *httptest.ResponseRecorder {
		t.Helper()
		req := httptest.NewRequest(http.MethodPost, "/ui/htmx/resources", strings.NewReader(form.Encode()))
		req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, req)
		return rec
	}

	// Auto-generate slug ID when id is omitted.
	rec := postResource(url.Values{
		"title":        {"Rust Nomicon"},
		"url":          {"https://doc.rust-lang.org/nomicon/"},
		"when_to_read": {"Before writing unsafe Rust"},
		"languages":    {"rust"},
		"topics":       {"unsafe"},
	})
	if rec.Code != http.StatusOK || rec.Header().Get("Hx-Redirect") != "/resources" {
		t.Fatalf("create resource status=%d redirect=%q body=%q", rec.Code, rec.Header().Get("Hx-Redirect"), rec.Body.String())
	}
	if _, err := st.GetResource(ctx, "rust-nomicon"); err != nil {
		t.Fatalf("expected auto-generated resource rust-nomicon: %v", err)
	}

	// Re-submitting the same title and URL reuses the existing slug instead of creating -2.
	rec = postResource(url.Values{
		"title":        {"Rust Nomicon"},
		"url":          {"https://doc.rust-lang.org/nomicon/"},
		"when_to_read": {"Updated trigger"},
		"languages":    {"rust"},
	})
	if rec.Code != http.StatusOK || rec.Header().Get("Hx-Redirect") != "/resources" {
		t.Fatalf("same-URL resource save status=%d body=%q", rec.Code, rec.Body.String())
	}
	if got, err := st.GetResource(ctx, "rust-nomicon"); err != nil || got.WhenToRead != "Updated trigger" {
		t.Fatalf("expected reused rust-nomicon updated, got=%+v err=%v", got, err)
	}
	if _, err := st.GetResource(ctx, "rust-nomicon-2"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected no -2 collision for same URL, got err=%v", err)
	}

	// Submitting the same title with a different URL resolves collision to -2.
	rec = postResource(url.Values{
		"title":        {"Rust Nomicon"},
		"url":          {"https://doc.rust-lang.org/reference/"},
		"when_to_read": {"For Rust reference checks"},
		"languages":    {"rust"},
	})
	if rec.Code != http.StatusOK || rec.Header().Get("Hx-Redirect") != "/resources" {
		t.Fatalf("collision resource save status=%d body=%q", rec.Code, rec.Body.String())
	}
	if got, err := st.GetResource(ctx, "rust-nomicon-2"); err != nil || got.URL != "https://doc.rust-lang.org/reference/" {
		t.Fatalf("expected collision slug rust-nomicon-2, got=%+v err=%v", got, err)
	}

	// Secret in resource notes fails with danger banner and skips embedding.
	inf.embedCalls.Store(0)
	rec = postResource(url.Values{
		"title":        {"Secret Resource"},
		"url":          {"https://example.com/secret"},
		"when_to_read": {"Never"},
		"notes":        {"ghp_" + "1234567890abcdefghijklmnopqrstuvwxyz"},
	})
	if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "banner--danger") {
		t.Fatalf("secret resource save status=%d body=%q", rec.Code, rec.Body.String())
	}
	if got := inf.embedCalls.Load(); got != 0 {
		t.Fatalf("secret resource embedCalls = %d, want 0", got)
	}

	// Delete existing resource succeeds; deleting again returns 404.
	delReq := httptest.NewRequest(http.MethodDelete, "/ui/htmx/resources/rust-nomicon-2", http.NoBody)
	delRec := httptest.NewRecorder()
	h.ServeHTTP(delRec, delReq)
	if delRec.Code != http.StatusOK {
		t.Fatalf("delete existing resource status = %d, want 200", delRec.Code)
	}
	if _, err := st.GetResource(ctx, "rust-nomicon-2"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected rust-nomicon-2 deleted, err=%v", err)
	}
	delMissingReq := httptest.NewRequest(http.MethodDelete, "/ui/htmx/resources/rust-nomicon-2", http.NoBody)
	delMissingRec := httptest.NewRecorder()
	h.ServeHTTP(delMissingRec, delMissingReq)
	if delMissingRec.Code != http.StatusNotFound {
		t.Fatalf("delete missing resource status = %d, want 404", delMissingRec.Code)
	}
}
