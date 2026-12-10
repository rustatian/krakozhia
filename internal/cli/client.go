package cli

import (
	"bytes"
	"compress/gzip"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

// Client calls the krakozhia REST API with bearer authentication.
type Client struct {
	baseURL string
	token   string
	http    *http.Client
}

// NewClient constructs a REST API client for baseURL and bearer token.
func NewClient(baseURL, token string) *Client {
	return &Client{
		baseURL: strings.TrimRight(baseURL, "/"),
		token:   token,
		http:    &http.Client{Timeout: 120 * time.Second},
	}
}

func (c *Client) doJSON(ctx context.Context, method, path string, reqBody, dst any) error {
	return c.doRequest(ctx, method, path, reqBody, false, dst)
}

func (c *Client) doGzipJSON(ctx context.Context, method, path string, reqBody, dst any) error {
	return c.doRequest(ctx, method, path, reqBody, true, dst)
}

func (c *Client) doRequest(ctx context.Context, method, path string, reqBody any, compressGzip bool, dst any) error {
	var body io.Reader
	if reqBody != nil {
		var buf bytes.Buffer
		if compressGzip {
			gz := gzip.NewWriter(&buf)
			if err := json.NewEncoder(gz).Encode(reqBody); err != nil {
				_ = gz.Close()
				return fmt.Errorf("encode request: %w", err)
			}
			if err := gz.Close(); err != nil {
				return fmt.Errorf("compress request: %w", err)
			}
		} else {
			if err := json.NewEncoder(&buf).Encode(reqBody); err != nil {
				return fmt.Errorf("encode request: %w", err)
			}
		}
		body = &buf
	}
	req, err := http.NewRequestWithContext(ctx, method, c.baseURL+path, body)
	if err != nil {
		return err
	}
	req.Header.Set("Authorization", "Bearer "+c.token)
	if reqBody != nil {
		req.Header.Set("Content-Type", "application/json")
		if compressGzip {
			req.Header.Set("Content-Encoding", "gzip")
		}
	}

	resp, err := c.http.Do(req)
	if err != nil {
		return err
	}
	defer func() { _ = resp.Body.Close() }()

	raw, err := io.ReadAll(io.LimitReader(resp.Body, 8<<20))
	if err != nil {
		return err
	}
	if resp.StatusCode >= 300 {
		var apiErr struct {
			Error    string `json:"error"`
			Findings []any  `json:"findings"`
		}
		if json.Unmarshal(raw, &apiErr) == nil && apiErr.Error != "" {
			if len(apiErr.Findings) > 0 {
				return fmt.Errorf("http %d: %s (%v)", resp.StatusCode, apiErr.Error, apiErr.Findings)
			}
			return fmt.Errorf("http %d: %s", resp.StatusCode, apiErr.Error)
		}
		return fmt.Errorf("http %d: %s", resp.StatusCode, strings.TrimSpace(string(raw)))
	}
	if dst != nil && len(raw) > 0 {
		if err := json.Unmarshal(raw, dst); err != nil {
			return fmt.Errorf("decode response: %w", err)
		}
	}
	return nil
}

// Search queries /api/v1/search.
func (c *Client) Search(ctx context.Context, req server.SearchRequest) (server.SearchResponse, error) {
	var res server.SearchResponse
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/search", req, &res)
	return res, err
}

// FindRelated calls GET /api/v1/related.
func (c *Client) FindRelated(ctx context.Context, kind, id string, depth, limit int) (store.RelatedResult, error) {
	q := url.Values{}
	if kind != "" {
		q.Set("kind", kind)
	}
	q.Set("id", id)
	if depth > 0 {
		q.Set("depth", strconv.Itoa(depth))
	}
	if limit > 0 {
		q.Set("limit", strconv.Itoa(limit))
	}
	var out store.RelatedResult
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/related?"+q.Encode(), nil, &out)
	return out, err
}

// SaveDocument calls POST /api/v1/documents.
func (c *Client) SaveDocument(ctx context.Context, req server.SaveDocumentRequest) (store.SaveDocumentResult, error) {
	var res store.SaveDocumentResult
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/documents", req, &res)
	return res, err
}

// ListDocuments calls GET /api/v1/documents.
func (c *Client) ListDocuments(ctx context.Context, project, docType string, limit int) ([]store.Document, error) {
	q := url.Values{}
	if project != "" {
		q.Set("project", project)
	}
	if docType != "" {
		q.Set("type", docType)
	}
	if limit > 0 {
		q.Set("limit", strconv.Itoa(limit))
	}
	var out struct {
		Documents []store.Document `json:"documents"`
	}
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/documents?"+q.Encode(), nil, &out)
	return out.Documents, err
}

// GetDocument calls GET /api/v1/documents/get.
func (c *Client) GetDocument(ctx context.Context, id string, revision int) (server.GetDocumentResponse, error) {
	q := url.Values{}
	q.Set("id", id)
	if revision > 0 {
		q.Set("revision", strconv.Itoa(revision))
	}
	var out server.GetDocumentResponse
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/documents/get?"+q.Encode(), nil, &out)
	return out, err
}

// GetNote calls GET /api/v1/notes/get.
func (c *Client) GetNote(ctx context.Context, id string) (store.Note, error) {
	q := url.Values{}
	q.Set("id", id)
	var out store.Note
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/notes/get?"+q.Encode(), nil, &out)
	return out, err
}

func (c *Client) listHashes(ctx context.Context, path string) (map[string]string, error) {
	var out struct {
		Hashes map[string]string `json:"hashes"`
	}
	err := c.doJSON(ctx, http.MethodGet, path, nil, &out)
	if out.Hashes == nil {
		out.Hashes = map[string]string{}
	}
	return out.Hashes, err
}

// ListNoteHashes calls GET /api/v1/notes/hashes.
func (c *Client) ListNoteHashes(ctx context.Context) (map[string]string, error) {
	return c.listHashes(ctx, "/api/v1/notes/hashes")
}

// SyncNotes calls POST /api/v1/notes/sync.
func (c *Client) SyncNotes(ctx context.Context, req server.SyncNotesRequest) (server.SyncNotesResponse, error) {
	var out server.SyncNotesResponse
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/notes/sync", req, &out)
	return out, err
}

// ListChatHashes calls GET /api/v1/chats/hashes.
func (c *Client) ListChatHashes(ctx context.Context) (map[string]string, error) {
	return c.listHashes(ctx, "/api/v1/chats/hashes")
}

// IngestChats calls POST /api/v1/chats/ingest.
func (c *Client) IngestChats(ctx context.Context, req server.IngestChatsRequest) (server.IngestChatsResponse, error) {
	var out server.IngestChatsResponse
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/chats/ingest", req, &out)
	return out, err
}

// SyncGitHub calls POST /api/v1/github/sync.
func (c *Client) SyncGitHub(ctx context.Context) (githubsync.SyncSummary, error) {
	var out githubsync.SyncSummary
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/github/sync", nil, &out)
	return out, err
}

// RecordBenchmark calls POST /api/v1/benchmarks.
func (c *Client) RecordBenchmark(ctx context.Context, in store.RecordBenchmarkInput) (store.Benchmark, error) {
	var out store.Benchmark
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/benchmarks", in, &out)
	return out, err
}

// QueryBenchmarks calls GET /api/v1/benchmarks.
func (c *Client) QueryBenchmarks(ctx context.Context, f store.BenchmarkFilter) ([]store.Benchmark, error) {
	q := url.Values{}
	if f.Project != "" {
		q.Set("project", f.Project)
	}
	if f.Suite != "" {
		q.Set("suite", f.Suite)
	}
	if f.Metric != "" {
		q.Set("metric", f.Metric)
	}
	if f.Branch != "" {
		q.Set("branch", f.Branch)
	}
	if f.GitCommit != "" {
		q.Set("commit", f.GitCommit)
	}
	if f.Status != "" {
		q.Set("status", f.Status)
	}
	if f.LatestOnly {
		q.Set("latest", "true")
	}
	if f.Limit > 0 {
		q.Set("limit", strconv.Itoa(f.Limit))
	}
	var out struct {
		Benchmarks []store.Benchmark `json:"benchmarks"`
	}
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/benchmarks?"+q.Encode(), nil, &out)
	return out.Benchmarks, err
}

// CompareBenchmarks calls GET /api/v1/benchmarks/compare.
func (c *Client) CompareBenchmarks(ctx context.Context, project, suite, metric string, limit int) ([]store.Benchmark, error) {
	q := url.Values{}
	q.Set("project", project)
	q.Set("suite", suite)
	q.Set("metric", metric)
	if limit > 0 {
		q.Set("limit", strconv.Itoa(limit))
	}
	var out struct {
		Benchmarks []store.Benchmark `json:"benchmarks"`
	}
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/benchmarks/compare?"+q.Encode(), nil, &out)
	return out.Benchmarks, err
}

// GetBrief calls GET /api/v1/briefs.
func (c *Client) GetBrief(ctx context.Context, project string) (store.ProjectBrief, error) {
	q := url.Values{}
	q.Set("project", project)
	var out store.ProjectBrief
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/briefs?"+q.Encode(), nil, &out)
	return out, err
}

// GetGlobalInstructions calls GET /api/v1/instructions.
func (c *Client) GetGlobalInstructions(ctx context.Context, revision int) (store.GlobalInstructions, error) {
	path := "/api/v1/instructions"
	if revision > 0 {
		q := url.Values{}
		q.Set("revision", strconv.Itoa(revision))
		path += "?" + q.Encode()
	}
	var out store.GlobalInstructions
	err := c.doJSON(ctx, http.MethodGet, path, nil, &out)
	return out, err
}

// SaveGlobalInstructions calls POST /api/v1/instructions.
func (c *Client) SaveGlobalInstructions(ctx context.Context, req server.SaveGlobalInstructionsRequest) (store.SaveGlobalInstructionsResult, error) {
	var out store.SaveGlobalInstructionsResult
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/instructions", req, &out)
	return out, err
}

// ListLearningsOptions filters GET /api/v1/learnings queries.
type ListLearningsOptions struct {
	Category        string
	Status          string
	Project         string
	IncludeGeneral  bool
	Languages       string
	IncludeAgnostic bool
	Limit           int
}

// ListLearnings calls GET /api/v1/learnings.
func (c *Client) ListLearnings(ctx context.Context, opts ListLearningsOptions) ([]store.Learning, error) {
	q := url.Values{}
	if opts.Category != "" {
		q.Set("category", opts.Category)
	}
	if opts.Status != "" {
		q.Set("status", opts.Status)
	}
	if opts.Project != "" {
		q.Set("project", opts.Project)
	}
	if opts.IncludeGeneral {
		q.Set("include_general", "true")
	}
	if opts.Languages != "" {
		q.Set("languages", opts.Languages)
	}
	if opts.IncludeAgnostic {
		q.Set("include_agnostic", "true")
	}
	if opts.Limit > 0 {
		q.Set("limit", strconv.Itoa(opts.Limit))
	}
	path := "/api/v1/learnings"
	if encoded := q.Encode(); encoded != "" {
		path += "?" + encoded
	}
	var out struct {
		Learnings []store.Learning `json:"learnings"`
	}
	err := c.doJSON(ctx, http.MethodGet, path, nil, &out)
	return out.Learnings, err
}

// SaveLearning calls POST /api/v1/learnings.
func (c *Client) SaveLearning(ctx context.Context, req server.SaveLearningRequest) (store.Learning, error) {
	var out store.Learning
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/learnings", req, &out)
	return out, err
}

// UpdateLearningStatus calls POST /api/v1/learnings/status.
func (c *Client) UpdateLearningStatus(ctx context.Context, id, status string) (store.Learning, error) {
	var out store.Learning
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/learnings/status", server.UpdateLearningStatusRequest{
		ID:     id,
		Status: status,
	}, &out)
	return out, err
}

