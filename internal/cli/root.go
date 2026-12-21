// Package cli wires the krakozhia root Cobra command tree.
package cli

import (
	"errors"
	"fmt"
	"io"
	"strings"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/cli/hooks"
	"github.com/rustatian/krakozhia/internal/cli/kb"
	"github.com/rustatian/krakozhia/internal/cli/review"
	"github.com/rustatian/krakozhia/internal/cli/tutorial"
)

// Run dispatches a CLI command and returns errors to the caller so main exits with code 1, never 2.
func Run(args []string, stdin io.Reader, stdout, stderr io.Writer) error {
	return RunWithServe(args, stdin, stdout, stderr, nil)
}

// RunWithServe dispatches a CLI command with an optional runner for the "serve" subcommand.
func RunWithServe(args []string, stdin io.Reader, stdout, stderr io.Writer, serveFn func() error) error {
	env := &clibase.Env{
		Stdin:   stdin,
		Stdout:  stdout,
		Stderr:  stderr,
		ServeFn: serveFn,
	}
	root := newRootCmd(env)
	// Cobra falls back to os.Args[1:] when SetArgs receives nil, so normalize nil to an empty slice.
	if args == nil {
		args = []string{}
	}
	root.SetArgs(preprocessCLIArgs(args))
	root.SetIn(stdin)
	root.SetOut(stdout)
	root.SetErr(stderr)
	return root.Execute()
}

func newRootCmd(env *clibase.Env) *cobra.Command {
	root := &cobra.Command{
		Use:   "krakozhia",
		Short: "Self-hosted knowledge base, code review, and tutorial CLI for coding agents",
		Long: `krakozhia is the CLI and server for the self-hosted Krakozhia knowledge base.
Use it to search notes and documents, save versioned documents, manage durable learnings and curated resources, record benchmarks, publish interactive code reviews, and build or run tutorials.

Agent Quick Start:
- Run "krakozhia help --all" to print the full command, argument, flag, and environment variable reference in one output.
- Run "krakozhia help <command> [subcommand]" or "krakozhia <command> --help" for targeted details.
- Use the short repository name as the project identifier across all commands (for example krakozhia, infrastructure, rapira, or general).
- Prefer the krakozhia MCP tools when connected; use this CLI when MCP tools are unavailable or when pushing git snapshots and watching live gRPC event streams.
- All CLI errors return exit code 1 (never exit code 2), so Claude Code and Antigravity hooks stay non-blocking.

Client Configuration:
- Config file: ~/.config/krakozhia/config.json (override with KRAKOZHIA_CONFIG).
  JSON keys: url (default https://kb.lab.rustatian.me), grpc_url (optional, defaults to url), token, max_distance (0.42), min_text_score (0.75), min_rerank_score (0.0), max_pointers (3), source_agent.
- Environment variables:
  KRAKOZHIA_CONFIG             Path to client config JSON file
  KRAKOZHIA_GRPC_URL           Optional gRPC target URL override (defaults to grpc_url or url; supports https://, grpcs://, grpc://, h2c://, http://, host:port)
  KRAKOZHIA_API_TOKEN          Bearer token fallback when token is omitted or config file does not exist
  KRAKOZHIA_STATE_DIR          Local state and cache directory (default $XDG_STATE_HOME/krakozhia or ~/.local/state/krakozhia)
  KRAKOZHIA_PROJECTS_DIR       Claude Code projects root for sync and search formatting (default ~/.claude/projects)
  KRAKOZHIA_INSTRUCTIONS_FILE  Default file path for instructions push and pull (default ~/.gemini/AGENTS.md)
  KRAKOZHIA_TRACK_CHATS        Optional file path where learnings hook appends active chat or session IDs`,
		Example: `  # Print the complete CLI reference for an agent session
  krakozhia help --all

  # Search stored knowledge
  krakozhia search --project krakozhia --kind doc "review watcher"

  # List active learnings for a project and language
  krakozhia learnings list --project krakozhia --include-general --languages go --include-agnostic

  # Publish a pre-push code review and watch for human comments
  krakozhia review push
  krakozhia review watch --timeout 0 <review-id>`,
		SilenceErrors: true,
		SilenceUsage:  true,
	}
	root.CompletionOptions.HiddenDefaultCmd = true

	root.AddGroup(
		&cobra.Group{ID: clibase.GroupReading, Title: "Knowledge Reading Commands:"},
		&cobra.Group{ID: clibase.GroupWriting, Title: "Knowledge Writing & Curation Commands:"},
		&cobra.Group{ID: clibase.GroupReviews, Title: "Reviews & Tutorials Commands:"},
		&cobra.Group{ID: clibase.GroupOps, Title: "Sync, Hooks & Operations Commands:"},
	)

	root.AddCommand(
		// Knowledge reading
		kb.NewSearchCmd(env),
		kb.NewShowCmd(env),
		kb.NewListCmd(env),
		kb.NewRelatedCmd(env),
		// Knowledge writing and curation
		kb.NewSaveCmd(env),
		kb.NewInstructionsCmd(env),
		kb.NewLearningsCmd(env, hooks.NewLearningsHookCmd(env)),
		kb.NewResourcesCmd(env),
		review.NewSkillsCmd(env),
		kb.NewBenchCmd(env),
		// Reviews and tutorials
		review.NewCmd(env),
		tutorial.NewCmd(env),
		// Sync, hooks, and operations
		kb.NewSyncCmd(env),
		hooks.NewSyncChatsCmd(env),
		kb.NewSyncGitHubCmd(env),
		kb.NewProjectCmd(env),
		hooks.NewRecallCmd(env),
		hooks.NewEvalCmd(env),
		kb.NewAdminCmd(env),
		newServeCmd(env),
	)

	root.SetHelpCommand(newHelpCmd(root))
	return root
}

