// Package review implements interactive code review CLI commands.
package review

import (
	"cmp"
	"context"
	"encoding/json"
	jsonv2 "encoding/json/v2"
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
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/reviewworker"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

// NewCmd builds the "review" CLI command group.
func NewCmd(env *clibase.Env) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "review",
		GroupID: clibase.GroupReviews,
		Short:   "Publish, list, watch, and delete interactive code reviews",
		Long: `Manage interactive pre-push code reviews in Krakozhia.

Standard Pre-Push Review Workflow:
1. Run "krakozhia review push" on your feature branch to upload diffs and full-file snapshots as a draft revision.
2. Call MCP "save_review_notes" to attach summary_md, tests, reading_order, and optional architecture diagram. Promoting Revision 1 starts the multi-agent Temporal audit when configured.
3. Start "krakozhia review watch --timeout 0 <id>" in the background to receive live human questions, AI triage wakeups (agent_review.ready_for_triage), approved fix lists (findings.fix_approved), and status changes over the gRPC stream.
4. Triage AI findings with MCP "get_review_findings", "challenge_review_finding", and "triage_review_findings". When fixes are approved or code changes are needed, push revision N+1 with "krakozhia review push --review <id>", update review notes with step_summary_md, call "mark_findings_fixed", and reply via MCP "reply_review_comment".`,
		Example: `  krakozhia review push
  krakozhia review push --review rev_123
  krakozhia review watch --timeout 0 rev_123
  krakozhia review list --project krakozhia --status open`,
		RunE: clibase.RunCommandGroup,
	}

	cmd.AddCommand(
		newReviewPushCmd(env),
		newReviewListCmd(env),
		newReviewWatchCmd(env),
		newReviewAuditCmd(env),
		newReviewWorkerCmd(env),
		newReviewDeleteCmd(env),
	)
	return cmd
}

func newReviewPushCmd(env *clibase.Env) *cobra.Command {
	var (
		reviewID      string
		project       string
		base          string
		revRange      string
		workingTree   bool
		title         string
		designDocPath string
		contextRaw    string
		agent         string
		jsonOut       bool
	)
	cmd := &cobra.Command{
		Use:   "push",
		Short: "Upload a git diff and full-file snapshot as a review revision",
		Long: `Scan the current git repository for secrets, collect diffs and full file snapshots, and upload them as a new draft review or as revision N+1 of an existing review (--review).
By default, compares the current branch commits against --base (origin/HEAD, main, or master).
Pass --working-tree to include staged, unstaged, and untracked changes against --base (cannot be combined with --range).
Pushing a new revision to an existing review resets any prior approved status to open.`,
		Example: `  krakozhia review push
  krakozhia review push --review rev_123
  krakozhia review push --working-tree --context "internal/cli/clibase/config.go,main.go" --json
  krakozhia review push --range HEAD~3..HEAD --title "feat(cli): migrate to cobra"`,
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

			var contextPaths []string
			if strings.TrimSpace(contextRaw) != "" {
				for item := range strings.SplitSeq(contextRaw, ",") {
					if trimmed := strings.TrimSpace(item); trimmed != "" {
						contextPaths = append(contextPaths, trimmed)
					}
				}
			}

			ctx := context.Background()
			snap, err := gitdiff.CollectReviewSnapshot(ctx, &gitdiff.ReviewOptions{
				Project:     project,
				Base:        base,
				Range:       revRange,
				WorkingTree: workingTree,
				Title:       title,
				Context:     contextPaths,
			})
			if err != nil {
				return err
			}

			var designDocMD string
			if p := strings.TrimSpace(designDocPath); p != "" {
				rawDoc, readErr := os.ReadFile(p)
				if readErr != nil {
					return fmt.Errorf("read --design-doc %s: %w", p, readErr)
				}
				designDocMD = strings.TrimSpace(string(rawDoc))
				if findings := secrets.Scan(designDocMD); len(findings) > 0 {
					return fmt.Errorf("secret detected in --design-doc %s (line %d: %s)", p, findings[0].Line, findings[0].Rule)
				}
			}

			var res api.CreateReviewResponse
			existingID := strings.TrimSpace(reviewID)
			if existingID != "" {
				res, err = client.AddReviewRevision(ctx, existingID, &api.AddReviewRevisionRequest{
					RepoFullName:   snap.RepoFullName,
					Title:          strings.TrimSpace(title),
					BaseSHA:        snap.BaseSHA,
					HeadSHA:        snap.HeadSHA,
					DesignDocMD:    designDocMD,
					SnapshotOrigin: snap.SnapshotOrigin,
					SourceAgent:    cmp.Or(strings.TrimSpace(sourceAgent), "cli"),
					Files:          snap.Files,
				})
			} else {
				res, err = client.CreateReview(ctx, &api.CreateReviewRequest{
					Project:        snap.Project,
					RepoFullName:   snap.RepoFullName,
					Title:          snap.Title,
					Branch:         snap.Branch,
					BaseRef:        snap.BaseRef,
					BaseSHA:        snap.BaseSHA,
					HeadSHA:        snap.HeadSHA,
					DesignDocMD:    designDocMD,
					SnapshotOrigin: snap.SnapshotOrigin,
					SourceAgent:    cmp.Or(strings.TrimSpace(sourceAgent), "cli"),
					Files:          snap.Files,
				})
			}
			if err != nil {
				return err
			}

			if jsonOut {
				enc := json.NewEncoder(env.Stdout)
				enc.SetIndent("", "  ")
				return enc.Encode(res)
			}
			return printReviewPushSummary(env.Stdout, &res)
		},
	}
	cmd.Flags().StringVar(&reviewID, "review", "", "Existing review ID to upload revision N+1 into")
	cmd.Flags().StringVar(&project, "project", "", "Project slug override (defaults to canonical repository name)")
	cmd.Flags().StringVar(&base, "base", "", "Base branch or ref (defaults to origin/HEAD, main, or master)")
	cmd.Flags().StringVar(&revRange, "range", "", "Explicit git revision range <base>..<head> (cannot combine with --working-tree)")
	cmd.Flags().BoolVar(&workingTree, "working-tree", false, "Include staged, unstaged, and untracked changes against base")
	cmd.Flags().StringVar(&title, "title", "", "Review title override")
	cmd.Flags().StringVar(&designDocPath, "design-doc", "", "Optional local Markdown file to store inline and render in the Overview tab")
	cmd.Flags().StringVar(&contextRaw, "context", "", "Comma-separated unchanged repository-relative files to attach as context")
	cmd.Flags().StringVar(&agent, "agent", "", "Source agent name (defaults to source_agent in config, or \"cli\")")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Print the server response as indented JSON")
	return cmd
}

