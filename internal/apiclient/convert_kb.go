package apiclient

import (
	"fmt"
	"strings"

	"google.golang.org/grpc/codes"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func searchFormToProto(raw string) (pb.SearchForm, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.SearchForm_SEARCH_FORM_UNSPECIFIED, nil
	case store.FormHybrid:
		return pb.SearchForm_SEARCH_FORM_HYBRID, nil
	case store.FormVector:
		return pb.SearchForm_SEARCH_FORM_VECTOR, nil
	case store.FormText:
		return pb.SearchForm_SEARCH_FORM_TEXT, nil
	default:
		return pb.SearchForm_SEARCH_FORM_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid search form %q", raw),
		}
	}
}

func recordKindToProto(raw string) (pb.RecordKind, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.RecordKind_RECORD_KIND_UNSPECIFIED, nil
	case "doc":
		return pb.RecordKind_RECORD_KIND_DOC, nil
	case "note":
		return pb.RecordKind_RECORD_KIND_NOTE, nil
	case "github":
		return pb.RecordKind_RECORD_KIND_GITHUB, nil
	case "learning":
		return pb.RecordKind_RECORD_KIND_LEARNING, nil
	case "resource":
		return pb.RecordKind_RECORD_KIND_RESOURCE, nil
	default:
		return pb.RecordKind_RECORD_KIND_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid record kind %q", raw),
		}
	}
}

func searchHitFromProto(h *pb.SearchHit) store.SearchHit {
	if h == nil {
		return store.SearchHit{}
	}
	related := make([]store.RelatedRef, 0, len(h.GetRelated()))
	for _, r := range h.GetRelated() {
		if r == nil {
			continue
		}
		related = append(related, store.RelatedRef{
			Kind:      r.GetKind(),
			ID:        r.GetId(),
			Relation:  r.GetRelation(),
			Direction: r.GetDirection(),
			Title:     r.GetTitle(),
			Note:      r.GetNote(),
		})
	}
	return store.SearchHit{
		Kind:         h.GetKind(),
		ID:           h.GetId(),
		DocumentID:   h.GetDocumentId(),
		Project:      h.GetProject(),
		Type:         h.GetType(),
		State:        h.GetState(),
		Title:        h.GetTitle(),
		HeadingPath:  h.GetHeadingPath(),
		Description:  h.GetDescription(),
		Snippet:      h.GetSnippet(),
		URL:          h.GetUrl(),
		SupersededBy: h.GetSupersededBy(),
		Related:      related,
		UpdatedAt:    fromTimestamp(h.GetUpdatedAt()),
		Distance:     h.Distance,
		TextScore:    h.TextScore,
		RerankScore:  h.RerankScore,
		Score:        h.GetScore(),
	}
}

func relatedRecordFromProto(r *pb.RelatedRecord) store.RelatedRecord {
	if r == nil {
		return store.RelatedRecord{}
	}
	return store.RelatedRecord{
		Kind:      r.GetKind(),
		ID:        r.GetId(),
		Project:   r.GetProject(),
		Type:      r.GetType(),
		State:     r.GetState(),
		Title:     r.GetTitle(),
		Relation:  r.GetRelation(),
		Direction: r.GetDirection(),
		Depth:     int(r.GetDepth()),
		Note:      r.GetNote(),
		Distance:  r.Distance,
		URL:       r.GetUrl(),
	}
}

func documentFromProto(d *pb.Document) *store.Document {
	if d == nil {
		return nil
	}
	return &store.Document{
		ID:              d.GetId(),
		Project:         d.GetProject(),
		Name:            d.GetName(),
		DocType:         d.GetDocType(),
		Title:           d.GetTitle(),
		Summary:         d.GetSummary(),
		Tags:            d.GetTags(),
		CurrentRevision: int(d.GetCurrentRevision()),
		Revision:        int(d.GetRevision()),
		ContentMD:       d.GetContentMd(),
		SourceAgent:     d.GetSourceAgent(),
		CreatedAt:       fromTimestamp(d.GetCreatedAt()),
		UpdatedAt:       fromTimestamp(d.GetUpdatedAt()),
	}
}