// UpdateLearningProject calls POST /api/v1/learnings/project.
func (c *Client) UpdateLearningProject(ctx context.Context, id, project string) (store.Learning, error) {
	var out store.Learning
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/learnings/project", server.UpdateLearningProjectRequest{
		ID:      id,
		Project: project,
	}, &out)
	return out, err
}

// UpdateLearningLanguages calls POST /api/v1/learnings/languages.
func (c *Client) UpdateLearningLanguages(ctx context.Context, id string, languages []string) (store.Learning, error) {
	var out store.Learning
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/learnings/languages", server.UpdateLearningLanguagesRequest{
		ID:        id,
		Languages: languages,
	}, &out)
	return out, err
}

// DeleteLearning calls DELETE /api/v1/learnings.
func (c *Client) DeleteLearning(ctx context.Context, id string) error {
	q := url.Values{}
	q.Set("id", id)
	return c.doJSON(ctx, http.MethodDelete, "/api/v1/learnings?"+q.Encode(), nil, nil)
}

// ListResourcesOptions filters GET /api/v1/resources queries.
type ListResourcesOptions struct {
	Project         string
	IncludeGeneral  bool
	Languages       string
	IncludeAgnostic bool
	Topics          string
	Query           string
	Limit           int
}

// ListResources calls GET /api/v1/resources.
func (c *Client) ListResources(ctx context.Context, opts *ListResourcesOptions) ([]store.Resource, error) {
	if opts == nil {
		opts = &ListResourcesOptions{}
	}
	q := url.Values{}
	if opts.Project != "" {
		q.Set("project", opts.Project)
	}
	if opts.IncludeGeneral {
		q.Set("include_general", "true")
	}
	if opts.Languages != "" {
		q.Set("languages", opts.Languages)
	}
	if opts.IncludeAgnostic {
		q.Set("include_agnostic", "true")
	}
	if opts.Topics != "" {
		q.Set("topics", opts.Topics)
	}
	if opts.Query != "" {
		q.Set("q", opts.Query)
	}
	if opts.Limit > 0 {
		q.Set("limit", strconv.Itoa(opts.Limit))
	}
	path := "/api/v1/resources"
	if encoded := q.Encode(); encoded != "" {
		path += "?" + encoded
	}
	var out struct {
		Resources []store.Resource `json:"resources"`
	}
	err := c.doJSON(ctx, http.MethodGet, path, nil, &out)
	return out.Resources, err
}

