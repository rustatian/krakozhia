package server

import (
	"io/fs"
	"net/http"
	"path"
	"strconv"
	"strings"

	"github.com/rustatian/krakozhia/web"
)

func (s *Server) rootSPAHandler() http.Handler {
	sub, err := fs.Sub(web.DistFS, "dist")
	if err != nil {
		return http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			http.Error(w, err.Error(), http.StatusInternalServerError)
		})
	}
	return newRootSPAHandler(sub)
}

func newRootSPAHandler(distRoot fs.FS) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet && r.Method != http.MethodHead {
			http.NotFound(w, r)
			return
		}
		clean := strings.TrimPrefix(path.Clean("/"+r.URL.Path), "/")

		if hasDotSegment(clean) || isReservedAPIPath(clean) {
			http.NotFound(w, r)
			return
		}

		if clean == "assets" || strings.HasPrefix(clean, "assets/") {
			serveSPAAsset(w, r, distRoot, clean)
			return
		}

		indexHTML, err := fs.ReadFile(distRoot, "index.html")
		if err != nil {
			http.Error(w, "web UI is not built; run bun run --cwd web build", http.StatusServiceUnavailable)
			return
		}
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.Header().Set("Cache-Control", "no-cache")
		w.Header().Set("Content-Length", strconv.Itoa(len(indexHTML)))
		if r.Method == http.MethodHead {
			w.WriteHeader(http.StatusOK)
			return
		}
		_, _ = w.Write(indexHTML)
	})
}

func isReservedAPIPath(clean string) bool {
	switch {
	case clean == "api" || strings.HasPrefix(clean, "api/"):
		return true
	case clean == "ui/api" || strings.HasPrefix(clean, "ui/api/"):
		return true
	case clean == "reviews/api" || strings.HasPrefix(clean, "reviews/api/"):
		return true
	case clean == "tutorials/api" || strings.HasPrefix(clean, "tutorials/api/"):
		return true
	case clean == "mcp" || strings.HasPrefix(clean, "mcp/"):
		return true
	default:
		return false
	}
}

func serveSPAAsset(w http.ResponseWriter, r *http.Request, distRoot fs.FS, clean string) {
	if !fs.ValidPath(clean) {
		http.NotFound(w, r)
		return
	}
	info, err := fs.Stat(distRoot, clean)
	if err != nil || info.IsDir() {
		http.NotFound(w, r)
		return
	}
	// Set explicit MIME types so OS MIME registries never override JS, CSS, font, or WASM assets.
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
	w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
	http.ServeFileFS(w, r, distRoot, clean) //nolint:gosec // clean is validated with fs.ValidPath and served from the rooted distRoot fs.FS.
}

func hasDotSegment(p string) bool {
	for seg := range strings.SplitSeq(p, "/") {
		if strings.HasPrefix(seg, ".") {
			return true
		}
	}
	return false
}
