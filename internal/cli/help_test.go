package cli_test

import (
	"bytes"
	"io"
	"os"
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
	t.Setenv("KRAKOZHIA_API_TOKEN", "")

	cases := []struct {
		name         string
		args         []string
		wantContains []string
	}{
		{
			name: "root_no_args",
			args: nil,
			wantContains: []string{
				"krakozhia",
				"help --all",
				"KRAKOZHIA_CONFIG",
				"KRAKOZHIA_API_TOKEN",
				"search",
				"learnings",
				"resources",
				"review",
				"tutorial",
				"serve",
			},
		},
		{
			name: "root_help_cmd",
			args: []string{"help"},
			wantContains: []string{
				"krakozhia",
				"help --all",
				"learnings",
				"serve",
			},
		},
		{
			name: "root_help_flag",
			args: []string{"--help"},
			wantContains: []string{
				"krakozhia",
				"help --all",
				"learnings",
				"serve",
			},
		},
		{
			name: "root_short_help_flag",
			args: []string{"-h"},
			wantContains: []string{
				"krakozhia",
				"learnings",
			},
		},
		{
			name: "learnings_group_help_flag",
			args: []string{"learnings", "--help"},
			wantContains: []string{
				"list",
				"save",
				"approve",
				"reject",
				"project",
				"languages",
				"hook",
				"delete",
			},
		},
		{
			name: "learnings_group_short_help",
			args: []string{"learnings", "-h"},
			wantContains: []string{
				"list",
				"save",
				"hook",
			},
		},
		{
			name: "learnings_group_bare",
			args: []string{"learnings"},
			wantContains: []string{
				"list",
				"save",
				"approve",
				"reject",
				"delete",
			},
		},
		{
			name: "help_learnings",
			args: []string{"help", "learnings"},
			wantContains: []string{
				"list",
				"save",
				"hook",
			},
		},
		{
			name: "learnings_save_help",
			args: []string{"learnings", "save", "--help"},
			wantContains: []string{
				"--id",
				"--category",
				"--title",
				"--content",
				"--file",
				"--project",
				"--languages",
				"--evidence",
				"--status",
				"--agent",
			},
		},
		{
			name: "learnings_list_help",
			args: []string{"help", "learnings", "list"},
			wantContains: []string{
				"--project",
				"--include-general",
				"--languages",
				"--include-agnostic",
				"--category",
				"--status",
				"--limit",
				"-k",
			},
		},
		{
			name: "learnings_hook_help",
			args: []string{"learnings", "hook", "--help"},
			wantContains: []string{
				"--format",
				"--dir",
				"antigravity",
				"claude",
			},
		},
		{
			name: "resources_group_help",
			args: []string{"resources", "--help"},
			wantContains: []string{
				"list",
				"get",
				"save",
				"delete",
			},
		},
		{
			name: "resources_save_help",
			args: []string{"resources", "save", "--help"},
			wantContains: []string{
				"--id",
				"--title",
				"--url",
				"--when",
				"--topics",
				"--notes",
				"--notes-file",
			},
		},
		{
			name: "bench_group_help",
			args: []string{"bench", "--help"},
			wantContains: []string{
				"record",
				"query",
				"compare",
			},
		},
		{
			name: "bench_record_help",
			args: []string{"bench", "record", "--help"},
			wantContains: []string{
				"--project",
				"--suite",
				"--metric",
				"--value",
				"--unit",
				"--baseline",
				"--delta",
				"--doc",
			},
		},
		{
			name: "instructions_group_help",
			args: []string{"instructions", "--help"},
			wantContains: []string{
				"push",
				"pull",
				"get",
			},
		},
		{
			name: "review_group_help",
			args: []string{"review", "--help"},
			wantContains: []string{
				"push",
				"list",
				"watch",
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
				"--context",
				"--json",
			},
		},
		{
			name: "review_watch_help",
			args: []string{"review", "watch", "--help"},
			wantContains: []string{
				"--after-comment",
				"--timeout",
				"--ignore-approved",
			},
		},
		{
			name: "review_worker_help",
			args: []string{"review", "worker", "--help"},
			wantContains: []string{
				"--workflow-worker",
				"KRAKOZHIA_WORKER_GITHUB_TOKEN ",
				"KRAKOZHIA_WORKER_GITHUB_TOKENS ",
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
			name: "tutorial_group_help",
			args: []string{"tutorial", "--help"},
			wantContains: []string{
				"push",
				"list",
				"watch",
				"delete",
				"worker",
			},
		},
		{
			name: "tutorial_worker_help",
			args: []string{"tutorial", "worker", "--help"},
			wantContains: []string{
				"--worker-id",
				"--agent-cmd",
				"--work-root",
				"--heartbeat",
				"--stale-after",
				"--job-timeout",
				"--after-comment",
				"--once",
				"--repo-map",
			},
		},
		{
			name: "project_group_help",
			args: []string{"project", "--help"},
			wantContains: []string{
				"merge",
				"aliases",
				"alias",
				"unalias",
			},
		},
		{
			name: "search_help",
			args: []string{"search", "--help"},
			wantContains: []string{
				"--project",
				"--kind",
				"--type",
				"--tag",
				"--state",
				"--limit",
				"-k",
				"--rerank",
			},
		},
		{
			name: "save_help",
			args: []string{"save", "--help"},
			wantContains: []string{
				"--name",
				"--type",
				"--project",
				"--title",
				"--agent",
				"--expected-revision",
			},
		},
		{
			name: "show_help",
			args: []string{"show", "--help"},
			wantContains: []string{
				"--revision",
				"--note",
			},
		},
		{
			name: "related_help",
			args: []string{"related", "--help"},
			wantContains: []string{
				"--kind",
				"--depth",
				"--limit",
				"-k",
			},
		},
		{
			name: "sync_chats_help",
			args: []string{"sync-chats", "--help"},
			wantContains: []string{
				"--since",
				"--all",
				"--agent",
				"--limit",
				"--dry-run",
				"--retry-failed",
				"--id",
			},
		},
		{
			name: "eval_help",
			args: []string{"eval", "--help"},
			wantContains: []string{
				"--rerank",
				"--kind",
				"--max-distance",
				"--min-text-score",
				"--min-rerank-score",
				"--limit",
				"-k",
			},
		},
		{
			name: "recall_help",
			args: []string{"recall", "--help"},
			wantContains: []string{
				"UserPromptSubmit",
				"stdin",
			},
		},
		{
			name: "admin_reembed_help",
			args: []string{"admin", "reembed", "--help"},
			wantContains: []string{
				"--target",
				"--after",
				"--batch-size",
			},
		},
		{
			name: "serve_help",
			args: []string{"serve", "--help"},
			wantContains: []string{
				"KRAKOZHIA_DB_DSN",
				"KRAKOZHIA_API_TOKEN",
				"KRAKOZHIA_LISTEN",
				"KRAKOZHIA_GRPC_INTERNAL_LISTEN",
				"KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER",
				"KRAKOZHIA_VERTEX_PROJECT",
			},
		},
		{
			name: "help_serve",
			args: []string{"help", "serve"},
			wantContains: []string{
				"KRAKOZHIA_DB_DSN",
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
		})
	}
}

func TestCLIHelpNeverCallsGRPC(t *testing.T) {
	rpcStats := newGzipStatsRecorder()
	target := startCLITestGRPC(
		t,
		"secret-token",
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
	setupTestEnv(t, target, "secret-token")

	cases := []struct {
		name string
		args []string
	}{
		{name: "search_help", args: []string{"search", "--help"}},
		{name: "learnings_approve_help", args: []string{"learnings", "approve", "--help"}},
		{name: "learnings_reject_help", args: []string{"learnings", "reject", "--help"}},
		{name: "learnings_delete_help", args: []string{"learnings", "delete", "--help"}},
		{name: "learnings_delete_short_help", args: []string{"learnings", "delete", "-h"}},
		{name: "learnings_project_help", args: []string{"learnings", "project", "--help"}},
		{name: "learnings_languages_help", args: []string{"learnings", "languages", "--help"}},
		{name: "resources_get_help", args: []string{"resources", "get", "--help"}},
		{name: "resources_delete_help", args: []string{"resources", "delete", "--help"}},
		{name: "skills_help", args: []string{"skills", "--help"}},
		{name: "skills_show_help", args: []string{"skills", "show", "--help"}},
		{name: "skills_delete_help", args: []string{"skills", "delete", "--help"}},
		{name: "review_delete_help", args: []string{"review", "delete", "--help"}},
		{name: "tutorial_delete_help", args: []string{"tutorial", "delete", "--help"}},
		{name: "project_merge_help", args: []string{"project", "merge", "--help"}},
		{name: "project_alias_help", args: []string{"project", "alias", "--help"}},
		{name: "project_unalias_help", args: []string{"project", "unalias", "--help"}},
		{name: "sync_help", args: []string{"sync", "--help"}},
		{name: "sync_github_help", args: []string{"sync-github", "--help"}},
		{name: "recall_help", args: []string{"recall", "--help"}},
		{name: "learnings_hook_help", args: []string{"learnings", "hook", "--help"}},
		{name: "tutorial_worker_help", args: []string{"tutorial", "worker", "--help"}},
	}

	trackPath := filepath.Join(t.TempDir(), "tracked-chats.txt")
	t.Setenv("KRAKOZHIA_TRACK_CHATS", trackPath)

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
	if _, err := os.Stat(trackPath); err == nil {
		t.Fatalf("KRAKOZHIA_TRACK_CHATS file %s should not be created during help", trackPath)
	}
}

func TestCLIHelpAll(t *testing.T) {
	t.Setenv("KRAKOZHIA_CONFIG", filepath.Join(t.TempDir(), "missing-config.json"))
	t.Setenv("KRAKOZHIA_API_TOKEN", "")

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
			"krakozhia search",
			"krakozhia show",
			"krakozhia list",
			"krakozhia related",
			"krakozhia save",
			"krakozhia instructions push",
			"krakozhia instructions pull",
			"krakozhia instructions get",
			"krakozhia learnings list",
			"krakozhia learnings save",
			"krakozhia learnings approve",
			"krakozhia learnings reject",
			"krakozhia learnings project",
			"krakozhia learnings languages",
			"krakozhia learnings hook",
			"krakozhia learnings delete",
			"krakozhia resources list",
			"krakozhia resources get",
			"krakozhia resources save",
			"krakozhia resources delete",
			"COMMAND: krakozhia skills sync",
			"COMMAND: krakozhia skills list",
			"COMMAND: krakozhia skills show",
			"COMMAND: krakozhia skills delete",
			"krakozhia bench record",
			"krakozhia bench query",
			"krakozhia bench compare",
			"krakozhia review push",
			"krakozhia review list",
			"krakozhia review watch",
			"krakozhia review delete",
			"krakozhia tutorial push",
			"krakozhia tutorial list",
			"krakozhia tutorial watch",
			"krakozhia tutorial delete",
			"krakozhia tutorial worker",
			"krakozhia sync",
			"krakozhia sync-chats",
			"krakozhia sync-github",
			"krakozhia project merge",
			"krakozhia project aliases",
			"krakozhia project alias",
			"krakozhia project unalias",
			"krakozhia recall",
			"krakozhia eval",
			"krakozhia serve",
		}
		for _, want := range requiredSections {
			if !strings.Contains(out, want) {
				t.Errorf("help --all missing %q", want)
			}
		}
	})

	t.Run("subtree_learnings", func(t *testing.T) {
		var stdout, stderr bytes.Buffer
		if err := cli.Run([]string{"help", "--all", "learnings"}, nil, &stdout, &stderr); err != nil {
			t.Fatalf("help --all learnings error = %v", err)
		}
		out := stdout.String()
		for _, want := range []string{"krakozhia learnings list", "krakozhia learnings save", "krakozhia learnings hook", "krakozhia learnings delete"} {
			if !strings.Contains(out, want) {
				t.Errorf("help --all learnings missing %q", want)
			}
		}
		if strings.Contains(out, "COMMAND: krakozhia bench") {
			t.Errorf("help --all learnings should not include unrelated bench section")
		}
	})
}

