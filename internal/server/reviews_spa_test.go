package server

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"testing/fstest"
)

func TestReviewSPAHandler(t *testing.T) {
	t.Parallel()

	builtFS := fstest.MapFS{
		".gitkeep":         {Data: nil},
		"index.html":       {Data: []byte("<!DOCTYPE html><div id=\"root\"></div>\n")},
		"assets/app-1.js":  {Data: []byte("console.log('reviews');\n")},
		"assets/app-1.css": {Data: []byte("body { color: black; }\n")},
	}
	emptyFS := fstest.MapFS{
		".gitkeep": {Data: nil},
	}

	tests := []struct {
		name         string
		prefix       string
		fs           fstest.MapFS
		method       string
		target       string
		wantStatus   int
		wantCTPrefix string
		wantCache    string
		wantContains string
		wantEmpty    bool
	}{
		{
			name:         "built reviews root serves index html",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/reviews",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/html",
			wantCache:    "no-cache",
			wantContains: `<div id="root"></div>`,
		},
		{
			name:         "built reviews head returns headers without body",
			fs:           builtFS,
			method:       http.MethodHead,
			target:       "/reviews/rev_abc123",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/html",
			wantCache:    "no-cache",
			wantEmpty:    true,
		},
		{
			name:         "built detail route serves spa fallback",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/reviews/rev_abc123",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/html",
			wantCache:    "no-cache",
			wantContains: `<div id="root"></div>`,
		},
		{
			name:         "built js asset uses immutable cache control",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/reviews/assets/app-1.js",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/javascript",
			wantCache:    "immutable",
			wantContains: "console.log('reviews')",
		},
		{
			name:         "built css asset uses immutable cache control",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/reviews/assets/app-1.css",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/css",
			wantCache:    "immutable",
			wantContains: "color: black",
		},
		{
			name:       "assets directory itself returns 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/reviews/assets/",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "missing asset returns 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/reviews/assets/missing.js",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "dotfile blocked with 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/reviews/.gitkeep",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "traversal to dotfile blocked with 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/reviews/assets/../.gitkeep",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "unknown api path returns 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/reviews/api/nonexistent",
			wantStatus: http.StatusNotFound,
		},
		{
			name:         "unbuilt reviews root returns 503",
			fs:           emptyFS,
			method:       http.MethodGet,
			target:       "/reviews",
			wantStatus:   http.StatusServiceUnavailable,
			wantContains: "bun run --cwd web build",
		},
		{
			name:       "unbuilt missing asset returns 404",
			fs:         emptyFS,
			method:     http.MethodGet,
			target:     "/reviews/assets/app-1.js",
			wantStatus: http.StatusNotFound,
		},
		{
			name:         "built tutorials root serves index html",
			prefix:       "/tutorials",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/tutorials",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/html",
			wantCache:    "no-cache",
			wantContains: "<div id=\"root\"></div>",
		},
		{
			name:         "built tutorials detail serves index html",
			prefix:       "/tutorials",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/tutorials/tut_1234",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/html",
			wantCache:    "no-cache",
			wantContains: "<div id=\"root\"></div>",
		},
		{
			name:       "unknown tutorials api path returns 404",
			prefix:     "/tutorials",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/tutorials/api/nonexistent",
			wantStatus: http.StatusNotFound,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			prefix := tc.prefix
			if prefix == "" {
				prefix = "/reviews"
			}
			h := newSPAHandler(prefix, tc.fs)
			req := httptest.NewRequest(tc.method, tc.target, nil)
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)

			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%q)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantCTPrefix != "" {
				gotCT := strings.ToLower(rec.Header().Get("Content-Type"))
				if !strings.Contains(gotCT, tc.wantCTPrefix) {
					t.Fatalf("Content-Type = %q, want %q", gotCT, tc.wantCTPrefix)
				}
			}
			if tc.wantCache != "" {
				gotCC := rec.Header().Get("Cache-Control")
				if !strings.Contains(gotCC, tc.wantCache) {
					t.Fatalf("Cache-Control = %q, want %q", gotCC, tc.wantCache)
				}
			}
			if tc.wantEmpty && rec.Body.Len() != 0 {
				t.Fatalf("expected empty body for HEAD, got %q", rec.Body.String())
			}
			if tc.wantContains != "" && !strings.Contains(rec.Body.String(), tc.wantContains) {
				t.Fatalf("body = %q, want substring %q", rec.Body.String(), tc.wantContains)
			}
		})
	}
}
