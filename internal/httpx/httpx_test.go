package httpx_test

import (
	"bytes"
	"compress/gzip"
	"crypto/tls"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

type customStatusError struct {
	code int
	msg  string
}

func (e customStatusError) Error() string   { return e.msg }
func (e customStatusError) HTTPStatus() int { return e.code }

func TestWriteError(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name       string
		err        error
		wantStatus int
		wantSubstr string
	}{
		{
			name:       "secrets findings error returns 422",
			err:        &secrets.FindingsError{Findings: []secrets.Finding{{Rule: "github_token"}}},
			wantStatus: http.StatusUnprocessableEntity,
			wantSubstr: `"findings"`,
		},
		{
			name:       "bad request returns 400",
			err:        httpx.BadRequestError{Msg: "bad param"},
			wantStatus: http.StatusBadRequest,
			wantSubstr: "bad param",
		},
		{
			name:       "payload too large returns 413",
			err:        httpx.PayloadTooLargeError{Msg: "too big"},
			wantStatus: http.StatusRequestEntityTooLarge,
			wantSubstr: "too big",
		},
		{
			name:       "service unavailable returns 503",
			err:        httpx.ServiceUnavailableError{Msg: "offline"},
			wantStatus: http.StatusServiceUnavailable,
			wantSubstr: "offline",
		},
		{
			name:       "custom StatusError maps status",
			err:        customStatusError{code: http.StatusBadGateway, msg: "upstream down"},
			wantStatus: http.StatusBadGateway,
			wantSubstr: "upstream down",
		},
		{
			name:       "store invalid input returns 400",
			err:        fmt.Errorf("bad: %w", store.ErrInvalidInput),
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "store conflict returns 409",
			err:        fmt.Errorf("dup: %w", store.ErrConflict),
			wantStatus: http.StatusConflict,
		},
		{
			name:       "store not found returns 404",
			err:        fmt.Errorf("missing: %w", store.ErrNotFound),
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "unknown error returns 500",
			err:        errors.New("boom"),
			wantStatus: http.StatusInternalServerError,
			wantSubstr: "boom",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			rec := httptest.NewRecorder()
			httpx.WriteError(rec, tc.err)
			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%q)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantSubstr != "" && !strings.Contains(rec.Body.String(), tc.wantSubstr) {
				t.Fatalf("body = %q, want substring %q", rec.Body.String(), tc.wantSubstr)
			}
		})
	}
}

func TestDecodeGzipJSON(t *testing.T) {
	t.Parallel()

	gzipData := func(raw []byte) []byte {
		var buf bytes.Buffer
		gz := gzip.NewWriter(&buf)
		_, _ = gz.Write(raw)
		_ = gz.Close()
		return buf.Bytes()
	}

	cases := []struct {
		name        string
		encoding    string
		nilBody     bool
		body        []byte
		wantName    string
		wantErrType string
	}{
		{name: "plain json", body: []byte(`{"name":"ok"}`), wantName: "ok"},
		{name: "identity json", encoding: "identity", body: []byte(`{"name":"plain"}`), wantName: "plain"},
		{name: "gzip json", encoding: "gzip", body: gzipData([]byte(`{"name":"zipped"}`)), wantName: "zipped"},
		{name: "nil body", nilBody: true, wantErrType: "bad_request"},
		{name: "unsupported encoding", encoding: "br", body: []byte(`{"name":"x"}`), wantErrType: "bad_request"},
		{name: "bad gzip", encoding: "gzip", body: []byte("not-gzip"), wantErrType: "bad_request"},
		{name: "empty body", body: []byte("   "), wantErrType: "bad_request"},
		{name: "trailing tokens", body: []byte(`{"name":"a"}{}`), wantErrType: "bad_request"},
		{name: "duplicate object keys rejected by json/v2", body: []byte(`{"name":"a","name":"b"}`), wantErrType: "bad_request"},
		{name: "wire payload exceeds limit", body: bytes.Repeat([]byte(" "), httpx.MaxGzipWireBytes+1), wantErrType: "payload_too_large"},
		{name: "decompressed payload exceeds limit", encoding: "gzip", body: gzipData(bytes.Repeat([]byte("a"), httpx.MaxGzipUncompressedBytes+1)), wantErrType: "payload_too_large"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			var req *http.Request
			if tc.nilBody {
				req = httptest.NewRequest(http.MethodPost, "/test", http.NoBody)
				req.Body = nil
			} else {
				req = httptest.NewRequest(http.MethodPost, "/test", bytes.NewReader(tc.body))
			}
			if tc.encoding != "" {
				req.Header.Set("Content-Encoding", tc.encoding)
			}
			rec := httptest.NewRecorder()
			var dst struct {
				Name string `json:"name"`
			}
			err := httpx.DecodeGzipJSON(rec, req, &dst)
			switch tc.wantErrType {
			case "":
				if err != nil || dst.Name != tc.wantName {
					t.Fatalf("DecodeGzipJSON() err=%v name=%q, want nil / %q", err, dst.Name, tc.wantName)
				}
			case "bad_request":
				if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
					t.Fatalf("err = %T (%v), want BadRequestError", err, err)
				}
			case "payload_too_large":
				if _, ok := errors.AsType[httpx.PayloadTooLargeError](err); !ok {
					t.Fatalf("err = %T (%v), want PayloadTooLargeError", err, err)
				}
			}
		})
	}
}