func printReviewPushSummary(stdout io.Writer, res *api.CreateReviewResponse) error {
	if _, err := fmt.Fprintf(stdout, "Review URL: %s\nReview ID: %s\nProject: %s\nRevision: %d\nStatus: %s\nFiles (%d):\n",
		res.URL, res.ReviewID, res.Project, res.Revision, res.Status, len(res.Files)); err != nil {
		return err
	}
	for i := range res.Files {
		f := &res.Files[i]
		hunkStrs := make([]string, 0, len(f.Hunks))
		for _, h := range f.Hunks {
			hunkStrs = append(hunkStrs, fmt.Sprintf("%s:%d-%d", h.Side, h.StartLine, h.EndLine))
		}
		extra := ""
		if f.OmittedReason != "" {
			extra = " omitted=" + f.OmittedReason
		} else if len(hunkStrs) > 0 {
			extra = " hunks=" + strings.Join(hunkStrs, ",")
		}
		if _, err := fmt.Fprintf(stdout, "- %s (%s +%d -%d%s)\n",
			f.Path, f.ChangeType, f.AddedLines, f.DeletedLines, extra); err != nil {
			return err
		}
	}
	return nil
}

func newReviewListCmd(env *clibase.Env) *cobra.Command {
	var (
		project string
		status  string
		limit   int
	)
	cmd := &cobra.Command{
		Use:     "list",
		Short:   "List stored code reviews",
		Long:    "List code reviews with optional project and status filters.",
		Example: "  krakozhia review list --project krakozhia --status open -k 20",
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			rows, err := client.ListReviews(context.Background(), project, status, limit)
			if err != nil {
				return err
			}
			if len(rows) == 0 {
				_, err = fmt.Fprintln(env.Stdout, "No reviews.")
				return err
			}
			for i := range rows {
				r := &rows[i]
				reviewURL := cmp.Or(r.URL, httpx.EntityURL("", "/reviews/", r.ID))
				if _, err := fmt.Fprintf(env.Stdout, "%s  [%s rev=%d %s]  %s  (+%d -%d open_comments=%d)  %s  %s\n",
					r.ID, r.Project, r.CurrentRevision, r.Status, r.Title, r.AddedLines, r.DeletedLines, r.OpenCommentCount, r.Branch, reviewURL); err != nil {
					return err
				}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Filter to project slug")
	cmd.Flags().StringVar(&status, "status", "", "Filter by status: draft, open, changes_requested, approved, archived, or all")
	cmd.Flags().IntVarP(&limit, "limit", "k", 50, "Maximum number of reviews to return")
	return cmd
}

func newReviewWatchCmd(env *clibase.Env) *cobra.Command {
	var (
		afterComment   int64
		timeout        time.Duration
		ignoreApproved bool
	)
	cmd := &cobra.Command{
		Use:   "watch <id>",
		Short: "Wait for the next human comment, AI audit milestone, or status event on a review",
		Long: `Connect to the review gRPC event stream, reconnect automatically on transient failures, print one JSON event when a human comments, an AI audit finishes Pass 1 (agent_review.ready_for_triage), a human approves fixes (findings.fix_approved), or the review status changes, and exit 0.
Pass --timeout 0 to wait indefinitely (recommended for background agent watchers).
After handling an event, restart watch with --after-comment <next_after_comment>.
Omit --ignore-approved after pushing a new revision; use --ignore-approved only when watching an already-approved revision for late comments.`,
		Example: `  krakozhia review watch --timeout 0 rev_123
  krakozhia review watch --after-comment 42 --timeout 0 rev_123
  krakozhia review watch --after-comment 42 --ignore-approved --timeout 0 rev_123`,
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
			reviewID := strings.TrimSpace(args[0])

			sigCtx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
			defer stop()

			ctx := sigCtx
			var cancel context.CancelFunc
			if timeout > 0 {
				ctx, cancel = context.WithTimeout(sigCtx, timeout)
				defer cancel()
			}

			ev, err := client.WatchReview(ctx, reviewID, afterComment, ignoreApproved)
			if err != nil {
				if !errors.Is(err, context.DeadlineExceeded) || sigCtx.Err() != nil {
					return err
				}
				ev = api.ReviewEvent{
					Event:        "timeout",
					ReviewID:     reviewID,
					AfterComment: afterComment,
				}
			}

			enc := json.NewEncoder(env.Stdout)
			enc.SetIndent("", "  ")
			return enc.Encode(ev)
		},
	}
	cmd.Flags().Int64Var(&afterComment, "after-comment", 0, "Only wake on human comments created after this comment ID")
	cmd.Flags().DurationVar(&timeout, "timeout", 30*time.Minute, "Maximum wait duration before emitting timeout JSON (0 waits without timeout)")
	cmd.Flags().BoolVar(&ignoreApproved, "ignore-approved", false, "Keep watching when the current revision is already approved; resets if a new revision is pushed")
	return cmd
}

func newReviewDeleteCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "delete <id>",
		Short:   "Permanently delete a code review",
		Long:    "Delete a code review, all of its revisions, notes, and comments from the server.",
		Example: "  krakozhia review delete rev_123",
		Args:    clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			id := strings.TrimSpace(args[0])
			if err := client.DeleteReview(context.Background(), id); err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "deleted review %s\n", id)
			return err
		},
	}
}

