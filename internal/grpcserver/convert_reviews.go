package grpcserver

import (
	"fmt"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/reviewsvc"
	"github.com/rustatian/krakozhia/internal/store"
)

func reviewStatusToProto(raw string) pb.ReviewStatus {
	switch raw {
	case store.ReviewStatusDraft:
		return pb.ReviewStatus_REVIEW_STATUS_DRAFT
	case store.ReviewStatusOpen:
		return pb.ReviewStatus_REVIEW_STATUS_OPEN
	case store.ReviewStatusChangesRequested:
		return pb.ReviewStatus_REVIEW_STATUS_CHANGES_REQUESTED
	case store.ReviewStatusApproved:
		return pb.ReviewStatus_REVIEW_STATUS_APPROVED
	case store.ReviewStatusArchived:
		return pb.ReviewStatus_REVIEW_STATUS_ARCHIVED
	default:
		return pb.ReviewStatus_REVIEW_STATUS_UNSPECIFIED
	}
}

func reviewStatusFromProto(st pb.ReviewStatus) (string, error) {
	switch st {
	case pb.ReviewStatus_REVIEW_STATUS_UNSPECIFIED:
		return "", nil
	case pb.ReviewStatus_REVIEW_STATUS_DRAFT:
		return store.ReviewStatusDraft, nil
	case pb.ReviewStatus_REVIEW_STATUS_OPEN:
		return store.ReviewStatusOpen, nil
	case pb.ReviewStatus_REVIEW_STATUS_CHANGES_REQUESTED:
		return store.ReviewStatusChangesRequested, nil
	case pb.ReviewStatus_REVIEW_STATUS_APPROVED:
		return store.ReviewStatusApproved, nil
	case pb.ReviewStatus_REVIEW_STATUS_ARCHIVED:
		return store.ReviewStatusArchived, nil
	default:
		return "", fmt.Errorf("%w: invalid review status %d", store.ErrInvalidInput, st)
	}
}

func revisionStatusToProto(raw string) pb.RevisionStatus {
	switch raw {
	case store.RevisionStatusDraft:
		return pb.RevisionStatus_REVISION_STATUS_DRAFT
	case store.RevisionStatusReady:
		return pb.RevisionStatus_REVISION_STATUS_READY
	default:
		return pb.RevisionStatus_REVISION_STATUS_UNSPECIFIED
	}
}

func snapshotOriginToProto(raw string) pb.SnapshotOrigin {
	switch raw {
	case store.SnapshotOriginCommit:
		return pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT
	case store.SnapshotOriginWorkingTree:
		return pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE
	default:
		return pb.SnapshotOrigin_SNAPSHOT_ORIGIN_UNSPECIFIED
	}
}

func snapshotOriginFromProto(origin pb.SnapshotOrigin) (string, error) {
	switch origin {
	case pb.SnapshotOrigin_SNAPSHOT_ORIGIN_UNSPECIFIED:
		return "", nil
	case pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT:
		return store.SnapshotOriginCommit, nil
	case pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE:
		return store.SnapshotOriginWorkingTree, nil
	default:
		return "", fmt.Errorf("%w: invalid snapshot origin %d", store.ErrInvalidInput, origin)
	}
}

func auditModeToProto(raw string) pb.AuditMode {
	switch raw {
	case store.AuditModeFull:
		return pb.AuditMode_AUDIT_MODE_FULL
	case store.AuditModeDelta:
		return pb.AuditMode_AUDIT_MODE_DELTA
	default:
		return pb.AuditMode_AUDIT_MODE_UNSPECIFIED
	}
}

func auditModeFromProto(m pb.AuditMode) (string, error) {
	switch m {
	case pb.AuditMode_AUDIT_MODE_UNSPECIFIED:
		return "", nil
	case pb.AuditMode_AUDIT_MODE_FULL:
		return store.AuditModeFull, nil
	case pb.AuditMode_AUDIT_MODE_DELTA:
		return store.AuditModeDelta, nil
	default:
		return "", fmt.Errorf("%w: invalid audit mode %d", store.ErrInvalidInput, m)
	}
}

func auditStatusToProto(raw string) pb.AuditStatus {
	switch raw {
	case store.AuditStatusQueued:
		return pb.AuditStatus_AUDIT_STATUS_QUEUED
	case store.AuditStatusReviewing:
		return pb.AuditStatus_AUDIT_STATUS_REVIEWING
	case store.AuditStatusAwaitingTriage:
		return pb.AuditStatus_AUDIT_STATUS_AWAITING_TRIAGE
	case store.AuditStatusRebuttalRunning:
		return pb.AuditStatus_AUDIT_STATUS_REBUTTAL_RUNNING
	case store.AuditStatusAwaitingHuman:
		return pb.AuditStatus_AUDIT_STATUS_AWAITING_HUMAN
	case store.AuditStatusFixesApproved:
		return pb.AuditStatus_AUDIT_STATUS_FIXES_APPROVED
	case store.AuditStatusCompleted:
		return pb.AuditStatus_AUDIT_STATUS_COMPLETED
	case store.AuditStatusFailed:
		return pb.AuditStatus_AUDIT_STATUS_FAILED
	case store.AuditStatusCancelled:
		return pb.AuditStatus_AUDIT_STATUS_CANCELLED
	default:
		return pb.AuditStatus_AUDIT_STATUS_UNSPECIFIED
	}
}

