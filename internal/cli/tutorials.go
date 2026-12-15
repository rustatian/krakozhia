package cli

import (
	"cmp"
	"context"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const maxTutorialPushCommits = 50

func runTutorial(args []string, stdout io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: krakozhia tutorial <push|list|watch|delete|worker> [options]")
	}
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)

	switch args[0] {
	case "push":
		return runTutorialPush(client, cfg.SourceAgent, args[1:], stdout)
	case "list":
		return runTutorialList(client, args[1:], stdout)
	case "watch":
		return runTutorialWatch(client, args[1:], stdout)
	case "delete":
		return runTutorialDelete(client, args[1:], stdout)
	case "worker":
		return runTutorialWorker(client, args[1:], stdout)
	default:
		return fmt.Errorf("unknown tutorial subcommand %q", args[0])
	}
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

func runTutorialPush(client *Client, defaultAgent string, args []string, stdout io.Writer) error {
	fs := flag.NewFlagSet("tutorial push", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	tutorialID := fs.String("tutorial", "", "existing tutorial ID to upload steps into")
	repoDir := fs.String("repo", ".", "path to standalone tutorial git repository")
	project := fs.String("project", "", "project name override")
	title := fs.String("title", "", "tutorial title override")
	subtitle := fs.String("subtitle", "", "tutorial subtitle")
	language := fs.String("language", "", "primary language(s)")
	revRange := fs.String("range", "", "explicit commit range <base>..<head>")
	agent := fs.String("agent", defaultAgent, "source agent name")
	jsonOut := fs.Bool("json", false, "print response as JSON")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia tutorial push [--tutorial ID] [--repo DIR] [--project P] [--title T] [--subtitle S] [--language L] [--range A..B] [--agent A] [--json]")
	}

	ctx := context.Background()
	snap, err := collectTutorialCommitsSnapshot(ctx, &tutorialPushOptions{
		RepoDir:  *repoDir,
		Project:  *project,
		Title:    *title,
		Subtitle: *subtitle,
		Language: *language,
		Range:    *revRange,
	})
	if err != nil {
		return err
	}

	targetID := strings.TrimSpace(*tutorialID)
	if targetID == "" {
		created, err := client.CreateTutorial(ctx, &store.CreateTutorialInput{
			Project:     snap.Project,
			Title:       snap.Title,
			Subtitle:    strings.TrimSpace(*subtitle),
			Language:    strings.TrimSpace(*language),
			SourceAgent: cmp.Or(strings.TrimSpace(*agent), "cli"),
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

	if *jsonOut {
		return encodeIndentedJSON(stdout, res)
	}
	return printTutorialPushSummary(stdout, &res)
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

func runTutorialList(client *Client, args []string, stdout io.Writer) error {
	fs := flag.NewFlagSet("tutorial list", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	project := fs.String("project", "", "filter to project")
	status := fs.String("status", "", "filter by status (requested, generating, ready, failed, cancelled, all)")
	limit := fs.Int("k", 50, "maximum entries")
	jsonOut := fs.Bool("json", false, "print response as JSON")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia tutorial list [--project P] [--status S] [-k N] [--json]")
	}

	rows, err := client.ListTutorials(context.Background(), *project, *status, *limit)
	if err != nil {
		return err
	}
	if *jsonOut {
		return encodeIndentedJSON(stdout, rows)
	}
	if len(rows) == 0 {
		_, err = fmt.Fprintln(stdout, "No tutorials.")
		return err
	}
	for i := range rows {
		row := &rows[i]
		tutURL := cmp.Or(row.URL, client.baseURL+"/tutorials/"+row.ID)
		if _, err := fmt.Fprintf(stdout, "%s  [%s %s steps=%d/%d open=%d]  %s  %s\n",
			row.ID, row.Project, row.Status, row.CompletedStepCount, row.StepCount, row.OpenCommentCount, row.Title, tutURL); err != nil {
			return err
		}
	}
	return nil
}

func runTutorialWatch(client *Client, args []string, stdout io.Writer) error {
	fs := flag.NewFlagSet("tutorial watch", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	afterComment := fs.Int64("after-comment", 0, "only return comments created after this comment ID")
	timeout := fs.Duration("timeout", 30*time.Minute, "maximum wait duration before emitting timeout JSON")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 1 || strings.TrimSpace(fs.Arg(0)) == "" {
		return errors.New("usage: krakozhia tutorial watch [--after-comment ID] [--timeout DURATION] <id>")
	}
	if *afterComment < 0 {
		return errors.New("--after-comment must be non-negative")
	}
	if *timeout < 0 {
		return errors.New("--timeout must be non-negative")
	}
	tutorialID := strings.TrimSpace(fs.Arg(0))

	sigCtx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	ctx := sigCtx
	var cancel context.CancelFunc
	if *timeout > 0 {
		ctx, cancel = context.WithTimeout(sigCtx, *timeout)
		defer cancel()
	}

	ev, err := client.WatchTutorial(ctx, tutorialID, *afterComment)
	if err != nil {
		if errors.Is(err, context.DeadlineExceeded) && sigCtx.Err() == nil {
			ev = server.TutorialEvent{
				Event:        "timeout",
				TutorialID:   tutorialID,
				AfterComment: *afterComment,
			}
		} else {
			return err
		}
	}
	return encodeIndentedJSON(stdout, ev)
}

func runTutorialDelete(client *Client, args []string, stdout io.Writer) error {
	if len(args) != 1 || strings.TrimSpace(args[0]) == "" {
		return errors.New("usage: krakozhia tutorial delete <id>")
	}
	id := strings.TrimSpace(args[0])
	if err := client.DeleteTutorial(context.Background(), id); err != nil {
		return err
	}
	_, err := fmt.Fprintf(stdout, "deleted tutorial %s\n", id)
	return err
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
