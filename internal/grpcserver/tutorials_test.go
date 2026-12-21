package grpcserver

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"io"
	"slices"
	"strings"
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
			name: "CreateTutorialComment zero parent_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.TutorialServiceClient) error {
				_, err := cli.CreateTutorialComment(ctx, &pb.CreateTutorialCommentRequest{
					TutorialId: "tut_1",
					StepIndex:  0,
					ParentId:   new(int64(0)),
					Body:       "Reply?",
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "CreateTutorialComment negative parent_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.TutorialServiceClient) error {
				_, err := cli.CreateTutorialComment(ctx, &pb.CreateTutorialCommentRequest{
					TutorialId: "tut_1",
					StepIndex:  0,
					ParentId:   new(int64(-1)),
					Body:       "Reply?",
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
	for {
		if _, recvErr := globalStream.Recv(); recvErr != nil {
			break
		}
	}

	// Claim, heartbeat, push steps (including >100 KiB incompressible UTF-8 file for multi-chunk archive), publish notes.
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

	var blob strings.Builder
	for i := range 3500 {
		var raw [8]byte
		binary.BigEndian.PutUint64(raw[:], uint64(i))
		sum := sha256.Sum256(raw[:])
		blob.WriteString(base64.StdEncoding.EncodeToString(sum[:]))
		blob.WriteByte('\n')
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
			{
				StepIndex: 1,
				Title:     "Step 1",
				CommitSha: "222bbb",
				Files: []*pb.TutorialStepFileInput{
					{
						Path:         "blob.txt",
						ChangeType:   pb.FileChangeType_FILE_CHANGE_TYPE_ADDED,
						Language:     "text",
						AddedLines:   3500,
						AfterContent: blob.String(),
					},
				},
			},
		},
	})
	if err != nil || len(pushed.GetSteps()) != 2 {
		t.Fatalf("PushTutorialSteps = (%+v, %v)", pushed, err)
	}

	if _, err := st.SaveTutorialNotes(ctx, &store.SaveTutorialNotesInput{
		TutorialID: tutID,
		ClaimToken: claimToken,
		Title:      "gRPC Streaming Tour",
		OverviewMD: "Walkthrough.",
		Steps: []store.SaveTutorialNotesStepInput{
			{StepIndex: 0, Title: "Step 0", SummaryMD: "Init."},
			{StepIndex: 1, Title: "Step 1", SummaryMD: "Add data blob."},
		},
	}); err != nil {
		t.Fatalf("SaveTutorialNotes: %v", err)
	}

	listedTuts, err := env.tuts.ListTutorials(ctx, &pb.ListTutorialsRequest{Project: "krakozhia", AllStatuses: true})
	if err != nil || !slices.ContainsFunc(listedTuts.GetTutorials(), func(s *pb.TutorialSummary) bool {
		return s.GetTutorial().GetId() == tutID
	}) {
		t.Fatalf("ListTutorials = (%+v, %v)", listedTuts, err)
	}

	metaTut, err := env.tuts.GetTutorial(ctx, &pb.GetTutorialRequest{TutorialId: tutID, FilesMode: pb.FilesMode_FILES_MODE_METADATA})
	if err != nil || len(metaTut.GetFilesMeta()) != 2 || len(metaTut.GetFiles()) != 0 {
		t.Fatalf("GetTutorial METADATA = (%+v, %v)", metaTut, err)
	}
	fullTut, err := env.tuts.GetTutorial(ctx, &pb.GetTutorialRequest{TutorialId: tutID, FilesMode: pb.FilesMode_FILES_MODE_FULL})
	if err != nil || len(fullTut.GetFiles()) != 2 {
		t.Fatalf("GetTutorial FULL = (%+v, %v)", fullTut, err)
	}
	if stepFiles, err := env.tuts.GetTutorialStepFiles(ctx, &pb.GetTutorialStepFilesRequest{TutorialId: tutID, StepIndex: 0}); err != nil || len(stepFiles.GetFiles()) != 1 {
		t.Fatalf("GetTutorialStepFiles = (%+v, %v)", stepFiles, err)
	}
	if stepDone, err := env.tuts.SetTutorialStepCompleted(ctx, &pb.SetTutorialStepCompletedRequest{TutorialId: tutID, StepIndex: 0, Completed: true}); err != nil || !stepDone.GetStep().GetCompleted() {
		t.Fatalf("SetTutorialStepCompleted = (%+v, %v)", stepDone, err)
	}

	// Archive streaming: verify multi-chunk transfer, step_index slicing, and out-of-range error.
	dlStream, err := env.tuts.DownloadTutorialArchive(ctx, &pb.DownloadTutorialArchiveRequest{TutorialId: tutID})
	if err != nil {
		t.Fatalf("DownloadTutorialArchive: %v", err)
	}
	var archiveBuf bytes.Buffer
	var filename string
	var totalBytes int64
	chunkCount := 0
	for {
		chunk, err := dlStream.Recv()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			t.Fatalf("DownloadTutorialArchive Recv: %v", err)
		}
		chunkCount++
		if filename == "" {
			filename = chunk.GetFilename()
			totalBytes = chunk.GetTotalBytes()
		}
		archiveBuf.Write(chunk.GetData())
	}
	if chunkCount < 2 || filename != "grpc-streaming-tour.tar.gz" || totalBytes != int64(archiveBuf.Len()) {
		t.Fatalf("archive header = (%q, %d), chunks=%d, bufLen=%d", filename, totalBytes, chunkCount, archiveBuf.Len())
	}
	gz, err := gzip.NewReader(bytes.NewReader(archiveBuf.Bytes()))
	if err != nil {
		t.Fatalf("gzip.NewReader: %v", err)
	}
	defer func() { _ = gz.Close() }()
	tr := tar.NewReader(gz)
	var tarNames []string
	for {
		hdr, tarErr := tr.Next()
		if errors.Is(tarErr, io.EOF) {
			break
		}
		if tarErr != nil {
			t.Fatalf("tar Next: %v", tarErr)
		}
		tarNames = append(tarNames, hdr.Name)
	}
	if !slices.Equal(tarNames, []string{"grpc-streaming-tour/blob.txt", "grpc-streaming-tour/main.go"}) {
		t.Fatalf("tar entries = %v, want blob.txt and main.go", tarNames)
	}

	step0Stream, err := env.tuts.DownloadTutorialArchive(ctx, &pb.DownloadTutorialArchiveRequest{
		TutorialId: tutID,
		StepIndex:  new(int32(0)),
	})
	if err != nil {
		t.Fatalf("DownloadTutorialArchive(step=0): %v", err)
	}
	var step0Buf bytes.Buffer
	for {
		chunk, recvErr := step0Stream.Recv()
		if errors.Is(recvErr, io.EOF) {
			break
		}
		if recvErr != nil {
			t.Fatalf("DownloadTutorialArchive(step=0) Recv: %v", recvErr)
		}
		step0Buf.Write(chunk.GetData())
	}
	gz0, err := gzip.NewReader(bytes.NewReader(step0Buf.Bytes()))
	if err != nil {
		t.Fatalf("gzip.NewReader(step=0): %v", err)
	}
	defer func() { _ = gz0.Close() }()
	tr0 := tar.NewReader(gz0)
	var step0Names []string
	for {
		hdr, tarErr := tr0.Next()
		if errors.Is(tarErr, io.EOF) {
			break
		}
		if tarErr != nil {
			t.Fatalf("tar(step=0) Next: %v", tarErr)
		}
		step0Names = append(step0Names, hdr.Name)
	}
	if !slices.Equal(step0Names, []string{"grpc-streaming-tour/main.go"}) {
		t.Fatalf("step 0 tar entries = %v, want only main.go", step0Names)
	}

	badStepStream, err := env.tuts.DownloadTutorialArchive(ctx, &pb.DownloadTutorialArchiveRequest{
		TutorialId: tutID,
		StepIndex:  new(int32(99)),
	})
	if err == nil {
		_, err = badStepStream.Recv()
	}
	if status.Code(err) != codes.InvalidArgument {
		t.Fatalf("DownloadTutorialArchive(step=99) code = %s (%v), want InvalidArgument", status.Code(err), err)
	}

	// Single-tutorial watch: viewer + watcher InitialState, presence transitions, comments, comment_status, replay, DeleteTutorial EOF.
	watchCtx, cancelWatch := context.WithTimeout(ctx, 15*time.Second)
	defer cancelWatch()
	viewerStream, err := env.tuts.WatchTutorialEvents(watchCtx, &pb.WatchTutorialEventsRequest{
		TutorialId: tutID,
		Role:       pb.StreamRole_STREAM_ROLE_VIEWER,
	})
	if err != nil {
		t.Fatalf("WatchTutorialEvents viewer: %v", err)
	}
	if initMsg, err := viewerStream.Recv(); err != nil ||
		initMsg.GetInitialState().GetTutorialId() != tutID ||
		initMsg.GetInitialState().GetWorkerStatus() != pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_OFFLINE {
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
	if vPres, err := viewerStream.Recv(); err != nil ||
		vPres.GetEvent().GetEvent() != "presence" ||
		vPres.GetEvent().GetWorkerStatus() != pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_ONLINE {
		t.Fatalf("viewer online presence = (%+v, %v)", vPres, err)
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
	firstCommentID := commentResp.GetComment().GetId()

	recvNonPresence := func(stream interface {
		Recv() (*pb.WatchTutorialEventsResponse, error)
	}) *pb.TutorialEvent {
		t.Helper()
		for {
			msg, recvErr := stream.Recv()
			if recvErr != nil {
				t.Fatalf("tutorial stream Recv: %v", recvErr)
			}
			ev := msg.GetEvent()
			if ev == nil || ev.GetEvent() == "presence" {
				continue
			}
			return ev
		}
	}

	if wEv := recvNonPresence(watcherStream); wEv.GetEvent() != "tutorial.comment.created" || wEv.GetComment().GetId() != firstCommentID {
		t.Fatalf("watcher comment event = %+v", wEv)
	}
	if vEv := recvNonPresence(viewerStream); vEv.GetEvent() != "tutorial.comment.created" || vEv.GetComment().GetId() != firstCommentID {
		t.Fatalf("viewer comment event = %+v", vEv)
	}

	if _, err := env.tuts.UpdateTutorialCommentStatus(ctx, &pb.UpdateTutorialCommentStatusRequest{
		TutorialId: tutID,
		CommentId:  firstCommentID,
		Status:     pb.CommentStatus_COMMENT_STATUS_RESOLVED,
	}); err != nil {
		t.Fatalf("UpdateTutorialCommentStatus: %v", err)
	}
	if wSt := recvNonPresence(watcherStream); wSt.GetEvent() != "comment.status" || wSt.GetCommentStatus() != pb.CommentStatus_COMMENT_STATUS_RESOLVED {
		t.Fatalf("watcher comment.status event = %+v", wSt)
	}
	if vSt := recvNonPresence(viewerStream); vSt.GetEvent() != "comment.status" || vSt.GetCommentStatus() != pb.CommentStatus_COMMENT_STATUS_RESOLVED {
		t.Fatalf("viewer comment.status event = %+v", vSt)
	}

	secondComment, err := env.tuts.CreateTutorialComment(ctx, &pb.CreateTutorialCommentRequest{
		TutorialId: tutID,
		StepIndex:  1,
		FilePath:   "blob.txt",
		Side:       pb.CommentSide_COMMENT_SIDE_FILE,
		StartLine:  1,
		EndLine:    1,
		Body:       "Second comment for replay cursor.",
	})
	if err != nil || secondComment.GetComment().GetId() <= firstCommentID {
		t.Fatalf("CreateTutorialComment second = (%+v, %v)", secondComment, err)
	}
	secondCommentID := secondComment.GetComment().GetId()

	replayCtx, cancelReplay := context.WithTimeout(ctx, 5*time.Second)
	defer cancelReplay()
	replayStream, err := env.tuts.WatchTutorialEvents(replayCtx, &pb.WatchTutorialEventsRequest{
		TutorialId:   tutID,
		Role:         pb.StreamRole_STREAM_ROLE_WATCHER,
		AfterComment: firstCommentID,
	})
	if err != nil {
		t.Fatalf("WatchTutorialEvents replay: %v", err)
	}
	if _, err := replayStream.Recv(); err != nil {
		t.Fatalf("replay InitialState: %v", err)
	}
	replayed := recvNonPresence(replayStream)
	if replayed.GetComment().GetId() != secondCommentID || replayed.GetNextAfterComment() != secondCommentID {
		t.Fatalf("unexpected replayed tutorial comment = %+v, want ID %d", replayed, secondCommentID)
	}
	cancelReplay()

	if _, err := env.tuts.DeleteTutorial(ctx, &pb.DeleteTutorialRequest{TutorialId: tutID}); err != nil {
		t.Fatalf("DeleteTutorial: %v", err)
	}
	for {
		msg, err := watcherStream.Recv()
		if err != nil {
			t.Fatalf("watcher stream before tutorial.deleted: %v", err)
		}
		if ev := msg.GetEvent(); ev != nil && ev.GetEvent() == "tutorial.deleted" {
			if ev.GetTutorialId() != tutID {
				t.Fatalf("watcher tutorial.deleted id = %q, want %q", ev.GetTutorialId(), tutID)
			}
			_, eofErr := watcherStream.Recv()
			if !errors.Is(eofErr, io.EOF) {
				t.Fatalf("expected EOF after watcher tutorial.deleted, got %v", eofErr)
			}
			break
		}
	}
	for {
		msg, err := viewerStream.Recv()
		if err != nil {
			t.Fatalf("viewer stream before tutorial.deleted: %v", err)
		}
		if ev := msg.GetEvent(); ev != nil && ev.GetEvent() == "tutorial.deleted" {
			if ev.GetTutorialId() != tutID {
				t.Fatalf("viewer tutorial.deleted id = %q, want %q", ev.GetTutorialId(), tutID)
			}
			_, eofErr := viewerStream.Recv()
			if !errors.Is(eofErr, io.EOF) {
				t.Fatalf("expected EOF after viewer tutorial.deleted, got %v", eofErr)
			}
			break
		}
	}
}

func TestGetTutorialContextIntegration(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{Store: st}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	if _, err := st.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD:   "# Global\nFollow ASD-STE100.",
		SourceAgent: "human",
	}); err != nil {
		t.Fatalf("SaveGlobalInstructions: %v", err)
	}

	seedLearnings := []store.SaveLearningInput{
		{ID: "l-go", Category: "engineering", Languages: []string{"go"}, Title: "Go rule", Content: "Use switch.", Status: store.LearningStatusActive},
		{ID: "l-agnostic", Category: "workflow", Title: "General rule", Content: "Sign commits.", Status: store.LearningStatusActive},
		{ID: "l-rust", Category: "engineering", Languages: []string{"rust"}, Title: "Rust rule", Content: "Prefer structs.", Status: store.LearningStatusActive},
		{ID: "l-cand", Category: "engineering", Languages: []string{"go"}, Title: "Candidate", Content: "Ignored.", Status: store.LearningStatusCandidate},
	}
	for _, l := range seedLearnings {
		if _, err := st.SaveLearning(ctx, l); err != nil {
			t.Fatalf("SaveLearning(%s): %v", l.ID, err)
		}
	}

	skillMD := func(name string) []store.ReviewSkillFileInput {
		return []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("---\nname: " + name + "\ndescription: Test skill.\n---\n")}}
	}
	seedSkills := []store.UpsertReviewSkillInput{
		{Name: "tut-go", Languages: new([]string{"go"}), Lenses: new([]string{"tutorial-worker"}), Files: skillMD("tut-go")},
		{Name: "tut-agnostic", Files: skillMD("tut-agnostic")},
		{Name: "codex-go", Languages: new([]string{"go"}), Lenses: new([]string{"codex"}), Files: skillMD("codex-go")},
		{Name: "tut-rust", Languages: new([]string{"rust"}), Lenses: new([]string{"tutorial-worker"}), Files: skillMD("tut-rust")},
		{Name: "tut-ci", Languages: new([]string{"yaml"}), PathPatterns: new([]string{".github/workflows/**"}), Lenses: new([]string{"tutorial-worker"}), Files: skillMD("tut-ci")},
		{Name: "infra-ci", Languages: new([]string{"yaml"}), PathPatterns: new([]string{".github/workflows/**"}), Lenses: new([]string{"infra-ops"}), Files: skillMD("infra-ci")},
	}
	for i := range seedSkills {
		if _, err := st.UpsertReviewSkill(ctx, &seedSkills[i]); err != nil {
			t.Fatalf("UpsertReviewSkill(%s): %v", seedSkills[i].Name, err)
		}
	}

	standalone, err := env.tuts.CreateTutorial(ctx, &pb.CreateTutorialRequest{
		Project:  "krakozhia",
		Title:    "Standalone Go",
		Language: "go",
	})
	if err != nil {
		t.Fatalf("CreateTutorial standalone: %v", err)
	}

	revWithFiles, err := env.reviews.CreateReview(ctx, &pb.CreateReviewRequest{
		Project: "krakozhia",
		Title:   "Go and CI",
		Files: []*pb.ReviewFileInput{
			{Path: "cmd/app/main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", AfterContent: "package main\nfunc main() {}\n"},
			{Path: ".github/workflows/ci.yaml", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, Language: "yaml", BeforeContent: "name: a\n", AfterContent: "name: b\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview with files: %v", err)
	}
	revWithFilesID := revWithFiles.GetReviewId()
	if _, err := st.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     revWithFilesID,
		SummaryMD:    "Go and CI change.",
		ReadingOrder: []string{"cmd/app/main.go", ".github/workflows/ci.yaml"},
	}); err != nil {
		t.Fatalf("SaveReviewNotes with files: %v", err)
	}
	linkedWithFiles, err := env.tuts.CreateTutorial(ctx, &pb.CreateTutorialRequest{
		Project:  "krakozhia",
		ReviewId: &revWithFilesID,
		Title:    "Linked Go and CI",
	})
	if err != nil {
		t.Fatalf("CreateTutorial linked: %v", err)
	}

	revSkippedOnly, err := env.reviews.CreateReview(ctx, &pb.CreateReviewRequest{
		Project: "krakozhia",
		Title:   "Generated only",
		Files: []*pb.ReviewFileInput{
			{Path: "gen/out.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", OmittedReason: "generated"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview skipped-only: %v", err)
	}
	revSkippedID := revSkippedOnly.GetReviewId()
	if _, err := st.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     revSkippedID,
		SummaryMD:    "Generated only.",
		ReadingOrder: []string{"gen/out.go"},
	}); err != nil {
		t.Fatalf("SaveReviewNotes skipped-only: %v", err)
	}
	linkedSkipped, err := env.tuts.CreateTutorial(ctx, &pb.CreateTutorialRequest{
		Project:  "krakozhia",
		ReviewId: &revSkippedID,
		Title:    "Linked skipped only",
		Language: "go",
	})
	if err != nil {
		t.Fatalf("CreateTutorial skipped: %v", err)
	}

	multiLang, err := env.tuts.CreateTutorial(ctx, &pb.CreateTutorialRequest{
		Project:  "krakozhia",
		Title:    "Multilingual Go and Rust",
		Language: "Go, Rust",
	})
	if err != nil {
		t.Fatalf("CreateTutorial multilingual: %v", err)
	}

	// Add Rev 2 with a Rust file on revWithFiles so pinning review_revision=1 must exclude tut-rust.
	if _, err := st.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: revWithFilesID,
		HeadSHA:  "rev2-rust",
		Files: []store.ReviewFileInput{
			{Path: "cmd/app/main.go", ChangeType: store.FileChangeAdded, Language: "go", AfterContent: "package main\nfunc main() {}\n"},
			{Path: "crates/lib.rs", ChangeType: store.FileChangeAdded, Language: "rust", AfterContent: "pub fn run() {}\n"},
		},
	}); err != nil {
		t.Fatalf("AddReviewRevision(2): %v", err)
	}
	if _, err := st.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      revWithFilesID,
		Revision:      2,
		SummaryMD:     "Adds Rust crate.",
		StepSummaryMD: "Adds lib.rs.",
		ReadingOrder:  []string{"cmd/app/main.go", "crates/lib.rs"},
	}); err != nil {
		t.Fatalf("SaveReviewNotes rev 2: %v", err)
	}

	cases := []struct {
		name           string
		tutorialID     string
		reviewRevision int32
		wantLearnings  []string
		wantSkills     []string
	}{
		{
			name:          "standalone language scoping",
			tutorialID:    standalone.GetTutorial().GetTutorial().GetId(),
			wantLearnings: []string{"l-agnostic", "l-go"},
			wantSkills:    []string{"tut-agnostic", "tut-go"},
		},
		{
			name:          "standalone comma-separated languages",
			tutorialID:    multiLang.GetTutorial().GetTutorial().GetId(),
			wantLearnings: []string{"l-agnostic", "l-go", "l-rust"},
			wantSkills:    []string{"tut-agnostic", "tut-go", "tut-rust"},
		},
		{
			name:           "linked review pinned to rev 1 excludes rev 2 rust skill",
			tutorialID:     linkedWithFiles.GetTutorial().GetTutorial().GetId(),
			reviewRevision: 1,
			wantLearnings:  []string{"l-agnostic", "l-go"},
			wantSkills:     []string{"tut-agnostic", "tut-ci", "tut-go"},
		},
		{
			name:          "linked review latest rev 2 includes rust skill",
			tutorialID:    linkedWithFiles.GetTutorial().GetTutorial().GetId(),
			wantLearnings: []string{"l-agnostic", "l-go", "l-rust"},
			wantSkills:    []string{"tut-agnostic", "tut-go", "tut-rust"},
		},
		{
			name:          "skipped-files-only review forces language-agnostic skills",
			tutorialID:    linkedSkipped.GetTutorial().GetTutorial().GetId(),
			wantLearnings: []string{"l-agnostic", "l-go"},
			wantSkills:    []string{"tut-agnostic"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			resp, err := env.tuts.GetTutorialContext(ctx, &pb.GetTutorialContextRequest{
				TutorialId:     tc.tutorialID,
				ReviewRevision: tc.reviewRevision,
			})
			if err != nil {
				t.Fatalf("GetTutorialContext: %v", err)
			}
			if gi := resp.GetGlobalInstructions(); gi == nil || !strings.Contains(gi.GetContentMd(), "ASD-STE100") {
				t.Fatalf("unexpected global instructions: %+v", gi)
			}
			gotLearnings := make([]string, 0, len(resp.GetLearnings()))
			for _, l := range resp.GetLearnings() {
				gotLearnings = append(gotLearnings, l.GetId())
			}
			slices.Sort(gotLearnings)
			if !slices.Equal(gotLearnings, tc.wantLearnings) {
				t.Fatalf("learnings = %v, want %v", gotLearnings, tc.wantLearnings)
			}
			gotSkills := make([]string, 0, len(resp.GetReviewSkills()))
			for _, sk := range resp.GetReviewSkills() {
				gotSkills = append(gotSkills, sk.GetName())
			}
			slices.Sort(gotSkills)
			if !slices.Equal(gotSkills, tc.wantSkills) {
				t.Fatalf("skills = %v, want %v", gotSkills, tc.wantSkills)
			}
		})
	}

	t.Run("negative review_revision returns InvalidArgument", func(t *testing.T) {
		_, err := env.tuts.GetTutorialContext(ctx, &pb.GetTutorialContextRequest{
			TutorialId:     standalone.GetTutorial().GetTutorial().GetId(),
			ReviewRevision: -1,
		})
		if got := status.Code(err); got != codes.InvalidArgument {
			t.Fatalf("code = %s (%v), want InvalidArgument", got, err)
		}
	})
}
