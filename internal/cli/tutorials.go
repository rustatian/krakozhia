package cli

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
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const maxTutorialPushCommits = 50

func newTutorialCmd(env *cliEnv) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "tutorial",
		GroupID: groupReviews,
		Short:   "Publish, list, watch, delete, and process interactive tutorials",
		Long: `Manage Learn the PR interactive step-by-step tutorials in Krakozhia.

Tutorial Workflow:
1. Build a standalone git repository where each commit is one compiling, tested tutorial step (at most 50 commits).
2. Run "krakozhia tutorial push" to secret-scan and upload commit steps, then annotate and publish with MCP "save_tutorial_notes".
3. Run "krakozhia tutorial worker" on a workstation to claim requested tutorials over SSE, materialize read-only PR context, generate steps, and answer learner Q&A threads.`,
		Example: `  krakozhia tutorial push --repo ./mini-tutorial --project krakozhia --title "Build a Watcher"
  krakozhia tutorial list --project krakozhia
  krakozhia tutorial watch --timeout 0 tut_123
  krakozhia tutorial worker --agent-cmd agy --repo-map krakozhia=/abs/path/to/krakozhia`,
		RunE: runCommandGroup,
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

type tutorialPushOptions struct {
	RepoDir  string
	Project  string
	Title    string
	Subtitle string
	Language string
	Range    string
}

type tutorialCommitSnapshot struct {
	Project string
	Title   string
	Steps   []store.TutorialStepUploadInput
}

