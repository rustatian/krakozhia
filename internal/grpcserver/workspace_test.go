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
			name:     "negative candidate_learnings_limit returns InvalidArgument",
			authed:   true,
			req:      &pb.WatchWorkspaceRequest{CandidateLearningsLimit: -1},
			wantCode: codes.InvalidArgument,
		},
		{
			name:     "negative tutorials_limit returns InvalidArgument",
			authed:   true,
			req:      &pb.WatchWorkspaceRequest{TutorialsLimit: -1},
			wantCode: codes.InvalidArgument,
		},
		{
			name:     "negative jobs_limit returns InvalidArgument",
			authed:   true,
			req:      &pb.WatchWorkspaceRequest{JobsLimit: -1},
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
		Version:           "0.1.0",
		PublicUrl:         "https://kb.lab.rustatian.me",
		TemporalUiUrl:     "https://temporal.lab.rustatian.me",
		InferenceEnabled:  true,
		GithubSyncEnabled: true,
		TemporalEnabled:   true,
		BranchSyncEnabled: true,
		DatabaseStatus:    "ok",
		InferenceStatus:   "ok",
	}
	h1 := workspaceHealthToProto(baseMeta, 1, 2, t1)
	h2 := workspaceHealthToProto(baseMeta, 1, 2, t2)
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
			b:    workspaceHealthToProto(baseMeta, 0, 2, t1),
			want: false,
		},
		{
			name: "online tutorial workers changed",
			a:    h1,
			b:    workspaceHealthToProto(baseMeta, 1, 0, t1),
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
		{topic: eventbus.TopicLearning, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_LEARNING},
		{topic: eventbus.TopicTutorial, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_TUTORIAL},
		{topic: eventbus.TopicDocument, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_DOCUMENT},
		{topic: eventbus.TopicNote, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_NOTE},
		{topic: eventbus.TopicResource, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_RESOURCE},
		{topic: eventbus.TopicBenchmark, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_BENCHMARK},
		{topic: eventbus.TopicJob, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_JOB},
		{topic: eventbus.TopicProject, want: pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_PROJECT},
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

func TestWorkspaceBatchCoalescingAndJobFilter(t *testing.T) {
	b := workspaceBatch{
		reviewUpserts:    map[string]struct{}{},
		reviewRemovals:   map[string]struct{}{},
		learningUpserts:  map[string]struct{}{},
		learningRemovals: map[string]struct{}{},
		tutorialUpserts:  map[string]struct{}{},
		tutorialRemovals: map[string]struct{}{},
	}

	b.apply(&eventbus.Event{Seq: 1, Topic: eventbus.TopicReview, TargetID: "rev_1", AffectsStats: true, AffectsProjects: true})
	b.apply(&eventbus.Event{Seq: 2, Topic: eventbus.TopicAudit, TargetID: "rev_2"})
	b.apply(&eventbus.Event{Seq: 3, Topic: eventbus.TopicReview, TargetID: "rev_1", Deleted: true})
	b.apply(&eventbus.Event{Seq: 4, Topic: eventbus.TopicAudit, TargetID: "rev_1"})
	b.apply(&eventbus.Event{Seq: 5, Topic: eventbus.TopicLearning, TargetID: "learn_1", Deleted: true})
	b.apply(&eventbus.Event{Seq: 6, Topic: eventbus.TopicLearning, TargetID: "learn_1", AffectsJobs: true})
	b.apply(&eventbus.Event{Seq: 7, Topic: eventbus.TopicHealth, Activity: &eventbus.Activity{Topic: eventbus.TopicReview, Action: "created", Title: "New"}})

	if b.seq != 7 || !b.statsDirty || !b.projectsDirty || !b.jobsDirty || !b.healthDirty {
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
	if _, ok := b.learningUpserts["learn_1"]; !ok {
		t.Fatal("expected recreated learn_1 in learningUpserts")
	}
	if _, ok := b.learningRemovals["learn_1"]; ok {
		t.Fatal("expected recreated learn_1 removed from learningRemovals")
	}
	if len(b.activities) != 1 || b.activities[0].Title != "New" {
		t.Fatalf("unexpected batch activities: %+v", b.activities)
	}

	aliasBatch := workspaceBatch{
		reviewUpserts:    map[string]struct{}{},
		reviewRemovals:   map[string]struct{}{},
		learningUpserts:  map[string]struct{}{},
		learningRemovals: map[string]struct{}{},
		tutorialUpserts:  map[string]struct{}{},
		tutorialRemovals: map[string]struct{}{},
	}
	aliasBatch.apply(&eventbus.Event{Seq: 8, Topic: eventbus.TopicProject, Action: "alias.set"})
	if !aliasBatch.projectsDirty || aliasBatch.overflow {
		t.Fatalf("alias.set batch flags = (projectsDirty=%v, overflow=%v), want (true, false)", aliasBatch.projectsDirty, aliasBatch.overflow)
	}
	aliasBatch.apply(&eventbus.Event{Seq: 9, Topic: eventbus.TopicProject, Action: "merged"})
	if !aliasBatch.projectsDirty || !aliasBatch.overflow {
		t.Fatalf("merged batch flags = (projectsDirty=%v, overflow=%v), want (true, true)", aliasBatch.projectsDirty, aliasBatch.overflow)
	}

	jobFilterCases := []struct {
		name    string
		ev      eventbus.Event
		project string
		want    bool
	}{
		{name: "matching project job", ev: eventbus.Event{Topic: eventbus.TopicJob, Project: "krakozhia", AffectsJobs: true}, project: "krakozhia", want: true},
		{name: "other project ignored", ev: eventbus.Event{Topic: eventbus.TopicJob, Project: "other", AffectsJobs: true}, project: "krakozhia", want: false},
		{name: "empty project event wakes all filters", ev: eventbus.Event{Topic: eventbus.TopicJob, AffectsJobs: true}, project: "krakozhia", want: true},
		{name: "project alias wakes filtered watch", ev: eventbus.Event{Topic: eventbus.TopicProject, Action: "alias.set", Project: "target"}, project: "krakozhia", want: true},
		{name: "project merge wakes filtered watch", ev: eventbus.Event{Topic: eventbus.TopicProject, Action: "merged", Project: "target", AffectsJobs: true}, project: "krakozhia", want: true},
		{name: "project alias without job impact skips unfiltered watch", ev: eventbus.Event{Topic: eventbus.TopicProject, Action: "alias.set", Project: "target"}, project: "", want: false},
		{name: "non-job event ignored", ev: eventbus.Event{Topic: eventbus.TopicReview, Project: "krakozhia"}, project: "krakozhia", want: false},
	}
	for _, tc := range jobFilterCases {
		t.Run(tc.name, func(t *testing.T) {
			if got := isRelevantJobEvent(&tc.ev, tc.project); got != tc.want {
				t.Fatalf("isRelevantJobEvent = %v, want %v", got, tc.want)
			}
		})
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
		{Seq: 0, Topic: eventbus.TopicDocument, Action: "spec", Title: "Seeded"},
	}, 10, 2)
	if len(items) != 2 || items[0].GetTitle() != "Included" || items[1].GetTitle() != "Seeded" {
		t.Fatalf("unexpected filtered snapshot activities: %+v", items)
	}

	stream := &fakeWorkspaceStream{ctx: t.Context()}
	state := workspaceStreamState{stream: stream}
	batch := workspaceBatch{
		seq:              11,
		reviewUpserts:    map[string]struct{}{},
		reviewRemovals:   map[string]struct{}{"rev_1": {}},
		learningUpserts:  map[string]struct{}{},
		learningRemovals: map[string]struct{}{},
		tutorialUpserts:  map[string]struct{}{},
		tutorialRemovals: map[string]struct{}{},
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

func TestWorkspaceStreamAndEventDrivenJobs(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{
		Store:     st,
		Inference: &stubInference{},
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

	if _, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project: "doc-only-proj",
		Name:    "architecture",
		DocType: "spec",
		Title:   "Architecture Spec",
		Content: "# Architecture\nDetails here.",
	}); err != nil {
		t.Fatalf("SaveDocument: %v", err)
	}

	if _, err := env.kb.SaveLearning(ctx, &pb.SaveLearningRequest{
		Id:       "cand-rule-1",
		Project:  "doc-only-proj",
		Category: pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
		Title:    "Initial Candidate",
		Content:  "Verify before shipping.",
		Status:   pb.LearningStatus_LEARNING_STATUS_CANDIDATE,
	}); err != nil {
		t.Fatalf("SaveLearning: %v", err)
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
	if snap.GetStats().GetDocuments() != 1 || snap.GetStats().GetCandidateLearnings() != 1 {
		t.Fatalf("unexpected initial snapshot stats: %+v", snap.GetStats())
	}
	if len(snap.GetCandidateLearnings()) != 1 || snap.GetCandidateLearnings()[0].GetId() != "cand-rule-1" {
		t.Fatalf("unexpected initial candidate learnings: %+v", snap.GetCandidateLearnings())
	}
	if !slices.ContainsFunc(snap.GetProjects(), func(p *pb.WorkspaceProjectSummary) bool {
		return p.GetProject() == "doc-only-proj"
	}) {
		t.Fatalf("expected doc-only-proj in initial snapshot projects: %+v", snap.GetProjects())
	}

	jobsStream, err := env.ops.WatchJobs(ctx, &pb.WatchJobsRequest{
		Project:             "doc-only-proj",
		PollIntervalSeconds: 60,
	})
	if err != nil {
		t.Fatalf("WatchJobs: %v", err)
	}
	firstJobs, err := jobsStream.Recv()
	if err != nil {
		t.Fatalf("WatchJobs initial Recv: %v", err)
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
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "review activity appended", func(d *pb.WorkspaceDelta) bool {
		act := d.GetActivityAppended()
		return act != nil && act.GetKind() == pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_REVIEW && act.GetTargetId() == createdRev.GetReviewId()
	})

	if _, err := env.kb.UpdateLearningStatus(ctx, &pb.UpdateLearningStatusRequest{
		Id:     "cand-rule-1",
		Status: pb.LearningStatus_LEARNING_STATUS_ACTIVE,
	}); err != nil {
		t.Fatalf("UpdateLearningStatus: %v", err)
	}
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "learning approved", func(d *pb.WorkspaceDelta) bool {
		l := d.GetLearningUpserted()
		return l != nil && l.GetId() == "cand-rule-1" && l.GetStatus() == pb.LearningStatus_LEARNING_STATUS_ACTIVE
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

	// Prove WatchJobs wakes immediately via EventBus rather than waiting 60s PollIntervalSeconds.
	if _, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project: "doc-only-proj",
		Name:    "second-doc",
		DocType: "plan",
		Title:   "Second Doc",
		Content: "# Plan\nFast job wakeup.",
	}); err != nil {
		t.Fatalf("SaveDocument second: %v", err)
	}
	type jobMsg struct {
		resp *pb.WatchJobsResponse
		err  error
	}
	jobCh := make(chan jobMsg, 1)
	go func() {
		r, recvErr := jobsStream.Recv()
		jobCh <- jobMsg{resp: r, err: recvErr}
	}()
	select {
	case msg := <-jobCh:
		if msg.err != nil {
			t.Fatalf("WatchJobs wakeup Recv: %v", msg.err)
		}
		if len(msg.resp.GetJobs()) <= len(firstJobs.GetJobs()) {
			t.Fatalf("expected pushed jobs > %d, got %d", len(firstJobs.GetJobs()), len(msg.resp.GetJobs()))
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for event-driven WatchJobs push with 60s poll interval")
	}

	if _, err := env.kb.SaveGlobalInstructions(ctx, &pb.SaveGlobalInstructionsRequest{
		ContentMd:   "## Workspace Rules\nKeep live deltas accurate.\n",
		SourceAgent: "human",
	}); err != nil {
		t.Fatalf("SaveGlobalInstructions: %v", err)
	}
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "instructions.saved activity delta", func(d *pb.WorkspaceDelta) bool {
		act := d.GetActivityAppended()
		return act != nil &&
			act.GetKind() == pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_DOCUMENT &&
			act.GetAction() == "instructions.saved" &&
			act.GetTargetId() == "AGENTS.md"
	})

	if _, err := env.kb.SaveNote(ctx, &pb.SaveNoteRequest{
		Id:       "note-ws-live",
		Project:  "doc-only-proj",
		NoteType: "decision",
		Name:     "Live Note Event",
		Content:  "# Live Note Event\nTriggers activity delta.",
	}); err != nil {
		t.Fatalf("SaveNote: %v", err)
	}
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "note saved activity delta", func(d *pb.WorkspaceDelta) bool {
		act := d.GetActivityAppended()
		return act != nil &&
			act.GetKind() == pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_NOTE &&
			act.GetAction() == "saved" &&
			act.GetTargetId() == "note-ws-live" &&
			act.GetTitle() == "Live Note Event"
	})

	syncResp, err := env.kb.SyncNotes(ctx, &pb.SyncNotesRequest{
		Notes: []*pb.SaveNoteRequest{
			{
				Id:       "note-ws-synced",
				Project:  "doc-only-proj",
				NoteType: "decision",
				Name:     "Synced Note Event",
				Content:  "# Synced Note Event",
			},
		},
		DeleteIds: []string{"note-ws-live"},
	})
	if err != nil || syncResp.GetWritten() != 1 || syncResp.GetDeleted() != 1 {
		t.Fatalf("SyncNotes = (%+v, %v)", syncResp, err)
	}
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "note synced activity delta", func(d *pb.WorkspaceDelta) bool {
		act := d.GetActivityAppended()
		return act != nil &&
			act.GetKind() == pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_NOTE &&
			act.GetAction() == "synced" &&
			act.GetTitle() == "1 notes synced"
	})
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "note deleted activity delta", func(d *pb.WorkspaceDelta) bool {
		act := d.GetActivityAppended()
		return act != nil &&
			act.GetKind() == pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_NOTE &&
			act.GetAction() == "deleted" &&
			act.GetTitle() == "1 notes deleted"
	})

	if _, err := env.kb.DeleteDocument(ctx, &pb.DeleteDocumentRequest{Id: "doc-only-proj/second-doc"}); err != nil {
		t.Fatalf("DeleteDocument: %v", err)
	}
	recvWorkspaceDeltaUntil(t, wsStream, 3*time.Second, "document deleted activity delta", func(d *pb.WorkspaceDelta) bool {
		act := d.GetActivityAppended()
		return act != nil &&
			act.GetKind() == pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_DOCUMENT &&
			act.GetAction() == "deleted" &&
			act.GetTargetId() == "doc-only-proj/second-doc"
	})

	if _, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project: "merge-src-proj",
		Name:    "note-to-merge",
		DocType: "plan",
		Title:   "Merge Source",
		Content: "# Merge Source\nContent to move.",
	}); err != nil {
		t.Fatalf("SaveDocument merge-src-proj: %v", err)
	}
	if _, err := env.kb.MergeProject(ctx, &pb.MergeProjectRequest{
		From: "merge-src-proj",
		To:   "merged-proj",
	}); err != nil {
		t.Fatalf("MergeProject: %v", err)
	}

	recvWorkspaceResponseUntil(t, wsStream, 3*time.Second, "MergeProject snapshot resync", func(r *pb.WatchWorkspaceResponse) bool {
		resync := r.GetSnapshot()
		if resync == nil {
			return false
		}
		return slices.ContainsFunc(resync.GetProjects(), func(p *pb.WorkspaceProjectSummary) bool {
			return p.GetProject() == "merged-proj"
		})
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
