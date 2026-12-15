package cli

import (
	"cmp"
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	chatIngestBatchSize = 10
	defaultChatSince    = "30d"
	defaultChatMinIdle  = 2 * time.Minute
)

func runSyncChats(args []string, stdout, stderr io.Writer) error {
	fs := flag.NewFlagSet("sync-chats", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	sinceRaw := fs.String("since", defaultChatSince, "only include chats modified within this duration (for example 7d, 30d, 24h)")
	all := fs.Bool("all", false, "include all historical chats regardless of age")
	agent := fs.String("agent", "", "limit to one client: claude, antigravity, codex, or opencode")
	limit := fs.Int("limit", 0, "maximum new or changed chats to ingest (0 for unlimited)")
	dryRun := fs.Bool("dry-run", false, "list sessions that would be ingested without uploading")
	retryFailed := fs.Bool("retry-failed", false, "re-queue exhausted distillation or learning jobs for matching unchanged sessions")
	ids := map[string]struct{}{}
	fs.Func("id", "sync only the specified session ID (repeatable; raw external ID or <agent>:<id>)", func(val string) error {
		clean := strings.TrimSpace(val)
		if clean == "" {
			return errors.New("--id must not be empty")
		}
		ids[clean] = struct{}{}
		return nil
	})
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia sync-chats [--since D] [--all] [--agent A] [--id ID] [--limit N] [--retry-failed] [--dry-run]")
	}
	if *limit < 0 {
		return fmt.Errorf("invalid --limit %d: must be non-negative", *limit)
	}

	opts := chats.ScanOptions{
		Now: time.Now().UTC(),
	}
	if len(ids) > 0 {
		opts.IDs = ids
	} else {
		opts.MinIdle = defaultChatMinIdle
		if !*all {
			dur, err := parseDurationWithDays(*sinceRaw)
			if err != nil {
				return fmt.Errorf("invalid --since %q: %w", *sinceRaw, err)
			}
			opts.Since = opts.Now.Add(-dur)
		}
	}

	homeDir, err := os.UserHomeDir()
	if err != nil {
		return err
	}
	projectsDir, err := ProjectsDir()
	if err != nil {
		return err
	}

	wanted := strings.ToLower(strings.TrimSpace(*agent))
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

	if *dryRun {
		count := len(discovered)
		if *limit > 0 && count > *limit {
			count = *limit
		}
		for _, s := range discovered[:count] {
			if _, err := fmt.Fprintf(stdout, "%s\t%s\t%s\t%s\n", s.ID, s.Project, s.UpdatedAt.UTC().Format(time.DateOnly), s.Title); err != nil {
				return err
			}
		}
		_, err = fmt.Fprintf(stdout, "sync-chats dry-run: %d sessions matched\n", count)
		return err
	}

	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	ctx := context.Background()
	client := NewClient(cfg.URL, cfg.Token)
	serverHashes, err := client.ListChatHashes(ctx)
	if err != nil {
		return err
	}

	var pending []store.IngestChatInput
	seenRepos := map[string]bool{}
	var projectRepos []store.ProjectRepoInput
	retryOnMatch := *retryFailed || len(ids) > 0
	for _, s := range discovered {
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
		if *limit > 0 && len(pending) >= *limit {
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
			res, err := client.IngestChats(ctx, server.IngestChatsRequest{ProjectRepos: projectRepos})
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
		req := server.IngestChatsRequest{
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
