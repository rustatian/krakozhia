package grpcserver

import (
	"context"
	"strings"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/tutorialsvc"
)

const archiveChunkBytes = 64 << 10

type tutorialServer struct {
	pb.UnimplementedTutorialServiceServer
	srv *server.Server
}

func (s *tutorialServer) CreateTutorial(ctx context.Context, req *pb.CreateTutorialRequest) (*pb.CreateTutorialResponse, error) {
	res, err := s.srv.Tutorials().Create(ctx, &store.CreateTutorialInput{
		Project:     req.GetProject(),
		ReviewID:    req.ReviewId,
		Title:       req.GetTitle(),
		Subtitle:    req.GetSubtitle(),
		Language:    req.GetLanguage(),
		FocusPrompt: req.GetFocusPrompt(),
		SourceAgent: req.GetSourceAgent(),
		Manual:      req.GetManual(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.CreateTutorialResponse{
		Tutorial: tutorialSummaryToProto(res.URL, &res.TutorialSummary),
	}, nil
}

func (s *tutorialServer) RequestTutorialFromReview(ctx context.Context, req *pb.RequestTutorialFromReviewRequest) (*pb.RequestTutorialFromReviewResponse, error) {
	svc := s.srv.Tutorials()
	tut, err := svc.RequestFromReview(ctx, req.GetReviewId(), req.GetFocusPrompt())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.RequestTutorialFromReviewResponse{
		Tutorial: tutorialToProto(&tut),
		Url:      svc.TutorialURL(tut.ID),
	}, nil
}

func (s *tutorialServer) ListTutorials(ctx context.Context, req *pb.ListTutorialsRequest) (*pb.ListTutorialsResponse, error) {
	var stFilter string
	if req.GetAllStatuses() {
		stFilter = "all"
	} else {
		var err error
		stFilter, err = tutorialStatusFromProto(req.GetStatus())
		if err != nil {
			return nil, toGRPCError(err)
		}
	}
	rows, err := s.srv.Tutorials().List(ctx, &store.TutorialFilter{
		Project:  strings.TrimSpace(req.GetProject()),
		ReviewID: strings.TrimSpace(req.GetReviewId()),
		Status:   stFilter,
		Limit:    int(req.GetLimit()),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.TutorialSummary, 0, len(rows))
	for i := range rows {
		out = append(out, tutorialSummaryToProto(rows[i].URL, &rows[i].TutorialSummary))
	}
	return &pb.ListTutorialsResponse{Tutorials: out}, nil
}

func (s *tutorialServer) GetTutorial(ctx context.Context, req *pb.GetTutorialRequest) (*pb.GetTutorialResponse, error) {
	svc := s.srv.Tutorials()
	switch req.GetFilesMode() {
	case pb.FilesMode_FILES_MODE_METADATA:
		payload, err := svc.GetPageData(ctx, req.GetTutorialId())
		if err != nil {
			return nil, toGRPCError(err)
		}
		steps := make([]*pb.TutorialStep, 0, len(payload.Page.Steps))
		for i := range payload.Page.Steps {
			steps = append(steps, tutorialStepToProto(&payload.Page.Steps[i]))
		}
		return &pb.GetTutorialResponse{
			Url:          payload.URL,
			WorkerOnline: payload.WorkerOnline,
			Tutorial:     tutorialToProto(&payload.Page.Tutorial),
			Steps:        steps,
			FilesMeta:    tutorialFilesMetaToProto(payload.Page.Files),
			Notes:        tutorialNotesToProto(payload.Page.Notes),
			Comments:     tutorialCommentThreadsToProto(payload.Page.Comments),
		}, nil
	case pb.FilesMode_FILES_MODE_UNSPECIFIED, pb.FilesMode_FILES_MODE_FULL:
	default:
		return nil, status.Errorf(codes.InvalidArgument, "invalid files_mode %d", req.GetFilesMode())
	}

	detail, err := svc.GetDetail(ctx, req.GetTutorialId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	steps := make([]*pb.TutorialStep, 0, len(detail.Steps))
	for i := range detail.Steps {
		steps = append(steps, tutorialStepToProto(&detail.Steps[i]))
	}
	return &pb.GetTutorialResponse{
		Url:          detail.URL,
		WorkerOnline: svc.IsWorkerOnline(detail.Tutorial.ID),
		Tutorial:     tutorialToProto(&detail.Tutorial),
		Steps:        steps,
		Files:        tutorialFilesToProto(detail.Files),
		Notes:        tutorialNotesToProto(detail.Notes),
		Comments:     tutorialCommentThreadsToProto(detail.Comments),
	}, nil
}

func (s *tutorialServer) DeleteTutorial(ctx context.Context, req *pb.DeleteTutorialRequest) (*pb.DeleteTutorialResponse, error) {
	id := strings.TrimSpace(req.GetTutorialId())
	if err := s.srv.Tutorials().Delete(ctx, id); err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.DeleteTutorialResponse{Deleted: id}, nil
}

func (s *tutorialServer) PushTutorialSteps(ctx context.Context, req *pb.PushTutorialStepsRequest) (*pb.PushTutorialStepsResponse, error) {
	steps, err := tutorialStepUploadsFromProto(req.GetSteps())
	if err != nil {
		return nil, toGRPCError(err)
	}
	res, err := s.srv.Tutorials().PushSteps(ctx, req.GetTutorialId(), req.GetClaimToken(), steps)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.PushTutorialStepsResponse{
		TutorialId: res.TutorialID,
		Url:        res.URL,
		Steps:      tutorialStepManifestsToProto(res.Steps),
	}, nil
}

func (s *tutorialServer) ClaimTutorial(ctx context.Context, req *pb.ClaimTutorialRequest) (*pb.ClaimTutorialResponse, error) {
	res, err := s.srv.Tutorials().Claim(ctx, req.GetTutorialId(), req.GetWorkerId(), int(req.GetStaleAfterSeconds()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.ClaimTutorialResponse{
		Claimed:  res.Claimed,
		Tutorial: tutorialToProto(&res.Tutorial),
	}, nil
}

func (s *tutorialServer) HeartbeatTutorial(ctx context.Context, req *pb.HeartbeatTutorialRequest) (*pb.HeartbeatTutorialResponse, error) {
	err := s.srv.Tutorials().Heartbeat(ctx, req.GetTutorialId(), &api.HeartbeatTutorialRequest{
		WorkerID:             req.GetWorkerId(),
		ClaimToken:           req.GetClaimToken(),
		StatusMessage:        req.GetStatusMessage(),
		SourceConversationID: req.GetSourceConversationId(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.HeartbeatTutorialResponse{Status: "ok"}, nil
}

func (s *tutorialServer) UpdateTutorialStatus(ctx context.Context, req *pb.UpdateTutorialStatusRequest) (*pb.UpdateTutorialStatusResponse, error) {
	st, err := tutorialStatusFromProto(req.GetStatus())
	if err != nil {
		return nil, toGRPCError(err)
	}
	updated, err := s.srv.Tutorials().UpdateStatus(ctx, &api.UpdateTutorialStatusRequest{
		TutorialID:           req.GetTutorialId(),
		Status:               st,
		StatusMessage:        req.GetStatusMessage(),
		ErrorMessage:         req.GetErrorMessage(),
		SourceConversationID: req.GetSourceConversationId(),
		ClaimToken:           req.GetClaimToken(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.UpdateTutorialStatusResponse{Tutorial: tutorialToProto(&updated)}, nil
}

func (s *tutorialServer) RetryTutorial(ctx context.Context, req *pb.RetryTutorialRequest) (*pb.RetryTutorialResponse, error) {
	updated, err := s.srv.Tutorials().Retry(ctx, req.GetTutorialId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.RetryTutorialResponse{Tutorial: tutorialToProto(&updated)}, nil
}

func (s *tutorialServer) CancelTutorial(ctx context.Context, req *pb.CancelTutorialRequest) (*pb.CancelTutorialResponse, error) {
	updated, err := s.srv.Tutorials().Cancel(ctx, req.GetTutorialId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.CancelTutorialResponse{Tutorial: tutorialToProto(&updated)}, nil
}

func (s *tutorialServer) GetTutorialStepFiles(ctx context.Context, req *pb.GetTutorialStepFilesRequest) (*pb.GetTutorialStepFilesResponse, error) {
	res, _, err := s.srv.Tutorials().GetStepFiles(ctx, req.GetTutorialId(), int(req.GetStepIndex()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.GetTutorialStepFilesResponse{
		TutorialId: res.TutorialID,
		StepIndex:  clampInt32(res.StepIndex),
		Files:      tutorialFilesToProto(res.Files),
	}, nil
}

func (s *tutorialServer) SetTutorialStepCompleted(ctx context.Context, req *pb.SetTutorialStepCompletedRequest) (*pb.SetTutorialStepCompletedResponse, error) {
	step, err := s.srv.Tutorials().SetStepCompleted(ctx, req.GetTutorialId(), int(req.GetStepIndex()), req.GetCompleted())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SetTutorialStepCompletedResponse{Step: tutorialStepToProto(&step)}, nil
}

func (s *tutorialServer) CreateTutorialComment(ctx context.Context, req *pb.CreateTutorialCommentRequest) (*pb.CreateTutorialCommentResponse, error) {
	if req.GetStepIndex() < 0 {
		return nil, status.Error(codes.InvalidArgument, "step_index must be non-negative")
	}
	if req.ParentId != nil && req.GetParentId() <= 0 {
		return nil, status.Error(codes.InvalidArgument, "parent_id must be positive")
	}
	side, err := commentSideFromProto(req.GetSide())
	if err != nil {
		return nil, toGRPCError(err)
	}
	created, err := s.srv.Tutorials().CreateComment(ctx, &store.AddTutorialCommentInput{
		TutorialID:  req.GetTutorialId(),
		StepIndex:   int(req.GetStepIndex()),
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
	return &pb.CreateTutorialCommentResponse{Comment: tutorialCommentToProto(&created)}, nil
}

func (s *tutorialServer) UpdateTutorialCommentStatus(ctx context.Context, req *pb.UpdateTutorialCommentStatusRequest) (*pb.UpdateTutorialCommentStatusResponse, error) {
	if req.GetCommentId() <= 0 {
		return nil, status.Error(codes.InvalidArgument, "positive comment_id is required")
	}
	st, err := commentStatusFromProto(req.GetStatus())
	if err != nil {
		return nil, toGRPCError(err)
	}
	updated, err := s.srv.Tutorials().UpdateCommentStatus(ctx, req.GetTutorialId(), req.GetCommentId(), st)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.UpdateTutorialCommentStatusResponse{Comment: tutorialCommentToProto(&updated)}, nil
}

func (s *tutorialServer) DownloadTutorialArchive(req *pb.DownloadTutorialArchiveRequest, stream grpc.ServerStreamingServer[pb.DownloadTutorialArchiveResponse]) error {
	var stepIdx *int
	if req.StepIndex != nil {
		stepIdx = new(int(req.GetStepIndex()))
	}
	filename, data, err := s.srv.Tutorials().BuildArchive(stream.Context(), req.GetTutorialId(), stepIdx)
	if err != nil {
		return toGRPCError(err)
	}
	total := int64(len(data))
	for off := 0; off < len(data); off += archiveChunkBytes {
		end := min(off+archiveChunkBytes, len(data))
		chunk := &pb.DownloadTutorialArchiveResponse{Data: data[off:end]}
		if off == 0 {
			chunk.Filename = filename
			chunk.TotalBytes = total
		}
		if err := stream.Send(chunk); err != nil {
			return err
		}
	}
	return nil
}

func (s *tutorialServer) WatchTutorialEvents(req *pb.WatchTutorialEventsRequest, stream grpc.ServerStreamingServer[pb.WatchTutorialEventsResponse]) error {
	var isWatcher bool
	switch req.GetRole() {
	case pb.StreamRole_STREAM_ROLE_WATCHER:
		isWatcher = true
	case pb.StreamRole_STREAM_ROLE_VIEWER:
		isWatcher = false
	default:
		return status.Error(codes.InvalidArgument, "role must be STREAM_ROLE_WATCHER or STREAM_ROLE_VIEWER")
	}

	err := s.srv.Tutorials().WatchTutorial(
		stream.Context(),
		tutorialsvc.WatchTutorialOptions{
			TutorialID:   req.GetTutorialId(),
			IsWatcher:    isWatcher,
			AfterComment: req.GetAfterComment(),
		},
		func(init tutorialsvc.WatchTutorialInitialState) error {
			return stream.Send(&pb.WatchTutorialEventsResponse{
				Payload: &pb.WatchTutorialEventsResponse_InitialState{
					InitialState: &pb.TutorialInitialState{
						TutorialId:        init.TutorialID,
						Status:            tutorialStatusToProto(init.Status),
						WorkerStatus:      workerPresenceToProto(init.WorkerStatus),
						Workers:           clampInt32(init.Workers),
						ReplyingCommentId: init.ReplyingCommentID,
					},
				},
			})
		},
		func(ev api.TutorialEvent) error {
			return stream.Send(&pb.WatchTutorialEventsResponse{
				Payload: &pb.WatchTutorialEventsResponse_Event{
					Event: tutorialEventToProto(s.srv.Tutorials(), &ev),
				},
			})
		},
	)
	return toGRPCError(err)
}

func (s *tutorialServer) WatchGlobalTutorialEvents(req *pb.WatchGlobalTutorialEventsRequest, stream grpc.ServerStreamingServer[pb.WatchGlobalTutorialEventsResponse]) error {
	err := s.srv.Tutorials().WatchGlobal(
		stream.Context(),
		tutorialsvc.WatchGlobalOptions{
			AfterComment:      req.GetAfterComment(),
			StaleAfterSeconds: int(req.GetStaleAfterSeconds()),
		},
		func(ev api.TutorialEvent) error {
			return stream.Send(&pb.WatchGlobalTutorialEventsResponse{
				Event: tutorialEventToProto(s.srv.Tutorials(), &ev),
			})
		},
	)
	return toGRPCError(err)
}

func (s *tutorialServer) GetTutorialContext(ctx context.Context, req *pb.GetTutorialContextRequest) (*pb.GetTutorialContextResponse, error) {
	if req.GetReviewRevision() < 0 {
		return nil, status.Error(codes.InvalidArgument, "review_revision must be non-negative")
	}
	res, err := s.srv.Tutorials().GetTutorialContext(ctx, req.GetTutorialId(), int(req.GetReviewRevision()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	learnings := make([]*pb.Learning, 0, len(res.Learnings))
	for i := range res.Learnings {
		learnings = append(learnings, learningToProto(&res.Learnings[i]))
	}
	return &pb.GetTutorialContextResponse{
		GlobalInstructions: globalInstructionsToProto(res.GlobalInstructions),
		Learnings:          learnings,
		ReviewSkills:       reviewSkillsToProto(res.ReviewSkills),
	}, nil
}
