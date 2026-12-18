package server

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/webui"
)

func wrapWebUIError(err error) error {
	if _, ok := errors.AsType[httpx.ServiceUnavailableError](err); ok {
		return fmt.Errorf("%w: %s", webui.ErrServiceUnavailable, err.Error())
	}
	return err
}

func (s *Server) webuiHandler() http.Handler {
	return webui.New(webui.Actions{
		Store: s.store,

		SearchKnowledge: func(ctx context.Context, query, kind, project string, limit int) ([]store.SearchHit, error) {
			resp, err := s.searchKnowledge(ctx, api.SearchRequest{
				Query:      query,
				Kind:       kind,
				Project:    project,
				Limit:      limit,
				DedupeDocs: true,
				Rerank:     true,
			})
			return resp.Hits, err
		},

		SaveGlobalInstructions: func(ctx context.Context, contentMD string) (store.SaveGlobalInstructionsResult, error) {
			return s.saveGlobalInstructions(ctx, api.SaveGlobalInstructionsRequest{
				ContentMD:   contentMD,
				SourceAgent: "human",
			})
		},

		SaveLearning: func(ctx context.Context, in store.SaveLearningInput) (webui.LearningSaveOutcome, error) {
			resp, err := s.saveLearning(ctx, api.SaveLearningRequest{
				ID:          in.ID,
				Project:     in.Project,
				Languages:   in.Languages,
				Category:    in.Category,
				Title:       in.Title,
				Content:     in.Content,
				Evidence:    in.Evidence,
				Status:      in.Status,
				SourceAgent: in.SourceAgent,
				CreateOnly:  in.CreateOnly,
			})
			if err != nil {
				return webui.LearningSaveOutcome{}, err
			}
			var warnings []string
			if resp.Warning != "" {
				warnings = append(warnings, resp.Warning)
			}
			return webui.LearningSaveOutcome{Learning: resp.Learning, Warnings: warnings}, nil
		},

		UpdateLearningStatus: func(ctx context.Context, id string, status store.LearningStatus) (store.Learning, error) {
			current, err := s.store.GetLearning(ctx, id)
			if err != nil {
				return store.Learning{}, err
			}
			if err := validateLearningStatusTransition(current.Status, status); err != nil {
				return store.Learning{}, err
			}
			return s.store.UpdateLearningStatus(ctx, id, status)
		},

		UpdateLearningScope: s.store.UpdateLearningScope,
		DeleteLearning:      s.deleteLearning,
		DraftLearningMerge:  s.draftLearningMergeForWebUI,
		ApplyLearningMerge:  s.applyLearningMergeForWebUI,

		SaveResource: func(ctx context.Context, in store.SaveResourceInput) (store.Resource, error) {
			id := strings.TrimSpace(in.ID)
			if id == "" {
				normURL, err := store.NormalizeResourceURL(strings.TrimSpace(in.URL))
				if err != nil {
					return store.Resource{}, err
				}
				picked, err := pickUniqueResourceID(ctx, s.store, store.SlugifyResourceID(strings.TrimSpace(in.Title), normURL), normURL)
				if err != nil {
					return store.Resource{}, err
				}
				id = picked
			}
			return s.saveResource(ctx, &api.SaveResourceRequest{
				ID:          id,
				Project:     in.Project,
				Languages:   in.Languages,
				Topics:      in.Topics,
				Title:       in.Title,
				URL:         in.URL,
				WhenToRead:  in.WhenToRead,
				Notes:       in.Notes,
				SourceAgent: in.SourceAgent,
			})
		},
		DeleteResource: s.deleteResource,

		StartReviewAudit: func(ctx context.Context, reviewID string, revision int, mode string, reviewers []string) (store.ReviewAuditDetail, error) {
			resp, err := s.reviews.StartAudit(ctx, reviewID, &api.StartReviewAuditRequest{
				Revision:  revision,
				Mode:      mode,
				Reviewers: reviewers,
			}, false)
			return resp.ReviewAuditDetail, wrapWebUIError(err)
		},
		CancelReviewAudit: func(ctx context.Context, reviewID, auditID, reason string) (store.ReviewAuditDetail, error) {
			d, err := s.reviews.CancelAudit(ctx, reviewID, auditID, reason)
			return d, wrapWebUIError(err)
		},
		RetryReviewAuditRun: func(ctx context.Context, reviewID, auditID, reviewer string) (store.ReviewAuditDetail, error) {
			d, err := s.reviews.RetryAuditRun(ctx, reviewID, auditID, reviewer)
			return d, wrapWebUIError(err)
		},
		AskReviewFinding: func(ctx context.Context, reviewID, auditID string, findingID int64, bodyMD string) (store.ReviewAuditDetail, error) {
			d, err := s.reviews.AskFinding(ctx, reviewID, auditID, findingID, bodyMD)
			return d, wrapWebUIError(err)
		},
		SetReviewFindingDecision:  s.reviews.SetFindingDecision,
		StageConfirmedFindings:    s.reviews.StageConfirmedFindings,
		SubmitReviewFixPlan:       s.reviews.SubmitFixPlan,
		UpdateReviewStatus:        s.reviews.UpdateStatus,
		DeleteReview:              s.reviews.Delete,
		CreateReviewComment:       s.reviews.CreateComment,
		UpdateReviewCommentStatus: s.reviews.UpdateCommentStatus,
		SyncReviewBranch: func(ctx context.Context, reviewID string) (int, error) {
			res, _, _, err := s.reviews.SyncBranch(ctx, reviewID)
			return res.Revision, wrapWebUIError(err)
		},
		ReviewPresence: s.reviews.IsAgentOnline,

		RequestTutorial:             s.tutorials.RequestFromReview,
		RetryTutorial:               s.tutorials.Retry,
		CancelTutorial:              s.tutorials.Cancel,
		SetTutorialStepCompleted:    s.tutorials.SetStepCompleted,
		CreateTutorialComment:       s.tutorials.CreateComment,
		UpdateTutorialCommentStatus: s.tutorials.UpdateCommentStatus,
		TutorialPresence:            s.tutorials.IsWorkerOnline,
	})
}

