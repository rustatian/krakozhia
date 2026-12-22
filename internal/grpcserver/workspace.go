package grpcserver

import (
	"context"
	"errors"
	"maps"
	"slices"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/types/known/timestamppb"

	"github.com/rustatian/krakozhia/internal/eventbus"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	defaultWorkspaceReviewsLimit   = 100
	defaultWorkspaceLearningsLimit = 50
	defaultWorkspaceTutorialsLimit = 50
	defaultWorkspaceJobsLimit      = 50
	defaultWorkspaceActivityLimit  = 30
	maxWorkspaceListLimit          = 200
	workspaceHealthPollInterval    = 30 * time.Second
)

type workspaceServer struct {
	pb.UnimplementedWorkspaceServiceServer
	srv  *server.Server
	done <-chan struct{}
}

type workspaceLimits struct {
	reviews    int
	candidates int
	tutorials  int
	jobs       int
	activity   int
}

func parseWorkspaceLimits(req *pb.WatchWorkspaceRequest) (workspaceLimits, error) {
	checks := []struct {
		name  string
		value int32
	}{
		{name: "reviews_limit", value: req.GetReviewsLimit()},
		{name: "candidate_learnings_limit", value: req.GetCandidateLearningsLimit()},
		{name: "tutorials_limit", value: req.GetTutorialsLimit()},
		{name: "jobs_limit", value: req.GetJobsLimit()},
		{name: "activity_limit", value: req.GetActivityLimit()},
	}
	for _, c := range checks {
		if c.value < 0 {
			return workspaceLimits{}, status.Errorf(codes.InvalidArgument, "%s must be non-negative", c.name)
		}
	}
	clampLimit := func(v int32, defVal, maxVal int) int {
		if v <= 0 {
			return defVal
		}
		return min(int(v), maxVal)
	}
	return workspaceLimits{
		reviews:    clampLimit(req.GetReviewsLimit(), defaultWorkspaceReviewsLimit, maxWorkspaceListLimit),
		candidates: clampLimit(req.GetCandidateLearningsLimit(), defaultWorkspaceLearningsLimit, maxWorkspaceListLimit),
		tutorials:  clampLimit(req.GetTutorialsLimit(), defaultWorkspaceTutorialsLimit, maxWorkspaceListLimit),
		jobs:       clampLimit(req.GetJobsLimit(), defaultWorkspaceJobsLimit, maxWorkspaceListLimit),
		activity:   clampLimit(req.GetActivityLimit(), defaultWorkspaceActivityLimit, eventbus.MaxRecentActivity),
	}, nil
}

type workspaceBatch struct {
	seq              uint64
	overflow         bool
	closed           bool
	reviewUpserts    map[string]struct{}
	reviewRemovals   map[string]struct{}
	learningUpserts  map[string]struct{}
	learningRemovals map[string]struct{}
	tutorialUpserts  map[string]struct{}
	tutorialRemovals map[string]struct{}
	jobsDirty        bool
	projectsDirty    bool
	statsDirty       bool
	healthDirty      bool
	activities       []eventbus.Activity
}

func (b *workspaceBatch) apply(ev *eventbus.Event) {
	if ev == nil {
		return
	}
	b.seq = max(b.seq, ev.Seq)
	switch ev.Topic {
	case eventbus.TopicReview:
		markEntityMutation(ev.TargetID, ev.Deleted, b.reviewUpserts, b.reviewRemovals)
	case eventbus.TopicAudit:
		if ev.TargetID != "" {
			if _, removed := b.reviewRemovals[ev.TargetID]; !removed {
				b.reviewUpserts[ev.TargetID] = struct{}{}
			}
		}
	case eventbus.TopicLearning:
		markEntityMutation(ev.TargetID, ev.Deleted, b.learningUpserts, b.learningRemovals)
	case eventbus.TopicTutorial:
		markEntityMutation(ev.TargetID, ev.Deleted, b.tutorialUpserts, b.tutorialRemovals)
	case eventbus.TopicJob:
		b.jobsDirty = true
		b.statsDirty = true
	case eventbus.TopicProject:
		b.projectsDirty = true
		if ev.Action == "merged" {
			b.overflow = true
		}
	case eventbus.TopicHealth:
		b.healthDirty = true
	case eventbus.TopicGitHub:
		// Propagate AffectsProjects, AffectsStats, AffectsJobs, and Activity below without probing health on CI bursts.
	case eventbus.TopicDocument, eventbus.TopicNote, eventbus.TopicResource, eventbus.TopicBenchmark:
	default:
	}
	if ev.AffectsJobs {
		b.jobsDirty = true
	}
	if ev.AffectsProjects {
		b.projectsDirty = true
	}
	if ev.AffectsStats {
		b.statsDirty = true
	}
	if ev.Activity != nil {
		b.activities = append(b.activities, *ev.Activity)
	}
}