func TestDecodeJSONAndOptional(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name        string
		optional    bool
		nilBody     bool
		body        []byte
		wantName    string
		wantErrType string
	}{
		{name: "required valid", body: []byte(`{"name":"ok"}`), wantName: "ok"},
		{name: "required empty", body: []byte("  "), wantErrType: "bad_request"},
		{name: "required nil body", nilBody: true, wantErrType: "bad_request"},
		{name: "required trailing tokens", body: []byte(`{"name":"a"}{}`), wantErrType: "bad_request"},
		{name: "required duplicate key", body: []byte(`{"name":"a","name":"b"}`), wantErrType: "bad_request"},
		{name: "required exceeds limit", body: bytes.Repeat([]byte(" "), httpx.MaxJSONBodyBytes+1), wantErrType: "payload_too_large"},
		{name: "optional valid", optional: true, body: []byte(`{"name":"opt"}`), wantName: "opt"},
		{name: "optional whitespace", optional: true, body: []byte(" \t\n "), wantName: ""},
		{name: "optional nil body", optional: true, nilBody: true, wantName: ""},
		{name: "optional invalid json", optional: true, body: []byte(`{bad`), wantErrType: "bad_request"},
		{name: "optional exceeds limit", optional: true, body: bytes.Repeat([]byte(" "), httpx.MaxJSONBodyBytes+1), wantErrType: "payload_too_large"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			var req *http.Request
			if tc.nilBody {
				req = httptest.NewRequest(http.MethodPost, "/test", http.NoBody)
				req.Body = nil
			} else {
				req = httptest.NewRequest(http.MethodPost, "/test", bytes.NewReader(tc.body))
			}
			rec := httptest.NewRecorder()
			var dst struct {
				Name string `json:"name"`
			}
			var err error
			if tc.optional {
				err = httpx.DecodeOptionalJSON(rec, req, &dst)
			} else {
				err = httpx.DecodeJSON(rec, req, &dst)
			}
			switch tc.wantErrType {
			case "":
				if err != nil || dst.Name != tc.wantName {
					t.Fatalf("err=%v name=%q, want nil / %q", err, dst.Name, tc.wantName)
				}
			case "bad_request":
				if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
					t.Fatalf("err = %T (%v), want BadRequestError", err, err)
				}
			case "payload_too_large":
				if _, ok := errors.AsType[httpx.PayloadTooLargeError](err); !ok {
					t.Fatalf("err = %T (%v), want PayloadTooLargeError", err, err)
				}
			}
		})
	}
}

