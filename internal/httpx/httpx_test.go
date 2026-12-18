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
		body        []byte
		wantName    string
		wantErrType string
	}{
		{name: "plain json", body: []byte(`{"name":"ok"}`), wantName: "ok"},
		{name: "gzip json", encoding: "gzip", body: gzipData([]byte(`{"name":"zipped"}`)), wantName: "zipped"},
		{name: "unsupported encoding", encoding: "br", body: []byte(`{"name":"x"}`), wantErrType: "bad_request"},
		{name: "bad gzip", encoding: "gzip", body: []byte("not-gzip"), wantErrType: "bad_request"},
		{name: "empty body", body: []byte("   "), wantErrType: "bad_request"},
		{name: "trailing tokens", body: []byte(`{"name":"a"}{}`), wantErrType: "bad_request"},
		{name: "duplicate object keys rejected by json/v2", body: []byte(`{"name":"a","name":"b"}`), wantErrType: "bad_request"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(http.MethodPost, "/test", bytes.NewReader(tc.body))
			if tc.encoding != "" {
				req.Header.Set("Content-Encoding", tc.encoding)
			}
			rec := httptest.NewRecorder()
			var dst struct {
				Name string `json:"name"`
			}
			err := httpx.DecodeGzipJSON(rec, req, &dst)
			if tc.wantErrType == "" {
				if err != nil || dst.Name != tc.wantName {
					t.Fatalf("DecodeGzipJSON() err=%v name=%q, want nil / %q", err, dst.Name, tc.wantName)
				}
				return
			}
			if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
				t.Fatalf("err = %T (%v), want BadRequestError", err, err)
			}
		})
	}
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
