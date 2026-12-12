package server

import (
	"io/fs"
	"net/http"
	"path"
	"strconv"
	"strings"

	"github.com/rustatian/krakozhia/web"
)

func (s *Server) spaHandler(prefix string) http.Handler {
	sub, err := fs.Sub(web.DistFS, "dist")
	if err != nil {
		return http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			http.Error(w, err.Error(), http.StatusInternalServerError)
		})
	}
	return newSPAHandler(prefix, sub)
}

func newSPAHandler(prefix string, distRoot fs.FS) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		rel := strings.TrimPrefix(r.URL.Path, prefix)
		clean := strings.TrimPrefix(path.Clean("/"+rel), "/")

		if clean == "api" || strings.HasPrefix(clean, "api/") || hasDotSegment(clean) {
			http.NotFound(w, r)
			return
		}

		if clean == "assets" || strings.HasPrefix(clean, "assets/") {
			serveReviewAsset(w, r, distRoot, clean)
			return
		}

		indexHTML, err := fs.ReadFile(distRoot, "index.html")
		if err != nil {
			http.Error(w, "review web UI is not built; run bun run --cwd web build", http.StatusServiceUnavailable)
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

func serveReviewAsset(w http.ResponseWriter, r *http.Request, distRoot fs.FS, clean string) {
	if !fs.ValidPath(clean) {
		http.NotFound(w, r)
		return
	}
	info, err := fs.Stat(distRoot, clean)
	if err != nil || info.IsDir() {
		http.NotFound(w, r)
		return
	}
	// Set explicit JS and CSS MIME types so OS MIME registries never override text/javascript.
	switch strings.ToLower(path.Ext(clean)) {
	case ".js", ".mjs":
		w.Header().Set("Content-Type", "text/javascript; charset=utf-8")
	case ".css":
		w.Header().Set("Content-Type", "text/css; charset=utf-8")
	}
	w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
	http.ServeFileFS(w, r, distRoot, clean)
}

func hasDotSegment(p string) bool {
	for seg := range strings.SplitSeq(p, "/") {
		if strings.HasPrefix(seg, ".") {
			return true
		}
	}
	return false
}