func TestParseQueryHelpers(t *testing.T) {
	t.Parallel()

	intCases := []struct {
		name string
		raw  string
		def  int
		want int
	}{
		{name: "empty uses default", raw: "", def: 50, want: 50},
		{name: "invalid uses default", raw: "abc", def: 25, want: 25},
		{name: "negative parses", raw: "-3", def: 10, want: -3},
		{name: "positive parses", raw: "42", def: 10, want: 42},
	}
	for _, tc := range intCases {
		t.Run("ParseIntQuery/"+tc.name, func(t *testing.T) {
			t.Parallel()
			if got := httpx.ParseIntQuery(tc.raw, tc.def); got != tc.want {
				t.Fatalf("ParseIntQuery(%q, %d) = %d, want %d", tc.raw, tc.def, got, tc.want)
			}
		})
	}

	nonNegIntCases := []struct {
		name    string
		target  string
		want    int
		wantErr string
	}{
		{name: "omitted returns 0", target: "/x", want: 0},
		{name: "whitespace returns 0", target: "/x?revision=%20%20", want: 0},
		{name: "zero", target: "/x?revision=0", want: 0},
		{name: "positive", target: "/x?revision=7", want: 7},
		{name: "negative rejected", target: "/x?revision=-1", wantErr: "revision must be a non-negative integer"},
		{name: "non-numeric rejected", target: "/x?revision=abc", wantErr: "revision must be a non-negative integer"},
	}
	for _, tc := range nonNegIntCases {
		t.Run("ParseNonNegativeIntQuery/"+tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(http.MethodGet, tc.target, http.NoBody)
			got, err := httpx.ParseNonNegativeIntQuery(req, "revision")
			if tc.wantErr != "" {
				if err == nil || !strings.Contains(err.Error(), tc.wantErr) {
					t.Fatalf("err = %v, want substring %q", err, tc.wantErr)
				}
				return
			}
			if err != nil || got != tc.want {
				t.Fatalf("got=%d err=%v, want %d nil", got, err, tc.want)
			}
		})
	}

	nonNegInt64Cases := []struct {
		name    string
		target  string
		want    int64
		wantErr string
	}{
		{name: "omitted returns 0", target: "/x", want: 0},
		{name: "large int64", target: "/x?after_comment=1099511627776", want: 1 << 40},
		{name: "negative rejected", target: "/x?after_comment=-5", wantErr: "after_comment must be a non-negative integer"},
		{name: "overflow rejected", target: "/x?after_comment=99999999999999999999", wantErr: "after_comment must be a non-negative integer"},
	}
	for _, tc := range nonNegInt64Cases {
		t.Run("ParseNonNegativeInt64Query/"+tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(http.MethodGet, tc.target, http.NoBody)
			got, err := httpx.ParseNonNegativeInt64Query(req, "after_comment")
			if tc.wantErr != "" {
				if err == nil || !strings.Contains(err.Error(), tc.wantErr) {
					t.Fatalf("err = %v, want substring %q", err, tc.wantErr)
				}
				return
			}
			if err != nil || got != tc.want {
				t.Fatalf("got=%d err=%v, want %d nil", got, err, tc.want)
			}
		})
	}
}

type sseDeadlineRecorder struct {
	*httptest.ResponseRecorder
	deadlines []time.Time
}

func (r *sseDeadlineRecorder) SetWriteDeadline(d time.Time) error {
	r.deadlines = append(r.deadlines, d)
	return nil
}

type bareResponseWriter struct {
	header http.Header
	buf    bytes.Buffer
	status int
}

func (w *bareResponseWriter) Header() http.Header         { return w.header }
func (w *bareResponseWriter) Write(p []byte) (int, error) { return w.buf.Write(p) }
func (w *bareResponseWriter) WriteHeader(code int)        { w.status = code }

