package server

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"testing/fstest"
)

func TestSPAHandler(t *testing.T) {
	t.Parallel()

	builtFS := fstest.MapFS{
		".gitkeep":            {Data: nil},
		"index.html":          {Data: []byte("<!DOCTYPE html><div id=\"root\"></div>\n")},
		"assets/app-1.js":     {Data: []byte("console.log('krakozhia');\n")},
		"assets/app-1.css":    {Data: []byte("body { color: #ebdbb2; }\n")},
		"assets/font-1.woff2": {Data: []byte("wOF2")},
		"assets/worker-1.mjs": {Data: []byte("export {};\n")},
	}
	emptyFS := fstest.MapFS{
		".gitkeep": {Data: nil},
	}

	tests := []struct {
		name         string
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
			name:         "root serves index html",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/html",
			wantCache:    "no-cache",
			wantContains: `<div id="root"></div>`,
		},
		{
			name:         "projects route serves spa fallback",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/projects/krakozhia",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/html",
			wantCache:    "no-cache",
			wantContains: `<div id="root"></div>`,
		},
		{
			name:         "reviews detail head returns headers without body",
			fs:           builtFS,
			method:       http.MethodHead,
			target:       "/reviews/rev_abc123",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/html",
			wantCache:    "no-cache",
			wantEmpty:    true,
		},
		{
			name:         "tutorials detail serves index html",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/tutorials/tut_1234",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/html",
			wantCache:    "no-cache",
			wantContains: `<div id="root"></div>`,
		},
		{
			name:         "built js asset uses immutable cache control",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/assets/app-1.js",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/javascript",
			wantCache:    "immutable",
			wantContains: "console.log('krakozhia')",
		},
		{
			name:         "built mjs worker asset uses javascript content type",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/assets/worker-1.mjs",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/javascript",
			wantCache:    "immutable",
		},
		{
			name:         "built css asset uses immutable cache control",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/assets/app-1.css",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "text/css",
			wantCache:    "immutable",
			wantContains: "#ebdbb2",
		},
		{
			name:         "built woff2 asset uses font content type",
			fs:           builtFS,
			method:       http.MethodGet,
			target:       "/assets/font-1.woff2",
			wantStatus:   http.StatusOK,
			wantCTPrefix: "font/woff2",
			wantCache:    "immutable",
		},
		{
			name:       "assets directory itself returns 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/assets/",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "missing asset returns 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/assets/missing.js",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "dotfile blocked with 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/.gitkeep",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "traversal to dotfile blocked with 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/assets/../.gitkeep",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "unknown api path returns 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/api/v1/nonexistent",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "unknown ui api path returns 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/ui/api/nonexistent",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "unknown reviews api path returns 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/reviews/api/nonexistent",
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "unknown tutorials api path returns 404",
			fs:         builtFS,
			method:     http.MethodGet,
			target:     "/tutorials/api/nonexistent",
			wantStatus: http.StatusNotFound,
		},
		{
			name:         "unbuilt root returns 503",
			fs:           emptyFS,
			method:       http.MethodGet,
			target:       "/",
			wantStatus:   http.StatusServiceUnavailable,
			wantContains: "bun run --cwd web build",
		},
		{
			name:       "unbuilt missing asset returns 404",
			fs:         emptyFS,
			method:     http.MethodGet,
			target:     "/assets/app-1.js",
			wantStatus: http.StatusNotFound,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			h := newRootSPAHandler(tc.fs)
			req := httptest.NewRequest(tc.method, tc.target, http.NoBody)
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
