// Package httpx provides shared domain errors, entity deep-link URL formatting, and HTTP JSON responses.
package httpx

import (
	json "encoding/json/v2"
	"log/slog"
	"net/http"
	"net/url"
	"strings"
)

// DefaultPublicURL is the default localhost HTTP base URL for review and tutorial links.
const DefaultPublicURL = "http://127.0.0.1:8080"

// BadRequestError reports a client validation error.
type BadRequestError struct {
	Msg string
}

func (e BadRequestError) Error() string { return e.Msg }

// ServiceUnavailableError reports an unconfigured or unavailable backend dependency.
type ServiceUnavailableError struct {
	Msg string
}

func (e ServiceUnavailableError) Error() string { return e.Msg }

// NormalizePublicURL trims whitespace and trailing slashes while preserving scheme-only krakozhia:// and DefaultPublicURL casing.
func NormalizePublicURL(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return ""
	}
	noSlash := strings.TrimRight(trimmed, "/")
	if strings.EqualFold(noSlash, DefaultPublicURL) {
		return DefaultPublicURL
	}
	if strings.EqualFold(trimmed, "krakozhia://") {
		return "krakozhia://"
	}
	return noSlash
}

// EntityURL builds a clickable URL for an entity using publicURL or DefaultPublicURL without triple slashes.
func EntityURL(publicURL, prefix, id string) string {
	base := NormalizePublicURL(publicURL)
	if base == "" {
		base = DefaultPublicURL
	}
	rel := strings.TrimPrefix(prefix, "/") + url.PathEscape(id)
	if strings.HasSuffix(base, "://") {
		return base + rel
	}
	return base + "/" + rel
}

// WriteJSON writes a JSON response with status code and logs encoding errors.
func WriteJSON(w http.ResponseWriter, status int, payload any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	if err := json.MarshalWrite(w, payload); err != nil {
		slog.Warn("write json response failed", "status", status, "err", err)
	}
}
