package grpcserver

import (
	"fmt"
	"math"
	"time"

	"google.golang.org/protobuf/types/known/timestamppb"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func clampInt32(v int) int32 {
	if v > math.MaxInt32 {
		return math.MaxInt32
	}
	if v < math.MinInt32 {
		return math.MinInt32
	}
	return int32(v)
}

func toTimestamp(t time.Time) *timestamppb.Timestamp {
	if t.IsZero() {
		return nil
	}
	return timestamppb.New(t)
}

func toTimestampPtr(t *time.Time) *timestamppb.Timestamp {
	if t == nil || t.IsZero() {
		return nil
	}
	return timestamppb.New(*t)
}

func fromTimestampPtr(ts *timestamppb.Timestamp) *time.Time {
	if ts == nil {
		return nil
	}
	return new(ts.AsTime())
}

func jobStatusToProto(raw string) pb.JobStatus {
	switch raw {
	case "pending":
		return pb.JobStatus_JOB_STATUS_PENDING
	case "running":
		return pb.JobStatus_JOB_STATUS_RUNNING
	case "done":
		return pb.JobStatus_JOB_STATUS_DONE
	case "failed":
		return pb.JobStatus_JOB_STATUS_FAILED
	default:
		return pb.JobStatus_JOB_STATUS_UNSPECIFIED
	}
}

func jobStatusFromProto(st pb.JobStatus) (string, error) {
	switch st {
	case pb.JobStatus_JOB_STATUS_UNSPECIFIED:
		return "", nil
	case pb.JobStatus_JOB_STATUS_PENDING:
		return "pending", nil
	case pb.JobStatus_JOB_STATUS_RUNNING:
		return "running", nil
	case pb.JobStatus_JOB_STATUS_DONE:
		return "done", nil
	case pb.JobStatus_JOB_STATUS_FAILED:
		return "failed", nil
	default:
		return "", fmt.Errorf("%w: invalid job status %d", store.ErrInvalidInput, st)
	}
}

func enrichmentJobToProto(j *store.EnrichmentJob) *pb.EnrichmentJob {
	if j == nil {
		return nil
	}
	return &pb.EnrichmentJob{
		Id:             j.ID,
		JobType:        j.JobType,
		TargetKind:     j.TargetKind,
		TargetId:       j.TargetID,
		Project:        j.Project,
		Status:         jobStatusToProto(j.Status),
		Attempts:       clampInt32(j.Attempts),
		LastError:      j.LastError,
		LeaseOwner:     j.LeaseOwner,
		LeaseExpiresAt: toTimestampPtr(j.LeaseExpiresAt),
		CreatedAt:      toTimestamp(j.CreatedAt),
		RunAfter:       toTimestamp(j.RunAfter),
		UpdatedAt:      toTimestamp(j.UpdatedAt),
	}
}

func enrichmentJobsToProto(jobs []store.EnrichmentJob) []*pb.EnrichmentJob {
	out := make([]*pb.EnrichmentJob, 0, len(jobs))
	for i := range jobs {
		out = append(out, enrichmentJobToProto(&jobs[i]))
	}
	return out
}

func storeStatsToProto(st *store.StoreStats) *pb.StoreStats {
	if st == nil {
		return nil
	}
	return &pb.StoreStats{
		Documents:          st.Documents,
		Chunks:             st.Chunks,
		Notes:              st.Notes,
		Benchmarks:         st.Benchmarks,
		GithubRepos:        st.GitHubRepos,
		GithubItems:        st.GitHubItems,
		OpenGithubPrs:      st.OpenGitHubPRs,
		Learnings:          st.Learnings,
		CandidateLearnings: st.CandidateLearnings,
		Resources:          st.Resources,
		Reviews:            st.Reviews,
		JobsByStatus:       st.JobsByStatus,
	}
}

func codeReferencesToProto(refs []store.ReviewCodeReference) []*pb.CodeReference {
	out := make([]*pb.CodeReference, 0, len(refs))
	for i := range refs {
		r := &refs[i]
		out = append(out, &pb.CodeReference{
			FilePath:  r.FilePath,
			Symbol:    r.Symbol,
			StartLine: clampInt32(r.StartLine),
			EndLine:   clampInt32(r.EndLine),
			Snippet:   r.Snippet,
		})
	}
	return out
}

func codeReferencesFromProto(refs []*pb.CodeReference) []store.ReviewCodeReference {
	if len(refs) == 0 {
		return nil
	}
	out := make([]store.ReviewCodeReference, 0, len(refs))
	for _, r := range refs {
		if r == nil {
			continue
		}
		out = append(out, store.ReviewCodeReference{
			FilePath:  r.GetFilePath(),
			Symbol:    r.GetSymbol(),
			StartLine: int(r.GetStartLine()),
			EndLine:   int(r.GetEndLine()),
			Snippet:   r.GetSnippet(),
		})
	}
	return out
}

func reviewDiagramToProto(d *store.ReviewDiagram) *pb.ReviewDiagram {
	if d == nil {
		return nil
	}
	groups := make([]*pb.ReviewDiagramGroup, 0, len(d.Groups))
	for _, g := range d.Groups {
		groups = append(groups, &pb.ReviewDiagramGroup{
			Id:    g.ID,
			Title: g.Title,
			Tone:  g.Tone,
		})
	}
	nodes := make([]*pb.ReviewDiagramNode, 0, len(d.Nodes))
	for i := range d.Nodes {
		n := &d.Nodes[i]
		nodes = append(nodes, &pb.ReviewDiagramNode{
			Id:         n.ID,
			Group:      n.Group,
			Label:      n.Label,
			Detail:     n.Detail,
			Role:       n.Role,
			References: codeReferencesToProto(n.References),
		})
	}
	edges := make([]*pb.ReviewDiagramEdge, 0, len(d.Edges))
	for _, e := range d.Edges {
		edges = append(edges, &pb.ReviewDiagramEdge{
			From:  e.From,
			To:    e.To,
			Label: e.Label,
			Style: e.Style,
		})
	}
	return &pb.ReviewDiagram{
		Title:     d.Title,
		Subtitle:  d.Subtitle,
		Direction: d.Direction,
		Groups:    groups,
		Nodes:     nodes,
		Edges:     edges,
	}
}

func commentAuthorToProto(raw string) pb.CommentAuthor {
	switch raw {
	case store.CommentAuthorHuman:
		return pb.CommentAuthor_COMMENT_AUTHOR_HUMAN
	case store.CommentAuthorAgent:
		return pb.CommentAuthor_COMMENT_AUTHOR_AGENT
	default:
		return pb.CommentAuthor_COMMENT_AUTHOR_UNSPECIFIED
	}
}

func commentStatusToProto(raw string) pb.CommentStatus {
	switch raw {
	case store.CommentStatusOpen:
		return pb.CommentStatus_COMMENT_STATUS_OPEN
	case store.CommentStatusAddressed:
		return pb.CommentStatus_COMMENT_STATUS_ADDRESSED
	case store.CommentStatusResolved:
		return pb.CommentStatus_COMMENT_STATUS_RESOLVED
	default:
		return pb.CommentStatus_COMMENT_STATUS_UNSPECIFIED
	}
}

func commentStatusFromProto(st pb.CommentStatus) (string, error) {
	switch st {
	case pb.CommentStatus_COMMENT_STATUS_UNSPECIFIED:
		return "", nil
	case pb.CommentStatus_COMMENT_STATUS_OPEN:
		return store.CommentStatusOpen, nil
	case pb.CommentStatus_COMMENT_STATUS_ADDRESSED:
		return store.CommentStatusAddressed, nil
	case pb.CommentStatus_COMMENT_STATUS_RESOLVED:
		return store.CommentStatusResolved, nil
	default:
		return "", fmt.Errorf("%w: invalid comment status %d", store.ErrInvalidInput, st)
	}
}

func commentSideToProto(raw string) pb.CommentSide {
	switch raw {
	case store.SideAfter:
		return pb.CommentSide_COMMENT_SIDE_AFTER
	case store.SideBefore:
		return pb.CommentSide_COMMENT_SIDE_BEFORE
	case store.SideGeneral:
		return pb.CommentSide_COMMENT_SIDE_GENERAL
	case store.SideFile:
		return pb.CommentSide_COMMENT_SIDE_FILE
	default:
		return pb.CommentSide_COMMENT_SIDE_UNSPECIFIED
	}
}

func commentSideFromProto(side pb.CommentSide) (string, error) {
	switch side {
	case pb.CommentSide_COMMENT_SIDE_UNSPECIFIED:
		return "", nil
	case pb.CommentSide_COMMENT_SIDE_AFTER:
		return store.SideAfter, nil
	case pb.CommentSide_COMMENT_SIDE_BEFORE:
		return store.SideBefore, nil
	case pb.CommentSide_COMMENT_SIDE_GENERAL:
		return store.SideGeneral, nil
	case pb.CommentSide_COMMENT_SIDE_FILE:
		return store.SideFile, nil
	default:
		return "", fmt.Errorf("%w: invalid comment side %d", store.ErrInvalidInput, side)
	}
}

func fileChangeTypeToProto(raw string) pb.FileChangeType {
	switch raw {
	case store.FileChangeAdded:
		return pb.FileChangeType_FILE_CHANGE_TYPE_ADDED
	case store.FileChangeModified:
		return pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED
	case store.FileChangeDeleted:
		return pb.FileChangeType_FILE_CHANGE_TYPE_DELETED
	case store.FileChangeRenamed:
		return pb.FileChangeType_FILE_CHANGE_TYPE_RENAMED
	case store.FileChangeContext:
		return pb.FileChangeType_FILE_CHANGE_TYPE_CONTEXT
	default:
		return pb.FileChangeType_FILE_CHANGE_TYPE_UNSPECIFIED
	}
}

func fileChangeTypeFromProto(ct pb.FileChangeType) (string, error) {
	switch ct {
	case pb.FileChangeType_FILE_CHANGE_TYPE_UNSPECIFIED:
		return "", nil
	case pb.FileChangeType_FILE_CHANGE_TYPE_ADDED:
		return store.FileChangeAdded, nil
	case pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED:
		return store.FileChangeModified, nil
	case pb.FileChangeType_FILE_CHANGE_TYPE_DELETED:
		return store.FileChangeDeleted, nil
	case pb.FileChangeType_FILE_CHANGE_TYPE_RENAMED:
		return store.FileChangeRenamed, nil
	case pb.FileChangeType_FILE_CHANGE_TYPE_CONTEXT:
		return store.FileChangeContext, nil
	default:
		return "", fmt.Errorf("%w: invalid file change_type %d", store.ErrInvalidInput, ct)
	}
}
