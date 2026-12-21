package apiclient

import (
	"fmt"
	"strings"

	"google.golang.org/grpc/codes"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func auditModeFromProto(m pb.AuditMode) string {
	switch m {
	case pb.AuditMode_AUDIT_MODE_FULL:
		return store.AuditModeFull
	case pb.AuditMode_AUDIT_MODE_DELTA:
		return store.AuditModeDelta
	default:
		return ""
	}
}

func auditModeToProto(raw string) (pb.AuditMode, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.AuditMode_AUDIT_MODE_UNSPECIFIED, nil
	case store.AuditModeFull:
		return pb.AuditMode_AUDIT_MODE_FULL, nil
	case store.AuditModeDelta:
		return pb.AuditMode_AUDIT_MODE_DELTA, nil
	default:
		return pb.AuditMode_AUDIT_MODE_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid audit mode %q", raw),
		}
	}
}

func auditStatusFromProto(st pb.AuditStatus) string {
	switch st {
	case pb.AuditStatus_AUDIT_STATUS_QUEUED:
		return store.AuditStatusQueued
	case pb.AuditStatus_AUDIT_STATUS_REVIEWING:
		return store.AuditStatusReviewing
	case pb.AuditStatus_AUDIT_STATUS_AWAITING_TRIAGE:
		return store.AuditStatusAwaitingTriage
	case pb.AuditStatus_AUDIT_STATUS_REBUTTAL_RUNNING:
		return store.AuditStatusRebuttalRunning
	case pb.AuditStatus_AUDIT_STATUS_AWAITING_HUMAN:
		return store.AuditStatusAwaitingHuman
	case pb.AuditStatus_AUDIT_STATUS_FIXES_APPROVED:
		return store.AuditStatusFixesApproved
	case pb.AuditStatus_AUDIT_STATUS_COMPLETED:
		return store.AuditStatusCompleted
	case pb.AuditStatus_AUDIT_STATUS_FAILED:
		return store.AuditStatusFailed
	case pb.AuditStatus_AUDIT_STATUS_CANCELLED:
		return store.AuditStatusCancelled
	default:
		return ""
	}
}

func auditRunStatusFromProto(st pb.AuditRunStatus) string {
	switch st {
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_QUEUED:
		return store.AuditRunStatusQueued
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_RUNNING:
		return store.AuditRunStatusRunning
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_COMPLETED:
		return store.AuditRunStatusCompleted
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_FAILED:
		return store.AuditRunStatusFailed
	case pb.AuditRunStatus_AUDIT_RUN_STATUS_CANCELLED:
		return store.AuditRunStatusCancelled
	default:
		return ""
	}
}

func auditRunStatusToProto(raw string) (pb.AuditRunStatus, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_UNSPECIFIED, nil
	case store.AuditRunStatusQueued:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_QUEUED, nil
	case store.AuditRunStatusRunning:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_RUNNING, nil
	case store.AuditRunStatusCompleted:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_COMPLETED, nil
	case store.AuditRunStatusFailed:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_FAILED, nil
	case store.AuditRunStatusCancelled:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_CANCELLED, nil
	default:
		return pb.AuditRunStatus_AUDIT_RUN_STATUS_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid audit run status %q", raw),
		}
	}
}

func findingSeverityFromProto(s pb.FindingSeverity) string {
	switch s {
	case pb.FindingSeverity_FINDING_SEVERITY_CRITICAL:
		return store.FindingSeverityCritical
	case pb.FindingSeverity_FINDING_SEVERITY_HIGH:
		return store.FindingSeverityHigh
	case pb.FindingSeverity_FINDING_SEVERITY_MEDIUM:
		return store.FindingSeverityMedium
	case pb.FindingSeverity_FINDING_SEVERITY_LOW:
		return store.FindingSeverityLow
	default:
		return ""
	}
}

