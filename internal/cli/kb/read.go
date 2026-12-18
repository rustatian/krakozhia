// Package kb implements knowledge base reading, writing, curation, and maintenance CLI commands.
package kb

import (
	"cmp"
	"context"
	"fmt"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/store"
)

const searchSnippetRune = 500

// NewSearchCmd builds the "search" CLI command.
func NewSearchCmd(env *clibase.Env) *cobra.Command {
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
		GroupID: clibase.GroupReading,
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
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			projectsDir, err := clibase.ProjectsDir()
			if err != nil {
				return err
			}
			resp, err := client.Search(context.Background(), api.SearchRequest{
				Form:       store.FormHybrid,
				Query:      clibase.TruncateRunes(query, clibase.MaxQueryRunes),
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
				_, err = fmt.Fprintln(env.Stdout, "No matching records.")
				return err
			}
			for i := range resp.Hits {
				h := &resp.Hits[i]
				if _, err := fmt.Fprintln(env.Stdout, clibase.FormatPointer(*h, projectsDir)); err != nil {
					return err
				}
				if snip := clibase.CleanText(clibase.TruncateRunes(h.Snippet, searchSnippetRune)); snip != "" {
					if _, err := fmt.Fprintf(env.Stdout, "  %s\n", snip); err != nil {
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

// NewShowCmd builds the "show" CLI command.
func NewShowCmd(env *clibase.Env) *cobra.Command {
	var (
		rev    int
		isNote bool
	)
	cmd := &cobra.Command{
		Use:     "show <id>",
		GroupID: clibase.GroupReading,
		Short:   "Display a document, document section, or memory note by ID",
		Long: `Fetch and print a full document (<project>/<name>), a specific document section (<project>/<name>#<index>), or a memory note (with --note).
Leading-dash Claude memory note IDs (such as -home-user-repo/memory-note) are accepted directly without needing "--".`,
		Example: `  krakozhia show krakozhia/architecture
  krakozhia show --revision 2 krakozhia/architecture
  krakozhia show krakozhia/architecture#3
  krakozhia show --note -home-user-repo/memory-note`,
		Args: clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			if isNote {
				n, err := client.GetNote(context.Background(), args[0])
				if err != nil {
					return err
				}
				if _, err := fmt.Fprint(env.Stdout, n.Content); err != nil {
					return err
				}
				if !strings.HasSuffix(n.Content, "\n") {
					_, err = fmt.Fprintln(env.Stdout)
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
					if _, err := fmt.Fprintf(env.Stdout, "# %s\n\n", res.Chunk.HeadingPath); err != nil {
						return err
					}
				}
				_, err = fmt.Fprintln(env.Stdout, res.Chunk.Content)
				return err
			}
			if res.Document != nil {
				if _, err := fmt.Fprint(env.Stdout, res.Document.ContentMD); err != nil {
					return err
				}
				if !strings.HasSuffix(res.Document.ContentMD, "\n") {
					_, err = fmt.Fprintln(env.Stdout)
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

// NewListCmd builds the "list" CLI command.
func NewListCmd(env *clibase.Env) *cobra.Command {
	var (
		project string
		docType string
		limit   int
	)
	cmd := &cobra.Command{
		Use:     "list",
		GroupID: clibase.GroupReading,
		Short:   "List stored documents with optional project and type filters",
		Long:    "List versioned Markdown documents stored in Krakozhia, printing ID, type, current revision, date, and title.",
		Example: `  krakozhia list --project krakozhia
  krakozhia list --project general --type guide -k 20`,
		Args: clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			docs, err := client.ListDocuments(context.Background(), project, docType, limit)
			if err != nil {
				return err
			}
			for i := range docs {
				d := &docs[i]
				if _, err := fmt.Fprintf(env.Stdout, "%s\t%s\trev %d\t%s\t%s\n",
					d.ID, d.DocType, d.CurrentRevision, d.UpdatedAt.UTC().Format(time.DateOnly), d.Title); err != nil {
					return err
				}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Filter by project slug")
	cmd.Flags().StringVar(&docType, "type", "", "Filter by document type (for example spec, plan, report, guide, or decision)")
	cmd.Flags().IntVarP(&limit, "limit", "k", 50, "Maximum number of documents to return")
	return cmd
}

// NewRelatedCmd builds the "related" CLI command.
func NewRelatedCmd(env *clibase.Env) *cobra.Command {
	var (
		kind  string
		depth int
		limit int
	)
	cmd := &cobra.Command{
		Use:     "related <id>",
		GroupID: clibase.GroupReading,
		Short:   "Find graph links and semantic neighbors for a record",
		Long: `Traverse multi-hop explicit knowledge graph links and compute semantic nearest neighbors for a document, note, GitHub item, learning, or resource.
Leading-dash memory note IDs (such as -home-user-repo/memory-note) are accepted directly.`,
		Example: `  krakozhia related krakozhia/architecture
  krakozhia related --kind note --depth 3 -k 10 -home-user-repo/memory-note`,
		Args: clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			res, err := client.FindRelated(context.Background(), kind, args[0], depth, limit)
			if err != nil {
				return err
			}
			if _, err := fmt.Fprintf(env.Stdout, "Related to %s %s\n", res.Kind, res.ID); err != nil {
				return err
			}
			if len(res.GraphLinks) == 0 && len(res.SemanticNeighbors) == 0 {
				_, err = fmt.Fprintln(env.Stdout, "No related records.")
				return err
			}
			if len(res.GraphLinks) > 0 {
				if _, err := fmt.Fprintln(env.Stdout, "Graph links:"); err != nil {
					return err
				}
				for i := range res.GraphLinks {
					r := &res.GraphLinks[i]
					title := cmp.Or(clibase.CleanText(r.Title), r.ID)
					if _, err := fmt.Fprintf(env.Stdout, "- [hop %d %s %s] %s (%s %s)\n", r.Depth, r.Direction, r.Relation, title, r.Kind, r.ID); err != nil {
						return err
					}
				}
			}
			if len(res.SemanticNeighbors) > 0 {
				if _, err := fmt.Fprintln(env.Stdout, "Semantic neighbors:"); err != nil {
					return err
				}
				for i := range res.SemanticNeighbors {
					r := &res.SemanticNeighbors[i]
					title := cmp.Or(clibase.CleanText(r.Title), r.ID)
					dist := ""
					if r.Distance != nil {
						dist = fmt.Sprintf(" dist=%.3f", *r.Distance)
					}
					if _, err := fmt.Fprintf(env.Stdout, "- [%s%s] %s (%s)\n", r.Kind, dist, title, r.ID); err != nil {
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
