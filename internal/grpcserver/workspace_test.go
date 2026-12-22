package grpcserver

import (
	"context"
	"errors"
	"io"
	"slices"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	healthpb "google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/proto"

	"github.com/rustatian/krakozhia/internal/eventbus"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func recvWorkspaceResponseUntil(
	t *testing.T,
	stream pb.WorkspaceService_WatchWorkspaceClient,
	timeout time.Duration,
	desc string,
	match func(*pb.WatchWorkspaceResponse) bool,
) *pb.WatchWorkspaceResponse {
	t.Helper()
	type recvMsg struct {
		resp *pb.WatchWorkspaceResponse
		err  error
	}
	deadline := time.Now().Add(timeout)
	for {
		rem := time.Until(deadline)
		if rem <= 0 {
			t.Fatalf("timed out waiting for workspace response (%s)", desc)
		}
		ch := make(chan recvMsg, 1)
		go func() {
			r, err := stream.Recv()
			ch <- recvMsg{resp: r, err: err}
		}()
		select {
		case msg := <-ch:
			if msg.err != nil {
				t.Fatalf("WatchWorkspace Recv while waiting for %s: %v", desc, msg.err)
			}
			if match(msg.resp) {
				return msg.resp
			}
		case <-time.After(rem):
			t.Fatalf("timed out waiting for workspace response (%s)", desc)
		}
	}
}

func recvWorkspaceDeltaUntil(
	t *testing.T,
	stream pb.WorkspaceService_WatchWorkspaceClient,
	timeout time.Duration,
	desc string,
	match func(*pb.WorkspaceDelta) bool,
) *pb.WorkspaceDelta {
	t.Helper()
	resp := recvWorkspaceResponseUntil(t, stream, timeout, desc, func(r *pb.WatchWorkspaceResponse) bool {
		delta := r.GetDelta()
		return delta != nil && match(delta)
	})
	return resp.GetDelta()
}

func TestWatchWorkspaceValidation(t *testing.T) {
	env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)

	cases := []struct {
		name     string
		authed   bool
		req      *pb.WatchWorkspaceRequest
		wantCode codes.Code
	}{
		{
			name:     "unauthenticated returns Unauthenticated",
			authed:   false,
			req:      &pb.WatchWorkspaceRequest{},
			wantCode: codes.Unauthenticated,
		},
		{
			name:     "negative reviews_limit returns InvalidArgument",
			authed:   true,
			req:      &pb.WatchWorkspaceRequest{ReviewsLimit: -1},
			wantCode: codes.InvalidArgument,
		},
		{
			name:     "negative activity_limit returns InvalidArgument",
			authed:   true,
			req:      &pb.WatchWorkspaceRequest{ActivityLimit: -1},
			wantCode: codes.InvalidArgument,
		},
		{
			name:     "nil store returns Unavailable",
			authed:   true,
			req:      &pb.WatchWorkspaceRequest{},
			wantCode: codes.Unavailable,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			if tc.authed {
				ctx = authedCtx(ctx, testGRPCToken)
			}
			stream, err := env.workspace.WatchWorkspace(ctx, tc.req)
			if err != nil {
				if got := status.Code(err); got != tc.wantCode {
					t.Fatalf("WatchWorkspace open code = %s, want %s (%v)", got, tc.wantCode, err)
				}
				return
			}
			_, err = stream.Recv()
			if got := status.Code(err); got != tc.wantCode {
				t.Fatalf("WatchWorkspace recv code = %s, want %s (%v)", got, tc.wantCode, err)
			}
		})
	}
}

