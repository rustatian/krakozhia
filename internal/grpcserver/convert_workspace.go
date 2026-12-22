package grpcserver

import (
	"time"

	"github.com/rustatian/krakozhia/internal/eventbus"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func workspaceHealthToProto(
	meta *pb.GetMetaResponse,
	activeReviewAgents int,
	sampledAt time.Time,
) *pb.WorkspaceHealth {
	return &pb.WorkspaceHealth{
		Version:            meta.GetVersion(),
		PublicUrl:          meta.GetPublicUrl(),
		TemporalUiUrl:      meta.GetTemporalUiUrl(),
		TemporalEnabled:    meta.GetTemporalEnabled(),
		DatabaseStatus:     meta.GetDatabaseStatus(),
		ActiveReviewAgents: clampInt32(activeReviewAgents),
		SampledAt:          toTimestamp(sampledAt),
	}
}

func workspaceHealthEqual(a, b *pb.WorkspaceHealth) bool {
	if a == nil || b == nil {
		return a == b
	}
	return a.GetVersion() == b.GetVersion() &&
		a.GetPublicUrl() == b.GetPublicUrl() &&
		a.GetTemporalUiUrl() == b.GetTemporalUiUrl() &&
		a.GetTemporalEnabled() == b.GetTemporalEnabled() &&
		a.GetDatabaseStatus() == b.GetDatabaseStatus() &&
		a.GetActiveReviewAgents() == b.GetActiveReviewAgents()
}

func workspaceProjectSummaryToProto(p *store.WorkspaceProjectSummary) *pb.WorkspaceProjectSummary {
	if p == nil {
		return nil
	}
	return &pb.WorkspaceProjectSummary{
		Project:       p.Project,
		OpenReviews:   p.OpenReviews,
		LastUpdatedAt: toTimestamp(p.LastUpdatedAt),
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