func newHelpCmd(root *cobra.Command) *cobra.Command {
	var showAll bool
	cmd := &cobra.Command{
		Use:   "help [command...]",
		Short: "Show help for krakozhia, a command, or all commands",
		Long: `Show detailed usage, positional arguments, flags, defaults, and examples for krakozhia or any command path.
Pass --all to print the complete reference for every command and nested subcommand in a single output.
Pass --all with a command name (for example "krakozhia help --all learnings") to print full help for that command subtree.`,
		Example: `  krakozhia help
  krakozhia help learnings
  krakozhia help learnings save
  krakozhia help --all
  krakozhia help --all review`,
		RunE: func(_ *cobra.Command, args []string) error {
			target := root
			if len(args) > 0 {
				found, remaining, err := root.Find(args)
				if err != nil || len(remaining) > 0 {
					return fmt.Errorf("unknown help topic %q", strings.Join(args, " "))
				}
				target = found
			}
			target.InitDefaultHelpFlag()
			if !showAll {
				return target.Help()
			}
			return writeRecursiveHelp(target, false)
		},
	}
	cmd.Flags().BoolVar(&showAll, "all", false, "Print full help for the target command and every nested subcommand")
	return cmd
}

func writeRecursiveHelp(cmd *cobra.Command, withHeader bool) error {
	if withHeader {
		if _, err := fmt.Fprintf(cmd.OutOrStdout(), "\n================================================================================\nCOMMAND: %s\n================================================================================\n", cmd.CommandPath()); err != nil {
			return err
		}
	}
	cmd.InitDefaultHelpFlag()
	if err := cmd.Help(); err != nil {
		return err
	}
	for _, sub := range orderedAvailableChildren(cmd) {
		if err := writeRecursiveHelp(sub, true); err != nil {
			return err
		}
	}
	return nil
}

func orderedAvailableChildren(parent *cobra.Command) []*cobra.Command {
	children := parent.Commands()
	groups := parent.Groups()
	if len(groups) == 0 {
		out := make([]*cobra.Command, 0, len(children))
		for _, sub := range children {
			if sub.IsAvailableCommand() {
				out = append(out, sub)
			}
		}
		return out
	}

	out := make([]*cobra.Command, 0, len(children))
	seen := make(map[*cobra.Command]bool, len(children))
	for _, g := range groups {
		for _, sub := range children {
			if sub.GroupID == g.ID && sub.IsAvailableCommand() {
				out = append(out, sub)
				seen[sub] = true
			}
		}
	}
	for _, sub := range children {
		if !seen[sub] && sub.IsAvailableCommand() {
			out = append(out, sub)
		}
	}
	return out
}

func newServeCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "serve",
		GroupID: clibase.GroupOps,
		Short:   "Start the krakozhia gRPC server, MCP server, and enrichment workers",
		Long: `Start the krakozhia gRPC server (:9090), HTTP MCP/health/metrics server (:8080), background enrichment workers, and optional GitHub syncer.
Configure the server with environment variables:

Required environment variables:
  KRAKOZHIA_DB_DSN                      PostgreSQL connection string
  KRAKOZHIA_API_TOKEN                   Bearer token for /mcp and krakozhia.v1.* gRPC services

Optional server and Vertex AI inference environment variables:
  KRAKOZHIA_LISTEN                      HTTP listen address (default ":8080")
  KRAKOZHIA_GRPC_LISTEN                 gRPC listen address (default ":9090")
  KRAKOZHIA_GRPC_INTERNAL_LISTEN        Optional plaintext ClusterIP-only gRPC listen address (for example ":9091", Bearer auth)
  KRAKOZHIA_GRPC_TLS_CERT               Optional PEM TLS certificate file for :9090 gRPC (hot-reloaded on renewal)
  KRAKOZHIA_GRPC_TLS_KEY                Optional PEM TLS private key file for :9090 gRPC (hot-reloaded on renewal)
  KRAKOZHIA_PUBLIC_URL                  Canonical base URL for review and tutorial links (default "krakozhia://"; also accepts http or https URLs)
  KRAKOZHIA_VERTEX_PROJECT              GCP project ID for Vertex AI inference and Discovery Engine reranking (omit to run without inference)
  KRAKOZHIA_VERTEX_LOCATION             Vertex AI location (default "global")
  KRAKOZHIA_INFERENCE_TIMEOUT           Inference request timeout (default "60s")
  KRAKOZHIA_EMBED_MODEL                 Vertex AI embedding model name (default "gemini-embedding-2")
  KRAKOZHIA_CHAT_MODEL                  Vertex AI Gemini model name (default "gemini-helium")
  KRAKOZHIA_RERANK_MODEL                Discovery Engine ranking model name (default "semantic-ranker-default-004")
  GOOGLE_APPLICATION_CREDENTIALS        Path to GCP service account key JSON (or use standard ADC)
  KRAKOZHIA_ENRICH_WORKERS              Background enrichment worker count (default "1", 0 disables workers)

Optional GitHub sync environment variables:
  KRAKOZHIA_GITHUB_OWNERS               Comma-separated GitHub orgs or users to sync
  KRAKOZHIA_GITHUB_REPOS                Comma-separated owner/repo entries to sync
  KRAKOZHIA_GITHUB_TOKEN                Default GitHub read-only token
  KRAKOZHIA_GITHUB_TOKENS               Per-owner owner=token overrides
  KRAKOZHIA_GITHUB_SYNC_INTERVAL        Polling interval for GitHub sync (default "2h")
  KRAKOZHIA_GITHUB_CLOSED_LOOKBACK_DAYS Days of closed issues and PRs to ingest (default "90")

Optional Temporal review audit environment variables:
  KRAKOZHIA_TEMPORAL_ADDRESS            Temporal frontend host:port (for example "temporal-frontend.temporal.svc.cluster.local:7233")
  KRAKOZHIA_TEMPORAL_NAMESPACE          Temporal namespace (default "default")
  KRAKOZHIA_TEMPORAL_TASK_QUEUE         Temporal workflow task queue (default "krakozhia-review-workflow")
  KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER    Run the review workflow Temporal worker in-process ("true" or "false", default "false"; requires KRAKOZHIA_TEMPORAL_ADDRESS)
  KRAKOZHIA_TEMPORAL_UI_URL             Optional Temporal Web UI base URL for deep links`,
		Example: `  KRAKOZHIA_DB_DSN="postgres://..." KRAKOZHIA_API_TOKEN="secret" krakozhia serve`,
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			if env.ServeFn == nil {
				return errors.New("serve command is not configured in this context")
			}
			return env.ServeFn()
		},
	}
}

// preprocessCLIArgs inserts "--" before known leading-dash positional IDs so pflag does not parse them as flags.
func preprocessCLIArgs(args []string) []string {
	if len(args) < 2 {
		return args
	}
	switch args[0] {
	case "show", "related":
		out := make([]string, 0, len(args)+1)
		out = append(out, args[0])
		// Memory note IDs for directories like /home/user begin with '-' and include '/'.
		out = append(out, escapeLeadingDashArg(args[1:], func(a string) bool {
			return strings.HasPrefix(a, "-") && strings.Contains(a, "/")
		})...)
		return out
	case "project":
		if len(args) < 3 {
			return args
		}
		switch args[1] {
		case "merge", "alias", "unalias":
			out := make([]string, 0, len(args)+1)
			out = append(out, args[0], args[1])
			// Preserve legacy single-dash Claude folder slugs like -home-user-repo while letting -h and --flags parse normally.
			out = append(out, escapeLeadingDashArg(args[2:], func(a string) bool {
				return strings.HasPrefix(a, "-") && !strings.HasPrefix(a, "--") && a != "-h"
			})...)
			return out
		default:
			return args
		}
	default:
		return args
	}
}

func escapeLeadingDashArg(args []string, match func(string) bool) []string {
	out := make([]string, 0, len(args)+1)
	for i := range args {
		a := args[i]
		if a == "--" {
			out = append(out, args[i:]...)
			break
		}
		if match(a) {
			out = append(out, "--")
			out = append(out, args[i:]...)
			break
		}
		out = append(out, a)
	}
	return out
}
