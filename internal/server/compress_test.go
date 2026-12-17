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
		status         int
		wantGzip       bool
	}{
		{
			name:           "compresses_json_when_accepted",
			method:         http.MethodGet,
			acceptEncoding: "gzip, br",
			contentType:    "application/json; charset=utf-8",
			status:         http.StatusOK,
			wantGzip:       true,
		},
		{
			name:           "compresses_html_when_accepted",
			method:         http.MethodGet,
			acceptEncoding: "gzip",
			contentType:    "text/html; charset=utf-8",
			status:         http.StatusOK,
			wantGzip:       true,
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
			name:           "skips_when_q_zero",
			method:         http.MethodGet,
			acceptEncoding: "gzip;q=0",
			contentType:    "application/json",
			status:         http.StatusOK,
			wantGzip:       false,
		},
		{
			name:           "skips_without_accept_encoding",
			method:         http.MethodGet,
			acceptEncoding: "",
			contentType:    "application/json",
			status:         http.StatusOK,
			wantGzip:       false,
		},
		{
			name:           "skips_head_requests",
			method:         http.MethodHead,
			acceptEncoding: "gzip",
			contentType:    "application/json",
			status:         http.StatusOK,
			wantGzip:       false,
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
				if tc.status != http.StatusNoContent && tc.method != http.MethodHead && rec.Body.String() != payload {
					t.Fatalf("plain body mismatch")
				}
			}
		})
	}
}