func auditRunStatusToProto(raw string) pb.AuditRunStatus {
	switch raw {
	case store.AuditRunStatusQueued:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_QUEUED
	case store.AuditRunStatusRunning:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_RUNNING
	case store.AuditRunStatusCompleted:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_COMPLETED
	case store.AuditRunStatusFailed:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_FAILED
	case store.AuditRunStatusCancelled:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_CANCELLED
	case store.AuditRunStatusSkipped:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_SKIPPED
	default:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_UNSPECIFIED
	}
}

func auditRunStatusFromProto(st pb.AuditRunStatus) (string, error) {
	switch st {
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_UNSPECIFIED:
		return "", nil
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_QUEUED:
		return store.AuditRunStatusQueued, nil
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_RUNNING:
		return store.AuditRunStatusRunning, nil
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_COMPLETED:
		return store.AuditRunStatusCompleted, nil
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_FAILED:
		return store.AuditRunStatusFailed, nil
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_CANCELLED:
		return store.AuditRunStatusCancelled, nil
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_SKIPPED:
		return store.AuditRunStatusSkipped, nil
	default:
		return "", fmt.Errorf("%w: invalid audit run status %d", store.ErrInvalidInput, st)
	}
}

func findingSeverityToProto(raw string) pb.FindingSeverity {
	switch raw {
	case store.FindingSeverityCritical:
		return pb.FindingSeverity_FINDING_SEVERITY_CRITICAL
	case store.FindingSeverityHigh:
		return pb.FindingSeverity_FINDING_SEVERITY_HIGH
	case store.FindingSeverityMedium:
		return pb.FindingSeverity_FINDING_SEVERITY_MEDIUM
	case store.FindingSeverityLow:
		return pb.FindingSeverity_FINDING_SEVERITY_LOW
	default:
		return pb.FindingSeverity_FINDING_SEVERITY_UNSPECIFIED
	}
}

func findingSeverityFromProto(s pb.FindingSeverity) (string, error) {
	switch s {
	case pb.FindingSeverity_FINDING_SEVERITY_UNSPECIFIED:
		return "", nil
	case pb.FindingSeverity_FINDING_SEVERITY_CRITICAL:
		return store.FindingSeverityCritical, nil
	case pb.FindingSeverity_FINDING_SEVERITY_HIGH:
		return store.FindingSeverityHigh, nil
	case pb.FindingSeverity_FINDING_SEVERITY_MEDIUM:
		return store.FindingSeverityMedium, nil
	case pb.FindingSeverity_FINDING_SEVERITY_LOW:
		return store.FindingSeverityLow, nil
	default:
		return "", fmt.Errorf("%w: invalid finding severity %d", store.ErrInvalidInput, s)
	}
}

func findingLikelihoodToProto(raw string) pb.FindingLikelihood {
	switch raw {
	case store.FindingLikelihoodHigh:
		return pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH
	case store.FindingLikelihoodMedium:
		return pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM
	case store.FindingLikelihoodLow:
		return pb.FindingLikelihood_FINDING_LIKELIHOOD_LOW
	default:
		return pb.FindingLikelihood_FINDING_LIKELIHOOD_UNSPECIFIED
	}
}

func findingLikelihoodFromProto(l pb.FindingLikelihood) (string, error) {
	switch l {
	case pb.FindingLikelihood_FINDING_LIKELIHOOD_UNSPECIFIED:
		return "", nil
	case pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH:
		return store.FindingLikelihoodHigh, nil
	case pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM:
		return store.FindingLikelihoodMedium, nil
	case pb.FindingLikelihood_FINDING_LIKELIHOOD_LOW:
		return store.FindingLikelihoodLow, nil
	default:
		return "", fmt.Errorf("%w: invalid finding likelihood %d", store.ErrInvalidInput, l)
	}
}

func findingCategoryToProto(raw string) pb.FindingCategory {
	switch raw {
	case store.FindingCategoryBug:
		return pb.FindingCategory_FINDING_CATEGORY_BUG
	case store.FindingCategorySecurity:
		return pb.FindingCategory_FINDING_CATEGORY_SECURITY
	case store.FindingCategoryConcurrency:
		return pb.FindingCategory_FINDING_CATEGORY_CONCURRENCY
	case store.FindingCategoryDataLoss:
		return pb.FindingCategory_FINDING_CATEGORY_DATA_LOSS
	case store.FindingCategoryStandards:
		return pb.FindingCategory_FINDING_CATEGORY_STANDARDS
	case store.FindingCategorySpec:
		return pb.FindingCategory_FINDING_CATEGORY_SPEC
	case store.FindingCategoryTest:
		return pb.FindingCategory_FINDING_CATEGORY_TEST
	case store.FindingCategoryPerformance:
		return pb.FindingCategory_FINDING_CATEGORY_PERFORMANCE
	case store.FindingCategorySimplification:
		return pb.FindingCategory_FINDING_CATEGORY_SIMPLIFICATION
	case store.FindingCategoryDeadTest:
		return pb.FindingCategory_FINDING_CATEGORY_DEAD_TEST
	case store.FindingCategoryOther:
		return pb.FindingCategory_FINDING_CATEGORY_OTHER
	default:
		return pb.FindingCategory_FINDING_CATEGORY_UNSPECIFIED
	}
}