func newTutorialPushCmd(env *cliEnv) *cobra.Command {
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
		Args: noArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			client, cfg, err := env.loadClient()
			if err != nil {
				return err
			}
			sourceAgent := agent
			if !c.Flags().Changed("agent") {
				sourceAgent = cfg.SourceAgent
			}

			ctx := context.Background()
			snap, err := collectTutorialCommitsSnapshot(ctx, &tutorialPushOptions{
				RepoDir:  repoDir,
				Project:  project,
				Title:    title,
				Subtitle: subtitle,
				Language: language,
				Range:    revRange,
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
				return encodeIndentedJSON(env.stdout, res)
			}
			return printTutorialPushSummary(env.stdout, &res)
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

func printTutorialPushSummary(stdout io.Writer, res *server.PushTutorialStepsResponse) error {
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

func newTutorialListCmd(env *cliEnv) *cobra.Command {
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
		Args:    noArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			rows, err := client.ListTutorials(context.Background(), project, status, limit)
			if err != nil {
				return err
			}
			if jsonOut {
				return encodeIndentedJSON(env.stdout, rows)
			}
			if len(rows) == 0 {
				_, err = fmt.Fprintln(env.stdout, "No tutorials.")
				return err
			}
			for i := range rows {
				row := &rows[i]
				tutURL := cmp.Or(row.URL, client.baseURL+"/tutorials/"+row.ID)
				if _, err := fmt.Fprintf(env.stdout, "%s  [%s %s steps=%d/%d open=%d]  %s  %s\n",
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

func newTutorialWatchCmd(env *cliEnv) *cobra.Command {
	var (
		afterComment int64
		timeout      time.Duration
	)
	cmd := &cobra.Command{
		Use:   "watch <id>",
		Short: "Wait for the next learner comment or status event on a tutorial",
		Long: `Connect to the tutorial SSE stream, wait for the next learner comment or status update, print one JSON event, and exit 0.
Pass --timeout 0 to wait indefinitely.`,
		Example: `  krakozhia tutorial watch --timeout 0 tut_123
  krakozhia tutorial watch --after-comment 15 --timeout 10m tut_123`,
		Args: exactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			if afterComment < 0 {
				return errors.New("--after-comment must be non-negative")
			}
			if timeout < 0 {
				return errors.New("--timeout must be non-negative")
			}
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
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
				if errors.Is(err, context.DeadlineExceeded) && sigCtx.Err() == nil {
					ev = server.TutorialEvent{
						Event:        "timeout",
						TutorialID:   tutorialID,
						AfterComment: afterComment,
					}
				} else {
					return err
				}
			}
			return encodeIndentedJSON(env.stdout, ev)
		},
	}
	cmd.Flags().Int64Var(&afterComment, "after-comment", 0, "Only return comments created after this comment ID")
	cmd.Flags().DurationVar(&timeout, "timeout", 30*time.Minute, "Maximum wait duration before emitting timeout JSON (0 waits without timeout)")
	return cmd
}

func newTutorialDeleteCmd(env *cliEnv) *cobra.Command {
	return &cobra.Command{
		Use:     "delete <id>",
		Short:   "Permanently delete a tutorial",
		Long:    "Delete a tutorial, its commit steps, notes, and comments from the server.",
		Example: "  krakozhia tutorial delete tut_123",
		Args:    exactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			id := strings.TrimSpace(args[0])
			if err := client.DeleteTutorial(context.Background(), id); err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.stdout, "deleted tutorial %s\n", id)
			return err
		},
	}
}

func collectTutorialCommitsSnapshot(ctx context.Context, opts *tutorialPushOptions) (*tutorialCommitSnapshot, error) {
	if opts == nil {
		opts = &tutorialPushOptions{}
	}
	workDir := cmp.Or(strings.TrimSpace(opts.RepoDir), ".")
	absWork, err := filepath.Abs(workDir)
	if err != nil {
		return nil, fmt.Errorf("resolve repo path: %w", err)
	}
	repoRoot, err := runGitTrimmed(ctx, absWork, "rev-parse", "--show-toplevel")
	if err != nil {
		return nil, fmt.Errorf("locate tutorial git repository: %w", err)
	}

	project := strings.TrimSpace(opts.Project)
	if project == "" {
		homeDir, _ := os.UserHomeDir()
		project, _ = chats.ResolveWorkspace(repoRoot, homeDir)
	}

	revRange := strings.TrimSpace(opts.Range)
	var baseParent string
	revListSpec := "HEAD"
	if revRange != "" {
		left, right, ok := strings.Cut(revRange, "..")
		left = strings.TrimSpace(left)
		right = strings.TrimSpace(right)
		if !ok || left == "" || right == "" || strings.HasPrefix(right, ".") {
			return nil, fmt.Errorf("invalid --range %q: expected <base>..<head>", revRange)
		}
		baseSHA, err := runGitTrimmed(ctx, repoRoot, "rev-parse", "--verify", left)
		if err != nil {
			return nil, fmt.Errorf("resolve range base %q: %w", left, err)
		}
		baseParent = baseSHA
		revListSpec = revRange
	} else {
		emptyTree, err := runGitTrimmed(ctx, repoRoot, "hash-object", "-t", "tree", os.DevNull)
		if err != nil {
			return nil, fmt.Errorf("compute git empty tree hash: %w", err)
		}
		baseParent = emptyTree
	}

	revOut, err := runGitTrimmed(ctx, repoRoot, "rev-list", "--reverse", revListSpec)
	if err != nil {
		return nil, fmt.Errorf("list commits: %w", err)
	}
	var commits []string
	for line := range strings.SplitSeq(revOut, "\n") {
		if sha := strings.TrimSpace(line); sha != "" {
			commits = append(commits, sha)
		}
	}
	if len(commits) == 0 {
		return nil, errors.New("no commits found in tutorial repository")
	}
	if len(commits) > maxTutorialPushCommits {
		return nil, fmt.Errorf("tutorial repository has %d commits, exceeding limit of %d", len(commits), maxTutorialPushCommits)
	}

	steps := make([]store.TutorialStepUploadInput, 0, len(commits))
	prevRef := baseParent
	for i, sha := range commits {
		subject, err := runGitTrimmed(ctx, repoRoot, "log", "-1", "--format=%s", sha)
		if err != nil {
			subject = fmt.Sprintf("Step %d", i)
		}
		files, err := collectCommitDiffFiles(ctx, repoRoot, prevRef, sha)
		if err != nil {
			return nil, fmt.Errorf("step %d (%s): %w", i, sha, err)
		}
		steps = append(steps, store.TutorialStepUploadInput{
			StepIndex: i,
			Title:     cmp.Or(subject, fmt.Sprintf("Step %d", i)),
			CommitSHA: sha,
			Files:     files,
		})
		prevRef = sha
	}

	if err := checkTutorialSnapshotSecrets(steps); err != nil {
		return nil, err
	}

	title := strings.TrimSpace(opts.Title)
	if title == "" {
		title = filepath.Base(repoRoot)
	}

	return &tutorialCommitSnapshot{
		Project: project,
		Title:   title,
		Steps:   steps,
	}, nil
}

func collectCommitDiffFiles(ctx context.Context, repoRoot, fromRef, toRef string) ([]store.TutorialStepFileInput, error) {
	diffBase := []string{"-c", "core.quotePath=false", "diff", "--no-ext-diff", "--no-renames", "-z"}
	rawDiff, err := runGitBytes(ctx, repoRoot, append(diffBase, "--raw", "--no-abbrev", fromRef, toRef)...)
	if err != nil {
		return nil, fmt.Errorf("git diff --raw: %w", err)
	}
	numstatRaw, err := runGitBytes(ctx, repoRoot, append(diffBase, "--numstat", fromRef, toRef)...)
	if err != nil {
		return nil, fmt.Errorf("git diff --numstat: %w", err)
	}

	entries, err := parseGitRaw(rawDiff)
	if err != nil {
		return nil, err
	}
	numstats := parseGitNumstat(numstatRaw)

	files := make([]store.TutorialStepFileInput, 0, len(entries))
	for _, entry := range entries {
		if store.IsReviewLockfile(entry.Path) {
			continue
		}
		stat := numstats[entry.Path]
		if stat.Binary {
			continue
		}

		var beforeBytes, afterBytes []byte
		if entry.ChangeType != store.FileChangeAdded {
			beforeBytes, err = runGitBytes(ctx, repoRoot, "show", fromRef+":"+entry.Path)
			if err != nil {
				return nil, fmt.Errorf("read %s at %s: %w", entry.Path, fromRef, err)
			}
		}
		if entry.ChangeType != store.FileChangeDeleted {
			afterBytes, err = runGitBytes(ctx, repoRoot, "show", toRef+":"+entry.Path)
			if err != nil {
				return nil, fmt.Errorf("read %s at %s: %w", entry.Path, toRef, err)
			}
		}
		if store.IsBinaryReviewData(beforeBytes) || store.IsBinaryReviewData(afterBytes) {
			continue
		}
		if len(beforeBytes) > store.MaxReviewFileBytes || len(afterBytes) > store.MaxReviewFileBytes {
			continue
		}

		diffRaw, err := runGitBytes(ctx, repoRoot,
			"-c", "core.quotePath=false",
			"-c", "diff.mnemonicPrefix=false",
			"-c", "diff.noprefix=false",
			"diff", "--no-ext-diff", "--no-renames", "--histogram", "--no-color",
			fromRef, toRef, "--", entry.Path)
		if err != nil {
			return nil, fmt.Errorf("git diff for %s: %w", entry.Path, err)
		}
		if store.IsBinaryReviewData(diffRaw) {
			continue
		}

		files = append(files, store.TutorialStepFileInput{
			Path:          entry.Path,
			ChangeType:    entry.ChangeType,
			Language:      store.InferReviewLanguage(entry.Path),
			AddedLines:    stat.Added,
			DeletedLines:  stat.Deleted,
			BeforeContent: string(beforeBytes),
			AfterContent:  string(afterBytes),
			UnifiedDiff:   string(diffRaw),
		})
	}
	return files, nil
}

func checkTutorialSnapshotSecrets(steps []store.TutorialStepUploadInput) error {
	var all []secrets.Finding
	for _, st := range steps {
		for _, f := range st.Files {
			for _, part := range []struct {
				side string
				text string
			}{
				{side: "after", text: f.AfterContent},
				{side: "before", text: f.BeforeContent},
				{side: "diff", text: f.UnifiedDiff},
			} {
				for _, hit := range secrets.Scan(part.text) {
					hit.Rule = fmt.Sprintf("step %d %s (%s):%s", st.StepIndex, f.Path, part.side, hit.Rule)
					all = append(all, hit)
				}
			}
		}
	}
	if len(all) > 0 {
		return &secrets.FindingsError{Findings: all}
	}
	return nil
}

func encodeIndentedJSON(w io.Writer, v any) error {
	raw, err := json.Marshal(v, jsontext.WithIndent("  "))
	if err != nil {
		return err
	}
	_, err = fmt.Fprintf(w, "%s\n", raw)
	return err
}
