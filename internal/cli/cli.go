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
	"path/filepath"
	"strconv"
	"strings"
	"time"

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

// Run dispatches a CLI command and never exits with code 2.
func Run(args []string, stdin io.Reader, stdout, stderr io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: krakozhia <serve|recall|search|related|sync|sync-chats|sync-github|save|show|list|bench|brief|instructions|learnings|resources|review|tutorial|project|eval>")
	}
	switch args[0] {
	case "recall":
		return runRecall(stdin, stdout)
	case "search":
		return runSearch(args[1:], stdout)
	case "related":
		return runRelated(args[1:], stdout)
	case "sync":
		return runSync(args[1:], stdout, stderr)
	case "sync-chats":
		return runSyncChats(args[1:], stdout, stderr)
	case "sync-github":
		return runSyncGitHub(args[1:], stdout, stderr)
	case "save":
		return runSave(args[1:], stdout)
	case "show":
		return runShow(args[1:], stdout)
	case "list":
		return runList(args[1:], stdout)
	case "bench":
		return runBench(args[1:], stdout)
	case "brief":
		return runBrief(args[1:], stdout)
	case "instructions":
		return runInstructions(args[1:], stdout)
	case "learnings":
		return runLearnings(args[1:], stdin, stdout, stderr)
	case "resources":
		return runResources(args[1:], stdout)
	case "review":
		return runReview(args[1:], stdout)
	case "tutorial":
		return runTutorial(args[1:], stdout)
	case "project":
		return runProject(args[1:], stdout)
	case "eval":
		return runEval(args[1:], stdout)
	default:
		return fmt.Errorf("unknown command %q", args[0])
	}
}

func runSearch(args []string, stdout io.Writer) error {
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	fs := flag.NewFlagSet("search", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	project := fs.String("project", "", "filter to project")
	kind := fs.String("kind", "", "filter by record kind: note, doc, github, learning, or resource")
	typ := fs.String("type", "", "filter by document, note, learning category, GitHub item type, or resource")
	tag := fs.String("tag", "", "filter by derived tag, learning language, resource language or topic, or GitHub label")
	state := fs.String("state", "", "filter GitHub items by state (open, closed, merged, draft)")
	limit := fs.Int("k", 5, "maximum hits")
	rerank := fs.Bool("rerank", false, "rerank hits with cross-encoder")
	if err := fs.Parse(args); err != nil {
		return err
	}
	query := strings.TrimSpace(strings.Join(fs.Args(), " "))
	if query == "" {
		return errors.New("usage: krakozhia search [--project P] [--kind note|doc|github|learning|resource] [--type T] [--tag G] [--state S] [-k N] [--rerank] <query>")
	}

	projectsDir, err := ProjectsDir()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)
	resp, err := client.Search(context.Background(), server.SearchRequest{
		Form:       store.FormHybrid,
		Query:      truncateRunes(query, maxQueryRunes),
		Kind:       *kind,
		Project:    *project,
		Type:       *typ,
		Tag:        *tag,
		State:      *state,
		Limit:      *limit,
		DedupeDocs: true,
		Rerank:     *rerank,
	})
	if err != nil {
		return err
	}
	if len(resp.Hits) == 0 {
		_, err = fmt.Fprintln(stdout, "No matching records.")
		return err
	}
	for _, h := range resp.Hits {
		if _, err := fmt.Fprintln(stdout, formatPointer(h, projectsDir)); err != nil {
			return err
		}
		if snip := cleanText(truncateRunes(h.Snippet, searchSnippetRune)); snip != "" {
			if _, err := fmt.Fprintf(stdout, "  %s\n", snip); err != nil {
				return err
			}
		}
	}
	return nil
}

