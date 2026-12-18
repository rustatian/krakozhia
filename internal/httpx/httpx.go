// Package httpx provides shared HTTP JSON decoding, error mapping, request URL derivation, and SSE helpers.
package httpx

import (
	"bytes"
	"compress/gzip"
	"context"
	"encoding/json"
	jsonv2 "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"strconv"
	"strings"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	// MaxJSONBodyBytes limits standard JSON request bodies.
	MaxJSONBodyBytes = 4 << 20
	// MaxGzipWireBytes limits raw wire payload size for large compressed uploads.
	MaxGzipWireBytes = 16 << 20
	// MaxGzipUncompressedBytes limits decompressed payload size for large uploads.
	MaxGzipUncompressedBytes = 32 << 20
)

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

type requestBaseURLKey struct{}

// WithRequestBaseURL records the derived scheme and host from the incoming HTTP request on its context.
func WithRequestBaseURL(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if base := DeriveRequestBaseURL(r); base != "" {
			r = r.WithContext(context.WithValue(r.Context(), requestBaseURLKey{}, base))
		}
		next.ServeHTTP(w, r)
	})
}

// DeriveRequestBaseURL derives a scheme://host base URL from the request and X-Forwarded-Proto header.
func DeriveRequestBaseURL(r *http.Request) string {
	if r == nil || strings.TrimSpace(r.Host) == "" {
		return ""
	}
	scheme := "http"
	if r.TLS != nil {
		scheme = "https"
	}
	if rawProto := strings.TrimSpace(r.Header.Get("X-Forwarded-Proto")); rawProto != "" {
		first, _, _ := strings.Cut(rawProto, ",")
		cand := strings.ToLower(strings.TrimSpace(first))
		if cand == "http" || cand == "https" {
			scheme = cand
		}
	}
	return scheme + "://" + strings.TrimSpace(r.Host)
}

// EntityURL builds a clickable absolute URL for an entity using publicURL, the request host, or context base URL.
func EntityURL(ctx context.Context, r *http.Request, publicURL, prefix, id string) string {
	rel := prefix + url.PathEscape(id)
	if publicURL != "" {
		return publicURL + rel
	}
	if base := DeriveRequestBaseURL(r); base != "" {
		return base + rel
	}
	if ctx != nil {
		if base, ok := ctx.Value(requestBaseURLKey{}).(string); ok && base != "" {
			return base + rel
		}
	}
	return rel
}

// DecodeJSON decodes a single JSON value from r.Body up to MaxJSONBodyBytes and rejects trailing data.
func DecodeJSON(w http.ResponseWriter, r *http.Request, dst any) error {
	dec := json.NewDecoder(http.MaxBytesReader(w, r.Body, MaxJSONBodyBytes))
	if err := dec.Decode(dst); err != nil {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			return PayloadTooLargeError{Msg: "request body too large"}
		}
		return BadRequestError{Msg: fmt.Sprintf("invalid json: %v", err)}
	}
	if err := dec.Decode(&struct{}{}); !errors.Is(err, io.EOF) {
		return BadRequestError{Msg: "invalid json: unexpected trailing data"}
	}
	return nil
}

// DecodeOptionalJSON decodes an optional JSON body up to MaxJSONBodyBytes; empty bodies are ignored.
func DecodeOptionalJSON(w http.ResponseWriter, r *http.Request, dst any) error {
	if r.Body == nil {
		return nil
	}
	raw, err := io.ReadAll(http.MaxBytesReader(w, r.Body, MaxJSONBodyBytes))
	if err != nil {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			return PayloadTooLargeError{Msg: "request body too large"}
		}
		return BadRequestError{Msg: fmt.Sprintf("read request body: %v", err)}
	}
	if len(bytes.TrimSpace(raw)) == 0 {
		return nil
	}
	if err := jsonv2.Unmarshal(raw, dst); err != nil {
		return BadRequestError{Msg: fmt.Sprintf("invalid json: %v", err)}
	}
	return nil
}

