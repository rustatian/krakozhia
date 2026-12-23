package cli_test

import (
	"bytes"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/rustatian/krakozhia/internal/cli"
)

type failReader struct {
	t *testing.T
}

func (r failReader) Read(_ []byte) (int, error) {
	r.t.Errorf("unexpected stdin read during help")
	return 0, io.EOF
}

func TestCLIHelpWithoutConfig(t *testing.T) {
	t.Setenv("KRAKOZHIA_CONFIG", filepath.Join(t.TempDir(), "missing-config.json"))

	cases := []struct {
		name           string
		args           []string
		wantContains   []string
		wantNotContain []string
	}{
		{
			name: "root_no_args",
			args: nil,
			wantContains: []string{
				"krakozhia",
				"help --all",
				"KRAKOZHIA_CONFIG",
				"review",
				"skills",
				"serve",
				"healthcheck",
			},
			wantNotContain: []string{"KRAKOZHIA_API_TOKEN"},
		},
		{
			name: "root_help_cmd",
			args: []string{"help"},
			wantContains: []string{
				"krakozhia",
				"help --all",
				"review",
				"skills",
				"serve",
			},
		},
		{
			name: "root_help_flag",
			args: []string{"--help"},
			wantContains: []string{
				"krakozhia",
				"help --all",
				"review",
				"skills",
				"serve",
			},
		},
		{
			name: "root_short_help_flag",
			args: []string{"-h"},
			wantContains: []string{
				"krakozhia",
				"review",
				"skills",
				"serve",
			},
		},
		{
			name: "review_group_help",
			args: []string{"review", "--help"},
			wantContains: []string{
				"push",
				"list",
				"watch",
				"audit",
				"worker",
				"delete",
			},
		},
		{
			name: "review_push_help",
			args: []string{"review", "push", "--help"},
			wantContains: []string{
				"--review",
				"--base",
				"--range",
				"--working-tree",
				"--design-doc",
				"--context",
				"--json",
			},
		},
		{
			name: "review_watch_help",
			args: []string{"review", "watch", "--help"},
			wantContains: []string{
				"--timeout",
				"--ignore-approved",
			},
			wantNotContain: []string{
				"--after-comment",
			},
		},
		{
			name: "review_worker_help",
			args: []string{"review", "worker", "--help"},
			wantContains: []string{
				"--workflow-worker",
				"--repo-root",
			},
			wantNotContain: []string{
				"KRAKOZHIA_WORKER_GITHUB_TOKEN",
				"KRAKOZHIA_WORKER_GITHUB_TOKENS",
			},
		},
		{
			name: "skills_group_help",
			args: []string{"skills", "--help"},
			wantContains: []string{
				"\n  sync ",
				"\n  list ",
				"\n  show ",
				"\n  delete ",
			},
		},
		{
			name: "skills_sync_help",
			args: []string{"skills", "sync", "--help"},
			wantContains: []string{
				"--from",
				"--only",
				"--project",
				"--languages",
				"--overlay",
				"--enabled",
				"--prune",
				"--dry-run",
				"--json",
			},
		},
		{
			name: "serve_help",
			args: []string{"serve", "--help"},
			wantContains: []string{
				"KRAKOZHIA_DB_DSN",
				"KRAKOZHIA_LISTEN",
				"KRAKOZHIA_GRPC_LISTEN",
				"KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER",
			},
			wantNotContain: []string{
				"KRAKOZHIA_API_TOKEN",
				"KRAKOZHIA_GRPC_INTERNAL_LISTEN",
				"KRAKOZHIA_GRPC_TLS_CERT",
				"KRAKOZHIA_GRPC_TLS_KEY",
			},
		},
		{
			name: "help_serve",
			args: []string{"help", "serve"},
			wantContains: []string{
				"KRAKOZHIA_DB_DSN",
			},
			wantNotContain: []string{
				"KRAKOZHIA_API_TOKEN",
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var stdout, stderr bytes.Buffer
			err := cli.Run(tc.args, strings.NewReader(""), &stdout, &stderr)
			if err != nil {
				t.Fatalf("cli.Run(%v) error = %v, stderr = %q", tc.args, err, stderr.String())
			}
			if stderr.Len() != 0 {
				t.Fatalf("cli.Run(%v) wrote stderr = %q, want empty", tc.args, stderr.String())
			}
			out := stdout.String()
			for _, want := range tc.wantContains {
				if !strings.Contains(out, want) {
					t.Errorf("cli.Run(%v) stdout missing %q\noutput:\n%s", tc.args, want, out)
				}
			}
			for _, bad := range tc.wantNotContain {
				if strings.Contains(out, bad) {
					t.Errorf("cli.Run(%v) stdout unexpectedly contains %q\noutput:\n%s", tc.args, bad, out)
				}
			}
		})
	}
}

