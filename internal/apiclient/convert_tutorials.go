package apiclient

import (
	"fmt"
	"strings"

	"google.golang.org/grpc/codes"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func tutorialStatusFromProto(st pb.TutorialStatus) string {
	switch st {
	case pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED:
		return store.TutorialStatusRequested
	case pb.TutorialStatus_TUTORIAL_STATUS_GENERATING:
		return store.TutorialStatusGenerating
	case pb.TutorialStatus_TUTORIAL_STATUS_READY:
		return store.TutorialStatusReady
	case pb.TutorialStatus_TUTORIAL_STATUS_FAILED:
		return store.TutorialStatusFailed
	case pb.TutorialStatus_TUTORIAL_STATUS_CANCELLED:
		return store.TutorialStatusCancelled
	default:
		return ""
	}
}

func tutorialStatusToProto(raw string) (pb.TutorialStatus, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED, nil
	case store.TutorialStatusRequested:
		return pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED, nil
	case store.TutorialStatusGenerating:
		return pb.TutorialStatus_TUTORIAL_STATUS_GENERATING, nil
	case store.TutorialStatusReady:
		return pb.TutorialStatus_TUTORIAL_STATUS_READY, nil
	case store.TutorialStatusFailed:
		return pb.TutorialStatus_TUTORIAL_STATUS_FAILED, nil
	case store.TutorialStatusCancelled:
		return pb.TutorialStatus_TUTORIAL_STATUS_CANCELLED, nil
	default:
		return pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid tutorial status %q", raw),
		}
	}
}

func tutorialStatusFilterToProto(raw string) (pb.TutorialStatus, bool, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED, false, nil
	case "all":
		return pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED, true, nil
	case store.TutorialStatusRequested:
		return pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED, false, nil
	case store.TutorialStatusGenerating:
		return pb.TutorialStatus_TUTORIAL_STATUS_GENERATING, false, nil
	case store.TutorialStatusReady:
		return pb.TutorialStatus_TUTORIAL_STATUS_READY, false, nil
	case store.TutorialStatusFailed:
		return pb.TutorialStatus_TUTORIAL_STATUS_FAILED, false, nil
	case store.TutorialStatusCancelled:
		return pb.TutorialStatus_TUTORIAL_STATUS_CANCELLED, false, nil
	default:
		return pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED, false, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid tutorial status %q", raw),
		}
	}
}

func tutorialNoteCategoryFromProto(c pb.TutorialNoteCategory) string {
	switch c {
	case pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_WHY:
		return store.TutorialNoteCategoryWhy
	case pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_INVARIANT:
		return store.TutorialNoteCategoryInvariant
	case pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_GOTCHA:
		return store.TutorialNoteCategoryGotcha
	case pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_SKIP_RISK:
		return store.TutorialNoteCategorySkipRisk
	default:
		return ""
	}
}

func tutorialVisualKindFromProto(k pb.TutorialVisualKind) string {
	switch k {
	case pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_DIAGRAM:
		return store.TutorialVisualKindDiagram
	case pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_COMPARISON:
		return store.TutorialVisualKindComparison
	case pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_EXPLORER:
		return store.TutorialVisualKindExplorer
	default:
		return ""
	}
}

func tutorialExplorerModeFromProto(m pb.TutorialExplorerMode) string {
	switch m {
	case pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_LAYOUT:
		return store.TutorialExplorerModeLayout
	case pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_MATRIX:
		return store.TutorialExplorerModeMatrix
	case pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_PRESETS:
		return store.TutorialExplorerModePresets
	default:
		return ""
	}
}

func tutorialCalloutKindFromProto(k pb.TutorialCalloutKind) string {
	switch k {
	case pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_BREAKS_IF_SKIPPED:
		return store.TutorialCalloutKindBreaksIfSkipped
	case pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_INVARIANT:
		return store.TutorialCalloutKindInvariant
	case pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_GOTCHA:
		return store.TutorialCalloutKindGotcha
	case pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_TIP:
		return store.TutorialCalloutKindTip
	default:
		return ""
	}
}

func workerPresenceFromProto(st pb.WorkerPresenceStatus) string {
	switch st {
	case pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_ONLINE:
		return api.WorkerStatusOnline
	case pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_REPLYING:
		return api.WorkerStatusReplying
	case pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_OFFLINE:
		return api.WorkerStatusOffline
	default:
		return ""
	}
}