func newReviewWorkerCmd(env *clibase.Env) *cobra.Command {
	var (
		temporalAddr        string
		temporalNamespace   string
		workflowQueue       string
		workflowWorker      bool
		reviewerQueuePrefix string
		reviewersRaw        string
		agyCmd              string
		agyMode             string
		codexCmd            string
		agyConcurrency      int
		codexConcurrency    int
		workRoot            string
		repoMaps            clibase.RepoMapFlag
		skillsDirs          []string
	)

	cmd := &cobra.Command{
		Use:   "worker",
		Short: "Run the local Temporal worker for multi-agent code reviews",
		Long: `Connect to the Temporal cluster and poll per-reviewer activity task queues.
Runs subscription-backed CLI reviewers (agy and codex) in read-only mode against materialized review snapshots, optional --repo-map checkouts, or shallow GitHub base_sha overlays, streaming heartbeats and stage updates back to Krakozhia.
Review Graph workflow polling runs inside krakozhia serve (KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER=true), so --workflow-worker defaults to false on standalone workers.
Codex activities default to concurrency 1 to protect ~/.codex/auth.json refresh-token rotation.
Environment variables:
  KRAKOZHIA_WORKER_GITHUB_TOKEN   Optional read-only GitHub token for shallow base_sha overlays (scrubbed from CLI subprocesses)
  KRAKOZHIA_WORKER_GITHUB_TOKENS  Optional comma- or semicolon-separated owner=token overrides for base_sha overlays (scrubbed from CLI subprocesses)`,
		Example: `  krakozhia review worker --temporal-address 10.5.0.30:7233 --repo-map krakozhia=/abs/path/to/krakozhia
  krakozhia review worker --workflow-worker=false --reviewers agy
  KRAKOZHIA_TEMPORAL_ADDRESS=10.5.0.30:7233 krakozhia review worker --reviewers codex`,
		Args: clibase.NoArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			addr := strings.TrimSpace(temporalAddr)
			if !c.Flags().Changed("temporal-address") {
				addr = cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_TEMPORAL_ADDRESS")), reviewworker.DefaultTemporalAddr)
			}
			ns := strings.TrimSpace(temporalNamespace)
			if !c.Flags().Changed("temporal-namespace") {
				ns = cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_TEMPORAL_NAMESPACE")), "default")
			}
			wfQueue := strings.TrimSpace(workflowQueue)
			if !c.Flags().Changed("workflow-task-queue") {
				wfQueue = cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_TEMPORAL_TASK_QUEUE")), reviewwf.DefaultWorkflowTaskQueue)
			}
			var reviewers []string
			for item := range strings.SplitSeq(reviewersRaw, ",") {
				if trimmed := strings.TrimSpace(item); trimmed != "" {
					reviewers = append(reviewers, trimmed)
				}
			}
			if c.Flags().Changed("reviewers") && len(reviewers) == 0 {
				return errors.New("at least one reviewer is required in --reviewers")
			}

			cfg := &reviewworker.Config{
				TemporalAddress:       addr,
				TemporalNamespace:     ns,
				WorkflowTaskQueue:     wfQueue,
				ReviewerQueuePrefix:   strings.TrimSpace(reviewerQueuePrefix),
				DisableWorkflowWorker: !workflowWorker,
				Reviewers:             reviewers,
				AgyCmd:                strings.TrimSpace(agyCmd),
				AgyMode:               strings.TrimSpace(agyMode),
				CodexCmd:              strings.TrimSpace(codexCmd),
				AgyConcurrency:        agyConcurrency,
				CodexConcurrency:      codexConcurrency,
				WorkRoot:              strings.TrimSpace(workRoot),
				RepoMap:               repoMaps,
				SkillsDirs:            skillsDirs,
				GitHubToken:           strings.TrimSpace(os.Getenv("KRAKOZHIA_WORKER_GITHUB_TOKEN")),
				GitHubOwnerTokens:     parseOwnerTokens(os.Getenv("KRAKOZHIA_WORKER_GITHUB_TOKENS")),
				Stdout:                env.Stdout,
			}

			ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
			defer stop()
			return reviewworker.Run(ctx, client, cfg)
		},
	}

	cmd.Flags().StringVar(&temporalAddr, "temporal-address", reviewworker.DefaultTemporalAddr, "Temporal frontend host:port (or KRAKOZHIA_TEMPORAL_ADDRESS)")
	cmd.Flags().StringVar(&temporalNamespace, "temporal-namespace", "default", "Temporal namespace (or KRAKOZHIA_TEMPORAL_NAMESPACE)")
	cmd.Flags().StringVar(&workflowQueue, "workflow-task-queue", reviewwf.DefaultWorkflowTaskQueue, "Temporal workflow task queue")
	cmd.Flags().BoolVar(&workflowWorker, "workflow-worker", false, "Poll the Temporal workflow task queue (unsupported for standalone Review Graph workers; keep false and enable KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER=true on krakozhia serve)")
	cmd.Flags().StringVar(&reviewerQueuePrefix, "reviewer-queue-prefix", reviewwf.ReviewerTaskQueuePrefix, "Prefix for per-reviewer activity task queues")
	cmd.Flags().StringVar(&reviewersRaw, "reviewers", "agy,codex", "Comma-separated reviewers to poll on this workstation")
	cmd.Flags().StringVar(&agyCmd, "agy-cmd", "agy", "Path or executable name for the Antigravity CLI")
	cmd.Flags().StringVar(&agyMode, "agy-mode", reviewworker.DefaultAgyMode, "Permission mode passed to agy --mode (plan or auto)")
	cmd.Flags().StringVar(&codexCmd, "codex-cmd", "codex", "Path or executable name for the Codex CLI")
	cmd.Flags().IntVar(&agyConcurrency, "agy-concurrency", 1, "Maximum concurrent agy review activities on this host")
	cmd.Flags().IntVar(&codexConcurrency, "codex-concurrency", 1, "Maximum concurrent codex review activities on this host (keep 1 to protect OAuth token rotation)")
	cmd.Flags().StringVar(&workRoot, "work-root", "", "Optional base directory for temporary read-only audit workspaces")
	cmd.Flags().Var(&repoMaps, "repo-map", "Repeatable read-only local checkout mapping in project=/abs/path format")
	cmd.Flags().StringArrayVar(&skillsDirs, "skills-dir", nil, "Repeatable extra host skill directory to expose read-only alongside ~/.agents/skills and ~/.gemini/config/skills")
	return cmd
}