func TestCLIUnknownCommandsAndFlagsReturnError(t *testing.T) {
	t.Setenv("KRAKOZHIA_CONFIG", filepath.Join(t.TempDir(), "missing-config.json"))
	t.Setenv("KRAKOZHIA_API_TOKEN", "")

	cases := []struct {
		name string
		args []string
	}{
		{name: "unknown_root_cmd", args: []string{"nonexistent"}},
		{name: "unknown_bench_subcmd", args: []string{"bench", "nonexistent"}},
		{name: "unknown_instructions_subcmd", args: []string{"instructions", "nonexistent"}},
		{name: "unknown_learnings_subcmd", args: []string{"learnings", "nonexistent"}},
		{name: "unknown_resources_subcmd", args: []string{"resources", "nonexistent"}},
		{name: "unknown_skills_subcmd", args: []string{"skills", "nonexistent"}},
		{name: "unknown_review_subcmd", args: []string{"review", "nonexistent"}},
		{name: "unknown_tutorial_subcmd", args: []string{"tutorial", "nonexistent"}},
		{name: "unknown_project_subcmd", args: []string{"project", "nonexistent"}},
		{name: "unknown_help_topic", args: []string{"help", "nonexistent"}},
		{name: "unknown_nested_help_topic", args: []string{"help", "learnings", "nonexistent"}},
		{name: "extra_leaf_help_topic", args: []string{"help", "show", "extra"}},
		{name: "unknown_help_all_topic", args: []string{"help", "--all", "nonexistent"}},
		{name: "unknown_flag", args: []string{"search", "--does-not-exist", "query"}},
		{name: "unknown_project_merge_flag", args: []string{"project", "merge", "--does-not-exist", "a", "b"}},
		{name: "instructions_pull_empty_arg", args: []string{"instructions", "pull", ""}},
		{name: "instructions_push_file_and_arg", args: []string{"instructions", "push", "--file", "a.md", "b.md"}},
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