func chunkFromProto(c *pb.Chunk) *store.Chunk {
	if c == nil {
		return nil
	}
	return &store.Chunk{
		ID:           c.GetId(),
		DocumentID:   c.GetDocumentId(),
		SectionIndex: int(c.GetSectionIndex()),
		HeadingPath:  c.GetHeadingPath(),
		Content:      c.GetContent(),
		UpdatedAt:    fromTimestamp(c.GetUpdatedAt()),
	}
}

func noteFromProto(n *pb.Note) store.Note {
	if n == nil {
		return store.Note{}
	}
	return store.Note{
		ID:          n.GetId(),
		Project:     n.GetProject(),
		NoteType:    n.GetNoteType(),
		Name:        n.GetName(),
		Description: n.GetDescription(),
		Summary:     n.GetSummary(),
		Tags:        n.GetTags(),
		Content:     n.GetContent(),
		ContentHash: n.GetContentHash(),
		SourceAgent: n.GetSourceAgent(),
		UpdatedAt:   fromTimestamp(n.GetUpdatedAt()),
	}
}

func saveNoteRequestToProto(req *api.SaveNoteRequest) *pb.SaveNoteRequest {
	return &pb.SaveNoteRequest{
		Id:          req.ID,
		Project:     req.Project,
		NoteType:    req.NoteType,
		Name:        req.Name,
		Description: req.Description,
		Content:     req.Content,
		SourceAgent: req.SourceAgent,
		UpdatedAt:   toTimestampPtr(req.UpdatedAt),
	}
}

func benchmarkStatusToProto(raw string) (pb.BenchmarkStatus, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.BenchmarkStatus_BENCHMARK_STATUS_UNSPECIFIED, nil
	case "baseline":
		return pb.BenchmarkStatus_BENCHMARK_STATUS_BASELINE, nil
	case "kept":
		return pb.BenchmarkStatus_BENCHMARK_STATUS_KEPT, nil
	case "reverted":
		return pb.BenchmarkStatus_BENCHMARK_STATUS_REVERTED, nil
	case "info":
		return pb.BenchmarkStatus_BENCHMARK_STATUS_INFO, nil
	default:
		return pb.BenchmarkStatus_BENCHMARK_STATUS_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid benchmark status %q", raw),
		}
	}
}

func benchmarkStatusFromProto(st pb.BenchmarkStatus) string {
	switch st {
	case pb.BenchmarkStatus_BENCHMARK_STATUS_BASELINE:
		return "baseline"
	case pb.BenchmarkStatus_BENCHMARK_STATUS_KEPT:
		return "kept"
	case pb.BenchmarkStatus_BENCHMARK_STATUS_REVERTED:
		return "reverted"
	case pb.BenchmarkStatus_BENCHMARK_STATUS_INFO:
		return "info"
	default:
		return ""
	}
}

func benchmarkFromProto(b *pb.Benchmark) store.Benchmark {
	if b == nil {
		return store.Benchmark{}
	}
	return store.Benchmark{
		ID:          b.GetId(),
		Project:     b.GetProject(),
		Suite:       b.GetSuite(),
		Metric:      b.GetMetric(),
		Value:       b.GetValue(),
		Unit:        b.GetUnit(),
		BaselineID:  b.BaselineId,
		DeltaPct:    b.DeltaPct,
		GitCommit:   b.GetGitCommit(),
		Branch:      b.GetBranch(),
		Environment: b.GetEnvironment(),
		Status:      benchmarkStatusFromProto(b.GetStatus()),
		Notes:       b.GetNotes(),
		DocumentID:  b.DocumentId,
		SourceAgent: b.GetSourceAgent(),
		RecordedAt:  fromTimestamp(b.GetRecordedAt()),
	}
}

