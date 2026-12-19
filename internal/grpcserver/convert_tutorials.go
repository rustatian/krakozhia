package grpcserver

import (
	"context"
	"fmt"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/tutorialsvc"
)

func tutorialStatusToProto(raw string) pb.TutorialStatus {
	switch raw {
	case store.TutorialStatusRequested:
		return pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED
	case store.TutorialStatusGenerating:
		return pb.TutorialStatus_TUTORIAL_STATUS_GENERATING
	case store.TutorialStatusReady:
		return pb.TutorialStatus_TUTORIAL_STATUS_READY
	case store.TutorialStatusFailed:
		return pb.TutorialStatus_TUTORIAL_STATUS_FAILED
	case store.TutorialStatusCancelled:
		return pb.TutorialStatus_TUTORIAL_STATUS_CANCELLED
	default:
		return pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED
	}
}

func tutorialStatusFromProto(st pb.TutorialStatus) (string, error) {
	switch st {
	case pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED:
		return "", nil
	case pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED:
		return store.TutorialStatusRequested, nil
	case pb.TutorialStatus_TUTORIAL_STATUS_GENERATING:
		return store.TutorialStatusGenerating, nil
	case pb.TutorialStatus_TUTORIAL_STATUS_READY:
		return store.TutorialStatusReady, nil
	case pb.TutorialStatus_TUTORIAL_STATUS_FAILED:
		return store.TutorialStatusFailed, nil
	case pb.TutorialStatus_TUTORIAL_STATUS_CANCELLED:
		return store.TutorialStatusCancelled, nil
	default:
		return "", fmt.Errorf("%w: invalid tutorial status %d", store.ErrInvalidInput, st)
	}
}

func tutorialNoteCategoryToProto(raw string) pb.TutorialNoteCategory {
	switch raw {
	case store.TutorialNoteCategoryWhy:
		return pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_WHY
	case store.TutorialNoteCategoryInvariant:
		return pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_INVARIANT
	case store.TutorialNoteCategoryGotcha:
		return pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_GOTCHA
	case store.TutorialNoteCategorySkipRisk:
		return pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_SKIP_RISK
	default:
		return pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_UNSPECIFIED
	}
}

func tutorialVisualKindToProto(raw string) pb.TutorialVisualKind {
	switch raw {
	case store.TutorialVisualKindDiagram:
		return pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_DIAGRAM
	case store.TutorialVisualKindComparison:
		return pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_COMPARISON
	case store.TutorialVisualKindExplorer:
		return pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_EXPLORER
	default:
		return pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_UNSPECIFIED
	}
}

func tutorialExplorerModeToProto(raw string) pb.TutorialExplorerMode {
	switch raw {
	case store.TutorialExplorerModeLayout:
		return pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_LAYOUT
	case store.TutorialExplorerModeMatrix:
		return pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_MATRIX
	case store.TutorialExplorerModePresets:
		return pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_PRESETS
	default:
		return pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_UNSPECIFIED
	}
}

func tutorialCalloutKindToProto(raw string) pb.TutorialCalloutKind {
	switch raw {
	case store.TutorialCalloutKindBreaksIfSkipped:
		return pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_BREAKS_IF_SKIPPED
	case store.TutorialCalloutKindInvariant:
		return pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_INVARIANT
	case store.TutorialCalloutKindGotcha:
		return pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_GOTCHA
	case store.TutorialCalloutKindTip:
		return pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_TIP
	default:
		return pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_UNSPECIFIED
	}
}

func workerPresenceToProto(raw string) pb.WorkerPresenceStatus {
	switch raw {
	case api.WorkerStatusOnline:
		return pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_ONLINE
	case api.WorkerStatusReplying:
		return pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_REPLYING
	case api.WorkerStatusOffline:
		return pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_OFFLINE
	default:
		return pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_UNSPECIFIED
	}
}

