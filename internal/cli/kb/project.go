package kb

import (
	"context"
	"fmt"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/cli/clibase"
)

// NewProjectCmd builds the "project" CLI command group.
func NewProjectCmd(env *clibase.Env) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "project",
		GroupID: clibase.GroupOps,
		Short:   "Merge duplicate projects and manage canonical project aliases",
		Long: `Consolidate records across duplicate or legacy project slugs and maintain canonical project aliases.
Leading-dash legacy Claude folder slugs (such as -home-user-projects-rapira-core) are accepted directly without needing "--".`,
		Example: `  krakozhia project merge core rapira
  krakozhia project merge -home-user-projects-rapira-core rapira
  krakozhia project aliases
  krakozhia project alias rapira-core rapira
  krakozhia project unalias rapira-core`,
		RunE: clibase.RunCommandGroup,
	}
	cmd.AddCommand(
		newProjectMergeCmd(env),
		newProjectAliasesCmd(env),
		newProjectAliasCmd(env),
		newProjectUnaliasCmd(env),
	)
	return cmd
}

func newProjectMergeCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "merge <from> <to>",
		Short:   "Move all records from one project slug into another",
		Long:    "Merge documents, notes, benchmarks, chats, GitHub repos and items, learnings, resources, reviews, tutorials, and jobs from <from> into <to>, and register <from> as an alias for <to>.",
		Example: "  krakozhia project merge core rapira\n  krakozhia project merge -home-user-projects-rapira-core rapira",
		Args:    clibase.ExactArgsUsage(2),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			res, err := client.MergeProject(context.Background(), args[0], args[1])
			if err != nil {
				return err
			}
			if _, err := fmt.Fprintf(env.Stdout,
				"merged %s -> %s (docs=%d dedup=%d notes=%d benches=%d chats=%d gh_repos=%d proj_repos=%d items=%d learnings=%d resources=%d reviews=%d jobs=%d)\n",
				res.From, res.To, res.DocumentsMoved, res.DocumentsDeduplicated,
				res.NotesMoved, res.BenchmarksMoved, res.ChatsMoved,
				res.GitHubReposMoved, res.ProjectReposMoved, res.GitHubItemsMoved, res.LearningsMoved, res.ResourcesMoved, res.ReviewsMoved, res.JobsMoved); err != nil {
				return err
			}
			for _, rn := range res.DocumentsRenamed {
				if _, err := fmt.Fprintf(env.Stdout, "  renamed %s -> %s\n", rn.FromID, rn.ToID); err != nil {
					return err
				}
			}
			return nil
		},
	}
}

func newProjectAliasesCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "aliases",
		Short:   "List configured project name aliases",
		Long:    "List all configured alias -> canonical project mappings stored on the server.",
		Example: "  krakozhia project aliases",
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			aliases, err := client.ListProjectAliases(context.Background())
			if err != nil {
				return err
			}
			for _, a := range aliases {
				if _, err := fmt.Fprintf(env.Stdout, "%s -> %s\n", a.Alias, a.Canonical); err != nil {
					return err
				}
			}
			return nil
		},
	}
}

func newProjectAliasCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "alias <alias> <canonical>",
		Short:   "Map an alias project slug to a canonical project name",
		Long:    "Create or update a project alias so future writes and queries for <alias> resolve to <canonical>.",
		Example: "  krakozhia project alias rapira-core rapira",
		Args:    clibase.ExactArgsUsage(2),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			pa, err := client.SetProjectAlias(context.Background(), args[0], args[1])
			if err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "aliased %s -> %s\n", pa.Alias, pa.Canonical)
			return err
		},
	}
}

func newProjectUnaliasCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "unalias <alias>",
		Short:   "Remove a configured project alias",
		Long:    "Delete a project alias mapping from the server.",
		Example: "  krakozhia project unalias rapira-core",
		Args:    clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			if err := client.DeleteProjectAlias(context.Background(), args[0]); err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "removed alias %s\n", args[0])
			return err
		},
	}
}
