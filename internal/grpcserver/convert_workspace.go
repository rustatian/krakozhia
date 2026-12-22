package grpcserver

import (
	"maps"
	"time"

	"google.golang.org/protobuf/proto"

	"github.com/rustatian/krakozhia/internal/eventbus"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func workspaceHealthToProto(
	meta *pb.GetMetaResponse,
	activeReviewAgents int,
	onlineTutorialWorkers int,
	sampledAt time.Time,
) *pb.WorkspaceHealth {
	return &pb.WorkspaceHealth{
		Version:               meta.GetVersion(),
		PublicUrl:             meta.GetPublicUrl(),
		TemporalUiUrl:         meta.GetTemporalUiUrl(),
		InferenceEnabled:      meta.GetInferenceEnabled(),
		GithubSyncEnabled:     meta.GetGithubSyncEnabled(),
		TemporalEnabled:       meta.GetTemporalEnabled(),
		DatabaseStatus:        meta.GetDatabaseStatus(),
		InferenceStatus:       meta.GetInferenceStatus(),
		ActiveReviewAgents:    clampInt32(activeReviewAgents),
		OnlineTutorialWorkers: clampInt32(onlineTutorialWorkers),
		SampledAt:             toTimestamp(sampledAt),
		GithubWebhookEnabled:  meta.GetGithubWebhookEnabled(),
		LastGithubWebhookAt:   meta.GetLastGithubWebhookAt(),
	}
}

func workspaceHealthEqual(a, b *pb.WorkspaceHealth) bool {
	if a == nil || b == nil {
		return a == b
	}
	return a.GetVersion() == b.GetVersion() &&
		a.GetPublicUrl() == b.GetPublicUrl() &&
		a.GetTemporalUiUrl() == b.GetTemporalUiUrl() &&
		a.GetInferenceEnabled() == b.GetInferenceEnabled() &&
		a.GetGithubSyncEnabled() == b.GetGithubSyncEnabled() &&
		a.GetTemporalEnabled() == b.GetTemporalEnabled() &&
		a.GetDatabaseStatus() == b.GetDatabaseStatus() &&
		a.GetInferenceStatus() == b.GetInferenceStatus() &&
		a.GetActiveReviewAgents() == b.GetActiveReviewAgents() &&
		a.GetOnlineTutorialWorkers() == b.GetOnlineTutorialWorkers() &&
		a.GetGithubWebhookEnabled() == b.GetGithubWebhookEnabled() &&
		proto.Equal(a.GetLastGithubWebhookAt(), b.GetLastGithubWebhookAt())
}

func workspaceProjectSummaryToProto(p *store.WorkspaceProjectSummary) *pb.WorkspaceProjectSummary {
	if p == nil {
		return nil
	}
	return &pb.WorkspaceProjectSummary{
		Project:            p.Project,
		Documents:          p.Documents,
		Notes:              p.Notes,
		ActiveLearnings:    p.ActiveLearnings,
		CandidateLearnings: p.CandidateLearnings,
		OpenReviews:        p.OpenReviews,
		ActiveTutorials:    p.ActiveTutorials,
		ActiveJobs:         p.ActiveJobs,
		FailedJobs:         p.FailedJobs,
		Benchmarks:         p.Benchmarks,
		LastUpdatedAt:      toTimestamp(p.LastUpdatedAt),
		OpenPrs:            p.OpenPRs,
		OpenIssues:         p.OpenIssues,
	}
}

func workspaceProjectsToProto(projects []store.WorkspaceProjectSummary) []*pb.WorkspaceProjectSummary {
	out := make([]*pb.WorkspaceProjectSummary, 0, len(projects))
	for i := range projects {
		out = append(out, workspaceProjectSummaryToProto(&projects[i]))
	}
	return out
}

func workspaceActivityKindToProto(topic eventbus.Topic) pb.WorkspaceActivityKind {
	switch topic {
	case eventbus.TopicReview:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_REVIEW
	case eventbus.TopicAudit:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_AUDIT
	case eventbus.TopicLearning:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_LEARNING
	case eventbus.TopicTutorial:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_TUTORIAL
	case eventbus.TopicDocument:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_DOCUMENT
	case eventbus.TopicNote:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_NOTE
	case eventbus.TopicResource:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_RESOURCE
	case eventbus.TopicBenchmark:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_BENCHMARK
	case eventbus.TopicJob:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_JOB
	case eventbus.TopicProject:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_PROJECT
	case eventbus.TopicGitHub:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_GITHUB
	default:
		return pb.WorkspaceActivityKind_WORKSPACE_ACTIVITY_KIND_UNSPECIFIED
	}
}

func workspaceActivityToProto(a *eventbus.Activity) *pb.WorkspaceActivityItem {
	if a == nil {
		return nil
	}
	return &pb.WorkspaceActivityItem{
		Seq:        a.Seq,
		Kind:       workspaceActivityKindToProto(a.Topic),
		Action:     a.Action,
		Project:    a.Project,
		TargetId:   a.TargetID,
		Title:      a.Title,
		Detail:     a.Detail,
		OccurredAt: toTimestamp(a.OccurredAt),
	}
}

func jobSlicesEqual(aj, bj []*pb.EnrichmentJob, ac, bc map[string]int64) bool {
	if !maps.Equal(ac, bc) {
		return false
	}
	if len(aj) != len(bj) {
		return false
	}
	for i := range aj {
		if !proto.Equal(aj[i], bj[i]) {
			return false
		}
	}
	return true
}

func workspaceJobsEqual(a, b *pb.WorkspaceJobsSnapshot) bool {
	if a == nil || b == nil {
		return a == b
	}
	return jobSlicesEqual(a.GetJobs(), b.GetJobs(), a.GetCountsByStatus(), b.GetCountsByStatus())
}