func tutorialToProto(t *store.Tutorial) *pb.Tutorial {
	if t == nil {
		return nil
	}
	inc := make([]*pb.TutorialScopeItem, 0, len(t.Scope.Included))
	for i := range t.Scope.Included {
		item := &t.Scope.Included[i]
		inc = append(inc, &pb.TutorialScopeItem{
			Title:   item.Title,
			Summary: item.Summary,
			Files:   item.Files,
		})
	}
	omitted := make([]*pb.TutorialOmittedItem, 0, len(t.Scope.Omitted))
	for i := range t.Scope.Omitted {
		item := &t.Scope.Omitted[i]
		omitted = append(omitted, &pb.TutorialOmittedItem{
			Title:           item.Title,
			Reason:          item.Reason,
			ReviewFilePath:  item.ReviewFilePath,
			ReviewStartLine: clampInt32(item.ReviewStartLine),
			ReviewEndLine:   clampInt32(item.ReviewEndLine),
			Snippet:         item.Snippet,
		})
	}
	var scope *pb.TutorialScope
	if len(inc) > 0 || len(omitted) > 0 {
		scope = &pb.TutorialScope{
			Included: inc,
			Omitted:  omitted,
		}
	}
	sources := make([]*pb.TutorialSourceGroup, 0, len(t.Sources))
	for i := range t.Sources {
		grp := &t.Sources[i]
		links := make([]*pb.TutorialSourceLink, 0, len(grp.Links))
		for j := range grp.Links {
			lnk := &grp.Links[j]
			links = append(links, &pb.TutorialSourceLink{
				Title: lnk.Title,
				Url:   lnk.URL,
				Note:  lnk.Note,
			})
		}
		sources = append(sources, &pb.TutorialSourceGroup{
			Group: grp.Group,
			Links: links,
		})
	}
	return &pb.Tutorial{
		Id:                   t.ID,
		ReviewId:             t.ReviewID,
		Project:              t.Project,
		Title:                t.Title,
		Subtitle:             t.Subtitle,
		Language:             t.Language,
		FocusPrompt:          t.FocusPrompt,
		Status:               tutorialStatusToProto(t.Status),
		StatusMessage:        t.StatusMessage,
		ErrorMessage:         t.ErrorMessage,
		OverviewMd:           t.OverviewMD,
		Scope:                scope,
		Diagram:              reviewDiagramToProto(t.Diagram),
		Sources:              sources,
		SourceAgent:          t.SourceAgent,
		SourceConversationId: t.SourceConversationID,
		WorkerId:             t.WorkerID,
		ClaimToken:           t.ClaimToken,
		HeartbeatAt:          toTimestampPtr(t.HeartbeatAt),
		CreatedAt:            toTimestamp(t.CreatedAt),
		UpdatedAt:            toTimestamp(t.UpdatedAt),
	}
}

func tutorialSummaryToProto(url string, ts *store.TutorialSummary) *pb.TutorialSummary {
	return &pb.TutorialSummary{
		Url:                url,
		Tutorial:           tutorialToProto(&ts.Tutorial),
		StepCount:          clampInt32(ts.StepCount),
		CompletedStepCount: clampInt32(ts.CompletedStepCount),
		OpenCommentCount:   clampInt32(ts.OpenCommentCount),
	}
}

func tutorialVisualsToProto(in []store.TutorialVisual) []*pb.TutorialVisual {
	out := make([]*pb.TutorialVisual, 0, len(in))
	for i := range in {
		v := &in[i]
		cards := make([]*pb.TutorialComparisonCard, 0, len(v.Cards))
		for j := range v.Cards {
			c := &v.Cards[j]
			cards = append(cards, &pb.TutorialComparisonCard{
				Title:   c.Title,
				Tone:    c.Tone,
				Summary: c.Summary,
				Points:  c.Points,
			})
		}
		var explorer *pb.TutorialExplorer
		if v.Explorer != nil {
			items := make([]*pb.TutorialExplorerItem, 0, len(v.Explorer.Items))
			for j := range v.Explorer.Items {
				it := &v.Explorer.Items[j]
				items = append(items, &pb.TutorialExplorerItem{
					Id:       it.ID,
					Label:    it.Label,
					Meta:     it.Meta,
					Tone:     it.Tone,
					DetailMd: it.DetailMD,
					Steps:    it.Steps,
				})
			}
			explorer = &pb.TutorialExplorer{
				Mode:   tutorialExplorerModeToProto(v.Explorer.Mode),
				Prompt: v.Explorer.Prompt,
				Items:  items,
			}
		}
		out = append(out, &pb.TutorialVisual{
			Kind:     tutorialVisualKindToProto(v.Kind),
			Title:    v.Title,
			Subtitle: v.Subtitle,
			Diagram:  reviewDiagramToProto(v.Diagram),
			Cards:    cards,
			Explorer: explorer,
		})
	}
	return out
}

