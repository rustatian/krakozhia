package webui_test

import (
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/webui"
)

func TestWebUIResourcesRoutesAndActions(t *testing.T) {
	h := webui.New(newFakeStore())

	// Full GET /resources escapes titles and renders both resources.
	req := httptest.NewRequest(http.MethodGet, "/resources", nil)
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET /resources = %d, want 200", rec.Code)
	}
	body := rec.Body.String()
	if strings.Contains(body, "<script>res()</script>") {
		t.Fatal("unescaped script tag in /resources HTML")
	}
	if !strings.Contains(body, "https://nnethercote.github.io/perf-book/benchmarking.html") ||
		!strings.Contains(body, "alpha-guide") {
		t.Fatalf("GET /resources body missing expected entries: %s", body)
	}

	// HTMX filtered GET /resources renders partial without <html> wrapper.
	req = httptest.NewRequest(http.MethodGet, "/resources?language=rust&topic=benchmarking&q=instruction", nil)
	req.Header.Set("HX-Request", "true")
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("HTMX GET /resources = %d, want 200", rec.Code)
	}
	body = rec.Body.String()
	if strings.Contains(body, "<!DOCTYPE html>") {
		t.Fatal("HTMX partial unexpectedly rendered full HTML document")
	}
	if !strings.Contains(body, "rust-perf-book-benchmarking") || strings.Contains(body, "alpha-guide") {
		t.Fatalf("HTMX filtered resources = %s", body)
	}

	// Invalid topic returns 400.
	req = httptest.NewRequest(http.MethodGet, "/resources?topic=bad/topic", nil)
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("GET invalid topic = %d, want 400", rec.Code)
	}

	// POST /resources adds a new entry and redirects on non-HTMX request preserving filters.
	form := url.Values{
		"id":              {"go-memory-model"},
		"title":           {"The Go Memory Model"},
		"url":             {"https://go.dev/ref/mem"},
		"when_to_read":    {"Read before writing lock-free atomic code in Go."},
		"languages":       {"golang"},
		"topics":          {"concurrency,atomics"},
		"filter_language": {"go"},
	}
	req = httptest.NewRequest(http.MethodPost, "/resources", strings.NewReader(form.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusSeeOther {
		t.Fatalf("POST /resources = %d (%s), want 303", rec.Code, rec.Body.String())
	}
	if loc := rec.Header().Get("Location"); loc != "/resources?language=go" {
		t.Fatalf("POST /resources Location = %q, want /resources?language=go", loc)
	}

	// Invalid URL on POST /resources returns 400.
	badForm := url.Values{
		"id":           {"bad"},
		"title":        {"Bad"},
		"url":          {"javascript:alert(1)"},
		"when_to_read": {"Never"},
	}
	req = httptest.NewRequest(http.MethodPost, "/resources", strings.NewReader(badForm.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("POST invalid URL = %d, want 400", rec.Code)
	}

	// Cross-origin POST is rejected by http.CrossOriginProtection.
	req = httptest.NewRequest(http.MethodPost, "/resources/delete", strings.NewReader("id=go-memory-model"))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Sec-Fetch-Site", "cross-site")
	req.Header.Set("Origin", "https://evil.example")
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusForbidden {
		t.Fatalf("cross-origin POST /resources/delete = %d, want 403", rec.Code)
	}

	// HTMX POST /resources/delete removes the resource and returns updated partial.
	delForm := url.Values{"id": {"go-memory-model"}}
	req = httptest.NewRequest(http.MethodPost, "/resources/delete", strings.NewReader(delForm.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("HX-Request", "true")
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("HTMX POST /resources/delete = %d (%s), want 200", rec.Code, rec.Body.String())
	}
	if strings.Contains(rec.Body.String(), "go-memory-model") {
		t.Fatal("deleted resource still present in HTMX response")
	}

	// Deleting a missing resource returns 404.
	req = httptest.NewRequest(http.MethodPost, "/resources/delete", strings.NewReader(delForm.Encode()))
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusNotFound {
		t.Fatalf("POST delete missing = %d, want 404", rec.Code)
	}

	// Project page shows conditional Resources tab for alpha.
	req = httptest.NewRequest(http.MethodGet, "/projects/alpha?tab=resources", nil)
	rec = httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET /projects/alpha?tab=resources = %d, want 200", rec.Code)
	}
	if !strings.Contains(rec.Body.String(), "Alpha SQL Guide") || !strings.Contains(rec.Body.String(), "https://example.com/alpha-sql") {
		t.Fatalf("project resources tab missing alpha-guide: %s", rec.Body.String())
	}
}
