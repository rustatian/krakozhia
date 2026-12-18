package apiclient

import (
	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func tutorialStepUploadsToProto(steps []store.TutorialStepUploadInput) ([]*pb.TutorialStepUploadInput, error) {
	out := make([]*pb.TutorialStepUploadInput, 0, len(steps))
	for i := range steps {
		st := &steps[i]
		files := make([]*pb.TutorialStepFileInput, 0, len(st.Files))
		for j := range st.Files {
			f := &st.Files[j]
			ct, err := fileChangeTypeToProto(f.ChangeType)
			if err != nil {
				return nil, err
			}
			files = append(files, &pb.TutorialStepFileInput{
				Path:          f.Path,
				ChangeType:    ct,
				Language:      f.Language,
				AddedLines:    clampInt32(f.AddedLines),
				DeletedLines:  clampInt32(f.DeletedLines),
				BeforeContent: f.BeforeContent,
				AfterContent:  f.AfterContent,
				UnifiedDiff:   f.UnifiedDiff,
			})
		}
		out = append(out, &pb.TutorialStepUploadInput{
			StepIndex: clampInt32(st.StepIndex),
			Title:     st.Title,
			CommitSha: st.CommitSHA,
			Files:     files,
		})
	}
	return out, nil
}

func tutorialStepManifestsFromProto(in []*pb.TutorialStepManifest) []store.TutorialStepManifest {
	out := make([]store.TutorialStepManifest, 0, len(in))
	for _, st := range in {
		if st == nil {
			continue
		}
		files := make([]store.TutorialFileManifest, 0, len(st.GetFiles()))
		for _, f := range st.GetFiles() {
			if f == nil {
				continue
			}
			files = append(files, store.TutorialFileManifest{
				Path:         f.GetPath(),
				ChangeType:   fileChangeTypeFromProto(f.GetChangeType()),
				Language:     f.GetLanguage(),
				LineCount:    int(f.GetLineCount()),
				AddedLines:   int(f.GetAddedLines()),
				DeletedLines: int(f.GetDeletedLines()),
			})
		}
		out = append(out, store.TutorialStepManifest{
			StepIndex: int(st.GetStepIndex()),
			Title:     st.GetTitle(),
			CommitSHA: st.GetCommitSha(),
			Files:     files,
		})
	}
	return out
}

func tutorialFilesFromProto(in []*pb.TutorialFile) []store.TutorialFile {
	out := make([]store.TutorialFile, 0, len(in))
	for _, f := range in {
		if f == nil {
			continue
		}
		out = append(out, store.TutorialFile{
			ID:            f.GetId(),
			TutorialID:    f.GetTutorialId(),
			StepIndex:     int(f.GetStepIndex()),
			Path:          f.GetPath(),
			ChangeType:    fileChangeTypeFromProto(f.GetChangeType()),
			Language:      f.GetLanguage(),
			AddedLines:    int(f.GetAddedLines()),
			DeletedLines:  int(f.GetDeletedLines()),
			BeforeContent: f.GetBeforeContent(),
			AfterContent:  f.GetAfterContent(),
			UnifiedDiff:   f.GetUnifiedDiff(),
		})
	}
	return out
}

func tutorialNotesFromProto(in []*pb.TutorialNote) []store.TutorialNote {
	out := make([]store.TutorialNote, 0, len(in))
	for _, n := range in {
		if n == nil {
			continue
		}
		out = append(out, store.TutorialNote{
			ID:         n.GetId(),
			TutorialID: n.GetTutorialId(),
			StepIndex:  int(n.GetStepIndex()),
			FilePath:   n.GetFilePath(),
			StartLine:  int(n.GetStartLine()),
			EndLine:    int(n.GetEndLine()),
			OrderIndex: int(n.GetOrderIndex()),
			Category:   tutorialNoteCategoryFromProto(n.GetCategory()),
			BodyMD:     n.GetBodyMd(),
			References: codeReferencesFromProto(n.GetReferences()),
			CreatedAt:  fromTimestamp(n.GetCreatedAt()),
		})
	}
	return out
}

func tutorialCommentThreadsFromProto(in []*pb.TutorialCommentThread) []store.TutorialCommentThread {
	out := make([]store.TutorialCommentThread, 0, len(in))
	for _, th := range in {
		if th == nil {
			continue
		}
		var root store.TutorialComment
		if r := tutorialCommentFromProto(th.GetRoot()); r != nil {
			root = *r
		}
		replies := make([]store.TutorialComment, 0, len(th.GetReplies()))
		for _, rep := range th.GetReplies() {
			if rc := tutorialCommentFromProto(rep); rc != nil {
				replies = append(replies, *rc)
			}
		}
		out = append(out, store.TutorialCommentThread{
			Root:    root,
			Replies: replies,
		})
	}
	return out
}

func tutorialDetailResponseFromProto(urlResolver func(string) string, resp *pb.GetTutorialResponse) api.TutorialDetailResponse {
	if resp == nil {
		return api.TutorialDetailResponse{}
	}
	steps := make([]store.TutorialStep, 0, len(resp.GetSteps()))
	for _, st := range resp.GetSteps() {
		steps = append(steps, tutorialStepFromProto(st))
	}
	return api.TutorialDetailResponse{
		URL:      urlResolver(resp.GetUrl()),
		Tutorial: tutorialFromProto(resp.GetTutorial()),
		Steps:    steps,
		Files:    tutorialFilesFromProto(resp.GetFiles()),
		Notes:    tutorialNotesFromProto(resp.GetNotes()),
		Comments: tutorialCommentThreadsFromProto(resp.GetComments()),
	}
}
