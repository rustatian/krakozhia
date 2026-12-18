package kb

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/store"
)

// NewResourcesCmd builds the "resources" CLI command group.
func NewResourcesCmd(env *clibase.Env) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "resources",
		GroupID: clibase.GroupWriting,
		Short:   "Manage curated external references and documentation links",
		Long: `Manage curated reading resources (authoritative documentation, specifications, and guides) scoped by project, language, and topic.
SessionStart hooks inject matching resources alongside active learnings so agents know when to consult primary references.`,
		Example: `  krakozhia resources list --project rapira --include-general --languages rust --include-agnostic
  krakozhia resources get rust-perf-book-benchmarking
  krakozhia resources save --id go-memory-model --languages go --topics concurrency --title "The Go Memory Model" --url "https://go.dev/ref/mem" --when "Read before auditing lock-free Go code."`,
		RunE: clibase.RunCommandGroup,
	}

	cmd.AddCommand(
		newResourcesListCmd(env),
		newResourcesGetCmd(env),
		newResourcesSaveCmd(env),
		newResourcesDeleteCmd(env),
	)
	return cmd
}

func newResourcesListCmd(env *clibase.Env) *cobra.Command {
	var (
		project         string
		includeGeneral  bool
		languages       string
		includeAgnostic bool
		topics          string
		query           string
		limit           int
	)
	cmd := &cobra.Command{
		Use:   "list",
		Short: "List curated reading resources with optional filters",
		Long:  "List curated external resources filtered by project, languages, topics, or text query.",
		Example: `  krakozhia resources list --project krakozhia --include-general --languages go --include-agnostic
  krakozhia resources list --topics benchmarking,performance --q cachegrind -k 25`,
		Args: clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			rows, err := client.ListResources(context.Background(), &apiclient.ListResourcesOptions{
				Project:         project,
				IncludeGeneral:  includeGeneral,
				Languages:       languages,
				IncludeAgnostic: includeAgnostic,
				Topics:          topics,
				Query:           query,
				Limit:           limit,
			})
			if err != nil {
				return err
			}
			if len(rows) == 0 {
				_, err = fmt.Fprintln(env.Stdout, "No curated resources.")
				return err
			}
			for i := range rows {
				if err := printResourceSummary(env.Stdout, &rows[i]); err != nil {
					return err
				}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Project filter: project slug, general, or all")
	cmd.Flags().BoolVar(&includeGeneral, "include-general", false, "Include general resources when filtering by project")
	cmd.Flags().StringVar(&languages, "languages", "", "Language filter: comma-separated slugs, none, or all")
	cmd.Flags().BoolVar(&includeAgnostic, "include-agnostic", false, "Include language-agnostic resources when filtering by languages")
	cmd.Flags().StringVar(&topics, "topics", "", "Comma-separated topic slugs")
	cmd.Flags().StringVar(&query, "q", "", "Substring or text filter over title, URL, when-to-read, and notes")
	cmd.Flags().IntVarP(&limit, "limit", "k", 100, "Maximum number of resources to return")
	return cmd
}

func newResourcesGetCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "get <id>",
		Short:   "Display full metadata and notes for one curated resource",
		Long:    "Fetch and display a single curated resource by its slug ID.",
		Example: "  krakozhia resources get rust-perf-book-benchmarking",
		Args:    clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			r, err := client.GetResource(context.Background(), args[0])
			if err != nil {
				return err
			}
			scope := cmp.Or(r.Project, "general")
			if _, err := fmt.Fprintf(env.Stdout, "%s (%s)\n", r.Title, r.ID); err != nil {
				return err
			}
			if _, err := fmt.Fprintf(env.Stdout, "URL: %s\nScope: %s\n", r.URL, scope); err != nil {
				return err
			}
			if len(r.Languages) > 0 {
				if _, err := fmt.Fprintf(env.Stdout, "Languages: %s\n", strings.Join(r.Languages, ", ")); err != nil {
					return err
				}
			}
			if len(r.Topics) > 0 {
				if _, err := fmt.Fprintf(env.Stdout, "Topics: %s\n", strings.Join(r.Topics, ", ")); err != nil {
					return err
				}
			}
			if _, err := fmt.Fprintf(env.Stdout, "When to read: %s\n", r.WhenToRead); err != nil {
				return err
			}
			if notes := strings.TrimSpace(r.Notes); notes != "" {
				if _, err := fmt.Fprintf(env.Stdout, "Notes: %s\n", notes); err != nil {
					return err
				}
			}
			return nil
		},
	}
}

