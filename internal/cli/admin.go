package cli

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"net/http"
	"strings"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/server"
)

var defaultReembedTargets = []server.ReembedTarget{
	server.ReembedTargetChunks,
	server.ReembedTargetNotes,
	server.ReembedTargetGitHub,
	server.ReembedTargetLearnings,
	server.ReembedTargetResources,
}

func newAdminCmd(env *cliEnv) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "admin",
		GroupID: groupOps,
		Short:   "Run knowledge base maintenance operations",
		Long:    "Run authenticated maintenance operations against the krakozhia server.",
		RunE:    runCommandGroup,
	}
	cmd.AddCommand(newAdminReembedCmd(env))
	return cmd
}

func newAdminReembedCmd(env *cliEnv) *cobra.Command {
	var (
		target    string
		afterID   string
		batchSize int
	)
	cmd := &cobra.Command{
		Use:   "reembed",
		Short: "Recompute vector embeddings with the active embedding model",
		Long: `Recompute vector embeddings across chunks, notes, embedded GitHub items, learnings, and curated resources using the server's active embedding model, then reset the global rule vector cache.
By default all five tables are processed in cursor-paginated batches.`,
		Example: `  # Backfill every vector table after an embedding model upgrade
  krakozhia admin reembed

  # Backfill only document chunks with a custom batch size
  krakozhia admin reembed --target chunks --batch-size 64`,
		Args: noArgsUsage,
		RunE: func(cmd *cobra.Command, _ []string) error {
			targets, err := resolveReembedTargets(target, afterID)
			if err != nil {
				return err
			}
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			ctx := cmp.Or(cmd.Context(), context.Background())

			for _, t := range targets {
				cursor := strings.TrimSpace(afterID)
				var processed, updated int
				for {
					resp, err := client.Reembed(ctx, server.ReembedRequest{
						Target:    t,
						AfterID:   cursor,
						BatchSize: batchSize,
					})
					if err != nil {
						return fmt.Errorf("reembed %s (after %q): %w", t, cursor, err)
					}
					if len(resp.Results) == 0 {
						break
					}
					page := resp.Results[0]
					processed += page.Processed
					updated += page.Updated
					if page.Done || page.NextAfterID == "" || page.NextAfterID == cursor {
						break
					}
					cursor = page.NextAfterID
				}
				_, _ = fmt.Fprintf(env.stdout, "%s: processed=%d updated=%d\n", t, processed, updated)
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&target, "target", "", "Single table to backfill: chunks, notes, github, learnings, or resources")
	cmd.Flags().StringVar(&afterID, "after", "", "Resume cursor ID when --target is set")
	cmd.Flags().IntVar(&batchSize, "batch-size", 32, "Rows to embed per server request (1-128)")
	return cmd
}

func resolveReembedTargets(rawTarget, rawAfter string) ([]server.ReembedTarget, error) {
	trimmed := strings.ToLower(strings.TrimSpace(rawTarget))
	if trimmed == "" {
		if strings.TrimSpace(rawAfter) != "" {
			return nil, errors.New("--after requires --target")
		}
		return defaultReembedTargets, nil
	}
	t := server.ReembedTarget(trimmed)
	switch t {
	case server.ReembedTargetChunks, server.ReembedTargetNotes, server.ReembedTargetGitHub, server.ReembedTargetLearnings, server.ReembedTargetResources:
		return []server.ReembedTarget{t}, nil
	default:
		return nil, fmt.Errorf("unsupported --target %q (valid: chunks, notes, github, learnings, resources)", rawTarget)
	}
}

// Reembed calls POST /api/v1/admin/reembed to backfill vector embeddings.
func (c *Client) Reembed(ctx context.Context, req server.ReembedRequest) (server.ReembedResponse, error) {
	var resp server.ReembedResponse
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/admin/reembed", req, &resp)
	return resp, err
}