func findingSeverityToProto(raw string) (pb.FindingSeverity, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.FindingSeverity_FINDING_SEVERITY_UNSPECIFIED, nil
	case store.FindingSeverityCritical:
		return pb.FindingSeverity_FINDING_SEVERITY_CRITICAL, nil
	case store.FindingSeverityHigh:
		return pb.FindingSeverity_FINDING_SEVERITY_HIGH, nil
	case store.FindingSeverityMedium:
		return pb.FindingSeverity_FINDING_SEVERITY_MEDIUM, nil
	case store.FindingSeverityLow:
		return pb.FindingSeverity_FINDING_SEVERITY_LOW, nil
	default:
		return pb.FindingSeverity_FINDING_SEVERITY_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid finding severity %q", raw),
		}
	}
}

func findingLikelihoodFromProto(l pb.FindingLikelihood) string {
	switch l {
	case pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH:
		return store.FindingLikelihoodHigh
	case pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM:
		return store.FindingLikelihoodMedium
	case pb.FindingLikelihood_FINDING_LIKELIHOOD_LOW:
		return store.FindingLikelihoodLow
	default:
		return ""
	}
}

func findingLikelihoodToProto(raw string) (pb.FindingLikelihood, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.FindingLikelihood_FINDING_LIKELIHOOD_UNSPECIFIED, nil
	case store.FindingLikelihoodHigh:
		return pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH, nil
	case store.FindingLikelihoodMedium:
		return pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM, nil
	case store.FindingLikelihoodLow:
		return pb.FindingLikelihood_FINDING_LIKELIHOOD_LOW, nil
	default:
		return pb.FindingLikelihood_FINDING_LIKELIHOOD_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid finding likelihood %q", raw),
		}
	}
}

func findingCategoryFromProto(c pb.FindingCategory) string {
	switch c {
	case pb.FindingCategory_FINDING_CATEGORY_BUG:
		return store.FindingCategoryBug
	case pb.FindingCategory_FINDING_CATEGORY_SECURITY:
		return store.FindingCategorySecurity
	case pb.FindingCategory_FINDING_CATEGORY_CONCURRENCY:
		return store.FindingCategoryConcurrency
	case pb.FindingCategory_FINDING_CATEGORY_DATA_LOSS:
		return store.FindingCategoryDataLoss
	case pb.FindingCategory_FINDING_CATEGORY_STANDARDS:
		return store.FindingCategoryStandards
	case pb.FindingCategory_FINDING_CATEGORY_SPEC:
		return store.FindingCategorySpec
	case pb.FindingCategory_FINDING_CATEGORY_TEST:
		return store.FindingCategoryTest
	case pb.FindingCategory_FINDING_CATEGORY_PERFORMANCE:
		return store.FindingCategoryPerformance
	case pb.FindingCategory_FINDING_CATEGORY_SIMPLIFICATION:
		return store.FindingCategorySimplification
	case pb.FindingCategory_FINDING_CATEGORY_DEAD_TEST:
		return store.FindingCategoryDeadTest
	case pb.FindingCategory_FINDING_CATEGORY_OTHER:
		return store.FindingCategoryOther
	default:
		return ""
	}
}

func findingCategoryToProto(raw string) (pb.FindingCategory, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.FindingCategory_FINDING_CATEGORY_UNSPECIFIED, nil
	case store.FindingCategoryBug:
		return pb.FindingCategory_FINDING_CATEGORY_BUG, nil
	case store.FindingCategorySecurity:
		return pb.FindingCategory_FINDING_CATEGORY_SECURITY, nil
	case store.FindingCategoryConcurrency:
		return pb.FindingCategory_FINDING_CATEGORY_CONCURRENCY, nil
	case store.FindingCategoryDataLoss:
		return pb.FindingCategory_FINDING_CATEGORY_DATA_LOSS, nil
	case store.FindingCategoryStandards:
		return pb.FindingCategory_FINDING_CATEGORY_STANDARDS, nil
	case store.FindingCategorySpec:
		return pb.FindingCategory_FINDING_CATEGORY_SPEC, nil
	case store.FindingCategoryTest:
		return pb.FindingCategory_FINDING_CATEGORY_TEST, nil
	case store.FindingCategoryPerformance:
		return pb.FindingCategory_FINDING_CATEGORY_PERFORMANCE, nil
	case store.FindingCategorySimplification:
		return pb.FindingCategory_FINDING_CATEGORY_SIMPLIFICATION, nil
	case store.FindingCategoryDeadTest:
		return pb.FindingCategory_FINDING_CATEGORY_DEAD_TEST, nil
	case store.FindingCategoryOther:
		return pb.FindingCategory_FINDING_CATEGORY_OTHER, nil
	default:
		return pb.FindingCategory_FINDING_CATEGORY_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid finding category %q", raw),
		}
	}
}

