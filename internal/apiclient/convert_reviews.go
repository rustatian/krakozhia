package apiclient

import (
	"fmt"
	"strings"

	"google.golang.org/grpc/codes"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func reviewStatusFromProto(st pb.ReviewStatus) string {
	switch st {
	case pb.ReviewStatus_REVIEW_STATUS_DRAFT:
		return store.ReviewStatusDraft
	case pb.ReviewStatus_REVIEW_STATUS_OPEN:
		return store.ReviewStatusOpen
	case pb.ReviewStatus_REVIEW_STATUS_CHANGES_REQUESTED:
		return store.ReviewStatusChangesRequested
	case pb.ReviewStatus_REVIEW_STATUS_APPROVED:
		return store.ReviewStatusApproved
	case pb.ReviewStatus_REVIEW_STATUS_ARCHIVED:
		return store.ReviewStatusArchived
	default:
		return ""
	}
}

func reviewStatusFilterToProto(raw string) (pb.ReviewStatus, bool, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.ReviewStatus_REVIEW_STATUS_UNSPECIFIED, false, nil
	case "all":
		return pb.ReviewStatus_REVIEW_STATUS_UNSPECIFIED, true, nil
	case store.ReviewStatusDraft:
		return pb.ReviewStatus_REVIEW_STATUS_DRAFT, false, nil
	case store.ReviewStatusOpen:
		return pb.ReviewStatus_REVIEW_STATUS_OPEN, false, nil
	case store.ReviewStatusChangesRequested:
		return pb.ReviewStatus_REVIEW_STATUS_CHANGES_REQUESTED, false, nil
	case store.ReviewStatusApproved:
		return pb.ReviewStatus_REVIEW_STATUS_APPROVED, false, nil
	case store.ReviewStatusArchived:
		return pb.ReviewStatus_REVIEW_STATUS_ARCHIVED, false, nil
	default:
		return pb.ReviewStatus_REVIEW_STATUS_UNSPECIFIED, false, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid review status %q", raw),
		}
	}
}

func revisionStatusFromProto(st pb.RevisionStatus) string {
	switch st {
	case pb.RevisionStatus_REVISION_STATUS_DRAFT:
		return store.RevisionStatusDraft
	case pb.RevisionStatus_REVISION_STATUS_READY:
		return store.RevisionStatusReady
	default:
		return ""
	}
}

func snapshotOriginFromProto(origin pb.SnapshotOrigin) string {
	switch origin {
	case pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT:
		return store.SnapshotOriginCommit
	case pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE:
		return store.SnapshotOriginWorkingTree
	default:
		return ""
	}
}

func snapshotOriginToProto(raw string) (pb.SnapshotOrigin, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.SnapshotOrigin_SNAPSHOT_ORIGIN_UNSPECIFIED, nil
	case store.SnapshotOriginCommit:
		return pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT, nil
	case store.SnapshotOriginWorkingTree:
		return pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE, nil
	default:
		return pb.SnapshotOrigin_SNAPSHOT_ORIGIN_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid snapshot origin %q", raw),
		}
	}
}

func agentPresenceFromProto(st pb.AgentPresenceStatus) string {
	switch st {
	case pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_LISTENING:
		return api.AgentStatusListening
	case pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_REPLYING:
		return api.AgentStatusReplying
	case pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_OFFLINE:
		return api.AgentStatusOffline
	default:
		return ""
	}
}

func reviewFileInputsToProto(files []store.ReviewFileInput) ([]*pb.ReviewFileInput, error) {
	out := make([]*pb.ReviewFileInput, 0, len(files))
	for i := range files {
		f := &files[i]
		ct, err := fileChangeTypeToProto(f.ChangeType)
		if err != nil {
			return nil, err
		}
		out = append(out, &pb.ReviewFileInput{
			Path:          f.Path,
			OldPath:       f.OldPath,
			ChangeType:    ct,
			Language:      f.Language,
			AddedLines:    clampInt32(f.AddedLines),
			DeletedLines:  clampInt32(f.DeletedLines),
			BeforeContent: f.BeforeContent,
			AfterContent:  f.AfterContent,
			BeforeSha:     f.BeforeSHA,
			AfterSha:      f.AfterSHA,
			UnifiedDiff:   f.UnifiedDiff,
			OmittedReason: f.OmittedReason,
		})
	}
	return out, nil
}

func reviewFileManifestsFromProto(in []*pb.ReviewFileManifest) []store.ReviewFileManifest {
	out := make([]store.ReviewFileManifest, 0, len(in))
	for _, m := range in {
		if m == nil {
			continue
		}
		hunks := make([]store.DiffHunk, 0, len(m.GetHunks()))
		for _, h := range m.GetHunks() {
			if h == nil {
				continue
			}
			hunks = append(hunks, store.DiffHunk{
				File:      h.GetFile(),
				Side:      commentSideFromProto(h.GetSide()),
				OldStart:  int(h.GetOldStart()),
				OldLines:  int(h.GetOldLines()),
				NewStart:  int(h.GetNewStart()),
				NewLines:  int(h.GetNewLines()),
				StartLine: int(h.GetStartLine()),
				EndLine:   int(h.GetEndLine()),
			})
		}
		out = append(out, store.ReviewFileManifest{
			ID:            m.GetId(),
			Path:          m.GetPath(),
			OldPath:       m.GetOldPath(),
			ChangeType:    fileChangeTypeFromProto(m.GetChangeType()),
			AddedLines:    int(m.GetAddedLines()),
			DeletedLines:  int(m.GetDeletedLines()),
			OmittedReason: m.GetOmittedReason(),
			Hunks:         hunks,
		})
	}
	return out
}

