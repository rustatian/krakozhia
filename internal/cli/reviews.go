package cli

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"strings"
	"syscall"
	"time"

	"github.com/rustatian/krakozhia/internal/server"
)

func runReview(args []string, stdout io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: krakozhia review <push|list|watch|delete> [options]")
	}
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)

	switch args[0] {
	case "push":
		return runReviewPush(client, cfg.SourceAgent, args[1:], stdout)
	case "list":
		return runReviewList(client, args[1:], stdout)
	case "watch":
		return runReviewWatch(client, args[1:], stdout)
	case "delete":
		return runReviewDelete(client, args[1:], stdout)
	default:
		return fmt.Errorf("unknown review subcommand %q", args[0])
	}
}

func runReviewPush(client *Client, defaultAgent string, args []string, stdout io.Writer) error {
	fs := flag.NewFlagSet("review push", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	reviewID := fs.String("review", "", "existing review ID to upload a new revision")
	project := fs.String("project", "", "project name override")
	base := fs.String("base", "", "base branch or ref (default: origin/HEAD, main, or master)")
	revRange := fs.String("range", "", "explicit git revision range <base>..<head>")
	workingTree := fs.Bool("working-tree", false, "include staged, unstaged, and untracked changes against base")
	title := fs.String("title", "", "review title override")
	contextRaw := fs.String("context", "", "comma-separated unchanged repository-relative files to attach as context")
	agent := fs.String("agent", defaultAgent, "source agent name")
	jsonOut := fs.Bool("json", false, "print response as JSON")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia review push [--review ID] [--project P] [--base REF] [--range A..B] [--working-tree] [--title TEXT] [--context PATHS] [--agent A] [--json]")
	}

	var contextPaths []string
	if strings.TrimSpace(*contextRaw) != "" {
		for item := range strings.SplitSeq(*contextRaw, ",") {
			if trimmed := strings.TrimSpace(item); trimmed != "" {
				contextPaths = append(contextPaths, trimmed)
			}
		}
	}

	ctx := context.Background()
	snap, err := collectGitReviewSnapshot(ctx, &gitSnapshotOptions{
		Project:     *project,
		Base:        *base,
		Range:       *revRange,
		WorkingTree: *workingTree,
		Title:       *title,
		Context:     contextPaths,
	})
	if err != nil {
		return err
	}

	var res server.CreateReviewResponse
	existingID := strings.TrimSpace(*reviewID)
	if existingID != "" {
		res, err = client.AddReviewRevision(ctx, existingID, &server.AddReviewRevisionRequest{
			RepoFullName:   snap.RepoFullName,
			Title:          strings.TrimSpace(*title),
			HeadSHA:        snap.HeadSHA,
			SnapshotOrigin: snap.SnapshotOrigin,
			SourceAgent:    cmp.Or(strings.TrimSpace(*agent), "cli"),
			Files:          snap.Files,
		})
	} else {
		res, err = client.CreateReview(ctx, &server.CreateReviewRequest{
			Project:        snap.Project,
			RepoFullName:   snap.RepoFullName,
			Title:          snap.Title,
			Branch:         snap.Branch,
			BaseRef:        snap.BaseRef,
			BaseSHA:        snap.BaseSHA,
			HeadSHA:        snap.HeadSHA,
			SnapshotOrigin: snap.SnapshotOrigin,
			SourceAgent:    cmp.Or(strings.TrimSpace(*agent), "cli"),
			Files:          snap.Files,
		})
	}
	if err != nil {
		return err
	}

	if *jsonOut {
		enc := json.NewEncoder(stdout)
		enc.SetIndent("", "  ")
		return enc.Encode(res)
	}
	return printReviewPushSummary(stdout, &res)
}

func printReviewPushSummary(stdout io.Writer, res *server.CreateReviewResponse) error {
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

func runReviewList(client *Client, args []string, stdout io.Writer) error {
	fs := flag.NewFlagSet("review list", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	project := fs.String("project", "", "filter to project")
	status := fs.String("status", "", "filter by status (draft, open, changes_requested, approved, archived, all)")
	limit := fs.Int("k", 50, "maximum entries")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia review list [--project P] [--status S] [-k N]")
	}

	rows, err := client.ListReviews(context.Background(), *project, *status, *limit)
	if err != nil {
		return err
	}
	if len(rows) == 0 {
		_, err = fmt.Fprintln(stdout, "No reviews.")
		return err
	}
	for i := range rows {
		r := &rows[i]
		reviewURL := cmp.Or(r.URL, client.baseURL+"/reviews/"+r.ID)
		if _, err := fmt.Fprintf(stdout, "%s  [%s rev=%d %s]  %s  (+%d -%d open_comments=%d)  %s  %s\n",
			r.ID, r.Project, r.CurrentRevision, r.Status, r.Title, r.AddedLines, r.DeletedLines, r.OpenCommentCount, r.Branch, reviewURL); err != nil {
			return err
		}
	}
	return nil
}

func runReviewWatch(client *Client, args []string, stdout io.Writer) error {
	fs := flag.NewFlagSet("review watch", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	afterComment := fs.Int64("after-comment", 0, "only return comments created after this comment ID")
	timeout := fs.Duration("timeout", 30*time.Minute, "maximum wait duration before emitting timeout JSON")
	ignoreApproved := fs.Bool("ignore-approved", false, "keep watching when the current revision is already approved; resets if a new revision is pushed")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 1 || strings.TrimSpace(fs.Arg(0)) == "" {
		return errors.New("usage: krakozhia review watch [--after-comment ID] [--timeout DURATION] [--ignore-approved] <id>")
	}
	if *afterComment < 0 {
		return errors.New("--after-comment must be non-negative")
	}
	if *timeout < 0 {
		return errors.New("--timeout must be non-negative")
	}
	reviewID := strings.TrimSpace(fs.Arg(0))

	sigCtx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	ctx := sigCtx
	var cancel context.CancelFunc
	if *timeout > 0 {
		ctx, cancel = context.WithTimeout(sigCtx, *timeout)
		defer cancel()
	}

	ev, err := client.WatchReview(ctx, reviewID, *afterComment, *ignoreApproved)
	if err != nil {
		if errors.Is(err, context.DeadlineExceeded) && sigCtx.Err() == nil {
			ev = server.ReviewEvent{
				Event:        "timeout",
				ReviewID:     reviewID,
				AfterComment: *afterComment,
			}
		} else {
			return err
		}
	}

	enc := json.NewEncoder(stdout)
	enc.SetIndent("", "  ")
	return enc.Encode(ev)
}

func runReviewDelete(client *Client, args []string, stdout io.Writer) error {
	if len(args) != 1 || strings.TrimSpace(args[0]) == "" {
		return errors.New("usage: krakozhia review delete <id>")
	}
	id := strings.TrimSpace(args[0])
	if err := client.DeleteReview(context.Background(), id); err != nil {
		return err
	}
	_, err := fmt.Fprintf(stdout, "deleted review %s\n", id)
	return err
}