func TestWorkspaceConvertersAndHealthEqual(t *testing.T) {
	t1 := time.Date(2026, 12, 18, 22, 0, 0, 0, time.UTC)
	t2 := t1.Add(30 * time.Second)

	baseMeta := &pb.GetMetaResponse{
		Version:         "0.1.0",
		PublicUrl:       "https://kb.lab.rustatian.me",
		TemporalUiUrl:   "https://temporal.lab.rustatian.me",
		TemporalEnabled: true,
		DatabaseStatus:  "ok",
	}
	h1 := workspaceHealthToProto(baseMeta, 1, t1)
	h2 := workspaceHealthToProto(baseMeta, 1, t2)
	if !workspaceHealthEqual(h1, h2) {
		t.Fatal("workspaceHealthEqual should ignore SampledAt timestamp")
	}

	diffCases := []struct {
		name string
		a    *pb.WorkspaceHealth
		b    *pb.WorkspaceHealth
		want bool
	}{
		{name: "both nil", a: nil, b: nil, want: true},
		{name: "one nil", a: h1, b: nil, want: false},
		{
			name: "active review agents changed",
			a:    h1,
			b:    workspaceHealthToProto(baseMeta, 0, t1),
			want: false,
		},
		{
			name: "database status changed",
			a:    h1,
			b: func() *pb.WorkspaceHealth {
				degraded := proto.Clone(h1).(*pb.WorkspaceHealth)
				degraded.DatabaseStatus = "degraded"
				return degraded
			}(),
			want: false,
		},
	}
	for _, tc := range diffCases {
		t.Run(tc.name, func(t *testing.T) {
			if got := workspaceHealthEqual(tc.a, tc.b); got != tc.want {
				t.Fatalf("workspaceHealthEqual = %v, want %v", got, tc.want)
			}
		})
	}

	if got := workspaceActivityToProto(nil); got != nil {
		t.Fatalf("workspaceActivityToProto(nil) = %v, want nil", got)
	}
	kindCases := []struct {
		topic eventbus.Topic
		want  pb.WorkspaceActivityKind
	}{
		{topic: eventbus.TopicReview, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_REVIEW},
		{topic: eventbus.TopicAudit, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_AUDIT},
		{topic: eventbus.Topic("other"), want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_UNSPECIFIED},
	}
	for _, tc := range kindCases {
		got := workspaceActivityToProto(&eventbus.Activity{
			Seq:      7,
			Topic:    tc.topic,
			Action:   "updated",
			Project:  "krakozhia",
			TargetID: "id-1",
			Title:    "Item",
		})
		if got.GetKind() != tc.want || got.GetSeq() != 7 || got.GetProject() != "krakozhia" {
			t.Fatalf("topic %q -> %+v, want kind %v", tc.topic, got, tc.want)
		}
	}
}

func TestWorkspaceBatchCoalescing(t *testing.T) {
	b := workspaceBatch{
		reviewUpserts:  map[string]struct{}{},
		reviewRemovals: map[string]struct{}{},
	}

	b.apply(&eventbus.Event{Seq: 1, Topic: eventbus.TopicReview, TargetID: "rev_1", AffectsStats: true, AffectsProjects: true})
	b.apply(&eventbus.Event{Seq: 2, Topic: eventbus.TopicAudit, TargetID: "rev_2"})
	b.apply(&eventbus.Event{Seq: 3, Topic: eventbus.TopicReview, TargetID: "rev_1", Deleted: true})
	b.apply(&eventbus.Event{Seq: 4, Topic: eventbus.TopicAudit, TargetID: "rev_1"})
	b.apply(&eventbus.Event{Seq: 5, Topic: eventbus.TopicHealth, Activity: &eventbus.Activity{Topic: eventbus.TopicReview, Action: "created", Title: "New"}})

	if b.seq != 5 || !b.statsDirty || !b.projectsDirty || !b.healthDirty {
		t.Fatalf("unexpected batch dirty flags: %+v", b)
	}
	if _, ok := b.reviewRemovals["rev_1"]; !ok {
		t.Fatal("expected rev_1 in reviewRemovals")
	}
	if _, ok := b.reviewUpserts["rev_1"]; ok {
		t.Fatal("expected deleted rev_1 removed from reviewUpserts even after trailing TopicAudit")
	}
	if _, ok := b.reviewUpserts["rev_2"]; !ok {
		t.Fatal("expected audit event on rev_2 to trigger reviewUpserts")
	}
	if len(b.activities) != 1 || b.activities[0].Title != "New" {
		t.Fatalf("unexpected batch activities: %+v", b.activities)
	}
}

type fakeWorkspaceStream struct {
	grpc.ServerStream
	ctx  context.Context
	sent []*pb.WatchWorkspaceResponse
}

