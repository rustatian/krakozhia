package webui

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"testing/fstest"
)

func TestAssetsHandlerSecurityAndHeaders(t *testing.T) {
	t.Parallel()

	builtFS := fstest.MapFS{
		".gitkeep":                 {Data: nil},
		"manifest.json":            {Data: []byte(`{"app_js":"/assets/app.js?v=abc","diff_island_js":"/assets/diff-island.js?v=def","diff_worker_js":"/assets/diff-worker.js?v=ghi","app_css":"/assets/app.css?v=jkl"}`)},
		"assets/app.js":            {Data: []byte("console.log('ok');\n")},
		"assets/app.css":           {Data: []byte("body{color:#fff}\n")},
		"assets/fonts/font.woff2":  {Data: []byte("wOF2")},
		"assets/chunks/go-123.js":  {Data: []byte("export {};\n")},
		"assets/worker-sample.mjs": {Data: []byte("export {};\n")},
	}
	manifest, assetsH := newAssetsHandlerFromFS(builtFS)
	if manifest.AppJS != "/assets/app.js?v=abc" || manifest.AppCSS != "/assets/app.css?v=jkl" {
		t.Fatalf("unexpected manifest: %+v", manifest)
	}

	h := New(Actions{})
	h.assets = manifest
	h.assetsHandler = assetsH

	cases := []struct {
		name         string
		method       string
		target       string
		wantStatus   int
		wantCTPrefix string
		wantCache    string
	}{
		{name: "js asset", method: http.MethodGet, target: "/assets/app.js?v=abc", wantStatus: http.StatusOK, wantCTPrefix: "text/javascript", wantCache: "immutable"},
		{name: "head js asset", method: http.MethodHead, target: "/assets/app.js?v=abc", wantStatus: http.StatusOK, wantCTPrefix: "text/javascript", wantCache: "immutable"},
		{name: "post asset rejected", method: http.MethodPost, target: "/assets/app.js?v=abc", wantStatus: http.StatusNotFound},
		{name: "lazy chunk js asset", method: http.MethodGet, target: "/assets/chunks/go-123.js", wantStatus: http.StatusOK, wantCTPrefix: "text/javascript", wantCache: "immutable"},
		{name: "mjs asset", method: http.MethodGet, target: "/assets/worker-sample.mjs", wantStatus: http.StatusOK, wantCTPrefix: "text/javascript", wantCache: "immutable"},
		{name: "css asset", method: http.MethodGet, target: "/assets/app.css?v=jkl", wantStatus: http.StatusOK, wantCTPrefix: "text/css", wantCache: "immutable"},
		{name: "woff2 font", method: http.MethodGet, target: "/assets/fonts/font.woff2", wantStatus: http.StatusOK, wantCTPrefix: "font/woff2", wantCache: "immutable"},
		{name: "assets dir blocked", method: http.MethodGet, target: "/assets/", wantStatus: http.StatusNotFound},
		{name: "missing asset 404", method: http.MethodGet, target: "/assets/missing.js", wantStatus: http.StatusNotFound},
		{name: "dotfile blocked", method: http.MethodGet, target: "/.gitkeep", wantStatus: http.StatusNotFound},
		{name: "traversal blocked", method: http.MethodGet, target: "/assets/../.gitkeep", wantStatus: http.StatusNotFound},
		{name: "reserved api 404", method: http.MethodGet, target: "/api/v1/unknown", wantStatus: http.StatusNotFound},
		{name: "reserved ui api 404", method: http.MethodGet, target: "/ui/api/unknown", wantStatus: http.StatusNotFound},
		{name: "reserved reviews api 404", method: http.MethodGet, target: "/reviews/api/unknown", wantStatus: http.StatusNotFound},
		{name: "reserved tutorials api 404", method: http.MethodGet, target: "/tutorials/api/unknown", wantStatus: http.StatusNotFound},
		{name: "reserved mcp 404", method: http.MethodGet, target: "/mcp/unknown", wantStatus: http.StatusNotFound},
		{name: "nil store returns 503", method: http.MethodGet, target: "/reviews", wantStatus: http.StatusServiceUnavailable},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(tc.method, tc.target, http.NoBody)
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%q)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantCTPrefix != "" && !strings.Contains(strings.ToLower(rec.Header().Get("Content-Type")), tc.wantCTPrefix) {
				t.Fatalf("Content-Type = %q, want %q", rec.Header().Get("Content-Type"), tc.wantCTPrefix)
			}
			if tc.wantCache != "" && !strings.Contains(rec.Header().Get("Cache-Control"), tc.wantCache) {
				t.Fatalf("Cache-Control = %q, want %q", rec.Header().Get("Cache-Control"), tc.wantCache)
			}
		})
	}
}
