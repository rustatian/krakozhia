package apiclient

import (
	"context"
	"strings"

	"google.golang.org/grpc/codes"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func invalidArgError(msg string) error {
	return &APIError{Code: codes.InvalidArgument, Message: msg}
}

// GetReviewAuditContext fetches snapshots, instructions, learnings, and prior triage context for auditing.
func (c *Client) GetReviewAuditContext(ctx context.Context, reviewID string, revision, baseRevision int, lens string, filterSkills bool, skillNames ...string) (api.ReviewAuditContextResponse, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" {
		return api.ReviewAuditContextResponse{}, invalidArgError("review id is required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.GetReviewAuditContext(callCtx, &pb.GetReviewAuditContextRequest{
		ReviewId:     cleanID,
		Revision:     clampInt32(revision),
		BaseRevision: clampInt32(baseRevision),
		Lens:         strings.TrimSpace(lens),
		SkillNames:   skillNames,
		FilterSkills: filterSkills,
	})
	if err != nil {
		return api.ReviewAuditContextResponse{}, wrapGRPCError(callCtx, err)
	}
	learnings := make([]store.Learning, 0, len(resp.GetLearnings()))
	for _, l := range resp.GetLearnings() {
		learnings = append(learnings, learningFromProto(l))
	}
	var detail api.ReviewDetailResponse
	if d := reviewAuditDetailPayloadFromProto(c.resolveURL, resp.GetReviewDetail()); d != nil {
		detail = *d
	}
	return api.ReviewAuditContextResponse{
		ReviewDetail:       detail,
		BaseDetail:         reviewAuditDetailPayloadFromProto(c.resolveURL, resp.GetBaseDetail()),
		DesignDoc:          documentFromProto(resp.GetDesignDoc()),
		GlobalInstructions: globalInstructionsFromProto(resp.GetGlobalInstructions()),
		Learnings:          learnings,
		PriorAudit:         reviewAuditDetailFromProto(resp.GetPriorAudit()),
		ReviewSkills:       reviewSkillsFromProto(resp.GetReviewSkills()),
	}, nil
}

// ListReviewSkills lists database-backed review skills matching filter.
func (c *Client) ListReviewSkills(ctx context.Context, filter store.ReviewSkillFilter) ([]store.ReviewSkill, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.ListReviewSkills(callCtx, &pb.ListReviewSkillsRequest{
		Project:                 filter.Project,
		IncludeGeneral:          filter.IncludeGeneral,
		Languages:               filter.Languages,
		IncludeLanguageAgnostic: filter.IncludeLanguageAgnostic,
		LanguageAgnosticOnly:    filter.LanguageAgnosticOnly,
		FilePaths:               filter.FilePaths,
		Lens:                    filter.Lens,
		IncludeDisabled:         filter.IncludeDisabled,
	})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	return reviewSkillsFromProto(resp.GetSkills()), nil
}