func tutorialFromProto(t *pb.Tutorial) store.Tutorial {
	if t == nil {
		return store.Tutorial{}
	}
	var scope store.TutorialScope
	if s := t.GetScope(); s != nil {
		for _, inc := range s.GetIncluded() {
			if inc == nil {
				continue
			}
			scope.Included = append(scope.Included, store.TutorialScopeItem{
				Title:   inc.GetTitle(),
				Summary: inc.GetSummary(),
				Files:   inc.GetFiles(),
			})
		}
		for _, om := range s.GetOmitted() {
			if om == nil {
				continue
			}
			scope.Omitted = append(scope.Omitted, store.TutorialOmittedItem{
				Title:           om.GetTitle(),
				Reason:          om.GetReason(),
				ReviewFilePath:  om.GetReviewFilePath(),
				ReviewStartLine: int(om.GetReviewStartLine()),
				ReviewEndLine:   int(om.GetReviewEndLine()),
				Snippet:         om.GetSnippet(),
			})
		}
	}
	sources := make([]store.TutorialSourceGroup, 0, len(t.GetSources()))
	for _, g := range t.GetSources() {
		if g == nil {
			continue
		}
		links := make([]store.TutorialSourceLink, 0, len(g.GetLinks()))
		for _, lnk := range g.GetLinks() {
			if lnk == nil {
				continue
			}
			links = append(links, store.TutorialSourceLink{
				Title: lnk.GetTitle(),
				URL:   lnk.GetUrl(),
				Note:  lnk.GetNote(),
			})
		}
		sources = append(sources, store.TutorialSourceGroup{
			Group: g.GetGroup(),
			Links: links,
		})
	}
	return store.Tutorial{
		ID:                   t.GetId(),
		ReviewID:             t.ReviewId,
		Project:              t.GetProject(),
		Title:                t.GetTitle(),
		Subtitle:             t.GetSubtitle(),
		Language:             t.GetLanguage(),
		FocusPrompt:          t.GetFocusPrompt(),
		Status:               tutorialStatusFromProto(t.GetStatus()),
		StatusMessage:        t.GetStatusMessage(),
		ErrorMessage:         t.GetErrorMessage(),
		OverviewMD:           t.GetOverviewMd(),
		Scope:                scope,
		Diagram:              reviewDiagramFromProto(t.GetDiagram()),
		Sources:              sources,
		SourceAgent:          t.GetSourceAgent(),
		SourceConversationID: t.GetSourceConversationId(),
		WorkerID:             t.GetWorkerId(),
		ClaimToken:           t.GetClaimToken(),
		HeartbeatAt:          fromTimestampPtr(t.GetHeartbeatAt()),
		CreatedAt:            fromTimestamp(t.GetCreatedAt()),
		UpdatedAt:            fromTimestamp(t.GetUpdatedAt()),
	}
}

func tutorialSummaryFromProto(urlResolver func(string) string, s *pb.TutorialSummary) api.TutorialSummaryResponse {
	if s == nil {
		return api.TutorialSummaryResponse{}
	}
	return api.TutorialSummaryResponse{
		URL:                urlResolver(s.GetUrl()),
		Tutorial:           tutorialFromProto(s.GetTutorial()),
		StepCount:          int(s.GetStepCount()),
		CompletedStepCount: int(s.GetCompletedStepCount()),
		OpenCommentCount:   int(s.GetOpenCommentCount()),
	}
}

