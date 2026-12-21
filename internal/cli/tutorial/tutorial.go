// Package tutorial implements interactive tutorial CLI commands.
package tutorial

import (
	"cmp"
	"context"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"os/signal"
	"strings"
	"syscall"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/gitdiff"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/tutorialworker"
)

// NewCmd builds the "tutorial" CLI command group.
func NewCmd(env *clibase.Env) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "tutorial",
		GroupID: clibase.GroupReviews,
		Short:   "Publish, list, watch, delete, and process interactive tutorials",
		Long: `Manage Learn the PR interactive step-by-step tutorials in Krakozhia.

Tutorial Workflow:
1. Build a standalone git repository where each commit is one compiling, tested tutorial step (at most 50 commits).
2. Run "krakozhia tutorial push" to secret-scan and upload commit steps, then annotate and publish with MCP "save_tutorial_notes".
3. Run "krakozhia tutorial worker" on a workstation to claim requested tutorials over the gRPC event stream, materialize read-only PR context, generate steps, and answer learner Q&A threads.`,
		Example: `  krakozhia tutorial push --repo ./mini-tutorial --project krakozhia --title "Build a Watcher"
  krakozhia tutorial list --project krakozhia
  krakozhia tutorial watch --timeout 0 tut_123
  krakozhia tutorial worker --agent-cmd agy --repo-map krakozhia=/abs/path/to/krakozhia`,
		RunE: clibase.RunCommandGroup,
	}

	cmd.AddCommand(
		newTutorialPushCmd(env),
		newTutorialListCmd(env),
		newTutorialWatchCmd(env),
		newTutorialDeleteCmd(env),
		newTutorialWorkerCmd(env),
	)
	return cmd
}

func newTutorialPushCmd(env *clibase.Env) *cobra.Command {
	var (
		tutorialID string
		repoDir    string
		project    string
		title      string
		subtitle   string
		language   string
		revRange   string
		agent      string
		jsonOut    bool
	)
	cmd := &cobra.Command{
		Use:   "push",
		Short: "Upload git commits from a tutorial repository as ordered steps",
		Long: `Scan each commit in a standalone tutorial git repository for secrets (up to 50 commits) and upload them as tutorial steps.
When --tutorial is omitted, creates a new manual tutorial first; when --tutorial is provided, uploads steps into that existing tutorial (passing KRAKOZHIA_TUTORIAL_CLAIM_TOKEN if set).`,
		Example: `  krakozhia tutorial push --repo ./tutorial-repo --project rapira --title "Build a Parser" --language rust
  krakozhia tutorial push --tutorial tut_123 --repo ./tutorial-repo --json`,
		Args: clibase.NoArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			client, cfg, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			sourceAgent := agent
			if !c.Flags().Changed("agent") {
				sourceAgent = cfg.SourceAgent
			}

			ctx := context.Background()
			snap, err := gitdiff.CollectTutorialSnapshot(ctx, &gitdiff.TutorialOptions{
				RepoDir: repoDir,
				Project: project,
				Title:   title,
				Range:   revRange,
			})
			if err != nil {
				return err
			}

			targetID := strings.TrimSpace(tutorialID)
			if targetID == "" {
				created, err := client.CreateTutorial(ctx, &store.CreateTutorialInput{
					Project:     snap.Project,
					Title:       snap.Title,
					Subtitle:    strings.TrimSpace(subtitle),
					Language:    strings.TrimSpace(language),
					SourceAgent: cmp.Or(strings.TrimSpace(sourceAgent), "cli"),
					Manual:      true,
				})
				if err != nil {
					return err
				}
				targetID = created.ID
			}

			res, err := client.PushTutorialSteps(ctx, targetID, os.Getenv("KRAKOZHIA_TUTORIAL_CLAIM_TOKEN"), snap.Steps)
			if err != nil {
				return err
			}

			if jsonOut {
				return encodeIndentedJSON(env.Stdout, res)
			}
			return printTutorialPushSummary(env.Stdout, &res)
		},
	}
	cmd.Flags().StringVar(&tutorialID, "tutorial", "", "Existing tutorial ID to upload steps into")
	cmd.Flags().StringVar(&repoDir, "repo", ".", "Path to the standalone tutorial git repository")
	cmd.Flags().StringVar(&project, "project", "", "Project slug override (defaults to repository name)")
	cmd.Flags().StringVar(&title, "title", "", "Tutorial title override (defaults to repository directory name)")
	cmd.Flags().StringVar(&subtitle, "subtitle", "", "Optional tutorial subtitle")
	cmd.Flags().StringVar(&language, "language", "", "Primary language or comma-separated languages")
	cmd.Flags().StringVar(&revRange, "range", "", "Explicit commit range <base>..<head> (defaults to all commits from empty tree to HEAD)")
	cmd.Flags().StringVar(&agent, "agent", "", "Source agent name (defaults to source_agent in config, or \"cli\")")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Print the server response as indented JSON")
	return cmd
}

