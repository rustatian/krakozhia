package apiclient

import (
	"context"
	"errors"
	"io"
	"strings"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/encoding/gzip"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

// CreateReview uploads diffs and file snapshots as a new draft review.
func (c *Client) CreateReview(ctx context.Context, req *api.CreateReviewRequest) (api.CreateReviewResponse, error) {
	if req == nil {
		req = &api.CreateReviewRequest{}
	}
	origin, err := snapshotOriginToProto(req.SnapshotOrigin)
	if err != nil {
		return api.CreateReviewResponse{}, err
	}
	files, err := reviewFileInputsToProto(req.Files)
	if err != nil {
		return api.CreateReviewResponse{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.CreateReview(callCtx, &pb.CreateReviewRequest{
		Project:        req.Project,
		RepoFullName:   req.RepoFullName,
		Title:          req.Title,
		Branch:         req.Branch,
		BaseRef:        req.BaseRef,
		BaseSha:        req.BaseSHA,
		HeadSha:        req.HeadSHA,
		DesignDocId:    req.DesignDocID,
		SnapshotOrigin: origin,
		SourceAgent:    req.SourceAgent,
		Files:          files,
	}, grpc.UseCompressor(gzip.Name))
	if err != nil {
		return api.CreateReviewResponse{}, wrapGRPCError(callCtx, err)
	}
	return api.CreateReviewResponse{
		ReviewID: resp.GetReviewId(),
		Project:  resp.GetProject(),
		Revision: int(resp.GetRevision()),
		Status:   reviewStatusFromProto(resp.GetStatus()),
		URL:      c.resolveURL(resp.GetUrl()),
		Files:    reviewFileManifestsFromProto(resp.GetFiles()),
	}, nil
}

// AddReviewRevision appends revision N+1 to an existing review.
func (c *Client) AddReviewRevision(ctx context.Context, reviewID string, req *api.AddReviewRevisionRequest) (api.CreateReviewResponse, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" {
		return api.CreateReviewResponse{}, errors.New("review id is required")
	}
	if req == nil {
		req = &api.AddReviewRevisionRequest{}
	}
	origin, err := snapshotOriginToProto(req.SnapshotOrigin)
	if err != nil {
		return api.CreateReviewResponse{}, err
	}
	files, err := reviewFileInputsToProto(req.Files)
	if err != nil {
		return api.CreateReviewResponse{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.AddReviewRevision(callCtx, &pb.AddReviewRevisionRequest{
		ReviewId:       cleanID,
		RepoFullName:   req.RepoFullName,
		Title:          req.Title,
		HeadSha:        req.HeadSHA,
		DesignDocId:    req.DesignDocID,
		SnapshotOrigin: origin,
		SourceAgent:    req.SourceAgent,
		Files:          files,
	}, grpc.UseCompressor(gzip.Name))
	if err != nil {
		return api.CreateReviewResponse{}, wrapGRPCError(callCtx, err)
	}
	return api.CreateReviewResponse{
		ReviewID: resp.GetReviewId(),
		Project:  resp.GetProject(),
		Revision: int(resp.GetRevision()),
		Status:   reviewStatusFromProto(resp.GetStatus()),
		URL:      c.resolveURL(resp.GetUrl()),
		Files:    reviewFileManifestsFromProto(resp.GetFiles()),
	}, nil
}

// ListReviews lists code reviews filtered by project and status.
func (c *Client) ListReviews(ctx context.Context, project, status string, limit int) ([]api.ReviewSummaryResponse, error) {
	st, allStatuses, err := reviewStatusFilterToProto(status)
	if err != nil {
		return nil, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.ListReviews(callCtx, &pb.ListReviewsRequest{
		Project:     project,
		Status:      st,
		AllStatuses: allStatuses,
		Limit:       clampInt32(limit),
	})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	out := make([]api.ReviewSummaryResponse, 0, len(resp.GetReviews()))
	for _, r := range resp.GetReviews() {
		out = append(out, reviewSummaryFromProto(c.resolveURL, r))
	}
	return out, nil
}

// GetReviewDetail fetches the full review payload including diffs, notes, comments, and latest audit.
func (c *Client) GetReviewDetail(ctx context.Context, reviewID string, revision int) (api.ReviewDetailResponse, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" {
		return api.ReviewDetailResponse{}, errors.New("review id is required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.reviews.GetReview(callCtx, &pb.GetReviewRequest{
		ReviewId:  cleanID,
		Revision:  clampInt32(revision),
		FilesMode: pb.FilesMode_FILES_MODE_FULL,
	})
	if err != nil {
		return api.ReviewDetailResponse{}, wrapGRPCError(callCtx, err)
	}
	return reviewDetailResponseFromProto(c.resolveURL, resp), nil
}

// DeleteReview permanently deletes a review by ID.
func (c *Client) DeleteReview(ctx context.Context, id string) error {
	cleanID := strings.TrimSpace(id)
	if cleanID == "" {
		return errors.New("review id is required")
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	_, err := c.reviews.DeleteReview(callCtx, &pb.DeleteReviewRequest{ReviewId: cleanID})
	return wrapGRPCError(callCtx, err)
}

// WatchReview streams review events until an actionable wakeup event arrives, reconnecting on transient failures.
func (c *Client) WatchReview(ctx context.Context, reviewID string, afterComment int64, ignoreApproved bool) (api.ReviewEvent, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" {
		return api.ReviewEvent{}, errors.New("review id is required")
	}
	if afterComment < 0 {
		return api.ReviewEvent{}, errors.New("after_comment must be non-negative")
	}

	var matched api.ReviewEvent
	ignoreApprovedRev := 0
	err := retryWatchLoop(ctx, func(attemptCtx context.Context) (progressed bool, done bool, err error) {
		stream, err := c.reviews.WatchReviewEvents(attemptCtx, &pb.WatchReviewEventsRequest{
			ReviewId:               cleanID,
			Role:                   pb.StreamRole_STREAM_ROLE_AGENT,
			AfterComment:           afterComment,
			IgnoreApproved:         ignoreApproved,
			IgnoreApprovedRevision: clampInt32(ignoreApprovedRev),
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
			case *pb.WatchReviewEventsResponse_InitialState:
				if init := payload.InitialState; init != nil {
					st := reviewStatusFromProto(init.GetReviewStatus())
					if st != "" && st != store.ReviewStatusApproved {
						ignoreApproved = false
						ignoreApprovedRev = 0
					} else if ignoreApproved && ignoreApprovedRev == 0 && init.GetCurrentRevision() > 0 {
						ignoreApprovedRev = int(init.GetCurrentRevision())
					}
				}
			case *pb.WatchReviewEventsResponse_Event:
				progressed = true
				ev := reviewEventFromProto(payload.Event)
				switch ev.Event {
				case "revision.created", "revision.ready":
					ignoreApproved = false
					ignoreApprovedRev = 0
				case "review.status":
					if ev.Status != store.ReviewStatusApproved || (ignoreApprovedRev > 0 && ev.Revision > ignoreApprovedRev) {
						ignoreApproved = false
						ignoreApprovedRev = 0
					}
				}
				if isAgentWakeupEvent(&ev, ignoreApproved) {
					if ev.AfterComment < afterComment {
						ev.AfterComment = afterComment
					}
					matched = ev
					return true, true, nil
				}
			}
		}
	})
	if err != nil {
		return api.ReviewEvent{}, err
	}
	return matched, nil
}

func isAgentWakeupEvent(ev *api.ReviewEvent, ignoreApproved bool) bool {
	if ev == nil {
		return false
	}
	switch ev.Event {
	case "comment.created", "comment.replied":
		return ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman
	case "agent_review.ready_for_triage", "findings.fix_approved", "review.deleted":
		return true
	case "review.status":
		switch ev.Status {
		case store.ReviewStatusApproved:
			return !ignoreApproved
		case store.ReviewStatusChangesRequested, store.ReviewStatusArchived:
			return true
		}
	}
	return false
}

func classifyWatchErr(ctx, attemptCtx context.Context, err error, progressed bool) (bool, bool, error) {
	if ctx.Err() != nil {
		return progressed, true, ctx.Err()
	}
	if errors.Is(err, io.EOF) {
		return progressed, false, nil
	}
	wrapped := wrapGRPCError(attemptCtx, err)
	if isPermanentGRPCError(wrapped) {
		return progressed, true, wrapped
	}
	return progressed, false, wrapped
}

func retryWatchLoop(ctx context.Context, runAttempt func(attemptCtx context.Context) (progressed bool, done bool, err error)) error {
	attempt := 0
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		attemptCtx, attemptCancel := context.WithCancel(ctx)
		progressed, done, err := runAttempt(attemptCtx)
		attemptCancel()
		if done {
			return err
		}
		var delay time.Duration
		if progressed {
			attempt = 0
			delay = watchBackoffs[0]
		} else {
			delay = watchBackoffs[min(attempt, len(watchBackoffs)-1)]
			attempt++
		}
		if sleepErr := watchSleep(ctx, delay); sleepErr != nil {
			return sleepErr
		}
	}
}