func (s *Server) draftLearningMergeForWebUI(ctx context.Context, sourceIDs []string) (webui.LearningMergeDraft, error) {
	if s.inf == nil {
		return webui.LearningMergeDraft{}, fmt.Errorf("%w: LLM inference client is not configured", webui.ErrServiceUnavailable)
	}
	ids, err := store.NormalizeMergeSourceIDs(sourceIDs)
	if err != nil {
		return webui.LearningMergeDraft{}, err
	}
	sources := make([]store.Learning, 0, len(ids))
	for _, id := range ids {
		l, err := s.store.GetLearning(ctx, id)
		if err != nil {
			return webui.LearningMergeDraft{}, err
		}
		if l.Status != store.LearningStatusActive && l.Status != store.LearningStatusCandidate {
			return webui.LearningMergeDraft{}, fmt.Errorf("%w: learning %q has status %q (only active and candidate learnings can be merged)", store.ErrConflict, l.ID, l.Status)
		}
		sources = append(sources, l)
	}
	chatCtx, cancel := context.WithTimeout(ctx, 90*time.Second)
	defer cancel()
	raw, err := s.inf.ChatJSON(chatCtx, learningMergeSystemPrompt, buildLearningMergePrompt(sources), learningMergeMaxTokens)
	if err != nil {
		return webui.LearningMergeDraft{}, err
	}
	draft, err := parseLearningMergeDraft(raw, sources)
	if err != nil {
		return webui.LearningMergeDraft{}, err
	}
	var warnings []string
	if warn := store.LearningLengthWarning(draft.Content); warn != "" {
		warnings = append(warnings, warn)
	}
	return webui.LearningMergeDraft{
		SourceIDs: ids,
		ID:        draft.ID,
		Project:   draft.Project,
		Languages: draft.Languages,
		Category:  draft.Category,
		Title:     draft.Title,
		Content:   draft.Content,
		Evidence:  draft.Evidence,
		Status:    draft.Status,
		Warnings:  warnings,
	}, nil
}

func (s *Server) applyLearningMergeForWebUI(ctx context.Context, in store.ConsolidateLearningsInput) (store.ConsolidateLearningsResult, error) {
	if err := store.ValidateLearningInput(in.Target); err != nil {
		return store.ConsolidateLearningsResult{}, err
	}
	if matches := secrets.Scan(in.Target.Title + "\n" + in.Target.Content + "\n" + in.Target.Evidence); len(matches) > 0 {
		return store.ConsolidateLearningsResult{}, &secrets.FindingsError{Findings: matches}
	}
	if s.inf != nil {
		embedCtx, cancel := context.WithTimeout(ctx, 15*time.Second)
		vec, err := s.inf.EmbedDocument(embedCtx, store.LearningEmbedText(in.Target.Title, in.Target.Content))
		cancel()
		if err == nil {
			in.Target.Embedding = vec
		}
	}
	return s.store.ConsolidateLearnings(ctx, &in)
}

func validateLearningStatusTransition(current, next store.LearningStatus) error {
	allowed := (current == store.LearningStatusCandidate && (next == store.LearningStatusActive || next == store.LearningStatusRejected)) ||
		(current == store.LearningStatusActive && (next == store.LearningStatusArchived || next == store.LearningStatusRejected))
	if !allowed {
		return fmt.Errorf("invalid learning status transition: %w", store.ErrConflict)
	}
	return nil
}

func pickUniqueResourceID(ctx context.Context, st interface {
	GetResource(ctx context.Context, id string) (store.Resource, error)
}, base, normURL string) (string, error) {
	const maxSuffix = 100
	for n := 1; n <= maxSuffix; n++ {
		candidate := base
		if n > 1 {
			candidate = fmt.Sprintf("%s-%d", base, n)
		}
		existing, err := st.GetResource(ctx, candidate)
		if errors.Is(err, store.ErrNotFound) {
			return candidate, nil
		}
		if err != nil {
			return "", err
		}
		if existing.URL == normURL {
			return candidate, nil
		}
	}
	return fmt.Sprintf("%s-%d", base, time.Now().UTC().Unix()), nil
}
