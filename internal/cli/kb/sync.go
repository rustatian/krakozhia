package kb

import (
	"cmp"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/note"
	"github.com/rustatian/krakozhia/internal/safefs"
)

const syncBatchSize = 25

type localManifest struct {
	Hashes map[string]string `json:"hashes"`
}

// NewSyncCmd builds the "sync" CLI command.
func NewSyncCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "sync",
		GroupID: clibase.GroupOps,
		Short:   "Sync local Claude memory notes to the server",
		Long: `Scan ~/.claude/projects/*/memory/*.md (or KRAKOZHIA_PROJECTS_DIR), resolve canonical project slugs, upload changed notes in batches, and remove deleted notes tracked in the local manifest under KRAKOZHIA_STATE_DIR.
Also prunes session cursor files older than 7 days.`,
		Example: "  krakozhia sync",
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			return runSync(env.Stdout, env.Stderr)
		},
	}
}

func runSync(stdout, stderr io.Writer) error {
	cfg, err := clibase.LoadConfig()
	if err != nil {
		return err
	}
	stateDir, err := clibase.StateDir()
	if err != nil {
		return err
	}
	projectsDir, err := clibase.ProjectsDir()
	if err != nil {
		return err
	}
	clibase.PruneOldSessions(filepath.Join(stateDir, "sessions"), clibase.SessionRetention)

	scan := note.ScanDir(projectsDir)
	notes := scan.Notes
	homeDir, _ := os.UserHomeDir()
	resolvedSlugs := map[string]string{}
	for i := range notes {
		slug := notes[i].Project
		if canonical, ok := resolvedSlugs[slug]; ok {
			notes[i].Project = canonical
			continue
		}
		canonical := chats.ResolveClaudeFolderProject(projectsDir, slug, homeDir)
		resolvedSlugs[slug] = canonical
		notes[i].Project = canonical
	}
	for _, w := range scan.Warnings {
		_, _ = fmt.Fprintln(stderr, "skip:", w)
	}

	ctx := context.Background()
	client, err := clibase.NewClient(cfg)
	if err != nil {
		return err
	}
	defer func() { _ = client.Close() }()
	serverHashes, err := client.ListNoteHashes(ctx)
	if err != nil {
		return err
	}
	manifestPath := filepath.Join(stateDir, "manifest.json")
	prevManifest := loadManifest(manifestPath)

	localByID := make(map[string]note.Note, len(notes))
	var toUpsert []api.SaveNoteRequest
	for i := range notes {
		n := &notes[i]
		localByID[n.ID] = *n
		if serverHashes[n.ID] == n.ContentHash {
			continue
		}
		toUpsert = append(toUpsert, api.SaveNoteRequest{
			ID:          n.ID,
			Project:     n.Project,
			NoteType:    n.NoteType,
			Name:        n.Name,
			Description: n.Description,
			Content:     n.Content,
			SourceAgent: cmp.Or(cfg.SourceAgent, "claude"),
			UpdatedAt:   new(n.UpdatedAt),
		})
	}

	var toDelete []string
	retainManifest := map[string]string{}
	for id, prevHash := range prevManifest.Hashes {
		if _, parsed := localByID[id]; parsed {
			continue
		}
		// Preserve server copies and prior manifest entries when scan was incomplete or file still exists with broken frontmatter.
		if scan.Incomplete || scan.DiscoveredIDs[id] {
			retainManifest[id] = prevHash
			continue
		}
		if _, onServer := serverHashes[id]; onServer {
			toDelete = append(toDelete, id)
		}
	}

	if len(toUpsert) == 0 && len(toDelete) == 0 {
		if err := saveManifest(manifestPath, localByID, nil, retainManifest); err != nil {
			return err
		}
		if len(scan.Warnings) > 0 || scan.Incomplete {
			_, err = fmt.Fprintf(stdout, "sync: up to date (%d notes, skipped=%d)\n", len(notes), len(scan.Warnings))
			return err
		}
		_, err = fmt.Fprintf(stdout, "sync: up to date (%d notes)\n", len(notes))
		return err
	}

	totalWritten := 0
	totalDeleted := 0
	failedIDs := map[string]bool{}
	deleteErrors := 0
	recordSyncErrors := func(errs []string, sentDeletes []string) {
		for _, e := range errs {
			_, _ = fmt.Fprintln(stderr, "sync error:", e)
			if strings.HasPrefix(e, "delete:") {
				deleteErrors++
				for _, id := range sentDeletes {
					if h, ok := prevManifest.Hashes[id]; ok {
						retainManifest[id] = h
					}
				}
				continue
			}
			if id, _, ok := strings.Cut(e, ":"); ok {
				failedIDs[strings.TrimSpace(id)] = true
			}
		}
	}
	for i := 0; i < len(toUpsert); i += syncBatchSize {
		end := min(i+syncBatchSize, len(toUpsert))
		req := api.SyncNotesRequest{Notes: toUpsert[i:end]}
		var sentDeletes []string
		if end == len(toUpsert) && len(toDelete) > 0 {
			req.DeleteIDs = toDelete
			sentDeletes = toDelete
			toDelete = nil
		}
		res, err := client.SyncNotes(ctx, req)
		if err != nil {
			return err
		}
		totalWritten += res.Written
		totalDeleted += res.Deleted
		recordSyncErrors(res.Errors, sentDeletes)
	}
	if len(toDelete) > 0 {
		res, err := client.SyncNotes(ctx, api.SyncNotesRequest{DeleteIDs: toDelete})
		if err != nil {
			return err
		}
		totalDeleted += res.Deleted
		recordSyncErrors(res.Errors, toDelete)
	}

	if err := saveManifest(manifestPath, localByID, failedIDs, retainManifest); err != nil {
		return err
	}
	_, err = fmt.Fprintf(stdout, "sync: written=%d deleted=%d skipped=%d total=%d\n",
		totalWritten, totalDeleted, len(scan.Warnings)+len(failedIDs)+deleteErrors, len(notes))
	return err
}

