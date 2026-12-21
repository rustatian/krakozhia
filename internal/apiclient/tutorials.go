package apiclient

import (
	"context"
	"errors"
	"strings"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/encoding/gzip"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

// CreateTutorial creates a new manual or review-linked tutorial record.
func (c *Client) CreateTutorial(ctx context.Context, req *store.CreateTutorialInput) (api.TutorialSummaryResponse, error) {
	if req == nil {
		req = &store.CreateTutorialInput{}
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.tuts.CreateTutorial(callCtx, &pb.CreateTutorialRequest{
		Project:     req.Project,
		ReviewId:    req.ReviewID,
		Title:       req.Title,
		Subtitle:    req.Subtitle,
		Language:    req.Language,
		FocusPrompt: req.FocusPrompt,
		SourceAgent: req.SourceAgent,
		Manual:      req.Manual,
	})
	if err != nil {
		return api.TutorialSummaryResponse{}, wrapGRPCError(callCtx, err)
	}
	return tutorialSummaryFromProto(c.resolveURL, resp.GetTutorial()), nil
}

// PushTutorialSteps secret-scans and uploads ordered tutorial commit steps.
func (c *Client) PushTutorialSteps(ctx context.Context, tutorialID, claimToken string, steps []store.TutorialStepUploadInput) (api.PushTutorialStepsResponse, error) {
	cleanID := strings.TrimSpace(tutorialID)
	if cleanID == "" {
		return api.PushTutorialStepsResponse{}, errors.New("tutorial id is required")
	}
	pbSteps, err := tutorialStepUploadsToProto(steps)
	if err != nil {
		return api.PushTutorialStepsResponse{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.tuts.PushTutorialSteps(callCtx, &pb.PushTutorialStepsRequest{
		TutorialId: cleanID,
		ClaimToken: strings.TrimSpace(claimToken),
		Steps:      pbSteps,
	}, grpc.UseCompressor(gzip.Name))
	if err != nil {
		return api.PushTutorialStepsResponse{}, wrapGRPCError(callCtx, err)
	}
	return api.PushTutorialStepsResponse{
		TutorialID: resp.GetTutorialId(),
		URL:        c.resolveURL(resp.GetUrl()),
		Steps:      tutorialStepManifestsFromProto(resp.GetSteps()),
	}, nil
}

// ListTutorials lists stored tutorials filtered by project and status.
func (c *Client) ListTutorials(ctx context.Context, project, status string, limit int) ([]api.TutorialSummaryResponse, error) {
	st, allStatuses, err := tutorialStatusFilterToProto(status)
	if err != nil {
		return nil, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.tuts.ListTutorials(callCtx, &pb.ListTutorialsRequest{
		Project:     project,
		Status:      st,
		AllStatuses: allStatuses,
		Limit:       clampInt32(limit),
	})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	out := make([]api.TutorialSummaryResponse, 0, len(resp.GetTutorials()))
	for _, t := range resp.GetTutorials() {
		out = append(out, tutorialSummaryFromProto(c.resolveURL, t))
	}
	return out, nil
}

// GetTutorialContext fetches global instructions, scoped learnings, and tutorial-worker skills for a tutorial.
// When reviewRevision > 0, linked review file scoping uses that exact revision.
func (c *Client) GetTutorialContext(ctx context.Context, tutorialID string, reviewRevision int) (api.TutorialContextResponse, error) {
	cleanID := strings.TrimSpace(tutorialID)
	if cleanID == "" {
		return api.TutorialContextResponse{}, errors.New("tutorial id is required")
	}
	if reviewRevision < 0 {
		return api.TutorialContextResponse{}, errors.New("review revision must be non-negative")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.tuts.GetTutorialContext(callCtx, &pb.GetTutorialContextRequest{
		TutorialId:     cleanID,
		ReviewRevision: clampInt32(reviewRevision),
	})
	if err != nil {
		return api.TutorialContextResponse{}, wrapGRPCError(callCtx, err)
	}
	learnings := make([]store.Learning, 0, len(resp.GetLearnings()))
	for _, l := range resp.GetLearnings() {
		learnings = append(learnings, learningFromProto(l))
	}
	return api.TutorialContextResponse{
		GlobalInstructions: globalInstructionsFromProto(resp.GetGlobalInstructions()),
		Learnings:          learnings,
		ReviewSkills:       reviewSkillsFromProto(resp.GetReviewSkills()),
	}, nil
}

// GetTutorial fetches the full tutorial detail including steps, files, notes, and comment threads.
func (c *Client) GetTutorial(ctx context.Context, tutorialID string) (api.TutorialDetailResponse, error) {
	cleanID := strings.TrimSpace(tutorialID)
	if cleanID == "" {
		return api.TutorialDetailResponse{}, errors.New("tutorial id is required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.tuts.GetTutorial(callCtx, &pb.GetTutorialRequest{
		TutorialId: cleanID,
		FilesMode:  pb.FilesMode_FILES_MODE_FULL,
	})
	if err != nil {
		return api.TutorialDetailResponse{}, wrapGRPCError(callCtx, err)
	}
	return tutorialDetailResponseFromProto(c.resolveURL, resp), nil
}

// DeleteTutorial permanently deletes a tutorial by ID.
func (c *Client) DeleteTutorial(ctx context.Context, tutorialID string) error {
	cleanID := strings.TrimSpace(tutorialID)
	if cleanID == "" {
		return errors.New("tutorial id is required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	_, err := c.tuts.DeleteTutorial(callCtx, &pb.DeleteTutorialRequest{TutorialId: cleanID})
	return wrapGRPCError(callCtx, err)
}

// ClaimTutorial claims or reclaims a requested tutorial lease for a worker.
func (c *Client) ClaimTutorial(ctx context.Context, tutorialID string, req *api.ClaimTutorialRequest) (api.ClaimTutorialResponse, error) {
	cleanID := strings.TrimSpace(tutorialID)
	if cleanID == "" {
		return api.ClaimTutorialResponse{}, errors.New("tutorial id is required")
	}
	if req == nil {
		req = &api.ClaimTutorialRequest{}
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.tuts.ClaimTutorial(callCtx, &pb.ClaimTutorialRequest{
		TutorialId:        cleanID,
		WorkerId:          req.WorkerID,
		StaleAfterSeconds: clampInt32(req.StaleAfterSeconds),
	})
	if err != nil {
		return api.ClaimTutorialResponse{}, wrapGRPCError(callCtx, err)
	}
	return api.ClaimTutorialResponse{
		Claimed:  resp.GetClaimed(),
		Tutorial: tutorialFromProto(resp.GetTutorial()),
	}, nil
}

// HeartbeatTutorial renews a worker's lease on an active tutorial generation job.
func (c *Client) HeartbeatTutorial(ctx context.Context, tutorialID string, req *api.HeartbeatTutorialRequest) error {
	cleanID := strings.TrimSpace(tutorialID)
	if cleanID == "" {
		return errors.New("tutorial id is required")
	}
	if req == nil {
		req = &api.HeartbeatTutorialRequest{}
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	_, err := c.tuts.HeartbeatTutorial(callCtx, &pb.HeartbeatTutorialRequest{
		TutorialId:           cleanID,
		WorkerId:             req.WorkerID,
		ClaimToken:           req.ClaimToken,
		StatusMessage:        req.StatusMessage,
		SourceConversationId: req.SourceConversationID,
	})
	return wrapGRPCError(callCtx, err)
}

// UpdateTutorialStatus updates tutorial status and worker progress metadata.
func (c *Client) UpdateTutorialStatus(ctx context.Context, req *api.UpdateTutorialStatusRequest) (store.Tutorial, error) {
	if req == nil {
		return store.Tutorial{}, errors.New("tutorial status request is required")
	}
	cleanID := strings.TrimSpace(req.TutorialID)
	if cleanID == "" {
		return store.Tutorial{}, errors.New("tutorial id is required")
	}
	st, err := tutorialStatusToProto(req.Status)
	if err != nil {
		return store.Tutorial{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.tuts.UpdateTutorialStatus(callCtx, &pb.UpdateTutorialStatusRequest{
		TutorialId:           cleanID,
		Status:               st,
		StatusMessage:        req.StatusMessage,
		ErrorMessage:         req.ErrorMessage,
		SourceConversationId: req.SourceConversationID,
		ClaimToken:           req.ClaimToken,
	})
	if err != nil {
		return store.Tutorial{}, wrapGRPCError(callCtx, err)
	}
	return tutorialFromProto(resp.GetTutorial()), nil
}

// WatchTutorial waits on the tutorial event stream until an actionable learner comment or status event arrives.
func (c *Client) WatchTutorial(ctx context.Context, tutorialID string, afterComment int64) (api.TutorialEvent, error) {
	cleanID := strings.TrimSpace(tutorialID)
	if cleanID == "" {
		return api.TutorialEvent{}, errors.New("tutorial id is required")
	}
	if afterComment < 0 {
		return api.TutorialEvent{}, errors.New("after_comment must be non-negative")
	}

	var matched api.TutorialEvent
	cursor := afterComment
	err := retryWatchLoop(ctx, func(attemptCtx context.Context) (progressed bool, done bool, err error) {
		stream, err := c.tuts.WatchTutorialEvents(attemptCtx, &pb.WatchTutorialEventsRequest{
			TutorialId:   cleanID,
			Role:         pb.StreamRole_STREAM_ROLE_WATCHER,
			AfterComment: cursor,
		})
		if err != nil {
			return classifyWatchErr(ctx, attemptCtx, err, false)
		}

		for {
			frame, recvErr := stream.Recv()
			if recvErr != nil {
				return classifyWatchErr(ctx, attemptCtx, recvErr, progressed)
			}
			switch payload := frame.GetPayload().(type) {
			case *pb.WatchTutorialEventsResponse_InitialState:
			case *pb.WatchTutorialEventsResponse_Event:
				progressed = true
				ev := tutorialEventFromProto(payload.Event)
				cursor = advanceTutorialCursor(cursor, &ev)
				if isTutorialWatchWakeupEvent(&ev) {
					ev.AfterComment = max(ev.AfterComment, afterComment)
					matched = ev
					return true, true, nil
				}
			}
		}
	})
	if err != nil {
		return api.TutorialEvent{}, err
	}
	return matched, nil
}

// StreamTutorialEvents subscribes to the global tutorial event stream, reconnecting on transient failures.
func (c *Client) StreamTutorialEvents(ctx context.Context, afterComment int64, staleAfter time.Duration, onEvent func(*api.TutorialEvent) error) error {
	if afterComment < 0 {
		return errors.New("after_comment must be non-negative")
	}
	if onEvent == nil {
		return errors.New("event handler is required")
	}
	staleSec := max(int32(0), clampInt32(int(staleAfter.Seconds())))
	cursor := afterComment

	return retryWatchLoop(ctx, func(attemptCtx context.Context) (progressed bool, done bool, err error) {
		stream, err := c.tuts.WatchGlobalTutorialEvents(attemptCtx, &pb.WatchGlobalTutorialEventsRequest{
			AfterComment:      cursor,
			StaleAfterSeconds: staleSec,
		})
		if err != nil {
			return classifyWatchErr(ctx, attemptCtx, err, false)
		}

		for {
			frame, recvErr := stream.Recv()
			if recvErr != nil {
				return classifyWatchErr(ctx, attemptCtx, recvErr, progressed)
			}
			progressed = true
			ev := tutorialEventFromProto(frame.GetEvent())
			cursor = advanceTutorialCursor(cursor, &ev)
			if cbErr := onEvent(&ev); cbErr != nil {
				return true, true, cbErr
			}
		}
	})
}

func advanceTutorialCursor(cursor int64, ev *api.TutorialEvent) int64 {
	if ev == nil {
		return cursor
	}
	cursor = max(cursor, ev.AfterComment)
	if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman {
		cursor = max(cursor, ev.Comment.ID)
	}
	return cursor
}

func isTutorialWatchWakeupEvent(ev *api.TutorialEvent) bool {
	if ev == nil {
		return false
	}
	switch ev.Event {
	case "tutorial.comment.created", "comment.replied":
		return ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman
	case "tutorial.cancelled", "tutorial.deleted":
		return true
	default:
		return false
	}
}