func newResourcesSaveCmd(env *clibase.Env) *cobra.Command {
	var (
		id            string
		project       string
		languagesFlag string
		topicsFlag    string
		title         string
		rawURL        string
		whenToRead    string
		notes         string
		notesFile     string
		agent         string
	)
	cmd := &cobra.Command{
		Use:   "save",
		Short: "Create or update a curated reading resource",
		Long: `Create or update a curated reading resource on the server.
Required flags: --id, --title, --url (http or https), and --when.
Optional notes can be provided inline with --notes or loaded from a file with --notes-file (mutually exclusive).`,
		Example: `  krakozhia resources save --id rust-perf-book-benchmarking --languages rust --topics benchmarking,performance --title "The Rust Performance Book: Benchmarking" --url "https://nnethercote.github.io/perf-book/benchmarking.html" --when "Read before writing or interpreting Rust benchmarks." --notes "Check instruction counts and cachegrind."`,
		Args:    clibase.NoArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			if notes != "" && notesFile != "" {
				return errors.New("use either --notes or --notes-file, not both")
			}
			notesBody := notes
			if notesFile != "" {
				raw, err := os.ReadFile(notesFile)
				if err != nil {
					return err
				}
				notesBody = string(raw)
			}
			languages, err := store.ParseLearningLanguages(languagesFlag)
			if err != nil {
				return err
			}
			topics, err := store.ParseResourceTopics(topicsFlag)
			if err != nil {
				return err
			}
			client, cfg, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			sourceAgent := agent
			if !c.Flags().Changed("agent") {
				sourceAgent = cfg.SourceAgent
			}
			in := store.SaveResourceInput{
				ID:          id,
				Project:     project,
				Languages:   languages,
				Topics:      topics,
				Title:       title,
				URL:         rawURL,
				WhenToRead:  whenToRead,
				Notes:       notesBody,
				SourceAgent: sourceAgent,
			}
			if err := store.ValidateResourceInput(&in); err != nil {
				return err
			}
			saved, err := client.SaveResource(context.Background(), &api.SaveResourceRequest{
				ID:          in.ID,
				Project:     in.Project,
				Languages:   in.Languages,
				Topics:      in.Topics,
				Title:       in.Title,
				URL:         in.URL,
				WhenToRead:  in.WhenToRead,
				Notes:       in.Notes,
				SourceAgent: in.SourceAgent,
			})
			if err != nil {
				return err
			}
			scope := cmp.Or(saved.Project, "general")
			_, err = fmt.Fprintf(env.Stdout, "saved resource %s (%s) %s\n", saved.ID, scope, saved.URL)
			return err
		},
	}
	cmd.Flags().StringVar(&id, "id", "", "Required resource slug ID")
	cmd.Flags().StringVar(&project, "project", "", "Project slug (empty or general applies to all projects)")
	cmd.Flags().StringVar(&languagesFlag, "languages", "", "Comma-separated language slugs (empty applies to all languages)")
	cmd.Flags().StringVar(&topicsFlag, "topics", "", "Comma-separated topic slugs (reserved words \"all\" and \"none\" are rejected)")
	cmd.Flags().StringVar(&title, "title", "", "Required short human-readable title")
	cmd.Flags().StringVar(&rawURL, "url", "", "Required http or https URL")
	cmd.Flags().StringVar(&whenToRead, "when", "", "Required trigger explaining when an agent should read this resource")
	cmd.Flags().StringVar(&notes, "notes", "", "Optional takeaways or section anchors (mutually exclusive with --notes-file)")
	cmd.Flags().StringVar(&notesFile, "notes-file", "", "Read optional notes from a file (mutually exclusive with --notes)")
	cmd.Flags().StringVar(&agent, "agent", "", "Source agent name (defaults to source_agent in config)")
	return cmd
}

func newResourcesDeleteCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "delete <id>",
		Short:   "Permanently delete a curated resource",
		Long:    "Delete a curated reading resource from the server by its slug ID.",
		Example: "  krakozhia resources delete obsolete-link",
		Args:    clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			if err := client.DeleteResource(context.Background(), args[0]); err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "deleted resource %s\n", strings.TrimSpace(args[0]))
			return err
		},
	}
}

func printResourceSummary(stdout io.Writer, r *store.Resource) error {
	scope := cmp.Or(r.Project, "general")
	var meta []string
	meta = append(meta, scope)
	if len(r.Languages) > 0 {
		meta = append(meta, "langs="+strings.Join(r.Languages, ","))
	}
	if len(r.Topics) > 0 {
		meta = append(meta, "topics="+strings.Join(r.Topics, ","))
	}
	if _, err := fmt.Fprintf(stdout, "- [%s] %s (%s): %s - %s\n",
		strings.Join(meta, "; "), r.ID, r.UpdatedAt.UTC().Format(time.DateOnly), r.Title, r.URL); err != nil {
		return err
	}
	if when := strings.TrimSpace(r.WhenToRead); when != "" {
		if _, err := fmt.Fprintf(stdout, "  When: %s\n", when); err != nil {
			return err
		}
	}
	if notes := strings.TrimSpace(r.Notes); notes != "" {
		if _, err := fmt.Fprintf(stdout, "  Notes: %s\n", notes); err != nil {
			return err
		}
	}
	return nil
}
