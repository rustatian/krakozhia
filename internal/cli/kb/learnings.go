package kb

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"os"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/store"
)

// NewLearningsCmd builds the "learnings" CLI command group.
func NewLearningsCmd(env *clibase.Env, extra ...*cobra.Command) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "learnings",
		GroupID: clibase.GroupWriting,
		Short:   "Manage durable rules, preferences, and session hook injection",
		Long: `Manage long-lived coding style, engineering, workflow, and collaboration rules stored in Krakozhia.

Learnings Policy:
- Store only durable rules that stay valid across future tasks and releases.
- Do not store one-off tasks, PR checklists, release holds, feature design choices, or session handoffs; save those as documents ("krakozhia save") or notes instead.
- Keep each learning concise (under 600 characters); store longer procedures in a guide document and keep the learning as a short pointer.
- Never duplicate a rule under multiple project slugs; use "--project general" (with "--languages" when language-specific) for cross-repo rules.
- When saving a learning as an agent, pass "--status candidate" unless the user explicitly asks to activate it directly.`,
		Example: `  krakozhia learnings list --project krakozhia --include-general --languages go --include-agnostic
  krakozhia learnings save --id prefer-switch --project general --languages go --category style --title "Prefer switch over if-else" --content "Use switch statements with a default block for dispatch." --status candidate
  krakozhia learnings approve prefer-switch
  krakozhia learnings hook --format text --dir .`,
		RunE: clibase.RunCommandGroup,
	}

	cmd.AddCommand(
		newLearningsListCmd(env),
		newLearningsSaveCmd(env),
		newLearningsApproveCmd(env),
		newLearningsRejectCmd(env),
		newLearningsProjectCmd(env),
		newLearningsLanguagesCmd(env),
		newLearningsDeleteCmd(env),
	)
	cmd.AddCommand(extra...)
	return cmd
}

func newLearningsListCmd(env *clibase.Env) *cobra.Command {
	var (
		project         string
		includeGeneral  bool
		languages       string
		includeAgnostic bool
		category        string
		status          string
		limit           int
	)
	cmd := &cobra.Command{
		Use:   "list",
		Short: "List stored learnings with project, language, category, and status filters",
		Long: `List stored collaboration and engineering learnings from the server.
Combine --project with --include-general and --languages with --include-agnostic to load the same scoped rule set that SessionStart hooks inject.`,
		Example: `  krakozhia learnings list --project krakozhia --include-general --languages go --include-agnostic
  krakozhia learnings list --status candidate -k 50
  krakozhia learnings list --project general --languages none`,
		Args: clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			rows, err := client.ListLearnings(context.Background(), apiclient.ListLearningsOptions{
				Category:        category,
				Status:          status,
				Project:         project,
				IncludeGeneral:  includeGeneral,
				Languages:       languages,
				IncludeAgnostic: includeAgnostic,
				Limit:           limit,
			})
			if err != nil {
				return err
			}
			for i := range rows {
				l := &rows[i]
				scope := cmp.Or(l.Project, "general")
				langSuffix := ""
				if len(l.Languages) > 0 {
					langSuffix = " langs=" + strings.Join(l.Languages, ",")
				}
				if _, err := fmt.Fprintf(env.Stdout, "- [%s/%s%s] %s (%s, %s): %s\n",
					scope, l.Category, langSuffix, l.ID, l.Status, l.UpdatedAt.UTC().Format(time.DateOnly), l.Title); err != nil {
					return err
				}
				if body := strings.TrimSpace(l.Content); body != "" {
					if _, err := fmt.Fprintf(env.Stdout, "  %s\n", body); err != nil {
						return err
					}
				}
				if ev := strings.TrimSpace(l.Evidence); ev != "" {
					if _, err := fmt.Fprintf(env.Stdout, "  Evidence: %s\n", ev); err != nil {
						return err
					}
				}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Project filter: project slug, general, or all")
	cmd.Flags().BoolVar(&includeGeneral, "include-general", false, "Include general learnings when filtering by project")
	cmd.Flags().StringVar(&languages, "languages", "", "Language filter: comma-separated slugs, none, or all")
	cmd.Flags().BoolVar(&includeAgnostic, "include-agnostic", false, "Include language-agnostic learnings when filtering by languages")
	cmd.Flags().StringVar(&category, "category", "", "Filter by category: style, discussion, workflow, engineering, or communication")
	cmd.Flags().StringVar(&status, "status", "active", "Status filter: active, candidate, promoted, archived, rejected, or all")
	cmd.Flags().IntVarP(&limit, "limit", "k", 100, "Maximum number of learnings to return")
	return cmd
}

func newLearningsSaveCmd(env *clibase.Env) *cobra.Command {
	var (
		id            string
		project       string
		languagesFlag string
		category      string
		title         string
		content       string
		filePath      string
		evidence      string
		status        string
		agent         string
	)
	cmd := &cobra.Command{
		Use:   "save",
		Short: "Create or update a learning rule",
		Long: `Create or update a learning entry on the server.
Required flags: --id, --category, --title, and exactly one of --content or --file.
Agents should pass --status candidate unless the user explicitly asks to save an active learning directly.`,
		Example: `  krakozhia learnings save --id prefer-switch --project general --languages go --category style --title "Prefer switch over if-else" --content "Use switch statements with a default block." --status candidate
  krakozhia learnings save --id deploy-rule --project krakozhia --category workflow --title "Wait for image build" --file rule.txt --evidence "PR #42"`,
		Args: clibase.NoArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			if content != "" && filePath != "" {
				return errors.New("specify only one of --content or --file")
			}
			body := content
			if filePath != "" {
				raw, err := os.ReadFile(filePath)
				if err != nil {
					return err
				}
				body = string(raw)
			}
			if strings.TrimSpace(id) == "" || strings.TrimSpace(category) == "" ||
				strings.TrimSpace(title) == "" || strings.TrimSpace(body) == "" {
				return errors.New("usage: krakozhia learnings save --id ID [--project P|general] [--languages L1,L2] --category CAT --title TITLE (--content TEXT | --file PATH) [--evidence TEXT] [--status S] [--agent A]")
			}
			langs, err := store.ParseLearningLanguages(languagesFlag)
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
			l, err := client.SaveLearning(context.Background(), api.SaveLearningRequest{
				ID:          id,
				Project:     project,
				Languages:   langs,
				Category:    category,
				Title:       title,
				Content:     body,
				Evidence:    evidence,
				Status:      store.LearningStatus(status),
				SourceAgent: sourceAgent,
			})
			if err != nil {
				return err
			}
			scope := cmp.Or(l.Project, "general")
			if _, err := fmt.Fprintf(env.Stdout, "saved learning %s (%s, %s, %s)\n", l.ID, scope, l.Category, l.Status); err != nil {
				return err
			}
			if l.Warning != "" {
				if _, err := fmt.Fprintf(env.Stderr, "warning: %s\n", l.Warning); err != nil {
					return err
				}
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&id, "id", "", "Required learning slug ID (for example prefer-switch-over-if-else)")
	cmd.Flags().StringVar(&project, "project", "", "Project slug (empty or general applies to all projects)")
	cmd.Flags().StringVar(&languagesFlag, "languages", "", "Comma-separated language slugs (empty applies to all languages)")
	cmd.Flags().StringVar(&category, "category", "", "Required category: style, discussion, workflow, engineering, or communication")
	cmd.Flags().StringVar(&title, "title", "", "Required short human-readable title")
	cmd.Flags().StringVar(&content, "content", "", "Learning rule text (mutually exclusive with --file)")
	cmd.Flags().StringVar(&filePath, "file", "", "Read learning rule text from a file (mutually exclusive with --content)")
	cmd.Flags().StringVar(&evidence, "evidence", "", "Optional source, PR, or reason for the learning")
	cmd.Flags().StringVar(&status, "status", "active", "Learning status: active, candidate, promoted, archived, or rejected")
	cmd.Flags().StringVar(&agent, "agent", "", "Source agent name (defaults to source_agent in config)")
	return cmd
}

func newLearningsApproveCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "approve <id>",
		Short:   "Set a learning status to active",
		Long:    "Approve a candidate or inactive learning by setting its status to active.",
		Example: "  krakozhia learnings approve prefer-switch-over-if-else",
		Args:    clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			l, err := client.UpdateLearningStatus(context.Background(), args[0], store.LearningStatusActive)
			if err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "approved learning %s (%s)\n", l.ID, l.Status)
			return err
		},
	}
}

func newLearningsRejectCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "reject <id>",
		Short:   "Set a learning status to rejected",
		Long:    "Reject a learning by setting its status to rejected so hooks and queries exclude it.",
		Example: "  krakozhia learnings reject noisy-candidate",
		Args:    clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			l, err := client.UpdateLearningStatus(context.Background(), args[0], store.LearningStatusRejected)
			if err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "rejected learning %s (%s)\n", l.ID, l.Status)
			return err
		},
	}
}

func newLearningsProjectCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "project <id> <project|general>",
		Short:   "Reassign a learning to a project or general scope",
		Long:    "Update the project scope of a learning. Pass a short repository slug or \"general\" for cross-repository rules.",
		Example: "  krakozhia learnings project prefer-switch general",
		Args:    clibase.ExactArgsUsage(2),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			l, err := client.UpdateLearningProject(context.Background(), args[0], args[1])
			if err != nil {
				return err
			}
			scope := cmp.Or(l.Project, "general")
			_, err = fmt.Fprintf(env.Stdout, "updated learning %s (project=%s)\n", l.ID, scope)
			return err
		},
	}
}

func newLearningsLanguagesCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "languages <id> <lang1,lang2|none>",
		Short:   "Set or clear the language scope of a learning",
		Long:    "Update the language tags of a learning. Pass a comma-separated list of language slugs (for example go,rust) or \"none\" to make the learning language-agnostic.",
		Example: "  krakozhia learnings languages prefer-switch go\n  krakozhia learnings languages prefer-switch none",
		Args:    clibase.ExactArgsUsage(2),
		RunE: func(_ *cobra.Command, args []string) error {
			langs := []string{}
			if !strings.EqualFold(strings.TrimSpace(args[1]), "none") {
				var err error
				langs, err = store.ParseLearningLanguages(args[1])
				if err != nil {
					return err
				}
			}
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			l, err := client.UpdateLearningLanguages(context.Background(), args[0], langs)
			if err != nil {
				return err
			}
			label := "none"
			if len(l.Languages) > 0 {
				label = strings.Join(l.Languages, ",")
			}
			_, err = fmt.Fprintf(env.Stdout, "updated learning %s (languages=%s)\n", l.ID, label)
			return err
		},
	}
}

func newLearningsDeleteCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:     "delete <id>",
		Short:   "Permanently delete a learning",
		Long:    "Delete a learning entry from the server by its slug ID.",
		Example: "  krakozhia learnings delete obsolete-rule",
		Args:    clibase.ExactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			if err := client.DeleteLearning(context.Background(), args[0]); err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "deleted learning %s\n", args[0])
			return err
		},
	}
}