func TestHealthcheckCommand(t *testing.T) {
	cases := []struct {
		name     string
		status   int
		redirect bool
		wantErr  bool
	}{
		{name: "ok_200_succeeds", status: http.StatusOK, wantErr: false},
		{name: "unavailable_503_fails", status: http.StatusServiceUnavailable, wantErr: true},
		{name: "redirect_302_fails", status: http.StatusFound, redirect: true, wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method != http.MethodGet || r.URL.Path != "/healthz" {
					t.Errorf("unexpected request %s %s", r.Method, r.URL.Path)
				}
				if tc.redirect {
					http.Redirect(w, r, "/other", tc.status)
					return
				}
				w.WriteHeader(tc.status)
			}))
			t.Cleanup(ts.Close)

			var stdout, stderr bytes.Buffer
			err := cli.Run([]string{"healthcheck", "--url", ts.URL + "/healthz"}, nil, &stdout, &stderr)
			if (err != nil) != tc.wantErr {
				t.Fatalf("healthcheck err = %v, wantErr %v", err, tc.wantErr)
			}
		})
	}
}

func TestCLIHelpNeverCallsGRPC(t *testing.T) {
	rpcStats := newGzipStatsRecorder()
	target := startCLITestGRPC(
		t,
		nil,
		grpc.StatsHandler(rpcStats),
		grpc.UnknownServiceHandler(func(_ any, ss grpc.ServerStream) error {
			method, _ := grpc.MethodFromServerStream(ss)
			t.Errorf("unexpected gRPC request during help: %s", method)
			return status.Error(codes.Internal, "unexpected gRPC call during help")
		}),
	)
	t.Cleanup(func() {
		if calls := rpcStats.TotalCalls(); calls != 0 {
			t.Errorf("expected 0 RPC calls during help, got %d", calls)
		}
	})
	setupTestEnv(t, target)

	cases := []struct {
		name string
		args []string
	}{
		{name: "skills_help", args: []string{"skills", "--help"}},
		{name: "skills_show_help", args: []string{"skills", "show", "--help"}},
		{name: "skills_delete_help", args: []string{"skills", "delete", "--help"}},
		{name: "review_delete_help", args: []string{"review", "delete", "--help"}},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var stdout, stderr bytes.Buffer
			err := cli.Run(tc.args, failReader{t: t}, &stdout, &stderr)
			if err != nil {
				t.Fatalf("cli.Run(%v) error = %v", tc.args, err)
			}
			if stdout.Len() == 0 {
				t.Fatalf("cli.Run(%v) wrote empty stdout", tc.args)
			}
			if stderr.Len() != 0 {
				t.Fatalf("cli.Run(%v) wrote stderr = %q, want empty", tc.args, stderr.String())
			}
		})
	}
}

