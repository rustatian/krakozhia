package httpx_test

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/httpx"
)

func TestNormalizePublicURL(t *testing.T) {
	t.Parallel()

	if httpx.DefaultPublicURL != "http://127.0.0.1:8080" {
		t.Fatalf("DefaultPublicURL = %q, want http://127.0.0.1:8080", httpx.DefaultPublicURL)
	}

	cases := []struct {
		name string
		raw  string
		want string
	}{
		{name: "empty", raw: "", want: ""},
		{name: "whitespace", raw: "   ", want: ""},
		{name: "default_url_case_trimmed", raw: "  HTTP://127.0.0.1:8080 ", want: "http://127.0.0.1:8080"},
		{name: "default_url_case_and_trailing_slash_trimmed", raw: "  HTTP://127.0.0.1:8080/ ", want: "http://127.0.0.1:8080"},
		{name: "krakozhia_scheme_preserved", raw: "krakozhia://", want: "krakozhia://"},
		{name: "krakozhia_scheme_case_trimmed", raw: "  KRAKOZHIA:// ", want: "krakozhia://"},
		{name: "https_trailing_slash_trimmed", raw: "https://pub.example.com/", want: "https://pub.example.com"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := httpx.NormalizePublicURL(tc.raw); got != tc.want {
				t.Fatalf("NormalizePublicURL(%q) = %q, want %q", tc.raw, got, tc.want)
			}
		})
	}
}

func TestEntityURL(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name      string
		publicURL string
		prefix    string
		id        string
		want      string
	}{
		{
			name:      "empty_defaults_to_localhost_http_review",
			publicURL: "",
			prefix:    "/reviews/",
			id:        "rev_1",
			want:      "http://127.0.0.1:8080/reviews/rev_1",
		},
		{
			name:      "explicit_krakozhia_scheme_no_triple_slash",
			publicURL: "krakozhia://",
			prefix:    "/tutorials/",
			id:        "tut 1",
			want:      "krakozhia://tutorials/tut%201",
		},
		{
			name:      "https_base_without_trailing_slash",
			publicURL: "https://pub.example.com",
			prefix:    "/reviews/",
			id:        "rev_1",
			want:      "https://pub.example.com/reviews/rev_1",
		},
		{
			name:      "https_base_trims_trailing_slash",
			publicURL: "https://pub.example.com/",
			prefix:    "/tutorials/",
			id:        "tut_2",
			want:      "https://pub.example.com/tutorials/tut_2",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := httpx.EntityURL(tc.publicURL, tc.prefix, tc.id); got != tc.want {
				t.Fatalf("EntityURL(%q, %q, %q) = %q, want %q", tc.publicURL, tc.prefix, tc.id, got, tc.want)
			}
		})
	}
}

func TestDomainErrorsAndWriteJSON(t *testing.T) {
	t.Parallel()

	if got := (httpx.BadRequestError{Msg: "bad input"}).Error(); got != "bad input" {
		t.Fatalf("BadRequestError.Error() = %q", got)
	}
	if got := (httpx.ServiceUnavailableError{Msg: "down"}).Error(); got != "down" {
		t.Fatalf("ServiceUnavailableError.Error() = %q", got)
	}

	rec := httptest.NewRecorder()
	httpx.WriteJSON(rec, http.StatusCreated, map[string]string{"status": "ok"})
	if rec.Code != http.StatusCreated {
		t.Fatalf("status = %d, want 201", rec.Code)
	}
	if ct := rec.Header().Get("Content-Type"); ct != "application/json" {
		t.Fatalf("Content-Type = %q, want application/json", ct)
	}
	if !strings.Contains(rec.Body.String(), `"status":"ok"`) {
		t.Fatalf("body = %q", rec.Body.String())
	}
}