func globalInstructionsFromProto(gi *pb.GlobalInstructions) *store.GlobalInstructions {
	if gi == nil {
		return nil
	}
	return &store.GlobalInstructions{
		Revision:    int(gi.GetRevision()),
		ContentMD:   gi.GetContentMd(),
		ContentHash: gi.GetContentHash(),
		SourceAgent: gi.GetSourceAgent(),
		CreatedAt:   fromTimestamp(gi.GetCreatedAt()),
	}
}

func learningCategoryToProto(raw string) (pb.LearningCategory, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return pb.LearningCategory_LEARNING_CATEGORY_UNSPECIFIED, nil
	case "style":
		return pb.LearningCategory_LEARNING_CATEGORY_STYLE, nil
	case "discussion":
		return pb.LearningCategory_LEARNING_CATEGORY_DISCUSSION, nil
	case "workflow":
		return pb.LearningCategory_LEARNING_CATEGORY_WORKFLOW, nil
	case "engineering":
		return pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING, nil
	case "communication":
		return pb.LearningCategory_LEARNING_CATEGORY_COMMUNICATION, nil
	default:
		return pb.LearningCategory_LEARNING_CATEGORY_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid learning category %q", raw),
		}
	}
}

func learningCategoryFromProto(c pb.LearningCategory) string {
	switch c {
	case pb.LearningCategory_LEARNING_CATEGORY_STYLE:
		return "style"
	case pb.LearningCategory_LEARNING_CATEGORY_DISCUSSION:
		return "discussion"
	case pb.LearningCategory_LEARNING_CATEGORY_WORKFLOW:
		return "workflow"
	case pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING:
		return "engineering"
	case pb.LearningCategory_LEARNING_CATEGORY_COMMUNICATION:
		return "communication"
	default:
		return ""
	}
}

func learningStatusToProto(raw store.LearningStatus) (pb.LearningStatus, error) {
	switch store.LearningStatus(strings.ToLower(strings.TrimSpace(string(raw)))) {
	case "":
		return pb.LearningStatus_LEARNING_STATUS_UNSPECIFIED, nil
	case store.LearningStatusActive:
		return pb.LearningStatus_LEARNING_STATUS_ACTIVE, nil
	case store.LearningStatusCandidate:
		return pb.LearningStatus_LEARNING_STATUS_CANDIDATE, nil
	case store.LearningStatusPromoted:
		return pb.LearningStatus_LEARNING_STATUS_PROMOTED, nil
	case store.LearningStatusArchived:
		return pb.LearningStatus_LEARNING_STATUS_ARCHIVED, nil
	case store.LearningStatusRejected:
		return pb.LearningStatus_LEARNING_STATUS_REJECTED, nil
	default:
		return pb.LearningStatus_LEARNING_STATUS_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid learning status %q", raw),
		}
	}
}

func learningStatusFromProto(st pb.LearningStatus) store.LearningStatus {
	switch st {
	case pb.LearningStatus_LEARNING_STATUS_ACTIVE:
		return store.LearningStatusActive
	case pb.LearningStatus_LEARNING_STATUS_CANDIDATE:
		return store.LearningStatusCandidate
	case pb.LearningStatus_LEARNING_STATUS_PROMOTED:
		return store.LearningStatusPromoted
	case pb.LearningStatus_LEARNING_STATUS_ARCHIVED:
		return store.LearningStatusArchived
	case pb.LearningStatus_LEARNING_STATUS_REJECTED:
		return store.LearningStatusRejected
	default:
		return ""
	}
}

func learningFromProto(l *pb.Learning) store.Learning {
	if l == nil {
		return store.Learning{}
	}
	return store.Learning{
		ID:          l.GetId(),
		Project:     l.GetProject(),
		Languages:   l.GetLanguages(),
		Category:    learningCategoryFromProto(l.GetCategory()),
		Title:       l.GetTitle(),
		Content:     l.GetContent(),
		Evidence:    l.GetEvidence(),
		Status:      learningStatusFromProto(l.GetStatus()),
		SourceAgent: l.GetSourceAgent(),
		CreatedAt:   fromTimestamp(l.GetCreatedAt()),
		UpdatedAt:   fromTimestamp(l.GetUpdatedAt()),
	}
}