func findingCategoryFromProto(c pb.FindingCategory) (string, error) {
	switch c {
	case pb.FindingCategory_FINDING_CATEGORY_UNSPECIFIED:
		return "", nil
	case pb.FindingCategory_FINDING_CATEGORY_BUG:
		return store.FindingCategoryBug, nil
	case pb.FindingCategory_FINDING_CATEGORY_SECURITY:
		return store.FindingCategorySecurity, nil
	case pb.FindingCategory_FINDING_CATEGORY_CONCURRENCY:
		return store.FindingCategoryConcurrency, nil
	case pb.FindingCategory_FINDING_CATEGORY_DATA_LOSS:
		return store.FindingCategoryDataLoss, nil
	case pb.FindingCategory_FINDING_CATEGORY_STANDARDS:
		return store.FindingCategoryStandards, nil
	case pb.FindingCategory_FINDING_CATEGORY_SPEC:
		return store.FindingCategorySpec, nil
	case pb.FindingCategory_FINDING_CATEGORY_TEST:
		return store.FindingCategoryTest, nil
	case pb.FindingCategory_FINDING_CATEGORY_PERFORMANCE:
		return store.FindingCategoryPerformance, nil
	case pb.FindingCategory_FINDING_CATEGORY_SIMPLIFICATION:
		return store.FindingCategorySimplification, nil
	case pb.FindingCategory_FINDING_CATEGORY_DEAD_TEST:
		return store.FindingCategoryDeadTest, nil
	case pb.FindingCategory_FINDING_CATEGORY_OTHER:
		return store.FindingCategoryOther, nil
	default:
		return "", fmt.Errorf("%w: invalid finding category %d", store.ErrInvalidInput, c)
	}
}

func findingTriageStatusToProto(raw string) pb.FindingTriageStatus {
	switch raw {
	case store.FindingTriagePending:
		return pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_PENDING
	case store.FindingTriageConfirmed:
		return pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_CONFIRMED
	case store.FindingTriageDisputed:
		return pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_DISPUTED
	case store.FindingTriageDismissed:
		return pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_DISMISSED
	default:
		return pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_UNSPECIFIED
	}
}

func findingFixDecisionToProto(raw string) pb.FindingFixDecision {
	switch raw {
	case store.FindingHumanPending:
		return pb.FindingFixDecision_FINDING_FIX_DECISION_PENDING
	case store.FindingHumanApproved:
		return pb.FindingFixDecision_FINDING_FIX_DECISION_APPROVED
	case store.FindingHumanRejected:
		return pb.FindingFixDecision_FINDING_FIX_DECISION_REJECTED
	default:
		return pb.FindingFixDecision_FINDING_FIX_DECISION_UNSPECIFIED
	}
}

func findingFixDecisionFromProto(d pb.FindingFixDecision) (string, error) {
	switch d {
	case pb.FindingFixDecision_FINDING_FIX_DECISION_UNSPECIFIED:
		return "", nil
	case pb.FindingFixDecision_FINDING_FIX_DECISION_PENDING:
		return store.FindingHumanPending, nil
	case pb.FindingFixDecision_FINDING_FIX_DECISION_APPROVED:
		return store.FindingHumanApproved, nil
	case pb.FindingFixDecision_FINDING_FIX_DECISION_REJECTED:
		return store.FindingHumanRejected, nil
	default:
		return "", fmt.Errorf("%w: invalid finding fix decision %d", store.ErrInvalidInput, d)
	}
}

func findingMessageAuthorToProto(raw string) pb.FindingMessageAuthor {
	switch raw {
	case store.FindingMessageAuthorMainAgent:
		return pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_MAIN_AGENT
	case store.FindingMessageAuthorHuman:
		return pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_HUMAN
	case store.FindingMessageAuthorReviewer:
		return pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_REVIEWER
	default:
		return pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_UNSPECIFIED
	}
}

func findingStanceToProto(raw string) pb.FindingStance {
	switch raw {
	case store.FindingStanceChallenge:
		return pb.FindingStance_FINDING_STANCE_CHALLENGE
	case store.FindingStanceQuestion:
		return pb.FindingStance_FINDING_STANCE_QUESTION
	case store.FindingStanceMaintained:
		return pb.FindingStance_FINDING_STANCE_MAINTAINED
	case store.FindingStanceRevised:
		return pb.FindingStance_FINDING_STANCE_REVISED
	case store.FindingStanceWithdrawn:
		return pb.FindingStance_FINDING_STANCE_WITHDRAWN
	case store.FindingStanceFailed:
		return pb.FindingStance_FINDING_STANCE_FAILED
	default:
		return pb.FindingStance_FINDING_STANCE_UNSPECIFIED
	}
}

