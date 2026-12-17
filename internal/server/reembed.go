package server

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"strings"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/store"
)

// ReembedTarget identifies a vector table eligible for embedding backfill.
type ReembedTarget string

const (
	ReembedTargetChunks    ReembedTarget = "chunks"
	ReembedTargetNotes     ReembedTarget = "notes"
	ReembedTargetGitHub    ReembedTarget = "github"
	ReembedTargetLearnings ReembedTarget = "learnings"
	ReembedTargetResources ReembedTarget = "resources"
)

var allReembedTargets = []ReembedTarget{
	ReembedTargetChunks,
	ReembedTargetNotes,
	ReembedTargetGitHub,
	ReembedTargetLearnings,
	ReembedTargetResources,
}

// ReembedRequest configures POST /api/v1/admin/reembed.
// When Target is empty, all five vector tables are re-embedded to completion in one call.
// When Target is set, one cursor page of up to BatchSize rows is processed starting after AfterID.
type ReembedRequest struct {
	Target    ReembedTarget `json:"target,omitempty"`
	AfterID   string        `json:"after_id,omitempty"`
	BatchSize int           `json:"batch_size,omitzero"`
}

// ReembedTableResult reports backfill counts for one table or page.
type ReembedTableResult struct {
	Target      ReembedTarget `json:"target"`
	Processed   int           `json:"processed"`
	Updated     int           `json:"updated"`
	NextAfterID string        `json:"next_after_id,omitempty"`
	Done        bool          `json:"done"`
}

// ReembedResponse reports the outcome of POST /api/v1/admin/reembed.
type ReembedResponse struct {
	Results          []ReembedTableResult `json:"results"`
	GlobalRulesReset bool                 `json:"global_rules_reset"`
}

func (s *Server) handleAdminReembed(w http.ResponseWriter, r *http.Request) {
	if s.store == nil || s.inf == nil {
		writeError(w, serviceUnavailableError{msg: "store and inference must be configured"})
		return
	}

	var req ReembedRequest
	if err := decodeOptionalJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	batchSize := store.DefaultReembedBatchSize
	if req.BatchSize > 0 {
		batchSize = min(req.BatchSize, store.MaxReembedBatchSize)
	}

	target := ReembedTarget(strings.ToLower(strings.TrimSpace(string(req.Target))))
	if target != "" {
		if !isValidReembedTarget(target) {
			writeError(w, badRequestError{msg: fmt.Sprintf("unsupported reembed target %q", target)})
			return
		}
		res, err := s.reembedPage(r.Context(), target, strings.TrimSpace(req.AfterID), batchSize)
		if err != nil {
			writeError(w, err)
			return
		}
		resetCache := res.Done
		if resetCache {
			s.globalRules.Reset()
		}
		writeJSON(w, http.StatusOK, ReembedResponse{
			Results:          []ReembedTableResult{res},
			GlobalRulesReset: resetCache,
		})
		return
	}

	results := make([]ReembedTableResult, 0, len(allReembedTargets))
	for _, t := range allReembedTargets {
		agg := ReembedTableResult{Target: t}
		afterID := ""
		for {
			page, err := s.reembedPage(r.Context(), t, afterID, batchSize)
			if err != nil {
				writeError(w, err)
				return
			}
			agg.Processed += page.Processed
			agg.Updated += page.Updated
			if page.Done {
				agg.Done = true
				break
			}
			afterID = page.NextAfterID
		}
		results = append(results, agg)
	}
	s.globalRules.Reset()
	writeJSON(w, http.StatusOK, ReembedResponse{
		Results:          results,
		GlobalRulesReset: true,
	})
}

func isValidReembedTarget(t ReembedTarget) bool {
	switch t {
	case ReembedTargetChunks, ReembedTargetNotes, ReembedTargetGitHub, ReembedTargetLearnings, ReembedTargetResources:
		return true
	default:
		return false
	}
}

