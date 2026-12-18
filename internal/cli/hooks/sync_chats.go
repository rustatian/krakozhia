package hooks

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	chatIngestBatchSize = 10
	defaultChatSince    = "30d"
	defaultChatMinIdle  = 2 * time.Minute
)

// NewSyncChatsCmd builds the "sync-chats" CLI command.
func NewSyncChatsCmd(env *clibase.Env) *cobra.Command {
	var (
		sinceRaw    string
		all         bool
		agent       string
		limit       int
		dryRun      bool
		retryFailed bool
		rawIDs      []string
	)
	cmd := &cobra.Command{
		Use:     "sync-chats",
		GroupID: clibase.GroupOps,
		Short:   "Scan and upload local agent chat transcripts",
		Long: `Scan local chat transcripts from Claude Code, Antigravity, Codex, and OpenCode, redact secrets, and upload new or modified finished sessions for async learning extraction.
Sessions modified within the last 2 minutes are skipped unless targeted with --id.
Pass --id repeatedly to ingest specific sessions regardless of age and to re-queue failed learning extraction jobs.`,
		Example: `  krakozhia sync-chats --since 7d --dry-run
  krakozhia sync-chats --agent antigravity --limit 20
  krakozhia sync-chats --id antigravity:abc123 --id claude:def456
  krakozhia sync-chats --all --retry-failed`,
		Args: clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			ids := make(map[string]struct{}, len(rawIDs))
			for _, val := range rawIDs {
				clean := strings.TrimSpace(val)
				if clean == "" {
					return errors.New("--id must not be empty")
				}
				ids[clean] = struct{}{}
			}
			if limit < 0 {
				return fmt.Errorf("invalid --limit %d: must be non-negative", limit)
			}
			return runSyncChats(sinceRaw, all, agent, limit, dryRun, retryFailed, ids, env.Stdout, env.Stderr)
		},
	}
	cmd.Flags().StringVar(&sinceRaw, "since", defaultChatSince, "Only include chats modified within this duration (for example 7d, 30d, 24h)")
	cmd.Flags().BoolVar(&all, "all", false, "Include all historical chats regardless of age")
	cmd.Flags().StringVar(&agent, "agent", "", "Limit scan to one client: claude, antigravity, codex, or opencode")
	cmd.Flags().IntVar(&limit, "limit", 0, "Maximum new or changed chats to ingest (0 for unlimited)")
	cmd.Flags().BoolVar(&dryRun, "dry-run", false, "List matched sessions without uploading them")
	cmd.Flags().BoolVar(&retryFailed, "retry-failed", false, "Re-queue exhausted learning extraction jobs for matching unchanged sessions")
	cmd.Flags().StringArrayVar(&rawIDs, "id", nil, "Sync only the specified session ID (repeatable; raw external ID or <agent>:<id>)")
	return cmd
}