func findingStanceFromProto(st pb.FindingStance) (string, error) {
	switch st {
	case pb.FindingStance_FINDING_STANCE_UNSPECIFIED:
		return "", nil
	case pb.FindingStance_FINDING_STANCE_CHALLENGE:
		return store.FindingStanceChallenge, nil
	case pb.FindingStance_FINDING_STANCE_QUESTION:
		return store.FindingStanceQuestion, nil
	case pb.FindingStance_FINDING_STANCE_MAINTAINED:
		return store.FindingStanceMaintained, nil
	case pb.FindingStance_FINDING_STANCE_REVISED:
		return store.FindingStanceRevised, nil
	case pb.FindingStance_FINDING_STANCE_WITHDRAWN:
		return store.FindingStanceWithdrawn, nil
	case pb.FindingStance_FINDING_STANCE_FAILED:
		return store.FindingStanceFailed, nil
	default:
		return "", fmt.Errorf("%w: invalid finding stance %d", store.ErrInvalidInput, st)
	}
}

func agentPresenceToProto(raw string) pb.AgentPresenceStatus {
	switch raw {
	case api.AgentStatusListening:
		return pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_LISTENING
	case api.AgentStatusReplying:
		return pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_REPLYING
	case api.AgentStatusOffline:
		return pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_OFFLINE
	default:
		return pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_UNSPECIFIED
	}
}

func reviewFileInputsFromProto(in []*pb.ReviewFileInput) ([]store.ReviewFileInput, error) {
	out := make([]store.ReviewFileInput, 0, len(in))
	for _, f := range in {
		if f == nil {
			continue
		}
		ct, err := fileChangeTypeFromProto(f.GetChangeType())
		if err != nil {
			return nil, err
		}
		out = append(out, store.ReviewFileInput{
			Path:          f.GetPath(),
			OldPath:       f.GetOldPath(),
			ChangeType:    ct,
			Language:      f.GetLanguage(),
			AddedLines:    int(f.GetAddedLines()),
			DeletedLines:  int(f.GetDeletedLines()),
			BeforeContent: f.GetBeforeContent(),
			AfterContent:  f.GetAfterContent(),
			BeforeSHA:     f.GetBeforeSha(),
			AfterSHA:      f.GetAfterSha(),
			UnifiedDiff:   f.GetUnifiedDiff(),
			OmittedReason: f.GetOmittedReason(),
		})
	}
	return out, nil
}

func reviewFileManifestsToProto(in []store.ReviewFileManifest) []*pb.ReviewFileManifest {
	out := make([]*pb.ReviewFileManifest, 0, len(in))
	for i := range in {
		m := &in[i]
		hunks := make([]*pb.DiffHunk, 0, len(m.Hunks))
		for _, h := range m.Hunks {
			hunks = append(hunks, &pb.DiffHunk{
				File:      h.File,
				Side:      commentSideToProto(h.Side),
				OldStart:  clampInt32(h.OldStart),
				OldLines:  clampInt32(h.OldLines),
				NewStart:  clampInt32(h.NewStart),
				NewLines:  clampInt32(h.NewLines),
				StartLine: clampInt32(h.StartLine),
				EndLine:   clampInt32(h.EndLine),
			})
		}
		out = append(out, &pb.ReviewFileManifest{
			Id:            m.ID,
			Path:          m.Path,
			OldPath:       m.OldPath,
			ChangeType:    fileChangeTypeToProto(m.ChangeType),
			AddedLines:    clampInt32(m.AddedLines),
			DeletedLines:  clampInt32(m.DeletedLines),
			OmittedReason: m.OmittedReason,
			Hunks:         hunks,
		})
	}
	return out
}

func reviewToProto(r *store.Review) *pb.Review {
	if r == nil {
		return nil
	}
	return &pb.Review{
		Id:              r.ID,
		Project:         r.Project,
		RepoFullName:    r.RepoFullName,
		Title:           r.Title,
		Branch:          r.Branch,
		BaseRef:         r.BaseRef,
		BaseSha:         r.BaseSHA,
		DesignDocId:     r.DesignDocID,
		Status:          reviewStatusToProto(r.Status),
		CurrentRevision: clampInt32(r.CurrentRevision),
		CreatedAt:       toTimestamp(r.CreatedAt),
		UpdatedAt:       toTimestamp(r.UpdatedAt),
	}
}

func reviewAuditSummaryToProto(s *store.ReviewAuditSummary) *pb.ReviewAuditSummary {
	if s == nil {
		return nil
	}
	return &pb.ReviewAuditSummary{
		AuditId:          s.AuditID,
		Revision:         clampInt32(s.Revision),
		Status:           auditStatusToProto(s.Status),
		TotalReviewers:   clampInt32(s.TotalReviewers),
		DoneReviewers:    clampInt32(s.DoneReviewers),
		FailedReviewers:  clampInt32(s.FailedReviewers),
		TotalFindings:    clampInt32(s.TotalFindings),
		ConfirmedCount:   clampInt32(s.ConfirmedCount),
		DismissedCount:   clampInt32(s.DismissedCount),
		ApprovedFixCount: clampInt32(s.ApprovedFixCount),
		FixedCount:       clampInt32(s.FixedCount),
	}
}