func markEntityMutation(id string, deleted bool, upserts, removals map[string]struct{}) {
	if id == "" {
		return
	}
	if deleted {
		removals[id] = struct{}{}
		delete(upserts, id)
		return
	}
	delete(removals, id)
	upserts[id] = struct{}{}
}

func drainWorkspaceBatch(sub *eventbus.Subscription, first *eventbus.Event) workspaceBatch {
	batch := workspaceBatch{
		reviewUpserts:    map[string]struct{}{},
		reviewRemovals:   map[string]struct{}{},
		learningUpserts:  map[string]struct{}{},
		learningRemovals: map[string]struct{}{},
		tutorialUpserts:  map[string]struct{}{},
		tutorialRemovals: map[string]struct{}{},
	}
	batch.apply(first)
	if sub.TakeOverflow() {
		batch.overflow = true
	}
drainLoop:
	for {
		select {
		case nextEv, ok := <-sub.Events():
			if !ok {
				batch.closed = true
				break drainLoop
			}
			batch.apply(&nextEv)
		default:
			break drainLoop
		}
	}
	if sub.TakeOverflow() {
		batch.overflow = true
	}
	return batch
}

type workspaceStreamState struct {
	srv        *server.Server
	st         *store.Store
	bus        *eventbus.Bus
	stream     grpc.ServerStreamingServer[pb.WatchWorkspaceResponse]
	limits     workspaceLimits
	lastHealth *pb.WorkspaceHealth
	lastJobs   *pb.WorkspaceJobsSnapshot
}

func (w *workspaceStreamState) buildHealth(ctx context.Context) *pb.WorkspaceHealth {
	probeCtx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	meta := probeServerMeta(probeCtx, w.srv)
	var activeAgents, onlineWorkers int
	if rev := w.srv.Reviews(); rev != nil {
		activeAgents = rev.ActiveAgentCount()
	}
	if tut := w.srv.Tutorials(); tut != nil {
		onlineWorkers = tut.OnlineWorkerCount()
	}
	return workspaceHealthToProto(meta, activeAgents, onlineWorkers, time.Now().UTC())
}

func (w *workspaceStreamState) buildJobsSnapshot(ctx context.Context) (*pb.WorkspaceJobsSnapshot, error) {
	jobs, counts, err := fetchJobsSnapshot(ctx, w.st, "", "", w.limits.jobs)
	if err != nil {
		return nil, err
	}
	return &pb.WorkspaceJobsSnapshot{
		Jobs:           enrichmentJobsToProto(jobs),
		CountsByStatus: counts,
		SampledAt:      timestamppb.Now(),
	}, nil
}

func (w *workspaceStreamState) sendFullSnapshot(ctx context.Context) error {
	seq := w.bus.Seq()
	health := w.buildHealth(ctx)

	stats, err := w.st.Stats(ctx)
	if err != nil {
		return toGRPCError(err)
	}
	reviews, err := w.st.ListReviews(ctx, &store.ReviewFilter{Limit: w.limits.reviews})
	if err != nil {
		return toGRPCError(err)
	}
	revSvc := w.srv.Reviews()
	pbReviews := make([]*pb.ReviewSummary, 0, len(reviews))
	for i := range reviews {
		var reviewURL string
		if revSvc != nil {
			reviewURL = revSvc.ReviewURL(reviews[i].ID)
		}
		pbReviews = append(pbReviews, reviewSummaryToProto(reviewURL, &reviews[i]))
	}

	candidates, err := w.st.ListLearnings(ctx, store.LearningFilter{
		Status: store.LearningStatusCandidate,
		Limit:  w.limits.candidates,
	})
	if err != nil {
		return toGRPCError(err)
	}
	pbCandidates := make([]*pb.Learning, 0, len(candidates))
	for i := range candidates {
		pbCandidates = append(pbCandidates, learningToProto(&candidates[i]))
	}

	tutorials, err := w.st.ListTutorials(ctx, &store.TutorialFilter{ActiveOnly: true, Limit: w.limits.tutorials})
	if err != nil {
		return toGRPCError(err)
	}
	tutSvc := w.srv.Tutorials()
	pbTutorials := make([]*pb.TutorialSummary, 0, len(tutorials))
	for i := range tutorials {
		var tutURL string
		if tutSvc != nil {
			tutURL = tutSvc.TutorialURL(tutorials[i].ID)
		}
		pbTutorials = append(pbTutorials, tutorialSummaryToProto(tutURL, &tutorials[i]))
	}

	projects, err := w.st.ListWorkspaceProjects(ctx)
	if err != nil {
		return toGRPCError(err)
	}
	jobsSnap, err := w.buildJobsSnapshot(ctx)
	if err != nil {
		return toGRPCError(err)
	}

	recent := w.bus.RecentActivity(eventbus.MaxRecentActivity)
	pbActivity := recentActivityToProto(recent, seq, w.limits.activity)

	if err := w.stream.Send(&pb.WatchWorkspaceResponse{
		Payload: &pb.WatchWorkspaceResponse_Snapshot{
			Snapshot: &pb.WorkspaceSnapshot{
				Seq:                seq,
				Health:             health,
				Stats:              storeStatsToProto(&stats),
				Reviews:            pbReviews,
				CandidateLearnings: pbCandidates,
				Tutorials:          pbTutorials,
				Projects:           workspaceProjectsToProto(projects),
				Jobs:               jobsSnap,
				RecentActivity:     pbActivity,
			},
		},
	}); err != nil {
		return err
	}
	w.lastHealth = health
	w.lastJobs = jobsSnap
	return nil
}

