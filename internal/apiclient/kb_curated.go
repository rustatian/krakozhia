package apiclient

import (
	"context"
	"strings"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

// ListLearningsOptions configures server-side filtering for ListLearnings.
type ListLearningsOptions struct {
	Category        string
	Status          string
	Project         string
	IncludeGeneral  bool
	Languages       string
	IncludeAgnostic bool
	Limit           int
}

// ListResourcesOptions configures server-side filtering for ListResources.
type ListResourcesOptions struct {
	Project         string
	IncludeGeneral  bool
	Languages       string
	IncludeAgnostic bool
	Topics          string
	Query           string
	Limit           int
}

// RecordBenchmark records one numeric benchmark measurement.
func (c *Client) RecordBenchmark(ctx context.Context, in store.RecordBenchmarkInput) (store.Benchmark, error) {
	bStatus, err := benchmarkStatusToProto(in.Status)
	if err != nil {
		return store.Benchmark{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.RecordBenchmark(callCtx, &pb.RecordBenchmarkRequest{
		Project:     in.Project,
		Suite:       in.Suite,
		Metric:      in.Metric,
		Value:       in.Value,
		Unit:        in.Unit,
		BaselineId:  in.BaselineID,
		DeltaPct:    in.DeltaPct,
		GitCommit:   in.GitCommit,
		Branch:      in.Branch,
		Environment: in.Environment,
		Status:      bStatus,
		Notes:       in.Notes,
		DocumentId:  in.DocumentID,
		SourceAgent: in.SourceAgent,
		RecordedAt:  toTimestampPtr(in.RecordedAt),
	})
	if err != nil {
		return store.Benchmark{}, wrapGRPCError(callCtx, err)
	}
	return benchmarkFromProto(resp.GetBenchmark()), nil
}

// QueryBenchmarks lists recorded benchmark measurements matching f.
func (c *Client) QueryBenchmarks(ctx context.Context, f store.BenchmarkFilter) ([]store.Benchmark, error) {
	bStatus, err := benchmarkStatusToProto(f.Status)
	if err != nil {
		return nil, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.QueryBenchmarks(callCtx, &pb.QueryBenchmarksRequest{
		Project:    f.Project,
		Suite:      f.Suite,
		Metric:     f.Metric,
		Branch:     f.Branch,
		GitCommit:  f.GitCommit,
		Status:     bStatus,
		LatestOnly: f.LatestOnly,
		Limit:      clampInt32(f.Limit),
	})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	out := make([]store.Benchmark, 0, len(resp.GetBenchmarks()))
	for _, b := range resp.GetBenchmarks() {
		out = append(out, benchmarkFromProto(b))
	}
	return out, nil
}

// CompareBenchmarks fetches the historical benchmark series for project, suite, and metric.
func (c *Client) CompareBenchmarks(ctx context.Context, project, suite, metric string, limit int) ([]store.Benchmark, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.CompareBenchmarks(callCtx, &pb.CompareBenchmarksRequest{
		Project: project,
		Suite:   suite,
		Metric:  metric,
		Limit:   clampInt32(limit),
	})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	out := make([]store.Benchmark, 0, len(resp.GetBenchmarks()))
	for _, b := range resp.GetBenchmarks() {
		out = append(out, benchmarkFromProto(b))
	}
	return out, nil
}

// GetGlobalInstructions fetches stored global instructions at revision (or latest when 0).
func (c *Client) GetGlobalInstructions(ctx context.Context, revision int) (store.GlobalInstructions, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.GetGlobalInstructions(callCtx, &pb.GetGlobalInstructionsRequest{
		Revision: clampInt32(revision),
	})
	if err != nil {
		return store.GlobalInstructions{}, wrapGRPCError(callCtx, err)
	}
	if gi := globalInstructionsFromProto(resp.GetInstructions()); gi != nil {
		return *gi, nil
	}
	return store.GlobalInstructions{}, nil
}

// SaveGlobalInstructions uploads a new revision of global instructions.
func (c *Client) SaveGlobalInstructions(ctx context.Context, req api.SaveGlobalInstructionsRequest) (store.SaveGlobalInstructionsResult, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.SaveGlobalInstructions(callCtx, &pb.SaveGlobalInstructionsRequest{
		ContentMd:   req.ContentMD,
		SourceAgent: req.SourceAgent,
	})
	if err != nil {
		return store.SaveGlobalInstructionsResult{}, wrapGRPCError(callCtx, err)
	}
	return store.SaveGlobalInstructionsResult{
		Revision:    int(resp.GetRevision()),
		ContentHash: resp.GetContentHash(),
		Unchanged:   resp.GetUnchanged(),
	}, nil
}

// ListLearnings queries engineering learnings matching opts.
func (c *Client) ListLearnings(ctx context.Context, opts ListLearningsOptions) ([]store.Learning, error) {
	cat, err := learningCategoryToProto(opts.Category)
	if err != nil {
		return nil, err
	}
	var st pb.LearningStatus
	allStatuses := false
	if strings.EqualFold(strings.TrimSpace(opts.Status), "all") {
		allStatuses = true
	} else {
		st, err = learningStatusToProto(store.LearningStatus(opts.Status))
		if err != nil {
			return nil, err
		}
	}
	langs, langsNone, err := parseLanguagesFilter(opts.Languages)
	if err != nil {
		return nil, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.ListLearnings(callCtx, &pb.ListLearningsRequest{
		Project:         opts.Project,
		IncludeGeneral:  opts.IncludeGeneral,
		Languages:       langs,
		LanguagesNone:   langsNone,
		IncludeAgnostic: opts.IncludeAgnostic,
		Category:        cat,
		Status:          st,
		AllStatuses:     allStatuses,
		Limit:           clampInt32(opts.Limit),
	})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	out := make([]store.Learning, 0, len(resp.GetLearnings()))
	for _, l := range resp.GetLearnings() {
		out = append(out, learningFromProto(l))
	}
	return out, nil
}

// SaveLearning saves or updates an engineering learning.
func (c *Client) SaveLearning(ctx context.Context, req api.SaveLearningRequest) (api.SaveLearningResponse, error) {
	cat, err := learningCategoryToProto(req.Category)
	if err != nil {
		return api.SaveLearningResponse{}, err
	}
	st, err := learningStatusToProto(req.Status)
	if err != nil {
		return api.SaveLearningResponse{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.SaveLearning(callCtx, &pb.SaveLearningRequest{
		Id:          req.ID,
		Project:     req.Project,
		Languages:   req.Languages,
		Category:    cat,
		Title:       req.Title,
		Content:     req.Content,
		Evidence:    req.Evidence,
		Status:      st,
		SourceAgent: req.SourceAgent,
		CreateOnly:  req.CreateOnly,
	})
	if err != nil {
		return api.SaveLearningResponse{}, wrapGRPCError(callCtx, err)
	}
	return api.SaveLearningResponse{
		Learning: learningFromProto(resp.GetLearning()),
		Warning:  resp.GetWarning(),
		Similar:  similarRefsFromProto(resp.GetSimilar()),
	}, nil
}

// UpdateLearningStatus updates the status of a learning entry.
func (c *Client) UpdateLearningStatus(ctx context.Context, id string, status store.LearningStatus) (store.Learning, error) {
	st, err := learningStatusToProto(status)
	if err != nil {
		return store.Learning{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.UpdateLearningStatus(callCtx, &pb.UpdateLearningStatusRequest{
		Id:     id,
		Status: st,
	})
	if err != nil {
		return store.Learning{}, wrapGRPCError(callCtx, err)
	}
	return learningFromProto(resp.GetLearning()), nil
}

// UpdateLearningProject reassigns a learning entry to project.
func (c *Client) UpdateLearningProject(ctx context.Context, id, project string) (store.Learning, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.UpdateLearningProject(callCtx, &pb.UpdateLearningProjectRequest{
		Id:      id,
		Project: project,
	})
	if err != nil {
		return store.Learning{}, wrapGRPCError(callCtx, err)
	}
	return learningFromProto(resp.GetLearning()), nil
}

// UpdateLearningLanguages updates the language scope of a learning entry.
func (c *Client) UpdateLearningLanguages(ctx context.Context, id string, languages []string) (store.Learning, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.UpdateLearningLanguages(callCtx, &pb.UpdateLearningLanguagesRequest{
		Id:        id,
		Languages: languages,
	})
	if err != nil {
		return store.Learning{}, wrapGRPCError(callCtx, err)
	}
	return learningFromProto(resp.GetLearning()), nil
}

// DeleteLearning deletes a learning entry by ID.
func (c *Client) DeleteLearning(ctx context.Context, id string) error {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	_, err := c.kb.DeleteLearning(callCtx, &pb.DeleteLearningRequest{Id: id})
	return wrapGRPCError(callCtx, err)
}

// ListResources queries curated reading resources matching opts.
func (c *Client) ListResources(ctx context.Context, opts *ListResourcesOptions) ([]store.Resource, error) {
	var o ListResourcesOptions
	if opts != nil {
		o = *opts
	}
	langs, langsNone, err := parseLanguagesFilter(o.Languages)
	if err != nil {
		return nil, err
	}
	topics, err := parseTopicsFilter(o.Topics)
	if err != nil {
		return nil, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.ListResources(callCtx, &pb.ListResourcesRequest{
		Project:         o.Project,
		IncludeGeneral:  o.IncludeGeneral,
		Languages:       langs,
		LanguagesNone:   langsNone,
		IncludeAgnostic: o.IncludeAgnostic,
		Topics:          topics,
		Q:               o.Query,
		Limit:           clampInt32(o.Limit),
	})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	out := make([]store.Resource, 0, len(resp.GetResources()))
	for _, r := range resp.GetResources() {
		out = append(out, resourceFromProto(r))
	}
	return out, nil
}

// GetResource fetches a single curated resource by ID.
func (c *Client) GetResource(ctx context.Context, id string) (store.Resource, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.GetResource(callCtx, &pb.GetResourceRequest{Id: id})
	if err != nil {
		return store.Resource{}, wrapGRPCError(callCtx, err)
	}
	return resourceFromProto(resp.GetResource()), nil
}

// SaveResource creates or updates a curated reading resource.
func (c *Client) SaveResource(ctx context.Context, req *api.SaveResourceRequest) (store.Resource, error) {
	if req == nil {
		req = &api.SaveResourceRequest{}
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.SaveResource(callCtx, &pb.SaveResourceRequest{
		Id:          req.ID,
		Project:     req.Project,
		Languages:   req.Languages,
		Topics:      req.Topics,
		Title:       req.Title,
		Url:         req.URL,
		WhenToRead:  req.WhenToRead,
		Notes:       req.Notes,
		SourceAgent: req.SourceAgent,
	})
	if err != nil {
		return store.Resource{}, wrapGRPCError(callCtx, err)
	}
	return resourceFromProto(resp.GetResource()), nil
}

// DeleteResource deletes a curated resource by ID.
func (c *Client) DeleteResource(ctx context.Context, id string) error {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	_, err := c.kb.DeleteResource(callCtx, &pb.DeleteResourceRequest{Id: id})
	return wrapGRPCError(callCtx, err)
}

// ListProjectAliases lists all configured project slug aliases.
func (c *Client) ListProjectAliases(ctx context.Context) ([]store.ProjectAlias, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.ListProjectAliases(callCtx, &pb.ListProjectAliasesRequest{})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	out := make([]store.ProjectAlias, 0, len(resp.GetAliases()))
	for _, a := range resp.GetAliases() {
		if a == nil {
			continue
		}
		out = append(out, store.ProjectAlias{
			Alias:     a.GetAlias(),
			Canonical: a.GetCanonical(),
			CreatedAt: fromTimestamp(a.GetCreatedAt()),
			UpdatedAt: fromTimestamp(a.GetUpdatedAt()),
		})
	}
	return out, nil
}

// SetProjectAlias registers alias -> canonical project slug mapping.
func (c *Client) SetProjectAlias(ctx context.Context, alias, canonical string) (store.ProjectAlias, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.SetProjectAlias(callCtx, &pb.SetProjectAliasRequest{
		Alias:     alias,
		Canonical: canonical,
	})
	if err != nil {
		return store.ProjectAlias{}, wrapGRPCError(callCtx, err)
	}
	a := resp.GetAlias()
	if a == nil {
		return store.ProjectAlias{}, nil
	}
	return store.ProjectAlias{
		Alias:     a.GetAlias(),
		Canonical: a.GetCanonical(),
		CreatedAt: fromTimestamp(a.GetCreatedAt()),
		UpdatedAt: fromTimestamp(a.GetUpdatedAt()),
	}, nil
}

// DeleteProjectAlias removes a project slug alias.
func (c *Client) DeleteProjectAlias(ctx context.Context, alias string) error {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	_, err := c.kb.DeleteProjectAlias(callCtx, &pb.DeleteProjectAliasRequest{Alias: alias})
	return wrapGRPCError(callCtx, err)
}

// MergeProject consolidates all records from from into to.
func (c *Client) MergeProject(ctx context.Context, from, to string) (store.MergeProjectResult, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.MergeProject(callCtx, &pb.MergeProjectRequest{
		From: from,
		To:   to,
	})
	if err != nil {
		return store.MergeProjectResult{}, wrapGRPCError(callCtx, err)
	}
	renamed := make([]store.RenamedDocument, 0, len(resp.GetDocumentsRenamed()))
	for _, rn := range resp.GetDocumentsRenamed() {
		if rn == nil {
			continue
		}
		renamed = append(renamed, store.RenamedDocument{
			FromID: rn.GetFromId(),
			ToID:   rn.GetToId(),
		})
	}
	return store.MergeProjectResult{
		From:                  resp.GetFrom(),
		To:                    resp.GetTo(),
		DocumentsMoved:        resp.GetDocumentsMoved(),
		DocumentsDeduplicated: resp.GetDocumentsDeduplicated(),
		DocumentsRenamed:      renamed,
		NotesMoved:            resp.GetNotesMoved(),
		BenchmarksMoved:       resp.GetBenchmarksMoved(),
		ChatsMoved:            resp.GetChatsMoved(),
		GitHubReposMoved:      resp.GetGithubReposMoved(),
		ProjectReposMoved:     resp.GetProjectReposMoved(),
		GitHubItemsMoved:      resp.GetGithubItemsMoved(),
		LearningsMoved:        resp.GetLearningsMoved(),
		ResourcesMoved:        resp.GetResourcesMoved(),
		ReviewsMoved:          resp.GetReviewsMoved(),
		TutorialsMoved:        resp.GetTutorialsMoved(),
		JobsMoved:             resp.GetJobsMoved(),
	}, nil
}