func TestWriteJSONAndSSEHelpers(t *testing.T) {
	t.Parallel()

	t.Run("WriteJSON encodes nil slice and map as empty json/v2 containers", func(t *testing.T) {
		t.Parallel()
		rec := httptest.NewRecorder()
		httpx.WriteJSON(rec, http.StatusCreated, struct {
			Items []string          `json:"items"`
			Meta  map[string]string `json:"meta"`
		}{})
		if rec.Code != http.StatusCreated {
			t.Fatalf("status = %d, want 201", rec.Code)
		}
		if got := rec.Header().Get("Content-Type"); got != "application/json" {
			t.Fatalf("Content-Type = %q, want application/json", got)
		}
		if got := rec.Body.String(); got != `{"items":[],"meta":{}}` {
			t.Fatalf("body = %q, want %q", got, `{"items":[],"meta":{}}`)
		}
	})

	t.Run("BeginSSE and WriteSSEEvent set headers, frame payload, and clear write deadline", func(t *testing.T) {
		t.Parallel()
		rec := &sseDeadlineRecorder{ResponseRecorder: httptest.NewRecorder()}
		rc := httpx.BeginSSE(rec)
		if err := httpx.WriteSSEEvent(rec, rc, "review.status", struct {
			Status string `json:"status"`
		}{Status: "approved"}); err != nil {
			t.Fatalf("WriteSSEEvent: %v", err)
		}
		wantHeaders := map[string]string{
			"Content-Type":           "text/event-stream",
			"X-Content-Type-Options": "nosniff",
			"Cache-Control":          "no-cache",
			"Connection":             "keep-alive",
			"X-Accel-Buffering":      "no",
		}
		for k, want := range wantHeaders {
			if got := rec.Header().Get(k); got != want {
				t.Fatalf("header %s = %q, want %q", k, got, want)
			}
		}
		if got := rec.Body.String(); got != "event: review.status\ndata: {\"status\":\"approved\"}\n\n" {
			t.Fatalf("SSE frame = %q", got)
		}
		if len(rec.deadlines) != 2 || rec.deadlines[0].IsZero() || !rec.deadlines[1].IsZero() {
			t.Fatalf("expected non-zero then zero write deadline, got %v", rec.deadlines)
		}
	})

	t.Run("WriteAndFlushSSE tolerates writers without Flusher", func(t *testing.T) {
		t.Parallel()
		w := &bareResponseWriter{header: make(http.Header)}
		rc := httpx.BeginSSE(w)
		if err := httpx.WriteAndFlushSSE(rc, func() error {
			_, err := w.Write([]byte(": keepalive\n\n"))
			return err
		}); err != nil {
			t.Fatalf("WriteAndFlushSSE on non-Flusher writer: %v", err)
		}
		if w.buf.String() != ": keepalive\n\n" {
			t.Fatalf("body = %q", w.buf.String())
		}
	})
}

func TestEntityURLAndRequestBaseURL(t *testing.T) {
	t.Parallel()

	var gotPublic, gotFromCtx string
	h := httpx.WithRequestBaseURL(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		gotPublic = httpx.EntityURL(r.Context(), nil, "https://pub.example.com", "/reviews/", "rev_1")
		gotFromCtx = httpx.EntityURL(r.Context(), nil, "", "/reviews/", "rev_1")
	}))
	req := httptest.NewRequest(http.MethodGet, "http://kb.local/mcp", http.NoBody)
	req.Host = "kb.example.com"
	req.Header.Set("X-Forwarded-Proto", "https, http")
	h.ServeHTTP(httptest.NewRecorder(), req)

	if gotPublic != "https://pub.example.com/reviews/rev_1" {
		t.Fatalf("publicURL precedence got %q", gotPublic)
	}
	if gotFromCtx != "https://kb.example.com/reviews/rev_1" {
		t.Fatalf("context base URL got %q", gotFromCtx)
	}

	tlsReq := httptest.NewRequest(http.MethodGet, "https://direct.local/x", http.NoBody)
	tlsReq.Host = "direct.local"
	tlsReq.TLS = &tls.ConnectionState{}
	if got := httpx.EntityURL(t.Context(), tlsReq, "", "/tutorials/", "tut 1"); got != "https://direct.local/tutorials/tut%201" {
		t.Fatalf("TLS request URL got %q", got)
	}
}