func printTutorialPushSummary(stdout io.Writer, res *api.PushTutorialStepsResponse) error {
	if _, err := fmt.Fprintf(stdout, "Tutorial URL: %s\nTutorial ID: %s\nSteps (%d):\n",
		res.URL, res.TutorialID, len(res.Steps)); err != nil {
		return err
	}
	for i := range res.Steps {
		st := &res.Steps[i]
		if _, err := fmt.Fprintf(stdout, "- Step %d: %s (%s)\n", st.StepIndex, st.Title, st.CommitSHA); err != nil {
			return err
		}
		for _, f := range st.Files {
			if _, err := fmt.Fprintf(stdout, "    %s (%s lines=%d +%d -%d)\n",
				f.Path, f.ChangeType, f.LineCount, f.AddedLines, f.DeletedLines); err != nil {
				return err
			}
		}
	}
	return nil
}

func newTutorialListCmd(env *clibase.Env) *cobra.Command {
	var (
		project string
		status  string
		limit   int
		jsonOut bool
	)
	cmd := &cobra.Command{
		Use:     "list",
		Short:   "List stored tutorials",
		Long:    "List tutorials with optional project, status, and JSON formatting flags.",
		Example: "  krakozhia tutorial list --project krakozhia --status ready -k 20",
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			rows, err := client.ListTutorials(context.Background(), project, status, limit)
			if err != nil {
				return err
			}
			if jsonOut {
				return encodeIndentedJSON(env.Stdout, rows)
			}
			if len(rows) == 0 {
				_, err = fmt.Fprintln(env.Stdout, "No tutorials.")
				return err
			}
			for i := range rows {
				row := &rows[i]
				tutURL := cmp.Or(row.URL, httpx.EntityURL("", "/tutorials/", row.ID))
				if _, err := fmt.Fprintf(env.Stdout, "%s  [%s %s steps=%d/%d open=%d]  %s  %s\n",
					row.ID, row.Project, row.Status, row.CompletedStepCount, row.StepCount, row.OpenCommentCount, row.Title, tutURL); err != nil {
					return err
				}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Filter to project slug")
	cmd.Flags().StringVar(&status, "status", "", "Filter by status: requested, generating, ready, failed, cancelled, or all")
	cmd.Flags().IntVarP(&limit, "limit", "k", 50, "Maximum number of tutorials to return")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Print the server response as indented JSON")
	return cmd
}

func newTutorialWatchCmd(env *clibase.Env) *cobra.Command {
	var (
		afterComment int64
		timeout      time.Duration
	)
	cmd := &cobra.Command{
		Use:   "watch <id>",
		Short: "Wait for the next learner comment or status event on a tutorial",
		Long: `Connect to the tutorial gRPC event stream, wait for the next learner comment or status update, print one JSON event, and exit 0.
Pass --timeout 0 to wait indefinitely.`,
		Example: `  krakozhia tutorial watch --timeout 0 tut_123
  krakozhia tutorial watch --after-comment 15 --timeout 10m tut_123`,
		Args: clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			if afterComment < 0 {
				return errors.New("--after-comment must be non-negative")
			}
			if timeout < 0 {
				return errors.New("--timeout must be non-negative")
			}
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			tutorialID := strings.TrimSpace(args[0])

			sigCtx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
			defer stop()

			ctx := sigCtx
			var cancel context.CancelFunc
			if timeout > 0 {
				ctx, cancel = context.WithTimeout(sigCtx, timeout)
				defer cancel()
			}

			ev, err := client.WatchTutorial(ctx, tutorialID, afterComment)
			if err != nil {
				if !errors.Is(err, context.DeadlineExceeded) || sigCtx.Err() != nil {
					return err
				}
				ev = api.TutorialEvent{
					Event:        "timeout",
					TutorialID:   tutorialID,
					AfterComment: afterComment,
				}
			}
			return encodeIndentedJSON(env.Stdout, ev)
		},
	}
	cmd.Flags().Int64Var(&afterComment, "after-comment", 0, "Only return comments created after this comment ID")
	cmd.Flags().DurationVar(&timeout, "timeout", 30*time.Minute, "Maximum wait duration before emitting timeout JSON (0 waits without timeout)")
	return cmd
}

func newTutorialDeleteCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "delete <id>",
		Short:   "Permanently delete a tutorial",
		Long:    "Delete a tutorial, its commit steps, notes, and comments from the server.",
		Example: "  krakozhia tutorial delete tut_123",
		Args:    clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			id := strings.TrimSpace(args[0])
			if err := client.DeleteTutorial(context.Background(), id); err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "deleted tutorial %s\n", id)
			return err
		},
	}
}

