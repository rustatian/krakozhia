package server

import (
	"compress/gzip"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestGzipMiddleware(t *testing.T) {
	payload := strings.Repeat(`{"hello":"krakozhia"}`, 50)

	cases := []struct {
		name           string
		method         string
		acceptEncoding string
		contentType    string
		presetEncoding string
		contentRange   string
		status         int
		wantGzip       bool
		wantVary       bool
	}{
		{
			name:           "compresses_json_when_accepted",
			method:         http.MethodGet,
			acceptEncoding: "gzip, br",
			contentType:    "application/json; charset=utf-8",
			status:         http.StatusOK,
			wantGzip:       true,
			wantVary:       true,
		},
		{
			name:           "compresses_html_when_accepted",
			method:         http.MethodGet,
			acceptEncoding: "gzip",
			contentType:    "text/html; charset=utf-8",
			status:         http.StatusOK,
			wantGzip:       true,
			wantVary:       true,
		},
		{
			name:           "skips_sse_streams",
			method:         http.MethodGet,
			acceptEncoding: "gzip",
			contentType:    "text/event-stream",
			status:         http.StatusOK,
			wantGzip:       false,
		},
		{
			name:           "skips_already_compressed_archive",
			method:         http.MethodGet,
			acceptEncoding: "gzip",
			contentType:    "application/gzip",
			status:         http.StatusOK,
			wantGzip:       false,
		},
		{
			name:           "skips_preset_brotli_encoding",
			method:         http.MethodGet,
			acceptEncoding: "gzip",
			contentType:    "text/javascript",
			presetEncoding: "br",
			status:         http.StatusOK,
			wantGzip:       false,
		},
		{
			name:           "skips_206_partial_content",
			method:         http.MethodGet,
			acceptEncoding: "gzip",
			contentType:    "text/javascript",
			contentRange:   "bytes 0-99/1050",
			status:         http.StatusPartialContent,
			wantGzip:       false,
		},
		{
			name:           "skips_when_q_zero",
			method:         http.MethodGet,
			acceptEncoding: "gzip;q=0",
			contentType:    "application/json",
			status:         http.StatusOK,
			wantGzip:       false,
			wantVary:       true,
		},
		{
			name:           "skips_when_q_zero_float",
			method:         http.MethodGet,
			acceptEncoding: "gzip;q=0.0",
			contentType:    "application/json",
			status:         http.StatusOK,
			wantGzip:       false,
			wantVary:       true,
		},
		{
			name:           "skips_without_accept_encoding_but_sets_vary",
			method:         http.MethodGet,
			acceptEncoding: "",
			contentType:    "text/javascript; charset=utf-8",
			status:         http.StatusOK,
			wantGzip:       false,
			wantVary:       true,
		},
		{
			name:           "skips_head_requests_but_sets_vary",
			method:         http.MethodHead,
			acceptEncoding: "gzip",
			contentType:    "text/javascript; charset=utf-8",
			status:         http.StatusOK,
			wantGzip:       false,
			wantVary:       true,
		},
		{
			name:           "skips_204_no_content",
			method:         http.MethodGet,
			acceptEncoding: "gzip",
			contentType:    "application/json",
			status:         http.StatusNoContent,
			wantGzip:       false,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			h := gzipMiddleware(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				if tc.contentType != "" {
					w.Header().Set("Content-Type", tc.contentType)
				}
				if tc.presetEncoding != "" {
					w.Header().Set("Content-Encoding", tc.presetEncoding)
				}
				if tc.contentRange != "" {
					w.Header().Set("Content-Range", tc.contentRange)
				}
				w.WriteHeader(tc.status)
				if tc.status != http.StatusNoContent && tc.method != http.MethodHead {
					_, _ = w.Write([]byte(payload))
				}
			}))

			req := httptest.NewRequest(tc.method, "/test", http.NoBody)
			if tc.acceptEncoding != "" {
				req.Header.Set("Accept-Encoding", tc.acceptEncoding)
			}
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)

			gotVary := strings.Contains(rec.Header().Get("Vary"), "Accept-Encoding")
			if tc.wantVary && !gotVary {
				t.Fatalf("expected Vary: Accept-Encoding, got %q", rec.Header().Get("Vary"))
			}

			gotEncoding := rec.Header().Get("Content-Encoding")
			if tc.wantGzip {
				if gotEncoding != "gzip" {
					t.Fatalf("Content-Encoding = %q, want gzip", gotEncoding)
				}
				zr, err := gzip.NewReader(rec.Body)
				if err != nil {
					t.Fatalf("gzip.NewReader: %v", err)
				}
				defer func() { _ = zr.Close() }()
				raw, err := io.ReadAll(zr)
				if err != nil {
					t.Fatalf("read gunzipped body: %v", err)
				}
				if string(raw) != payload {
					t.Fatalf("decoded payload len=%d, want %d", len(raw), len(payload))
				}
			} else {
				if gotEncoding == "gzip" {
					t.Fatalf("unexpected gzip encoding for %s", tc.name)
				}
				if tc.presetEncoding != "" && gotEncoding != tc.presetEncoding {
					t.Fatalf("Content-Encoding = %q, want %q", gotEncoding, tc.presetEncoding)
				}
				if tc.status != http.StatusNoContent && tc.method != http.MethodHead && rec.Body.String() != payload {
					t.Fatalf("plain body mismatch")
				}
			}
		})
	}
}