func recentActivityToProto(recent []eventbus.Activity, maxSeq uint64, limit int) []*pb.WorkspaceActivityItem {
	if limit <= 0 {
		limit = len(recent)
	}
	pbActivity := make([]*pb.WorkspaceActivityItem, 0, min(limit, len(recent)))
	for i := range recent {
		// Keep startup-seeded items (Seq == 0) and items <= snapshot seq; newer items arrive via deltas.
		if recent[i].Seq > maxSeq {
			continue
		}
		pbActivity = append(pbActivity, workspaceActivityToProto(&recent[i]))
		if len(pbActivity) >= limit {
			break
		}
	}
	return pbActivity
}

func (w *workspaceStreamState) sendDelta(delta *pb.WorkspaceDelta) error {
	return w.stream.Send(&pb.WatchWorkspaceResponse{
		Payload: &pb.WatchWorkspaceResponse_Delta{
			Delta: delta,
		},
	})
}

func (w *workspaceStreamState) sendHealthDeltaIfChanged(ctx context.Context, seq uint64) error {
	nextHealth := w.buildHealth(ctx)
	select {
	case <-ctx.Done():
		return nil
	default:
	}
	if workspaceHealthEqual(w.lastHealth, nextHealth) {
		return nil
	}
	w.lastHealth = nextHealth
	return w.sendDelta(&pb.WorkspaceDelta{
		Seq: seq,
		Change: &pb.WorkspaceDelta_HealthUpdated{
			HealthUpdated: nextHealth,
		},
	})
}

func flushEntityDeltas(
	removals, upserts map[string]struct{},
	onRemove func(string) error,
	onUpsert func(string) error,
) error {
	for _, id := range slices.Sorted(maps.Keys(removals)) {
		if err := onRemove(id); err != nil {
			return err
		}
	}
	for _, id := range slices.Sorted(maps.Keys(upserts)) {
		if err := onUpsert(id); err != nil {
			return err
		}
	}
	return nil
}