func (s *Server) reembedPage(ctx context.Context, target ReembedTarget, afterID string, batchSize int) (ReembedTableResult, error) {
	switch target {
	case ReembedTargetChunks:
		return reembedItemsPage(ctx, s, target, afterID, batchSize,
			s.store.ListChunksForReembed,
			func(it *store.ReembedChunk) string { return it.ID },
			func(it *store.ReembedChunk) string {
				return chunk.Section{HeadingPath: it.HeadingPath, Content: it.Content}.EmbedText()
			},
			func(ctx context.Context, it *store.ReembedChunk, vec []float32) (bool, error) {
				return s.store.UpdateChunkEmbedding(ctx, it.ID, it.Revision, vec)
			},
		)
	case ReembedTargetNotes:
		return reembedItemsPage(ctx, s, target, afterID, batchSize,
			s.store.ListNotesForReembed,
			func(it *store.ReembedNote) string { return it.ID },
			func(it *store.ReembedNote) string {
				return store.NoteEmbedText(it.Name, it.Description, it.Summary, it.Tags, it.Content)
			},
			func(ctx context.Context, it *store.ReembedNote, vec []float32) (bool, error) {
				return s.store.UpdateNoteEmbedding(ctx, it.ID, it.ContentHash, vec)
			},
		)
	case ReembedTargetGitHub:
		return reembedItemsPage(ctx, s, target, afterID, batchSize,
			s.store.ListGitHubItemsForReembed,
			func(it *store.GitHubItem) string { return it.ID },
			func(it *store.GitHubItem) string { return store.GitHubItemEmbedText(*it) },
			func(ctx context.Context, it *store.GitHubItem, vec []float32) (bool, error) {
				return s.store.UpdateGitHubItemEmbedding(ctx, it.ID, it.ContentHash, vec)
			},
		)
	case ReembedTargetLearnings:
		return reembedItemsPage(ctx, s, target, afterID, batchSize,
			s.store.ListLearningsForReembed,
			func(it *store.Learning) string { return it.ID },
			func(it *store.Learning) string { return store.LearningEmbedText(it.Title, it.Content) },
			func(ctx context.Context, it *store.Learning, vec []float32) (bool, error) {
				return true, s.store.UpdateLearningEmbedding(ctx, it.ID, vec)
			},
		)
	case ReembedTargetResources:
		return reembedItemsPage(ctx, s, target, afterID, batchSize,
			s.store.ListResourcesForReembed,
			func(it *store.Resource) string { return it.ID },
			func(it *store.Resource) string {
				return store.ResourceEmbedText(it.Title, it.Languages, it.Topics, it.WhenToRead, it.Notes)
			},
			func(ctx context.Context, it *store.Resource, vec []float32) (bool, error) {
				return true, s.store.UpdateResourceEmbedding(ctx, it.ID, vec)
			},
		)
	default:
		return ReembedTableResult{}, badRequestError{msg: fmt.Sprintf("unsupported reembed target %q", target)}
	}
}

func reembedItemsPage[T any](
	ctx context.Context,
	s *Server,
	target ReembedTarget,
	afterID string,
	batchSize int,
	listFn func(context.Context, string, int) ([]T, error),
	idFn func(*T) string,
	textFn func(*T) string,
	updateFn func(context.Context, *T, []float32) (bool, error),
) (ReembedTableResult, error) {
	items, err := listFn(ctx, afterID, batchSize)
	if err != nil {
		return ReembedTableResult{}, err
	}
	if len(items) == 0 {
		return ReembedTableResult{Target: target, Done: true}, nil
	}
	texts := make([]string, len(items))
	for i := range items {
		texts[i] = textFn(&items[i])
	}
	vecs, err := s.inf.EmbedDocuments(ctx, texts)
	if err != nil {
		return ReembedTableResult{}, err
	}
	if len(vecs) != len(texts) {
		return ReembedTableResult{}, errors.New("inference returned mismatched embedding batch length")
	}
	updated := 0
	for i := range items {
		ok, err := updateFn(ctx, &items[i], vecs[i])
		if err != nil {
			return ReembedTableResult{}, err
		}
		if ok {
			updated++
		}
	}
	return ReembedTableResult{
		Target:      target,
		Processed:   len(items),
		Updated:     updated,
		NextAfterID: idFn(&items[len(items)-1]),
		Done:        len(items) < batchSize,
	}, nil
}
