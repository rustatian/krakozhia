// Package httpx provides shared domain status errors, entity deep-link URL formatting, and HTTP JSON responses.
package httpx

import (
	json "encoding/json/v2"
	"log/slog"
	"net/http"
	"net/url"
	"strings"
)

// DefaultPublicURL is the default desktop deep-link scheme for review and tutorial links.
const DefaultPublicURL = "krakozhia://"

// StatusError maps a domain error directly to an HTTP response status code.
type StatusError interface {
	error
	HTTPStatus() int
}

// BadRequestError reports a client validation error (HTTP 400).
type BadRequestError struct {
	Msg string
}

func (e BadRequestError) Error() string   { return e.Msg }
func (e BadRequestError) HTTPStatus() int { return http.StatusBadRequest }

// ServiceUnavailableError reports an unconfigured or unavailable backend dependency (HTTP 503).
type ServiceUnavailableError struct {
	Msg string
}

func (e ServiceUnavailableError) Error() string   { return e.Msg }
func (e ServiceUnavailableError) HTTPStatus() int { return http.StatusServiceUnavailable }

// PayloadTooLargeError reports a request body that exceeds configured size limits (HTTP 413).
type PayloadTooLargeError struct {
	Msg string
}

func (e PayloadTooLargeError) Error() string   { return e.Msg }
func (e PayloadTooLargeError) HTTPStatus() int { return http.StatusRequestEntityTooLarge }

// EntityURL builds a clickable URL for an entity using publicURL or DefaultPublicURL without triple slashes.
func EntityURL(publicURL, prefix, id string) string {
	base := strings.TrimSpace(publicURL)
	if base == "" {
		base = DefaultPublicURL
	}
	rel := strings.TrimPrefix(prefix, "/") + url.PathEscape(id)
	if strings.HasSuffix(base, "://") {
		return base + rel
	}
	return strings.TrimRight(base, "/") + "/" + rel
}

// WriteJSON writes a JSON response with status code and logs encoding errors.
func WriteJSON(w http.ResponseWriter, status int, payload any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	if err := json.MarshalWrite(w, payload); err != nil {
		slog.Warn("write json response failed", "status", status, "err", err)
	}
}
