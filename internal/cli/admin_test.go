package cli_test

import (
	"bytes"
	json "encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/cli"
	"github.com/rustatian/krakozhia/internal/server"
)

func TestAdminReembedCLI(t *testing.T) {
	var seen []server.ReembedRequest
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/api/v1/admin/reembed" {
			t.Errorf("unexpected request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
			return
		}
		var req server.ReembedRequest
		if err := json.UnmarshalRead(r.Body, &req); err != nil {
			t.Errorf("decode request: %v", err)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		seen = append(seen, req)
		w.Header().Set("Content-Type", "application/json")
		if req.Target == server.ReembedTargetChunks && req.AfterID == "" {
			_ = json.MarshalWrite(w, server.ReembedResponse{
				Results: []server.ReembedTableResult{{
					Target:      server.ReembedTargetChunks,
					Processed:   1,
					Updated:     1,
					NextAfterID: "doc/a#0",
					Done:        false,
				}},
			})
			return
		}
		_ = json.MarshalWrite(w, server.ReembedResponse{
			Results: []server.ReembedTableResult{{
				Target:    req.Target,
				Processed: 1,
				Updated:   1,
				Done:      true,
			}},
			GlobalRulesReset: true,
		})
	}))
	defer srv.Close()
	setupTestEnv(t, srv.URL, "secret-token")

	var stdout, stderr bytes.Buffer
	if err := cli.Run([]string{"admin", "reembed", "--batch-size", "1"}, strings.NewReader(""), &stdout, &stderr); err != nil {
		t.Fatalf("admin reembed error = %v, stderr=%q", err, stderr.String())
	}
	if len(seen) != 6 {
		t.Fatalf("expected 6 paginated requests (2 for chunks + 1 each for 4 tables), got %d: %+v", len(seen), seen)
	}
	if seen[0].Target != server.ReembedTargetChunks || seen[1].AfterID != "doc/a#0" {
		t.Fatalf("chunks pagination = %+v", seen[:2])
	}
	if !strings.Contains(stdout.String(), "chunks: processed=2 updated=2") ||
		!strings.Contains(stdout.String(), "resources: processed=1 updated=1") {
		t.Fatalf("unexpected stdout:\n%s", stdout.String())
	}

	// Single-target resume with --after works; --after without --target and unknown --target fail before HTTP.
	cases := []struct {
		name    string
		args    []string
		wantErr bool
	}{
		{name: "single target with cursor", args: []string{"admin", "reembed", "--target", "chunks", "--after", "doc/a#0"}},
		{name: "after without target fails", args: []string{"admin", "reembed", "--after", "doc/a#0"}, wantErr: true},
		{name: "unknown target fails", args: []string{"admin", "reembed", "--target", "invalid"}, wantErr: true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var out, errBuf bytes.Buffer
			err := cli.Run(tc.args, strings.NewReader(""), &out, &errBuf)
			if (err != nil) != tc.wantErr {
				t.Fatalf("cli.Run(%v) err = %v, wantErr=%v", tc.args, err, tc.wantErr)
			}
		})
	}
}