func newReviewAuditCmd(env *clibase.Env) *cobra.Command {
	var (
		mode         string
		revision     int
		baseRevision int
		reviewersRaw string
		jsonOut      bool
	)
	cmd := &cobra.Command{
		Use:   "audit <review-id>",
		Short: "Trigger a multi-agent review audit (full or delta)",
		Long: `Start a Temporal multi-agent review audit for a ready review revision.
Use --mode delta on Revision 2+ to resume prior reviewer sessions and verify only Rev N -> Rev N+1.`,
		Example: `  krakozhia review audit rev_123
  krakozhia review audit rev_123 --mode delta`,
		Args: clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			var reviewers []string
			for item := range strings.SplitSeq(reviewersRaw, ",") {
				if trimmed := strings.TrimSpace(item); trimmed != "" {
					reviewers = append(reviewers, trimmed)
				}
			}
			res, err := client.StartReviewAudit(context.Background(), strings.TrimSpace(args[0]), &api.StartReviewAuditRequest{
				Revision:     revision,
				Mode:         strings.TrimSpace(mode),
				BaseRevision: baseRevision,
				Reviewers:    reviewers,
			})
			if err != nil {
				return err
			}
			if jsonOut {
				raw, err := jsonv2.Marshal(res)
				if err != nil {
					return err
				}
				_, err = fmt.Fprintln(env.Stdout, string(raw))
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "Audit ID: %s\nReview ID: %s\nRevision: %d (%s)\nStatus: %s\nWorkflow ID: %s\n",
				res.Audit.ID, res.Audit.ReviewID, res.Audit.Revision, res.Audit.Mode, res.Audit.Status, res.Audit.WorkflowID)
			if err == nil && res.WorkflowURL != "" {
				_, err = fmt.Fprintf(env.Stdout, "Temporal UI: %s\n", res.WorkflowURL)
			}
			return err
		},
	}
	cmd.Flags().StringVar(&mode, "mode", store.AuditModeFull, "Audit mode: full or delta")
	cmd.Flags().IntVar(&revision, "revision", 0, "Target revision (0 uses latest ready revision)")
	cmd.Flags().IntVar(&baseRevision, "base-revision", 0, "Base revision for delta mode (0 uses revision-1)")
	cmd.Flags().StringVar(&reviewersRaw, "reviewers", "", "Optional comma-separated reviewer list override")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Print JSON response")
	return cmd
}

func parseOwnerTokens(raw string) map[string]string {
	out := map[string]string{}
	replacer := strings.NewReplacer(";", ",")
	for part := range strings.SplitSeq(replacer.Replace(raw), ",") {
		owner, tok, ok := strings.Cut(strings.TrimSpace(part), "=")
		if !ok {
			continue
		}
		owner = strings.ToLower(strings.TrimSpace(owner))
		tok = strings.TrimSpace(tok)
		if owner != "" && tok != "" {
			out[owner] = tok
		}
	}
	return out
}