func reviewSummaryToProto(url string, rs *store.ReviewSummary) *pb.ReviewSummary {
	return &pb.ReviewSummary{
		Url:                  url,
		Review:               reviewToProto(&rs.Review),
		FileCount:            clampInt32(rs.FileCount),
		AddedLines:           clampInt32(rs.AddedLines),
		DeletedLines:         clampInt32(rs.DeletedLines),
		OpenCommentCount:     clampInt32(rs.OpenCommentCount),
		LatestRevisionStatus: revisionStatusToProto(rs.LatestRevisionStatus),
		AuditSummary:         reviewAuditSummaryToProto(rs.AuditSummary),
	}
}

func reviewRevisionInfosToProto(revs []store.ReviewRevisionInfo) []*pb.ReviewRevisionInfo {
	out := make([]*pb.ReviewRevisionInfo, 0, len(revs))
	for i := range revs {
		rev := &revs[i]
		out = append(out, &pb.ReviewRevisionInfo{
			Revision:      clampInt32(rev.Revision),
			HeadSha:       rev.HeadSHA,
			StepSummaryMd: rev.StepSummaryMD,
			Status:        revisionStatusToProto(rev.Status),
			SourceAgent:   rev.SourceAgent,
			CreatedAt:     toTimestamp(rev.CreatedAt),
		})
	}
	return out
}

func reviewRevisionToProto(rev *store.ReviewRevision) *pb.ReviewRevision {
	if rev == nil {
		return nil
	}
	tests := make([]*pb.ReviewTestEntry, 0, len(rev.Tests))
	for i := range rev.Tests {
		t := &rev.Tests[i]
		tests = append(tests, &pb.ReviewTestEntry{
			Command: t.Command,
			Scope:   t.Scope,
			Passed:  t.Passed,
			Summary: t.Summary,
		})
	}
	return &pb.ReviewRevision{
		ReviewId:             rev.ReviewID,
		Revision:             clampInt32(rev.Revision),
		BaseSha:              rev.BaseSHA,
		HeadSha:              rev.HeadSHA,
		SummaryMd:            rev.SummaryMD,
		StepSummaryMd:        rev.StepSummaryMD,
		Tests:                tests,
		ReadingOrder:         rev.ReadingOrder,
		Diagram:              reviewDiagramToProto(rev.Diagram),
		DiagramMermaid:       rev.DiagramMermaid,
		GuidanceFromRevision: clampInt32(rev.GuidanceFromRevision),
		SnapshotOrigin:       snapshotOriginToProto(rev.SnapshotOrigin),
		Status:               revisionStatusToProto(rev.Status),
		SourceAgent:          rev.SourceAgent,
		CreatedAt:            toTimestamp(rev.CreatedAt),
	}
}

func reviewFileToProto(f *store.ReviewFile) *pb.ReviewFile {
	if f == nil {
		return nil
	}
	return &pb.ReviewFile{
		Id:            f.ID,
		ReviewId:      f.ReviewID,
		Revision:      clampInt32(f.Revision),
		Path:          f.Path,
		OldPath:       f.OldPath,
		ChangeType:    fileChangeTypeToProto(f.ChangeType),
		Language:      f.Language,
		AddedLines:    clampInt32(f.AddedLines),
		DeletedLines:  clampInt32(f.DeletedLines),
		BeforeContent: f.BeforeContent,
		AfterContent:  f.AfterContent,
		BeforeSha:     f.BeforeSHA,
		AfterSha:      f.AfterSHA,
		UnifiedDiff:   f.UnifiedDiff,
		OmittedReason: f.OmittedReason,
		Viewed:        f.Viewed,
	}
}

func reviewFilesToProto(files []store.ReviewFile) []*pb.ReviewFile {
	out := make([]*pb.ReviewFile, 0, len(files))
	for i := range files {
		out = append(out, reviewFileToProto(&files[i]))
	}
	return out
}

func reviewFilesMetaToProto(files []store.ReviewFileMeta) []*pb.ReviewFileMeta {
	out := make([]*pb.ReviewFileMeta, 0, len(files))
	for i := range files {
		f := &files[i]
		out = append(out, &pb.ReviewFileMeta{
			Id:            f.ID,
			ReviewId:      f.ReviewID,
			Revision:      clampInt32(f.Revision),
			Path:          f.Path,
			OldPath:       f.OldPath,
			ChangeType:    fileChangeTypeToProto(f.ChangeType),
			Language:      f.Language,
			AddedLines:    clampInt32(f.AddedLines),
			DeletedLines:  clampInt32(f.DeletedLines),
			BeforeSha:     f.BeforeSHA,
			AfterSha:      f.AfterSHA,
			OmittedReason: f.OmittedReason,
			Viewed:        f.Viewed,
		})
	}
	return out
}

