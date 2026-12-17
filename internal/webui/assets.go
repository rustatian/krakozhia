// Package webui renders the server-side HTML and HTMX interface for Krakozhia.
package webui

import (
	json "encoding/json/v2"
	"io/fs"
	"net/http"
	"path"
	"strings"

	"github.com/rustatian/krakozhia/web"
)

// AssetManifest holds versioned URLs for embedded CSS, JS, and worker assets.
type AssetManifest struct {
	AppJS           string `json:"app_js"`
	DiffIslandJS    string `json:"diff_island_js"`
	DiffWorkerJS    string `json:"diff_worker_js"`
	MermaidIslandJS string `json:"mermaid_island_js"`
	AppCSS          string `json:"app_css"`
}

func loadAssetManifest(distFS fs.FS) AssetManifest {
	m := AssetManifest{
		AppJS:           "/assets/app.js",
		DiffIslandJS:    "/assets/diff-island.js",
		DiffWorkerJS:    "/assets/diff-worker.js",
		MermaidIslandJS: "/assets/mermaid-island.js",
		AppCSS:          "/assets/app.css",
	}
	raw, err := fs.ReadFile(distFS, "manifest.json")
	if err != nil {
		return m
	}
	var parsed AssetManifest
	if err := json.Unmarshal(raw, &parsed); err != nil {
		return m
	}
	if parsed.AppJS != "" {
		m.AppJS = parsed.AppJS
	}
	if parsed.DiffIslandJS != "" {
		m.DiffIslandJS = parsed.DiffIslandJS
	}
	if parsed.DiffWorkerJS != "" {
		m.DiffWorkerJS = parsed.DiffWorkerJS
	}
	if parsed.MermaidIslandJS != "" {
		m.MermaidIslandJS = parsed.MermaidIslandJS
	}
	if parsed.AppCSS != "" {
		m.AppCSS = parsed.AppCSS
	}
	return m
}

func hasDotSegment(p string) bool {
	for seg := range strings.SplitSeq(p, "/") {
		if strings.HasPrefix(seg, ".") {
			return true
		}
	}
	return false
}

func newAssetsHandlerFromFS(distFS fs.FS) (AssetManifest, http.Handler) {
	manifest := loadAssetManifest(distFS)
	return manifest, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet && r.Method != http.MethodHead {
			http.NotFound(w, r)
			return
		}
		clean := strings.TrimPrefix(path.Clean("/"+r.URL.Path), "/")
		if clean == "assets" || !strings.HasPrefix(clean, "assets/") || hasDotSegment(clean) || !fs.ValidPath(clean) {
			http.NotFound(w, r)
			return
		}
		info, err := fs.Stat(distFS, clean)
		if err != nil || info.IsDir() {
			http.NotFound(w, r)
			return
		}
		// Set explicit MIME types so minimal OS MIME registries never misclassify JS, CSS, font, or WASM files.
		switch strings.ToLower(path.Ext(clean)) {
		case ".js", ".mjs":
			w.Header().Set("Content-Type", "text/javascript; charset=utf-8")
		case ".css":
			w.Header().Set("Content-Type", "text/css; charset=utf-8")
		case ".woff2":
			w.Header().Set("Content-Type", "font/woff2")
		case ".ttf":
			w.Header().Set("Content-Type", "font/ttf")
		case ".wasm":
			w.Header().Set("Content-Type", "application/wasm")
		}
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
		http.ServeFileFS(w, r, distFS, clean) //nolint:gosec // clean is validated via path.Clean, hasDotSegment, and fs.ValidPath against the embedded distFS root.
	})
}

func newAssetsHandler() (AssetManifest, http.Handler) {
	distSub, err := fs.Sub(web.DistFS, "dist")
	if err != nil {
		return loadAssetManifest(web.DistFS), http.NotFoundHandler()
	}
	return newAssetsHandlerFromFS(distSub)
}