func newTutorialWorkerCmd(env *clibase.Env) *cobra.Command {
	var (
		workerID       string
		agentCmd       string
		workRoot       string
		heartbeat      time.Duration
		staleAfter     time.Duration
		jobTimeout     time.Duration
		afterComment   int64
		once           bool
		keepWorkspaces bool
		repoMaps       clibase.RepoMapFlag
		skillsDirs     []string
	)
	cmd := &cobra.Command{
		Use:   "worker",
		Short: "Run the local tutorial generation and learner Q&A worker",
		Long: `Connect to Krakozhia over the gRPC event stream, claim requested tutorials, materialize read-only PR context in a temporary workspace, run the local coding agent to generate commit steps and notes, and answer learner Q&A comment threads.
Pass --repo-map repeatedly to map project slugs to read-only local checkouts for extra source context.
Pass --once to drain pending tutorials and open learner comments and exit.`,
		Example: `  krakozhia tutorial worker --agent-cmd agy --repo-map krakozhia=/abs/path/to/krakozhia
  krakozhia tutorial worker --once --work-root /tmp/tutorial-work`,
		Args: clibase.NoArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			resolvedWorkerID := workerID
			if !c.Flags().Changed("worker-id") {
				resolvedWorkerID = tutorialworker.DefaultWorkerID()
			}
			cfg := tutorialworker.Config{
				WorkerID:       strings.TrimSpace(resolvedWorkerID),
				AgentCmd:       strings.TrimSpace(agentCmd),
				WorkRoot:       strings.TrimSpace(workRoot),
				RepoMap:        repoMaps,
				ExtraSkillDirs: skillsDirs,
				Heartbeat:      heartbeat,
				StaleAfter:     staleAfter,
				JobTimeout:     jobTimeout,
				AfterComment:   afterComment,
				Once:           once,
				KeepWorkspaces: keepWorkspaces,
				Stdout:         env.Stdout,
			}
			ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
			defer stop()

			return tutorialworker.Run(ctx, client, &cfg)
		},
	}
	cmd.Flags().StringVar(&workerID, "worker-id", "", "Unique worker identifier (defaults to <hostname>-<pid>)")
	cmd.Flags().StringVar(&agentCmd, "agent-cmd", tutorialworker.DefaultAgentCmd, "Local coding agent executable name or path")
	cmd.Flags().StringVar(&workRoot, "work-root", "", "Base directory for temporary tutorial workspaces")
	cmd.Flags().DurationVar(&heartbeat, "heartbeat", tutorialworker.DefaultHeartbeat, "Lease heartbeat interval while a tutorial is generating")
	cmd.Flags().DurationVar(&staleAfter, "stale-after", tutorialworker.DefaultStaleAfter, "Threshold before reclaiming a stale worker claim")
	cmd.Flags().DurationVar(&jobTimeout, "job-timeout", tutorialworker.DefaultJobTimeout, "Maximum runtime per coding agent invocation")
	cmd.Flags().Int64Var(&afterComment, "after-comment", 0, "Replay learner comments created after this comment ID")
	cmd.Flags().BoolVar(&once, "once", false, "Process pending tutorials and open comments, then exit")
	cmd.Flags().BoolVar(&keepWorkspaces, "keep-workspaces", false, "Retain job directories under --work-root after completion")
	cmd.Flags().Var(&repoMaps, "repo-map", "Repeatable read-only local checkout mapping in project=/abs/path format")
	cmd.Flags().StringArrayVar(&skillsDirs, "skills-dir", nil, "Repeatable extra local skill directory passed read-only to the agent")
	return cmd
}

func encodeIndentedJSON(w io.Writer, v any) error {
	raw, err := json.Marshal(v, jsontext.WithIndent("  "))
	if err != nil {
		return err
	}
	_, err = fmt.Fprintf(w, "%s\n", raw)
	return err
}