func reviewWhyNotesToProto(notes []store.ReviewWhyNote) []*pb.ReviewWhyNote {
	out := make([]*pb.ReviewWhyNote, 0, len(notes))
	for i := range notes {
		n := &notes[i]
		out = append(out, &pb.ReviewWhyNote{
			Id:         n.ID,
			ReviewId:   n.ReviewID,
			Revision:   clampInt32(n.Revision),
			FilePath:   n.FilePath,
			Side:       commentSideToProto(n.Side),
			StartLine:  clampInt32(n.StartLine),
			EndLine:    clampInt32(n.EndLine),
			OrderIndex: clampInt32(n.OrderIndex),
			Category:   n.Category,
			BodyMd:     n.BodyMD,
			References: codeReferencesToProto(n.References),
			CreatedAt:  toTimestamp(n.CreatedAt),
		})
	}
	return out
}

func reviewCommentToProto(c *store.ReviewComment) *pb.ReviewComment {
	if c == nil {
		return nil
	}
	return &pb.ReviewComment{
		Id:          c.ID,
		ReviewId:    c.ReviewID,
		Revision:    clampInt32(c.Revision),
		ParentId:    c.ParentID,
		FilePath:    c.FilePath,
		Side:        commentSideToProto(c.Side),
		StartLine:   clampInt32(c.StartLine),
		EndLine:     clampInt32(c.EndLine),
		CodeSnippet: c.CodeSnippet,
		Author:      commentAuthorToProto(c.Author),
		Body:        c.Body,
		Status:      commentStatusToProto(c.Status),
		References:  codeReferencesToProto(c.References),
		CreatedAt:   toTimestamp(c.CreatedAt),
		UpdatedAt:   toTimestamp(c.UpdatedAt),
	}
}

func reviewCommentThreadsToProto(threads []store.ReviewCommentThread) []*pb.ReviewCommentThread {
	out := make([]*pb.ReviewCommentThread, 0, len(threads))
	for i := range threads {
		th := &threads[i]
		replies := make([]*pb.ReviewComment, 0, len(th.Replies))
		for j := range th.Replies {
			replies = append(replies, reviewCommentToProto(&th.Replies[j]))
		}
		out = append(out, &pb.ReviewCommentThread{
			Root:           reviewCommentToProto(&th.Root),
			Replies:        replies,
			NearbyWhyNotes: reviewWhyNotesToProto(th.NearbyWhyNotes),
		})
	}
	return out
}

func reviewGraphEdgesToProto(edges []store.ReviewGraphEdge) []*pb.ReviewGraphEdge {
	if len(edges) == 0 {
		return nil
	}
	out := make([]*pb.ReviewGraphEdge, 0, len(edges))
	for i := range edges {
		e := &edges[i]
		out = append(out, &pb.ReviewGraphEdge{
			FromNode: e.FromNode,
			ToNode:   e.ToNode,
			Label:    e.Label,
			Style:    e.Style,
		})
	}
	return out
}

func reviewAuditToProto(a *store.ReviewAudit) *pb.ReviewAudit {
	if a == nil {
		return nil
	}
	return &pb.ReviewAudit{
		Id:              a.ID,
		ReviewId:        a.ReviewID,
		Revision:        clampInt32(a.Revision),
		Mode:            auditModeToProto(a.Mode),
		BaseRevision:    clampInt32(a.BaseRevision),
		WorkflowId:      a.WorkflowID,
		WorkflowRunId:   a.WorkflowRunID,
		Status:          auditStatusToProto(a.Status),
		TriageSummaryMd: a.TriageSummaryMD,
		ErrorMessage:    a.ErrorMessage,
		GraphEdges:      reviewGraphEdgesToProto(a.GraphEdges),
		CreatedAt:       toTimestamp(a.CreatedAt),
		UpdatedAt:       toTimestamp(a.UpdatedAt),
	}
}

func reviewAuditRunToProto(r *store.ReviewAuditRun) *pb.ReviewAuditRun {
	if r == nil {
		return nil
	}
	return &pb.ReviewAuditRun{
		Id:              r.ID,
		AuditId:         r.AuditID,
		Reviewer:        r.Reviewer,
		NodeKey:         r.NodeKey,
		NodeKind:        r.NodeKind,
		Label:           r.Label,
		Status:          auditRunStatusToProto(r.Status),
		StageMessage:    r.StageMessage,
		SessionId:       r.SessionID,
		SummaryMd:       r.SummaryMD,
		ErrorMessage:    r.ErrorMessage,
		Model:           r.Model,
		ReasoningEffort: r.ReasoningEffort,
		FocusMd:         r.FocusMD,
		TargetBundles:   r.TargetBundles,
		AssignedSkills:  r.AssignedSkills,
		RawFindingCount: clampInt32(r.RawFindingCount),
		SkipReason:      r.SkipReason,
		HasPrompt:       r.HasPrompt,
		StartedAt:       toTimestampPtr(r.StartedAt),
		FinishedAt:      toTimestampPtr(r.FinishedAt),
		UpdatedAt:       toTimestamp(r.UpdatedAt),
	}
}