// DecodeGzipJSON decodes a plain or gzip-compressed JSON request body with bounded wire and decompressed sizes.
func DecodeGzipJSON(w http.ResponseWriter, r *http.Request, dst any) error {
	limited := http.MaxBytesReader(w, r.Body, MaxGzipWireBytes)
	enc := strings.ToLower(strings.TrimSpace(r.Header.Get("Content-Encoding")))

	var reader io.Reader = limited
	switch enc {
	case "", "identity":
	case "gzip":
		gz, err := gzip.NewReader(limited)
		if err != nil {
			if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
				return PayloadTooLargeError{Msg: "request body too large"}
			}
			return BadRequestError{Msg: fmt.Sprintf("invalid gzip body: %v", err)}
		}
		defer func() { _ = gz.Close() }()
		reader = gz
	default:
		return BadRequestError{Msg: fmt.Sprintf("unsupported Content-Encoding %q", enc)}
	}

	raw, err := io.ReadAll(io.LimitReader(reader, MaxGzipUncompressedBytes+1))
	if err != nil {
		if _, ok := errors.AsType[*http.MaxBytesError](err); ok {
			return PayloadTooLargeError{Msg: "request body too large"}
		}
		if enc == "gzip" {
			return BadRequestError{Msg: fmt.Sprintf("invalid gzip body: %v", err)}
		}
		return BadRequestError{Msg: fmt.Sprintf("invalid request body: %v", err)}
	}
	if len(raw) > MaxGzipUncompressedBytes {
		return PayloadTooLargeError{Msg: "decompressed request body too large"}
	}
	if len(bytes.TrimSpace(raw)) == 0 {
		return BadRequestError{Msg: "invalid json: empty body"}
	}

	dec := json.NewDecoder(bytes.NewReader(raw))
	if err := dec.Decode(dst); err != nil {
		return BadRequestError{Msg: fmt.Sprintf("invalid json: %v", err)}
	}
	if err := dec.Decode(&struct{}{}); !errors.Is(err, io.EOF) {
		return BadRequestError{Msg: "invalid json: unexpected trailing data"}
	}
	return nil
}

// ParseIntQuery parses an integer query parameter, returning def when empty or invalid.
func ParseIntQuery(raw string, def int) int {
	if raw == "" {
		return def
	}
	v, err := strconv.Atoi(raw)
	if err != nil {
		return def
	}
	return v
}

// ParseNonNegativeIntQuery parses an optional non-negative integer query parameter.
func ParseNonNegativeIntQuery(raw string) (int, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return 0, nil
	}
	v, err := strconv.Atoi(trimmed)
	if err != nil || v < 0 {
		return 0, BadRequestError{Msg: "query parameter must be a non-negative integer"}
	}
	return v, nil
}

// ParseNonNegativeInt64Query parses an optional non-negative int64 query parameter from r.
func ParseNonNegativeInt64Query(r *http.Request, key string) (int64, error) {
	raw := strings.TrimSpace(r.URL.Query().Get(key))
	if raw == "" {
		return 0, nil
	}
	parsed, err := strconv.ParseInt(raw, 10, 64)
	if err != nil || parsed < 0 {
		return 0, BadRequestError{Msg: key + " must be a non-negative integer"}
	}
	return parsed, nil
}

// WriteError writes a structured JSON error response mapped from domain and store error types.
func WriteError(w http.ResponseWriter, err error) {
	if secErr, ok := errors.AsType[*secrets.FindingsError](err); ok {
		WriteJSON(w, http.StatusUnprocessableEntity, map[string]any{
			"error":    secErr.Error(),
			"findings": secErr.Findings,
		})
		return
	}
	if statusErr, ok := errors.AsType[StatusError](err); ok {
		WriteJSON(w, statusErr.HTTPStatus(), map[string]string{"error": statusErr.Error()})
		return
	}
	switch {
	case errors.Is(err, store.ErrInvalidInput):
		WriteJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
	case errors.Is(err, store.ErrConflict):
		WriteJSON(w, http.StatusConflict, map[string]string{"error": err.Error()})
	case errors.Is(err, store.ErrNotFound):
		WriteJSON(w, http.StatusNotFound, map[string]string{"error": err.Error()})
	default:
		WriteJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
	}
}

// WriteJSON writes a JSON response with status code and logs encoding errors.
func WriteJSON(w http.ResponseWriter, status int, payload any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	if err := json.NewEncoder(w).Encode(payload); err != nil {
		slog.Warn("write json response failed", "status", status, "err", err)
	}
}