// GetResource calls GET /api/v1/resources/get.
func (c *Client) GetResource(ctx context.Context, id string) (store.Resource, error) {
	q := url.Values{}
	q.Set("id", id)
	var out store.Resource
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/resources/get?"+q.Encode(), nil, &out)
	return out, err
}

// SaveResource calls POST /api/v1/resources.
func (c *Client) SaveResource(ctx context.Context, req *server.SaveResourceRequest) (store.Resource, error) {
	var out store.Resource
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/resources", req, &out)
	return out, err
}

// DeleteResource calls DELETE /api/v1/resources.
func (c *Client) DeleteResource(ctx context.Context, id string) error {
	q := url.Values{}
	q.Set("id", id)
	return c.doJSON(ctx, http.MethodDelete, "/api/v1/resources?"+q.Encode(), nil, nil)
}

// ListProjectAliases calls GET /api/v1/projects/aliases.
func (c *Client) ListProjectAliases(ctx context.Context) ([]store.ProjectAlias, error) {
	var out struct {
		Aliases []store.ProjectAlias `json:"aliases"`
	}
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/projects/aliases", nil, &out)
	return out.Aliases, err
}

// SetProjectAlias calls POST /api/v1/projects/aliases.
func (c *Client) SetProjectAlias(ctx context.Context, alias, canonical string) (store.ProjectAlias, error) {
	var out store.ProjectAlias
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/projects/aliases", server.SetProjectAliasRequest{
		Alias:     alias,
		Canonical: canonical,
	}, &out)
	return out, err
}

