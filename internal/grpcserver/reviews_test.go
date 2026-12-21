package grpcserver

import (
	"context"
	"errors"
	"fmt"
	"io"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type stubAuditWorkflow struct {
	mu        sync.Mutex
	uiURL     string
	started   []string
	followups []reviewwf.FollowupRequest
	retried   []reviewwf.Reviewer
	completed []string
	cancelled []string
}

func (s *stubAuditWorkflow) UIURL() string { return s.uiURL }

func (s *stubAuditWorkflow) WorkflowURL(workflowID, runID string) string {
	return fmt.Sprintf("https://temporal.example.com/namespaces/default/workflows/%s/%s", workflowID, runID)
}

func (s *stubAuditWorkflow) StartAudit(_ context.Context, workflowID string, _ reviewwf.ReviewAuditInput) (string, string, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.started = append(s.started, workflowID)
	return workflowID, fmt.Sprintf("run-%d", len(s.started)), nil
}

func (s *stubAuditWorkflow) RequestFollowup(_ context.Context, _, _ string, req reviewwf.FollowupRequest) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.followups = append(s.followups, req)
	return nil
}

func (s *stubAuditWorkflow) RequestRetryReviewer(_ context.Context, _, _ string, reviewer reviewwf.Reviewer) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.retried = append(s.retried, reviewer)
	return nil
}

func (s *stubAuditWorkflow) RequestRetryNode(_ context.Context, _, _, _ string, reviewer reviewwf.Reviewer) error {
	return s.RequestRetryReviewer(context.Background(), "", "", reviewer)
}

func (s *stubAuditWorkflow) SignalComplete(_ context.Context, workflowID, _, _ string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.completed = append(s.completed, workflowID)
	return nil
}

func (s *stubAuditWorkflow) CancelAudit(_ context.Context, workflowID, _ string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.cancelled = append(s.cancelled, workflowID)
	return nil
}

type stubBranchFetcher struct {
	mu        sync.Mutex
	snapshots []*githubsync.BranchSnapshot
	calls     int
}

