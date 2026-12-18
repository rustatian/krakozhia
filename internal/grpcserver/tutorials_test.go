package grpcserver

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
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

func TestTutorialServiceValidation(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		call     func(context.Context, pb.TutorialServiceClient) error
		wantCode codes.Code
	}{
		{
			name: "GetTutorial invalid files_mode returns InvalidArgument",
			call: func(ctx context.Context, cli pb.TutorialServiceClient) error {
				_, err := cli.GetTutorial(ctx, &pb.GetTutorialRequest{
					TutorialId: "tut_1",
					FilesMode:  pb.FilesMode(99),
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "CreateTutorialComment negative step_index returns InvalidArgument",
			call: func(ctx context.Context, cli pb.TutorialServiceClient) error {
				_, err := cli.CreateTutorialComment(ctx, &pb.CreateTutorialCommentRequest{
					TutorialId: "tut_1",
					StepIndex:  -1,
					Body:       "Question?",
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "UpdateTutorialCommentStatus zero comment_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.TutorialServiceClient) error {
				_, err := cli.UpdateTutorialCommentStatus(ctx, &pb.UpdateTutorialCommentStatusRequest{
					TutorialId: "tut_1",
					CommentId:  0,
					Status:     pb.CommentStatus_COMMENT_STATUS_RESOLVED,
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "WatchTutorialEvents unspecified role returns InvalidArgument",
			call: func(ctx context.Context, cli pb.TutorialServiceClient) error {
				st, err := cli.WatchTutorialEvents(ctx, &pb.WatchTutorialEventsRequest{TutorialId: "tut_1"})
				if err != nil {
					return err
				}
				_, err = st.Recv()
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "WatchTutorialEvents agent role returns InvalidArgument",
			call: func(ctx context.Context, cli pb.TutorialServiceClient) error {
				st, err := cli.WatchTutorialEvents(ctx, &pb.WatchTutorialEventsRequest{
					TutorialId: "tut_1",
					Role:       pb.StreamRole_STREAM_ROLE_AGENT,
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
			name: "WatchGlobalTutorialEvents negative after_comment returns InvalidArgument",
			call: func(ctx context.Context, cli pb.TutorialServiceClient) error {
				st, err := cli.WatchGlobalTutorialEvents(ctx, &pb.WatchGlobalTutorialEventsRequest{AfterComment: -1})
				if err != nil {
					return err
				}
				_, err = st.Recv()
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "WatchGlobalTutorialEvents out-of-range stale_after_seconds returns InvalidArgument",
			call: func(ctx context.Context, cli pb.TutorialServiceClient) error {
				st, err := cli.WatchGlobalTutorialEvents(ctx, &pb.WatchGlobalTutorialEventsRequest{StaleAfterSeconds: 24*60*60 + 1})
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
			err := tc.call(authedCtx(t.Context(), testGRPCToken), env.tuts)
			if gotCode := status.Code(err); gotCode != tc.wantCode {
				t.Fatalf("code = %s (%v), want %s", gotCode, err, tc.wantCode)
			}
		})
	}
}

func TestTutorialServiceIntegration(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{
		Store:     st,
		PublicURL: "https://kb.example.com",
	}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	// Create a ready review so RequestTutorialFromReview succeeds.
	rev, err := env.reviews.CreateReview(ctx, &pb.CreateReviewRequest{
		Project: "krakozhia",
		Title:   "gRPC Streaming",
		Files: []*pb.ReviewFileInput{
			{Path: "stream.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", AfterContent: "package s\nfunc Run() {}\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := st.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     rev.GetReviewId(),
		SummaryMD:    "Adds streaming.",
		ReadingOrder: []string{"stream.go"},
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}

	reqTut, err := env.tuts.RequestTutorialFromReview(ctx, &pb.RequestTutorialFromReviewRequest{
		ReviewId:    rev.GetReviewId(),
		FocusPrompt: "Explain server streams",
	})
	if err != nil || reqTut.GetTutorial().GetStatus() != pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED {
		t.Fatalf("RequestTutorialFromReview = (%+v, %v)", reqTut, err)
	}
	tutID := reqTut.GetTutorial().GetId()

	// WatchGlobalTutorialEvents receives queued tutorial request replay on connect, plus newly created tutorial requests.
	globalCtx, cancelGlobal := context.WithTimeout(ctx, 10*time.Second)
	defer cancelGlobal()
	globalStream, err := env.tuts.WatchGlobalTutorialEvents(globalCtx, &pb.WatchGlobalTutorialEventsRequest{})
	if err != nil {
		t.Fatalf("WatchGlobalTutorialEvents: %v", err)
	}
	replayedReq, err := globalStream.Recv()
	if err != nil {
		t.Fatalf("global stream initial Recv: %v", err)
	}
	if ev := replayedReq.GetEvent(); ev == nil || ev.GetTutorialId() != tutID || ev.GetEvent() != "tutorial.requested" {
		t.Fatalf("unexpected global replay event: %+v", replayedReq)
	}

	// Cancel and Retry round-trip before worker claim.
	if cancelled, err := env.tuts.CancelTutorial(ctx, &pb.CancelTutorialRequest{TutorialId: tutID}); err != nil || cancelled.GetTutorial().GetStatus() != pb.TutorialStatus_TUTORIAL_STATUS_CANCELLED {
		t.Fatalf("CancelTutorial = (%+v, %v)", cancelled, err)
	}
	if retried, err := env.tuts.RetryTutorial(ctx, &pb.RetryTutorialRequest{TutorialId: tutID}); err != nil || retried.GetTutorial().GetStatus() != pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED {
		t.Fatalf("RetryTutorial = (%+v, %v)", retried, err)
	}

	// CreateTutorial standalone requested item fires live WatchGlobalTutorialEvents event.
	standalone, err := env.tuts.CreateTutorial(ctx, &pb.CreateTutorialRequest{
		Project: "krakozhia",
		Title:   "Standalone Tutorial",
	})
	if err != nil || standalone.GetTutorial().GetTutorial().GetStatus() != pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED {
		t.Fatalf("CreateTutorial = (%+v, %v)", standalone, err)
	}
	seenStandalone := false
	for !seenStandalone {
		msg, err := globalStream.Recv()
		if err != nil {
			t.Fatalf("global stream Recv: %v", err)
		}
		if ev := msg.GetEvent(); ev != nil && ev.GetTutorialId() == standalone.GetTutorial().GetTutorial().GetId() {
			seenStandalone = true
		}
	}
	cancelGlobal()

	// Claim, heartbeat, push steps, conflict check on UpdateTutorialStatus, publish notes.
	claimed, err := env.tuts.ClaimTutorial(ctx, &pb.ClaimTutorialRequest{
		TutorialId: tutID,
		WorkerId:   "worker-1",
	})
	if err != nil || !claimed.GetClaimed() || claimed.GetTutorial().GetClaimToken() == "" {
		t.Fatalf("ClaimTutorial = (%+v, %v)", claimed, err)
	}
	claimToken := claimed.GetTutorial().GetClaimToken()

	if _, err := env.tuts.HeartbeatTutorial(ctx, &pb.HeartbeatTutorialRequest{
		TutorialId:    tutID,
		WorkerId:      "worker-1",
		ClaimToken:    claimToken,
		StatusMessage: "uploading steps",
	}); err != nil {
		t.Fatalf("HeartbeatTutorial: %v", err)
	}
	if _, err := env.tuts.UpdateTutorialStatus(ctx, &pb.UpdateTutorialStatusRequest{
		TutorialId: tutID,
		Status:     pb.TutorialStatus_TUTORIAL_STATUS_GENERATING,
		ClaimToken: "wrong-claim-token",
	}); status.Code(err) != codes.FailedPrecondition {
		t.Fatalf("UpdateTutorialStatus wrong claim_token code = %s (%v), want FailedPrecondition", status.Code(err), err)
	}

	pushed, err := env.tuts.PushTutorialSteps(ctx, &pb.PushTutorialStepsRequest{
		TutorialId: tutID,
		ClaimToken: claimToken,
		Steps: []*pb.TutorialStepUploadInput{
			{
				StepIndex: 0,
				Title:     "Step 0",
				CommitSha: "111aaa",
				Files: []*pb.TutorialStepFileInput{
					{
						Path:         "main.go",
						ChangeType:   pb.FileChangeType_FILE_CHANGE_TYPE_ADDED,
						Language:     "go",
						AddedLines:   2,
						AfterContent: "package main\nfunc main() {}\n",
					},
				},
			},
		},
	})
	if err != nil || len(pushed.GetSteps()) != 1 {
		t.Fatalf("PushTutorialSteps = (%+v, %v)", pushed, err)
	}

	if _, err := st.SaveTutorialNotes(ctx, &store.SaveTutorialNotesInput{
		TutorialID: tutID,
		ClaimToken: claimToken,
		Title:      "gRPC Streaming Tour",
		OverviewMD: "Walkthrough.",
		Steps: []store.SaveTutorialNotesStepInput{
			{StepIndex: 0, Title: "Step 0", SummaryMD: "Init."},
		},
	}); err != nil {
		t.Fatalf("SaveTutorialNotes: %v", err)
	}

	metaTut, err := env.tuts.GetTutorial(ctx, &pb.GetTutorialRequest{TutorialId: tutID, FilesMode: pb.FilesMode_FILES_MODE_METADATA})
	if err != nil || len(metaTut.GetFilesMeta()) != 1 || len(metaTut.GetFiles()) != 0 {
		t.Fatalf("GetTutorial METADATA = (%+v, %v)", metaTut, err)
	}
	fullTut, err := env.tuts.GetTutorial(ctx, &pb.GetTutorialRequest{TutorialId: tutID, FilesMode: pb.FilesMode_FILES_MODE_FULL})
	if err != nil || len(fullTut.GetFiles()) != 1 {
		t.Fatalf("GetTutorial FULL = (%+v, %v)", fullTut, err)
	}
	if stepFiles, err := env.tuts.GetTutorialStepFiles(ctx, &pb.GetTutorialStepFilesRequest{TutorialId: tutID, StepIndex: 0}); err != nil || len(stepFiles.GetFiles()) != 1 {
		t.Fatalf("GetTutorialStepFiles = (%+v, %v)", stepFiles, err)
	}
	if stepDone, err := env.tuts.SetTutorialStepCompleted(ctx, &pb.SetTutorialStepCompletedRequest{TutorialId: tutID, StepIndex: 0, Completed: true}); err != nil || !stepDone.GetStep().GetCompleted() {
		t.Fatalf("SetTutorialStepCompleted = (%+v, %v)", stepDone, err)
	}

	// Archive streaming: verify filename, total_bytes, and extracted tar content.
	dlStream, err := env.tuts.DownloadTutorialArchive(ctx, &pb.DownloadTutorialArchiveRequest{TutorialId: tutID})
	if err != nil {
		t.Fatalf("DownloadTutorialArchive: %v", err)
	}
	var archiveBuf bytes.Buffer
	var filename string
	var totalBytes int64
	for {
		chunk, err := dlStream.Recv()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			t.Fatalf("DownloadTutorialArchive Recv: %v", err)
		}
		if filename == "" {
			filename = chunk.GetFilename()
			totalBytes = chunk.GetTotalBytes()
		}
		archiveBuf.Write(chunk.GetData())
	}
	if filename != "grpc-streaming-tour.tar.gz" || totalBytes != int64(archiveBuf.Len()) {
		t.Fatalf("archive header = (%q, %d), bufLen=%d", filename, totalBytes, archiveBuf.Len())
	}
	gz, err := gzip.NewReader(bytes.NewReader(archiveBuf.Bytes()))
	if err != nil {
		t.Fatalf("gzip.NewReader: %v", err)
	}
	defer func() { _ = gz.Close() }()
	tr := tar.NewReader(gz)
	hdr, err := tr.Next()
	if err != nil || hdr.Name != "grpc-streaming-tour/main.go" {
		t.Fatalf("tar Next = (%+v, %v)", hdr, err)
	}

	// Single-tutorial watch: viewer + watcher InitialState, presence transition, comment event, DeleteTutorial EOF.
	watchCtx, cancelWatch := context.WithTimeout(ctx, 10*time.Second)
	defer cancelWatch()
	viewerStream, err := env.tuts.WatchTutorialEvents(watchCtx, &pb.WatchTutorialEventsRequest{
		TutorialId: tutID,
		Role:       pb.StreamRole_STREAM_ROLE_VIEWER,
	})
	if err != nil {
		t.Fatalf("WatchTutorialEvents viewer: %v", err)
	}
	if initMsg, err := viewerStream.Recv(); err != nil || initMsg.GetInitialState().GetTutorialId() != tutID {
		t.Fatalf("viewer InitialState = (%+v, %v)", initMsg, err)
	}

	watcherStream, err := env.tuts.WatchTutorialEvents(watchCtx, &pb.WatchTutorialEventsRequest{
		TutorialId: tutID,
		Role:       pb.StreamRole_STREAM_ROLE_WATCHER,
	})
	if err != nil {
		t.Fatalf("WatchTutorialEvents watcher: %v", err)
	}
	if wInit, err := watcherStream.Recv(); err != nil || wInit.GetInitialState().GetWorkerStatus() != pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_ONLINE {
		t.Fatalf("watcher InitialState = (%+v, %v)", wInit, err)
	}

	commentResp, err := env.tuts.CreateTutorialComment(ctx, &pb.CreateTutorialCommentRequest{
		TutorialId: tutID,
		StepIndex:  0,
		FilePath:   "main.go",
		Side:       pb.CommentSide_COMMENT_SIDE_FILE,
		StartLine:  1,
		EndLine:    1,
		Body:       "Why package main?",
	})
	if err != nil || commentResp.GetComment().GetId() <= 0 {
		t.Fatalf("CreateTutorialComment = (%+v, %v)", commentResp, err)
	}
	if wEv, err := watcherStream.Recv(); err != nil || wEv.GetEvent().GetComment().GetId() != commentResp.GetComment().GetId() {
		t.Fatalf("watcher comment event = (%+v, %v)", wEv, err)
	}
	if _, err := env.tuts.UpdateTutorialCommentStatus(ctx, &pb.UpdateTutorialCommentStatusRequest{
		TutorialId: tutID,
		CommentId:  commentResp.GetComment().GetId(),
		Status:     pb.CommentStatus_COMMENT_STATUS_RESOLVED,
	}); err != nil {
		t.Fatalf("UpdateTutorialCommentStatus: %v", err)
	}

	if _, err := env.tuts.DeleteTutorial(ctx, &pb.DeleteTutorialRequest{TutorialId: tutID}); err != nil {
		t.Fatalf("DeleteTutorial: %v", err)
	}
	for {
		msg, err := watcherStream.Recv()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			t.Fatalf("watcher stream after DeleteTutorial: %v", err)
		}
		if ev := msg.GetEvent(); ev != nil && ev.GetEvent() == "tutorial.deleted" {
			_, eofErr := watcherStream.Recv()
			if !errors.Is(eofErr, io.EOF) {
				t.Fatalf("expected EOF after tutorial.deleted, got %v", eofErr)
			}
			break
		}
	}
}
