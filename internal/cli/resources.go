package cli

import (
	"cmp"
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func runResources(args []string, stdout io.Writer) error {
	if len(args) == 0 {
		return errors.New("usage: krakozhia resources <list|get|save|delete> [options]")
	}
	cfg, err := LoadConfig()
	if err != nil {
		return err
	}
	client := NewClient(cfg.URL, cfg.Token)

	switch args[0] {
	case "list":
		return runResourcesList(client, args[1:], stdout)
	case "get":
		return runResourcesGet(client, args[1:], stdout)
	case "save":
		return runResourcesSave(client, cfg.SourceAgent, args[1:], stdout)
	case "delete":
		return runResourcesDelete(client, args[1:], stdout)
	default:
		return fmt.Errorf("unknown resources subcommand %q", args[0])
	}
}

func runResourcesList(client *Client, args []string, stdout io.Writer) error {
	fs := flag.NewFlagSet("resources list", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	project := fs.String("project", "", "project filter: project name, general, or all")
	includeGeneral := fs.Bool("include-general", false, "include general resources when filtering by project")
	languages := fs.String("languages", "", "language filter: comma-separated slugs, none, or all")
	includeAgnostic := fs.Bool("include-agnostic", false, "include language-agnostic resources when filtering by languages")
	topics := fs.String("topics", "", "comma-separated topic slugs")
	query := fs.String("q", "", "text search filter")
	limit := fs.Int("k", 100, "maximum entries")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia resources list [--project P|general|all] [--include-general] [--languages L1,L2|none|all] [--include-agnostic] [--topics T1,T2] [--q QUERY] [-k N]")
	}

	rows, err := client.ListResources(context.Background(), &ListResourcesOptions{
		Project:         *project,
		IncludeGeneral:  *includeGeneral,
		Languages:       *languages,
		IncludeAgnostic: *includeAgnostic,
		Topics:          *topics,
		Query:           *query,
		Limit:           *limit,
	})
	if err != nil {
		return err
	}
	if len(rows) == 0 {
		_, err = fmt.Fprintln(stdout, "No curated resources.")
		return err
	}
	for _, r := range rows {
		if err := printResourceSummary(stdout, &r); err != nil {
			return err
		}
	}
	return nil
}

func runResourcesGet(client *Client, args []string, stdout io.Writer) error {
	if len(args) != 1 || strings.TrimSpace(args[0]) == "" {
		return errors.New("usage: krakozhia resources get <id>")
	}
	r, err := client.GetResource(context.Background(), args[0])
	if err != nil {
		return err
	}
	scope := cmp.Or(r.Project, "general")
	if _, err := fmt.Fprintf(stdout, "%s (%s)\n", r.Title, r.ID); err != nil {
		return err
	}
	if _, err := fmt.Fprintf(stdout, "URL: %s\nScope: %s\n", r.URL, scope); err != nil {
		return err
	}
	if len(r.Languages) > 0 {
		if _, err := fmt.Fprintf(stdout, "Languages: %s\n", strings.Join(r.Languages, ", ")); err != nil {
			return err
		}
	}
	if len(r.Topics) > 0 {
		if _, err := fmt.Fprintf(stdout, "Topics: %s\n", strings.Join(r.Topics, ", ")); err != nil {
			return err
		}
	}
	if _, err := fmt.Fprintf(stdout, "When to read: %s\n", r.WhenToRead); err != nil {
		return err
	}
	if notes := strings.TrimSpace(r.Notes); notes != "" {
		if _, err := fmt.Fprintf(stdout, "Notes: %s\n", notes); err != nil {
			return err
		}
	}
	return nil
}

func runResourcesSave(client *Client, defaultAgent string, args []string, stdout io.Writer) error {
	fs := flag.NewFlagSet("resources save", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	id := fs.String("id", "", "resource slug ID")
	project := fs.String("project", "", "project name (empty or general applies to all projects)")
	languagesFlag := fs.String("languages", "", "comma-separated language slugs (empty applies to all languages)")
	topicsFlag := fs.String("topics", "", "comma-separated topic slugs")
	title := fs.String("title", "", "short human-readable title")
	rawURL := fs.String("url", "", "http or https URL")
	whenToRead := fs.String("when", "", "when an agent should read this resource")
	notes := fs.String("notes", "", "optional takeaways or section anchors")
	notesFile := fs.String("notes-file", "", "read optional notes from file")
	agent := fs.String("agent", defaultAgent, "source agent name")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia resources save --id SLUG --title TITLE --url URL --when TEXT [--project P|general] [--languages L1,L2] [--topics T1,T2] [--notes TEXT|--notes-file PATH] [--agent A]")
	}

	if *notes != "" && *notesFile != "" {
		return errors.New("use either --notes or --notes-file, not both")
	}
	notesBody := *notes
	if *notesFile != "" {
		raw, err := os.ReadFile(*notesFile)
		if err != nil {
			return err
		}
		notesBody = string(raw)
	}
	languages, err := store.ParseLearningLanguages(*languagesFlag)
	if err != nil {
		return err
	}
	topics, err := store.ParseResourceTopics(*topicsFlag)
	if err != nil {
		return err
	}
	in := store.SaveResourceInput{
		ID:          *id,
		Project:     *project,
		Languages:   languages,
		Topics:      topics,
		Title:       *title,
		URL:         *rawURL,
		WhenToRead:  *whenToRead,
		Notes:       notesBody,
		SourceAgent: *agent,
	}
	if err := store.ValidateResourceInput(&in); err != nil {
		return err
	}
	saved, err := client.SaveResource(context.Background(), &server.SaveResourceRequest{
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
	_, err = fmt.Fprintf(stdout, "saved resource %s (%s) %s\n", saved.ID, scope, saved.URL)
	return err
}

func runResourcesDelete(client *Client, args []string, stdout io.Writer) error {
	if len(args) != 1 || strings.TrimSpace(args[0]) == "" {
		return errors.New("usage: krakozhia resources delete <id>")
	}
	if err := client.DeleteResource(context.Background(), args[0]); err != nil {
		return err
	}
	_, err := fmt.Fprintf(stdout, "deleted resource %s\n", strings.TrimSpace(args[0]))
	return err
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