func TestCLIHelpAll(t *testing.T) {
	t.Setenv("KRAKOZHIA_CONFIG", filepath.Join(t.TempDir(), "missing-config.json"))

	t.Run("full_tree", func(t *testing.T) {
		var stdout, stderr bytes.Buffer
		if err := cli.Run([]string{"help", "--all"}, nil, &stdout, &stderr); err != nil {
			t.Fatalf("help --all error = %v, stderr = %q", err, stderr.String())
		}
		if stderr.Len() != 0 {
			t.Fatalf("help --all stderr = %q, want empty", stderr.String())
		}
		out := stdout.String()
		requiredSections := []string{
			"COMMAND: krakozhia skills sync",
			"COMMAND: krakozhia skills list",
			"COMMAND: krakozhia skills show",
			"COMMAND: krakozhia skills delete",
			"krakozhia review push",
			"krakozhia review list",
			"krakozhia review watch",
			"krakozhia review audit",
			"krakozhia review worker",
			"krakozhia review delete",
			"krakozhia serve",
		}
		for _, want := range requiredSections {
			if !strings.Contains(out, want) {
				t.Errorf("help --all missing %q", want)
			}
		}
	})

	t.Run("subtree_review", func(t *testing.T) {
		var stdout, stderr bytes.Buffer
		if err := cli.Run([]string{"help", "--all", "review"}, nil, &stdout, &stderr); err != nil {
			t.Fatalf("help --all review error = %v", err)
		}
		out := stdout.String()
		for _, want := range []string{"krakozhia review push", "krakozhia review list", "krakozhia review watch", "krakozhia review delete"} {
			if !strings.Contains(out, want) {
				t.Errorf("help --all review missing %q", want)
			}
		}
		if strings.Contains(out, "COMMAND: krakozhia skills") {
			t.Errorf("help --all review should not include unrelated skills section")
		}
	})
}

func TestCLIUnknownCommandsAndFlagsReturnError(t *testing.T) {
	t.Setenv("KRAKOZHIA_CONFIG", filepath.Join(t.TempDir(), "missing-config.json"))

	cases := []struct {
		name string
		args []string
	}{
		{name: "unknown_root_cmd", args: []string{"nonexistent"}},
		{name: "unknown_skills_subcmd", args: []string{"skills", "nonexistent"}},
		{name: "unknown_review_subcmd", args: []string{"review", "nonexistent"}},
		{name: "unknown_help_topic", args: []string{"help", "nonexistent"}},
		{name: "unknown_nested_help_topic", args: []string{"help", "review", "nonexistent"}},
		{name: "extra_leaf_help_topic", args: []string{"help", "serve", "extra"}},
		{name: "unknown_help_all_topic", args: []string{"help", "--all", "nonexistent"}},
		{name: "unknown_flag", args: []string{"review", "push", "--does-not-exist"}},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var stdout, stderr bytes.Buffer
			err := cli.Run(tc.args, nil, &stdout, &stderr)
			if err == nil {
				t.Fatalf("cli.Run(%v) returned nil, want error", tc.args)
			}
			if stdout.Len() != 0 {
				t.Fatalf("cli.Run(%v) wrote stdout = %q on error, want empty", tc.args, stdout.String())
			}
		})
	}
}

func TestCLIServeCommandDispatch(t *testing.T) {
	t.Run("serve_help_does_not_start_server", func(t *testing.T) {
		called := false
		var stdout, stderr bytes.Buffer
		err := cli.RunWithServe([]string{"serve", "--help"}, nil, &stdout, &stderr, func() error {
			called = true
			return nil
		})
		if err != nil {
			t.Fatalf("serve --help error = %v", err)
		}
		if called {
			t.Fatal("serveFn was invoked during serve --help")
		}
		if !strings.Contains(stdout.String(), "KRAKOZHIA_DB_DSN") {
			t.Fatalf("serve --help missing KRAKOZHIA_DB_DSN: %q", stdout.String())
		}
	})

	t.Run("serve_extra_arg_rejected", func(t *testing.T) {
		called := false
		var stdout, stderr bytes.Buffer
		err := cli.RunWithServe([]string{"serve", "extra"}, nil, &stdout, &stderr, func() error {
			called = true
			return nil
		})
		if err == nil || !strings.Contains(err.Error(), "usage:") {
			t.Fatalf("serve extra error = %v, want usage error", err)
		}
		if called {
			t.Fatal("serveFn was invoked when extra arg was passed")
		}
	})

	t.Run("serve_invokes_runner", func(t *testing.T) {
		called := false
		var stdout, stderr bytes.Buffer
		err := cli.RunWithServe([]string{"serve"}, nil, &stdout, &stderr, func() error {
			called = true
			return nil
		})
		if err != nil {
			t.Fatalf("serve error = %v", err)
		}
		if !called {
			t.Fatal("serveFn was not invoked")
		}
	})
}