func tutorialStepToProto(st *store.TutorialStep) *pb.TutorialStep {
	if st == nil {
		return nil
	}
	sections := make([]*pb.TutorialSection, 0, len(st.Sections))
	for i := range st.Sections {
		sec := &st.Sections[i]
		callouts := make([]*pb.TutorialCallout, 0, len(sec.Callouts))
		for j := range sec.Callouts {
			cal := &sec.Callouts[j]
			callouts = append(callouts, &pb.TutorialCallout{
				Kind:   tutorialCalloutKindToProto(cal.Kind),
				Title:  cal.Title,
				BodyMd: cal.BodyMD,
			})
		}
		sections = append(sections, &pb.TutorialSection{
			Id:        sec.ID,
			Title:     sec.Title,
			FilePath:  sec.FilePath,
			StartLine: clampInt32(sec.StartLine),
			EndLine:   clampInt32(sec.EndLine),
			IntroMd:   sec.IntroMD,
			AfterMd:   sec.AfterMD,
			HintMd:    sec.HintMD,
			Command:   sec.Command,
			Callouts:  callouts,
		})
	}
	checks := make([]*pb.TutorialCheck, 0, len(st.Checks))
	for i := range st.Checks {
		ch := &st.Checks[i]
		checks = append(checks, &pb.TutorialCheck{
			Command:       ch.Command,
			Passed:        ch.Passed,
			OutputExcerpt: ch.OutputExcerpt,
		})
	}
	return &pb.TutorialStep{
		Id:         st.ID,
		TutorialId: st.TutorialID,
		StepIndex:  clampInt32(st.StepIndex),
		Title:      st.Title,
		SummaryMd:  st.SummaryMD,
		CommitSha:  st.CommitSHA,
		Completed:  st.Completed,
		Visuals:    tutorialVisualsToProto(st.Visuals),
		Sections:   sections,
		Checks:     checks,
		CreatedAt:  toTimestamp(st.CreatedAt),
	}
}

func tutorialFilesToProto(files []store.TutorialFile) []*pb.TutorialFile {
	out := make([]*pb.TutorialFile, 0, len(files))
	for i := range files {
		f := &files[i]
		out = append(out, &pb.TutorialFile{
			Id:            f.ID,
			TutorialId:    f.TutorialID,
			StepIndex:     clampInt32(f.StepIndex),
			Path:          f.Path,
			ChangeType:    fileChangeTypeToProto(f.ChangeType),
			Language:      f.Language,
			AddedLines:    clampInt32(f.AddedLines),
			DeletedLines:  clampInt32(f.DeletedLines),
			BeforeContent: f.BeforeContent,
			AfterContent:  f.AfterContent,
			UnifiedDiff:   f.UnifiedDiff,
		})
	}
	return out
}

func tutorialFilesMetaToProto(files []store.TutorialFileMeta) []*pb.TutorialFileMeta {
	out := make([]*pb.TutorialFileMeta, 0, len(files))
	for i := range files {
		f := &files[i]
		out = append(out, &pb.TutorialFileMeta{
			Id:           f.ID,
			TutorialId:   f.TutorialID,
			StepIndex:    clampInt32(f.StepIndex),
			Path:         f.Path,
			ChangeType:   fileChangeTypeToProto(f.ChangeType),
			Language:     f.Language,
			AddedLines:   clampInt32(f.AddedLines),
			DeletedLines: clampInt32(f.DeletedLines),
		})
	}
	return out
}

func tutorialNotesToProto(notes []store.TutorialNote) []*pb.TutorialNote {
	out := make([]*pb.TutorialNote, 0, len(notes))
	for i := range notes {
		n := &notes[i]
		out = append(out, &pb.TutorialNote{
			Id:         n.ID,
			TutorialId: n.TutorialID,
			StepIndex:  clampInt32(n.StepIndex),
			FilePath:   n.FilePath,
			StartLine:  clampInt32(n.StartLine),
			EndLine:    clampInt32(n.EndLine),
			OrderIndex: clampInt32(n.OrderIndex),
			Category:   tutorialNoteCategoryToProto(n.Category),
			BodyMd:     n.BodyMD,
			References: codeReferencesToProto(n.References),
			CreatedAt:  toTimestamp(n.CreatedAt),
		})
	}
	return out
}

