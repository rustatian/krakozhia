package grpcserver

import (
	"fmt"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func searchFormFromProto(f pb.SearchForm) (string, error) {
	switch f {
	case pb.SearchForm_SEARCH_FORM_UNSPECIFIED, pb.SearchForm_SEARCH_FORM_HYBRID:
		return store.FormHybrid, nil
	case pb.SearchForm_SEARCH_FORM_VECTOR:
		return store.FormVector, nil
	case pb.SearchForm_SEARCH_FORM_TEXT:
		return store.FormText, nil
	default:
		return "", fmt.Errorf("%w: invalid search form %d", store.ErrInvalidInput, f)
	}
}

func recordKindFromProto(k pb.RecordKind) (string, error) {
	switch k {
	case pb.RecordKind_RECORD_KIND_UNSPECIFIED:
		return "", nil
	case pb.RecordKind_RECORD_KIND_DOC:
		return "doc", nil
	case pb.RecordKind_RECORD_KIND_NOTE:
		return "note", nil
	case pb.RecordKind_RECORD_KIND_GITHUB:
		return "github", nil
	case pb.RecordKind_RECORD_KIND_LEARNING:
		return "learning", nil
	case pb.RecordKind_RECORD_KIND_RESOURCE:
		return "resource", nil
	default:
		return "", fmt.Errorf("%w: invalid record kind %d", store.ErrInvalidInput, k)
	}
}

func searchHitToProto(h *store.SearchHit) *pb.SearchHit {
	related := make([]*pb.RelatedRef, 0, len(h.Related))
	for _, r := range h.Related {
		related = append(related, &pb.RelatedRef{
			Kind:      r.Kind,
			Id:        r.ID,
			Relation:  r.Relation,
			Direction: r.Direction,
			Title:     r.Title,
			Note:      r.Note,
		})
	}
	return &pb.SearchHit{
		Kind:         h.Kind,
		Id:           h.ID,
		DocumentId:   h.DocumentID,
		Project:      h.Project,
		Type:         h.Type,
		State:        h.State,
		Title:        h.Title,
		HeadingPath:  h.HeadingPath,
		Description:  h.Description,
		Snippet:      h.Snippet,
		Url:          h.URL,
		SupersededBy: h.SupersededBy,
		Related:      related,
		UpdatedAt:    toTimestamp(h.UpdatedAt),
		Distance:     h.Distance,
		TextScore:    h.TextScore,
		RerankScore:  h.RerankScore,
		Score:        h.Score,
	}
}

func relatedRecordToProto(r *store.RelatedRecord) *pb.RelatedRecord {
	return &pb.RelatedRecord{
		Kind:      r.Kind,
		Id:        r.ID,
		Project:   r.Project,
		Type:      r.Type,
		State:     r.State,
		Title:     r.Title,
		Relation:  r.Relation,
		Direction: r.Direction,
		Depth:     clampInt32(r.Depth),
		Note:      r.Note,
		Distance:  r.Distance,
		Url:       r.URL,
	}
}

func documentToProto(d *store.Document) *pb.Document {
	if d == nil {
		return nil
	}
	return &pb.Document{
		Id:              d.ID,
		Project:         d.Project,
		Name:            d.Name,
		DocType:         d.DocType,
		Title:           d.Title,
		Summary:         d.Summary,
		Tags:            d.Tags,
		CurrentRevision: clampInt32(d.CurrentRevision),
		Revision:        clampInt32(d.Revision),
		ContentMd:       d.ContentMD,
		SourceAgent:     d.SourceAgent,
		CreatedAt:       toTimestamp(d.CreatedAt),
		UpdatedAt:       toTimestamp(d.UpdatedAt),
	}
}

func chunkToProto(c *store.Chunk) *pb.Chunk {
	if c == nil {
		return nil
	}
	return &pb.Chunk{
		Id:           c.ID,
		DocumentId:   c.DocumentID,
		SectionIndex: clampInt32(c.SectionIndex),
		HeadingPath:  c.HeadingPath,
		Content:      c.Content,
		UpdatedAt:    toTimestamp(c.UpdatedAt),
	}
}

func noteToProto(n *store.Note) *pb.Note {
	return &pb.Note{
		Id:          n.ID,
		Project:     n.Project,
		NoteType:    n.NoteType,
		Name:        n.Name,
		Description: n.Description,
		Summary:     n.Summary,
		Tags:        n.Tags,
		Content:     n.Content,
		ContentHash: n.ContentHash,
		SourceAgent: n.SourceAgent,
		UpdatedAt:   toTimestamp(n.UpdatedAt),
	}
}

func saveNoteRequestFromProto(req *pb.SaveNoteRequest) api.SaveNoteRequest {
	return api.SaveNoteRequest{
		ID:          req.GetId(),
		Project:     req.GetProject(),
		NoteType:    req.GetNoteType(),
		Name:        req.GetName(),
		Description: req.GetDescription(),
		Content:     req.GetContent(),
		SourceAgent: req.GetSourceAgent(),
		UpdatedAt:   fromTimestampPtr(req.GetUpdatedAt()),
	}
}

func benchmarkStatusToProto(raw string) pb.BenchmarkStatus {
	switch raw {
	case "baseline":
		return pb.BenchmarkStatus_BENCHMARK_STATUS_BASELINE
	case "kept":
		return pb.BenchmarkStatus_BENCHMARK_STATUS_KEPT
	case "reverted":
		return pb.BenchmarkStatus_BENCHMARK_STATUS_REVERTED
	case "info":
		return pb.BenchmarkStatus_BENCHMARK_STATUS_INFO
	default:
		return pb.BenchmarkStatus_BENCHMARK_STATUS_UNSPECIFIED
	}
}

func benchmarkStatusFromProto(st pb.BenchmarkStatus) (string, error) {
	switch st {
	case pb.BenchmarkStatus_BENCHMARK_STATUS_UNSPECIFIED:
		return "", nil
	case pb.BenchmarkStatus_BENCHMARK_STATUS_BASELINE:
		return "baseline", nil
	case pb.BenchmarkStatus_BENCHMARK_STATUS_KEPT:
		return "kept", nil
	case pb.BenchmarkStatus_BENCHMARK_STATUS_REVERTED:
		return "reverted", nil
	case pb.BenchmarkStatus_BENCHMARK_STATUS_INFO:
		return "info", nil
	default:
		return "", fmt.Errorf("%w: invalid benchmark status %d", store.ErrInvalidInput, st)
	}
}

func benchmarkToProto(b *store.Benchmark) *pb.Benchmark {
	return &pb.Benchmark{
		Id:          b.ID,
		Project:     b.Project,
		Suite:       b.Suite,
		Metric:      b.Metric,
		Value:       b.Value,
		Unit:        b.Unit,
		BaselineId:  b.BaselineID,
		DeltaPct:    b.DeltaPct,
		GitCommit:   b.GitCommit,
		Branch:      b.Branch,
		Environment: b.Environment,
		Status:      benchmarkStatusToProto(b.Status),
		Notes:       b.Notes,
		DocumentId:  b.DocumentID,
		SourceAgent: b.SourceAgent,
		RecordedAt:  toTimestamp(b.RecordedAt),
	}
}

func globalInstructionsToProto(gi *store.GlobalInstructions) *pb.GlobalInstructions {
	if gi == nil {
		return nil
	}
	return &pb.GlobalInstructions{
		Revision:    clampInt32(gi.Revision),
		ContentMd:   gi.ContentMD,
		ContentHash: gi.ContentHash,
		SourceAgent: gi.SourceAgent,
		CreatedAt:   toTimestamp(gi.CreatedAt),
	}
}

func learningCategoryToProto(raw string) pb.LearningCategory {
	switch raw {
	case "style":
		return pb.LearningCategory_LEARNING_CATEGORY_STYLE
	case "discussion":
		return pb.LearningCategory_LEARNING_CATEGORY_DISCUSSION
	case "workflow":
		return pb.LearningCategory_LEARNING_CATEGORY_WORKFLOW
	case "engineering":
		return pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING
	case "communication":
		return pb.LearningCategory_LEARNING_CATEGORY_COMMUNICATION
	default:
		return pb.LearningCategory_LEARNING_CATEGORY_UNSPECIFIED
	}
}

func learningCategoryFromProto(c pb.LearningCategory) (string, error) {
	switch c {
	case pb.LearningCategory_LEARNING_CATEGORY_UNSPECIFIED:
		return "", nil
	case pb.LearningCategory_LEARNING_CATEGORY_STYLE:
		return "style", nil
	case pb.LearningCategory_LEARNING_CATEGORY_DISCUSSION:
		return "discussion", nil
	case pb.LearningCategory_LEARNING_CATEGORY_WORKFLOW:
		return "workflow", nil
	case pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING:
		return "engineering", nil
	case pb.LearningCategory_LEARNING_CATEGORY_COMMUNICATION:
		return "communication", nil
	default:
		return "", fmt.Errorf("%w: invalid learning category %d", store.ErrInvalidInput, c)
	}
}

func learningStatusToProto(st store.LearningStatus) pb.LearningStatus {
	switch st {
	case store.LearningStatusActive:
		return pb.LearningStatus_LEARNING_STATUS_ACTIVE
	case store.LearningStatusCandidate:
		return pb.LearningStatus_LEARNING_STATUS_CANDIDATE
	case store.LearningStatusPromoted:
		return pb.LearningStatus_LEARNING_STATUS_PROMOTED
	case store.LearningStatusArchived:
		return pb.LearningStatus_LEARNING_STATUS_ARCHIVED
	case store.LearningStatusRejected:
		return pb.LearningStatus_LEARNING_STATUS_REJECTED
	default:
		return pb.LearningStatus_LEARNING_STATUS_UNSPECIFIED
	}
}

func learningStatusFromProto(st pb.LearningStatus) (store.LearningStatus, error) {
	switch st {
	case pb.LearningStatus_LEARNING_STATUS_UNSPECIFIED:
		return "", nil
	case pb.LearningStatus_LEARNING_STATUS_ACTIVE:
		return store.LearningStatusActive, nil
	case pb.LearningStatus_LEARNING_STATUS_CANDIDATE:
		return store.LearningStatusCandidate, nil
	case pb.LearningStatus_LEARNING_STATUS_PROMOTED:
		return store.LearningStatusPromoted, nil
	case pb.LearningStatus_LEARNING_STATUS_ARCHIVED:
		return store.LearningStatusArchived, nil
	case pb.LearningStatus_LEARNING_STATUS_REJECTED:
		return store.LearningStatusRejected, nil
	default:
		return "", fmt.Errorf("%w: invalid learning status %d", store.ErrInvalidInput, st)
	}
}

func learningToProto(l *store.Learning) *pb.Learning {
	return &pb.Learning{
		Id:          l.ID,
		Project:     l.Project,
		Languages:   l.Languages,
		Category:    learningCategoryToProto(l.Category),
		Title:       l.Title,
		Content:     l.Content,
		Evidence:    l.Evidence,
		Status:      learningStatusToProto(l.Status),
		SourceAgent: l.SourceAgent,
		CreatedAt:   toTimestamp(l.CreatedAt),
		UpdatedAt:   toTimestamp(l.UpdatedAt),
	}
}

func similarRefsToProto(refs []store.SimilarLearningRef) []*pb.SimilarLearningRef {
	out := make([]*pb.SimilarLearningRef, 0, len(refs))
	for _, r := range refs {
		out = append(out, &pb.SimilarLearningRef{
			Id:       r.ID,
			Project:  r.Project,
			Status:   learningStatusToProto(r.Status),
			Title:    r.Title,
			Distance: r.Distance,
		})
	}
	return out
}

func resourceToProto(r *store.Resource) *pb.Resource {
	return &pb.Resource{
		Id:          r.ID,
		Project:     r.Project,
		Languages:   r.Languages,
		Topics:      r.Topics,
		Title:       r.Title,
		Url:         r.URL,
		WhenToRead:  r.WhenToRead,
		Notes:       r.Notes,
		SourceAgent: r.SourceAgent,
		CreatedAt:   toTimestamp(r.CreatedAt),
		UpdatedAt:   toTimestamp(r.UpdatedAt),
	}
}

func githubRepoToProto(r *store.GitHubRepo) *pb.GitHubRepo {
	return &pb.GitHubRepo{
		FullName:         r.FullName,
		Owner:            r.Owner,
		Name:             r.Name,
		Project:          r.Project,
		Description:      r.Description,
		IsPrivate:        r.IsPrivate,
		IsArchived:       r.IsArchived,
		HasDiscussions:   r.HasDiscussions,
		PushedAt:         toTimestampPtr(r.PushedAt),
		LastSyncedAt:     toTimestampPtr(r.LastSyncedAt),
		SyncHash:         r.SyncHash,
		UpdatedAt:        toTimestamp(r.UpdatedAt),
		InstallationId:   r.InstallationID,
		DefaultBranch:    r.DefaultBranch,
		HtmlUrl:          r.HTMLURL,
		Visibility:       r.Visibility,
		Topics:           r.Topics,
		PrimaryLanguage:  r.PrimaryLanguage,
		StargazersCount:  clampInt32(r.StargazersCount),
		ForksCount:       clampInt32(r.ForksCount),
		OpenIssuesCount:  clampInt32(r.OpenIssuesCount),
		OpenPrsCount:     clampInt32(r.OpenPRsCount),
		LatestReleaseTag: r.LatestReleaseTag,
		LatestReleaseAt:  toTimestampPtr(r.LatestReleaseAt),
		LastWebhookAt:    toTimestampPtr(r.LastWebhookAt),
	}
}

func githubItemToProto(it *store.GitHubItem) *pb.GitHubItem {
	var parent *int32
	if it.ParentNumber != nil {
		parent = new(clampInt32(*it.ParentNumber))
	}
	return &pb.GitHubItem{
		Id:                 it.ID,
		RepoFullName:       it.RepoFullName,
		Owner:              it.Owner,
		Project:            it.Project,
		Kind:               it.Kind,
		Number:             clampInt32(it.Number),
		State:              it.State,
		IssueType:          it.IssueType,
		Title:              it.Title,
		Body:               it.Body,
		Labels:             it.Labels,
		MilestoneTitle:     it.MilestoneTitle,
		ParentNumber:       parent,
		SubIssuesTotal:     clampInt32(it.SubIssuesTotal),
		SubIssuesCompleted: clampInt32(it.SubIssuesCompleted),
		Url:                it.URL,
		ContentHash:        it.ContentHash,
		GithubCreatedAt:    toTimestamp(it.GitHubCreatedAt),
		GithubUpdatedAt:    toTimestamp(it.GitHubUpdatedAt),
		SyncedAt:           toTimestamp(it.SyncedAt),
		AuthorLogin:        it.AuthorLogin,
		Assignees:          it.Assignees,
		RequestedReviewers: it.RequestedReviewers,
		IsDraft:            it.IsDraft,
		HeadRef:            it.HeadRef,
		HeadSha:            it.HeadSHA,
		BaseRef:            it.BaseRef,
		BaseSha:            it.BaseSHA,
		Additions:          clampInt32(it.Additions),
		Deletions:          clampInt32(it.Deletions),
		ChangedFiles:       clampInt32(it.ChangedFiles),
		MergeableState:     it.MergeableState,
		ReviewDecision:     it.ReviewDecision,
		ChecksState:        it.ChecksState,
		ChecksPassed:       clampInt32(it.ChecksPassed),
		ChecksFailed:       clampInt32(it.ChecksFailed),
		ChecksPending:      clampInt32(it.ChecksPending),
		CommentCount:       clampInt32(it.CommentCount),
		ClosedAt:           toTimestampPtr(it.ClosedAt),
		MergedAt:           toTimestampPtr(it.MergedAt),
	}
}

func githubCommentToProto(c *store.GitHubComment) *pb.GitHubComment {
	var line *int32
	if c.Line != nil {
		line = new(clampInt32(*c.Line))
	}
	return &pb.GitHubComment{
		Id:                c.ID,
		ItemId:            c.ItemID,
		RepoFullName:      c.RepoFullName,
		CommentKind:       c.CommentKind,
		GithubId:          c.GitHubID,
		ThreadId:          c.ThreadID,
		InReplyToId:       c.InReplyToID,
		AuthorLogin:       c.AuthorLogin,
		AuthorAssociation: c.AuthorAssociation,
		Body:              c.Body,
		ReviewState:       c.ReviewState,
		Path:              c.Path,
		Line:              line,
		Side:              c.Side,
		DiffHunk:          c.DiffHunk,
		CommitSha:         c.CommitSHA,
		IsResolved:        c.IsResolved,
		Url:               c.URL,
		GithubCreatedAt:   toTimestamp(c.GitHubCreatedAt),
		GithubUpdatedAt:   toTimestamp(c.GitHubUpdatedAt),
	}
}

func githubCheckRunToProto(cr *store.GitHubCheckRun) *pb.GitHubCheckRun {
	return &pb.GitHubCheckRun{
		Id:           cr.ID,
		RepoFullName: cr.RepoFullName,
		HeadSha:      cr.HeadSHA,
		SourceKind:   cr.SourceKind,
		Name:         cr.Name,
		AppName:      cr.AppName,
		Status:       cr.Status,
		Conclusion:   cr.Conclusion,
		DetailsUrl:   cr.DetailsURL,
		Summary:      cr.Summary,
		StartedAt:    toTimestampPtr(cr.StartedAt),
		CompletedAt:  toTimestampPtr(cr.CompletedAt),
		UpdatedAt:    toTimestamp(cr.UpdatedAt),
	}
}

func reembedTargetToProto(t api.ReembedTarget) pb.ReembedTarget {
	switch t {
	case api.ReembedTargetChunks:
		return pb.ReembedTarget_REEMBED_TARGET_CHUNKS
	case api.ReembedTargetNotes:
		return pb.ReembedTarget_REEMBED_TARGET_NOTES
	case api.ReembedTargetGitHub:
		return pb.ReembedTarget_REEMBED_TARGET_GITHUB
	case api.ReembedTargetLearnings:
		return pb.ReembedTarget_REEMBED_TARGET_LEARNINGS
	case api.ReembedTargetResources:
		return pb.ReembedTarget_REEMBED_TARGET_RESOURCES
	default:
		return pb.ReembedTarget_REEMBED_TARGET_UNSPECIFIED
	}
}

func reembedTargetFromProto(t pb.ReembedTarget) (api.ReembedTarget, error) {
	switch t {
	case pb.ReembedTarget_REEMBED_TARGET_UNSPECIFIED, pb.ReembedTarget_REEMBED_TARGET_ALL:
		return "", nil
	case pb.ReembedTarget_REEMBED_TARGET_CHUNKS:
		return api.ReembedTargetChunks, nil
	case pb.ReembedTarget_REEMBED_TARGET_NOTES:
		return api.ReembedTargetNotes, nil
	case pb.ReembedTarget_REEMBED_TARGET_GITHUB:
		return api.ReembedTargetGitHub, nil
	case pb.ReembedTarget_REEMBED_TARGET_LEARNINGS:
		return api.ReembedTargetLearnings, nil
	case pb.ReembedTarget_REEMBED_TARGET_RESOURCES:
		return api.ReembedTargetResources, nil
	default:
		return "", fmt.Errorf("%w: invalid reembed target %d", store.ErrInvalidInput, t)
	}
}