func similarRefsFromProto(refs []*pb.SimilarLearningRef) []store.SimilarLearningRef {
	if len(refs) == 0 {
		return nil
	}
	out := make([]store.SimilarLearningRef, 0, len(refs))
	for _, r := range refs {
		if r == nil {
			continue
		}
		out = append(out, store.SimilarLearningRef{
			ID:       r.GetId(),
			Project:  r.GetProject(),
			Status:   learningStatusFromProto(r.GetStatus()),
			Title:    r.GetTitle(),
			Distance: r.GetDistance(),
		})
	}
	return out
}

func resourceFromProto(r *pb.Resource) store.Resource {
	if r == nil {
		return store.Resource{}
	}
	return store.Resource{
		ID:          r.GetId(),
		Project:     r.GetProject(),
		Languages:   r.GetLanguages(),
		Topics:      r.GetTopics(),
		Title:       r.GetTitle(),
		URL:         r.GetUrl(),
		WhenToRead:  r.GetWhenToRead(),
		Notes:       r.GetNotes(),
		SourceAgent: r.GetSourceAgent(),
		CreatedAt:   fromTimestamp(r.GetCreatedAt()),
		UpdatedAt:   fromTimestamp(r.GetUpdatedAt()),
	}
}

func reembedTargetToProto(t api.ReembedTarget) (pb.ReembedTarget, error) {
	switch api.ReembedTarget(strings.ToLower(strings.TrimSpace(string(t)))) {
	case "", "all":
		return pb.ReembedTarget_REEMBED_TARGET_ALL, nil
	case api.ReembedTargetChunks:
		return pb.ReembedTarget_REEMBED_TARGET_CHUNKS, nil
	case api.ReembedTargetNotes:
		return pb.ReembedTarget_REEMBED_TARGET_NOTES, nil
	case api.ReembedTargetGitHub:
		return pb.ReembedTarget_REEMBED_TARGET_GITHUB, nil
	case api.ReembedTargetLearnings:
		return pb.ReembedTarget_REEMBED_TARGET_LEARNINGS, nil
	case api.ReembedTargetResources:
		return pb.ReembedTarget_REEMBED_TARGET_RESOURCES, nil
	default:
		return pb.ReembedTarget_REEMBED_TARGET_UNSPECIFIED, &APIError{
			Code:    codes.InvalidArgument,
			Message: fmt.Sprintf("invalid reembed target %q", t),
		}
	}
}

func reembedTargetFromProto(t pb.ReembedTarget) api.ReembedTarget {
	switch t {
	case pb.ReembedTarget_REEMBED_TARGET_CHUNKS:
		return api.ReembedTargetChunks
	case pb.ReembedTarget_REEMBED_TARGET_NOTES:
		return api.ReembedTargetNotes
	case pb.ReembedTarget_REEMBED_TARGET_GITHUB:
		return api.ReembedTargetGitHub
	case pb.ReembedTarget_REEMBED_TARGET_LEARNINGS:
		return api.ReembedTargetLearnings
	case pb.ReembedTarget_REEMBED_TARGET_RESOURCES:
		return api.ReembedTargetResources
	default:
		return ""
	}
}

func parseLanguagesFilter(raw string) ([]string, bool) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" || strings.EqualFold(trimmed, "all") {
		return nil, false
	}
	if strings.EqualFold(trimmed, "none") {
		return nil, true
	}
	var out []string
	for part := range strings.SplitSeq(trimmed, ",") {
		tok := strings.TrimSpace(part)
		if tok == "" || strings.EqualFold(tok, "all") {
			continue
		}
		if strings.EqualFold(tok, "none") {
			return nil, true
		}
		out = append(out, tok)
	}
	return out, false
}

func parseTopicsFilter(raw string) []string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" || strings.EqualFold(trimmed, "all") {
		return nil
	}
	var out []string
	for part := range strings.SplitSeq(trimmed, ",") {
		tok := strings.TrimSpace(part)
		if tok == "" || strings.EqualFold(tok, "all") {
			continue
		}
		out = append(out, tok)
	}
	return out
}