func reviewFromProto(r *pb.Review) store.Review {
	if r == nil {
		return store.Review{}
	}
	return store.Review{
		ID:              r.GetId(),
		Project:         r.GetProject(),
		RepoFullName:    r.GetRepoFullName(),
		Title:           r.GetTitle(),
		Branch:          r.GetBranch(),
		BaseRef:         r.GetBaseRef(),
		BaseSHA:         r.GetBaseSha(),
		DesignDocID:     r.GetDesignDocId(),
		Status:          reviewStatusFromProto(r.GetStatus()),
		CurrentRevision: int(r.GetCurrentRevision()),
		CreatedAt:       fromTimestamp(r.GetCreatedAt()),
		UpdatedAt:       fromTimestamp(r.GetUpdatedAt()),
	}
}

func reviewSummaryFromProto(urlResolver func(string) string, s *pb.ReviewSummary) api.ReviewSummaryResponse {
	if s == nil {
		return api.ReviewSummaryResponse{}
	}
	return api.ReviewSummaryResponse{
		URL:                  urlResolver(s.GetUrl()),
		Review:               reviewFromProto(s.GetReview()),
		FileCount:            int(s.GetFileCount()),
		AddedLines:           int(s.GetAddedLines()),
		DeletedLines:         int(s.GetDeletedLines()),
		OpenCommentCount:     int(s.GetOpenCommentCount()),
		LatestRevisionStatus: revisionStatusFromProto(s.GetLatestRevisionStatus()),
		AuditSummary:         reviewAuditSummaryFromProto(s.GetAuditSummary()),
	}
}

func reviewRevisionInfosFromProto(in []*pb.ReviewRevisionInfo) []store.ReviewRevisionInfo {
	out := make([]store.ReviewRevisionInfo, 0, len(in))
	for _, r := range in {
		if r == nil {
			continue
		}
		out = append(out, store.ReviewRevisionInfo{
			Revision:      int(r.GetRevision()),
			HeadSHA:       r.GetHeadSha(),
			StepSummaryMD: r.GetStepSummaryMd(),
			Status:        revisionStatusFromProto(r.GetStatus()),
			SourceAgent:   r.GetSourceAgent(),
			CreatedAt:     fromTimestamp(r.GetCreatedAt()),
		})
	}
	return out
}

func reviewRevisionFromProto(r *pb.ReviewRevision) store.ReviewRevision {
	if r == nil {
		return store.ReviewRevision{}
	}
	tests := make([]store.ReviewTestEntry, 0, len(r.GetTests()))
	for _, t := range r.GetTests() {
		if t == nil {
			continue
		}
		tests = append(tests, store.ReviewTestEntry{
			Command: t.GetCommand(),
			Scope:   t.GetScope(),
			Passed:  t.GetPassed(),
			Summary: t.GetSummary(),
		})
	}
	return store.ReviewRevision{
		ReviewID:             r.GetReviewId(),
		Revision:             int(r.GetRevision()),
		BaseSHA:              r.GetBaseSha(),
		HeadSHA:              r.GetHeadSha(),
		SummaryMD:            r.GetSummaryMd(),
		StepSummaryMD:        r.GetStepSummaryMd(),
		Tests:                tests,
		ReadingOrder:         r.GetReadingOrder(),
		Diagram:              reviewDiagramFromProto(r.GetDiagram()),
		DiagramMermaid:       r.GetDiagramMermaid(),
		GuidanceFromRevision: int(r.GetGuidanceFromRevision()),
		SnapshotOrigin:       snapshotOriginFromProto(r.GetSnapshotOrigin()),
		Status:               revisionStatusFromProto(r.GetStatus()),
		SourceAgent:          r.GetSourceAgent(),
		CreatedAt:            fromTimestamp(r.GetCreatedAt()),
	}
}

func reviewFilesFromProto(in []*pb.ReviewFile) []store.ReviewFile {
	out := make([]store.ReviewFile, 0, len(in))
	for _, f := range in {
		if f == nil {
			continue
		}
		out = append(out, store.ReviewFile{
			ID:            f.GetId(),
			ReviewID:      f.GetReviewId(),
			Revision:      int(f.GetRevision()),
			Path:          f.GetPath(),
			OldPath:       f.GetOldPath(),
			ChangeType:    fileChangeTypeFromProto(f.GetChangeType()),
			Language:      f.GetLanguage(),
			AddedLines:    int(f.GetAddedLines()),
			DeletedLines:  int(f.GetDeletedLines()),
			BeforeContent: f.GetBeforeContent(),
			AfterContent:  f.GetAfterContent(),
			BeforeSHA:     f.GetBeforeSha(),
			AfterSHA:      f.GetAfterSha(),
			UnifiedDiff:   f.GetUnifiedDiff(),
			OmittedReason: f.GetOmittedReason(),
			Viewed:        f.GetViewed(),
		})
	}
	return out
}