func runRelated(args []string, stdout io.Writer) error {
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	fs := flag.NewFlagSet("related", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	kind := fs.String("kind", "doc", "record kind: doc, note, github, learning, or resource")
	depth := fs.Int("depth", 2, "graph traversal depth (1-4)")
	limit := fs.Int("k", 5, "maximum semantic nearest neighbors")
	if err := fs.Parse(escapeLeadingDashID(args)); err != nil {
		return err
	}
	if fs.NArg() != 1 {
		return errors.New("usage: krakozhia related [--kind doc|note|github|learning|resource] [--depth N] [-k N] <id>")
	}

	client := NewClient(cfg.URL, cfg.Token)
	res, err := client.FindRelated(context.Background(), *kind, fs.Arg(0), *depth, *limit)
	if err != nil {
		return err
	}
	if _, err := fmt.Fprintf(stdout, "Related to %s %s\n", res.Kind, res.ID); err != nil {
		return err
	}
	if len(res.GraphLinks) == 0 && len(res.SemanticNeighbors) == 0 {
		_, err = fmt.Fprintln(stdout, "No related records.")
		return err
	}
	if len(res.GraphLinks) > 0 {
		if _, err := fmt.Fprintln(stdout, "Graph links:"); err != nil {
			return err
		}
		for _, r := range res.GraphLinks {
			title := cmp.Or(cleanText(r.Title), r.ID)
			if _, err := fmt.Fprintf(stdout, "- [hop %d %s %s] %s (%s %s)\n", r.Depth, r.Direction, r.Relation, title, r.Kind, r.ID); err != nil {
				return err
			}
		}
	}
	if len(res.SemanticNeighbors) > 0 {
		if _, err := fmt.Fprintln(stdout, "Semantic neighbors:"); err != nil {
			return err
		}
		for _, r := range res.SemanticNeighbors {
			title := cmp.Or(cleanText(r.Title), r.ID)
			dist := ""
			if r.Distance != nil {
				dist = fmt.Sprintf(" dist=%.3f", *r.Distance)
			}
			if _, err := fmt.Fprintf(stdout, "- [%s%s] %s (%s)\n", r.Kind, dist, title, r.ID); err != nil {
				return err
			}
		}
	}
	return nil
}

func runSync(args []string, stdout, stderr io.Writer) error {
	fs := flag.NewFlagSet("sync", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia sync")
	}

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
	for _, n := range notes {
		localByID[n.ID] = n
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

func runSyncGitHub(args []string, stdout, stderr io.Writer) error {
	if len(args) != 0 {
		return errors.New("usage: krakozhia sync-github")
	}
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)
	client.http.Timeout = 10 * time.Minute
	sum, err := client.SyncGitHub(context.Background())
	if err != nil {
		return err
	}
	for _, e := range sum.Errors {
		_, _ = fmt.Fprintln(stderr, "sync-github error:", e)
	}
	_, err = fmt.Fprintf(stdout, "sync-github: owners=%d repos=%d items=%d changed=%d errors=%d\n",
		sum.Owners, sum.ReposScanned, sum.ItemsUpserted, sum.ItemsChanged, len(sum.Errors))
	return err
}

func runSave(args []string, stdout io.Writer) error {
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	fs := flag.NewFlagSet("save", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	name := fs.String("name", "", "document name")
	docType := fs.String("type", "", "document type: spec, plan, report, guide, decision")
	project := fs.String("project", "", "project name (defaults to canonical repository name)")
	title := fs.String("title", "", "optional document title")
	agent := fs.String("agent", cfg.SourceAgent, "source agent name")
	expectedRev := fs.Int("expected-revision", 0, "optional optimistic revision precondition (0 requires new doc)")
	if err := fs.Parse(args); err != nil {
		return err
	}
	expectedRevSet := false
	fs.Visit(func(f *flag.Flag) {
		if f.Name == "expected-revision" {
			expectedRevSet = true
		}
	})
	if *name == "" || *docType == "" || fs.NArg() != 1 {
		return errors.New("usage: krakozhia save --name <name> --type <spec|plan|report|guide|decision> [--project P] [--title T] [--agent A] [--expected-revision N] <file>")
	}
	proj := strings.TrimSpace(*project)
	if proj == "" {
		cwd, err := os.Getwd()
		if err != nil {
			return err
		}
		homeDir, _ := os.UserHomeDir()
		proj = chats.ResolveProject(cwd, homeDir)
	}
	raw, err := os.ReadFile(fs.Arg(0))
	if err != nil {
		return err
	}

	req := server.SaveDocumentRequest{
		Project:     proj,
		Name:        *name,
		DocType:     *docType,
		Title:       *title,
		Content:     string(raw),
		SourceAgent: *agent,
	}
	if expectedRevSet {
		req.ExpectedRevision = new(*expectedRev)
	}
	client := NewClient(cfg.URL, cfg.Token)
	res, err := client.SaveDocument(context.Background(), req)
	if err != nil {
		return err
	}
	verb := "saved"
	if res.Unchanged {
		verb = "unchanged"
	}
	_, err = fmt.Fprintf(stdout, "%s %s rev=%d sections=%d\n", verb, res.ID, res.Revision, res.ChunkCount)
	return err
}

func runShow(args []string, stdout io.Writer) error {
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	fs := flag.NewFlagSet("show", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	rev := fs.Int("revision", 0, "document revision")
	isNote := fs.Bool("note", false, "fetch a memory note instead of a document")
	if err := fs.Parse(escapeLeadingDashID(args)); err != nil {
		return err
	}
	if fs.NArg() != 1 {
		return errors.New("usage: krakozhia show [--revision N] [--note] <id>")
	}

	client := NewClient(cfg.URL, cfg.Token)
	if *isNote {
		n, err := client.GetNote(context.Background(), fs.Arg(0))
		if err != nil {
			return err
		}
		if _, err := fmt.Fprint(stdout, n.Content); err != nil {
			return err
		}
		if !strings.HasSuffix(n.Content, "\n") {
			_, err = fmt.Fprintln(stdout)
			return err
		}
		return nil
	}
	res, err := client.GetDocument(context.Background(), fs.Arg(0), *rev)
	if err != nil {
		return err
	}
	if res.Kind == "chunk" && res.Chunk != nil {
		if res.Chunk.HeadingPath != "" {
			if _, err := fmt.Fprintf(stdout, "# %s\n\n", res.Chunk.HeadingPath); err != nil {
				return err
			}
		}
		_, err = fmt.Fprintln(stdout, res.Chunk.Content)
		return err
	}
	if res.Document != nil {
		if _, err := fmt.Fprint(stdout, res.Document.ContentMD); err != nil {
			return err
		}
		if !strings.HasSuffix(res.Document.ContentMD, "\n") {
			_, err = fmt.Fprintln(stdout)
			return err
		}
	}
	return nil
}

func runList(args []string, stdout io.Writer) error {
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	fs := flag.NewFlagSet("list", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	project := fs.String("project", "", "filter by project")
	docType := fs.String("type", "", "filter by document type")
	limit := fs.Int("k", 50, "maximum documents")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia list [--project P] [--type T] [-k N]")
	}

	client := NewClient(cfg.URL, cfg.Token)
	docs, err := client.ListDocuments(context.Background(), *project, *docType, *limit)
	if err != nil {
		return err
	}
	for _, d := range docs {
		if _, err := fmt.Fprintf(stdout, "%s\t%s\trev %d\t%s\t%s\n",
			d.ID, d.DocType, d.CurrentRevision, d.UpdatedAt.UTC().Format(time.DateOnly), d.Title); err != nil {
			return err
		}
	}
	return nil
}

func runBench(args []string, stdout io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: krakozhia bench <record|query|compare> [options]")
	}
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)

	switch args[0] {
	case "record":
		fs := flag.NewFlagSet("bench record", flag.ContinueOnError)
		fs.SetOutput(io.Discard)
		project := fs.String("project", "", "project name")
		suite := fs.String("suite", "", "suite name")
		metric := fs.String("metric", "", "metric name")
		value := fs.Float64("value", 0, "metric value")
		unit := fs.String("unit", "", "metric unit")
		baseline := fs.Int64("baseline", 0, "optional baseline benchmark ID")
		delta := fs.String("delta", "", "optional percent delta override")
		commit := fs.String("commit", "", "git commit SHA")
		branch := fs.String("branch", "", "git branch")
		env := fs.String("env", "", "environment name")
		status := fs.String("status", "info", "baseline, kept, reverted, or info")
		notes := fs.String("notes", "", "run context notes")
		docID := fs.String("doc", "", "related document ID")
		agent := fs.String("agent", cfg.SourceAgent, "source agent")
		if err := fs.Parse(args[1:]); err != nil {
			return err
		}
		if fs.NArg() != 0 || *project == "" || *suite == "" || *metric == "" || *unit == "" {
			return errors.New("usage: krakozhia bench record --project P --suite S --metric M --value V --unit U [options]")
		}
		in := store.RecordBenchmarkInput{
			Project:     *project,
			Suite:       *suite,
			Metric:      *metric,
			Value:       *value,
			Unit:        *unit,
			GitCommit:   *commit,
			Branch:      *branch,
			Environment: *env,
			Status:      *status,
			Notes:       *notes,
			SourceAgent: *agent,
		}
		if *baseline > 0 {
			in.BaselineID = new(*baseline)
		}
		if *delta != "" {
			d, err := strconv.ParseFloat(strings.TrimSpace(*delta), 64)
			if err != nil {
				return fmt.Errorf("invalid --delta %q: %w", *delta, err)
			}
			in.DeltaPct = new(d)
		}
		if *docID != "" {
			in.DocumentID = new(*docID)
		}
		b, err := client.RecordBenchmark(context.Background(), in)
		if err != nil {
			return err
		}
		deltaStr := "-"
		if b.DeltaPct != nil {
			deltaStr = fmt.Sprintf("%+.2f%%", *b.DeltaPct)
		}
		_, err = fmt.Fprintf(stdout, "id=%d project=%s suite=%s metric=%s value=%g %s delta=%s status=%s\n",
			b.ID, b.Project, b.Suite, b.Metric, b.Value, b.Unit, deltaStr, b.Status)
		return err

	case "query":
		fs := flag.NewFlagSet("bench query", flag.ContinueOnError)
		fs.SetOutput(io.Discard)
		project := fs.String("project", "", "project filter")
		suite := fs.String("suite", "", "suite filter")
		metric := fs.String("metric", "", "metric filter")
		branch := fs.String("branch", "", "branch filter")
		commit := fs.String("commit", "", "commit filter")
		status := fs.String("status", "", "status filter")
		latest := fs.Bool("latest", false, "latest run per project/suite/metric")
		limit := fs.Int("k", 50, "maximum rows")
		if err := fs.Parse(args[1:]); err != nil {
			return err
		}
		if fs.NArg() != 0 {
			return errors.New("usage: krakozhia bench query [--project P] [--suite S] [--metric M] [--branch B] [--commit C] [--status S] [--latest] [-k N]")
		}
		rows, err := client.QueryBenchmarks(context.Background(), store.BenchmarkFilter{
			Project:    *project,
			Suite:      *suite,
			Metric:     *metric,
			Branch:     *branch,
			GitCommit:  *commit,
			Status:     *status,
			LatestOnly: *latest,
			Limit:      *limit,
		})
		if err != nil {
			return err
		}
		return printBenchRows(stdout, rows)

	case "compare":
		fs := flag.NewFlagSet("bench compare", flag.ContinueOnError)
		fs.SetOutput(io.Discard)
		project := fs.String("project", "", "project name")
		suite := fs.String("suite", "", "suite name")
		metric := fs.String("metric", "", "metric name")
		limit := fs.Int("k", 50, "maximum rows")
		if err := fs.Parse(args[1:]); err != nil {
			return err
		}
		if fs.NArg() != 0 || *project == "" || *suite == "" || *metric == "" {
			return errors.New("usage: krakozhia bench compare --project P --suite S --metric M [-k N]")
		}
		rows, err := client.CompareBenchmarks(context.Background(), *project, *suite, *metric, *limit)
		if err != nil {
			return err
		}
		return printBenchRows(stdout, rows)

	default:
		return fmt.Errorf("unknown bench subcommand %q", args[0])
	}
}

func printBenchRows(stdout io.Writer, rows []store.Benchmark) error {
	for _, b := range rows {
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

func runBrief(args []string, stdout io.Writer) error {
	if len(args) != 1 {
		return errors.New("usage: krakozhia brief <project>")
	}
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)
	b, err := client.GetBrief(context.Background(), args[0])
	if err != nil {
		return err
	}
	if _, err := fmt.Fprint(stdout, b.BriefMD); err != nil {
		return err
	}
	if !strings.HasSuffix(b.BriefMD, "\n") {
		_, err = fmt.Fprintln(stdout)
		return err
	}
	return nil
}

func runInstructions(args []string, stdout io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: krakozhia instructions <push|pull|get> [options]")
	}
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)

	switch args[0] {
	case "push":
		fs := flag.NewFlagSet("instructions push", flag.ContinueOnError)
		fs.SetOutput(io.Discard)
		filePath := fs.String("file", "", "instructions file path (defaults to ~/.gemini/AGENTS.md)")
		agent := fs.String("agent", cfg.SourceAgent, "source agent name")
		if err := fs.Parse(args[1:]); err != nil {
			return err
		}
		target := strings.TrimSpace(*filePath)
		if target == "" && fs.NArg() == 1 {
			target = strings.TrimSpace(fs.Arg(0))
		} else if fs.NArg() > 1 || (target != "" && fs.NArg() > 0) {
			return errors.New("usage: krakozhia instructions push [--file PATH] [--agent A] [FILE]")
		}
		if target == "" {
			target, err = DefaultInstructionsPath()
			if err != nil {
				return err
			}
		}
		raw, err := os.ReadFile(target)
		if err != nil {
			return err
		}
		res, err := client.SaveGlobalInstructions(context.Background(), server.SaveGlobalInstructionsRequest{
			ContentMD:   string(raw),
			SourceAgent: *agent,
		})
		if err != nil {
			return err
		}
		verb := "saved"
		if res.Unchanged {
			verb = "unchanged"
		}
		_, err = fmt.Fprintf(stdout, "%s instructions rev=%d\n", verb, res.Revision)
		return err

	case "pull":
		fs := flag.NewFlagSet("instructions pull", flag.ContinueOnError)
		fs.SetOutput(io.Discard)
		filePath := fs.String("file", "", "destination path (defaults to ~/.gemini/AGENTS.md)")
		rev := fs.Int("revision", 0, "optional revision number (0 = latest)")
		if err := fs.Parse(args[1:]); err != nil {
			return err
		}
		target := strings.TrimSpace(*filePath)
		if target == "" && fs.NArg() == 1 {
			target = strings.TrimSpace(fs.Arg(0))
		} else if fs.NArg() > 1 || (target != "" && fs.NArg() > 0) {
			return errors.New("usage: krakozhia instructions pull [--file PATH] [--revision N] [FILE]")
		}
		if target == "" {
			target, err = DefaultInstructionsPath()
			if err != nil {
				return err
			}
		}
		gi, err := client.GetGlobalInstructions(context.Background(), *rev)
		if err != nil {
			return err
		}
		if err := writeFileAtomicFollowSymlink(target, []byte(gi.ContentMD), 0o644); err != nil {
			return err
		}
		_, err = fmt.Fprintf(stdout, "pulled instructions rev=%d to %s\n", gi.Revision, target)
		return err

	case "get":
		fs := flag.NewFlagSet("instructions get", flag.ContinueOnError)
		fs.SetOutput(io.Discard)
		rev := fs.Int("revision", 0, "optional revision number (0 = latest)")
		if err := fs.Parse(args[1:]); err != nil {
			return err
		}
		if fs.NArg() != 0 {
			return errors.New("usage: krakozhia instructions get [--revision N]")
		}
		gi, err := client.GetGlobalInstructions(context.Background(), *rev)
		if err != nil {
			return err
		}
		if _, err := fmt.Fprint(stdout, gi.ContentMD); err != nil {
			return err
		}
		if !strings.HasSuffix(gi.ContentMD, "\n") {
			_, err = fmt.Fprintln(stdout)
			return err
		}
		return nil

	default:
		return fmt.Errorf("unknown instructions subcommand %q", args[0])
	}
}

func runLearnings(args []string, stdin io.Reader, stdout, stderr io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: krakozhia learnings <list|save|approve|reject|project|languages|hook|delete> [options]")
	}
	if args[0] == "hook" {
		return runLearningsHook(args[1:], stdin, stdout)
	}
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)

	switch args[0] {
	case "list":
		fs := flag.NewFlagSet("learnings list", flag.ContinueOnError)
		fs.SetOutput(io.Discard)
		project := fs.String("project", "", "project filter: project name, general, or all")
		includeGeneral := fs.Bool("include-general", false, "include general learnings when filtering by project")
		languages := fs.String("languages", "", "language filter: comma-separated slugs, none, or all")
		includeAgnostic := fs.Bool("include-agnostic", false, "include language-agnostic learnings when filtering by languages")
		category := fs.String("category", "", "category filter")
		status := fs.String("status", "active", "status filter: active, candidate, promoted, archived, rejected, or all")
		limit := fs.Int("k", 100, "maximum entries")
		if err := fs.Parse(args[1:]); err != nil {
			return err
		}
		if fs.NArg() != 0 {
			return errors.New("usage: krakozhia learnings list [--project P|general|all] [--include-general] [--languages L1,L2|none|all] [--include-agnostic] [--category C] [--status active|candidate|promoted|archived|rejected|all] [-k N]")
		}
		rows, err := client.ListLearnings(context.Background(), ListLearningsOptions{
			Category:        *category,
			Status:          *status,
			Project:         *project,
			IncludeGeneral:  *includeGeneral,
			Languages:       *languages,
			IncludeAgnostic: *includeAgnostic,
			Limit:           *limit,
		})
		if err != nil {
			return err
		}
		for _, l := range rows {
			scope := cmp.Or(l.Project, "general")
			langSuffix := ""
			if len(l.Languages) > 0 {
				langSuffix = " langs=" + strings.Join(l.Languages, ",")
			}
			if _, err := fmt.Fprintf(stdout, "- [%s/%s%s] %s (%s, %s): %s\n",
				scope, l.Category, langSuffix, l.ID, l.Status, l.UpdatedAt.UTC().Format(time.DateOnly), l.Title); err != nil {
				return err
			}
			if body := strings.TrimSpace(l.Content); body != "" {
				if _, err := fmt.Fprintf(stdout, "  %s\n", body); err != nil {
					return err
				}
			}
			if ev := strings.TrimSpace(l.Evidence); ev != "" {
				if _, err := fmt.Fprintf(stdout, "  Evidence: %s\n", ev); err != nil {
					return err
				}
			}
		}
		return nil

	case "save":
		fs := flag.NewFlagSet("learnings save", flag.ContinueOnError)
		fs.SetOutput(io.Discard)
		id := fs.String("id", "", "learning slug ID")
		project := fs.String("project", "", "project name (empty or general applies to all projects)")
		languagesFlag := fs.String("languages", "", "comma-separated language slugs (empty applies to all languages)")
		category := fs.String("category", "", "category (for example style, discussion, workflow, engineering)")
		title := fs.String("title", "", "short human-readable title")
		content := fs.String("content", "", "learning content")
		filePath := fs.String("file", "", "read learning content from file")
		evidence := fs.String("evidence", "", "optional evidence or source")
		status := fs.String("status", "active", "active, candidate, promoted, archived, or rejected")
		agent := fs.String("agent", cfg.SourceAgent, "source agent name")
		if err := fs.Parse(args[1:]); err != nil {
			return err
		}
		if fs.NArg() != 0 {
			return errors.New("usage: krakozhia learnings save --id ID [--project P|general] [--languages L1,L2] --category CAT --title TITLE (--content TEXT | --file PATH) [--evidence TEXT] [--status S] [--agent A]")
		}
		if *content != "" && *filePath != "" {
			return errors.New("specify only one of --content or --file")
		}
		body := *content
		if *filePath != "" {
			raw, err := os.ReadFile(*filePath)
			if err != nil {
				return err
			}
			body = string(raw)
		}
		if strings.TrimSpace(*id) == "" || strings.TrimSpace(*category) == "" ||
			strings.TrimSpace(*title) == "" || strings.TrimSpace(body) == "" {
			return errors.New("usage: krakozhia learnings save --id ID [--project P|general] [--languages L1,L2] --category CAT --title TITLE (--content TEXT | --file PATH) [--evidence TEXT] [--status S] [--agent A]")
		}
		langs, err := store.ParseLearningLanguages(*languagesFlag)
		if err != nil {
			return err
		}
		l, err := client.SaveLearning(context.Background(), server.SaveLearningRequest{
			ID:          *id,
			Project:     *project,
			Languages:   langs,
			Category:    *category,
			Title:       *title,
			Content:     body,
			Evidence:    *evidence,
			Status:      store.LearningStatus(*status),
			SourceAgent: *agent,
		})
		if err != nil {
			return err
		}
		scope := cmp.Or(l.Project, "general")
		if _, err := fmt.Fprintf(stdout, "saved learning %s (%s, %s, %s)\n", l.ID, scope, l.Category, l.Status); err != nil {
			return err
		}
		if l.Warning != "" {
			if _, err := fmt.Fprintf(stderr, "warning: %s\n", l.Warning); err != nil {
				return err
			}
		}
		return nil

	case "approve":
		if len(args) != 2 || strings.TrimSpace(args[1]) == "" {
			return errors.New("usage: krakozhia learnings approve <id>")
		}
		l, err := client.UpdateLearningStatus(context.Background(), args[1], store.LearningStatusActive)
		if err != nil {
			return err
		}
		_, err = fmt.Fprintf(stdout, "approved learning %s (%s)\n", l.ID, l.Status)
		return err

	case "reject":
		if len(args) != 2 || strings.TrimSpace(args[1]) == "" {
			return errors.New("usage: krakozhia learnings reject <id>")
		}
		l, err := client.UpdateLearningStatus(context.Background(), args[1], store.LearningStatusRejected)
		if err != nil {
			return err
		}
		_, err = fmt.Fprintf(stdout, "rejected learning %s (%s)\n", l.ID, l.Status)
		return err

	case "project":
		if len(args) != 3 || strings.TrimSpace(args[1]) == "" || strings.TrimSpace(args[2]) == "" {
			return errors.New("usage: krakozhia learnings project <id> <project|general>")
		}
		l, err := client.UpdateLearningProject(context.Background(), args[1], args[2])
		if err != nil {
			return err
		}
		scope := cmp.Or(l.Project, "general")
		_, err = fmt.Fprintf(stdout, "updated learning %s (project=%s)\n", l.ID, scope)
		return err

	case "languages":
		if len(args) != 3 || strings.TrimSpace(args[1]) == "" || strings.TrimSpace(args[2]) == "" {
			return errors.New("usage: krakozhia learnings languages <id> <lang1,lang2|none>")
		}
		langs := []string{}
		if !strings.EqualFold(strings.TrimSpace(args[2]), "none") {
			var err error
			langs, err = store.ParseLearningLanguages(args[2])
			if err != nil {
				return err
			}
		}
		l, err := client.UpdateLearningLanguages(context.Background(), args[1], langs)
		if err != nil {
			return err
		}
		label := "none"
		if len(l.Languages) > 0 {
			label = strings.Join(l.Languages, ",")
		}
		_, err = fmt.Fprintf(stdout, "updated learning %s (languages=%s)\n", l.ID, label)
		return err

	case "delete":
		if len(args) != 2 || strings.TrimSpace(args[1]) == "" {
			return errors.New("usage: krakozhia learnings delete <id>")
		}
		if err := client.DeleteLearning(context.Background(), args[1]); err != nil {
			return err
		}
		_, err = fmt.Fprintf(stdout, "deleted learning %s\n", args[1])
		return err

	default:
		return fmt.Errorf("unknown learnings subcommand %q", args[0])
	}
}