func (s *stubBranchFetcher) FetchBranchSnapshot(_ context.Context, _ *githubsync.BranchSnapshotRequest) (*githubsync.BranchSnapshot, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	idx := min(s.calls, len(s.snapshots)-1)
	s.calls++
	return s.snapshots[idx], nil
}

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
			name: "CreateReviewComment zero parent_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.CreateReviewComment(ctx, &pb.CreateReviewCommentRequest{
					ReviewId: "rev_1",
					ParentId: new(int64(0)),
					Body:     "Reply",
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "CreateReviewComment negative parent_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.CreateReviewComment(ctx, &pb.CreateReviewCommentRequest{
					ReviewId: "rev_1",
					ParentId: new(int64(-1)),
					Body:     "Reply",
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
			name: "ReplyReviewFinding invalid updated_severity returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.ReplyReviewFinding(ctx, &pb.ReplyReviewFindingRequest{
					ReviewId:        "rev_1",
					AuditId:         "aud_1",
					FindingId:       1,
					Stance:          pb.FindingStance_FINDING_STANCE_MAINTAINED,
					BodyMd:          "Still valid.",
					UpdatedSeverity: pb.FindingSeverity(99),
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "ReplyReviewFinding invalid updated_likelihood returns InvalidArgument",
			call: func(ctx context.Context, cli pb.ReviewServiceClient) error {
				_, err := cli.ReplyReviewFinding(ctx, &pb.ReplyReviewFindingRequest{
					ReviewId:          "rev_1",
					AuditId:           "aud_1",
					FindingId:         1,
					Stance:            pb.FindingStance_FINDING_STANCE_MAINTAINED,
					BodyMd:            "Still valid.",
					UpdatedLikelihood: pb.FindingLikelihood(99),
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
	wf := &stubAuditWorkflow{uiURL: "https://temporal.example.com"}
	fetcher := &stubBranchFetcher{
		snapshots: []*githubsync.BranchSnapshot{
			{
				RepoFullName:  "rustatian/krakozhia",
				BaseSHA:       "base-sha-1",
				HeadSHA:       "head-sha-3",
				CommitCount:   2,
				StepSummaryMD: "Synced revision 3 from GitHub branch.",
				Files: []store.ReviewFileInput{
					{
						Path:          "main.go",
						ChangeType:    store.FileChangeModified,
						Language:      "go",
						AddedLines:    4,
						DeletedLines:  1,
						BeforeContent: "package main\nfunc old() {}\n",
						AfterContent:  "package main\nfunc grpcMain() {}\nfunc serve() {}\nfunc closeAll() {}\nfunc syncBranch() {}\n",
						BeforeSHA:     "sha-before-1",
						AfterSHA:      "sha-after-3",
						UnifiedDiff:   "@@ -2 +2,4 @@\n-func old() {}\n+func grpcMain() {}\n+func serve() {}\n+func closeAll() {}\n+func syncBranch() {}\n",
					},
				},
			},
			{
				RepoFullName: "rustatian/krakozhia",
				BaseSHA:      "base-sha-1",
				HeadSHA:      "head-sha-3",
				UpToDate:     true,
			},
		},
	}
	env := newGRPCTestEnv(t, server.Config{
		Store:              st,
		Inference:          &stubInference{},
		ReviewBranchSyncer: fetcher,
		AuditWorkflow:      wf,
		PublicURL:          "https://kb.example.com",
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
		RepoFullName:   "rustatian/krakozhia",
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
		BaseSha:        "base-sha-2",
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
	}); err != nil || auditCtx.GetReviewDetail() == nil || auditCtx.GetBaseDetail() == nil || auditCtx.GetDesignDoc() == nil || auditCtx.GetReviewDetail().GetRevision().GetBaseSha() != "base-sha-2" {
		t.Fatalf("GetReviewAuditContext = (%+v, %v)", auditCtx, err)
	}

	// SyncReviewBranch: first call advances revision, second returns UpToDate=true.
	syncRev, err := env.reviews.SyncReviewBranch(ctx, &pb.SyncReviewBranchRequest{ReviewId: reviewID})
	if err != nil || !syncRev.GetSynced() || syncRev.GetUpToDate() || syncRev.GetRevision() != 3 || syncRev.GetCommitCount() != 2 {
		t.Fatalf("SyncReviewBranch first = (%+v, %v)", syncRev, err)
	}
	syncAgain, err := env.reviews.SyncReviewBranch(ctx, &pb.SyncReviewBranchRequest{ReviewId: reviewID})
	if err != nil || syncAgain.GetSynced() || !syncAgain.GetUpToDate() || syncAgain.GetRevision() != 3 {
		t.Fatalf("SyncReviewBranch second = (%+v, %v)", syncAgain, err)
	}

	// Stream test: viewer observes InitialState + live presence + comment.created + review.deleted; agent observes comments, audits, and review.deleted.
	viewerCtx, cancelViewer := context.WithTimeout(ctx, 15*time.Second)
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
	if vInit == nil || vInit.GetReviewId() != reviewID || vInit.GetCurrentRevision() != 3 || vInit.GetAgentStatus() != pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_OFFLINE {
		t.Fatalf("unexpected viewer InitialState: %+v", vInitMsg)
	}

	agentCtx, cancelAgent := context.WithTimeout(ctx, 15*time.Second)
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

	// Empty Side defaults: empty FilePath -> GENERAL, non-empty FilePath -> AFTER.
	generalComment, err := env.reviews.CreateReviewComment(ctx, &pb.CreateReviewCommentRequest{
		ReviewId: reviewID,
		Revision: 3,
		Body:     "General design question?",
	})
	if err != nil || generalComment.GetComment().GetId() <= 0 || generalComment.GetComment().GetSide() != pb.CommentSide_COMMENT_SIDE_GENERAL {
		t.Fatalf("CreateReviewComment general = (%+v, %v)", generalComment, err)
	}
	if aMsg, err := agentStream.Recv(); err != nil || aMsg.GetEvent().GetEvent() != "comment.created" || aMsg.GetEvent().GetComment().GetId() != generalComment.GetComment().GetId() {
		t.Fatalf("agent general comment = (%+v, %v)", aMsg, err)
	}
	if vMsg, err := viewerStream.Recv(); err != nil || vMsg.GetEvent().GetEvent() != "comment.created" || vMsg.GetEvent().GetComment().GetId() != generalComment.GetComment().GetId() {
		t.Fatalf("viewer general comment = (%+v, %v)", vMsg, err)
	}

	commentResp, err := env.reviews.CreateReviewComment(ctx, &pb.CreateReviewCommentRequest{
		ReviewId:  reviewID,
		Revision:  3,
		FilePath:  "main.go",
		StartLine: 2,
		EndLine:   2,
		Body:      "Why keep old signature?",
	})
	if err != nil || commentResp.GetComment().GetId() <= 0 || commentResp.GetComment().GetSide() != pb.CommentSide_COMMENT_SIDE_AFTER {
		t.Fatalf("CreateReviewComment file = (%+v, %v)", commentResp, err)
	}

	agentCommentMsg, err := agentStream.Recv()
	if err != nil {
		t.Fatalf("agent comment Recv: %v", err)
	}
	if ev := agentCommentMsg.GetEvent(); ev == nil || ev.GetEvent() != "comment.created" || ev.GetComment().GetId() != commentResp.GetComment().GetId() {
		t.Fatalf("expected comment.created event, got %+v", agentCommentMsg)
	}
	if vMsg, err := viewerStream.Recv(); err != nil || vMsg.GetEvent().GetEvent() != "comment.created" || vMsg.GetEvent().GetComment().GetId() != commentResp.GetComment().GetId() {
		t.Fatalf("viewer file comment = (%+v, %v)", vMsg, err)
	}
	if _, err := env.reviews.UpdateReviewCommentStatus(ctx, &pb.UpdateReviewCommentStatusRequest{
		ReviewId:  reviewID,
		CommentId: commentResp.GetComment().GetId(),
		Status:    pb.CommentStatus_COMMENT_STATUS_RESOLVED,
	}); err != nil {
		t.Fatalf("UpdateReviewCommentStatus: %v", err)
	}

	// Verify agent reconnect with non-zero AfterComment skips first comment and replays only the second.
	replayCtx, cancelReplay := context.WithTimeout(ctx, 5*time.Second)
	defer cancelReplay()
	replayStream, err := env.reviews.WatchReviewEvents(replayCtx, &pb.WatchReviewEventsRequest{
		ReviewId:     reviewID,
		Role:         pb.StreamRole_STREAM_ROLE_AGENT,
		AfterComment: generalComment.GetComment().GetId(),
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
	if ev := replayed.GetEvent(); ev == nil || ev.GetComment().GetId() != commentResp.GetComment().GetId() || ev.GetNextAfterComment() != commentResp.GetComment().GetId() {
		t.Fatalf("unexpected replayed event: %+v", replayed)
	}
	cancelReplay()

	// Exercise UpdateReviewStatus(APPROVED) and IgnoreApproved/IgnoreApprovedRevision behavior.
	if approvedRev, err := env.reviews.UpdateReviewStatus(ctx, &pb.UpdateReviewStatusRequest{
		ReviewId:         reviewID,
		Status:           pb.ReviewStatus_REVIEW_STATUS_APPROVED,
		ExpectedRevision: 3,
	}); err != nil || approvedRev.GetReview().GetStatus() != pb.ReviewStatus_REVIEW_STATUS_APPROVED {
		t.Fatalf("UpdateReviewStatus(APPROVED) = (%+v, %v)", approvedRev, err)
	}

	exitAppCtx, cancelExitApp := context.WithTimeout(ctx, 5*time.Second)
	defer cancelExitApp()
	exitAppStream, err := env.reviews.WatchReviewEvents(exitAppCtx, &pb.WatchReviewEventsRequest{
		ReviewId:     reviewID,
		Role:         pb.StreamRole_STREAM_ROLE_AGENT,
		AfterComment: commentResp.GetComment().GetId(),
	})
	if err != nil {
		t.Fatalf("WatchReviewEvents(approved default): %v", err)
	}
	if _, err := exitAppStream.Recv(); err != nil {
		t.Fatalf("approved default InitialState: %v", err)
	}
	appEv, err := exitAppStream.Recv()
	if err != nil || appEv.GetEvent().GetEvent() != "review.status" || appEv.GetEvent().GetStatus() != "approved" {
		t.Fatalf("approved default event = (%+v, %v)", appEv, err)
	}
	if _, eofErr := exitAppStream.Recv(); !errors.Is(eofErr, io.EOF) {
		t.Fatalf("expected EOF after approved review.status, got %v", eofErr)
	}
	cancelExitApp()

	keepOpenCtx, cancelKeepOpen := context.WithTimeout(ctx, 5*time.Second)
	defer cancelKeepOpen()
	keepOpenStream, err := env.reviews.WatchReviewEvents(keepOpenCtx, &pb.WatchReviewEventsRequest{
		ReviewId:               reviewID,
		Role:                   pb.StreamRole_STREAM_ROLE_AGENT,
		AfterComment:           commentResp.GetComment().GetId(),
		IgnoreApproved:         true,
		IgnoreApprovedRevision: 3,
	})
	if err != nil {
		t.Fatalf("WatchReviewEvents(ignore approved): %v", err)
	}
	if kInit, err := keepOpenStream.Recv(); err != nil || kInit.GetInitialState().GetReviewStatus() != pb.ReviewStatus_REVIEW_STATUS_APPROVED {
		t.Fatalf("ignore approved InitialState = (%+v, %v)", kInit, err)
	}
	if reopened, err := env.reviews.UpdateReviewStatus(ctx, &pb.UpdateReviewStatusRequest{
		ReviewId:         reviewID,
		Status:           pb.ReviewStatus_REVIEW_STATUS_OPEN,
		ExpectedRevision: 3,
	}); err != nil || reopened.GetReview().GetStatus() != pb.ReviewStatus_REVIEW_STATUS_OPEN {
		t.Fatalf("UpdateReviewStatus(OPEN) = (%+v, %v)", reopened, err)
	}
	reopenEv, err := keepOpenStream.Recv()
	if err != nil || reopenEv.GetEvent().GetEvent() != "review.status" || reopenEv.GetEvent().GetStatus() != "open" {
		t.Fatalf("ignore approved reopen event = (%+v, %v)", reopenEv, err)
	}
	cancelKeepOpen()

	// Exercise all audit & finding RPCs, including ReplyReviewFinding enum updates and GetReview Temporal fields.
	startedAudit, err := env.reviews.StartReviewAudit(ctx, &pb.StartReviewAuditRequest{
		ReviewId:  reviewID,
		Revision:  3,
		Mode:      pb.AuditMode_AUDIT_MODE_FULL,
		Reviewers: []string{"agy", "codex"},
	})
	if err != nil || startedAudit.GetAudit().GetAudit().GetId() == "" {
		t.Fatalf("StartReviewAudit = (%+v, %v)", startedAudit, err)
	}
	auditID := startedAudit.GetAudit().GetAudit().GetId()
	if _, err := st.UpsertReviewAuditGraphState(ctx, reviewID, auditID, []store.AuditGraphRunSeed{
		{
			NodeKey:         reviewwf.NodeKeyAgyGeneral,
			Reviewer:        store.ReviewerAgy,
			NodeKind:        store.AuditNodeKindReviewer,
			Label:           "Agy General",
			Status:          store.AuditRunStatusQueued,
			Model:           reviewwf.ModelGeminiHeliumHigh,
			ReasoningEffort: reviewwf.EffortHigh,
		},
	}, nil, nil); err != nil {
		t.Fatalf("UpsertReviewAuditGraphState: %v", err)
	}

	if listAudits, err := env.reviews.ListReviewAudits(ctx, &pb.ListReviewAuditsRequest{ReviewId: reviewID}); err != nil || len(listAudits.GetAudits()) != 1 || listAudits.GetLatestAudit().GetAudit().GetId() != auditID {
		t.Fatalf("ListReviewAudits = (%+v, %v)", listAudits, err)
	}
	if gotAudit, err := env.reviews.GetReviewAudit(ctx, &pb.GetReviewAuditRequest{ReviewId: reviewID, AuditId: auditID}); err != nil || gotAudit.GetAudit().GetAudit().GetId() != auditID {
		t.Fatalf("GetReviewAudit = (%+v, %v)", gotAudit, err)
	}
	if runUpd, err := env.reviews.UpdateReviewAuditRunStatus(ctx, &pb.UpdateReviewAuditRunStatusRequest{
		ReviewId:     reviewID,
		AuditId:      auditID,
		Reviewer:     "agy",
		NodeKey:      reviewwf.NodeKeyAgyGeneral,
		Status:       pb.AuditRunStatus_AUDIT_RUN_STATUS_RUNNING,
		StageMessage: "Analyzing diff",
		SessionId:    "sess-agy-1",
		PromptMd:     "Audit revision 3",
		InjectedContext: []*pb.InjectedContextItem{
			{Name: "review-design", Kind: "doc", ContentMd: "# Design"},
		},
	}); err != nil || runUpd.GetRun().GetStatus() != pb.AuditRunStatus_AUDIT_RUN_STATUS_RUNNING {
		t.Fatalf("UpdateReviewAuditRunStatus = (%+v, %v)", runUpd, err)
	}
	if promptsResp, err := env.reviews.GetReviewAuditPrompts(ctx, &pb.GetReviewAuditPromptsRequest{ReviewId: reviewID, AuditId: auditID}); err != nil ||
		!slices.ContainsFunc(promptsResp.GetPrompts(), func(p *pb.ReviewAuditRunPrompt) bool {
			return p.GetPromptMd() == "Audit revision 3"
		}) ||
		len(promptsResp.GetHistory()) != 1 || promptsResp.GetHistory()[0].GetNodeKey() != reviewwf.NodeKeyAgyGeneral {
		t.Fatalf("GetReviewAuditPrompts = (%+v, %v)", promptsResp, err)
	}
	if failedRun, err := env.reviews.FailReviewAuditRun(ctx, &pb.FailReviewAuditRunRequest{
		ReviewId:     reviewID,
		AuditId:      auditID,
		Reviewer:     "codex",
		NodeKey:      reviewwf.NodeKeyCodexFull,
		SessionId:    "sess-codex-1",
		ErrorMessage: "transient timeout",
	}); err != nil || !slices.ContainsFunc(failedRun.GetAudit().GetRuns(), func(r *pb.ReviewAuditRun) bool {
		return r.GetNodeKey() == reviewwf.NodeKeyCodexFull && r.GetStatus() == pb.AuditRunStatus_AUDIT_RUN_STATUS_FAILED
	}) {
		t.Fatalf("FailReviewAuditRun = (%+v, %v)", failedRun, err)
	}
	if retriedRun, err := env.reviews.RetryReviewAuditRun(ctx, &pb.RetryReviewAuditRunRequest{
		ReviewId: reviewID,
		AuditId:  auditID,
		Reviewer: "codex",
		NodeKey:  reviewwf.NodeKeyCodexFull,
	}); err != nil || !slices.ContainsFunc(retriedRun.GetAudit().GetRuns(), func(r *pb.ReviewAuditRun) bool {
		return r.GetNodeKey() == reviewwf.NodeKeyCodexFull && r.GetStatus() == pb.AuditRunStatus_AUDIT_RUN_STATUS_QUEUED
	}) {
		t.Fatalf("RetryReviewAuditRun = (%+v, %v)", retriedRun, err)
	}
	if _, err := env.reviews.CompleteReviewAuditRun(ctx, &pb.CompleteReviewAuditRunRequest{
		ReviewId:  reviewID,
		AuditId:   auditID,
		Reviewer:  "agy",
		NodeKey:   reviewwf.NodeKeyAgyGeneral,
		SessionId: "sess-agy-1",
		SummaryMd: "Found one bug.",
		Findings: []*pb.ReviewFindingInput{
			{
				Severity:       pb.FindingSeverity_FINDING_SEVERITY_MEDIUM,
				Likelihood:     pb.FindingLikelihood_FINDING_LIKELIHOOD_LOW,
				Category:       pb.FindingCategory_FINDING_CATEGORY_BUG,
				FilePath:       "main.go",
				Side:           pb.CommentSide_COMMENT_SIDE_AFTER,
				StartLine:      2,
				EndLine:        2,
				Title:          "Check error return",
				BodyMd:         "Function ignores returned error.",
				TriggerMd:      "Call fails under I/O error.",
				SuggestedFixMd: "Return the error to the caller.",
			},
		},
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(agy): %v", err)
	}
	if _, err := env.reviews.CompleteReviewAuditRun(ctx, &pb.CompleteReviewAuditRunRequest{
		ReviewId:  reviewID,
		AuditId:   auditID,
		Reviewer:  "codex",
		NodeKey:   reviewwf.NodeKeyCodexFull,
		SessionId: "sess-codex-2",
		SummaryMd: "No extra issues.",
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(codex): %v", err)
	}
	finalized, err := env.reviews.FinalizeReviewAudit(ctx, &pb.FinalizeReviewAuditRequest{
		ReviewId: reviewID,
		AuditId:  auditID,
	})
	if err != nil || finalized.GetAudit().GetAudit().GetStatus() != pb.AuditStatus_AUDIT_STATUS_AWAITING_TRIAGE || len(finalized.GetAudit().GetFindings()) != 1 {
		t.Fatalf("FinalizeReviewAudit = (%+v, %v)", finalized, err)
	}
	findingID := finalized.GetAudit().GetFindings()[0].GetId()

	if _, err := st.TriageReviewFindings(ctx, &store.TriageReviewFindingsInput{
		ReviewID:  reviewID,
		AuditID:   auditID,
		SummaryMD: "Confirmed single finding.",
		Decisions: []store.ReviewFindingTriageDecision{
			{
				FindingID:     findingID,
				TriageStatus:  store.FindingTriageConfirmed,
				MainAgentNote: "Confirmed.",
			},
		},
	}); err != nil {
		t.Fatalf("TriageReviewFindings: %v", err)
	}

	asked, err := env.reviews.AskReviewFinding(ctx, &pb.AskReviewFindingRequest{
		ReviewId:  reviewID,
		AuditId:   auditID,
		FindingId: findingID,
		BodyMd:    "Is this reachable during shutdown?",
	})
	if err != nil || len(asked.GetAudit().GetFindings()) == 0 || len(asked.GetAudit().GetFindings()[0].GetMessages()) == 0 {
		t.Fatalf("AskReviewFinding = (%+v, %v)", asked, err)
	}
	msgs := asked.GetAudit().GetFindings()[0].GetMessages()
	questionMsgID := msgs[len(msgs)-1].GetId()

	if _, err := env.reviews.RecordReviewAuditPrompt(ctx, &pb.RecordReviewAuditPromptRequest{
		ReviewId: reviewID, AuditId: auditID, NodeKey: "agy",
		Phase: pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_UNSPECIFIED, PromptMd: "bad",
	}); status.Code(err) != codes.InvalidArgument {
		t.Fatalf("expected InvalidArgument for unspecified phase, got %v", err)
	}
	if _, err := env.reviews.RecordReviewAuditPrompt(ctx, &pb.RecordReviewAuditPromptRequest{
		ReviewId: reviewID, AuditId: auditID, NodeKey: "agy",
		Phase:     pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_FOLLOWUP,
		FindingId: new(int64(999999)), PromptMd: "bad",
	}); status.Code(err) != codes.InvalidArgument {
		t.Fatalf("expected InvalidArgument for missing finding_id, got %v", err)
	}
	recorded, err := env.reviews.RecordReviewAuditPrompt(ctx, &pb.RecordReviewAuditPromptRequest{
		ReviewId: reviewID, AuditId: auditID, NodeKey: reviewwf.NodeKeyAgyGeneral,
		Phase:           pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_FOLLOWUP,
		FindingId:       new(findingID),
		MessageId:       new(questionMsgID),
		PromptMd:        "Followup revision 3",
		InjectedContext: []*pb.InjectedContextItem{{Name: "HOST_SKILLS.md", Kind: "skills_catalog", ContentMd: "# Skills"}},
	})
	if err != nil || recorded.GetId() <= 0 || recorded.GetAttempt() != 1 {
		t.Fatalf("RecordReviewAuditPrompt = (%+v, %v)", recorded, err)
	}
	if promptsResp, err := env.reviews.GetReviewAuditPrompts(ctx, &pb.GetReviewAuditPromptsRequest{ReviewId: reviewID, AuditId: auditID}); err != nil ||
		!slices.ContainsFunc(promptsResp.GetPrompts(), func(p *pb.ReviewAuditRunPrompt) bool {
			return p.GetPromptMd() == "Followup revision 3"
		}) ||
		len(promptsResp.GetHistory()) != 2 ||
		promptsResp.GetHistory()[0].GetPromptMd() != "Audit revision 3" ||
		promptsResp.GetHistory()[1].GetId() != recorded.GetId() ||
		promptsResp.GetHistory()[1].GetFindingId() != findingID ||
		promptsResp.GetHistory()[1].GetMessageId() != questionMsgID {
		t.Fatalf("GetReviewAuditPrompts after followup = (%+v, %v)", promptsResp, err)
	}

	replied, err := env.reviews.ReplyReviewFinding(ctx, &pb.ReplyReviewFindingRequest{
		ReviewId:          reviewID,
		AuditId:           auditID,
		FindingId:         findingID,
		ReplyToMessageId:  questionMsgID,
		Reviewer:          "agy",
		SessionId:         "sess-agy-1",
		Stance:            pb.FindingStance_FINDING_STANCE_REVISED,
		BodyMd:            "Reachable on normal shutdown; upgrading severity and likelihood.",
		UpdatedSeverity:   pb.FindingSeverity_FINDING_SEVERITY_HIGH,
		UpdatedLikelihood: pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM,
	})
	if err != nil || len(replied.GetAudit().GetFindings()) == 0 ||
		replied.GetAudit().GetFindings()[0].GetSeverity() != pb.FindingSeverity_FINDING_SEVERITY_HIGH ||
		replied.GetAudit().GetFindings()[0].GetLikelihood() != pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM {
		t.Fatalf("ReplyReviewFinding = (%+v, %v)", replied, err)
	}

	if decided, err := env.reviews.SetReviewFindingDecision(ctx, &pb.SetReviewFindingDecisionRequest{
		ReviewId:  reviewID,
		AuditId:   auditID,
		FindingId: findingID,
		Decision:  pb.FindingFixDecision_FINDING_FIX_DECISION_REJECTED,
	}); err != nil || decided.GetAudit().GetFindings()[0].GetHumanDecision() != pb.FindingFixDecision_FINDING_FIX_DECISION_REJECTED {
		t.Fatalf("SetReviewFindingDecision = (%+v, %v)", decided, err)
	}
	if staged, err := env.reviews.StageConfirmedFindings(ctx, &pb.StageConfirmedFindingsRequest{
		ReviewId: reviewID,
		AuditId:  auditID,
	}); err != nil || staged.GetAudit().GetFindings()[0].GetHumanDecision() != pb.FindingFixDecision_FINDING_FIX_DECISION_APPROVED {
		t.Fatalf("StageConfirmedFindings = (%+v, %v)", staged, err)
	}
	if planResp, err := env.reviews.SubmitReviewFixPlan(ctx, &pb.SubmitReviewFixPlanRequest{
		ReviewId:           reviewID,
		AuditId:            auditID,
		ApprovedFindingIds: []int64{findingID},
	}); err != nil || planResp.GetAudit().GetAudit().GetStatus() != pb.AuditStatus_AUDIT_STATUS_FIXES_APPROVED {
		t.Fatalf("SubmitReviewFixPlan = (%+v, %v)", planResp, err)
	}

	// Start and cancel a second audit on revision 3.
	secondAudit, err := env.reviews.StartReviewAudit(ctx, &pb.StartReviewAuditRequest{
		ReviewId:  reviewID,
		Revision:  3,
		Mode:      pb.AuditMode_AUDIT_MODE_FULL,
		Reviewers: []string{"agy"},
	})
	if err != nil {
		t.Fatalf("StartReviewAudit second: %v", err)
	}
	if cancelled, err := env.reviews.CancelReviewAudit(ctx, &pb.CancelReviewAuditRequest{
		ReviewId: reviewID,
		AuditId:  secondAudit.GetAudit().GetAudit().GetId(),
		Reason:   "test cancellation",
	}); err != nil || cancelled.GetAudit().GetAudit().GetStatus() != pb.AuditStatus_AUDIT_STATUS_CANCELLED {
		t.Fatalf("CancelReviewAudit = (%+v, %v)", cancelled, err)
	}

	detailWithAudit, err := env.reviews.GetReview(ctx, &pb.GetReviewRequest{
		ReviewId:  reviewID,
		FilesMode: pb.FilesMode_FILES_MODE_METADATA,
	})
	if err != nil || detailWithAudit.GetTemporalUiUrl() != "https://temporal.example.com" || detailWithAudit.GetLatestAudit() == nil {
		t.Fatalf("GetReview after audit = (%+v, %v)", detailWithAudit, err)
	}

	// Reopen a fresh agent stream (the earlier agentStream closed when UpdateReviewStatus(APPROVED) ran).
	agent2Ctx, cancelAgent2 := context.WithTimeout(ctx, 10*time.Second)
	defer cancelAgent2()
	agent2Stream, err := env.reviews.WatchReviewEvents(agent2Ctx, &pb.WatchReviewEventsRequest{
		ReviewId:     reviewID,
		Role:         pb.StreamRole_STREAM_ROLE_AGENT,
		AfterComment: commentResp.GetComment().GetId(),
	})
	if err != nil {
		t.Fatalf("WatchReviewEvents agent2: %v", err)
	}
	if _, err := agent2Stream.Recv(); err != nil {
		t.Fatalf("agent2 InitialState: %v", err)
	}

	if _, err := env.reviews.DeleteReview(ctx, &pb.DeleteReviewRequest{ReviewId: reviewID}); err != nil {
		t.Fatalf("DeleteReview: %v", err)
	}
	for {
		msg, err := agent2Stream.Recv()
		if err != nil {
			t.Fatalf("agent stream before review.deleted: %v", err)
		}
		if ev := msg.GetEvent(); ev != nil && ev.GetEvent() == "review.deleted" {
			if ev.GetReviewId() != reviewID {
				t.Fatalf("agent review.deleted review_id = %q, want %q", ev.GetReviewId(), reviewID)
			}
			_, eofErr := agent2Stream.Recv()
			if !errors.Is(eofErr, io.EOF) {
				t.Fatalf("expected EOF after agent review.deleted, got %v", eofErr)
			}
			break
		}
	}
	for {
		msg, err := viewerStream.Recv()
		if err != nil {
			t.Fatalf("viewer stream before review.deleted: %v", err)
		}
		if ev := msg.GetEvent(); ev != nil && ev.GetEvent() == "review.deleted" {
			if ev.GetReviewId() != reviewID {
				t.Fatalf("viewer review.deleted review_id = %q, want %q", ev.GetReviewId(), reviewID)
			}
			_, eofErr := viewerStream.Recv()
			if !errors.Is(eofErr, io.EOF) {
				t.Fatalf("expected EOF after viewer review.deleted, got %v", eofErr)
			}
			break
		}
	}
}

func TestReviewSkillsGRPCAuthAndRoundTrip(t *testing.T) {
	t.Parallel()

	t.Run("auth_and_store_unavailable", func(t *testing.T) {
		t.Parallel()
		env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)
		if _, err := env.reviews.ListReviewSkills(t.Context(), &pb.ListReviewSkillsRequest{}); status.Code(err) != codes.Unauthenticated {
			t.Fatalf("unauthenticated ListReviewSkills code = %s (%v), want Unauthenticated", status.Code(err), err)
		}
		ctx := authedCtx(t.Context(), testGRPCToken)
		if _, err := env.reviews.ListReviewSkills(ctx, &pb.ListReviewSkillsRequest{}); status.Code(err) != codes.Unavailable {
			t.Fatalf("storeless ListReviewSkills code = %s (%v), want Unavailable", status.Code(err), err)
		}
		if _, err := env.reviews.GetReviewSkill(ctx, &pb.GetReviewSkillRequest{Name: "rust-review"}); status.Code(err) != codes.Unavailable {
			t.Fatalf("storeless GetReviewSkill code = %s (%v), want Unavailable", status.Code(err), err)
		}
		if _, err := env.reviews.UpsertReviewSkill(ctx, &pb.UpsertReviewSkillRequest{Name: "rust-review"}); status.Code(err) != codes.Unavailable {
			t.Fatalf("storeless UpsertReviewSkill code = %s (%v), want Unavailable", status.Code(err), err)
		}
		if _, err := env.reviews.DeleteReviewSkill(ctx, &pb.DeleteReviewSkillRequest{Name: "rust-review"}); status.Code(err) != codes.Unavailable {
			t.Fatalf("storeless DeleteReviewSkill code = %s (%v), want Unavailable", status.Code(err), err)
		}
	})

	t.Run("round_trip_and_audit_context_scoping", func(t *testing.T) {
		t.Parallel()
		st := openGRPCTestStore(t)
		env := newGRPCTestEnv(t, server.Config{Store: st}, testGRPCToken)
		ctx := authedCtx(t.Context(), testGRPCToken)

		if _, err := env.reviews.GetReviewSkill(ctx, &pb.GetReviewSkillRequest{Name: "missing-skill"}); status.Code(err) != codes.NotFound {
			t.Fatalf("missing GetReviewSkill code = %s (%v), want NotFound", status.Code(err), err)
		}
		if _, err := env.reviews.UpsertReviewSkill(ctx, &pb.UpsertReviewSkillRequest{
			Name:  "bad-skill",
			Files: []*pb.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("no frontmatter")}},
		}); status.Code(err) != codes.InvalidArgument {
			t.Fatalf("invalid UpsertReviewSkill code = %s (%v), want InvalidArgument", status.Code(err), err)
		}

		skillMD := []byte("---\nname: go-audit\ndescription: \"Audit Go code.\"\n---\n# Go\n")
		runSH := []byte("#!/bin/sh\n")
		upserted, err := env.reviews.UpsertReviewSkill(ctx, &pb.UpsertReviewSkillRequest{
			Name:         "go-audit",
			Project:      new("krakozhia"),
			Languages:    &pb.ReviewSkillLanguages{Values: []string{"go"}},
			PathPatterns: &pb.ReviewSkillStringList{Values: []string{"**/*.go"}},
			Lenses:       &pb.ReviewSkillStringList{Values: []string{"codex"}},
			OverlayMd:    new("Check error wrapping."),
			Files: []*pb.ReviewSkillFileInput{
				{RelPath: "SKILL.md", Content: skillMD},
				{RelPath: "scripts/__init__.py", Content: nil},
				{RelPath: "scripts/run.sh", Content: runSH, Executable: true},
			},
		})
		if err != nil {
			t.Fatalf("UpsertReviewSkill: %v", err)
		}
		sk := upserted.GetSkill()
		if sk.GetFileCount() != 3 || sk.GetOverlayMd() != "Check error wrapping." || !sk.GetEnabled() ||
			strings.Join(sk.GetPathPatterns(), ",") != "**/*.go" || strings.Join(sk.GetLenses(), ",") != "codex" {
			t.Fatalf("unexpected upserted skill: %+v", sk)
		}

		// Save a non-matching Rust skill and a tutorial-worker-only Go skill to verify language and lens scoping.
		if _, err := env.reviews.UpsertReviewSkill(ctx, &pb.UpsertReviewSkillRequest{
			Name:      "rust-only",
			Languages: &pb.ReviewSkillLanguages{Values: []string{"rust"}},
			Files:     []*pb.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("---\nname: rust-only\ndescription: \"Rust only.\"\n---\n")}},
		}); err != nil {
			t.Fatalf("UpsertReviewSkill(rust-only): %v", err)
		}
		if _, err := env.reviews.UpsertReviewSkill(ctx, &pb.UpsertReviewSkillRequest{
			Name:      "tutorial-go",
			Languages: &pb.ReviewSkillLanguages{Values: []string{"go"}},
			Lenses:    &pb.ReviewSkillStringList{Values: []string{"tutorial-worker"}},
			Files:     []*pb.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("---\nname: tutorial-go\ndescription: \"Tutorial Go.\"\n---\n")}},
		}); err != nil {
			t.Fatalf("UpsertReviewSkill(tutorial-go): %v", err)
		}

		got, err := env.reviews.GetReviewSkill(ctx, &pb.GetReviewSkillRequest{Name: "go-audit"})
		if err != nil {
			t.Fatalf("GetReviewSkill: %v", err)
		}
		files := got.GetFiles()
		if len(files) != 3 {
			t.Fatalf("GetReviewSkill file count = %d, want 3: %+v", len(files), files)
		}
		wantOrder := []string{"SKILL.md", "scripts/__init__.py", "scripts/run.sh"}
		for i, wantPath := range wantOrder {
			if files[i].GetRelPath() != wantPath {
				t.Fatalf("GetReviewSkill files[%d].RelPath = %q, want COLLATE C %q (full: %+v)", i, files[i].GetRelPath(), wantPath, files)
			}
		}
		if len(files[1].GetContent()) != 0 {
			t.Fatalf("expected 0-byte __init__.py content, got %q", files[1].GetContent())
		}
		if !files[2].GetExecutable() {
			t.Fatalf("expected scripts/run.sh executable=true, got %+v", files[2])
		}

		listResp, err := env.reviews.ListReviewSkills(ctx, &pb.ListReviewSkillsRequest{
			Project:   "krakozhia",
			Languages: []string{"go"},
			FilePaths: []string{"main.go"},
			Lens:      "codex",
		})
		if err != nil {
			t.Fatalf("ListReviewSkills: %v", err)
		}
		if len(listResp.GetSkills()) != 1 {
			t.Fatalf("ListReviewSkills count = %d, want 1: %+v", len(listResp.GetSkills()), listResp.GetSkills())
		}
		listed := listResp.GetSkills()[0]
		wantTotal := int64(len(skillMD) + len(runSH))
		if listed.GetName() != "go-audit" || listed.GetDescription() != "Audit Go code." ||
			listed.GetProject() != "krakozhia" || strings.Join(listed.GetLanguages(), ",") != "go" ||
			strings.Join(listed.GetPathPatterns(), ",") != "**/*.go" || strings.Join(listed.GetLenses(), ",") != "codex" ||
			listed.GetOverlayMd() != "Check error wrapping." || listed.GetContentHash() != sk.GetContentHash() ||
			!listed.GetEnabled() || listed.GetFileCount() != 3 || listed.GetTotalBytes() != wantTotal {
			t.Fatalf("unexpected ListReviewSkills item: %+v", listed)
		}

		created, err := env.reviews.CreateReview(ctx, &pb.CreateReviewRequest{
			Project: "krakozhia",
			Title:   "Skill context test",
			Branch:  "feat/skills",
			BaseRef: "main",
			Files: []*pb.ReviewFileInput{
				{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", AfterContent: "package main\n"},
			},
		})
		if err != nil {
			t.Fatalf("CreateReview: %v", err)
		}
		auditCtx, err := env.reviews.GetReviewAuditContext(ctx, &pb.GetReviewAuditContextRequest{ReviewId: created.GetReviewId(), Lens: "codex"})
		if err != nil {
			t.Fatalf("GetReviewAuditContext: %v", err)
		}
		if len(auditCtx.GetReviewSkills()) != 1 || auditCtx.GetReviewSkills()[0].GetName() != "go-audit" {
			t.Fatalf("unexpected scoped review_skills in audit context (lens=codex): %+v", auditCtx.GetReviewSkills())
		}

		skippedOnly, err := env.reviews.CreateReview(ctx, &pb.CreateReviewRequest{
			Project: "krakozhia",
			Title:   "Skipped files only",
			Branch:  "feat/skipped-only",
			BaseRef: "main",
			Files: []*pb.ReviewFileInput{
				{Path: "go.sum", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, Language: "go", OmittedReason: "lockfile"},
			},
		})
		if err != nil {
			t.Fatalf("CreateReview(skippedOnly): %v", err)
		}
		skippedCtx, err := env.reviews.GetReviewAuditContext(ctx, &pb.GetReviewAuditContextRequest{ReviewId: skippedOnly.GetReviewId(), Lens: "codex"})
		if err != nil {
			t.Fatalf("GetReviewAuditContext(skippedOnly): %v", err)
		}
		if len(skippedCtx.GetReviewSkills()) != 0 {
			t.Fatalf("expected skipped-files-only review to exclude language-scoped skills, got %+v", skippedCtx.GetReviewSkills())
		}

		// Omitted optional fields preserve project, languages, path_patterns, lenses, overlay_md, and enabled.
		preserved, err := env.reviews.UpsertReviewSkill(ctx, &pb.UpsertReviewSkillRequest{
			Name:  "go-audit",
			Files: []*pb.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: skillMD}},
		})
		if err != nil {
			t.Fatalf("UpsertReviewSkill(preserve): %v", err)
		}
		if preserved.GetSkill().GetProject() != "krakozhia" || strings.Join(preserved.GetSkill().GetLanguages(), ",") != "go" ||
			strings.Join(preserved.GetSkill().GetPathPatterns(), ",") != "**/*.go" || strings.Join(preserved.GetSkill().GetLenses(), ",") != "codex" ||
			preserved.GetSkill().GetOverlayMd() != "Check error wrapping." || !preserved.GetSkill().GetEnabled() {
			t.Fatalf("omitted optional fields did not preserve metadata: %+v", preserved.GetSkill())
		}

		// Explicit empty optional fields clear project, languages, path_patterns, lenses, overlay_md, and disable skill.
		cleared, err := env.reviews.UpsertReviewSkill(ctx, &pb.UpsertReviewSkillRequest{
			Name:         "go-audit",
			Project:      new(""),
			Languages:    &pb.ReviewSkillLanguages{},
			PathPatterns: &pb.ReviewSkillStringList{},
			Lenses:       &pb.ReviewSkillStringList{},
			OverlayMd:    new(""),
			Enabled:      new(false),
			Files:        []*pb.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: skillMD}},
		})
		if err != nil {
			t.Fatalf("UpsertReviewSkill(clear): %v", err)
		}
		if cleared.GetSkill().GetProject() != "" || len(cleared.GetSkill().GetLanguages()) != 0 ||
			len(cleared.GetSkill().GetPathPatterns()) != 0 || len(cleared.GetSkill().GetLenses()) != 0 ||
			cleared.GetSkill().GetOverlayMd() != "" || cleared.GetSkill().GetEnabled() {
			t.Fatalf("explicit empty optional fields did not clear metadata: %+v", cleared.GetSkill())
		}

		delResp, err := env.reviews.DeleteReviewSkill(ctx, &pb.DeleteReviewSkillRequest{Name: "go-audit"})
		if err != nil || !delResp.GetDeleted() {
			t.Fatalf("DeleteReviewSkill = (%+v, %v), want deleted=true", delResp, err)
		}
		delAgain, err := env.reviews.DeleteReviewSkill(ctx, &pb.DeleteReviewSkillRequest{Name: "go-audit"})
		if err != nil || delAgain.GetDeleted() {
			t.Fatalf("DeleteReviewSkill(missing) = (%+v, %v), want deleted=false", delAgain, err)
		}
	})
}

