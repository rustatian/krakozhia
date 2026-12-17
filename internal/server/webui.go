package server

import (
	"context"
	"fmt"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/webui"
)

func (s *Server) webuiHandler() http.Handler {
	return webui.New(webui.Actions{
		Store: s.store,

		SearchKnowledge: func(ctx context.Context, query, kind, project string, limit int) ([]store.SearchHit, error) {
			resp, err := s.searchKnowledge(ctx, SearchRequest{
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
			return s.saveGlobalInstructions(ctx, SaveGlobalInstructionsRequest{
				ContentMD:   contentMD,
				SourceAgent: "human",
			})
		},

		SaveLearning: func(ctx context.Context, in store.SaveLearningInput) (webui.LearningSaveOutcome, error) {
			resp, err := s.saveLearning(ctx, SaveLearningRequest{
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

		DeleteLearning: s.deleteLearning,

		DraftLearningMerge: s.draftLearningMergeForWebUI,
		ApplyLearningMerge: s.applyLearningMergeForWebUI,

		SaveResource: func(ctx context.Context, in store.SaveResourceInput) (store.Resource, error) {
			id := strings.TrimSpace(in.ID)
			if id == "" {
				normURL, err := store.NormalizeResourceURL(strings.TrimSpace(in.URL))
				if err != nil {
					return store.Resource{}, err
				}
				id = store.SlugifyResourceID(strings.TrimSpace(in.Title), normURL)
			}
			return s.saveResource(ctx, &SaveResourceRequest{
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
			resp, err := s.startReviewAudit(ctx, reviewID, &StartReviewAuditRequest{
				Revision:  revision,
				Mode:      mode,
				Reviewers: reviewers,
			}, false)
			return resp.ReviewAuditDetail, err
		},

		CancelReviewAudit:         s.cancelReviewAuditForWebUI,
		RetryReviewAuditRun:       s.retryReviewAuditRunForWebUI,
		AskReviewFinding:          s.askReviewFindingForWebUI,
		SetReviewFindingDecision:  s.setReviewFindingDecisionForWebUI,
		SubmitReviewFixPlan:       s.submitReviewFixPlanForWebUI,
		UpdateReviewStatus:        s.updateReviewStatusForWebUI,
		DeleteReview:              s.deleteReviewForWebUI,
		CreateReviewComment:       s.createReviewCommentForWebUI,
		UpdateReviewCommentStatus: s.updateReviewCommentStatusForWebUI,
		SyncReviewBranch:          s.syncReviewBranchForWebUI,
		ReviewPresence:            s.reviewHub.isAgentOnline,

		RequestTutorial:             s.requestTutorialForWebUI,
		RetryTutorial:               s.retryTutorialForWebUI,
		CancelTutorial:              s.cancelTutorialForWebUI,
		SetTutorialStepCompleted:    s.setTutorialStepCompletedForWebUI,
		CreateTutorialComment:       s.createTutorialCommentForWebUI,
		UpdateTutorialCommentStatus: s.updateTutorialCommentStatusForWebUI,
		TutorialPresence:            s.tutorialHub.isWorkerOnline,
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
			return webui.LearningMergeDraft{}, fmt.Errorf("%w: learning %q has status %q (only active and candidate learnings can be merged)", store.ErrInvalidInput, l.ID, l.Status)
		}
		sources = append(sources, l)
	}
	chatCtx, cancel := context.WithTimeout(ctx, 90*time.Second)
	defer cancel()
	raw, err := s.inf.ChatJSON(chatCtx, learningMergeSystemPrompt, buildLearningMergePrompt(sources, ""), learningMergeMaxTokens)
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
		Warnings:  warnings,
	}, nil
}

func (s *Server) applyLearningMergeForWebUI(ctx context.Context, in store.ConsolidateLearningsInput) (store.ConsolidateLearningsResult, error) {
	if err := store.ValidateLearningInput(in.Target); err != nil {
		return store.ConsolidateLearningsResult{}, err
	}
	if matches := secrets.Scan(in.Target.Title + "\n" + in.Target.Content + "\n" + in.Target.Evidence); len(matches) > 0 {
		return store.ConsolidateLearningsResult{}, fmt.Errorf("%w: potential secret detected in learning content", store.ErrInvalidInput)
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

func (s *Server) cancelReviewAuditForWebUI(ctx context.Context, reviewID, auditID, reason string) (store.ReviewAuditDetail, error) {
	detail, err := s.store.CancelReviewAudit(ctx, reviewID, auditID, reason)
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	if s.auditWF != nil && detail.Audit.WorkflowID != "" {
		wfID, runID := detail.Audit.WorkflowID, detail.Audit.WorkflowRunID
		s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // background Temporal RPC intentionally uses server lifecycle context instead of request context.
			cancelCtx, cancel := context.WithTimeout(bgCtx, 10*time.Second)
			defer cancel()
			if cErr := s.auditWF.CancelAudit(cancelCtx, wfID, runID); cErr != nil {
				slog.Warn("cancel temporal audit workflow", "audit_id", detail.Audit.ID, "workflow_id", wfID, "error", cErr)
			}
		})
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	return detail, nil
}

func (s *Server) retryReviewAuditRunForWebUI(ctx context.Context, reviewID, auditID, reviewer string) (store.ReviewAuditDetail, error) {
	if s.auditWF == nil {
		return store.ReviewAuditDetail{}, fmt.Errorf("%w: temporal audit workflow is not configured", webui.ErrServiceUnavailable)
	}
	resetRes, err := s.store.ResetReviewAuditRunForRetry(ctx, reviewID, auditID, reviewer)
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	detail := resetRes.Detail
	if err := s.auditWF.RequestRetryReviewer(ctx, detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, reviewwf.Reviewer(reviewer)); err != nil {
		revertCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
		defer cancel()
		if revErr := s.store.RevertReviewAuditRunRetry(revertCtx, reviewID, auditID, reviewer, resetRes.PreviousAuditStatus, resetRes.PreviousRunError); revErr != nil {
			slog.Warn("revert reviewer retry state after temporal update failure", "audit_id", auditID, "reviewer", reviewer, "error", revErr)
		}
		return store.ReviewAuditDetail{}, wrapTemporalUpdateErr("request temporal retry_reviewer", err)
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	return detail, nil
}

func (s *Server) askReviewFindingForWebUI(ctx context.Context, reviewID, auditID string, findingID int64, bodyMD string) (store.ReviewAuditDetail, error) {
	if s.auditWF == nil {
		return store.ReviewAuditDetail{}, fmt.Errorf("%w: temporal audit workflow is not configured", webui.ErrServiceUnavailable)
	}
	res, err := s.store.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  reviewID,
		AuditID:   auditID,
		FindingID: findingID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    bodyMD,
	})
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	if err := s.auditWF.RequestFollowup(ctx, res.Audit.WorkflowID, res.Audit.WorkflowRunID, reviewwf.FollowupRequest{
		FindingID: res.Finding.ID,
		Reviewer:  reviewwf.Reviewer(res.Finding.Reviewer),
		Author:    reviewwf.FollowupAuthorHuman,
		MessageID: res.Message.ID,
		SessionID: res.SessionID,
	}); err != nil {
		revertCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
		defer cancel()
		if revErr := s.store.RevertReviewFindingChallenge(revertCtx, res.Audit.ReviewID, res.Audit.ID, res.Finding.ID, res.Message.ID, store.FindingMessageAuthorHuman); revErr != nil {
			slog.Warn("revert human question after temporal update failure", "audit_id", res.Audit.ID, "finding_id", res.Finding.ID, "error", revErr)
		}
		return store.ReviewAuditDetail{}, wrapTemporalUpdateErr("request temporal followup", err)
	}
	s.publishAuditEvent("audit.updated", res.Audit.ReviewID, res.Audit.Revision, res.Audit.ID, res.Audit.Status, res.Finding.ID)
	return s.store.GetReviewAudit(ctx, reviewID, res.Audit.ID)
}

func (s *Server) setReviewFindingDecisionForWebUI(ctx context.Context, reviewID, auditID string, findingID int64, decision string) (store.ReviewAuditDetail, error) {
	detail, err := s.store.SetReviewFindingHumanDecision(ctx, &store.SetReviewFindingDecisionInput{
		ReviewID:  reviewID,
		AuditID:   auditID,
		FindingID: findingID,
		Decision:  decision,
	})
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, findingID)
	return detail, nil
}

func (s *Server) submitReviewFixPlanForWebUI(ctx context.Context, reviewID, auditID string, approvedIDs []int64) (store.ReviewAuditDetail, error) {
	detail, err := s.store.SubmitReviewFixPlan(ctx, &store.SubmitReviewFixPlanInput{
		ReviewID:           reviewID,
		AuditID:            auditID,
		ApprovedFindingIDs: approvedIDs,
	})
	if err != nil {
		return store.ReviewAuditDetail{}, err
	}
	s.publishAuditEvent("audit.updated", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	switch detail.Audit.Status {
	case store.AuditStatusFixesApproved:
		s.publishAuditEvent("findings.fix_approved", detail.Audit.ReviewID, detail.Audit.Revision, detail.Audit.ID, detail.Audit.Status, 0)
	case store.AuditStatusCompleted:
		if s.auditWF != nil && detail.Audit.WorkflowID != "" {
			wfID, runID, audID := detail.Audit.WorkflowID, detail.Audit.WorkflowRunID, detail.Audit.ID
			s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // background Temporal RPC intentionally uses server lifecycle context instead of request context.
				sigCtx, cancel := context.WithTimeout(bgCtx, 5*time.Second)
				defer cancel()
				if sigErr := s.auditWF.SignalComplete(sigCtx, wfID, runID, "no_fixes_needed"); sigErr != nil {
					slog.Warn("signal temporal audit complete", "audit_id", audID, "workflow_id", wfID, "reason", "no_fixes_needed", "error", sigErr)
				}
			})
		}
	}
	return detail, nil
}

func (s *Server) updateReviewStatusForWebUI(ctx context.Context, reviewID, status string, expectedRev int) (store.Review, error) {
	updated, err := s.store.UpdateReviewStatus(ctx, reviewID, status, expectedRev)
	if err != nil {
		return store.Review{}, err
	}
	switch updated.Status {
	case store.ReviewStatusApproved:
		s.completeActiveAuditsForReview(ctx, updated.ID, "review approved")
	case store.ReviewStatusArchived:
		s.cancelActiveAuditsForReview(ctx, updated.ID, 0, "review archived")
	}
	s.reviewHub.publish(&ReviewEvent{
		Event:    "review.status",
		ReviewID: updated.ID,
		Revision: updated.CurrentRevision,
		Status:   updated.Status,
	})
	return updated, nil
}

func (s *Server) deleteReviewForWebUI(ctx context.Context, reviewID string) error {
	s.cancelActiveAuditsForReview(ctx, reviewID, 0, "review deleted")
	if err := s.store.DeleteReview(ctx, reviewID); err != nil {
		return err
	}
	s.reviewHub.publish(&ReviewEvent{
		Event:    "review.deleted",
		ReviewID: reviewID,
	})
	return nil
}

func (s *Server) createReviewCommentForWebUI(ctx context.Context, in *store.AddReviewCommentInput) (store.ReviewComment, error) {
	if in.ParentID != nil {
		in.SetParentStatus = store.CommentStatusOpen
	}
	created, err := s.store.AddReviewComment(ctx, in)
	if err != nil {
		return store.ReviewComment{}, err
	}
	evName := "comment.created"
	if created.ParentID != nil {
		evName = "comment.replied"
	}
	s.reviewHub.publish(&ReviewEvent{
		Event:        evName,
		ReviewID:     created.ReviewID,
		Revision:     created.Revision,
		Comment:      &created,
		AfterComment: created.ID,
	})
	return created, nil
}

func (s *Server) updateReviewCommentStatusForWebUI(ctx context.Context, reviewID string, commentID int64, status string) (store.ReviewComment, error) {
	updated, err := s.store.UpdateReviewCommentStatus(ctx, reviewID, commentID, status)
	if err != nil {
		return store.ReviewComment{}, err
	}
	s.reviewHub.publish(&ReviewEvent{
		Event:    "comment.status",
		ReviewID: updated.ReviewID,
		Revision: updated.Revision,
		Comment:  &updated,
	})
	return updated, nil
}

func (s *Server) syncReviewBranchForWebUI(ctx context.Context, reviewID string) (int, error) {
	if s.reviewBranchSyncer == nil {
		return 0, fmt.Errorf("%w: branch sync is not configured", webui.ErrServiceUnavailable)
	}
	state, err := s.store.GetReviewSyncState(ctx, reviewID)
	if err != nil {
		return 0, err
	}
	if state.Review.Status == store.ReviewStatusArchived {
		return 0, fmt.Errorf("%w: review is archived, reopen it before syncing", store.ErrConflict)
	}
	repoFullName, err := s.store.ResolveReviewRepo(ctx, state.Review.Project, state.Review.RepoFullName)
	if err != nil {
		return 0, err
	}
	snap, err := s.reviewBranchSyncer.FetchBranchSnapshot(ctx, &githubsync.BranchSnapshotRequest{
		RepoFullName:       repoFullName,
		Branch:             state.Review.Branch,
		BaseRef:            state.Review.BaseRef,
		BaseSHA:            state.Review.BaseSHA,
		PrevHeadSHA:        state.HeadSHA,
		PrevSnapshotOrigin: state.SnapshotOrigin,
		PrevFiles:          state.Files,
	})
	if err != nil {
		return 0, err
	}
	if snap.UpToDate {
		return state.Review.CurrentRevision, nil
	}
	res, err := s.store.SyncReviewRevision(ctx, &store.SyncReviewRevisionInput{
		ReviewID:      reviewID,
		RepoFullName:  snap.RepoFullName,
		BaseSHA:       snap.BaseSHA,
		HeadSHA:       snap.HeadSHA,
		StepSummaryMD: snap.StepSummaryMD,
		SourceAgent:   "github-sync",
		Files:         snap.Files,
	})
	if err != nil {
		return 0, err
	}
	if res.Synced {
		s.cancelActiveAuditsForReview(ctx, reviewID, res.Revision, "newer revision synced")
		s.reviewHub.publish(&ReviewEvent{
			Event:    "revision.ready",
			ReviewID: reviewID,
			Revision: res.Revision,
		})
	}
	return res.Revision, nil
}

func (s *Server) requestTutorialForWebUI(ctx context.Context, reviewID, focusPrompt string) (store.Tutorial, error) {
	created, err := s.store.RequestTutorialFromReview(ctx, reviewID, focusPrompt)
	if err != nil {
		return store.Tutorial{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:      "tutorial.requested",
		TutorialID: created.ID,
		ReviewID:   created.ReviewID,
		Project:    created.Project,
		Status:     created.Status,
	})
	return created, nil
}

func (s *Server) retryTutorialForWebUI(ctx context.Context, tutorialID string) (store.Tutorial, error) {
	updated, err := s.store.RetryTutorial(ctx, tutorialID)
	if err != nil {
		return store.Tutorial{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:      "tutorial.requested",
		TutorialID: updated.ID,
		ReviewID:   updated.ReviewID,
		Project:    updated.Project,
		Status:     updated.Status,
	})
	return updated, nil
}

func (s *Server) cancelTutorialForWebUI(ctx context.Context, tutorialID string) (store.Tutorial, error) {
	updated, err := s.store.CancelTutorial(ctx, tutorialID)
	if err != nil {
		return store.Tutorial{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:      "tutorial.cancelled",
		TutorialID: updated.ID,
		ReviewID:   updated.ReviewID,
		Project:    updated.Project,
		Status:     updated.Status,
	})
	return updated, nil
}

func (s *Server) setTutorialStepCompletedForWebUI(ctx context.Context, tutorialID string, stepIndex int, completed bool) (store.TutorialStep, error) {
	updated, err := s.store.SetTutorialStepCompleted(ctx, tutorialID, stepIndex, completed)
	if err != nil {
		return store.TutorialStep{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:      "step.completed",
		TutorialID: tutorialID,
		StepIndex:  new(stepIndex),
		Completed:  new(completed),
	})
	return updated, nil
}

func (s *Server) createTutorialCommentForWebUI(ctx context.Context, in *store.AddTutorialCommentInput) (store.TutorialComment, error) {
	if in.ParentID != nil {
		in.SetParentStatus = store.CommentStatusOpen
	}
	if in.Side == "" {
		if in.FilePath == "" {
			in.Side = store.SideGeneral
		} else {
			in.Side = store.SideAfter
		}
	}
	created, err := s.store.AddTutorialComment(ctx, in)
	if err != nil {
		return store.TutorialComment{}, err
	}
	evName := "tutorial.comment.created"
	if created.ParentID != nil {
		evName = "comment.replied"
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:        evName,
		TutorialID:   created.TutorialID,
		StepIndex:    new(created.StepIndex),
		Comment:      &created,
		AfterComment: created.ID,
	})
	return created, nil
}

func (s *Server) updateTutorialCommentStatusForWebUI(ctx context.Context, tutorialID string, commentID int64, status string) (store.TutorialComment, error) {
	updated, err := s.store.UpdateTutorialCommentStatus(ctx, tutorialID, commentID, status)
	if err != nil {
		return store.TutorialComment{}, err
	}
	s.tutorialHub.publish(&TutorialEvent{
		Event:      "comment.status",
		TutorialID: updated.TutorialID,
		StepIndex:  new(updated.StepIndex),
		Status:     updated.Status,
		Comment:    &updated,
	})
	return updated, nil
}
