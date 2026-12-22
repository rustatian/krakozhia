package grpcserver

import (
	"context"
	"strings"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/types/known/timestamppb"

	"github.com/rustatian/krakozhia/internal/enrich"
	"github.com/rustatian/krakozhia/internal/eventbus"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/tutorialworker"
)

const (
	defaultJobsSafetyInterval = 30 * time.Second
	maxJobsPollSeconds        = 60
)

type opsServer struct {
	pb.UnimplementedOpsServiceServer
	srv  *server.Server
	done <-chan struct{}
}

func probeServerMeta(ctx context.Context, srv *server.Server) *pb.GetMetaResponse {
	dbStatus, infStatus, _ := srv.CheckHealth(ctx)

	var (
		temporalUIURL   string
		temporalEnabled bool
		lastWebhookAt   *time.Time
	)
	if rev := srv.Reviews(); rev != nil {
		temporalUIURL = rev.TemporalUIURL()
		temporalEnabled = rev.HasAuditWorkflow()
	}
	if dbStatus == "ok" {
		if ts, err := srv.LastGitHubWebhookAt(ctx); err == nil {
			lastWebhookAt = ts
		}
	}

	return &pb.GetMetaResponse{
		Version:              srv.Version(),
		PublicUrl:            srv.PublicURL(),
		TemporalUiUrl:        temporalUIURL,
		InferenceEnabled:     srv.HasInference(),
		GithubSyncEnabled:    srv.HasGitHubSync(),
		TemporalEnabled:      temporalEnabled,
		DatabaseStatus:       dbStatus,
		InferenceStatus:      infStatus,
		GithubWebhookEnabled: srv.GitHubWebhookEnabled(),
		LastGithubWebhookAt:  toTimestampPtr(lastWebhookAt),
	}
}

func (s *opsServer) GetMeta(ctx context.Context, _ *pb.GetMetaRequest) (*pb.GetMetaResponse, error) {
	probeCtx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	meta := probeServerMeta(probeCtx, s.srv)
	if st := s.srv.Store(); st != nil && meta.GetDatabaseStatus() == "ok" {
		if stats, err := st.Stats(probeCtx); err == nil {
			meta.Stats = storeStatsToProto(&stats)
		}
	}
	return meta, nil
}

