package cli

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/note"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	syncBatchSize     = 25
	sessionRetention  = 7 * 24 * time.Hour
	searchSnippetRune = 500
)

type localManifest struct {
	Hashes map[string]string `json:"hashes"`
}

func newBriefCmd(env *cliEnv) *cobra.Command {
	return &cobra.Command{
		Use:     "brief <project>",
		GroupID: groupReading,
		Short:   "Print the compiled project brief for a project",
		Long: `Fetch and print the synthesized Markdown project brief for <project>.
Use the short repository name (for example krakozhia, rapira, or infrastructure) as <project>.`,
		Example: "  krakozhia brief krakozhia",
		Args:    exactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			b, err := client.GetBrief(context.Background(), args[0])
			if err != nil {
				return err
			}
			if _, err := fmt.Fprint(env.stdout, b.BriefMD); err != nil {
				return err
			}
			if !strings.HasSuffix(b.BriefMD, "\n") {
				_, err = fmt.Fprintln(env.stdout)
				return err
			}
			return nil
		},
	}
}

func newSearchCmd(env *cliEnv) *cobra.Command {
	var (
		project string
		kind    string
		typ     string
		tag     string
		state   string
		limit   int
		rerank  bool
	)
	cmd := &cobra.Command{
		Use:     "search <query...>",
		GroupID: groupReading,
		Short:   "Run hybrid search across notes, documents, GitHub items, learnings, and resources",
		Long: `Run hybrid lexical and vector search over the knowledge base and print ranked pointers with snippets.
Multiple positional arguments are joined with spaces into one query string.
Use "krakozhia show <id>" (or "krakozhia show --note <id>" for notes) to read a returned hit in full.`,
		Example: `  krakozhia search --project krakozhia "review watch reconnect"
  krakozhia search --kind doc --type spec --rerank -k 10 "tutorial worker"
  krakozhia search --kind github --state open --tag bug "panic"`,
		RunE: func(c *cobra.Command, args []string) error {
			query := strings.TrimSpace(strings.Join(args, " "))
			if query == "" {
				return fmt.Errorf("usage: %s", c.UseLine())
			}
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			projectsDir, err := ProjectsDir()
			if err != nil {
				return err
			}
			resp, err := client.Search(context.Background(), server.SearchRequest{
				Form:       store.FormHybrid,
				Query:      truncateRunes(query, maxQueryRunes),
				Kind:       kind,
				Project:    project,
				Type:       typ,
				Tag:        tag,
				State:      state,
				Limit:      limit,
				DedupeDocs: true,
				Rerank:     rerank,
			})
			if err != nil {
				return err
			}
			if len(resp.Hits) == 0 {
				_, err = fmt.Fprintln(env.stdout, "No matching records.")
				return err
			}
			for i := range resp.Hits {
				h := &resp.Hits[i]
				if _, err := fmt.Fprintln(env.stdout, formatPointer(*h, projectsDir)); err != nil {
					return err
				}
				if snip := cleanText(truncateRunes(h.Snippet, searchSnippetRune)); snip != "" {
					if _, err := fmt.Fprintf(env.stdout, "  %s\n", snip); err != nil {
						return err
					}
				}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Filter to project slug")
	cmd.Flags().StringVar(&kind, "kind", "", "Filter by record kind: note, doc, github, learning, or resource")
	cmd.Flags().StringVar(&typ, "type", "", "Filter by document type, note type, learning category, GitHub item type, or resource")
	cmd.Flags().StringVar(&tag, "tag", "", "Filter by derived tag, learning language, resource language or topic, or GitHub label")
	cmd.Flags().StringVar(&state, "state", "", "Filter GitHub items by state: open, closed, merged, or draft")
	cmd.Flags().IntVarP(&limit, "limit", "k", 5, "Maximum number of hits to return")
	cmd.Flags().BoolVar(&rerank, "rerank", false, "Rerank hits with the cross-encoder model")
	return cmd
}

func newShowCmd(env *cliEnv) *cobra.Command {
	var (
		rev    int
		isNote bool
	)
	cmd := &cobra.Command{
		Use:     "show <id>",
		GroupID: groupReading,
		Short:   "Display a document, document section, or memory note by ID",
		Long: `Fetch and print a full document (<project>/<name>), a specific document section (<project>/<name>#<index>), or a memory note (with --note).
Leading-dash Claude memory note IDs (such as -home-user-repo/memory-note) are accepted directly without needing "--".`,
		Example: `  krakozhia show krakozhia/architecture
  krakozhia show --revision 2 krakozhia/architecture
  krakozhia show krakozhia/architecture#3
  krakozhia show --note -home-user-repo/memory-note`,
		Args: exactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			if isNote {
				n, err := client.GetNote(context.Background(), args[0])
				if err != nil {
					return err
				}
				if _, err := fmt.Fprint(env.stdout, n.Content); err != nil {
					return err
				}
				if !strings.HasSuffix(n.Content, "\n") {
					_, err = fmt.Fprintln(env.stdout)
					return err
				}
				return nil
			}
			res, err := client.GetDocument(context.Background(), args[0], rev)
			if err != nil {
				return err
			}
			if res.Kind == "chunk" && res.Chunk != nil {
				if res.Chunk.HeadingPath != "" {
					if _, err := fmt.Fprintf(env.stdout, "# %s\n\n", res.Chunk.HeadingPath); err != nil {
						return err
					}
				}
				_, err = fmt.Fprintln(env.stdout, res.Chunk.Content)
				return err
			}
			if res.Document != nil {
				if _, err := fmt.Fprint(env.stdout, res.Document.ContentMD); err != nil {
					return err
				}
				if !strings.HasSuffix(res.Document.ContentMD, "\n") {
					_, err = fmt.Fprintln(env.stdout)
					return err
				}
			}
			return nil
		},
	}
	cmd.Flags().IntVar(&rev, "revision", 0, "Document revision number (0 returns the latest revision)")
	cmd.Flags().BoolVar(&isNote, "note", false, "Fetch a memory note instead of a document")
	return cmd
}

func newListCmd(env *cliEnv) *cobra.Command {
	var (
		project string
		docType string
		limit   int
	)
	cmd := &cobra.Command{
		Use:     "list",
		GroupID: groupReading,
		Short:   "List stored documents with optional project and type filters",
		Long:    "List versioned Markdown documents stored in Krakozhia, printing ID, type, current revision, date, and title.",
		Example: `  krakozhia list --project krakozhia
  krakozhia list --project general --type guide -k 20`,
		Args: noArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			docs, err := client.ListDocuments(context.Background(), project, docType, limit)
			if err != nil {
				return err
			}
			for i := range docs {
				d := &docs[i]
				if _, err := fmt.Fprintf(env.stdout, "%s\t%s\trev %d\t%s\t%s\n",
					d.ID, d.DocType, d.CurrentRevision, d.UpdatedAt.UTC().Format(time.DateOnly), d.Title); err != nil {
					return err
				}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Filter by project slug")
	cmd.Flags().StringVar(&docType, "type", "", "Filter by document type (for example spec, plan, report, guide, decision, roadmap, or chat)")
	cmd.Flags().IntVarP(&limit, "limit", "k", 50, "Maximum number of documents to return")
	return cmd
}

func newRelatedCmd(env *cliEnv) *cobra.Command {
	var (
		kind  string
		depth int
		limit int
	)
	cmd := &cobra.Command{
		Use:     "related <id>",
		GroupID: groupReading,
		Short:   "Find graph links and semantic neighbors for a record",
		Long: `Traverse multi-hop explicit knowledge graph links and compute semantic nearest neighbors for a document, note, GitHub item, learning, or resource.
Leading-dash memory note IDs (such as -home-user-repo/memory-note) are accepted directly.`,
		Example: `  krakozhia related krakozhia/architecture
  krakozhia related --kind note --depth 3 -k 10 -home-user-repo/memory-note`,
		Args: exactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			res, err := client.FindRelated(context.Background(), kind, args[0], depth, limit)
			if err != nil {
				return err
			}
			if _, err := fmt.Fprintf(env.stdout, "Related to %s %s\n", res.Kind, res.ID); err != nil {
				return err
			}
			if len(res.GraphLinks) == 0 && len(res.SemanticNeighbors) == 0 {
				_, err = fmt.Fprintln(env.stdout, "No related records.")
				return err
			}
			if len(res.GraphLinks) > 0 {
				if _, err := fmt.Fprintln(env.stdout, "Graph links:"); err != nil {
					return err
				}
				for i := range res.GraphLinks {
					r := &res.GraphLinks[i]
					title := cmp.Or(cleanText(r.Title), r.ID)
					if _, err := fmt.Fprintf(env.stdout, "- [hop %d %s %s] %s (%s %s)\n", r.Depth, r.Direction, r.Relation, title, r.Kind, r.ID); err != nil {
						return err
					}
				}
			}
			if len(res.SemanticNeighbors) > 0 {
				if _, err := fmt.Fprintln(env.stdout, "Semantic neighbors:"); err != nil {
					return err
				}
				for i := range res.SemanticNeighbors {
					r := &res.SemanticNeighbors[i]
					title := cmp.Or(cleanText(r.Title), r.ID)
					dist := ""
					if r.Distance != nil {
						dist = fmt.Sprintf(" dist=%.3f", *r.Distance)
					}
					if _, err := fmt.Fprintf(env.stdout, "- [%s%s] %s (%s)\n", r.Kind, dist, title, r.ID); err != nil {
						return err
					}
				}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&kind, "kind", "doc", "Record kind: doc, note, github, learning, or resource")
	cmd.Flags().IntVar(&depth, "depth", 2, "Knowledge graph traversal depth (1-4)")
	cmd.Flags().IntVarP(&limit, "limit", "k", 5, "Maximum number of semantic nearest neighbors")
	return cmd
}

func newSaveCmd(env *cliEnv) *cobra.Command {
	var (
		name        string
		docType     string
		project     string
		title       string
		agent       string
		expectedRev int
	)
	cmd := &cobra.Command{
		Use:     "save <file>",
		GroupID: groupWriting,
		Short:   "Save a Markdown file as a versioned document",
		Long: `Read a local Markdown file, secret-scan its content on the server, and create or update a versioned document (<project>/<name>).
Required flags: --name and --type (spec, plan, report, guide, or decision).
When --project is omitted, resolves the canonical repository name from the current working directory.
Pass --expected-revision for optimistic concurrency control (0 requires creating a brand-new document).`,
		Example: `  krakozhia save --name cobra-cli-spec --type spec --project krakozhia ./spec.md
  krakozhia save --name review-guide --type guide --project general --expected-revision 2 ./guide.md`,
		Args: exactArgsUsage(1),
		RunE: func(c *cobra.Command, args []string) error {
			if name == "" || docType == "" {
				return errors.New("usage: krakozhia save --name <name> --type <spec|plan|report|guide|decision> [--project P] [--title T] [--agent A] [--expected-revision N] <file>")
			}
			client, cfg, err := env.loadClient()
			if err != nil {
				return err
			}
			sourceAgent := agent
			if !c.Flags().Changed("agent") {
				sourceAgent = cfg.SourceAgent
			}
			proj := strings.TrimSpace(project)
			if proj == "" {
				cwd, err := os.Getwd()
				if err != nil {
					return err
				}
				homeDir, _ := os.UserHomeDir()
				proj = chats.ResolveProject(cwd, homeDir)
			}
			raw, err := os.ReadFile(args[0])
			if err != nil {
				return err
			}

			req := server.SaveDocumentRequest{
				Project:     proj,
				Name:        name,
				DocType:     docType,
				Title:       title,
				Content:     string(raw),
				SourceAgent: sourceAgent,
			}
			if c.Flags().Changed("expected-revision") {
				req.ExpectedRevision = new(expectedRev)
			}
			res, err := client.SaveDocument(context.Background(), req)
			if err != nil {
				return err
			}
			verb := "saved"
			if res.Unchanged {
				verb = "unchanged"
			}
			_, err = fmt.Fprintf(env.stdout, "%s %s rev=%d sections=%d\n", verb, res.ID, res.Revision, res.ChunkCount)
			return err
		},
	}
	cmd.Flags().StringVar(&name, "name", "", "Required document slug name (stored as <project>/<name>)")
	cmd.Flags().StringVar(&docType, "type", "", "Required document type: spec, plan, report, guide, or decision")
	cmd.Flags().StringVar(&project, "project", "", "Project slug (defaults to canonical repository name from current directory)")
	cmd.Flags().StringVar(&title, "title", "", "Optional document title override")
	cmd.Flags().StringVar(&agent, "agent", "", "Source agent name (defaults to source_agent in config)")
	cmd.Flags().IntVar(&expectedRev, "expected-revision", 0, "Optional optimistic concurrency revision check (0 requires a new document)")
	return cmd
}

func newSyncCmd(env *cliEnv) *cobra.Command {
	return &cobra.Command{
		Use:     "sync",
		GroupID: groupOps,
		Short:   "Sync local Claude memory notes to the server",
		Long: `Scan ~/.claude/projects/*/memory/*.md (or KRAKOZHIA_PROJECTS_DIR), resolve canonical project slugs, upload changed notes in batches, and remove deleted notes tracked in the local manifest under KRAKOZHIA_STATE_DIR.
Also prunes session cursor files older than 7 days.`,
		Example: "  krakozhia sync",
		Args:    noArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			return runSync(env.stdout, env.stderr)
		},
	}
}

func runSync(stdout, stderr io.Writer) error {
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	stateDir, err := StateDir()
	if err != nil {
		return err
	}
	projectsDir, err := ProjectsDir()
	if err != nil {
		return err
	}
	pruneOldSessions(filepath.Join(stateDir, "sessions"), sessionRetention)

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
	client := NewClient(cfg.URL, cfg.Token)
	serverHashes, err := client.ListNoteHashes(ctx)
	if err != nil {
		return err
	}
	manifestPath := filepath.Join(stateDir, "manifest.json")
	prevManifest := loadManifest(manifestPath)

	localByID := make(map[string]note.Note, len(notes))
	var toUpsert []server.SaveNoteRequest
	for i := range notes {
		n := &notes[i]
		localByID[n.ID] = *n
		if serverHashes[n.ID] == n.ContentHash {
			continue
		}
		toUpsert = append(toUpsert, server.SaveNoteRequest{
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
		req := server.SyncNotesRequest{Notes: toUpsert[i:end]}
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
		res, err := client.SyncNotes(ctx, server.SyncNotesRequest{DeleteIDs: toDelete})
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

func newSyncGitHubCmd(env *cliEnv) *cobra.Command {
	return &cobra.Command{
		Use:     "sync-github",
		GroupID: groupOps,
		Short:   "Trigger an immediate GitHub issues and PRs sync on the server",
		Long:    "Trigger a synchronous GitHub ingestion and roadmap synthesis pass on the server (uses a 10-minute client timeout).",
		Example: "  krakozhia sync-github",
		Args:    noArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			client.http.Timeout = 10 * time.Minute
			sum, err := client.SyncGitHub(context.Background())
			if err != nil {
				return err
			}
			for _, e := range sum.Errors {
				_, _ = fmt.Fprintln(env.stderr, "sync-github error:", e)
			}
			_, err = fmt.Fprintf(env.stdout, "sync-github: owners=%d repos=%d items=%d changed=%d errors=%d\n",
				sum.Owners, sum.ReposScanned, sum.ItemsUpserted, sum.ItemsChanged, len(sum.Errors))
			return err
		},
	}
}

func newBenchCmd(env *cliEnv) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "bench",
		GroupID: groupWriting,
		Short:   "Record, query, and compare structured benchmark metrics",
		Long:    "Store, filter, and compare numeric benchmark results linked to git commits, branches, environments, and supporting report documents.",
		Example: `  krakozhia bench record --project rapira --suite lexer --metric throughput --value 420.5 --unit MB/s --status kept --doc rapira/lexer-bench
  krakozhia bench query --project rapira --latest
  krakozhia bench compare --project rapira --suite lexer --metric throughput`,
		RunE: runCommandGroup,
	}
	cmd.AddCommand(
		newBenchRecordCmd(env),
		newBenchQueryCmd(env),
		newBenchCompareCmd(env),
	)
	return cmd
}

func newBenchRecordCmd(env *cliEnv) *cobra.Command {
	var (
		project  string
		suite    string
		metric   string
		value    float64
		unit     string
		baseline int64
		delta    string
		commit   string
		branch   string
		envName  string
		status   string
		notes    string
		docID    string
		agent    string
	)
	cmd := &cobra.Command{
		Use:   "record",
		Short: "Record one numeric benchmark measurement",
		Long: `Record a structured benchmark measurement on the server.
Required flags: --project, --suite, --metric, and --unit (--value defaults to 0).
Pass --doc to link the measurement to a report document stored via "krakozhia save".`,
		Example: `  krakozhia bench record --project krakozhia --suite eval --metric recall@3 --value 0.92 --unit ratio --status baseline --commit abc1234 --branch main
  krakozhia bench record --project rapira --suite parse --metric p95 --value 12.4 --unit ms --baseline 7 --delta -8.2 --status kept --doc rapira/parse-opt`,
		Args: noArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			if project == "" || suite == "" || metric == "" || unit == "" {
				return errors.New("usage: krakozhia bench record --project P --suite S --metric M --value V --unit U [options]")
			}
			var deltaPtr *float64
			if delta != "" {
				d, err := strconv.ParseFloat(strings.TrimSpace(delta), 64)
				if err != nil {
					return fmt.Errorf("invalid --delta %q: %w", delta, err)
				}
				deltaPtr = new(d)
			}
			client, cfg, err := env.loadClient()
			if err != nil {
				return err
			}
			sourceAgent := agent
			if !c.Flags().Changed("agent") {
				sourceAgent = cfg.SourceAgent
			}
			in := store.RecordBenchmarkInput{
				Project:     project,
				Suite:       suite,
				Metric:      metric,
				Value:       value,
				Unit:        unit,
				DeltaPct:    deltaPtr,
				GitCommit:   commit,
				Branch:      branch,
				Environment: envName,
				Status:      status,
				Notes:       notes,
				SourceAgent: sourceAgent,
			}
			if baseline > 0 {
				in.BaselineID = new(baseline)
			}
			if docID != "" {
				in.DocumentID = new(docID)
			}
			b, err := client.RecordBenchmark(context.Background(), in)
			if err != nil {
				return err
			}
			deltaStr := "-"
			if b.DeltaPct != nil {
				deltaStr = fmt.Sprintf("%+.2f%%", *b.DeltaPct)
			}
			_, err = fmt.Fprintf(env.stdout, "id=%d project=%s suite=%s metric=%s value=%g %s delta=%s status=%s\n",
				b.ID, b.Project, b.Suite, b.Metric, b.Value, b.Unit, deltaStr, b.Status)
			return err
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Required project slug")
	cmd.Flags().StringVar(&suite, "suite", "", "Required benchmark suite name")
	cmd.Flags().StringVar(&metric, "metric", "", "Required metric name")
	cmd.Flags().Float64Var(&value, "value", 0, "Measured numeric metric value")
	cmd.Flags().StringVar(&unit, "unit", "", "Required metric unit (for example ms, ns/op, MB/s, ratio)")
	cmd.Flags().Int64Var(&baseline, "baseline", 0, "Optional baseline benchmark ID for server-computed delta")
	cmd.Flags().StringVar(&delta, "delta", "", "Optional numeric percent delta override (for example -8.2 or 12.5)")
	cmd.Flags().StringVar(&commit, "commit", "", "Git commit SHA")
	cmd.Flags().StringVar(&branch, "branch", "", "Git branch name")
	cmd.Flags().StringVar(&envName, "env", "", "Hardware or runtime environment label")
	cmd.Flags().StringVar(&status, "status", "info", "Outcome status: baseline, kept, reverted, or info")
	cmd.Flags().StringVar(&notes, "notes", "", "Short run context or command notes")
	cmd.Flags().StringVar(&docID, "doc", "", "Related krakozhia document ID (<project>/<name>)")
	cmd.Flags().StringVar(&agent, "agent", "", "Source agent name (defaults to source_agent in config)")
	return cmd
}

func newBenchQueryCmd(env *cliEnv) *cobra.Command {
	var (
		project string
		suite   string
		metric  string
		branch  string
		commit  string
		status  string
		latest  bool
		limit   int
	)
	cmd := &cobra.Command{
		Use:     "query",
		Short:   "Query recorded benchmarks with optional filters",
		Long:    "Filter recorded benchmark runs by project, suite, metric, branch, commit, or status. Pass --latest to show only the latest run per project/suite/metric.",
		Example: "  krakozhia bench query --project rapira --suite lexer --latest -k 25",
		Args:    noArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			rows, err := client.QueryBenchmarks(context.Background(), store.BenchmarkFilter{
				Project:    project,
				Suite:      suite,
				Metric:     metric,
				Branch:     branch,
				GitCommit:  commit,
				Status:     status,
				LatestOnly: latest,
				Limit:      limit,
			})
			if err != nil {
				return err
			}
			return printBenchRows(env.stdout, rows)
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Filter by project slug")
	cmd.Flags().StringVar(&suite, "suite", "", "Filter by suite name")
	cmd.Flags().StringVar(&metric, "metric", "", "Filter by metric name")
	cmd.Flags().StringVar(&branch, "branch", "", "Filter by git branch")
	cmd.Flags().StringVar(&commit, "commit", "", "Filter by git commit SHA")
	cmd.Flags().StringVar(&status, "status", "", "Filter by status: baseline, kept, reverted, or info")
	cmd.Flags().BoolVar(&latest, "latest", false, "Return only the latest run per project, suite, and metric")
	cmd.Flags().IntVarP(&limit, "limit", "k", 50, "Maximum number of rows to return")
	return cmd
}

func newBenchCompareCmd(env *cliEnv) *cobra.Command {
	var (
		project string
		suite   string
		metric  string
		limit   int
	)
	cmd := &cobra.Command{
		Use:     "compare",
		Short:   "Compare recorded runs over time for one project, suite, and metric",
		Long:    "Show the historical series of benchmark runs for a specific --project, --suite, and --metric combination.",
		Example: "  krakozhia bench compare --project rapira --suite lexer --metric throughput -k 20",
		Args:    noArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			if project == "" || suite == "" || metric == "" {
				return errors.New("usage: krakozhia bench compare --project P --suite S --metric M [-k N]")
			}
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			rows, err := client.CompareBenchmarks(context.Background(), project, suite, metric, limit)
			if err != nil {
				return err
			}
			return printBenchRows(env.stdout, rows)
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Required project slug")
	cmd.Flags().StringVar(&suite, "suite", "", "Required suite name")
	cmd.Flags().StringVar(&metric, "metric", "", "Required metric name")
	cmd.Flags().IntVarP(&limit, "limit", "k", 50, "Maximum number of rows to return")
	return cmd
}

func printBenchRows(stdout io.Writer, rows []store.Benchmark) error {
	for i := range rows {
		b := &rows[i]
		deltaStr := "-"
		if b.DeltaPct != nil {
			deltaStr = fmt.Sprintf("%+.2f%%", *b.DeltaPct)
		}
		if _, err := fmt.Fprintf(stdout, "#%d\t%s\t%s\t%s\t%g %s\t%s\t%s\t%s\t%s\n",
			b.ID, b.Project, b.Suite, b.Metric, b.Value, b.Unit, deltaStr, b.Status,
			b.RecordedAt.UTC().Format(time.DateOnly), b.Notes); err != nil {
			return err
		}
	}
	return nil
}

func newInstructionsCmd(env *cliEnv) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "instructions",
		GroupID: groupWriting,
		Short:   "Push, pull, or read versioned global agent instructions (AGENTS.md)",
		Long: `Manage versioned global agent instructions stored in Krakozhia.
When no file path is passed to push or pull, uses KRAKOZHIA_INSTRUCTIONS_FILE or ~/.gemini/AGENTS.md.`,
		Example: `  krakozhia instructions get
  krakozhia instructions push
  krakozhia instructions pull --file ~/.gemini/AGENTS.md`,
		RunE: runCommandGroup,
	}
	cmd.AddCommand(
		newInstructionsPushCmd(env),
		newInstructionsPullCmd(env),
		newInstructionsGetCmd(env),
	)
	return cmd
}

func newInstructionsPushCmd(env *cliEnv) *cobra.Command {
	var (
		filePath string
		agent    string
	)
	cmd := &cobra.Command{
		Use:   "push [FILE]",
		Short: "Upload a local global instructions file to the server",
		Long: `Read global instructions Markdown from FILE, --file PATH, KRAKOZHIA_INSTRUCTIONS_FILE, or ~/.gemini/AGENTS.md and upload a new revision.
Specify either --file or positional FILE, not both.`,
		Example: `  krakozhia instructions push
  krakozhia instructions push --file ~/.gemini/AGENTS.md`,
		RunE: func(c *cobra.Command, args []string) error {
			target, err := resolveInstructionsTarget(c, filePath, args, "usage: krakozhia instructions push [--file PATH] [--agent A] [FILE]")
			if err != nil {
				return err
			}
			raw, err := os.ReadFile(target)
			if err != nil {
				return err
			}
			client, cfg, err := env.loadClient()
			if err != nil {
				return err
			}
			sourceAgent := agent
			if !c.Flags().Changed("agent") {
				sourceAgent = cfg.SourceAgent
			}
			res, err := client.SaveGlobalInstructions(context.Background(), server.SaveGlobalInstructionsRequest{
				ContentMD:   string(raw),
				SourceAgent: sourceAgent,
			})
			if err != nil {
				return err
			}
			verb := "saved"
			if res.Unchanged {
				verb = "unchanged"
			}
			_, err = fmt.Fprintf(env.stdout, "%s instructions rev=%d\n", verb, res.Revision)
			return err
		},
	}
	cmd.Flags().StringVar(&filePath, "file", "", "Source instructions file path (defaults to KRAKOZHIA_INSTRUCTIONS_FILE or ~/.gemini/AGENTS.md)")
	cmd.Flags().StringVar(&agent, "agent", "", "Source agent name (defaults to source_agent in config)")
	return cmd
}

func newInstructionsPullCmd(env *cliEnv) *cobra.Command {
	var (
		filePath string
		rev      int
	)
	cmd := &cobra.Command{
		Use:   "pull [FILE]",
		Short: "Download global instructions and atomically write them to disk",
		Long: `Fetch global instructions from the server and write them atomically to FILE, --file PATH, KRAKOZHIA_INSTRUCTIONS_FILE, or ~/.gemini/AGENTS.md (following symlinks).
Specify either --file or positional FILE, not both.`,
		Example: `  krakozhia instructions pull
  krakozhia instructions pull --revision 5 --file ./AGENTS.md`,
		RunE: func(c *cobra.Command, args []string) error {
			target, err := resolveInstructionsTarget(c, filePath, args, "usage: krakozhia instructions pull [--file PATH] [--revision N] [FILE]")
			if err != nil {
				return err
			}
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			gi, err := client.GetGlobalInstructions(context.Background(), rev)
			if err != nil {
				return err
			}
			if err := writeFileAtomicFollowSymlink(target, []byte(gi.ContentMD), 0o644); err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.stdout, "pulled instructions rev=%d to %s\n", gi.Revision, target)
			return err
		},
	}
	cmd.Flags().StringVar(&filePath, "file", "", "Destination file path (defaults to KRAKOZHIA_INSTRUCTIONS_FILE or ~/.gemini/AGENTS.md)")
	cmd.Flags().IntVar(&rev, "revision", 0, "Optional revision number (0 fetches the latest revision)")
	return cmd
}

func resolveInstructionsTarget(c *cobra.Command, filePath string, args []string, usage string) (string, error) {
	fileFlagSet := c.Flags().Changed("file")
	if len(args) > 1 || (fileFlagSet && len(args) > 0) {
		return "", errors.New(usage)
	}
	target := strings.TrimSpace(filePath)
	if len(args) == 1 {
		target = strings.TrimSpace(args[0])
		if target == "" {
			return "", errors.New(usage)
		}
		return target, nil
	}
	if fileFlagSet {
		if target == "" {
			return "", errors.New(usage)
		}
		return target, nil
	}
	return DefaultInstructionsPath()
}

func newInstructionsGetCmd(env *cliEnv) *cobra.Command {
	var rev int
	cmd := &cobra.Command{
		Use:     "get",
		Short:   "Print global agent instructions to stdout",
		Long:    "Fetch and print the stored global instructions Markdown without modifying local files.",
		Example: "  krakozhia instructions get\n  krakozhia instructions get --revision 3",
		Args:    noArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			gi, err := client.GetGlobalInstructions(context.Background(), rev)
			if err != nil {
				return err
			}
			if _, err := fmt.Fprint(env.stdout, gi.ContentMD); err != nil {
				return err
			}
			if !strings.HasSuffix(gi.ContentMD, "\n") {
				_, err = fmt.Fprintln(env.stdout)
				return err
			}
			return nil
		},
	}
	cmd.Flags().IntVar(&rev, "revision", 0, "Optional revision number (0 fetches the latest revision)")
	return cmd
}

func newProjectCmd(env *cliEnv) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "project",
		GroupID: groupOps,
		Short:   "Merge duplicate projects and manage canonical project aliases",
		Long: `Consolidate records across duplicate or legacy project slugs and maintain canonical project aliases.
Leading-dash legacy Claude folder slugs (such as -home-user-projects-rapira-core) are accepted directly without needing "--".`,
		Example: `  krakozhia project merge core rapira
  krakozhia project merge -home-user-projects-rapira-core rapira
  krakozhia project aliases
  krakozhia project alias rapira-core rapira
  krakozhia project unalias rapira-core`,
		RunE: runCommandGroup,
	}
	cmd.AddCommand(
		newProjectMergeCmd(env),
		newProjectAliasesCmd(env),
		newProjectAliasCmd(env),
		newProjectUnaliasCmd(env),
	)
	return cmd
}

func newProjectMergeCmd(env *cliEnv) *cobra.Command {
	return &cobra.Command{
		Use:     "merge <from> <to>",
		Short:   "Move all records from one project slug into another",
		Long:    "Merge documents, notes, benchmarks, chats, GitHub repos and items, learnings, resources, reviews, tutorials, and jobs from <from> into <to>, and register <from> as an alias for <to>.",
		Example: "  krakozhia project merge core rapira\n  krakozhia project merge -home-user-projects-rapira-core rapira",
		Args:    exactArgsUsage(2),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			res, err := client.MergeProject(context.Background(), args[0], args[1])
			if err != nil {
				return err
			}
			if _, err := fmt.Fprintf(env.stdout,
				"merged %s -> %s (docs=%d dedup=%d roadmaps=%d notes=%d benches=%d chats=%d gh_repos=%d proj_repos=%d items=%d learnings=%d resources=%d reviews=%d jobs=%d)\n",
				res.From, res.To, res.DocumentsMoved, res.DocumentsDeduplicated, res.RoadmapsDropped,
				res.NotesMoved, res.BenchmarksMoved, res.ChatsMoved,
				res.GitHubReposMoved, res.ProjectReposMoved, res.GitHubItemsMoved, res.LearningsMoved, res.ResourcesMoved, res.ReviewsMoved, res.JobsMoved); err != nil {
				return err
			}
			for _, rn := range res.DocumentsRenamed {
				if _, err := fmt.Fprintf(env.stdout, "  renamed %s -> %s\n", rn.FromID, rn.ToID); err != nil {
					return err
				}
			}
			return nil
		},
	}
}

func newProjectAliasesCmd(env *cliEnv) *cobra.Command {
	return &cobra.Command{
		Use:     "aliases",
		Short:   "List configured project name aliases",
		Long:    "List all configured alias -> canonical project mappings stored on the server.",
		Example: "  krakozhia project aliases",
		Args:    noArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			aliases, err := client.ListProjectAliases(context.Background())
			if err != nil {
				return err
			}
			for _, a := range aliases {
				if _, err := fmt.Fprintf(env.stdout, "%s -> %s\n", a.Alias, a.Canonical); err != nil {
					return err
				}
			}
			return nil
		},
	}
}