func findingTriageStatusFromProto(st pb.FindingTriageStatus) string {
	switch st {
	case pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_PENDING:
		return store.FindingTriagePending
	case pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_CONFIRMED:
		return store.FindingTriageConfirmed
	case pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_DISPUTED:
		return store.FindingTriageDisputed
	case pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_DISMISSED:
		return store.FindingTriageDismissed
	default:
		return ""
	}
}

func findingFixDecisionFromProto(d pb.FindingFixDecision) string {
	switch d {
	case pb.FindingFixDecision_FINDING_FIX_DECISION_PENDING:
		return store.FindingHumanPending
	case pb.FindingFixDecision_FINDING_FIX_DECISION_APPROVED:
		return store.FindingHumanApproved
	case pb.FindingFixDecision_FINDING_FIX_DECISION_REJECTED:
		return store.FindingHumanRejected
	default:
		return ""
	}
}

func findingMessageAuthorFromProto(a pb.FindingMessageAuthor) string {
	switch a {
	case pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_MAIN_AGENT:
		return store.FindingMessageAuthorMainAgent
	case pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_HUMAN:
		return store.FindingMessageAuthorHuman
	case pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_REVIEWER:
		return store.FindingMessageAuthorReviewer
	default:
		return ""
	}
}

func findingStanceFromProto(st pb.FindingStance) string {
	switch st {
	case pb.FindingStance_FINDING_STANCE_CHALLENGE:
		return store.FindingStanceChallenge
	case pb.FindingStance_FINDING_STANCE_QUESTION:
		return store.FindingStanceQuestion
	case pb.FindingStance_FINDING_STANCE_MAINTAINED:
		return store.FindingStanceMaintained
	case pb.FindingStance_FINDING_STANCE_REVISED:
		return store.FindingStanceRevised
	case pb.FindingStance_FINDING_STANCE_WITHDRAWN:
		return store.FindingStanceWithdrawn
	case pb.FindingStance_FINDING_STANCE_FAILED:
		return store.FindingStanceFailed
	default:
		return ""
	}
}

func findingStanceToProto(raw string) (pb.FindingStance, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.FindingStance_FINDING_STANCE_UNSPECIFIED, nil
	case store.FindingStanceChallenge:
		return pb.FindingStance_FINDING_STANCE_CHALLENGE, nil
	case store.FindingStanceQuestion:
		return pb.FindingStance_FINDING_STANCE_QUESTION, nil
	case store.FindingStanceMaintained:
		return pb.FindingStance_FINDING_STANCE_MAINTAINED, nil
	case store.FindingStanceRevised:
		return pb.FindingStance_FINDING_STANCE_REVISED, nil
	case store.FindingStanceWithdrawn:
		return pb.FindingStance_FINDING_STANCE_WITHDRAWN, nil
	case store.FindingStanceFailed:
		return pb.FindingStance_FINDING_STANCE_FAILED, nil
	default:
		return pb.FindingStance_FINDING_STANCE_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid finding stance %q", raw),
		}
	}
}