func (f *fakeWorkspaceStream) Context() context.Context { return f.ctx }

func (f *fakeWorkspaceStream) Send(msg *pb.WatchWorkspaceResponse) error {
	f.sent = append(f.sent, msg)
	return nil
}

func TestWorkspaceFlushBatchMonotonicSeqAndSnapshotActivityFilter(t *testing.T) {
	items := recentActivityToProto([]eventbus.Activity{
		{Seq: 12, Topic: eventbus.TopicReview, Action: "approved", Title: "Future 2"},
		{Seq: 11, Topic: eventbus.TopicReview, Action: "approved", Title: "Future 1"},
		{Seq: 10, Topic: eventbus.TopicReview, Action: "created", Title: "Included"},
		{Seq: 0, Topic: eventbus.TopicAudit, Action: "completed", Title: "Seeded"},
	}, 10, 2)
	if len(items) != 2 || items[0].GetTitle() != "Included" || items[1].GetTitle() != "Seeded" {
		t.Fatalf("unexpected filtered snapshot activities: %+v", items)
	}

	stream := &fakeWorkspaceStream{ctx: t.Context()}
	state := workspaceStreamState{stream: stream}
	batch := workspaceBatch{
		seq:            11,
		reviewUpserts:  map[string]struct{}{},
		reviewRemovals: map[string]struct{}{"rev_1": {}},
		activities: []eventbus.Activity{
			{Seq: 10, Topic: eventbus.TopicReview, Action: "created", TargetID: "rev_0", Title: "Older Act"},
		},
	}
	if err := state.flushBatch(t.Context(), &batch); err != nil {
		t.Fatalf("flushBatch: %v", err)
	}
	if len(stream.sent) != 2 {
		t.Fatalf("sent %d messages, want 2: %+v", len(stream.sent), stream.sent)
	}
	first := stream.sent[0].GetDelta()
	second := stream.sent[1].GetDelta()
	if first.GetSeq() != 11 || first.GetReviewRemovedId() != "rev_1" {
		t.Fatalf("unexpected first delta: %+v", first)
	}
	if second.GetSeq() != 11 || second.GetActivityAppended().GetSeq() != 10 {
		t.Fatalf("unexpected second delta: %+v", second)
	}
}

