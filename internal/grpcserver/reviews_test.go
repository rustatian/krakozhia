package grpcserver

import (
	"context"
	"errors"
	"io"
	"testing"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestReviewServiceValidation(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		call     func(context.Context, pb.ReviewServiceClient) error
		wantCode codes.Code
	}{
		{
			name: "GetReview negative revision returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.GetReview(ctx, &pb.GetReviewRequest{ReviewId: "rev_1", Revision: -1})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "GetReview negative compare_revision returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.GetReview(ctx, &pb.GetReviewRequest{ReviewId: "rev_1", CompareRevision: -1})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "GetReview invalid files_mode returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.GetReview(ctx, &pb.GetReviewRequest{ReviewId: "rev_1", FilesMode: pb.FilesMode(99)})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "UpdateReviewStatus negative expected_revision returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.UpdateReviewStatus(ctx, &pb.UpdateReviewStatusRequest{
					ReviewId:         "rev_1",
					Status:           pb.ReviewStatus_REVIEW_STATUS_OPEN,
					ExpectedRevision: -1,
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "UpdateReviewStatus invalid status returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.UpdateReviewStatus(ctx, &pb.UpdateReviewStatusRequest{
					ReviewId: "rev_1",
					Status:   pb.ReviewStatus(99),
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "DeleteReview empty id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.DeleteReview(ctx, &pb.DeleteReviewRequest{ReviewId: "  "})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "CreateReviewComment negative revision returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.CreateReviewComment(ctx, &pb.CreateReviewCommentRequest{
					ReviewId: "rev_1",
					Revision: -1,
					Body:     "Question",
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "UpdateReviewCommentStatus zero comment_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.UpdateReviewCommentStatus(ctx, &pb.UpdateReviewCommentStatusRequest{
					ReviewId:  "rev_1",
					CommentId: 0,
					Status:    pb.CommentStatus_COMMENT_STATUS_RESOLVED,
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "AskReviewFinding zero finding_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.AskReviewFinding(ctx, &pb.AskReviewFindingRequest{
					ReviewId:  "rev_1",
					AuditId:   "aud_1",
					FindingId: 0,
					BodyMd:    "Why?",
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "ReplyReviewFinding zero finding_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.ReplyReviewFinding(ctx, &pb.ReplyReviewFindingRequest{
					ReviewId:  "rev_1",
					AuditId:   "aud_1",
					FindingId: 0,
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "SetReviewFindingDecision zero finding_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.SetReviewFindingDecision(ctx, &pb.SetReviewFindingDecisionRequest{
					ReviewId:  "rev_1",
					AuditId:   "aud_1",
					FindingId: 0,
					Decision:  pb.FindingFixDecision_FINDING_FIX_DECISION_APPROVED,
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "WatchReviewEvents unspecified role returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				st, err := cli.WatchReviewEvents(ctx, &pb.WatchReviewEventsRequest{ReviewId: "rev_1"})
				if err != nil {
					return err
				}
				_, err = st.Recv()
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "WatchReviewEvents watcher role returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				st, err := cli.WatchReviewEvents(ctx, &pb.WatchReviewEventsRequest{
					ReviewId: "rev_1",
					Role:     pb.StreamRole_STREAM_ROLE_WATCHER,
				})
				if err != nil {
					return err
				}
				_, err = st.Recv()
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "WatchReviewEvents negative after_comment returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				st, err := cli.WatchReviewEvents(ctx, &pb.WatchReviewEventsRequest{
					ReviewId:     "rev_1",
					Role:         pb.StreamRole_STREAM_ROLE_AGENT,
					AfterComment: -1,
				})
				if err != nil {
					return err
				}
				_, err = st.Recv()
				return err
			},
			wantCode: codes.InvalidArgument,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)
			err := tc.call(authedCtx(t.Context(), testGRPCToken), env.reviews)
			if gotCode := status.Code(err); gotCode != tc.wantCode {
				t.Fatalf("code = %s (%v), want %s", gotCode, err, tc.wantCode)
			}
		})
	}
}