func reviewAuditSummaryFromProto(s *pb.ReviewAuditSummary) *store.ReviewAuditSummary {
	if s == nil {
		return nil
	}
	return &store.ReviewAuditSummary{
		AuditID:          s.GetAuditId(),
		Revision:         int(s.GetRevision()),
		Status:           auditStatusFromProto(s.GetStatus()),
		TotalReviewers:   int(s.GetTotalReviewers()),
		DoneReviewers:    int(s.GetDoneReviewers()),
		FailedReviewers:  int(s.GetFailedReviewers()),
		TotalFindings:    int(s.GetTotalFindings()),
		ConfirmedCount:   int(s.GetConfirmedCount()),
		DismissedCount:   int(s.GetDismissedCount()),
		ApprovedFixCount: int(s.GetApprovedFixCount()),
		FixedCount:       int(s.GetFixedCount()),
	}
}

func reviewAuditFromProto(a *pb.ReviewAudit) store.ReviewAudit {
	if a == nil {
		return store.ReviewAudit{}
	}
	return store.ReviewAudit{
		ID:              a.GetId(),
		ReviewID:        a.GetReviewId(),
		Revision:        int(a.GetRevision()),
		Mode:            auditModeFromProto(a.GetMode()),
		BaseRevision:    int(a.GetBaseRevision()),
		WorkflowID:      a.GetWorkflowId(),
		WorkflowRunID:   a.GetWorkflowRunId(),
		Status:          auditStatusFromProto(a.GetStatus()),
		TriageSummaryMD: a.GetTriageSummaryMd(),
		ErrorMessage:    a.GetErrorMessage(),
		CreatedAt:       fromTimestamp(a.GetCreatedAt()),
		UpdatedAt:       fromTimestamp(a.GetUpdatedAt()),
	}
}

func reviewAuditRunFromProto(r *pb.ReviewAuditRun) store.ReviewAuditRun {
	if r == nil {
		return store.ReviewAuditRun{}
	}
	return store.ReviewAuditRun{
		ID:           r.GetId(),
		AuditID:      r.GetAuditId(),
		Reviewer:     r.GetReviewer(),
		Status:       auditRunStatusFromProto(r.GetStatus()),
		StageMessage: r.GetStageMessage(),
		SessionID:    r.GetSessionId(),
		SummaryMD:    r.GetSummaryMd(),
		ErrorMessage: r.GetErrorMessage(),
		HasPrompt:    r.GetHasPrompt(),
		StartedAt:    fromTimestampPtr(r.GetStartedAt()),
		FinishedAt:   fromTimestampPtr(r.GetFinishedAt()),
		UpdatedAt:    fromTimestamp(r.GetUpdatedAt()),
	}
}

func reviewFindingFromProto(f *pb.ReviewFinding) store.ReviewFinding {
	if f == nil {
		return store.ReviewFinding{}
	}
	msgs := make([]store.ReviewFindingMessage, 0, len(f.GetMessages()))
	for _, m := range f.GetMessages() {
		if m == nil {
			continue
		}
		msgs = append(msgs, store.ReviewFindingMessage{
			ID:               m.GetId(),
			FindingID:        m.GetFindingId(),
			ReplyToMessageID: m.GetReplyToMessageId(),
			Author:           findingMessageAuthorFromProto(m.GetAuthor()),
			Reviewer:         m.GetReviewer(),
			Stance:           findingStanceFromProto(m.GetStance()),
			BodyMD:           m.GetBodyMd(),
			References:       codeReferencesFromProto(m.GetReferences()),
			CreatedAt:        fromTimestamp(m.GetCreatedAt()),
		})
	}
	return store.ReviewFinding{
		ID:                 f.GetId(),
		AuditID:            f.GetAuditId(),
		ReviewID:           f.GetReviewId(),
		Revision:           int(f.GetRevision()),
		Reviewer:           f.GetReviewer(),
		DuplicateOfID:      f.DuplicateOfId,
		Severity:           findingSeverityFromProto(f.GetSeverity()),
		Likelihood:         findingLikelihoodFromProto(f.GetLikelihood()),
		Category:           findingCategoryFromProto(f.GetCategory()),
		FilePath:           f.GetFilePath(),
		Side:               commentSideFromProto(f.GetSide()),
		StartLine:          int(f.GetStartLine()),
		EndLine:            int(f.GetEndLine()),
		CodeSnippet:        f.GetCodeSnippet(),
		Title:              f.GetTitle(),
		BodyMD:             f.GetBodyMd(),
		TriggerMD:          f.GetTriggerMd(),
		SuggestedFixMD:     f.GetSuggestedFixMd(),
		References:         codeReferencesFromProto(f.GetReferences()),
		TriageStatus:       findingTriageStatusFromProto(f.GetTriageStatus()),
		MainAgentNote:      f.GetMainAgentNote(),
		MainAgentRebuttals: int(f.GetMainAgentRebuttals()),
		HumanDecision:      findingFixDecisionFromProto(f.GetHumanDecision()),
		FixedInRevision:    int(f.GetFixedInRevision()),
		Messages:           msgs,
		CreatedAt:          fromTimestamp(f.GetCreatedAt()),
		UpdatedAt:          fromTimestamp(f.GetUpdatedAt()),
	}
}