func TestGetReviewAuditContextResolvesRepoFromProjectRepos(t *testing.T) {
	t.Parallel()

	t.Run("falls_back_to_project_repos", func(t *testing.T) {
		t.Parallel()
		st := openGRPCTestStore(t)
		env := newGRPCTestEnv(t, server.Config{Store: st}, testGRPCToken)
		ctx := authedCtx(t.Context(), testGRPCToken)

		if err := st.UpsertProjectRepo(ctx, "demo-proj", "acme/demo-proj"); err != nil {
			t.Fatalf("UpsertProjectRepo: %v", err)
		}
		created, err := env.reviews.CreateReview(ctx, &pb.CreateReviewRequest{
			Project: "demo-proj",
			Title:   "Fallback repo test",
			Branch:  "feat/repo",
			BaseRef: "main",
			Files: []*pb.ReviewFileInput{
				{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", AfterContent: "package main\n"},
			},
		})
		if err != nil {
			t.Fatalf("CreateReview: %v", err)
		}
		auditCtx, err := env.reviews.GetReviewAuditContext(ctx, &pb.GetReviewAuditContextRequest{ReviewId: created.GetReviewId()})
		if err != nil {
			t.Fatalf("GetReviewAuditContext: %v", err)
		}
		if got := auditCtx.GetReviewDetail().GetReview().GetRepoFullName(); got != "acme/demo-proj" {
			t.Fatalf("RepoFullName = %q, want acme/demo-proj", got)
		}
	})

	t.Run("explicit_repo_takes_precedence", func(t *testing.T) {
		t.Parallel()
		st := openGRPCTestStore(t)
		env := newGRPCTestEnv(t, server.Config{Store: st}, testGRPCToken)
		ctx := authedCtx(t.Context(), testGRPCToken)

		if err := st.UpsertProjectRepo(ctx, "demo-proj", "acme/default-repo"); err != nil {
			t.Fatalf("UpsertProjectRepo: %v", err)
		}
		created, err := env.reviews.CreateReview(ctx, &pb.CreateReviewRequest{
			Project:      "demo-proj",
			RepoFullName: "acme/explicit-repo",
			Title:        "Explicit repo test",
			Branch:       "feat/repo",
			BaseRef:      "main",
			Files: []*pb.ReviewFileInput{
				{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", AfterContent: "package main\n"},
			},
		})
		if err != nil {
			t.Fatalf("CreateReview: %v", err)
		}
		auditCtx, err := env.reviews.GetReviewAuditContext(ctx, &pb.GetReviewAuditContextRequest{ReviewId: created.GetReviewId()})
		if err != nil {
			t.Fatalf("GetReviewAuditContext: %v", err)
		}
		if got := auditCtx.GetReviewDetail().GetReview().GetRepoFullName(); got != "acme/explicit-repo" {
			t.Fatalf("RepoFullName = %q, want acme/explicit-repo", got)
		}
	})
}