func TestWorkspaceStream(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{
		Store:     st,
		PublicURL: "https://kb.lab.rustatian.me",
	}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	healthResp, err := env.health.Check(t.Context(), &healthpb.HealthCheckRequest{
		Service: pb.WorkspaceService_ServiceDesc.ServiceName,
	})
	if err != nil {
		t.Fatalf("Health Check WorkspaceService: %v", err)
	}
	if healthResp.GetStatus() != healthpb.HealthCheckResponse_SERVING {
		t.Fatalf("WorkspaceService health = %v, want SERVING", healthResp.GetStatus())
	}

	wsStream, err := env.workspace.WatchWorkspace(ctx, &pb.WatchWorkspaceRequest{})
	if err != nil {
		t.Fatalf("WatchWorkspace: %v", err)
	}
	initMsg, err := wsStream.Recv()
	if err != nil {
		t.Fatalf("WatchWorkspace initial Recv: %v", err)
	}
	snap := initMsg.GetSnapshot()
	if snap == nil {
		t.Fatalf("expected initial WorkspaceSnapshot, got %+v", initMsg)
	}
	if snap.GetStats().GetReviews() != 0 {
		t.Fatalf("unexpected initial snapshot stats: %+v", snap.GetStats())
	}

	createdRev, err := env.reviews.CreateReview(ctx, &pb.CreateReviewRequest{
		Project: "rev-proj",
		Title:   "feat: stream deltas",
		Files: []*pb.ReviewFileInput{
			{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "review upserted", func(d *pb.WorkspaceDelta) bool {
		return d.GetReviewUpserted().GetReview().GetId() == createdRev.GetReviewId()
	})
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "projects updated", func(d *pb.WorkspaceDelta) bool {
		return slices.ContainsFunc(d.GetProjectsUpdated().GetProjects(), func(p *pb.WorkspaceProjectSummary) bool {
			return p.GetProject() == "rev-proj"
		})
	})
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "review activity appended", func(d *pb.WorkspaceDelta) bool {
		act := d.GetActivityAppended()
		return act != nil && act.GetKind() == pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_REVIEW && act.GetTargetId() == createdRev.GetReviewId()
	})

	agentCtx, cancelAgent := context.WithCancel(ctx)
	agentStream, err := env.reviews.WatchReviewEvents(agentCtx, &pb.WatchReviewEventsRequest{
		ReviewId: createdRev.GetReviewId(),
		Role:     pb.StreamRole_STREAM_ROLE_AGENT,
	})
	if err != nil {
		cancelAgent()
		t.Fatalf("WatchReviewEvents agent: %v", err)
	}
	if _, err := agentStream.Recv(); err != nil {
		cancelAgent()
		t.Fatalf("WatchReviewEvents agent initial: %v", err)
	}
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "agent online health delta", func(d *pb.WorkspaceDelta) bool {
		return d.GetHealthUpdated() != nil && d.GetHealthUpdated().GetActiveReviewAgents() == 1
	})

	if _, err := st.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     createdRev.GetReviewId(),
		SummaryMD:    "Promotes revision 1 to ready.",
		ReadingOrder: []string{"main.go"},
	}); err != nil {
		cancelAgent()
		t.Fatalf("SaveReviewNotes: %v", err)
	}

	viewerStream, err := env.reviews.WatchReviewEvents(ctx, &pb.WatchReviewEventsRequest{
		ReviewId: createdRev.GetReviewId(),
		Role:     pb.StreamRole_STREAM_ROLE_VIEWER,
	})
	if err != nil {
		cancelAgent()
		t.Fatalf("WatchReviewEvents viewer: %v", err)
	}
	if _, err := viewerStream.Recv(); err != nil {
		cancelAgent()
		t.Fatalf("WatchReviewEvents viewer initial: %v", err)
	}

	if _, err := env.reviews.UpdateReviewStatus(ctx, &pb.UpdateReviewStatusRequest{
		ReviewId:         createdRev.GetReviewId(),
		Status:           pb.ReviewStatus_REVIEW_STATUS_APPROVED,
		ExpectedRevision: 1,
	}); err != nil {
		cancelAgent()
		t.Fatalf("UpdateReviewStatus: %v", err)
	}
	revEvMsg, err := viewerStream.Recv()
	if err != nil {
		cancelAgent()
		t.Fatalf("WatchReviewEvents viewer status event: %v", err)
	}
	if revEvMsg.GetEvent().GetReviewSummary().GetReview().GetId() != createdRev.GetReviewId() ||
		revEvMsg.GetEvent().GetReviewSummary().GetReview().GetStatus() != pb.ReviewStatus_REVIEW_STATUS_APPROVED {
		cancelAgent()
		t.Fatalf("expected populated ReviewSummary on ReviewEvent, got %+v", revEvMsg.GetEvent())
	}

	cancelAgent()
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "agent offline health delta", func(d *pb.WorkspaceDelta) bool {
		return d.GetHealthUpdated() != nil && d.GetHealthUpdated().GetActiveReviewAgents() == 0
	})

	if _, err := env.reviews.DeleteReview(ctx, &pb.DeleteReviewRequest{ReviewId: createdRev.GetReviewId()}); err != nil {
		t.Fatalf("DeleteReview: %v", err)
	}
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "review removed delta", func(d *pb.WorkspaceDelta) bool {
		return d.GetReviewRemovedId() == createdRev.GetReviewId()
	})

	shutCtx, cancelShut := context.WithTimeout(t.Context(), 3*time.Second)
	defer cancelShut()
	env.grpcSrv.Shutdown(shutCtx)

	for {
		_, err := wsStream.Recv()
		if err == nil {
			continue
		}
		if !errors.Is(err, io.EOF) {
			if code := status.Code(err); code != codes.Canceled && code != codes.Unavailable {
				t.Fatalf("WatchWorkspace post-shutdown err = %v (code %s)", err, code)
			}
		}
		break
	}
}