func reviewAuditDetailFromProto(d *pb.ReviewAuditDetail) *store.ReviewAuditDetail {
	if d == nil {
		return nil
	}
	runs := make([]store.ReviewAuditRun, 0, len(d.GetRuns()))
	for _, r := range d.GetRuns() {
		runs = append(runs, reviewAuditRunFromProto(r))
	}
	findings := make([]store.ReviewFinding, 0, len(d.GetFindings()))
	for _, f := range d.GetFindings() {
		findings = append(findings, reviewFindingFromProto(f))
	}
	return &store.ReviewAuditDetail{
		Audit:    reviewAuditFromProto(d.GetAudit()),
		Runs:     runs,
		Findings: findings,
	}
}

func reviewAuditDetailResponseFromProto(d *pb.ReviewAuditDetail) api.ReviewAuditDetailResponse {
	if d == nil {
		return api.ReviewAuditDetailResponse{}
	}
	out := reviewAuditDetailFromProto(d)
	return api.ReviewAuditDetailResponse{
		WorkflowURL:       d.GetWorkflowUrl(),
		ReviewAuditDetail: *out,
	}
}

func reviewAuditDetailPayloadFromProto(urlResolver func(string) string, p *pb.ReviewAuditDetailPayload) *api.ReviewDetailResponse {
	if p == nil {
		return nil
	}
	return &api.ReviewDetailResponse{
		URL:              urlResolver(p.GetUrl()),
		AuditWorkflowURL: p.GetAuditWorkflowUrl(),
		Review:           reviewFromProto(p.GetReview()),
		Revisions:        reviewRevisionInfosFromProto(p.GetRevisions()),
		Revision:         reviewRevisionFromProto(p.GetRevision()),
		Files:            reviewFilesFromProto(p.GetFiles()),
		WhyNotes:         reviewWhyNotesFromProto(p.GetWhyNotes()),
		Comments:         reviewCommentThreadsFromProto(p.GetComments()),
		LatestAudit:      reviewAuditDetailFromProto(p.GetLatestAudit()),
	}
}

