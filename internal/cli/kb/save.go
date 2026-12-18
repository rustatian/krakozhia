package kb

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strings"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
)

// NewSaveCmd builds the "save" CLI command.
func NewSaveCmd(env *clibase.Env) *cobra.Command {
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
		GroupID: clibase.GroupWriting,
		Short:   "Save a Markdown file as a versioned document",
		Long: `Read a local Markdown file, secret-scan its content on the server, and create or update a versioned document (<project>/<name>).
Required flags: --name and --type (spec, plan, report, guide, or decision).
When --project is omitted, resolves the canonical repository name from the current working directory.
Pass --expected-revision for optimistic concurrency control (0 requires creating a brand-new document).`,
		Example: `  krakozhia save --name cobra-cli-spec --type spec --project krakozhia ./spec.md
  krakozhia save --name review-guide --type guide --project general --expected-revision 2 ./guide.md`,
		Args: clibase.ExactArgsUsage(1),
		RunE: func(c *cobra.Command, args []string) error {
			if name == "" || docType == "" {
				return errors.New("usage: krakozhia save --name <name> --type <spec|plan|report|guide|decision> [--project P] [--title T] [--agent A] [--expected-revision N] <file>")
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

			req := api.SaveDocumentRequest{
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
			_, err = fmt.Fprintf(env.Stdout, "%s %s rev=%d sections=%d\n", verb, res.ID, res.Revision, res.ChunkCount)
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
