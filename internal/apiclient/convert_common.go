package apiclient

import (
	"fmt"
	"math"
	"strings"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/protobuf/types/known/timestamppb"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func clampInt32(v int) int32 {
	return int32(min(max(v, math.MinInt32), math.MaxInt32))
}

func toTimestampPtr(t *time.Time) *timestamppb.Timestamp {
	if t == nil || t.IsZero() {
		return nil
	}
	return timestamppb.New(*t)
}

func fromTimestamp(ts *timestamppb.Timestamp) time.Time {
	if ts == nil {
		return time.Time{}
	}
	return ts.AsTime()
}

func fromTimestampPtr(ts *timestamppb.Timestamp) *time.Time {
	if ts == nil {
		return nil
	}
	return new(ts.AsTime())
}

func codeReferencesToProto(refs []store.ReviewCodeReference) []*pb.CodeReference {
	if len(refs) == 0 {
		return nil
	}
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

func reviewDiagramFromProto(d *pb.ReviewDiagram) *store.ReviewDiagram {
	if d == nil {
		return nil
	}
	groups := make([]store.ReviewDiagramGroup, 0, len(d.GetGroups()))
	for _, g := range d.GetGroups() {
		if g == nil {
			continue
		}
		groups = append(groups, store.ReviewDiagramGroup{
			ID:    g.GetId(),
			Title: g.GetTitle(),
			Tone:  g.GetTone(),
		})
	}
	nodes := make([]store.ReviewDiagramNode, 0, len(d.GetNodes()))
	for _, n := range d.GetNodes() {
		if n == nil {
			continue
		}
		nodes = append(nodes, store.ReviewDiagramNode{
			ID:         n.GetId(),
			Group:      n.GetGroup(),
			Label:      n.GetLabel(),
			Detail:     n.GetDetail(),
			Role:       n.GetRole(),
			References: codeReferencesFromProto(n.GetReferences()),
		})
	}
	edges := make([]store.ReviewDiagramEdge, 0, len(d.GetEdges()))
	for _, e := range d.GetEdges() {
		if e == nil {
			continue
		}
		edges = append(edges, store.ReviewDiagramEdge{
			From:  e.GetFrom(),
			To:    e.GetTo(),
			Label: e.GetLabel(),
			Style: e.GetStyle(),
		})
	}
	return &store.ReviewDiagram{
		Title:     d.GetTitle(),
		Subtitle:  d.GetSubtitle(),
		Direction: d.GetDirection(),
		Groups:    groups,
		Nodes:     nodes,
		Edges:     edges,
	}
}

func commentAuthorFromProto(a pb.CommentAuthor) string {
	switch a {
	case pb.CommentAuthor_COMMENT_AUTHOR_HUMAN:
		return store.CommentAuthorHuman
	case pb.CommentAuthor_COMMENT_AUTHOR_AGENT:
		return store.CommentAuthorAgent
	default:
		return ""
	}
}

func commentStatusFromProto(st pb.CommentStatus) string {
	switch st {
	case pb.CommentStatus_COMMENT_STATUS_OPEN:
		return store.CommentStatusOpen
	case pb.CommentStatus_COMMENT_STATUS_ADDRESSED:
		return store.CommentStatusAddressed
	case pb.CommentStatus_COMMENT_STATUS_RESOLVED:
		return store.CommentStatusResolved
	default:
		return ""
	}
}

func commentSideFromProto(s pb.CommentSide) string {
	switch s {
	case pb.CommentSide_COMMENT_SIDE_AFTER:
		return store.SideAfter
	case pb.CommentSide_COMMENT_SIDE_BEFORE:
		return store.SideBefore
	case pb.CommentSide_COMMENT_SIDE_GENERAL:
		return store.SideGeneral
	case pb.CommentSide_COMMENT_SIDE_FILE:
		return store.SideFile
	default:
		return ""
	}
}

func commentSideToProto(raw string) (pb.CommentSide, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.CommentSide_COMMENT_SIDE_UNSPECIFIED, nil
	case store.SideAfter:
		return pb.CommentSide_COMMENT_SIDE_AFTER, nil
	case store.SideBefore:
		return pb.CommentSide_COMMENT_SIDE_BEFORE, nil
	case store.SideGeneral:
		return pb.CommentSide_COMMENT_SIDE_GENERAL, nil
	case store.SideFile:
		return pb.CommentSide_COMMENT_SIDE_FILE, nil
	default:
		return pb.CommentSide_COMMENT_SIDE_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid comment side %q", raw),
		}
	}
}

func fileChangeTypeFromProto(ct pb.FileChangeType) string {
	switch ct {
	case pb.FileChangeType_FILE_CHANGE_TYPE_ADDED:
		return store.FileChangeAdded
	case pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED:
		return store.FileChangeModified
	case pb.FileChangeType_FILE_CHANGE_TYPE_DELETED:
		return store.FileChangeDeleted
	case pb.FileChangeType_FILE_CHANGE_TYPE_RENAMED:
		return store.FileChangeRenamed
	case pb.FileChangeType_FILE_CHANGE_TYPE_CONTEXT:
		return store.FileChangeContext
	default:
		return ""
	}
}

func fileChangeTypeToProto(raw string) (pb.FileChangeType, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.FileChangeType_FILE_CHANGE_TYPE_UNSPECIFIED, nil
	case store.FileChangeAdded:
		return pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, nil
	case store.FileChangeModified:
		return pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, nil
	case store.FileChangeDeleted:
		return pb.FileChangeType_FILE_CHANGE_TYPE_DELETED, nil
	case store.FileChangeRenamed:
		return pb.FileChangeType_FILE_CHANGE_TYPE_RENAMED, nil
	case store.FileChangeContext:
		return pb.FileChangeType_FILE_CHANGE_TYPE_CONTEXT, nil
	default:
		return pb.FileChangeType_FILE_CHANGE_TYPE_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid file change_type %q", raw),
		}
	}
}
