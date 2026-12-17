package server_test

import (
	"compress/gzip"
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
		wantStatus int
	}{
		{name: "unknown api returns 404", method: http.MethodGet, target: "/api/v1/nonexistent", wantStatus: http.StatusNotFound},
		{name: "unknown ui api returns 404", method: http.MethodGet, target: "/ui/api/nonexistent", wantStatus: http.StatusNotFound},
		{name: "unknown reviews api returns 404", method: http.MethodGet, target: "/reviews/api/nonexistent", wantStatus: http.StatusNotFound},
		{name: "unknown tutorials api returns 404", method: http.MethodGet, target: "/tutorials/api/nonexistent", wantStatus: http.StatusNotFound},
		{name: "dotfile returns 404", method: http.MethodGet, target: "/.gitkeep", wantStatus: http.StatusNotFound},
		{name: "cross-site htmx mutation blocked", method: http.MethodPost, target: "/reviews/rev_1/htmx/status", secFetch: "cross-site", wantStatus: http.StatusForbidden},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(tc.method, tc.target, http.NoBody)
			if tc.secFetch != "" {
				req.Header.Set("Sec-Fetch-Site", tc.secFetch)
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

	// Verify all top-level SSR pages render HTTP 200 HTML.
	for _, route := range []string{"/", "/projects", "/reviews", "/tutorials", "/learnings", "/resources", "/instructions", "/jobs"} {
		req := httptest.NewRequest(http.MethodGet, route, http.NoBody)
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("GET %s status = %d, want 200 (body=%q)", route, rec.Code, rec.Body.String())
		}
		if !strings.Contains(rec.Header().Get("Content-Type"), "text/html") {
			t.Fatalf("GET %s Content-Type = %q, want text/html", route, rec.Header().Get("Content-Type"))
		}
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
}
