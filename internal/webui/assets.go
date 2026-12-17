// Package webui renders the server-side HTML and HTMX interface for Krakozhia.
package webui

import (
	"encoding/json"
	"io/fs"
	"net/http"
	"strings"

	"github.com/rustatian/krakozhia/web"
)

// AssetManifest holds versioned URLs for embedded CSS, JS, and worker assets.
type AssetManifest struct {
	AppJS        string `json:"app_js"`
	DiffIslandJS string `json:"diff_island_js"`
	DiffWorkerJS string `json:"diff_worker_js"`
	AppCSS       string `json:"app_css"`
}

func loadAssetManifest(distFS fs.FS) AssetManifest {
	m := AssetManifest{
		AppJS:        "/assets/app.js",
		DiffIslandJS: "/assets/diff-island.js",
		DiffWorkerJS: "/assets/diff-worker.js",
		AppCSS:       "/assets/app.css",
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
	if parsed.AppCSS != "" {
		m.AppCSS = parsed.AppCSS
	}
	return m
}

func newAssetsHandler() (AssetManifest, http.Handler) {
	distSub, err := fs.Sub(web.DistFS, "dist")
	if err != nil {
		return loadAssetManifest(web.DistFS), http.NotFoundHandler()
	}
	manifest := loadAssetManifest(distSub)
	assetsSub, err := fs.Sub(distSub, "assets")
	if err != nil {
		return manifest, http.NotFoundHandler()
	}
	fileServer := http.StripPrefix("/assets/", http.FileServerFS(assetsSub))
	return manifest, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.RawQuery != "" || strings.HasPrefix(r.URL.Path, "/assets/chunks/") || strings.HasPrefix(r.URL.Path, "/assets/fonts/") {
			w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
		} else {
			w.Header().Set("Cache-Control", "public, max-age=3600")
		}
		fileServer.ServeHTTP(w, r)
	})
}
