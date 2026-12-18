package server

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"strings"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

var allReembedTargets = []api.ReembedTarget{
	api.ReembedTargetChunks,
	api.ReembedTargetNotes,
	api.ReembedTargetGitHub,
	api.ReembedTargetLearnings,
	api.ReembedTargetResources,
}

// Reembed re-computes vector embeddings for one cursor page or across all tables.
func (s *Server) Reembed(ctx context.Context, req api.ReembedRequest) (api.ReembedResponse, error) {
	if s.store == nil || s.inf == nil {
		return api.ReembedResponse{}, httpx.ServiceUnavailableError{Msg: "store and inference must be configured"}
	}

	batchSize := store.DefaultReembedBatchSize
	if req.BatchSize > 0 {
		batchSize = min(req.BatchSize, store.MaxReembedBatchSize)
	}

	target := api.ReembedTarget(strings.ToLower(strings.TrimSpace(string(req.Target))))
	if target != "" {
		if !isValidReembedTarget(target) {
			return api.ReembedResponse{}, httpx.BadRequestError{Msg: fmt.Sprintf("unsupported reembed target %q", target)}
		}
		res, err := s.reembedPage(ctx, target, strings.TrimSpace(req.AfterID), batchSize)
		if err != nil {
			return api.ReembedResponse{}, err
		}
		resetCache := res.Done
		if resetCache {
			s.globalRules.Reset()
		}
		if res.Updated > 0 {
			s.publishBusEvent(eventbus.Event{
				Topic:        eventbus.TopicDocument,
				Action:       "reembed",
				AffectsStats: true,
			})
		}
		return api.ReembedResponse{
			Results:          []api.ReembedTableResult{res},
			GlobalRulesReset: resetCache,
		}, nil
	}

	results := make([]api.ReembedTableResult, 0, len(allReembedTargets))
	for _, t := range allReembedTargets {
		agg := api.ReembedTableResult{Target: t}
		afterID := ""
		for {
			page, err := s.reembedPage(ctx, t, afterID, batchSize)
			if err != nil {
				return api.ReembedResponse{}, err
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
	s.publishBusEvent(eventbus.Event{
		Topic:        eventbus.TopicDocument,
		Action:       "reembed",
		AffectsStats: true,
	})
	return api.ReembedResponse{
		Results:          results,
		GlobalRulesReset: true,
	}, nil
}

func (s *Server) handleAdminReembed(w http.ResponseWriter, r *http.Request) {
	var req api.ReembedRequest
	if err := httpx.DecodeOptionalJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.Reembed(r.Context(), req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

func isValidReembedTarget(t api.ReembedTarget) bool {
	switch t {
	case api.ReembedTargetChunks, api.ReembedTargetNotes, api.ReembedTargetGitHub, api.ReembedTargetLearnings, api.ReembedTargetResources:
		return true
	default:
		return false
	}
}

func (s *Server) reembedPage(ctx context.Context, target api.ReembedTarget, afterID string, batchSize int) (api.ReembedTableResult, error) {
	switch target {
	case api.ReembedTargetChunks:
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
	case api.ReembedTargetNotes:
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
	case api.ReembedTargetGitHub:
		return reembedItemsPage(ctx, s, target, afterID, batchSize,
			s.store.ListGitHubItemsForReembed,
			func(it *store.GitHubItem) string { return it.ID },
			func(it *store.GitHubItem) string { return store.GitHubItemEmbedText(*it) },
			func(ctx context.Context, it *store.GitHubItem, vec []float32) (bool, error) {
				return s.store.UpdateGitHubItemEmbedding(ctx, it.ID, it.ContentHash, vec)
			},
		)
	case api.ReembedTargetLearnings:
		return reembedItemsPage(ctx, s, target, afterID, batchSize,
			s.store.ListLearningsForReembed,
			func(it *store.Learning) string { return it.ID },
			func(it *store.Learning) string { return store.LearningEmbedText(it.Title, it.Content) },
			func(ctx context.Context, it *store.Learning, vec []float32) (bool, error) {
				return true, s.store.UpdateLearningEmbedding(ctx, it.ID, vec)
			},
		)
	case api.ReembedTargetResources:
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
		return api.ReembedTableResult{}, httpx.BadRequestError{Msg: fmt.Sprintf("unsupported reembed target %q", target)}
	}
}

func reembedItemsPage[T any](
	ctx context.Context,
	s *Server,
	target api.ReembedTarget,
	afterID string,
	batchSize int,
	listFn func(context.Context, string, int) ([]T, error),
	idFn func(*T) string,
	textFn func(*T) string,
	updateFn func(context.Context, *T, []float32) (bool, error),
) (api.ReembedTableResult, error) {
	items, err := listFn(ctx, afterID, batchSize)
	if err != nil {
		return api.ReembedTableResult{}, err
	}
	if len(items) == 0 {
		return api.ReembedTableResult{Target: target, Done: true}, nil
	}
	texts := make([]string, len(items))
	for i := range items {
		texts[i] = textFn(&items[i])
	}
	vecs, err := s.inf.EmbedDocuments(ctx, texts)
	if err != nil {
		return api.ReembedTableResult{}, err
	}
	if len(vecs) != len(texts) {
		return api.ReembedTableResult{}, errors.New("inference returned mismatched embedding batch length")
	}
	updated := 0
	for i := range items {
		ok, err := updateFn(ctx, &items[i], vecs[i])
		if err != nil {
			return api.ReembedTableResult{}, err
		}
		if ok {
			updated++
		}
	}
	return api.ReembedTableResult{
		Target:      target,
		Processed:   len(items),
		Updated:     updated,
		NextAfterID: idFn(&items[len(items)-1]),
		Done:        len(items) < batchSize,
	}, nil
}
