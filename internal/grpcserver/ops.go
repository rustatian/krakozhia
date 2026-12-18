package grpcserver

import (
	"cmp"
	"context"
	"maps"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/types/known/timestamppb"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	defaultJobsPollInterval = 3 * time.Second
	minJobsPollSeconds      = 1
	maxJobsPollSeconds      = 60
)

type opsServer struct {
	pb.UnimplementedOpsServiceServer
	srv  *server.Server
	done <-chan struct{}
}

func (s *opsServer) GetMeta(ctx context.Context, _ *pb.GetMetaRequest) (*pb.GetMetaResponse, error) {
	probeCtx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	dbStatus, infStatus, _ := s.srv.CheckHealth(probeCtx)

	var protoStats *pb.StoreStats
	if st := s.srv.Store(); st != nil {
		if stats, err := st.Stats(probeCtx); err == nil {
			protoStats = storeStatsToProto(&stats)
		}
	}

	var (
		temporalUIURL   string
		temporalEnabled bool
		branchEnabled   bool
	)
	if rev := s.srv.Reviews(); rev != nil {
		temporalUIURL = rev.TemporalUIURL()
		temporalEnabled = rev.HasAuditWorkflow()
		branchEnabled = rev.HasBranchSyncer()
	}

	return &pb.GetMetaResponse{
		Version:           s.srv.Version(),
		PublicUrl:         s.srv.PublicURL(),
		TemporalUiUrl:     temporalUIURL,
		InferenceEnabled:  s.srv.HasInference(),
		GithubSyncEnabled: s.srv.HasGitHubSync(),
		TemporalEnabled:   temporalEnabled,
		BranchSyncEnabled: branchEnabled,
		DatabaseStatus:    dbStatus,
		InferenceStatus:   infStatus,
		Stats:             protoStats,
	}, nil
}

func (s *opsServer) GetPrompts(_ context.Context, _ *pb.GetPromptsRequest) (*pb.GetPromptsResponse, error) {
	rawTemplates := reviewwf.BasePromptTemplates()
	templates := make([]*pb.PromptTemplate, 0, len(rawTemplates))
	for i := range rawTemplates {
		t := &rawTemplates[i]
		templates = append(templates, &pb.PromptTemplate{
			Id:          t.ID,
			Title:       t.Title,
			Description: t.Description,
			BodyMd:      t.BodyMD,
		})
	}
	rawSkills := reviewwf.BuiltinInjectedSkills()
	skills := make([]*pb.BuiltinInjectedSkill, 0, len(rawSkills))
	for i := range rawSkills {
		sk := &rawSkills[i]
		skills = append(skills, &pb.BuiltinInjectedSkill{
			Name:        sk.Name,
			Description: sk.Description,
			ContentMd:   sk.ContentMD,
		})
	}
	return &pb.GetPromptsResponse{
		Templates: templates,
		Skills:    skills,
	}, nil
}

func (s *opsServer) ListJobs(ctx context.Context, req *pb.ListJobsRequest) (*pb.ListJobsResponse, error) {
	cleanStatus, err := jobStatusFromProto(req.GetStatus())
	if err != nil {
		return nil, toGRPCError(err)
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	jobs, counts, err := fetchJobsSnapshot(ctx, st, req.GetProject(), cleanStatus, int(req.GetLimit()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.ListJobsResponse{
		Jobs:           enrichmentJobsToProto(jobs),
		CountsByStatus: counts,
	}, nil
}

func (s *opsServer) WatchJobs(req *pb.WatchJobsRequest, stream grpc.ServerStreamingServer[pb.WatchJobsResponse]) error {
	cleanStatus, err := jobStatusFromProto(req.GetStatus())
	if err != nil {
		return toGRPCError(err)
	}
	if req.GetPollIntervalSeconds() < 0 {
		return status.Error(codes.InvalidArgument, "poll_interval_seconds must be non-negative")
	}
	st := s.srv.Store()
	if st == nil {
		return status.Error(codes.Unavailable, "store is not configured")
	}
	interval := defaultJobsPollInterval
	if secs := int(req.GetPollIntervalSeconds()); secs > 0 {
		secs = min(max(secs, minJobsPollSeconds), maxJobsPollSeconds)
		interval = time.Duration(secs) * time.Second
	}

	ctx := stream.Context()
	prev, err := buildJobsWatchEvent(ctx, st, req.GetProject(), cleanStatus, int(req.GetLimit()))
	if err != nil {
		return toGRPCError(err)
	}
	if err := stream.Send(prev); err != nil {
		return err
	}

	ticker := time.NewTicker(interval)
	defer ticker.Stop()

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-s.done:
			return nil
		case <-ticker.C:
			next, err := buildJobsWatchEvent(ctx, st, req.GetProject(), cleanStatus, int(req.GetLimit()))
			if err != nil {
				return toGRPCError(err)
			}
			if jobsWatchEqual(prev, next) {
				continue
			}
			if err := stream.Send(next); err != nil {
				return err
			}
			prev = next
		}
	}
}

func fetchJobsSnapshot(
	ctx context.Context,
	st *store.Store,
	project, statusFilter string,
	limit int,
) ([]store.EnrichmentJob, map[string]int64, error) {
	jobs, err := st.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{
		Project: project,
		Status:  statusFilter,
		Limit:   limit,
	})
	if err != nil {
		return nil, nil, err
	}
	counts, err := st.JobStats(ctx, project)
	if err != nil {
		return nil, nil, err
	}
	return jobs, counts, nil
}

func buildJobsWatchEvent(
	ctx context.Context,
	st *store.Store,
	project, statusFilter string,
	limit int,
) (*pb.WatchJobsResponse, error) {
	jobs, counts, err := fetchJobsSnapshot(ctx, st, project, statusFilter, limit)
	if err != nil {
		return nil, err
	}
	return &pb.WatchJobsResponse{
		Jobs:           enrichmentJobsToProto(jobs),
		CountsByStatus: counts,
		SampledAt:      timestamppb.Now(),
	}, nil
}

func jobsWatchEqual(a, b *pb.WatchJobsResponse) bool {
	if a == nil || b == nil {
		return a == b
	}
	if !maps.Equal(a.GetCountsByStatus(), b.GetCountsByStatus()) {
		return false
	}
	aj, bj := a.GetJobs(), b.GetJobs()
	if len(aj) != len(bj) {
		return false
	}
	for i := range aj {
		if cmp.Or(
			cmp.Compare(aj[i].GetId(), bj[i].GetId()),
			cmp.Compare(aj[i].GetStatus(), bj[i].GetStatus()),
			cmp.Compare(aj[i].GetAttempts(), bj[i].GetAttempts()),
		) != 0 ||
			aj[i].GetLastError() != bj[i].GetLastError() ||
			aj[i].GetLeaseOwner() != bj[i].GetLeaseOwner() ||
			!aj[i].GetUpdatedAt().AsTime().Equal(bj[i].GetUpdatedAt().AsTime()) {
			return false
		}
	}
	return true
}
