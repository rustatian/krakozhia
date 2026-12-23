// Package cli wires the krakozhia root Cobra command tree.
package cli

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/cli/review"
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
	root.SetArgs(args)
	root.SetIn(stdin)
	root.SetOut(stdout)
	root.SetErr(stderr)
	return root.Execute()
}

func newRootCmd(env *clibase.Env) *cobra.Command {
	root := &cobra.Command{
		Use:   "krakozhia",
		Short: "Pre-push interactive code review and multi-agent audit CLI",
		Long: `krakozhia is the CLI and server for pre-push interactive code reviews with durable multi-agent Temporal audits and database-backed review skills.

Agent Quick Start:
- Run "krakozhia help --all" to print the full command, argument, flag, and environment variable reference in one output.
- Run "krakozhia help <command> [subcommand]" or "krakozhia <command> --help" for targeted details.
- Use the short repository name as the project identifier across all commands (for example krakozhia or rapira).
- Prefer the krakozhia MCP tools when connected; use this CLI when pushing git snapshots, managing review skills, running workers, or watching live gRPC event streams.

Client Configuration:
- Config file (optional): ~/.config/krakozhia/config.json (override with KRAKOZHIA_CONFIG).
  JSON keys: url (default http://127.0.0.1:8080), grpc_url (default grpc://127.0.0.1:9090), source_agent.
- Environment variables:
  KRAKOZHIA_CONFIG     Path to client config JSON file
  KRAKOZHIA_GRPC_URL   Optional gRPC target URL override (defaults to grpc_url or grpc://127.0.0.1:9090)
  KRAKOZHIA_STATE_DIR  Local state directory (default $XDG_STATE_HOME/krakozhia or ~/.local/state/krakozhia)`,
		Example: `  # Print the complete CLI reference for an agent session
  krakozhia help --all

  # Publish a pre-push code review and watch for audit milestones
  krakozhia review push
  krakozhia review watch --timeout 0 <review-id>

  # Sync database-backed review skills
  krakozhia skills sync`,
		SilenceErrors: true,
		SilenceUsage:  true,
	}
	root.CompletionOptions.HiddenDefaultCmd = true

	root.AddGroup(
		&cobra.Group{ID: clibase.GroupReviews, Title: "Code Review & Skills Commands:"},
		&cobra.Group{ID: clibase.GroupOps, Title: "Server Commands:"},
	)

	root.AddCommand(
		review.NewCmd(env),
		review.NewSkillsCmd(env),
		newServeCmd(env),
		newHealthcheckCmd(),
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
Pass --all to print the complete reference for every command and nested subcommand in a single output.`,
		Example: `  krakozhia help
  krakozhia help review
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

func newHealthcheckCmd() *cobra.Command {
	var targetURL string
	cmd := &cobra.Command{
		Use:     "healthcheck",
		GroupID: clibase.GroupOps,
		Short:   "Check the HTTP health endpoint of the krakozhia server",
		Long:    "Send a GET request to --url (default http://127.0.0.1:8080/healthz) and exit 0 only on HTTP 200.",
		Args:    clibase.NoArgsUsage,
		RunE: func(cmd *cobra.Command, _ []string) error {
			raw := strings.TrimSpace(targetURL)
			u, err := url.Parse(raw)
			if err != nil {
				return fmt.Errorf("invalid --url %q: %w", raw, err)
			}
			scheme := strings.ToLower(u.Scheme)
			if (scheme != "http" && scheme != "https") || u.Hostname() == "" {
				return fmt.Errorf("invalid --url %q: http or https URL with host is required", raw)
			}
			ctx := cmd.Context()
			if ctx == nil {
				ctx = context.Background()
			}
			req, err := http.NewRequestWithContext(ctx, http.MethodGet, raw, http.NoBody)
			if err != nil {
				return fmt.Errorf("build healthcheck request: %w", err)
			}
			client := &http.Client{
				Timeout: 3 * time.Second,
				CheckRedirect: func(*http.Request, []*http.Request) error {
					return http.ErrUseLastResponse
				},
			}
			resp, err := client.Do(req)
			if err != nil {
				return fmt.Errorf("healthcheck %s: %w", raw, err)
			}
			defer func() { _ = resp.Body.Close() }()
			_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 4096))
			if resp.StatusCode != http.StatusOK {
				return fmt.Errorf("healthcheck %s returned status %d", raw, resp.StatusCode)
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&targetURL, "url", clibase.DefaultURL+"/healthz", "Health endpoint URL to probe")
	return cmd
}

func newServeCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "serve",
		GroupID: clibase.GroupOps,
		Short:   "Start the krakozhia gRPC server, MCP server, and optional Temporal workflow worker",
		Long: `Start the plaintext krakozhia gRPC server (127.0.0.1:9090), HTTP MCP/review-link/health/metrics server (127.0.0.1:8080), and optional Temporal review workflow worker.
Configure the server with environment variables:

Required environment variables:
  KRAKOZHIA_DB_DSN                      PostgreSQL connection string

Optional server environment variables:
  KRAKOZHIA_LISTEN                      HTTP listen address (default "127.0.0.1:8080")
  KRAKOZHIA_GRPC_LISTEN                 Plaintext gRPC listen address (default "127.0.0.1:9090")
  KRAKOZHIA_PUBLIC_URL                  Canonical base URL for review links (default "http://127.0.0.1:8080"; also accepts https or krakozhia:// URLs)

Optional Temporal review audit environment variables:
  KRAKOZHIA_TEMPORAL_ADDRESS            Temporal frontend host:port (for example "temporal:7233")
  KRAKOZHIA_TEMPORAL_NAMESPACE          Temporal namespace (default "default")
  KRAKOZHIA_TEMPORAL_TASK_QUEUE         Temporal workflow task queue (default "krakozhia-review-workflow")
  KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER    Run the review workflow Temporal worker in-process ("true" or "false", default "false"; requires KRAKOZHIA_TEMPORAL_ADDRESS)
  KRAKOZHIA_TEMPORAL_UI_URL             Optional Temporal Web UI base URL for deep links`,
		Example: `  KRAKOZHIA_DB_DSN="postgres://..." krakozhia serve`,
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			if env.ServeFn == nil {
				return errors.New("serve command is not configured in this context")
			}
			return env.ServeFn()
		},
	}
}