func newProjectAliasCmd(env *cliEnv) *cobra.Command {
	return &cobra.Command{
		Use:     "alias <alias> <canonical>",
		Short:   "Map an alias project slug to a canonical project name",
		Long:    "Create or update a project alias so future writes and queries for <alias> resolve to <canonical>.",
		Example: "  krakozhia project alias rapira-core rapira",
		Args:    exactArgsUsage(2),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			pa, err := client.SetProjectAlias(context.Background(), args[0], args[1])
			if err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.stdout, "aliased %s -> %s\n", pa.Alias, pa.Canonical)
			return err
		},
	}
}

func newProjectUnaliasCmd(env *cliEnv) *cobra.Command {
	return &cobra.Command{
		Use:     "unalias <alias>",
		Short:   "Remove a configured project alias",
		Long:    "Delete a project alias mapping from the server.",
		Example: "  krakozhia project unalias rapira-core",
		Args:    exactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			if err := client.DeleteProjectAlias(context.Background(), args[0]); err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.stdout, "removed alias %s\n", args[0])
			return err
		},
	}
}

func writeFileAtomicFollowSymlink(path string, data []byte, perm os.FileMode) error {
	target := path
	if info, err := os.Lstat(path); err == nil && info.Mode()&os.ModeSymlink != 0 {
		resolved, err := filepath.EvalSymlinks(path)
		switch {
		case err == nil:
			target = resolved
		case errors.Is(err, os.ErrNotExist):
			dest, rErr := os.Readlink(path)
			if rErr != nil {
				return rErr
			}
			if !filepath.IsAbs(dest) {
				dest = filepath.Join(filepath.Dir(path), dest)
			}
			target = dest
		default:
			return err
		}
	}
	dir := filepath.Dir(target)
	if err := os.MkdirAll(dir, 0o750); err != nil {
		return err
	}
	return writeFileAtomic(target, data, perm)
}

func writeFileAtomic(target string, data []byte, perm os.FileMode) error {
	dir := filepath.Dir(target)
	tmp, err := os.CreateTemp(dir, ".krakozhia-tmp-*")
	if err != nil {
		return err
	}
	tmpPath := tmp.Name()
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return err
	}
	if err := tmp.Chmod(perm); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return err
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	if err := os.Rename(tmpPath, target); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	return nil
}

func pruneOldSessions(dir string, maxAge time.Duration) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return
	}
	cutoff := time.Now().Add(-maxAge)
	for _, ent := range entries {
		if ent.IsDir() {
			continue
		}
		info, err := ent.Info()
		if err != nil {
			continue
		}
		if info.ModTime().Before(cutoff) {
			_ = os.Remove(filepath.Join(dir, ent.Name()))
		}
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
	return writeFileAtomic(path, append(raw, '\n'), 0o600)
}