func runSyncChats(sinceRaw string, all bool, agent string, limit int, dryRun, retryFailed bool, ids map[string]struct{}, stdout, stderr io.Writer) error {
	opts := chats.ScanOptions{
		Now: time.Now().UTC(),
	}
	if len(ids) > 0 {
		opts.IDs = ids
	} else {
		opts.MinIdle = defaultChatMinIdle
		if !all {
			dur, err := parseDurationWithDays(sinceRaw)
			if err != nil {
				return fmt.Errorf("invalid --since %q: %w", sinceRaw, err)
			}
			opts.Since = opts.Now.Add(-dur)
		}
	}

	homeDir, err := os.UserHomeDir()
	if err != nil {
		return err
	}
	projectsDir, err := clibase.ProjectsDir()
	if err != nil {
		return err
	}

	wanted := strings.ToLower(strings.TrimSpace(agent))
	if wanted != "" && !slices.Contains([]string{"claude", "antigravity", "codex", "opencode"}, wanted) {
		return fmt.Errorf("unknown --agent %q (expected claude, antigravity, codex, or opencode)", wanted)
	}

	var discovered []chats.Session
	addScan := func(name string, fn func() ([]chats.Session, error)) {
		if wanted != "" && wanted != name {
			return
		}
		list, err := fn()
		if err != nil {
			_, _ = fmt.Fprintf(stderr, "scan %s: %v\n", name, err)
			return
		}
		discovered = append(discovered, list...)
	}

	addScan("claude", func() ([]chats.Session, error) {
		return chats.ScanClaude(projectsDir, homeDir, opts)
	})
	addScan("antigravity", func() ([]chats.Session, error) {
		return chats.ScanAntigravity(filepath.Join(homeDir, ".gemini", "antigravity-cli"), homeDir, opts)
	})
	addScan("codex", func() ([]chats.Session, error) {
		return chats.ScanCodex(filepath.Join(homeDir, ".codex"), homeDir, opts)
	})
	addScan("opencode", func() ([]chats.Session, error) {
		return chats.ScanOpenCode(filepath.Join(homeDir, ".local", "share", "opencode"), homeDir, opts)
	})

	// Process newest conversations first so recent context lands fastest when backfilling.
	slices.SortFunc(discovered, func(a, b chats.Session) int {
		return cmp.Or(b.UpdatedAt.Compare(a.UpdatedAt), strings.Compare(a.ID, b.ID))
	})

	if dryRun {
		count := len(discovered)
		if limit > 0 && count > limit {
			count = limit
		}
		for i := range discovered[:count] {
			s := &discovered[i]
			if _, err := fmt.Fprintf(stdout, "%s\t%s\t%s\t%s\n", s.ID, s.Project, s.UpdatedAt.UTC().Format(time.DateOnly), s.Title); err != nil {
				return err
			}
		}
		_, err = fmt.Fprintf(stdout, "sync-chats dry-run: %d sessions matched\n", count)
		return err
	}

	cfg, err := clibase.LoadConfig()
	if err != nil {
		return err
	}
	ctx := context.Background()
	client, err := clibase.NewClient(cfg)
	if err != nil {
		return err
	}
	defer func() { _ = client.Close() }()
	serverHashes, err := client.ListChatHashes(ctx)
	if err != nil {
		return err
	}

	var pending []store.IngestChatInput
	seenRepos := map[string]bool{}
	var projectRepos []store.ProjectRepoInput
	retryOnMatch := retryFailed || len(ids) > 0
	for i := range discovered {
		s := &discovered[i]
		if s.RepoFullName != "" {
			key := s.Project + "|" + s.RepoFullName
			if !seenRepos[key] {
				seenRepos[key] = true
				projectRepos = append(projectRepos, store.ProjectRepoInput{
					Project:      s.Project,
					RepoFullName: s.RepoFullName,
				})
			}
		}
		if !retryOnMatch && serverHashes[s.ID] == s.TranscriptHash {
			continue
		}
		if limit > 0 && len(pending) >= limit {
			continue
		}
		pending = append(pending, store.IngestChatInput{
			ID:             s.ID,
			SourceAgent:    s.SourceAgent,
			ExternalID:     s.ExternalID,
			Project:        s.Project,
			WorkspacePath:  s.WorkspacePath,
			RepoFullName:   s.RepoFullName,
			Title:          s.Title,
			TranscriptHash: s.TranscriptHash,
			RawExcerpt:     s.RawExcerpt,
			StartedAt:      new(s.StartedAt),
			UpdatedAt:      new(s.UpdatedAt),
			RetryFailed:    retryOnMatch,
		})
	}

	if len(pending) == 0 {
		if len(projectRepos) > 0 {
			res, err := client.IngestChats(ctx, api.IngestChatsRequest{ProjectRepos: projectRepos})
			if err != nil {
				return err
			}
			for _, e := range res.Errors {
				_, _ = fmt.Fprintln(stderr, "sync-chats error:", e)
			}
		}
		_, err = fmt.Fprintf(stdout, "sync-chats: up to date (%d sessions scanned)\n", len(discovered))
		return err
	}

	totalQueued := 0
	totalUnchanged := 0
	totalErrors := 0
	for i := 0; i < len(pending); i += chatIngestBatchSize {
		end := min(i+chatIngestBatchSize, len(pending))
		req := api.IngestChatsRequest{
			Chats: pending[i:end],
		}
		if i == 0 && len(projectRepos) > 0 {
			req.ProjectRepos = projectRepos
		}
		res, err := client.IngestChats(ctx, req)
		if err != nil {
			return err
		}
		totalQueued += res.Queued
		totalUnchanged += res.Unchanged
		for _, e := range res.Errors {
			totalErrors++
			_, _ = fmt.Fprintln(stderr, "sync-chats error:", e)
		}
	}
	_, err = fmt.Fprintf(stdout, "sync-chats: queued=%d unchanged=%d errors=%d scanned=%d\n",
		totalQueued, totalUnchanged, totalErrors, len(discovered))
	return err
}

func parseDurationWithDays(raw string) (time.Duration, error) {
	s := strings.TrimSpace(raw)
	if before, ok := strings.CutSuffix(s, "d"); ok {
		days, err := strconv.Atoi(before)
		if err != nil || days <= 0 {
			return 0, fmt.Errorf("invalid day count %q", raw)
		}
		return time.Duration(days) * 24 * time.Hour, nil
	}
	dur, err := time.ParseDuration(s)
	if err != nil {
		return 0, err
	}
	if dur <= 0 {
		return 0, fmt.Errorf("duration must be positive: %q", raw)
	}
	return dur, nil
}