func reviewFindingToProto(f *store.ReviewFinding) *pb.ReviewFinding {
	msgs := make([]*pb.ReviewFindingMessage, 0, len(f.Messages))
	for i := range f.Messages {
		m := &f.Messages[i]
		msgs = append(msgs, &pb.ReviewFindingMessage{
			Id:               m.ID,
			FindingId:        m.FindingID,
			ReplyToMessageId: m.ReplyToMessageID,
			Author:           findingMessageAuthorToProto(m.Author),
			Reviewer:         m.Reviewer,
			Stance:           findingStanceToProto(m.Stance),
			BodyMd:           m.BodyMD,
			References:       codeReferencesToProto(m.References),
			CreatedAt:        toTimestamp(m.CreatedAt),
		})
	}
	return &pb.ReviewFinding{
		Id:                 f.ID,
		AuditId:            f.AuditID,
		ReviewId:           f.ReviewID,
		Revision:           clampInt32(f.Revision),
		Reviewer:           f.Reviewer,
		NodeKey:            f.NodeKey,
		DuplicateOfId:      f.DuplicateOfID,
		Severity:           findingSeverityToProto(f.Severity),
		Likelihood:         findingLikelihoodToProto(f.Likelihood),
		Category:           findingCategoryToProto(f.Category),
		FilePath:           f.FilePath,
		Side:               commentSideToProto(f.Side),
		StartLine:          clampInt32(f.StartLine),
		EndLine:            clampInt32(f.EndLine),
		CodeSnippet:        f.CodeSnippet,
		Title:              f.Title,
		BodyMd:             f.BodyMD,
		TriggerMd:          f.TriggerMD,
		SuggestedFixMd:     f.SuggestedFixMD,
		References:         codeReferencesToProto(f.References),
		TriageStatus:       findingTriageStatusToProto(f.TriageStatus),
		MainAgentNote:      f.MainAgentNote,
		MainAgentRebuttals: clampInt32(f.MainAgentRebuttals),
		HumanDecision:      findingFixDecisionToProto(f.HumanDecision),
		FixedInRevision:    clampInt32(f.FixedInRevision),
		FoundByNodes:       f.FoundByNodes,
		AnchorVerified:     f.AnchorVerified,
		Messages:           msgs,
		CreatedAt:          toTimestamp(f.CreatedAt),
		UpdatedAt:          toTimestamp(f.UpdatedAt),
	}
}

func reviewAuditDetailToProto(svc *reviewsvc.Service, d *store.ReviewAuditDetail, wfURL string) *pb.ReviewAuditDetail {
	if d == nil {
		return nil
	}
	if wfURL == "" && svc != nil {
		wfURL = svc.AuditWorkflowURL(d.Audit.WorkflowID, d.Audit.WorkflowRunID)
	}
	runs := make([]*pb.ReviewAuditRun, 0, len(d.Runs))
	for i := range d.Runs {
		runs = append(runs, reviewAuditRunToProto(&d.Runs[i]))
	}
	findings := make([]*pb.ReviewFinding, 0, len(d.Findings))
	for i := range d.Findings {
		findings = append(findings, reviewFindingToProto(&d.Findings[i]))
	}
	return &pb.ReviewAuditDetail{
		Audit:       reviewAuditToProto(&d.Audit),
		Runs:        runs,
		Findings:    findings,
		WorkflowUrl: wfURL,
	}
}

func reviewAuditDetailPayloadToProto(svc *reviewsvc.Service, d *api.ReviewDetailResponse) *pb.ReviewAuditDetailPayload {
	if d == nil {
		return nil
	}
	return &pb.ReviewAuditDetailPayload{
		Url:              d.URL,
		AuditWorkflowUrl: d.AuditWorkflowURL,
		Review:           reviewToProto(&d.Review),
		Revisions:        reviewRevisionInfosToProto(d.Revisions),
		Revision:         reviewRevisionToProto(&d.Revision),
		Files:            reviewFilesToProto(d.Files),
		WhyNotes:         reviewWhyNotesToProto(d.WhyNotes),
		Comments:         reviewCommentThreadsToProto(d.Comments),
		LatestAudit:      reviewAuditDetailToProto(svc, d.LatestAudit, d.AuditWorkflowURL),
	}
}

func injectedContextItemsToProto(items []store.InjectedContextItem) []*pb.InjectedContextItem {
	out := make([]*pb.InjectedContextItem, 0, len(items))
	for i := range items {
		it := &items[i]
		out = append(out, &pb.InjectedContextItem{
			Name:        it.Name,
			Kind:        it.Kind,
			Description: it.Description,
			ContentMd:   it.ContentMD,
		})
	}
	return out
}

func injectedContextItemsFromProto(items []*pb.InjectedContextItem) []store.InjectedContextItem {
	if len(items) == 0 {
		return nil
	}
	out := make([]store.InjectedContextItem, 0, len(items))
	for _, it := range items {
		if it == nil {
			continue
		}
		out = append(out, store.InjectedContextItem{
			Name:        it.GetName(),
			Kind:        it.GetKind(),
			Description: it.GetDescription(),
			ContentMD:   it.GetContentMd(),
		})
	}
	return out
}