// GetReviewSkill fetches one database-backed review skill and all of its file payloads.
func (c *Client) GetReviewSkill(ctx context.Context, name string) (store.ReviewSkillDetail, error) {
	cleanName := strings.TrimSpace(name)
	if cleanName == "" {
		return store.ReviewSkillDetail{}, invalidArgError("skill name is required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.GetReviewSkill(callCtx, &pb.GetReviewSkillRequest{Name: cleanName})
	if err != nil {
		return store.ReviewSkillDetail{}, wrapGRPCError(callCtx, err)
	}
	sk := reviewSkillFromProto(resp.GetSkill())
	files := make([]store.ReviewSkillFile, 0, len(resp.GetFiles()))
	for _, f := range resp.GetFiles() {
		if f == nil {
			continue
		}
		files = append(files, reviewSkillFileFromProto(sk.Name, f))
	}
	return store.ReviewSkillDetail{Skill: sk, Files: files}, nil
}

// UpsertReviewSkill creates or updates a database-backed review skill and returns its stored metadata.
func (c *Client) UpsertReviewSkill(ctx context.Context, in *store.UpsertReviewSkillInput) (store.ReviewSkill, error) {
	if in == nil {
		return store.ReviewSkill{}, invalidArgError("review skill input is required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	pbReq := &pb.UpsertReviewSkillRequest{
		Name:      in.Name,
		Project:   in.Project,
		OverlayMd: in.OverlayMD,
		Enabled:   in.Enabled,
		Files:     reviewSkillFileInputsToProto(in.Files),
	}
	if in.Languages != nil {
		pbReq.Languages = &pb.ReviewSkillLanguages{Values: *in.Languages}
	}
	if in.PathPatterns != nil {
		pbReq.PathPatterns = &pb.ReviewSkillStringList{Values: *in.PathPatterns}
	}
	if in.Lenses != nil {
		pbReq.Lenses = &pb.ReviewSkillStringList{Values: *in.Lenses}
	}
	resp, err := c.reviews.UpsertReviewSkill(callCtx, pbReq)
	if err != nil {
		return store.ReviewSkill{}, wrapGRPCError(callCtx, err)
	}
	return reviewSkillFromProto(resp.GetSkill()), nil
}

// DeleteReviewSkill deletes one database-backed review skill.
func (c *Client) DeleteReviewSkill(ctx context.Context, name string) (bool, error) {
	cleanName := strings.TrimSpace(name)
	if cleanName == "" {
		return false, invalidArgError("skill name is required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.DeleteReviewSkill(callCtx, &pb.DeleteReviewSkillRequest{Name: cleanName})
	if err != nil {
		return false, wrapGRPCError(callCtx, err)
	}
	return resp.GetDeleted(), nil
}

// StartReviewAudit starts a multi-agent audit workflow on a review revision.
func (c *Client) StartReviewAudit(ctx context.Context, reviewID string, req *api.StartReviewAuditRequest) (api.ReviewAuditDetailResponse, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" {
		return api.ReviewAuditDetailResponse{}, invalidArgError("review id is required")
	}
	if req == nil {
		req = &api.StartReviewAuditRequest{}
	}
	mode, err := auditModeToProto(req.Mode)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.StartReviewAudit(callCtx, &pb.StartReviewAuditRequest{
		ReviewId:     cleanID,
		Revision:     clampInt32(req.Revision),
		Mode:         mode,
		BaseRevision: clampInt32(req.BaseRevision),
		Reviewers:    req.Reviewers,
	})
	if err != nil {
		return api.ReviewAuditDetailResponse{}, wrapGRPCError(callCtx, err)
	}
	return reviewAuditDetailResponseFromProto(resp.GetAudit()), nil
}

// GetReviewAudit fetches a review audit run and its findings by ID.
func (c *Client) GetReviewAudit(ctx context.Context, reviewID, auditID string) (api.ReviewAuditDetailResponse, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" {
		return api.ReviewAuditDetailResponse{}, invalidArgError("review id and audit id are required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.GetReviewAudit(callCtx, &pb.GetReviewAuditRequest{
		ReviewId: cleanReview,
		AuditId:  cleanAudit,
	})
	if err != nil {
		return api.ReviewAuditDetailResponse{}, wrapGRPCError(callCtx, err)
	}
	return reviewAuditDetailResponseFromProto(resp.GetAudit()), nil
}

// RecordReviewAuditPrompt appends one immutable prompt attempt to review_audit_prompt_history.
func (c *Client) RecordReviewAuditPrompt(ctx context.Context, in *store.RecordReviewAuditPromptInput) (store.RecordReviewAuditPromptResult, error) {
	if in == nil {
		return store.RecordReviewAuditPromptResult{}, invalidArgError("prompt input is required")
	}
	phase, err := reviewAuditPromptPhaseToProto(in.Phase)
	if err != nil {
		return store.RecordReviewAuditPromptResult{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.RecordReviewAuditPrompt(callCtx, &pb.RecordReviewAuditPromptRequest{
		ReviewId:        strings.TrimSpace(in.ReviewID),
		AuditId:         strings.TrimSpace(in.AuditID),
		NodeKey:         strings.TrimSpace(in.NodeKey),
		Phase:           phase,
		FindingId:       in.FindingID,
		MessageId:       in.MessageID,
		PromptMd:        in.PromptMD,
		InjectedContext: injectedContextItemsToProto(in.InjectedContext),
	})
	if err != nil {
		return store.RecordReviewAuditPromptResult{}, wrapGRPCError(callCtx, err)
	}
	return store.RecordReviewAuditPromptResult{
		ID:      resp.GetId(),
		Attempt: int(resp.GetAttempt()),
	}, nil
}

// UpdateReviewAuditRunStatus reports reviewer run progress and optional prompt metadata.
func (c *Client) UpdateReviewAuditRunStatus(ctx context.Context, reviewID, auditID, reviewer string, req *api.UpdateReviewAuditRunRequest) (store.ReviewAuditRun, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	cleanReviewer := strings.TrimSpace(reviewer)
	if cleanReview == "" || cleanAudit == "" || cleanReviewer == "" {
		return store.ReviewAuditRun{}, invalidArgError("review id, audit id, and reviewer are required")
	}
	if req == nil {
		req = &api.UpdateReviewAuditRunRequest{}
	}
	st, err := auditRunStatusToProto(req.Status)
	if err != nil {
		return store.ReviewAuditRun{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.UpdateReviewAuditRunStatus(callCtx, &pb.UpdateReviewAuditRunStatusRequest{
		ReviewId:        cleanReview,
		AuditId:         cleanAudit,
		Reviewer:        cleanReviewer,
		NodeKey:         strings.TrimSpace(req.NodeKey),
		Status:          st,
		StageMessage:    req.StageMessage,
		SessionId:       req.SessionID,
		ErrorMessage:    req.ErrorMessage,
		PromptMd:        req.PromptMD,
		InjectedContext: injectedContextItemsToProto(req.InjectedContext),
	})
	if err != nil {
		return store.ReviewAuditRun{}, wrapGRPCError(callCtx, err)
	}
	return reviewAuditRunFromProto(resp.GetRun()), nil
}

// CompleteReviewAuditRun records structured findings and completes a reviewer run.
func (c *Client) CompleteReviewAuditRun(ctx context.Context, reviewID, auditID, reviewer string, req *api.CompleteReviewAuditRunRequest) (api.ReviewAuditDetailResponse, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	cleanReviewer := strings.TrimSpace(reviewer)
	if cleanReview == "" || cleanAudit == "" || cleanReviewer == "" {
		return api.ReviewAuditDetailResponse{}, invalidArgError("review id, audit id, and reviewer are required")
	}
	if req == nil {
		req = &api.CompleteReviewAuditRunRequest{}
	}
	findings := make([]*pb.ReviewFindingInput, 0, len(req.Findings))
	for i := range req.Findings {
		f := &req.Findings[i]
		sev, err := findingSeverityToProto(f.Severity)
		if err != nil {
			return api.ReviewAuditDetailResponse{}, err
		}
		lik, err := findingLikelihoodToProto(f.Likelihood)
		if err != nil {
			return api.ReviewAuditDetailResponse{}, err
		}
		cat, err := findingCategoryToProto(f.Category)
		if err != nil {
			return api.ReviewAuditDetailResponse{}, err
		}
		side, err := commentSideToProto(f.Side)
		if err != nil {
			return api.ReviewAuditDetailResponse{}, err
		}
		findings = append(findings, &pb.ReviewFindingInput{
			Severity:       sev,
			Likelihood:     lik,
			Category:       cat,
			FilePath:       f.FilePath,
			Side:           side,
			StartLine:      clampInt32(f.StartLine),
			EndLine:        clampInt32(f.EndLine),
			Title:          f.Title,
			BodyMd:         f.BodyMD,
			TriggerMd:      f.TriggerMD,
			SuggestedFixMd: f.SuggestedFixMD,
			References:     codeReferencesToProto(f.References),
		})
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.CompleteReviewAuditRun(callCtx, &pb.CompleteReviewAuditRunRequest{
		ReviewId:  cleanReview,
		AuditId:   cleanAudit,
		Reviewer:  cleanReviewer,
		NodeKey:   strings.TrimSpace(req.NodeKey),
		SessionId: req.SessionID,
		SummaryMd: req.SummaryMD,
		Findings:  findings,
	})
	if err != nil {
		return api.ReviewAuditDetailResponse{}, wrapGRPCError(callCtx, err)
	}
	return reviewAuditDetailResponseFromProto(resp.GetAudit()), nil
}

// FailReviewAuditRun marks a reviewer run as failed with an error excerpt.
func (c *Client) FailReviewAuditRun(ctx context.Context, reviewID, auditID, reviewer string, req *api.FailReviewAuditRunRequest) (api.ReviewAuditDetailResponse, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	cleanReviewer := strings.TrimSpace(reviewer)
	if cleanReview == "" || cleanAudit == "" || cleanReviewer == "" {
		return api.ReviewAuditDetailResponse{}, invalidArgError("review id, audit id, and reviewer are required")
	}
	if req == nil {
		req = &api.FailReviewAuditRunRequest{}
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.FailReviewAuditRun(callCtx, &pb.FailReviewAuditRunRequest{
		ReviewId:     cleanReview,
		AuditId:      cleanAudit,
		Reviewer:     cleanReviewer,
		NodeKey:      strings.TrimSpace(req.NodeKey),
		SessionId:    req.SessionID,
		ErrorMessage: req.ErrorMessage,
	})
	if err != nil {
		return api.ReviewAuditDetailResponse{}, wrapGRPCError(callCtx, err)
	}
	return reviewAuditDetailResponseFromProto(resp.GetAudit()), nil
}

// FinalizeReviewAudit finalizes a review audit once reviewer runs complete or fail.
func (c *Client) FinalizeReviewAudit(ctx context.Context, reviewID, auditID string, req *api.FinalizeReviewAuditRequest) (api.ReviewAuditDetailResponse, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" {
		return api.ReviewAuditDetailResponse{}, invalidArgError("review id and audit id are required")
	}
	if req == nil {
		req = &api.FinalizeReviewAuditRequest{}
	}
	failed := make([]*pb.FailedReviewerRun, 0, len(req.FailedReviewers))
	for i := range req.FailedReviewers {
		fr := &req.FailedReviewers[i]
		failed = append(failed, &pb.FailedReviewerRun{
			Reviewer: fr.Reviewer,
			NodeKey:  fr.NodeKey,
			Error:    fr.Error,
		})
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.FinalizeReviewAudit(callCtx, &pb.FinalizeReviewAuditRequest{
		ReviewId:        cleanReview,
		AuditId:         cleanAudit,
		FailedReviewers: failed,
		RebuttalFailure: req.RebuttalFailure,
	})
	if err != nil {
		return api.ReviewAuditDetailResponse{}, wrapGRPCError(callCtx, err)
	}
	return reviewAuditDetailResponseFromProto(resp.GetAudit()), nil
}

// CancelReviewAudit cancels an active review audit with an optional reason.
func (c *Client) CancelReviewAudit(ctx context.Context, reviewID, auditID, reason string) (api.ReviewAuditDetailResponse, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" {
		return api.ReviewAuditDetailResponse{}, invalidArgError("review id and audit id are required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.CancelReviewAudit(callCtx, &pb.CancelReviewAuditRequest{
		ReviewId: cleanReview,
		AuditId:  cleanAudit,
		Reason:   strings.TrimSpace(reason),
	})
	if err != nil {
		return api.ReviewAuditDetailResponse{}, wrapGRPCError(callCtx, err)
	}
	return reviewAuditDetailResponseFromProto(resp.GetAudit()), nil
}

// ReplyReviewFinding posts a reviewer follow-up or rebuttal reply on a finding.
func (c *Client) ReplyReviewFinding(ctx context.Context, reviewID, auditID string, findingID int64, req *api.ReplyReviewFindingRequest) (api.ReviewAuditDetailResponse, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" || findingID <= 0 {
		return api.ReviewAuditDetailResponse{}, invalidArgError("review id, audit id, and positive finding id are required")
	}
	if req == nil {
		req = &api.ReplyReviewFindingRequest{}
	}
	stance, err := findingStanceToProto(req.Stance)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	sev, err := findingSeverityToProto(req.UpdatedSeverity)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	lik, err := findingLikelihoodToProto(req.UpdatedLikelihood)
	if err != nil {
		return api.ReviewAuditDetailResponse{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.ReplyReviewFinding(callCtx, &pb.ReplyReviewFindingRequest{
		ReviewId:          cleanReview,
		AuditId:           cleanAudit,
		FindingId:         findingID,
		ReplyToMessageId:  req.ReplyToMessageID,
		Reviewer:          req.Reviewer,
		SessionId:         req.SessionID,
		Stance:            stance,
		BodyMd:            req.BodyMD,
		UpdatedSeverity:   sev,
		UpdatedLikelihood: lik,
		References:        codeReferencesToProto(req.References),
	})
	if err != nil {
		return api.ReviewAuditDetailResponse{}, wrapGRPCError(callCtx, err)
	}
	return reviewAuditDetailResponseFromProto(resp.GetAudit()), nil
}
