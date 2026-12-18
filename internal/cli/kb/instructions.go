package kb

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strings"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/safefs"
)

// NewInstructionsCmd builds the "instructions" CLI command group.
func NewInstructionsCmd(env *clibase.Env) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "instructions",
		GroupID: clibase.GroupWriting,
		Short:   "Push, pull, or read versioned global agent instructions (AGENTS.md)",
		Long: `Manage versioned global agent instructions stored in Krakozhia.
When no file path is passed to push or pull, uses KRAKOZHIA_INSTRUCTIONS_FILE or ~/.gemini/AGENTS.md.`,
		Example: `  krakozhia instructions get
  krakozhia instructions push
  krakozhia instructions pull --file ~/.gemini/AGENTS.md`,
		RunE: clibase.RunCommandGroup,
	}
	cmd.AddCommand(
		newInstructionsPushCmd(env),
		newInstructionsPullCmd(env),
		newInstructionsGetCmd(env),
	)
	return cmd
}

func newInstructionsPushCmd(env *clibase.Env) *cobra.Command {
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
			client, cfg, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			sourceAgent := agent
			if !c.Flags().Changed("agent") {
				sourceAgent = cfg.SourceAgent
			}
			res, err := client.SaveGlobalInstructions(context.Background(), api.SaveGlobalInstructionsRequest{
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
			_, err = fmt.Fprintf(env.Stdout, "%s instructions rev=%d\n", verb, res.Revision)
			return err
		},
	}
	cmd.Flags().StringVar(&filePath, "file", "", "Source instructions file path (defaults to KRAKOZHIA_INSTRUCTIONS_FILE or ~/.gemini/AGENTS.md)")
	cmd.Flags().StringVar(&agent, "agent", "", "Source agent name (defaults to source_agent in config)")
	return cmd
}

func newInstructionsPullCmd(env *clibase.Env) *cobra.Command {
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
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			gi, err := client.GetGlobalInstructions(context.Background(), rev)
			if err != nil {
				return err
			}
			if err := safefs.WriteFileAtomicFollowSymlink(target, []byte(gi.ContentMD), 0o644); err != nil {
				return err
			}
			_, err = fmt.Fprintf(env.Stdout, "pulled instructions rev=%d to %s\n", gi.Revision, target)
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
	return clibase.DefaultInstructionsPath()
}

func newInstructionsGetCmd(env *clibase.Env) *cobra.Command {
	var rev int
	cmd := &cobra.Command{
		Use:     "get",
		Short:   "Print global agent instructions to stdout",
		Long:    "Fetch and print the stored global instructions Markdown without modifying local files.",
		Example: "  krakozhia instructions get\n  krakozhia instructions get --revision 3",
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			gi, err := client.GetGlobalInstructions(context.Background(), rev)
			if err != nil {
				return err
			}
			if _, err := fmt.Fprint(env.Stdout, gi.ContentMD); err != nil {
				return err
			}
			if !strings.HasSuffix(gi.ContentMD, "\n") {
				_, err = fmt.Fprintln(env.Stdout)
				return err
			}
			return nil
		},
	}
	cmd.Flags().IntVar(&rev, "revision", 0, "Optional revision number (0 fetches the latest revision)")
	return cmd
}