func injectedContextItemsToProto(items []store.InjectedContextItem) []*pb.InjectedContextItem {
	if len(items) == 0 {
		return nil
	}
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

func reviewAuditPromptPhaseToProto(phase string) (pb.ReviewAuditPromptPhase, error) {
	switch phase {
	case store.ReviewAuditPromptPhasePass1:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_PASS1, nil
	case store.ReviewAuditPromptPhaseFollowup:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_FOLLOWUP, nil
	case store.ReviewAuditPromptPhasePlanner:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_PLANNER, nil
	case store.ReviewAuditPromptPhaseSynthesizer:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_SYNTHESIZER, nil
	default:
		return pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_UNSPECIFIED, invalidArgError("unsupported prompt phase " + phase)
	}
}

func reviewAuditPromptPhaseFromProto(phase pb.ReviewAuditPromptPhase) string {
	switch phase {
	case pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_PASS1:
		return store.ReviewAuditPromptPhasePass1
	case pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_FOLLOWUP:
		return store.ReviewAuditPromptPhaseFollowup
	case pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_PLANNER:
		return store.ReviewAuditPromptPhasePlanner
	case pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_SYNTHESIZER:
		return store.ReviewAuditPromptPhaseSynthesizer
	default:
		return ""
	}
}

func reviewAuditPromptHistoryEntryFromProto(e *pb.ReviewAuditPromptHistoryEntry) store.ReviewAuditPromptHistoryEntry {
	if e == nil {
		return store.ReviewAuditPromptHistoryEntry{InjectedContext: []store.InjectedContextItem{}}
	}
	return store.ReviewAuditPromptHistoryEntry{
		ID:              e.GetId(),
		AuditID:         e.GetAuditId(),
		NodeKey:         e.GetNodeKey(),
		Attempt:         int(e.GetAttempt()),
		Phase:           reviewAuditPromptPhaseFromProto(e.GetPhase()),
		FindingID:       e.FindingId,
		MessageID:       e.MessageId,
		PromptMD:        e.GetPromptMd(),
		InjectedContext: injectedContextItemsFromProto(e.GetInjectedContext()),
		CreatedAt:       fromTimestamp(e.GetCreatedAt()),
	}
}

func reviewSkillFromProto(sk *pb.ReviewSkill) store.ReviewSkill {
	if sk == nil {
		return store.ReviewSkill{
			Languages:    []string{},
			PathPatterns: []string{},
			Lenses:       []string{},
		}
	}
	langs := sk.GetLanguages()
	if langs == nil {
		langs = []string{}
	}
	paths := sk.GetPathPatterns()
	if paths == nil {
		paths = []string{}
	}
	lenses := sk.GetLenses()
	if lenses == nil {
		lenses = []string{}
	}
	return store.ReviewSkill{
		Name:         sk.GetName(),
		Description:  sk.GetDescription(),
		Project:      sk.GetProject(),
		Languages:    langs,
		PathPatterns: paths,
		Lenses:       lenses,
		OverlayMD:    sk.GetOverlayMd(),
		ContentHash:  sk.GetContentHash(),
		Enabled:      sk.GetEnabled(),
		FileCount:    int(sk.GetFileCount()),
		TotalBytes:   sk.GetTotalBytes(),
		CreatedAt:    fromTimestamp(sk.GetCreatedAt()),
		UpdatedAt:    fromTimestamp(sk.GetUpdatedAt()),
	}
}

func reviewSkillsFromProto(items []*pb.ReviewSkill) []store.ReviewSkill {
	out := make([]store.ReviewSkill, 0, len(items))
	for _, sk := range items {
		if sk == nil {
			continue
		}
		out = append(out, reviewSkillFromProto(sk))
	}
	return out
}

func reviewSkillFileFromProto(skillName string, f *pb.ReviewSkillFile) store.ReviewSkillFile {
	return store.ReviewSkillFile{
		SkillName:  skillName,
		RelPath:    f.GetRelPath(),
		Content:    f.GetContent(),
		Executable: f.GetExecutable(),
		SHA256:     f.GetSha256(),
	}
}

func reviewSkillFileInputsToProto(items []store.ReviewSkillFileInput) []*pb.ReviewSkillFileInput {
	out := make([]*pb.ReviewSkillFileInput, 0, len(items))
	for i := range items {
		f := &items[i]
		out = append(out, &pb.ReviewSkillFileInput{
			RelPath:    f.RelPath,
			Content:    f.Content,
			Executable: f.Executable,
		})
	}
	return out
}