func reviewAuditPromptPhaseToProto(phase string) pb.ReviewAuditPromptPhase {
	switch phase {
	case store.ReviewAuditPromptPhasePass1:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_PASS1
	case store.ReviewAuditPromptPhaseFollowup:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_FOLLOWUP
	case store.ReviewAuditPromptPhasePlanner:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_PLANNER
	case store.ReviewAuditPromptPhaseSynthesizer:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_SYNTHESIZER
	default:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_UNSPECIFIED
	}
}

func reviewAuditPromptPhaseFromProto(phase pb.ReviewAuditPromptPhase) (string, error) {
	switch phase {
	case pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_PASS1:
		return store.ReviewAuditPromptPhasePass1, nil
	case pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_FOLLOWUP:
		return store.ReviewAuditPromptPhaseFollowup, nil
	case pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_PLANNER:
		return store.ReviewAuditPromptPhasePlanner, nil
	case pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_SYNTHESIZER:
		return store.ReviewAuditPromptPhaseSynthesizer, nil
	default:
		return "", fmt.Errorf("%w: unsupported prompt phase %s", store.ErrInvalidInput, phase.String())
	}
}

func reviewAuditPromptHistoryEntryToProto(e *store.ReviewAuditPromptHistoryEntry) *pb.ReviewAuditPromptHistoryEntry {
	if e == nil {
		return nil
	}
	return &pb.ReviewAuditPromptHistoryEntry{
		Id:              e.ID,
		AuditId:         e.AuditID,
		NodeKey:         e.NodeKey,
		Attempt:         clampInt32(e.Attempt),
		Phase:           reviewAuditPromptPhaseToProto(e.Phase),
		FindingId:       e.FindingID,
		MessageId:       e.MessageID,
		PromptMd:        e.PromptMD,
		InjectedContext: injectedContextItemsToProto(e.InjectedContext),
		CreatedAt:       toTimestamp(e.CreatedAt),
	}
}

func reviewSkillToProto(sk *store.ReviewSkill) *pb.ReviewSkill {
	if sk == nil {
		return nil
	}
	return &pb.ReviewSkill{
		Name:         sk.Name,
		Description:  sk.Description,
		Project:      sk.Project,
		Languages:    sk.Languages,
		PathPatterns: sk.PathPatterns,
		Lenses:       sk.Lenses,
		OverlayMd:    sk.OverlayMD,
		ContentHash:  sk.ContentHash,
		Enabled:      sk.Enabled,
		FileCount:    clampInt32(sk.FileCount),
		TotalBytes:   sk.TotalBytes,
		CreatedAt:    toTimestamp(sk.CreatedAt),
		UpdatedAt:    toTimestamp(sk.UpdatedAt),
	}
}

func reviewSkillsToProto(items []store.ReviewSkill) []*pb.ReviewSkill {
	out := make([]*pb.ReviewSkill, 0, len(items))
	for i := range items {
		out = append(out, reviewSkillToProto(&items[i]))
	}
	return out
}

func reviewSkillFileToProto(f *store.ReviewSkillFile) *pb.ReviewSkillFile {
	return &pb.ReviewSkillFile{
		RelPath:    f.RelPath,
		Content:    f.Content,
		Executable: f.Executable,
		Sha256:     f.SHA256,
	}
}

func reviewSkillFileInputsFromProto(items []*pb.ReviewSkillFileInput) []store.ReviewSkillFileInput {
	out := make([]store.ReviewSkillFileInput, 0, len(items))
	for _, f := range items {
		if f == nil {
			continue
		}
		out = append(out, store.ReviewSkillFileInput{
			RelPath:    f.GetRelPath(),
			Content:    f.GetContent(),
			Executable: f.GetExecutable(),
		})
	}
	return out
}

func reviewEventToProto(svc *reviewsvc.Service, ev *api.ReviewEvent) *pb.ReviewEvent {
	var summary *pb.ReviewSummary
	if ev.ReviewSummary != nil {
		var reviewURL string
		if svc != nil {
			reviewURL = svc.ReviewURL(ev.ReviewSummary.ID)
		}
		summary = reviewSummaryToProto(reviewURL, ev.ReviewSummary)
	}
	return &pb.ReviewEvent{
		Event:             ev.Event,
		ReviewId:          ev.ReviewID,
		Revision:          clampInt32(ev.Revision),
		Status:            ev.Status,
		AuditId:           ev.AuditID,
		AuditStatus:       ev.AuditStatus,
		FindingId:         ev.FindingID,
		Comment:           reviewCommentToProto(ev.Comment),
		FileId:            ev.FileID,
		Viewed:            ev.Viewed,
		AgentStatus:       agentPresenceToProto(ev.AgentStatus),
		Watchers:          clampInt32(ev.Watchers),
		ReplyingCommentId: ev.ReplyingCommentID,
		NextAfterComment:  ev.AfterComment,
		AuditDetail:       reviewAuditDetailToProto(svc, ev.AuditDetail, ""),
		ReviewSummary:     summary,
	}
}