func tutorialStepFromProto(st *pb.TutorialStep) store.TutorialStep {
	if st == nil {
		return store.TutorialStep{}
	}
	visuals := make([]store.TutorialVisual, 0, len(st.GetVisuals()))
	for _, v := range st.GetVisuals() {
		if v == nil {
			continue
		}
		cards := make([]store.TutorialComparisonCard, 0, len(v.GetCards()))
		for _, c := range v.GetCards() {
			if c == nil {
				continue
			}
			cards = append(cards, store.TutorialComparisonCard{
				Title:   c.GetTitle(),
				Tone:    c.GetTone(),
				Summary: c.GetSummary(),
				Points:  c.GetPoints(),
			})
		}
		var explorer *store.TutorialExplorer
		if ex := v.GetExplorer(); ex != nil {
			items := make([]store.TutorialExplorerItem, 0, len(ex.GetItems()))
			for _, it := range ex.GetItems() {
				if it == nil {
					continue
				}
				items = append(items, store.TutorialExplorerItem{
					ID:       it.GetId(),
					Label:    it.GetLabel(),
					Meta:     it.GetMeta(),
					Tone:     it.GetTone(),
					DetailMD: it.GetDetailMd(),
					Steps:    it.GetSteps(),
				})
			}
			explorer = &store.TutorialExplorer{
				Mode:   tutorialExplorerModeFromProto(ex.GetMode()),
				Prompt: ex.GetPrompt(),
				Items:  items,
			}
		}
		visuals = append(visuals, store.TutorialVisual{
			Kind:     tutorialVisualKindFromProto(v.GetKind()),
			Title:    v.GetTitle(),
			Subtitle: v.GetSubtitle(),
			Diagram:  reviewDiagramFromProto(v.GetDiagram()),
			Cards:    cards,
			Explorer: explorer,
		})
	}
	sections := make([]store.TutorialSection, 0, len(st.GetSections()))
	for _, sec := range st.GetSections() {
		if sec == nil {
			continue
		}
		callouts := make([]store.TutorialCallout, 0, len(sec.GetCallouts()))
		for _, cal := range sec.GetCallouts() {
			if cal == nil {
				continue
			}
			callouts = append(callouts, store.TutorialCallout{
				Kind:   tutorialCalloutKindFromProto(cal.GetKind()),
				Title:  cal.GetTitle(),
				BodyMD: cal.GetBodyMd(),
			})
		}
		sections = append(sections, store.TutorialSection{
			ID:        sec.GetId(),
			Title:     sec.GetTitle(),
			FilePath:  sec.GetFilePath(),
			StartLine: int(sec.GetStartLine()),
			EndLine:   int(sec.GetEndLine()),
			IntroMD:   sec.GetIntroMd(),
			AfterMD:   sec.GetAfterMd(),
			HintMD:    sec.GetHintMd(),
			Command:   sec.GetCommand(),
			Callouts:  callouts,
		})
	}
	checks := make([]store.TutorialCheck, 0, len(st.GetChecks()))
	for _, ch := range st.GetChecks() {
		if ch == nil {
			continue
		}
		checks = append(checks, store.TutorialCheck{
			Command:       ch.GetCommand(),
			Passed:        ch.GetPassed(),
			OutputExcerpt: ch.GetOutputExcerpt(),
		})
	}
	return store.TutorialStep{
		ID:         st.GetId(),
		TutorialID: st.GetTutorialId(),
		StepIndex:  int(st.GetStepIndex()),
		Title:      st.GetTitle(),
		SummaryMD:  st.GetSummaryMd(),
		CommitSHA:  st.GetCommitSha(),
		Completed:  st.GetCompleted(),
		Visuals:    visuals,
		Sections:   sections,
		Checks:     checks,
		CreatedAt:  fromTimestamp(st.GetCreatedAt()),
	}
}

func tutorialCommentFromProto(c *pb.TutorialComment) *store.TutorialComment {
	if c == nil {
		return nil
	}
	return &store.TutorialComment{
		ID:          c.GetId(),
		TutorialID:  c.GetTutorialId(),
		StepIndex:   int(c.GetStepIndex()),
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

func tutorialEventFromProto(ev *pb.TutorialEvent) api.TutorialEvent {
	if ev == nil {
		return api.TutorialEvent{}
	}
	status := tutorialStatusFromProto(ev.GetStatus())
	if ev.GetEvent() == "comment.status" {
		status = commentStatusFromProto(ev.GetCommentStatus())
	}
	var stepIdx *int
	if ev.StepIndex != nil {
		stepIdx = new(int(ev.GetStepIndex()))
	}
	return api.TutorialEvent{
		Event:             ev.GetEvent(),
		TutorialID:        ev.GetTutorialId(),
		ReviewID:          ev.ReviewId,
		Project:           ev.GetProject(),
		Status:            status,
		StatusMessage:     ev.GetStatusMessage(),
		ErrorMessage:      ev.GetErrorMessage(),
		StepIndex:         stepIdx,
		Completed:         ev.Completed,
		Comment:           tutorialCommentFromProto(ev.GetComment()),
		WorkerStatus:      workerPresenceFromProto(ev.GetWorkerStatus()),
		Workers:           int(ev.GetWorkers()),
		ReplyingCommentID: ev.GetReplyingCommentId(),
		AfterComment:      ev.GetNextAfterComment(),
	}
}