func TestReviewServiceIntegration(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{
		Store:     st,
		PublicURL: "https://kb.example.com",
	}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	if _, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project: "krakozhia",
		Name:    "review-design",
		DocType: "spec",
		Title:   "Review Design",
		Content: "# Design\n\nDetails.\n",
	}); err != nil {
		t.Fatalf("SaveDocument design: %v", err)
	}

	created, err := env.reviews.CreateReview(ctx, &pb.CreateReviewRequest{
		Project:        "krakozhia",
		Title:          "Add gRPC server",
		Branch:         "feat/grpc",
		BaseRef:        "main",
		DesignDocId:    "krakozhia/review-design",
		SnapshotOrigin: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE,
		Files: []*pb.ReviewFileInput{
			{
				Path:          "main.go",
				ChangeType:    pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED,
				Language:      "go",
				AddedLines:    2,
				DeletedLines:  1,
				BeforeContent: "package main\nfunc old() {}\n",
				AfterContent:  "package main\nfunc grpcMain() {}\nfunc serve() {}\n",
				BeforeSha:     "sha-before-1",
				AfterSha:      "sha-after-1",
				UnifiedDiff:   "@@ -2 +2,2 @@\n-func old() {}\n+func grpcMain() {}\n+func serve() {}\n",
			},
		},
	})
	if err != nil || created.GetRevision() != 1 || len(created.GetFiles()) != 1 {
		t.Fatalf("CreateReview = (%+v, %v)", created, err)
	}
	reviewID := created.GetReviewId()

	if _, err := st.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     reviewID,
		DesignDocID:  "krakozhia/review-design",
		SummaryMD:    "Adds gRPC transport.",
		ReadingOrder: []string{"main.go"},
		WhyNotes: []store.ReviewWhyNoteInput{
			{FilePath: "main.go", Side: store.SideAfter, StartLine: 2, EndLine: 3, Category: "api", BodyMD: "Wire gRPC alongside HTTP."},
		},
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}

	rev2, err := env.reviews.AddReviewRevision(ctx, &pb.AddReviewRevisionRequest{
		ReviewId:       reviewID,
		HeadSha:        "head-sha-2",
		SnapshotOrigin: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT,
		Files: []*pb.ReviewFileInput{
			{
				Path:          "main.go",
				ChangeType:    pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED,
				Language:      "go",
				AddedLines:    3,
				DeletedLines:  1,
				BeforeContent: "package main\nfunc old() {}\n",
				AfterContent:  "package main\nfunc grpcMain() {}\nfunc serve() {}\nfunc closeAll() {}\n",
				BeforeSha:     "sha-before-1",
				AfterSha:      "sha-after-2",
				UnifiedDiff:   "@@ -2 +2,3 @@\n-func old() {}\n+func grpcMain() {}\n+func serve() {}\n+func closeAll() {}\n",
			},
		},
	})
	if err != nil || rev2.GetRevision() != 2 {
		t.Fatalf("AddReviewRevision = (%+v, %v)", rev2, err)
	}
	if _, err := st.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      reviewID,
		Revision:      2,
		StepSummaryMD: "Adds closeAll.",
		SummaryMD:     "Adds gRPC transport and shutdown.",
		ReadingOrder:  []string{"main.go"},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev2: %v", err)
	}

	listResp, err := env.reviews.ListReviews(ctx, &pb.ListReviewsRequest{Project: "krakozhia", AllStatuses: true})
	if err != nil || len(listResp.GetReviews()) != 1 {
		t.Fatalf("ListReviews = (%+v, %v)", listResp, err)
	}

	metaView, err := env.reviews.GetReview(ctx, &pb.GetReviewRequest{
		ReviewId:        reviewID,
		CompareRevision: 1,
		FilesMode:       pb.FilesMode_FILES_MODE_METADATA,
	})
	if err != nil || len(metaView.GetFilesMeta()) != 1 || len(metaView.GetFiles()) != 0 || metaView.GetDesignDoc() == nil || len(metaView.GetCompareFilesMeta()) != 1 {
		t.Fatalf("GetReview METADATA = (%+v, %v)", metaView, err)
	}

	fullView, err := env.reviews.GetReview(ctx, &pb.GetReviewRequest{
		ReviewId:        reviewID,
		CompareRevision: 1,
		FilesMode:       pb.FilesMode_FILES_MODE_FULL,
	})
	if err != nil || len(fullView.GetFiles()) != 1 || fullView.GetDesignDoc() == nil || len(fullView.GetCompareFilesMeta()) != 1 {
		t.Fatalf("GetReview FULL = (%+v, %v)", fullView, err)
	}

	fileID := fullView.GetFiles()[0].GetId()
	if gotFile, err := env.reviews.GetReviewFile(ctx, &pb.GetReviewFileRequest{ReviewId: reviewID, FileId: fileID}); err != nil || gotFile.GetFile().GetPath() != "main.go" {
		t.Fatalf("GetReviewFile = (%+v, %v)", gotFile, err)
	}
	if cmpFile, err := env.reviews.CompareReviewFile(ctx, &pb.CompareReviewFileRequest{
		ReviewId:     reviewID,
		BaseRevision: 1,
		HeadRevision: 2,
		Path:         "main.go",
	}); err != nil || cmpFile.GetUnchanged() {
		t.Fatalf("CompareReviewFile = (%+v, %v)", cmpFile, err)
	}
	if viewedResp, err := env.reviews.SetReviewFileViewed(ctx, &pb.SetReviewFileViewedRequest{
		ReviewId: reviewID,
		FileId:   fileID,
		Viewed:   true,
	}); err != nil || !viewedResp.GetViewed() {
		t.Fatalf("SetReviewFileViewed = (%+v, %v)", viewedResp, err)
	}
	if _, err := env.reviews.UpdateReviewStatus(ctx, &pb.UpdateReviewStatusRequest{
		ReviewId:         reviewID,
		Status:           pb.ReviewStatus_REVIEW_STATUS_APPROVED,
		ExpectedRevision: 1,
	}); status.Code(err) != codes.FailedPrecondition {
		t.Fatalf("UpdateReviewStatus stale rev code = %s (%v), want FailedPrecondition", status.Code(err), err)
	}
	if auditCtx, err := env.reviews.GetReviewAuditContext(ctx, &pb.GetReviewAuditContextRequest{
		ReviewId:     reviewID,
		Revision:     2,
		BaseRevision: 1,
	}); err != nil || auditCtx.GetReviewDetail() == nil || auditCtx.GetBaseDetail() == nil || auditCtx.GetDesignDoc() == nil {
		t.Fatalf("GetReviewAuditContext = (%+v, %v)", auditCtx, err)
	}

	// Stream test: viewer observes InitialState + live presence when agent joins + comment + review.deleted exit.
	viewerCtx, cancelViewer := context.WithTimeout(ctx, 10*time.Second)
	defer cancelViewer()

	viewerStream, err := env.reviews.WatchReviewEvents(viewerCtx, &pb.WatchReviewEventsRequest{
		ReviewId: reviewID,
		Role:     pb.StreamRole_STREAM_ROLE_VIEWER,
	})
	if err != nil {
		t.Fatalf("WatchReviewEvents viewer: %v", err)
	}
	vInitMsg, err := viewerStream.Recv()
	if err != nil {
		t.Fatalf("viewer InitialState Recv: %v", err)
	}
	vInit := vInitMsg.GetInitialState()
	if vInit == nil || vInit.GetReviewId() != reviewID || vInit.GetCurrentRevision() != 2 || vInit.GetAgentStatus() != pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_OFFLINE {
		t.Fatalf("unexpected viewer InitialState: %+v", vInitMsg)
	}

	agentCtx, cancelAgent := context.WithTimeout(ctx, 10*time.Second)
	defer cancelAgent()
	agentStream, err := env.reviews.WatchReviewEvents(agentCtx, &pb.WatchReviewEventsRequest{
		ReviewId: reviewID,
		Role:     pb.StreamRole_STREAM_ROLE_AGENT,
	})
	if err != nil {
		t.Fatalf("WatchReviewEvents agent: %v", err)
	}
	aInitMsg, err := agentStream.Recv()
	if err != nil {
		t.Fatalf("agent InitialState Recv: %v", err)
	}
	if aInit := aInitMsg.GetInitialState(); aInit == nil || aInit.GetWatchers() != 1 || aInit.GetAgentStatus() != pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_LISTENING {
		t.Fatalf("unexpected agent InitialState: %+v", aInitMsg)
	}

	presenceMsg, err := viewerStream.Recv()
	if err != nil {
		t.Fatalf("viewer presence Recv: %v", err)
	}
	if ev := presenceMsg.GetEvent(); ev == nil || ev.GetEvent() != "presence" || ev.GetAgentStatus() != pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_LISTENING {
		t.Fatalf("expected listening presence event, got %+v", presenceMsg)
	}

	commentResp, err := env.reviews.CreateReviewComment(ctx, &pb.CreateReviewCommentRequest{
		ReviewId:  reviewID,
		Revision:  2,
		FilePath:  "main.go",
		Side:      pb.CommentSide_COMMENT_SIDE_AFTER,
		StartLine: 2,
		EndLine:   2,
		Body:      "Why keep old signature?",
	})
	if err != nil || commentResp.GetComment().GetId() <= 0 {
		t.Fatalf("CreateReviewComment = (%+v, %v)", commentResp, err)
	}

	agentCommentMsg, err := agentStream.Recv()
	if err != nil {
		t.Fatalf("agent comment Recv: %v", err)
	}
	if ev := agentCommentMsg.GetEvent(); ev == nil || ev.GetEvent() != "comment.created" || ev.GetComment().GetId() != commentResp.GetComment().GetId() {
		t.Fatalf("expected comment.created event, got %+v", agentCommentMsg)
	}
	if _, err := env.reviews.UpdateReviewCommentStatus(ctx, &pb.UpdateReviewCommentStatusRequest{
		ReviewId:  reviewID,
		CommentId: commentResp.GetComment().GetId(),
		Status:    pb.CommentStatus_COMMENT_STATUS_RESOLVED,
	}); err != nil {
		t.Fatalf("UpdateReviewCommentStatus: %v", err)
	}

	// Verify agent reconnect replays comments strictly after cursor=0 and ignores already-replayed IDs when after_comment matches.
	replayCtx, cancelReplay := context.WithTimeout(ctx, 5*time.Second)
	defer cancelReplay()
	replayStream, err := env.reviews.WatchReviewEvents(replayCtx, &pb.WatchReviewEventsRequest{
		ReviewId: reviewID,
		Role:     pb.StreamRole_STREAM_ROLE_AGENT,
	})
	if err != nil {
		t.Fatalf("WatchReviewEvents replay: %v", err)
	}
	if _, err := replayStream.Recv(); err != nil {
		t.Fatalf("replay InitialState: %v", err)
	}
	replayed, err := replayStream.Recv()
	if err != nil {
		t.Fatalf("replay comment Recv: %v", err)
	}
	if ev := replayed.GetEvent(); ev == nil || ev.GetComment().GetId() != commentResp.GetComment().GetId() {
		t.Fatalf("unexpected replayed event: %+v", replayed)
	}
	cancelReplay()

	if _, err := env.reviews.DeleteReview(ctx, &pb.DeleteReviewRequest{ReviewId: reviewID}); err != nil {
		t.Fatalf("DeleteReview: %v", err)
	}
	for {
		msg, err := agentStream.Recv()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			t.Fatalf("agent stream after DeleteReview: %v", err)
		}
		if ev := msg.GetEvent(); ev != nil && ev.GetEvent() == "review.deleted" {
			_, eofErr := agentStream.Recv()
			if !errors.Is(eofErr, io.EOF) {
				t.Fatalf("expected EOF after review.deleted, got %v", eofErr)
			}
			break
		}
	}
}