func runProject(args []string, stdout io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: krakozhia project <merge|aliases|alias|unalias> [args]")
	}
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)

	switch args[0] {
	case "merge":
		if len(args) != 3 || strings.TrimSpace(args[1]) == "" || strings.TrimSpace(args[2]) == "" {
			return errors.New("usage: krakozhia project merge <from> <to>")
		}
		res, err := client.MergeProject(context.Background(), args[1], args[2])
		if err != nil {
			return err
		}
		if _, err := fmt.Fprintf(stdout,
			"merged %s -> %s (docs=%d dedup=%d roadmaps=%d notes=%d benches=%d chats=%d gh_repos=%d proj_repos=%d items=%d learnings=%d resources=%d reviews=%d jobs=%d)\n",
			res.From, res.To, res.DocumentsMoved, res.DocumentsDeduplicated, res.RoadmapsDropped,
			res.NotesMoved, res.BenchmarksMoved, res.ChatsMoved,
			res.GitHubReposMoved, res.ProjectReposMoved, res.GitHubItemsMoved, res.LearningsMoved, res.ResourcesMoved, res.ReviewsMoved, res.JobsMoved); err != nil {
			return err
		}
		for _, rn := range res.DocumentsRenamed {
			if _, err := fmt.Fprintf(stdout, "  renamed %s -> %s\n", rn.FromID, rn.ToID); err != nil {
				return err
			}
		}
		return nil

	case "aliases":
		if len(args) != 1 {
			return errors.New("usage: krakozhia project aliases")
		}
		aliases, err := client.ListProjectAliases(context.Background())
		if err != nil {
			return err
		}
		for _, a := range aliases {
			if _, err := fmt.Fprintf(stdout, "%s -> %s\n", a.Alias, a.Canonical); err != nil {
				return err
			}
		}
		return nil

	case "alias":
		if len(args) != 3 || strings.TrimSpace(args[1]) == "" || strings.TrimSpace(args[2]) == "" {
			return errors.New("usage: krakozhia project alias <alias> <canonical>")
		}
		pa, err := client.SetProjectAlias(context.Background(), args[1], args[2])
		if err != nil {
			return err
		}
		_, err = fmt.Fprintf(stdout, "aliased %s -> %s\n", pa.Alias, pa.Canonical)
		return err

	case "unalias":
		if len(args) != 2 || strings.TrimSpace(args[1]) == "" {
			return errors.New("usage: krakozhia project unalias <alias>")
		}
		if err := client.DeleteProjectAlias(context.Background(), args[1]); err != nil {
			return err
		}
		_, err = fmt.Fprintf(stdout, "removed alias %s\n", args[1])
		return err

	default:
		return fmt.Errorf("unknown project subcommand %q", args[0])
	}
}

