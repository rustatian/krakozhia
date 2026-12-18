package grpcserver

import (
	"context"
	"errors"
	"strings"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/reviewsvc"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type reviewServer struct {
	pb.UnimplementedReviewServiceServer
	srv *server.Server
}

func (s *reviewServer) CreateReview(ctx context.Context, req *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error) {
	origin, err := snapshotOriginFromProto(req.GetSnapshotOrigin())
	if err != nil {
		return nil, toGRPCError(err)
	}
	files, err := reviewFileInputsFromProto(req.GetFiles())
	if err != nil {
		return nil, toGRPCError(err)
	}
	res, err := s.srv.Reviews().Create(ctx, &store.CreateReviewInput{
		Project:        req.GetProject(),
		RepoFullName:   req.GetRepoFullName(),
		Title:          req.GetTitle(),
		Branch:         req.GetBranch(),
		BaseRef:        req.GetBaseRef(),
		BaseSHA:        req.GetBaseSha(),
		HeadSHA:        req.GetHeadSha(),
		DesignDocID:    req.GetDesignDocId(),
		SnapshotOrigin: origin,
		SourceAgent:    req.GetSourceAgent(),
		Files:          files,
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.CreateReviewResponse{
		ReviewId: res.ReviewID,
		Project:  res.Project,
		Revision: clampInt32(res.Revision),
		Status:   reviewStatusToProto(res.Status),
		Url:      res.URL,
		Files:    reviewFileManifestsToProto(res.Files),
	}, nil
}

func (s *reviewServer) AddReviewRevision(ctx context.Context, req *pb.AddReviewRevisionRequest) (*pb.AddReviewRevisionResponse, error) {
	origin, err := snapshotOriginFromProto(req.GetSnapshotOrigin())
	if err != nil {
		return nil, toGRPCError(err)
	}
	files, err := reviewFileInputsFromProto(req.GetFiles())
	if err != nil {
		return nil, toGRPCError(err)
	}
	res, err := s.srv.Reviews().AddRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID:       req.GetReviewId(),
		RepoFullName:   req.GetRepoFullName(),
		Title:          req.GetTitle(),
		HeadSHA:        req.GetHeadSha(),
		DesignDocID:    req.GetDesignDocId(),
		SnapshotOrigin: origin,
		SourceAgent:    req.GetSourceAgent(),
		Files:          files,
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.AddReviewRevisionResponse{
		ReviewId: res.ReviewID,
		Project:  res.Project,
		Revision: clampInt32(res.Revision),
		Status:   reviewStatusToProto(res.Status),
		Url:      res.URL,
		Files:    reviewFileManifestsToProto(res.Files),
	}, nil
}

func (s *reviewServer) SyncReviewBranch(ctx context.Context, req *pb.SyncReviewBranchRequest) (*pb.SyncReviewBranchResponse, error) {
	reviewID := strings.TrimSpace(req.GetReviewId())
	if reviewID == "" {
		return nil, status.Error(codes.InvalidArgument, "review_id is required")
	}
	res, err := s.srv.Reviews().SyncBranch(ctx, reviewID)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SyncReviewBranchResponse{
		ReviewId:    res.ID,
		Revision:    clampInt32(res.Revision),
		HeadSha:     res.HeadSHA,
		BaseSha:     res.BaseSHA,
		Status:      reviewStatusToProto(res.Status),
		Synced:      res.Synced,
		UpToDate:    !res.Synced,
		CommitCount: clampInt32(res.CommitCount),
		Message:     res.Message,
		Url:         s.srv.Reviews().ReviewURL(ctx, reviewID),
	}, nil
}

func (s *reviewServer) ListReviews(ctx context.Context, req *pb.ListReviewsRequest) (*pb.ListReviewsResponse, error) {
	var stFilter string
	if req.GetAllStatuses() {
		stFilter = "all"
	} else {
		var err error
		stFilter, err = reviewStatusFromProto(req.GetStatus())
		if err != nil {
			return nil, toGRPCError(err)
		}
	}
	rows, err := s.srv.Reviews().List(ctx, &store.ReviewFilter{
		Project: strings.TrimSpace(req.GetProject()),
		Status:  stFilter,
		Limit:   int(req.GetLimit()),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.ReviewSummary, 0, len(rows))
	for i := range rows {
		out = append(out, reviewSummaryToProto(rows[i].URL, &rows[i].ReviewSummary))
	}
	return &pb.ListReviewsResponse{Reviews: out}, nil
}

func (s *reviewServer) GetReview(ctx context.Context, req *pb.GetReviewRequest) (*pb.GetReviewResponse, error) {
	if req.GetRevision() < 0 || req.GetCompareRevision() < 0 {
		return nil, status.Error(codes.InvalidArgument, "revision and compare_revision must be non-negative")
	}
	svc := s.srv.Reviews()
	switch req.GetFilesMode() {
	case pb.FilesMode_FILES_MODE_METADATA:
		payload, err := svc.GetPageData(ctx, req.GetReviewId(), int(req.GetRevision()), int(req.GetCompareRevision()))
		if err != nil {
			return nil, toGRPCError(err)
		}
		return &pb.GetReviewResponse{
			Url:              payload.URL,
			AuditWorkflowUrl: payload.AuditWorkflowURL,
			TemporalUiUrl:    payload.TemporalUIURL,
			AgentOnline:      payload.AgentOnline,
			Review:           reviewToProto(&payload.Page.Review),
			DesignDoc:        documentToProto(payload.Page.DesignDoc),
			Revisions:        reviewRevisionInfosToProto(payload.Page.Revisions),
			Revision:         reviewRevisionToProto(&payload.Page.Revision),
			FilesMeta:        reviewFilesMetaToProto(payload.Page.Files),
			CompareFilesMeta: reviewFilesMetaToProto(payload.CompareFilesMeta),
			Comments:         reviewCommentThreadsToProto(payload.Page.Comments),
			LatestAudit:      reviewAuditDetailToProto(svc, payload.Page.LatestAudit, payload.AuditWorkflowURL),
		}, nil
	case pb.FilesMode_FILES_MODE_UNSPECIFIED, pb.FilesMode_FILES_MODE_FULL:
	default:
		return nil, status.Errorf(codes.InvalidArgument, "invalid files_mode %d", req.GetFilesMode())
	}

	detail, err := svc.GetDetail(ctx, req.GetReviewId(), int(req.GetRevision()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	var designDoc *pb.Document
	if detail.Review.DesignDocID != "" && s.srv.Store() != nil {
		if doc, dErr := s.srv.Store().GetDocument(ctx, detail.Review.DesignDocID, 0); dErr == nil {
			designDoc = documentToProto(&doc)
		} else if !errors.Is(dErr, store.ErrNotFound) {
			return nil, toGRPCError(dErr)
		}
	}
	var compareMeta []*pb.ReviewFileMeta
	if req.GetCompareRevision() > 0 && s.srv.Store() != nil {
		if int(req.GetCompareRevision()) >= detail.Revision.Revision {
			return nil, status.Error(codes.InvalidArgument, "compare_revision must be less than target revision")
		}
		baseFiles, err := s.srv.Store().GetReviewFilesMeta(ctx, detail.Review.ID, int(req.GetCompareRevision()))
		if err != nil {
			return nil, toGRPCError(err)
		}
		headMeta := make([]store.ReviewFileMeta, 0, len(detail.Files))
		for i := range detail.Files {
			f := &detail.Files[i]
			headMeta = append(headMeta, store.ReviewFileMeta{
				ID:            f.ID,
				ReviewID:      f.ReviewID,
				Revision:      f.Revision,
				Path:          f.Path,
				OldPath:       f.OldPath,
				ChangeType:    f.ChangeType,
				Language:      f.Language,
				AddedLines:    f.AddedLines,
				DeletedLines:  f.DeletedLines,
				BeforeSHA:     f.BeforeSHA,
				AfterSHA:      f.AfterSHA,
				OmittedReason: f.OmittedReason,
				Viewed:        f.Viewed,
			})
		}
		compareMeta = reviewFilesMetaToProto(reviewsvc.BuildCompareFilesMeta(baseFiles, headMeta))
	}
	return &pb.GetReviewResponse{
		Url:              detail.URL,
		AuditWorkflowUrl: detail.AuditWorkflowURL,
		TemporalUiUrl:    svc.TemporalUIURL(),
		AgentOnline:      svc.IsAgentOnline(detail.Review.ID),
		Review:           reviewToProto(&detail.Review),
		DesignDoc:        designDoc,
		Revisions:        reviewRevisionInfosToProto(detail.Revisions),
		Revision:         reviewRevisionToProto(&detail.Revision),
		Files:            reviewFilesToProto(detail.Files),
		CompareFilesMeta: compareMeta,
		WhyNotes:         reviewWhyNotesToProto(detail.WhyNotes),
		Comments:         reviewCommentThreadsToProto(detail.Comments),
		LatestAudit:      reviewAuditDetailToProto(svc, detail.LatestAudit, detail.AuditWorkflowURL),
	}, nil
}

func (s *reviewServer) GetReviewFile(ctx context.Context, req *pb.GetReviewFileRequest) (*pb.GetReviewFileResponse, error) {
	file, err := s.srv.Reviews().GetFile(ctx, req.GetReviewId(), req.GetFileId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.GetReviewFileResponse{File: reviewFileToProto(&file)}, nil
}

func (s *reviewServer) CompareReviewFile(ctx context.Context, req *pb.CompareReviewFileRequest) (*pb.CompareReviewFileResponse, error) {
	res, err := s.srv.Reviews().CompareFile(
		ctx,
		req.GetReviewId(),
		int(req.GetBaseRevision()),
		int(req.GetHeadRevision()),
		req.GetPath(),
	)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.CompareReviewFileResponse{
		Path:          res.Path,
		OldPath:       res.OldPath,
		ChangeType:    fileChangeTypeToProto(res.ChangeType),
		Language:      res.Language,
		BeforeContent: res.BeforeContent,
		AfterContent:  res.AfterContent,
		OmittedReason: res.OmittedReason,
		Unchanged:     res.Unchanged,
	}, nil
}

func (s *reviewServer) SetReviewFileViewed(ctx context.Context, req *pb.SetReviewFileViewedRequest) (*pb.SetReviewFileViewedResponse, error) {
	viewed, err := s.srv.Reviews().SetFileViewed(ctx, req.GetReviewId(), req.GetFileId(), req.GetViewed())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SetReviewFileViewedResponse{
		FileId: req.GetFileId(),
		Viewed: viewed,
	}, nil
}

func (s *reviewServer) UpdateReviewStatus(ctx context.Context, req *pb.UpdateReviewStatusRequest) (*pb.UpdateReviewStatusResponse, error) {
	if req.GetExpectedRevision() < 0 {
		return nil, status.Error(codes.InvalidArgument, "expected_revision must be non-negative")
	}
	st, err := reviewStatusFromProto(req.GetStatus())
	if err != nil {
		return nil, toGRPCError(err)
	}
	updated, err := s.srv.Reviews().UpdateStatus(ctx, req.GetReviewId(), st, int(req.GetExpectedRevision()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.UpdateReviewStatusResponse{Review: reviewToProto(&updated)}, nil
}

func (s *reviewServer) DeleteReview(ctx context.Context, req *pb.DeleteReviewRequest) (*pb.DeleteReviewResponse, error) {
	id := strings.TrimSpace(req.GetReviewId())
	if id == "" {
		return nil, status.Error(codes.InvalidArgument, "review_id is required")
	}
	if err := s.srv.Reviews().Delete(ctx, id); err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.DeleteReviewResponse{Deleted: id}, nil
}

func (s *reviewServer) CreateReviewComment(ctx context.Context, req *pb.CreateReviewCommentRequest) (*pb.CreateReviewCommentResponse, error) {
	if req.GetRevision() < 0 {
		return nil, status.Error(codes.InvalidArgument, "revision must be non-negative")
	}
	side, err := commentSideFromProto(req.GetSide())
	if err != nil {
		return nil, toGRPCError(err)
	}
	created, err := s.srv.Reviews().CreateComment(ctx, &store.AddReviewCommentInput{
		ReviewID:    req.GetReviewId(),
		Revision:    int(req.GetRevision()),
		ParentID:    req.ParentId,
		FilePath:    req.GetFilePath(),
		Side:        side,
		StartLine:   int(req.GetStartLine()),
		EndLine:     int(req.GetEndLine()),
		CodeSnippet: req.GetCodeSnippet(),
		Body:        req.GetBody(),
		References:  codeReferencesFromProto(req.GetReferences()),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.CreateReviewCommentResponse{Comment: reviewCommentToProto(&created)}, nil
}

func (s *reviewServer) UpdateReviewCommentStatus(ctx context.Context, req *pb.UpdateReviewCommentStatusRequest) (*pb.UpdateReviewCommentStatusResponse, error) {
	if req.GetCommentId() <= 0 {
		return nil, status.Error(codes.InvalidArgument, "positive comment_id is required")
	}
	st, err := commentStatusFromProto(req.GetStatus())
	if err != nil {
		return nil, toGRPCError(err)
	}
	updated, err := s.srv.Reviews().UpdateCommentStatus(ctx, req.GetReviewId(), req.GetCommentId(), st)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.UpdateReviewCommentStatusResponse{Comment: reviewCommentToProto(&updated)}, nil
}

func (s *reviewServer) GetReviewAuditContext(ctx context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
	if req.GetRevision() < 0 || req.GetBaseRevision() < 0 {
		return nil, status.Error(codes.InvalidArgument, "revision and base_revision must be non-negative")
	}
	svc := s.srv.Reviews()
	res, err := svc.GetAuditContext(ctx, req.GetReviewId(), int(req.GetRevision()), int(req.GetBaseRevision()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	learnings := make([]*pb.Learning, 0, len(res.Learnings))
	for i := range res.Learnings {
		learnings = append(learnings, learningToProto(&res.Learnings[i]))
	}
	return &pb.GetReviewAuditContextResponse{
		ReviewDetail:       reviewAuditDetailPayloadToProto(svc, &res.ReviewDetail),
		BaseDetail:         reviewAuditDetailPayloadToProto(svc, res.BaseDetail),
		DesignDoc:          documentToProto(res.DesignDoc),
		GlobalInstructions: globalInstructionsToProto(res.GlobalInstructions),
		Learnings:          learnings,
		PriorAudit:         reviewAuditDetailToProto(svc, res.PriorAudit, ""),
	}, nil
}

func (s *reviewServer) StartReviewAudit(ctx context.Context, req *pb.StartReviewAuditRequest) (*pb.StartReviewAuditResponse, error) {
	if req.GetRevision() < 0 || req.GetBaseRevision() < 0 {
		return nil, status.Error(codes.InvalidArgument, "revision and base_revision must be non-negative")
	}
	mode, err := auditModeFromProto(req.GetMode())
	if err != nil {
		return nil, toGRPCError(err)
	}
	svc := s.srv.Reviews()
	res, err := svc.StartAudit(ctx, req.GetReviewId(), &api.StartReviewAuditRequest{
		Revision:     int(req.GetRevision()),
		Mode:         mode,
		BaseRevision: int(req.GetBaseRevision()),
		Reviewers:    req.GetReviewers(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.StartReviewAuditResponse{
		Audit: reviewAuditDetailToProto(svc, &res.ReviewAuditDetail, res.WorkflowURL),
	}, nil
}

func (s *reviewServer) ListReviewAudits(ctx context.Context, req *pb.ListReviewAuditsRequest) (*pb.ListReviewAuditsResponse, error) {
	svc := s.srv.Reviews()
	res, err := svc.ListAudits(ctx, req.GetReviewId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	audits := make([]*pb.ReviewAudit, 0, len(res.Audits))
	for i := range res.Audits {
		audits = append(audits, reviewAuditToProto(&res.Audits[i]))
	}
	var latest *pb.ReviewAuditDetail
	if res.LatestAudit != nil {
		latest = reviewAuditDetailToProto(svc, &res.LatestAudit.ReviewAuditDetail, res.LatestAudit.WorkflowURL)
	}
	return &pb.ListReviewAuditsResponse{
		Audits:      audits,
		LatestAudit: latest,
	}, nil
}

func (s *reviewServer) GetReviewAudit(ctx context.Context, req *pb.GetReviewAuditRequest) (*pb.GetReviewAuditResponse, error) {
	svc := s.srv.Reviews()
	res, err := svc.GetAudit(ctx, req.GetReviewId(), req.GetAuditId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.GetReviewAuditResponse{
		Audit: reviewAuditDetailToProto(svc, &res.ReviewAuditDetail, res.WorkflowURL),
	}, nil
}

func (s *reviewServer) CancelReviewAudit(ctx context.Context, req *pb.CancelReviewAuditRequest) (*pb.CancelReviewAuditResponse, error) {
	svc := s.srv.Reviews()
	detail, err := svc.CancelAudit(ctx, req.GetReviewId(), req.GetAuditId(), req.GetReason())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.CancelReviewAuditResponse{
		Audit: reviewAuditDetailToProto(svc, &detail, ""),
	}, nil
}

func (s *reviewServer) GetReviewAuditPrompts(ctx context.Context, req *pb.GetReviewAuditPromptsRequest) (*pb.GetReviewAuditPromptsResponse, error) {
	prompts, err := s.srv.Reviews().GetAuditPrompts(ctx, req.GetReviewId(), req.GetAuditId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.ReviewAuditRunPrompt, 0, len(prompts))
	for i := range prompts {
		p := &prompts[i]
		out = append(out, &pb.ReviewAuditRunPrompt{
			Reviewer:        p.Reviewer,
			Status:          auditRunStatusToProto(p.Status),
			PromptMd:        p.PromptMD,
			InjectedContext: injectedContextItemsToProto(p.InjectedContext),
			StartedAt:       toTimestampPtr(p.StartedAt),
			FinishedAt:      toTimestampPtr(p.FinishedAt),
		})
	}
	return &pb.GetReviewAuditPromptsResponse{Prompts: out}, nil
}

func (s *reviewServer) UpdateReviewAuditRunStatus(ctx context.Context, req *pb.UpdateReviewAuditRunStatusRequest) (*pb.UpdateReviewAuditRunStatusResponse, error) {
	st, err := auditRunStatusFromProto(req.GetStatus())
	if err != nil {
		return nil, toGRPCError(err)
	}
	run, err := s.srv.Reviews().UpdateAuditRunStatus(ctx, &store.UpdateReviewAuditRunInput{
		ReviewID:        req.GetReviewId(),
		AuditID:         req.GetAuditId(),
		Reviewer:        req.GetReviewer(),
		Status:          st,
		StageMessage:    req.GetStageMessage(),
		SessionID:       req.GetSessionId(),
		ErrorMessage:    req.GetErrorMessage(),
		PromptMD:        req.GetPromptMd(),
		InjectedContext: injectedContextItemsFromProto(req.GetInjectedContext()),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.UpdateReviewAuditRunStatusResponse{Run: reviewAuditRunToProto(&run)}, nil
}

func (s *reviewServer) CompleteReviewAuditRun(ctx context.Context, req *pb.CompleteReviewAuditRunRequest) (*pb.CompleteReviewAuditRunResponse, error) {
	findings := make([]store.ReviewFindingInput, 0, len(req.GetFindings()))
	for _, f := range req.GetFindings() {
		if f == nil {
			continue
		}
		sev, err := findingSeverityFromProto(f.GetSeverity())
		if err != nil {
			return nil, toGRPCError(err)
		}
		like, err := findingLikelihoodFromProto(f.GetLikelihood())
		if err != nil {
			return nil, toGRPCError(err)
		}
		cat, err := findingCategoryFromProto(f.GetCategory())
		if err != nil {
			return nil, toGRPCError(err)
		}
		side, err := commentSideFromProto(f.GetSide())
		if err != nil {
			return nil, toGRPCError(err)
		}
		findings = append(findings, store.ReviewFindingInput{
			Severity:       sev,
			Likelihood:     like,
			Category:       cat,
			FilePath:       f.GetFilePath(),
			Side:           side,
			StartLine:      int(f.GetStartLine()),
			EndLine:        int(f.GetEndLine()),
			Title:          f.GetTitle(),
			BodyMD:         f.GetBodyMd(),
			TriggerMD:      f.GetTriggerMd(),
			SuggestedFixMD: f.GetSuggestedFixMd(),
			References:     codeReferencesFromProto(f.GetReferences()),
		})
	}
	svc := s.srv.Reviews()
	res, err := svc.CompleteAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  req.GetReviewId(),
		AuditID:   req.GetAuditId(),
		Reviewer:  req.GetReviewer(),
		SessionID: req.GetSessionId(),
		SummaryMD: req.GetSummaryMd(),
		Findings:  findings,
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.CompleteReviewAuditRunResponse{
		Audit: reviewAuditDetailToProto(svc, &res.ReviewAuditDetail, res.WorkflowURL),
	}, nil
}

func (s *reviewServer) FailReviewAuditRun(ctx context.Context, req *pb.FailReviewAuditRunRequest) (*pb.FailReviewAuditRunResponse, error) {
	svc := s.srv.Reviews()
	res, err := svc.FailAuditRun(ctx, req.GetReviewId(), req.GetAuditId(), req.GetReviewer(), req.GetSessionId(), req.GetErrorMessage())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.FailReviewAuditRunResponse{
		Audit: reviewAuditDetailToProto(svc, &res.ReviewAuditDetail, res.WorkflowURL),
	}, nil
}

func (s *reviewServer) RetryReviewAuditRun(ctx context.Context, req *pb.RetryReviewAuditRunRequest) (*pb.RetryReviewAuditRunResponse, error) {
	svc := s.srv.Reviews()
	detail, err := svc.RetryAuditRun(ctx, req.GetReviewId(), req.GetAuditId(), req.GetReviewer())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.RetryReviewAuditRunResponse{
		Audit: reviewAuditDetailToProto(svc, &detail, ""),
	}, nil
}

func (s *reviewServer) FinalizeReviewAudit(ctx context.Context, req *pb.FinalizeReviewAuditRequest) (*pb.FinalizeReviewAuditResponse, error) {
	failed := make([]store.FailedReviewerRun, 0, len(req.GetFailedReviewers()))
	for _, fr := range req.GetFailedReviewers() {
		if fr == nil {
			continue
		}
		failed = append(failed, store.FailedReviewerRun{
			Reviewer: fr.GetReviewer(),
			Error:    fr.GetError(),
		})
	}
	svc := s.srv.Reviews()
	res, err := svc.FinalizeAudit(ctx, &store.FinalizeReviewAuditInput{
		ReviewID:        req.GetReviewId(),
		AuditID:         req.GetAuditId(),
		FailedReviewers: failed,
		RebuttalFailure: req.GetRebuttalFailure(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.FinalizeReviewAuditResponse{
		Audit: reviewAuditDetailToProto(svc, &res.ReviewAuditDetail, res.WorkflowURL),
	}, nil
}

func (s *reviewServer) AskReviewFinding(ctx context.Context, req *pb.AskReviewFindingRequest) (*pb.AskReviewFindingResponse, error) {
	if req.GetFindingId() <= 0 {
		return nil, status.Error(codes.InvalidArgument, "positive finding_id is required")
	}
	svc := s.srv.Reviews()
	detail, err := svc.AskFinding(ctx, req.GetReviewId(), req.GetAuditId(), req.GetFindingId(), req.GetBodyMd())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.AskReviewFindingResponse{
		Audit: reviewAuditDetailToProto(svc, &detail, ""),
	}, nil
}

func (s *reviewServer) ReplyReviewFinding(ctx context.Context, req *pb.ReplyReviewFindingRequest) (*pb.ReplyReviewFindingResponse, error) {
	if req.GetFindingId() <= 0 {
		return nil, status.Error(codes.InvalidArgument, "positive finding_id is required")
	}
	stance, err := findingStanceFromProto(req.GetStance())
	if err != nil {
		return nil, toGRPCError(err)
	}
	updatedSeverity, err := findingSeverityFromProto(req.GetUpdatedSeverity())
	if err != nil {
		return nil, toGRPCError(err)
	}
	updatedLikelihood, err := findingLikelihoodFromProto(req.GetUpdatedLikelihood())
	if err != nil {
		return nil, toGRPCError(err)
	}
	svc := s.srv.Reviews()
	res, err := svc.ReplyFinding(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:          req.GetReviewId(),
		AuditID:           req.GetAuditId(),
		FindingID:         req.GetFindingId(),
		ReplyToMessageID:  req.GetReplyToMessageId(),
		Reviewer:          req.GetReviewer(),
		SessionID:         req.GetSessionId(),
		Stance:            stance,
		BodyMD:            req.GetBodyMd(),
		UpdatedSeverity:   updatedSeverity,
		UpdatedLikelihood: updatedLikelihood,
		References:        codeReferencesFromProto(req.GetReferences()),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.ReplyReviewFindingResponse{
		Audit: reviewAuditDetailToProto(svc, &res.ReviewAuditDetail, res.WorkflowURL),
	}, nil
}

func (s *reviewServer) SetReviewFindingDecision(ctx context.Context, req *pb.SetReviewFindingDecisionRequest) (*pb.SetReviewFindingDecisionResponse, error) {
	if req.GetFindingId() <= 0 {
		return nil, status.Error(codes.InvalidArgument, "positive finding_id is required")
	}
	dec, err := findingFixDecisionFromProto(req.GetDecision())
	if err != nil {
		return nil, toGRPCError(err)
	}
	svc := s.srv.Reviews()
	detail, err := svc.SetFindingDecision(ctx, req.GetReviewId(), req.GetAuditId(), req.GetFindingId(), dec)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SetReviewFindingDecisionResponse{
		Audit: reviewAuditDetailToProto(svc, &detail, ""),
	}, nil
}

func (s *reviewServer) StageConfirmedFindings(ctx context.Context, req *pb.StageConfirmedFindingsRequest) (*pb.StageConfirmedFindingsResponse, error) {
	svc := s.srv.Reviews()
	detail, err := svc.StageConfirmedFindings(ctx, req.GetReviewId(), req.GetAuditId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.StageConfirmedFindingsResponse{
		Audit: reviewAuditDetailToProto(svc, &detail, ""),
	}, nil
}

func (s *reviewServer) SubmitReviewFixPlan(ctx context.Context, req *pb.SubmitReviewFixPlanRequest) (*pb.SubmitReviewFixPlanResponse, error) {
	svc := s.srv.Reviews()
	detail, err := svc.SubmitFixPlan(ctx, req.GetReviewId(), req.GetAuditId(), req.GetApprovedFindingIds(), req.GetUseQueued())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SubmitReviewFixPlanResponse{
		Audit: reviewAuditDetailToProto(svc, &detail, ""),
	}, nil
}

func (s *reviewServer) WatchReviewEvents(req *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
	var isAgent bool
	switch req.GetRole() {
	case pb.StreamRole_STREAM_ROLE_AGENT:
		isAgent = true
	case pb.StreamRole_STREAM_ROLE_VIEWER:
		isAgent = false
	default:
		return status.Error(codes.InvalidArgument, "role must be STREAM_ROLE_AGENT or STREAM_ROLE_VIEWER")
	}

	err := s.srv.Reviews().Watch(
		stream.Context(),
		reviewsvc.WatchOptions{
			ReviewID:               req.GetReviewId(),
			IsAgent:                isAgent,
			AfterComment:           req.GetAfterComment(),
			IgnoreApproved:         req.GetIgnoreApproved(),
			IgnoreApprovedRevision: int(req.GetIgnoreApprovedRevision()),
		},
		func(init reviewsvc.WatchInitialState) error {
			return stream.Send(&pb.WatchReviewEventsResponse{
				Payload: &pb.WatchReviewEventsResponse_InitialState{
					InitialState: &pb.ReviewInitialState{
						ReviewId:          init.ReviewID,
						ReviewStatus:      reviewStatusToProto(init.ReviewStatus),
						CurrentRevision:   clampInt32(init.CurrentRevision),
						AgentStatus:       agentPresenceToProto(init.AgentStatus),
						Watchers:          clampInt32(init.Watchers),
						ReplyingCommentId: init.ReplyingCommentID,
					},
				},
			})
		},
		func(ev api.ReviewEvent) error {
			return stream.Send(&pb.WatchReviewEventsResponse{
				Payload: &pb.WatchReviewEventsResponse_Event{
					Event: reviewEventToProto(&ev),
				},
			})
		},
	)
	return toGRPCError(err)
}