// DeleteProjectAlias calls DELETE /api/v1/projects/aliases.
func (c *Client) DeleteProjectAlias(ctx context.Context, alias string) error {
	q := url.Values{}
	q.Set("alias", alias)
	return c.doJSON(ctx, http.MethodDelete, "/api/v1/projects/aliases?"+q.Encode(), nil, nil)
}

// MergeProject calls POST /api/v1/projects/merge.
func (c *Client) MergeProject(ctx context.Context, from, to string) (store.MergeProjectResult, error) {
	var out store.MergeProjectResult
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/projects/merge", server.MergeProjectRequest{
		From: from,
		To:   to,
	}, &out)
	return out, err
}

// CreateReview uploads a gzipped review snapshot to POST /api/v1/reviews.
func (c *Client) CreateReview(ctx context.Context, req *server.CreateReviewRequest) (server.CreateReviewResponse, error) {
	var out server.CreateReviewResponse
	err := c.doGzipJSON(ctx, http.MethodPost, "/api/v1/reviews", req, &out)
	return out, err
}

// AddReviewRevision uploads a gzipped revision snapshot to POST /api/v1/reviews/{id}/revisions.
func (c *Client) AddReviewRevision(ctx context.Context, reviewID string, req *server.AddReviewRevisionRequest) (server.CreateReviewResponse, error) {
	var out server.CreateReviewResponse
	err := c.doGzipJSON(ctx, http.MethodPost, "/api/v1/reviews/"+url.PathEscape(reviewID)+"/revisions", req, &out)
	return out, err
}

// ListReviews calls GET /api/v1/reviews.
func (c *Client) ListReviews(ctx context.Context, project, status string, limit int) ([]server.ReviewSummaryResponse, error) {
	q := url.Values{}
	if project != "" {
		q.Set("project", project)
	}
	if status != "" {
		q.Set("status", status)
	}
	if limit > 0 {
		q.Set("limit", strconv.Itoa(limit))
	}
	path := "/api/v1/reviews"
	if encoded := q.Encode(); encoded != "" {
		path += "?" + encoded
	}
	var out struct {
		Reviews []server.ReviewSummaryResponse `json:"reviews"`
	}
	err := c.doJSON(ctx, http.MethodGet, path, nil, &out)
	return out.Reviews, err
}

// DeleteReview calls DELETE /api/v1/reviews/{id}.
func (c *Client) DeleteReview(ctx context.Context, id string) error {
	return c.doJSON(ctx, http.MethodDelete, "/api/v1/reviews/"+url.PathEscape(id), nil, nil)
}