func (s *opsServer) GetPrompts(ctx context.Context, _ *pb.GetPromptsRequest) (*pb.GetPromptsResponse, error) {
	rawTemplates := reviewwf.BasePromptTemplates()
	tutorialSpecs := tutorialworker.PromptSpecs()
	enrichSpecs := enrich.PromptSpecs()
	mergeSpec := server.LearningMergePromptSpec()

	templates := make([]*pb.PromptTemplate, 0, len(rawTemplates)+len(tutorialSpecs)+len(enrichSpecs)+1)
	for i := range rawTemplates {
		t := &rawTemplates[i]
		templates = append(templates, &pb.PromptTemplate{
			Id:          t.ID,
			Title:       t.Title,
			Description: t.Description,
			BodyMd:      t.BodyMD,
			Category:    t.Category,
		})
	}
	for i := range tutorialSpecs {
		t := &tutorialSpecs[i]
		templates = append(templates, &pb.PromptTemplate{
			Id:          t.ID,
			Title:       t.Title,
			Description: t.Description,
			BodyMd:      t.BodyMD,
			Category:    "tutorial",
		})
	}
	for i := range enrichSpecs {
		t := &enrichSpecs[i]
		templates = append(templates, &pb.PromptTemplate{
			Id:          t.ID,
			Title:       t.Title,
			Description: t.Description,
			BodyMd:      t.BodyMD,
			Category:    "enrichment",
		})
	}
	templates = append(templates, &pb.PromptTemplate{
		Id:          mergeSpec.ID,
		Title:       mergeSpec.Title,
		Description: mergeSpec.Description,
		BodyMd:      mergeSpec.BodyMD,
		Category:    "merge",
	})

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

	var reviewSkills []*pb.ReviewSkillSummary
	if st := s.srv.Store(); st != nil {
		rows, err := st.ListReviewSkills(ctx, store.ReviewSkillFilter{IncludeDisabled: true})
		if err != nil {
			return nil, toGRPCError(err)
		}
		reviewSkills = make([]*pb.ReviewSkillSummary, 0, len(rows))
		for i := range rows {
			sk := &rows[i]
			reviewSkills = append(reviewSkills, &pb.ReviewSkillSummary{
				Name:         sk.Name,
				Description:  sk.Description,
				Project:      sk.Project,
				Languages:    sk.Languages,
				PathPatterns: sk.PathPatterns,
				Lenses:       sk.Lenses,
				Enabled:      sk.Enabled,
				HasOverlay:   strings.TrimSpace(sk.OverlayMD) != "",
				FileCount:    clampInt32(sk.FileCount),
				TotalBytes:   sk.TotalBytes,
			})
		}
	}

	return &pb.GetPromptsResponse{
		Templates:    templates,
		Skills:       skills,
		ReviewSkills: reviewSkills,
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

func isRelevantJobEvent(ev *eventbus.Event, filterProject string) bool {
	if ev == nil {
		return false
	}
	if ev.Topic == eventbus.TopicProject {
		return filterProject != "" || ev.AffectsJobs
	}
	if !ev.AffectsJobs && ev.Topic != eventbus.TopicJob {
		return false
	}
	return filterProject == "" || ev.Project == "" || ev.Project == filterProject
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
	safetyInterval := defaultJobsSafetyInterval
	if secs := int(req.GetPollIntervalSeconds()); secs > 0 {
		secs = min(secs, maxJobsPollSeconds)
		safetyInterval = time.Duration(secs) * time.Second
	}

	ctx := stream.Context()
	rawProject := strings.TrimSpace(req.GetProject())
	limit := int(req.GetLimit())

	// Subscribe before resolving aliases so concurrent alias changes cannot slip between lookup and stream attach.
	sub := s.srv.EventBus().Subscribe()
	defer sub.Close()

	filterProject := rawProject
	refreshFilter := func() error {
		if rawProject == "" {
			return nil
		}
		resolved, rErr := st.ResolveProjectAlias(ctx, rawProject)
		if rErr != nil {
			return rErr
		}
		filterProject = resolved
		return nil
	}
	if err := refreshFilter(); err != nil {
		return toGRPCError(err)
	}

	prev, err := buildJobsWatchEvent(ctx, st, rawProject, cleanStatus, limit)
	if err != nil {
		return toGRPCError(err)
	}
	if err := stream.Send(prev); err != nil {
		return err
	}

	ticker := time.NewTicker(safetyInterval)
	defer ticker.Stop()

	sendIfChanged := func() error {
		next, err := buildJobsWatchEvent(ctx, st, rawProject, cleanStatus, limit)
		if err != nil {
			return toGRPCError(err)
		}
		if jobsWatchEqual(prev, next) {
			return nil
		}
		if err := stream.Send(next); err != nil {
			return err
		}
		prev = next
		return nil
	}

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-s.done:
			return nil
		case <-ticker.C:
			if err := refreshFilter(); err != nil {
				return toGRPCError(err)
			}
			if err := sendIfChanged(); err != nil {
				return err
			}
		case ev, ok := <-sub.Events():
			if !ok {
				return nil
			}
			overflow := sub.TakeOverflow()
			relevant := overflow || isRelevantJobEvent(&ev, filterProject)
			projectChanged := overflow || ev.Topic == eventbus.TopicProject
			closed := false
		drainLoop:
			for {
				select {
				case nextEv, ok := <-sub.Events():
					if !ok {
						closed = true
						break drainLoop
					}
					if nextEv.Topic == eventbus.TopicProject {
						projectChanged = true
					}
					if isRelevantJobEvent(&nextEv, filterProject) {
						relevant = true
					}
				default:
					break drainLoop
				}
			}
			if sub.TakeOverflow() {
				relevant = true
				projectChanged = true
			}
			if closed {
				return nil
			}
			if projectChanged {
				if err := refreshFilter(); err != nil {
					return toGRPCError(err)
				}
			}
			if !relevant {
				continue
			}
			if err := sendIfChanged(); err != nil {
				return err
			}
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
	return jobSlicesEqual(a.GetJobs(), b.GetJobs(), a.GetCountsByStatus(), b.GetCountsByStatus())
}