func reviewWhyNotesFromProto(in []*pb.ReviewWhyNote) []store.ReviewWhyNote {
	out := make([]store.ReviewWhyNote, 0, len(in))
	for _, n := range in {
		if n == nil {
			continue
		}
		out = append(out, store.ReviewWhyNote{
			ID:         n.GetId(),
			ReviewID:   n.GetReviewId(),
			Revision:   int(n.GetRevision()),
			FilePath:   n.GetFilePath(),
			Side:       commentSideFromProto(n.GetSide()),
			StartLine:  int(n.GetStartLine()),
			EndLine:    int(n.GetEndLine()),
			OrderIndex: int(n.GetOrderIndex()),
			Category:   n.GetCategory(),
			BodyMD:     n.GetBodyMd(),
			References: codeReferencesFromProto(n.GetReferences()),
			CreatedAt:  fromTimestamp(n.GetCreatedAt()),
		})
	}
	return out
}

func reviewCommentFromProto(c *pb.ReviewComment) *store.ReviewComment {
	if c == nil {
		return nil
	}
	return &store.ReviewComment{
		ID:          c.GetId(),
		ReviewID:    c.GetReviewId(),
		Revision:    int(c.GetRevision()),
		ParentID:    c.ParentId,
		FilePath:    c.GetFilePath(),
		Side:        commentSideFromProto(c.GetSide()),
		StartLine:   int(c.GetStartLine()),
		EndLine:     int(c.GetEndLine()),
		CodeSnippet: c.GetCodeSnippet(),
		Author:      commentAuthorFromProto(c.GetAuthor()),
		Body:        c.GetBody(),
		Status:      commentStatusFromProto(c.GetStatus()),
		References:  codeReferencesFromProto(c.GetReferences()),
		CreatedAt:   fromTimestamp(c.GetCreatedAt()),
		UpdatedAt:   fromTimestamp(c.GetUpdatedAt()),
	}
}

func reviewCommentThreadsFromProto(in []*pb.ReviewCommentThread) []store.ReviewCommentThread {
	out := make([]store.ReviewCommentThread, 0, len(in))
	for _, th := range in {
		if th == nil {
			continue
		}
		var root store.ReviewComment
		if r := reviewCommentFromProto(th.GetRoot()); r != nil {
			root = *r
		}
		replies := make([]store.ReviewComment, 0, len(th.GetReplies()))
		for _, rep := range th.GetReplies() {
			if rc := reviewCommentFromProto(rep); rc != nil {
				replies = append(replies, *rc)
			}
		}
		out = append(out, store.ReviewCommentThread{
			Root:           root,
			Replies:        replies,
			NearbyWhyNotes: reviewWhyNotesFromProto(th.GetNearbyWhyNotes()),
		})
	}
	return out
}

func reviewDetailResponseFromProto(urlResolver func(string) string, resp *pb.GetReviewResponse) api.ReviewDetailResponse {
	if resp == nil {
		return api.ReviewDetailResponse{}
	}
	return api.ReviewDetailResponse{
		URL:              urlResolver(resp.GetUrl()),
		AuditWorkflowURL: resp.GetAuditWorkflowUrl(),
		Review:           reviewFromProto(resp.GetReview()),
		Revisions:        reviewRevisionInfosFromProto(resp.GetRevisions()),
		Revision:         reviewRevisionFromProto(resp.GetRevision()),
		Files:            reviewFilesFromProto(resp.GetFiles()),
		WhyNotes:         reviewWhyNotesFromProto(resp.GetWhyNotes()),
		Comments:         reviewCommentThreadsFromProto(resp.GetComments()),
		LatestAudit:      reviewAuditDetailFromProto(resp.GetLatestAudit()),
	}
}

func reviewEventFromProto(ev *pb.ReviewEvent) api.ReviewEvent {
	if ev == nil {
		return api.ReviewEvent{}
	}
	return api.ReviewEvent{
		Event:             ev.GetEvent(),
		ReviewID:          ev.GetReviewId(),
		Revision:          int(ev.GetRevision()),
		Status:            ev.GetStatus(),
		AuditID:           ev.GetAuditId(),
		AuditStatus:       ev.GetAuditStatus(),
		FindingID:         ev.GetFindingId(),
		Comment:           reviewCommentFromProto(ev.GetComment()),
		FileID:            ev.GetFileId(),
		Viewed:            ev.Viewed,
		AgentStatus:       agentPresenceFromProto(ev.GetAgentStatus()),
		Watchers:          int(ev.GetWatchers()),
		ReplyingCommentID: ev.GetReplyingCommentId(),
		AfterComment:      ev.GetNextAfterComment(),
	}
}
