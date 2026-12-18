package grpcserver

import (
	"context"
	"errors"
	"strings"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type kbServer struct {
	pb.UnimplementedKnowledgeServiceServer
	srv *server.Server
}

func (s *kbServer) Search(ctx context.Context, req *pb.SearchRequest) (*pb.SearchResponse, error) {
	form, err := searchFormFromProto(req.GetForm())
	if err != nil {
		return nil, toGRPCError(err)
	}
	kind, err := recordKindFromProto(req.GetKind())
	if err != nil {
		return nil, toGRPCError(err)
	}
	resp, err := s.srv.SearchKnowledge(ctx, api.SearchRequest{
		Form:               form,
		Query:              req.GetQuery(),
		Kind:               kind,
		Project:            req.GetProject(),
		ExcludeNoteProject: req.GetExcludeNoteProject(),
		Type:               req.GetType(),
		Tag:                req.GetTag(),
		State:              req.GetState(),
		Limit:              int(req.GetLimit()),
		DedupeDocs:         req.GetDedupeDocs(),
		Rerank:             req.GetRerank(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	hits := make([]*pb.SearchHit, 0, len(resp.Hits))
	for i := range resp.Hits {
		hits = append(hits, searchHitToProto(&resp.Hits[i]))
	}
	return &pb.SearchResponse{
		Hits:     hits,
		EmbedMs:  resp.EmbedMs,
		QueryMs:  resp.QueryMs,
		RerankMs: resp.RerankMs,
		Degraded: resp.Degraded,
	}, nil
}

func (s *kbServer) FindRelated(ctx context.Context, req *pb.FindRelatedRequest) (*pb.FindRelatedResponse, error) {
	kind, err := recordKindFromProto(req.GetKind())
	if err != nil {
		return nil, toGRPCError(err)
	}
	if kind == "" {
		kind = "doc"
	}
	id := strings.TrimSpace(req.GetId())
	if id == "" {
		return nil, status.Error(codes.InvalidArgument, "id is required")
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	res, err := st.FindRelated(ctx, kind, id, int(req.GetDepth()), int(req.GetLimit()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	links := make([]*pb.RelatedRecord, 0, len(res.GraphLinks))
	for i := range res.GraphLinks {
		links = append(links, relatedRecordToProto(&res.GraphLinks[i]))
	}
	neighbors := make([]*pb.RelatedRecord, 0, len(res.SemanticNeighbors))
	for i := range res.SemanticNeighbors {
		neighbors = append(neighbors, relatedRecordToProto(&res.SemanticNeighbors[i]))
	}
	return &pb.FindRelatedResponse{
		Kind:              res.Kind,
		Id:                res.ID,
		GraphLinks:        links,
		SemanticNeighbors: neighbors,
	}, nil
}

func (s *kbServer) ListLinks(ctx context.Context, req *pb.ListLinksRequest) (*pb.ListLinksResponse, error) {
	kind, err := recordKindFromProto(req.GetTargetKind())
	if err != nil {
		return nil, toGRPCError(err)
	}
	if kind == "" {
		kind = "doc"
	}
	targetID := strings.TrimSpace(req.GetTargetId())
	if targetID == "" {
		return nil, status.Error(codes.InvalidArgument, "target_id is required")
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	rows, err := st.ListRecordLinks(ctx, kind, targetID)
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.RecordLink, 0, len(rows))
	for i := range rows {
		l := &rows[i]
		out = append(out, &pb.RecordLink{
			Id:         l.ID,
			SourceKind: l.SourceKind,
			SourceId:   l.SourceID,
			TargetKind: l.TargetKind,
			TargetId:   l.TargetID,
			Relation:   l.Relation,
			Source:     l.Source,
			Note:       l.Note,
			CreatedAt:  toTimestamp(l.CreatedAt),
		})
	}
	return &pb.ListLinksResponse{Links: out}, nil
}

func (s *kbServer) ListProjects(ctx context.Context, _ *pb.ListProjectsRequest) (*pb.ListProjectsResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	summaries, err := st.ListProjectSummaries(ctx)
	if err != nil {
		return nil, toGRPCError(err)
	}
	stats, err := st.Stats(ctx)
	if err != nil {
		return nil, toGRPCError(err)
	}
	lProjects, err := st.ListLearningProjects(ctx)
	if err != nil {
		return nil, toGRPCError(err)
	}
	projects := make([]*pb.ProjectSummary, 0, len(summaries))
	for i := range summaries {
		p := &summaries[i]
		projects = append(projects, &pb.ProjectSummary{
			Project:       p.Project,
			Documents:     p.Documents,
			Notes:         p.Notes,
			ActiveJobs:    p.ActiveJobs,
			FailedJobs:    p.FailedJobs,
			LastUpdatedAt: toTimestamp(p.LastUpdatedAt),
		})
	}
	return &pb.ListProjectsResponse{
		Projects:         projects,
		Stats:            storeStatsToProto(&stats),
		LearningProjects: lProjects,
	}, nil
}

func (s *kbServer) GetProjectDetail(ctx context.Context, req *pb.GetProjectDetailRequest) (*pb.GetProjectDetailResponse, error) {
	rawProject := strings.TrimSpace(req.GetProject())
	if rawProject == "" {
		return nil, status.Error(codes.InvalidArgument, "project is required")
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	project, err := st.ResolveProjectAlias(ctx, rawProject)
	if err != nil {
		return nil, toGRPCError(err)
	}

	docs, err := st.ListDocuments(ctx, project, "", 100)
	if err != nil {
		return nil, toGRPCError(err)
	}
	notes, err := st.ListNotes(ctx, project, "", 100)
	if err != nil {
		return nil, toGRPCError(err)
	}
	benchmarks, err := st.QueryBenchmarks(ctx, store.BenchmarkFilter{Project: project, LatestOnly: true, Limit: 30})
	if err != nil {
		return nil, toGRPCError(err)
	}
	repos, err := st.ListReposForProject(ctx, project)
	if err != nil {
		return nil, toGRPCError(err)
	}
	ghItems, err := st.ListGitHubItems(ctx, store.GitHubItemFilter{Project: project, State: "open", Limit: 50})
	if err != nil {
		return nil, toGRPCError(err)
	}
	reviews, err := st.ListReviews(ctx, &store.ReviewFilter{Project: project, Status: "all", Limit: 50})
	if err != nil {
		return nil, toGRPCError(err)
	}
	tutorials, err := st.ListTutorials(ctx, &store.TutorialFilter{Project: project, Limit: 50})
	if err != nil {
		return nil, toGRPCError(err)
	}
	resources, err := st.ListResources(ctx, &store.ResourceFilter{Project: project, Limit: 50})
	if err != nil {
		return nil, toGRPCError(err)
	}
	jobs, err := st.ListEnrichmentJobs(ctx, store.EnrichmentJobFilter{Project: project, Limit: 25})
	if err != nil {
		return nil, toGRPCError(err)
	}

	if len(docs)+len(notes)+len(benchmarks)+len(repos)+len(ghItems)+len(reviews)+len(tutorials)+len(resources)+len(jobs) == 0 {
		return nil, status.Error(codes.NotFound, store.ErrNotFound.Error())
	}

	outDocs := make([]*pb.Document, 0, len(docs))
	for i := range docs {
		outDocs = append(outDocs, documentToProto(&docs[i]))
	}
	outNotes := make([]*pb.Note, 0, len(notes))
	for i := range notes {
		outNotes = append(outNotes, noteToProto(&notes[i]))
	}
	outBench := make([]*pb.Benchmark, 0, len(benchmarks))
	for i := range benchmarks {
		outBench = append(outBench, benchmarkToProto(&benchmarks[i]))
	}
	outRepos := make([]*pb.GitHubRepo, 0, len(repos))
	for i := range repos {
		outRepos = append(outRepos, githubRepoToProto(&repos[i]))
	}
	outItems := make([]*pb.GitHubItem, 0, len(ghItems))
	for i := range ghItems {
		outItems = append(outItems, githubItemToProto(&ghItems[i]))
	}
	outReviews := make([]*pb.ReviewSummary, 0, len(reviews))
	for i := range reviews {
		var u string
		if rev := s.srv.Reviews(); rev != nil {
			u = rev.ReviewURL(ctx, reviews[i].ID)
		}
		outReviews = append(outReviews, reviewSummaryToProto(u, &reviews[i]))
	}
	outTutorials := make([]*pb.TutorialSummary, 0, len(tutorials))
	for i := range tutorials {
		var u string
		if tut := s.srv.Tutorials(); tut != nil {
			u = tut.TutorialURL(ctx, tutorials[i].ID)
		}
		outTutorials = append(outTutorials, tutorialSummaryToProto(u, &tutorials[i]))
	}
	outResources := make([]*pb.Resource, 0, len(resources))
	for i := range resources {
		outResources = append(outResources, resourceToProto(&resources[i]))
	}

	return &pb.GetProjectDetailResponse{
		Project:     project,
		Documents:   outDocs,
		Notes:       outNotes,
		Benchmarks:  outBench,
		GithubRepos: outRepos,
		GithubItems: outItems,
		Reviews:     outReviews,
		Tutorials:   outTutorials,
		Resources:   outResources,
		Jobs:        enrichmentJobsToProto(jobs),
	}, nil
}

func (s *kbServer) SaveDocument(ctx context.Context, req *pb.SaveDocumentRequest) (*pb.SaveDocumentResponse, error) {
	var expRev *int
	conflictCode := codes.FailedPrecondition
	if req.ExpectedRevision != nil {
		if req.GetExpectedRevision() < 0 {
			return nil, status.Error(codes.InvalidArgument, "expected_revision must be non-negative")
		}
		if req.GetExpectedRevision() == 0 {
			conflictCode = codes.AlreadyExists
		}
		expRev = new(int(req.GetExpectedRevision()))
	}
	res, err := s.srv.SaveDocument(ctx, api.SaveDocumentRequest{
		Project:          req.GetProject(),
		Name:             req.GetName(),
		DocType:          req.GetDocType(),
		Title:            req.GetTitle(),
		Content:          req.GetContent(),
		SourceAgent:      req.GetSourceAgent(),
		ExpectedRevision: expRev,
	})
	if err != nil {
		return nil, toGRPCErrorWithConflict(err, conflictCode)
	}
	return &pb.SaveDocumentResponse{
		Id:         res.ID,
		Revision:   clampInt32(res.Revision),
		ChunkCount: clampInt32(res.ChunkCount),
		Unchanged:  res.Unchanged,
	}, nil
}

func (s *kbServer) ListDocuments(ctx context.Context, req *pb.ListDocumentsRequest) (*pb.ListDocumentsResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	docs, err := st.ListDocuments(ctx, req.GetProject(), req.GetDocType(), int(req.GetLimit()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.Document, 0, len(docs))
	for i := range docs {
		out = append(out, documentToProto(&docs[i]))
	}
	return &pb.ListDocumentsResponse{Documents: out}, nil
}

func (s *kbServer) GetDocument(ctx context.Context, req *pb.GetDocumentRequest) (*pb.GetDocumentResponse, error) {
	if req.GetRevision() < 0 {
		return nil, status.Error(codes.InvalidArgument, "revision must be non-negative")
	}
	res, err := s.srv.GetDocument(ctx, req.GetId(), int(req.GetRevision()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.GetDocumentResponse{
		Kind:     res.Kind,
		Document: documentToProto(res.Document),
		Chunk:    chunkToProto(res.Chunk),
	}, nil
}

func (s *kbServer) DeleteDocument(ctx context.Context, req *pb.DeleteDocumentRequest) (*pb.DeleteDocumentResponse, error) {
	id := strings.TrimSpace(req.GetId())
	if id == "" {
		return nil, status.Error(codes.InvalidArgument, "id is required")
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	if err := st.DeleteDocument(ctx, id); err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.DeleteDocumentResponse{Deleted: id}, nil
}

func (s *kbServer) ListNotes(ctx context.Context, req *pb.ListNotesRequest) (*pb.ListNotesResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	rows, err := st.ListNotes(ctx, req.GetProject(), req.GetNoteType(), int(req.GetLimit()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.Note, 0, len(rows))
	for i := range rows {
		out = append(out, noteToProto(&rows[i]))
	}
	return &pb.ListNotesResponse{Notes: out}, nil
}

func (s *kbServer) ListNoteHashes(ctx context.Context, _ *pb.ListNoteHashesRequest) (*pb.ListNoteHashesResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	hashes, err := st.ListNoteHashes(ctx)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.ListNoteHashesResponse{Hashes: hashes}, nil
}

func (s *kbServer) GetNote(ctx context.Context, req *pb.GetNoteRequest) (*pb.GetNoteResponse, error) {
	id := strings.TrimSpace(req.GetId())
	if id == "" {
		return nil, status.Error(codes.InvalidArgument, "id is required")
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	note, err := st.GetNote(ctx, id)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.GetNoteResponse{Note: noteToProto(&note)}, nil
}

func (s *kbServer) SaveNote(ctx context.Context, req *pb.SaveNoteRequest) (*pb.SaveNoteResponse, error) {
	apiReq := saveNoteRequestFromProto(req)
	if err := s.srv.SaveNote(ctx, apiReq); err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SaveNoteResponse{Id: apiReq.ID}, nil
}

func (s *kbServer) SyncNotes(ctx context.Context, req *pb.SyncNotesRequest) (*pb.SyncNotesResponse, error) {
	notes := make([]api.SaveNoteRequest, 0, len(req.GetNotes()))
	for _, n := range req.GetNotes() {
		if n == nil {
			continue
		}
		notes = append(notes, saveNoteRequestFromProto(n))
	}
	res := s.srv.SyncNotes(ctx, api.SyncNotesRequest{
		Notes:     notes,
		DeleteIDs: req.GetDeleteIds(),
	})
	return &pb.SyncNotesResponse{
		Written: clampInt32(res.Written),
		Deleted: clampInt32(res.Deleted),
		Errors:  res.Errors,
	}, nil
}

func (s *kbServer) ListChatHashes(ctx context.Context, _ *pb.ListChatHashesRequest) (*pb.ListChatHashesResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	hashes, err := st.ListChatHashes(ctx)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.ListChatHashesResponse{Hashes: hashes}, nil
}

func (s *kbServer) IngestChats(ctx context.Context, req *pb.IngestChatsRequest) (*pb.IngestChatsResponse, error) {
	chats := make([]store.IngestChatInput, 0, len(req.GetChats()))
	for _, ch := range req.GetChats() {
		if ch == nil {
			continue
		}
		chats = append(chats, store.IngestChatInput{
			ID:             ch.GetId(),
			SourceAgent:    ch.GetSourceAgent(),
			ExternalID:     ch.GetExternalId(),
			Project:        ch.GetProject(),
			WorkspacePath:  ch.GetWorkspacePath(),
			RepoFullName:   ch.GetRepoFullName(),
			Title:          ch.GetTitle(),
			TranscriptHash: ch.GetTranscriptHash(),
			RawExcerpt:     ch.GetRawExcerpt(),
			StartedAt:      fromTimestampPtr(ch.GetStartedAt()),
			UpdatedAt:      fromTimestampPtr(ch.GetUpdatedAt()),
			RetryFailed:    ch.GetRetryFailed(),
		})
	}
	repos := make([]store.ProjectRepoInput, 0, len(req.GetProjectRepos()))
	for _, r := range req.GetProjectRepos() {
		if r == nil {
			continue
		}
		repos = append(repos, store.ProjectRepoInput{
			Project:      r.GetProject(),
			RepoFullName: r.GetRepoFullName(),
		})
	}
	res := s.srv.IngestChats(ctx, api.IngestChatsRequest{
		Chats:        chats,
		ProjectRepos: repos,
	})
	return &pb.IngestChatsResponse{
		Queued:    clampInt32(res.Queued),
		Unchanged: clampInt32(res.Unchanged),
		Errors:    res.Errors,
	}, nil
}

func (s *kbServer) SyncGitHub(ctx context.Context, _ *pb.SyncGitHubRequest) (*pb.SyncGitHubResponse, error) {
	sum, err := s.srv.SyncGitHub(ctx)
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SyncGitHubResponse{
		Owners:        clampInt32(sum.Owners),
		ReposScanned:  clampInt32(sum.ReposScanned),
		ItemsUpserted: clampInt32(sum.ItemsUpserted),
		ItemsChanged:  clampInt32(sum.ItemsChanged),
		Errors:        sum.Errors,
	}, nil
}

func (s *kbServer) RecordBenchmark(ctx context.Context, req *pb.RecordBenchmarkRequest) (*pb.RecordBenchmarkResponse, error) {
	bStatus, err := benchmarkStatusFromProto(req.GetStatus())
	if err != nil {
		return nil, toGRPCError(err)
	}
	b, err := s.srv.RecordBenchmark(ctx, store.RecordBenchmarkInput{
		Project:     req.GetProject(),
		Suite:       req.GetSuite(),
		Metric:      req.GetMetric(),
		Value:       req.GetValue(),
		Unit:        req.GetUnit(),
		BaselineID:  req.BaselineId,
		DeltaPct:    req.DeltaPct,
		GitCommit:   req.GetGitCommit(),
		Branch:      req.GetBranch(),
		Environment: req.GetEnvironment(),
		Status:      bStatus,
		Notes:       req.GetNotes(),
		DocumentID:  req.DocumentId,
		SourceAgent: req.GetSourceAgent(),
		RecordedAt:  fromTimestampPtr(req.GetRecordedAt()),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.RecordBenchmarkResponse{Benchmark: benchmarkToProto(&b)}, nil
}

func (s *kbServer) QueryBenchmarks(ctx context.Context, req *pb.QueryBenchmarksRequest) (*pb.QueryBenchmarksResponse, error) {
	bStatus, err := benchmarkStatusFromProto(req.GetStatus())
	if err != nil {
		return nil, toGRPCError(err)
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	rows, err := st.QueryBenchmarks(ctx, store.BenchmarkFilter{
		Project:    req.GetProject(),
		Suite:      req.GetSuite(),
		Metric:     req.GetMetric(),
		Branch:     req.GetBranch(),
		GitCommit:  req.GetGitCommit(),
		Status:     bStatus,
		LatestOnly: req.GetLatestOnly(),
		Limit:      int(req.GetLimit()),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.Benchmark, 0, len(rows))
	for i := range rows {
		out = append(out, benchmarkToProto(&rows[i]))
	}
	return &pb.QueryBenchmarksResponse{Benchmarks: out}, nil
}

func (s *kbServer) CompareBenchmarks(ctx context.Context, req *pb.CompareBenchmarksRequest) (*pb.CompareBenchmarksResponse, error) {
	project := strings.TrimSpace(req.GetProject())
	suite := strings.TrimSpace(req.GetSuite())
	metric := strings.TrimSpace(req.GetMetric())
	if project == "" || suite == "" || metric == "" {
		return nil, status.Error(codes.InvalidArgument, "project, suite, and metric are required")
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	rows, err := st.CompareBenchmarks(ctx, project, suite, metric, int(req.GetLimit()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.Benchmark, 0, len(rows))
	for i := range rows {
		out = append(out, benchmarkToProto(&rows[i]))
	}
	return &pb.CompareBenchmarksResponse{Benchmarks: out}, nil
}

func (s *kbServer) GetGlobalInstructions(ctx context.Context, req *pb.GetGlobalInstructionsRequest) (*pb.GetGlobalInstructionsResponse, error) {
	if req.GetRevision() < 0 {
		return nil, status.Error(codes.InvalidArgument, "revision must be non-negative")
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	gi, err := st.GetGlobalInstructions(ctx, int(req.GetRevision()))
	if err != nil {
		return nil, toGRPCError(err)
	}
	latestRev := gi.Revision
	if req.GetRevision() > 0 {
		if latest, lErr := st.GetGlobalInstructions(ctx, 0); lErr == nil {
			latestRev = latest.Revision
		} else if !errors.Is(lErr, store.ErrNotFound) {
			return nil, toGRPCError(lErr)
		}
	}
	return &pb.GetGlobalInstructionsResponse{
		Instructions:   globalInstructionsToProto(&gi),
		LatestRevision: clampInt32(latestRev),
	}, nil
}

func (s *kbServer) SaveGlobalInstructions(ctx context.Context, req *pb.SaveGlobalInstructionsRequest) (*pb.SaveGlobalInstructionsResponse, error) {
	res, err := s.srv.SaveGlobalInstructions(ctx, api.SaveGlobalInstructionsRequest{
		ContentMD:   req.GetContentMd(),
		SourceAgent: req.GetSourceAgent(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SaveGlobalInstructionsResponse{
		Revision:    clampInt32(res.Revision),
		ContentHash: res.ContentHash,
		Unchanged:   res.Unchanged,
	}, nil
}

func (s *kbServer) ListLearnings(ctx context.Context, req *pb.ListLearningsRequest) (*pb.ListLearningsResponse, error) {
	cat, err := learningCategoryFromProto(req.GetCategory())
	if err != nil {
		return nil, toGRPCError(err)
	}
	var stFilter store.LearningStatus
	if req.GetAllStatuses() {
		stFilter = "all"
	} else {
		stFilter, err = learningStatusFromProto(req.GetStatus())
		if err != nil {
			return nil, toGRPCError(err)
		}
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	scope := parseScopeFilter(req.GetProject(), req.GetIncludeGeneral(), req.GetLanguages(), req.GetLanguagesNone(), req.GetIncludeAgnostic())
	filter := store.LearningFilter{
		Project:                 scope.project,
		GeneralOnly:             scope.generalOnly,
		IncludeGeneral:          scope.includeGeneral,
		Languages:               scope.languages,
		LanguageAgnosticOnly:    scope.languageAgnosticOnly,
		IncludeLanguageAgnostic: scope.includeLanguageAgnostic,
		Category:                cat,
		Status:                  stFilter,
		Query:                   strings.TrimSpace(req.GetQ()),
		Limit:                   int(req.GetLimit()),
	}

	rows, err := s.srv.ListLearnings(ctx, filter)
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.Learning, 0, len(rows))
	ids := make([]string, 0, len(rows))
	for i := range rows {
		out = append(out, learningToProto(&rows[i]))
		ids = append(ids, rows[i].ID)
	}
	resp := &pb.ListLearningsResponse{Learnings: out}
	if req.GetIncludeOverlaps() && len(ids) > 0 {
		if rawOverlaps, ovErr := st.FindSimilarLearningsBatch(
			ctx, ids, store.LearningOverlapMaxDistance, 3,
			store.LearningStatusActive, store.LearningStatusCandidate,
		); ovErr == nil {
			overlaps := make(map[string]*pb.SimilarLearningList, len(rawOverlaps))
			for id, refs := range rawOverlaps {
				overlaps[id] = &pb.SimilarLearningList{Items: similarRefsToProto(refs)}
			}
			resp.Overlaps = overlaps
		}
	}
	if req.GetIncludeFacets() {
		langs, lErr := st.ListLearningLanguages(ctx)
		if lErr != nil {
			return nil, toGRPCError(lErr)
		}
		resp.Facets = &pb.LearningFacets{
			Projects:  s.srv.ListProjectNames(ctx),
			Languages: langs,
		}
	}
	return resp, nil
}

func (s *kbServer) SaveLearning(ctx context.Context, req *pb.SaveLearningRequest) (*pb.SaveLearningResponse, error) {
	in, err := saveLearningInputFromProto(req)
	if err != nil {
		return nil, toGRPCError(err)
	}
	conflictCode := codes.FailedPrecondition
	if in.CreateOnly || strings.TrimSpace(in.ID) == "" {
		conflictCode = codes.AlreadyExists
	}
	res, err := s.srv.SaveLearning(ctx, in, true)
	if err != nil {
		return nil, toGRPCErrorWithConflict(err, conflictCode)
	}
	return &pb.SaveLearningResponse{
		Learning: learningToProto(&res.Learning),
		Warning:  res.Warning,
		Similar:  similarRefsToProto(res.Similar),
	}, nil
}

func (s *kbServer) UpdateLearningStatus(ctx context.Context, req *pb.UpdateLearningStatusRequest) (*pb.UpdateLearningStatusResponse, error) {
	st, err := learningStatusFromProto(req.GetStatus())
	if err != nil {
		return nil, toGRPCError(err)
	}
	l, err := s.srv.UpdateLearningStatus(ctx, api.UpdateLearningStatusRequest{
		ID:     req.GetId(),
		Status: st,
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.UpdateLearningStatusResponse{Learning: learningToProto(&l)}, nil
}

func (s *kbServer) UpdateLearningProject(ctx context.Context, req *pb.UpdateLearningProjectRequest) (*pb.UpdateLearningProjectResponse, error) {
	l, err := s.srv.UpdateLearningProject(ctx, api.UpdateLearningProjectRequest{
		ID:      req.GetId(),
		Project: req.GetProject(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.UpdateLearningProjectResponse{Learning: learningToProto(&l)}, nil
}

func (s *kbServer) UpdateLearningLanguages(ctx context.Context, req *pb.UpdateLearningLanguagesRequest) (*pb.UpdateLearningLanguagesResponse, error) {
	l, err := s.srv.UpdateLearningLanguages(ctx, api.UpdateLearningLanguagesRequest{
		ID:        req.GetId(),
		Languages: req.GetLanguages(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.UpdateLearningLanguagesResponse{Learning: learningToProto(&l)}, nil
}

func (s *kbServer) UpdateLearningScope(ctx context.Context, req *pb.UpdateLearningScopeRequest) (*pb.UpdateLearningScopeResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	l, err := st.UpdateLearningScope(ctx, req.GetId(), req.GetProject(), req.GetLanguages())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.UpdateLearningScopeResponse{Learning: learningToProto(&l)}, nil
}

func (s *kbServer) MergeLearnings(ctx context.Context, req *pb.MergeLearningsRequest) (*pb.MergeLearningsResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	l, err := st.MergeAndDeleteCandidateLearning(ctx, req.GetSourceId(), req.GetTargetId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.MergeLearningsResponse{Learning: learningToProto(&l)}, nil
}

func (s *kbServer) DraftLearningMerge(ctx context.Context, req *pb.DraftLearningMergeRequest) (*pb.DraftLearningMergeResponse, error) {
	draft, err := s.srv.DraftLearningMerge(ctx, req.GetSourceIds())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.DraftLearningMergeResponse{
		SourceIds: draft.SourceIDs,
		Id:        draft.ID,
		Project:   draft.Project,
		Languages: draft.Languages,
		Category:  learningCategoryToProto(draft.Category),
		Title:     draft.Title,
		Content:   draft.Content,
		Evidence:  draft.Evidence,
		Status:    learningStatusToProto(draft.Status),
		Warnings:  draft.Warnings,
	}, nil
}

func (s *kbServer) ApplyLearningMerge(ctx context.Context, req *pb.ApplyLearningMergeRequest) (*pb.ApplyLearningMergeResponse, error) {
	if req.GetTarget() == nil {
		return nil, status.Error(codes.InvalidArgument, "target learning is required")
	}
	target, err := saveLearningInputFromProto(req.GetTarget())
	if err != nil {
		return nil, toGRPCError(err)
	}
	res, err := s.srv.ApplyLearningMerge(ctx, store.ConsolidateLearningsInput{
		SourceIDs: req.GetSourceIds(),
		Target:    target,
	})
	if err != nil {
		conflictCode := codes.FailedPrecondition
		if errors.Is(err, store.ErrConflict) && strings.Contains(err.Error(), "already exists") {
			conflictCode = codes.AlreadyExists
		}
		return nil, toGRPCErrorWithConflict(err, conflictCode)
	}
	return &pb.ApplyLearningMergeResponse{
		Learning:   learningToProto(&res.Learning),
		DeletedIds: res.DeletedIDs,
	}, nil
}

func (s *kbServer) DeleteLearning(ctx context.Context, req *pb.DeleteLearningRequest) (*pb.DeleteLearningResponse, error) {
	id := strings.TrimSpace(req.GetId())
	if err := s.srv.DeleteLearning(ctx, id); err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.DeleteLearningResponse{Deleted: id}, nil
}

func (s *kbServer) ListResources(ctx context.Context, req *pb.ListResourcesRequest) (*pb.ListResourcesResponse, error) {
	var topics []string
	if len(req.GetTopics()) > 0 {
		var err error
		topics, err = store.NormalizeResourceTopics(req.GetTopics())
		if err != nil {
			return nil, toGRPCError(err)
		}
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	scope := parseScopeFilter(req.GetProject(), req.GetIncludeGeneral(), req.GetLanguages(), req.GetLanguagesNone(), req.GetIncludeAgnostic())
	filter := store.ResourceFilter{
		Project:                 scope.project,
		GeneralOnly:             scope.generalOnly,
		IncludeGeneral:          scope.includeGeneral,
		Languages:               scope.languages,
		LanguageAgnosticOnly:    scope.languageAgnosticOnly,
		IncludeLanguageAgnostic: scope.includeLanguageAgnostic,
		Topics:                  topics,
		Query:                   strings.TrimSpace(req.GetQ()),
		Limit:                   int(req.GetLimit()),
	}

	rows, err := s.srv.ListResources(ctx, &filter)
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.Resource, 0, len(rows))
	for i := range rows {
		out = append(out, resourceToProto(&rows[i]))
	}
	resp := &pb.ListResourcesResponse{Resources: out}
	if req.GetIncludeFacets() {
		langs, err := st.ListResourceLanguages(ctx)
		if err != nil {
			return nil, toGRPCError(err)
		}
		topicFacets, err := st.ListResourceTopics(ctx)
		if err != nil {
			return nil, toGRPCError(err)
		}
		resp.Facets = &pb.ResourceFacets{
			Projects:  s.srv.ListProjectNames(ctx),
			Languages: langs,
			Topics:    topicFacets,
		}
	}
	return resp, nil
}

func (s *kbServer) GetResource(ctx context.Context, req *pb.GetResourceRequest) (*pb.GetResourceResponse, error) {
	res, err := s.srv.GetResource(ctx, req.GetId())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.GetResourceResponse{Resource: resourceToProto(&res)}, nil
}

func (s *kbServer) SaveResource(ctx context.Context, req *pb.SaveResourceRequest) (*pb.SaveResourceResponse, error) {
	res, err := s.srv.SaveResource(ctx, &store.SaveResourceInput{
		ID:          req.GetId(),
		Project:     req.GetProject(),
		Languages:   req.GetLanguages(),
		Topics:      req.GetTopics(),
		Title:       req.GetTitle(),
		URL:         req.GetUrl(),
		WhenToRead:  req.GetWhenToRead(),
		Notes:       req.GetNotes(),
		SourceAgent: req.GetSourceAgent(),
		AutoSlug:    true,
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SaveResourceResponse{Resource: resourceToProto(&res)}, nil
}

func (s *kbServer) DeleteResource(ctx context.Context, req *pb.DeleteResourceRequest) (*pb.DeleteResourceResponse, error) {
	id := strings.TrimSpace(req.GetId())
	if err := s.srv.DeleteResource(ctx, id); err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.DeleteResourceResponse{Deleted: id}, nil
}

func (s *kbServer) ListProjectAliases(ctx context.Context, _ *pb.ListProjectAliasesRequest) (*pb.ListProjectAliasesResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	aliases, err := st.ListProjectAliases(ctx)
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.ProjectAlias, 0, len(aliases))
	for i := range aliases {
		a := &aliases[i]
		out = append(out, &pb.ProjectAlias{
			Alias:     a.Alias,
			Canonical: a.Canonical,
			CreatedAt: toTimestamp(a.CreatedAt),
			UpdatedAt: toTimestamp(a.UpdatedAt),
		})
	}
	return &pb.ListProjectAliasesResponse{Aliases: out}, nil
}

func (s *kbServer) SetProjectAlias(ctx context.Context, req *pb.SetProjectAliasRequest) (*pb.SetProjectAliasResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	pa, err := st.SetProjectAlias(ctx, req.GetAlias(), req.GetCanonical())
	if err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.SetProjectAliasResponse{
		Alias: &pb.ProjectAlias{
			Alias:     pa.Alias,
			Canonical: pa.Canonical,
			CreatedAt: toTimestamp(pa.CreatedAt),
			UpdatedAt: toTimestamp(pa.UpdatedAt),
		},
	}, nil
}

func (s *kbServer) DeleteProjectAlias(ctx context.Context, req *pb.DeleteProjectAliasRequest) (*pb.DeleteProjectAliasResponse, error) {
	alias := strings.TrimSpace(req.GetAlias())
	if alias == "" {
		return nil, status.Error(codes.InvalidArgument, "alias is required")
	}
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	if err := st.DeleteProjectAlias(ctx, alias); err != nil {
		return nil, toGRPCError(err)
	}
	return &pb.DeleteProjectAliasResponse{Deleted: alias}, nil
}

func (s *kbServer) MergeProject(ctx context.Context, req *pb.MergeProjectRequest) (*pb.MergeProjectResponse, error) {
	st := s.srv.Store()
	if st == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	res, err := st.MergeProject(ctx, req.GetFrom(), req.GetTo())
	if err != nil {
		return nil, toGRPCError(err)
	}
	renamed := make([]*pb.RenamedDocument, 0, len(res.DocumentsRenamed))
	for _, r := range res.DocumentsRenamed {
		renamed = append(renamed, &pb.RenamedDocument{
			FromId: r.FromID,
			ToId:   r.ToID,
		})
	}
	return &pb.MergeProjectResponse{
		From:                  res.From,
		To:                    res.To,
		DocumentsMoved:        res.DocumentsMoved,
		DocumentsDeduplicated: res.DocumentsDeduplicated,
		DocumentsRenamed:      renamed,
		NotesMoved:            res.NotesMoved,
		BenchmarksMoved:       res.BenchmarksMoved,
		ChatsMoved:            res.ChatsMoved,
		GithubReposMoved:      res.GitHubReposMoved,
		ProjectReposMoved:     res.ProjectReposMoved,
		GithubItemsMoved:      res.GitHubItemsMoved,
		LearningsMoved:        res.LearningsMoved,
		ResourcesMoved:        res.ResourcesMoved,
		ReviewsMoved:          res.ReviewsMoved,
		TutorialsMoved:        res.TutorialsMoved,
		JobsMoved:             res.JobsMoved,
	}, nil
}

func (s *kbServer) Reembed(ctx context.Context, req *pb.ReembedRequest) (*pb.ReembedResponse, error) {
	target, err := reembedTargetFromProto(req.GetTarget())
	if err != nil {
		return nil, toGRPCError(err)
	}
	res, err := s.srv.Reembed(ctx, api.ReembedRequest{
		Target:    target,
		AfterID:   req.GetAfterId(),
		BatchSize: int(req.GetBatchSize()),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	results := make([]*pb.ReembedTableResult, 0, len(res.Results))
	for _, r := range res.Results {
		results = append(results, &pb.ReembedTableResult{
			Target:      reembedTargetToProto(r.Target),
			Processed:   clampInt32(r.Processed),
			Updated:     clampInt32(r.Updated),
			NextAfterId: r.NextAfterID,
			Done:        r.Done,
		})
	}
	return &pb.ReembedResponse{
		Results:          results,
		GlobalRulesReset: res.GlobalRulesReset,
	}, nil
}

type scopeFilter struct {
	project                 string
	generalOnly             bool
	includeGeneral          bool
	languages               []string
	languageAgnosticOnly    bool
	includeLanguageAgnostic bool
}

func parseScopeFilter(
	rawProject string,
	includeGeneral bool,
	languages []string,
	languagesNone bool,
	includeAgnostic bool,
) scopeFilter {
	var out scopeFilter
	p := strings.TrimSpace(rawProject)
	switch {
	case p == "" || strings.EqualFold(p, "all"):
	case strings.EqualFold(p, "general"):
		out.generalOnly = true
	default:
		out.project = p
		out.includeGeneral = includeGeneral
	}
	if languagesNone {
		out.languageAgnosticOnly = true
		return out
	}
	if len(languages) > 0 {
		out.languages = languages
		out.includeLanguageAgnostic = includeAgnostic
	}
	return out
}

func saveLearningInputFromProto(req *pb.SaveLearningRequest) (store.SaveLearningInput, error) {
	cat, err := learningCategoryFromProto(req.GetCategory())
	if err != nil {
		return store.SaveLearningInput{}, err
	}
	st, err := learningStatusFromProto(req.GetStatus())
	if err != nil {
		return store.SaveLearningInput{}, err
	}
	return store.SaveLearningInput{
		ID:          req.GetId(),
		Project:     req.GetProject(),
		Languages:   req.GetLanguages(),
		Category:    cat,
		Title:       req.GetTitle(),
		Content:     req.GetContent(),
		Evidence:    req.GetEvidence(),
		Status:      st,
		SourceAgent: req.GetSourceAgent(),
		CreateOnly:  req.GetCreateOnly(),
	}, nil
}