func (w *workspaceStreamState) flushBatch(ctx context.Context, batch *workspaceBatch) error {
	removeReview := func(id string) error {
		return w.sendDelta(&pb.WorkspaceDelta{
			Seq:    batch.seq,
			Change: &pb.WorkspaceDelta_ReviewRemovedId{ReviewRemovedId: id},
		})
	}
	if err := flushEntityDeltas(batch.reviewRemovals, batch.reviewUpserts, removeReview, func(id string) error {
		rs, err := w.st.GetReviewSummary(ctx, id)
		if errors.Is(err, store.ErrNotFound) {
			return removeReview(id)
		}
		if err != nil {
			return toGRPCError(err)
		}
		var reviewURL string
		if rev := w.srv.Reviews(); rev != nil {
			reviewURL = rev.ReviewURL(rs.ID)
		}
		return w.sendDelta(&pb.WorkspaceDelta{
			Seq: batch.seq,
			Change: &pb.WorkspaceDelta_ReviewUpserted{
				ReviewUpserted: reviewSummaryToProto(reviewURL, &rs),
			},
		})
	}); err != nil {
		return err
	}

	removeLearning := func(id string) error {
		return w.sendDelta(&pb.WorkspaceDelta{
			Seq:    batch.seq,
			Change: &pb.WorkspaceDelta_LearningRemovedId{LearningRemovedId: id},
		})
	}
	if err := flushEntityDeltas(batch.learningRemovals, batch.learningUpserts, removeLearning, func(id string) error {
		l, err := w.st.GetLearning(ctx, id)
		if errors.Is(err, store.ErrNotFound) {
			return removeLearning(id)
		}
		if err != nil {
			return toGRPCError(err)
		}
		return w.sendDelta(&pb.WorkspaceDelta{
			Seq: batch.seq,
			Change: &pb.WorkspaceDelta_LearningUpserted{
				LearningUpserted: learningToProto(&l),
			},
		})
	}); err != nil {
		return err
	}

	removeTutorial := func(id string) error {
		return w.sendDelta(&pb.WorkspaceDelta{
			Seq:    batch.seq,
			Change: &pb.WorkspaceDelta_TutorialRemovedId{TutorialRemovedId: id},
		})
	}
	if err := flushEntityDeltas(batch.tutorialRemovals, batch.tutorialUpserts, removeTutorial, func(id string) error {
		ts, err := w.st.GetTutorialSummary(ctx, id)
		if errors.Is(err, store.ErrNotFound) {
			return removeTutorial(id)
		}
		if err != nil {
			return toGRPCError(err)
		}
		var tutURL string
		if tut := w.srv.Tutorials(); tut != nil {
			tutURL = tut.TutorialURL(ts.ID)
		}
		return w.sendDelta(&pb.WorkspaceDelta{
			Seq: batch.seq,
			Change: &pb.WorkspaceDelta_TutorialUpserted{
				TutorialUpserted: tutorialSummaryToProto(tutURL, &ts),
			},
		})
	}); err != nil {
		return err
	}

	if batch.jobsDirty {
		nextJobs, err := w.buildJobsSnapshot(ctx)
		if err != nil {
			return toGRPCError(err)
		}
		if !workspaceJobsEqual(w.lastJobs, nextJobs) {
			w.lastJobs = nextJobs
			if err := w.sendDelta(&pb.WorkspaceDelta{
				Seq: batch.seq,
				Change: &pb.WorkspaceDelta_JobsUpdated{
					JobsUpdated: nextJobs,
				},
			}); err != nil {
				return err
			}
		}
	}

	if batch.projectsDirty {
		projects, err := w.st.ListWorkspaceProjects(ctx)
		if err != nil {
			return toGRPCError(err)
		}
		if err := w.sendDelta(&pb.WorkspaceDelta{
			Seq: batch.seq,
			Change: &pb.WorkspaceDelta_ProjectsUpdated{
				ProjectsUpdated: &pb.WorkspaceProjectsUpdated{
					Projects: workspaceProjectsToProto(projects),
				},
			},
		}); err != nil {
			return err
		}
	}

	if batch.statsDirty {
		stats, err := w.st.Stats(ctx)
		if err != nil {
			return toGRPCError(err)
		}
		if err := w.sendDelta(&pb.WorkspaceDelta{
			Seq: batch.seq,
			Change: &pb.WorkspaceDelta_StatsUpdated{
				StatsUpdated: storeStatsToProto(&stats),
			},
		}); err != nil {
			return err
		}
	}

	if batch.healthDirty {
		if err := w.sendHealthDeltaIfChanged(ctx, batch.seq); err != nil {
			return err
		}
	}

	for i := range batch.activities {
		act := &batch.activities[i]
		if err := w.sendDelta(&pb.WorkspaceDelta{
			Seq: batch.seq,
			Change: &pb.WorkspaceDelta_ActivityAppended{
				ActivityAppended: workspaceActivityToProto(act),
			},
		}); err != nil {
			return err
		}
	}
	return nil
}

func (s *workspaceServer) WatchWorkspace(
	req *pb.WatchWorkspaceRequest,
	stream grpc.ServerStreamingServer[pb.WatchWorkspaceResponse],
) error {
	limits, err := parseWorkspaceLimits(req)
	if err != nil {
		return err
	}
	if s.srv == nil || s.srv.Store() == nil {
		return status.Error(codes.Unavailable, "store is not configured")
	}

	bus := s.srv.EventBus()
	sub := bus.Subscribe()
	defer sub.Close()

	state := &workspaceStreamState{
		srv:    s.srv,
		st:     s.srv.Store(),
		bus:    bus,
		stream: stream,
		limits: limits,
	}

	ctx := stream.Context()
	if err := state.sendFullSnapshot(ctx); err != nil {
		return err
	}

	healthTicker := time.NewTicker(workspaceHealthPollInterval)
	defer healthTicker.Stop()

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-s.done:
			return nil
		case <-healthTicker.C:
			if err := state.sendHealthDeltaIfChanged(ctx, bus.Seq()); err != nil {
				return err
			}
		case ev, ok := <-sub.Events():
			if !ok {
				return nil
			}
			batch := drainWorkspaceBatch(sub, &ev)
			if batch.closed {
				return nil
			}
			if batch.overflow {
				if err := state.sendFullSnapshot(ctx); err != nil {
					return err
				}
				continue
			}
			if err := state.flushBatch(ctx, &batch); err != nil {
				return err
			}
		}
	}
}