// NewSyncGitHubCmd builds the "sync-github" CLI command.
func NewSyncGitHubCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "sync-github",
		GroupID: clibase.GroupOps,
		Short:   "Trigger an immediate GitHub issues and PRs sync on the server",
		Long:    "Trigger a synchronous GitHub issues, pull requests, and discussions ingestion pass on the server (uses a 10-minute client timeout).",
		Example: "  krakozhia sync-github",
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			client.SetTimeout(10 * time.Minute)
			sum, err := client.SyncGitHub(context.Background())
			if err != nil {
				return err
			}
			for _, e := range sum.Errors {
				_, _ = fmt.Fprintln(env.Stderr, "sync-github error:", e)
			}
			_, err = fmt.Fprintf(env.Stdout, "sync-github: owners=%d repos=%d items=%d changed=%d errors=%d\n",
				sum.Owners, sum.ReposScanned, sum.ItemsUpserted, sum.ItemsChanged, len(sum.Errors))
			return err
		},
	}
}

func loadManifest(path string) localManifest {
	raw, err := os.ReadFile(path)
	if err != nil {
		return localManifest{Hashes: map[string]string{}}
	}
	var m localManifest
	if err := json.Unmarshal(raw, &m); err != nil || m.Hashes == nil {
		return localManifest{Hashes: map[string]string{}}
	}
	return m
}

func saveManifest(path string, localByID map[string]note.Note, failedIDs map[string]bool, retainDeletes map[string]string) error {
	m := localManifest{Hashes: make(map[string]string, len(localByID)+len(retainDeletes))}
	for id := range localByID {
		if failedIDs[id] {
			continue
		}
		m.Hashes[id] = localByID[id].ContentHash
	}
	for id, h := range retainDeletes {
		if _, exists := m.Hashes[id]; !exists {
			m.Hashes[id] = h
		}
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o750); err != nil {
		return err
	}
	raw, err := json.MarshalIndent(m, "", "  ")
	if err != nil {
		return err
	}
	return safefs.WriteFileAtomic(path, append(raw, '\n'), 0o600)
}