func writeFileAtomicFollowSymlink(path string, data []byte, perm os.FileMode) error {
	target := path
	if info, err := os.Lstat(path); err == nil && info.Mode()&os.ModeSymlink != 0 {
		resolved, err := filepath.EvalSymlinks(path)
		if err == nil {
			target = resolved
		} else if errors.Is(err, os.ErrNotExist) {
			dest, rErr := os.Readlink(path)
			if rErr != nil {
				return rErr
			}
			if !filepath.IsAbs(dest) {
				dest = filepath.Join(filepath.Dir(path), dest)
			}
			target = dest
		} else {
			return err
		}
	}
	dir := filepath.Dir(target)
	if err := os.MkdirAll(dir, 0o755); err != nil {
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
	for id, n := range localByID {
		if failedIDs[id] {
			continue
		}
		m.Hashes[id] = n.ContentHash
	}
	for id, h := range retainDeletes {
		if _, exists := m.Hashes[id]; !exists {
			m.Hashes[id] = h
		}
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	raw, err := json.MarshalIndent(m, "", "  ")
	if err != nil {
		return err
	}
	return writeFileAtomic(path, append(raw, '\n'), 0o600)
}

// Note IDs for directories like /home/user begin with '-' and would be misparsed as flags by flag.FlagSet.
func escapeLeadingDashID(args []string) []string {
	out := make([]string, 0, len(args)+1)
	for i := 0; i < len(args); i++ {
		a := args[i]
		if a == "--" {
			out = append(out, args[i:]...)
			break
		}
		if strings.HasPrefix(a, "-") && strings.Contains(a, "/") {
			out = append(out, "--")
			out = append(out, args[i:]...)
			break
		}
		out = append(out, a)
	}
	return out
}