func tutorialCommentToProto(c *store.TutorialComment) *pb.TutorialComment {
	if c == nil {
		return nil
	}
	return &pb.TutorialComment{
		Id:          c.ID,
		TutorialId:  c.TutorialID,
		StepIndex:   clampInt32(c.StepIndex),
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

func tutorialCommentThreadsToProto(threads []store.TutorialCommentThread) []*pb.TutorialCommentThread {
	out := make([]*pb.TutorialCommentThread, 0, len(threads))
	for i := range threads {
		th := &threads[i]
		replies := make([]*pb.TutorialComment, 0, len(th.Replies))
		for j := range th.Replies {
			replies = append(replies, tutorialCommentToProto(&th.Replies[j]))
		}
		out = append(out, &pb.TutorialCommentThread{
			Root:    tutorialCommentToProto(&th.Root),
			Replies: replies,
		})
	}
	return out
}

func tutorialStepUploadsFromProto(steps []*pb.TutorialStepUploadInput) ([]store.TutorialStepUploadInput, error) {
	out := make([]store.TutorialStepUploadInput, 0, len(steps))
	for _, st := range steps {
		if st == nil {
			continue
		}
		files := make([]store.TutorialStepFileInput, 0, len(st.GetFiles()))
		for _, f := range st.GetFiles() {
			if f == nil {
				continue
			}
			ct, err := fileChangeTypeFromProto(f.GetChangeType())
			if err != nil {
				return nil, err
			}
			files = append(files, store.TutorialStepFileInput{
				Path:          f.GetPath(),
				ChangeType:    ct,
				Language:      f.GetLanguage(),
				AddedLines:    int(f.GetAddedLines()),
				DeletedLines:  int(f.GetDeletedLines()),
				BeforeContent: f.GetBeforeContent(),
				AfterContent:  f.GetAfterContent(),
				UnifiedDiff:   f.GetUnifiedDiff(),
			})
		}
		out = append(out, store.TutorialStepUploadInput{
			StepIndex: int(st.GetStepIndex()),
			Title:     st.GetTitle(),
			CommitSHA: st.GetCommitSha(),
			Files:     files,
		})
	}
	return out, nil
}

func tutorialStepManifestsToProto(steps []store.TutorialStepManifest) []*pb.TutorialStepManifest {
	out := make([]*pb.TutorialStepManifest, 0, len(steps))
	for i := range steps {
		st := &steps[i]
		files := make([]*pb.TutorialFileManifest, 0, len(st.Files))
		for j := range st.Files {
			f := &st.Files[j]
			files = append(files, &pb.TutorialFileManifest{
				Path:         f.Path,
				ChangeType:   fileChangeTypeToProto(f.ChangeType),
				Language:     f.Language,
				LineCount:    clampInt32(f.LineCount),
				AddedLines:   clampInt32(f.AddedLines),
				DeletedLines: clampInt32(f.DeletedLines),
			})
		}
		out = append(out, &pb.TutorialStepManifest{
			StepIndex: clampInt32(st.StepIndex),
			Title:     st.Title,
			CommitSha: st.CommitSHA,
			Files:     files,
		})
	}
	return out
}

func tutorialEventToProto(ctx context.Context, svc *tutorialsvc.Service, ev *api.TutorialEvent) *pb.TutorialEvent {
	var stepIdx *int32
	if ev.StepIndex != nil {
		stepIdx = new(clampInt32(*ev.StepIndex))
	}
	var tutStatus pb.TutorialStatus
	var commentStatus pb.CommentStatus
	switch ev.Event {
	case "comment.status", "comment.replied":
		commentStatus = commentStatusToProto(ev.Status)
	default:
		tutStatus = tutorialStatusToProto(ev.Status)
	}
	var summary *pb.TutorialSummary
	if ev.TutorialSummary != nil {
		var tutURL string
		if svc != nil {
			tutURL = svc.TutorialURL(ctx, ev.TutorialSummary.ID)
		}
		summary = tutorialSummaryToProto(tutURL, ev.TutorialSummary)
	}
	return &pb.TutorialEvent{
		Event:             ev.Event,
		TutorialId:        ev.TutorialID,
		ReviewId:          ev.ReviewID,
		Project:           ev.Project,
		Status:            tutStatus,
		StatusMessage:     ev.StatusMessage,
		ErrorMessage:      ev.ErrorMessage,
		StepIndex:         stepIdx,
		Completed:         ev.Completed,
		Comment:           tutorialCommentToProto(ev.Comment),
		WorkerStatus:      workerPresenceToProto(ev.WorkerStatus),
		Workers:           clampInt32(ev.Workers),
		ReplyingCommentId: ev.ReplyingCommentID,
		NextAfterComment:  ev.AfterComment,
		CommentStatus:     commentStatus,
		TutorialSummary:   summary,
	}
}
