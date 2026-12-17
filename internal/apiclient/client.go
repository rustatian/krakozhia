// Package apiclient provides an authenticated HTTP and SSE client for the krakozhia REST API.
package apiclient

import (
	"bufio"
	"bytes"
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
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

const maxCLIResponseBytes int64 = 64 << 20

// Client calls the krakozhia REST API with bearer authentication.
type Client struct {
	baseURL          string
	token            string
	http             *http.Client
	maxResponseBytes int64
}

// New constructs a REST API client for baseURL and bearer token.
func New(baseURL, token string) *Client {
	return &Client{
		baseURL:          strings.TrimRight(baseURL, "/"),
		token:            token,
		http:             &http.Client{Timeout: 120 * time.Second},
		maxResponseBytes: maxCLIResponseBytes,
	}
}

// BaseURL returns the normalized base URL configured for this client.
func (c *Client) BaseURL() string {
	return c.baseURL
}

// SetTimeout updates the HTTP request timeout used for non-streaming API calls.
func (c *Client) SetTimeout(d time.Duration) {
	c.http.Timeout = d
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

	limit := c.maxResponseBytes
	if limit <= 0 {
		limit = maxCLIResponseBytes
	}
	raw, err := io.ReadAll(io.LimitReader(resp.Body, limit+1))
	if err != nil {
		return err
	}
	if int64(len(raw)) > limit {
		return fmt.Errorf("response body exceeds %d byte limit", limit)
	}
	if resp.StatusCode >= 300 {
		return formatAPIError(resp.StatusCode, raw)
	}
	if dst != nil && len(raw) > 0 {
		if err := json.Unmarshal(raw, dst); err != nil {
			return fmt.Errorf("decode response: %w", err)
		}
	}
	return nil
}

// HTTPError represents a non-2xx HTTP status returned by the krakozhia API.
type HTTPError struct {
	StatusCode int
	Message    string
}

func (e *HTTPError) Error() string { return e.Message }

func formatAPIError(statusCode int, raw []byte) error {
	var apiErr struct {
		Error    string `json:"error"`
		Findings []any  `json:"findings"`
	}
	if json.Unmarshal(raw, &apiErr) != nil || apiErr.Error == "" {
		return &HTTPError{StatusCode: statusCode, Message: fmt.Sprintf("http %d: %s", statusCode, strings.TrimSpace(string(raw)))}
	}
	if len(apiErr.Findings) > 0 {
		return &HTTPError{StatusCode: statusCode, Message: fmt.Sprintf("http %d: %s (%v)", statusCode, apiErr.Error, apiErr.Findings)}
	}
	return &HTTPError{StatusCode: statusCode, Message: fmt.Sprintf("http %d: %s", statusCode, apiErr.Error)}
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

// Reembed calls POST /api/v1/admin/reembed to backfill vector embeddings.
func (c *Client) Reembed(ctx context.Context, req server.ReembedRequest) (server.ReembedResponse, error) {
	var resp server.ReembedResponse
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/admin/reembed", req, &resp)
	return resp, err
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
func (c *Client) SaveLearning(ctx context.Context, req server.SaveLearningRequest) (server.SaveLearningResponse, error) {
	var out server.SaveLearningResponse
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/learnings", req, &out)
	return out, err
}

// UpdateLearningStatus calls POST /api/v1/learnings/status.
func (c *Client) UpdateLearningStatus(ctx context.Context, id string, status store.LearningStatus) (store.Learning, error) {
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

const (
	sseIdleTimeout   = 75 * time.Second
	maxSSEEventBytes = 16 << 20
)

var errMaxSSEEventSize = errors.New("sse event exceeds maximum buffer size")

func (c *Client) newSSEClient() (*http.Client, func()) {
	var transport http.RoundTripper
	cleanup := func() {}
	if base, ok := c.http.Transport.(*http.Transport); ok && base != nil {
		cloned := base.Clone()
		if cloned.ResponseHeaderTimeout == 0 {
			cloned.ResponseHeaderTimeout = 30 * time.Second
		}
		cleanup = cloned.CloseIdleConnections
		transport = cloned
	} else if c.http.Transport != nil {
		transport = c.http.Transport
	} else if def, ok := http.DefaultTransport.(*http.Transport); ok && def != nil {
		cloned := def.Clone()
		if cloned.ResponseHeaderTimeout == 0 {
			cloned.ResponseHeaderTimeout = 30 * time.Second
		}
		cleanup = cloned.CloseIdleConnections
		transport = cloned
	} else {
		fallback := &http.Transport{
			Proxy:                 http.ProxyFromEnvironment,
			ResponseHeaderTimeout: 30 * time.Second,
		}
		cleanup = fallback.CloseIdleConnections
		transport = fallback
	}
	return &http.Client{Timeout: 0, Transport: transport}, cleanup
}

// WatchReview streams GET /api/v1/reviews/{id}/events until an actionable review event or ctx cancellation.
func (c *Client) WatchReview(ctx context.Context, reviewID string, afterComment int64, ignoreApproved bool) (server.ReviewEvent, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" {
		return server.ReviewEvent{}, errors.New("review id is required")
	}
	if afterComment < 0 {
		return server.ReviewEvent{}, errors.New("after_comment must be non-negative")
	}

	sseClient, closeSSE := c.newSSEClient()
	defer closeSSE()

	baseQ := url.Values{}
	if afterComment > 0 {
		baseQ.Set("after_comment", strconv.FormatInt(afterComment, 10))
	}
	baseTarget := c.baseURL + "/api/v1/reviews/" + url.PathEscape(cleanID) + "/events"

	backoffs := []time.Duration{time.Second, 2 * time.Second, 5 * time.Second, 10 * time.Second}
	attempt := 0
	ignoreApprovedRev := 0

	for {
		attemptCtx, attemptCancel := context.WithCancel(ctx)
		idleTimer := time.AfterFunc(sseIdleTimeout, attemptCancel)

		q := baseQ.Clone()
		if ignoreApproved {
			q.Set("ignore_approved", "1")
			if ignoreApprovedRev > 0 {
				q.Set("ignore_approved_revision", strconv.Itoa(ignoreApprovedRev))
			}
		}
		target := baseTarget
		if encoded := q.Encode(); encoded != "" {
			target += "?" + encoded
		}
		req, err := http.NewRequestWithContext(attemptCtx, http.MethodGet, target, http.NoBody)
		if err != nil {
			idleTimer.Stop()
			attemptCancel()
			return server.ReviewEvent{}, err
		}
		req.Header.Set("Authorization", "Bearer "+c.token)
		req.Header.Set("Accept", "text/event-stream")
		req.Header.Set("Cache-Control", "no-cache")

		resp, err := sseClient.Do(req)
		if err != nil {
			idleTimer.Stop()
			attemptCancel()
			if ctx.Err() != nil {
				return server.ReviewEvent{}, ctx.Err()
			}
			if waitErr := sleepWithContext(ctx, backoffs[min(attempt, len(backoffs)-1)]); waitErr != nil {
				return server.ReviewEvent{}, waitErr
			}
			attempt++
			continue
		}

		if resp.StatusCode != http.StatusOK {
			idleTimer.Stop()
			raw, _ := io.ReadAll(io.LimitReader(resp.Body, 64<<10))
			_ = resp.Body.Close()
			attemptCancel()
			apiErr := formatAPIError(resp.StatusCode, raw)
			if resp.StatusCode >= 400 && resp.StatusCode < 500 &&
				resp.StatusCode != http.StatusTooManyRequests &&
				resp.StatusCode != http.StatusRequestTimeout {
				return server.ReviewEvent{}, apiErr
			}
			if waitErr := sleepWithContext(ctx, backoffs[min(attempt, len(backoffs)-1)]); waitErr != nil {
				return server.ReviewEvent{}, waitErr
			}
			attempt++
			continue
		}

		if status := strings.TrimSpace(resp.Header.Get("X-Review-Status")); status != "" && status != store.ReviewStatusApproved {
			ignoreApproved = false
			ignoreApprovedRev = 0
		}
		if ignoreApproved && ignoreApprovedRev == 0 {
			if rev, parseErr := strconv.Atoi(strings.TrimSpace(resp.Header.Get("X-Review-Revision"))); parseErr == nil && rev > 0 {
				ignoreApprovedRev = rev
			}
		}
		// Reset the idle watchdog on response headers and every SSE line (including keepalives).
		idleTimer.Reset(sseIdleTimeout)
		res, readErr := readActionableWatchEvent(resp.Body, ignoreApproved, ignoreApprovedRev, func() {
			idleTimer.Reset(sseIdleTimeout)
		})
		ignoreApproved = res.ignoreApproved
		if !ignoreApproved {
			ignoreApprovedRev = 0
		}
		idleTimer.Stop()
		_ = resp.Body.Close()
		attemptCancel()
		if readErr == nil {
			if res.event.AfterComment < afterComment {
				res.event.AfterComment = afterComment
			}
			return res.event, nil
		}
		if errors.Is(readErr, errMaxSSEEventSize) {
			return server.ReviewEvent{}, readErr
		}
		if ctx.Err() != nil {
			return server.ReviewEvent{}, ctx.Err()
		}
		waitDur := backoffs[min(attempt, len(backoffs)-1)]
		if res.progressed {
			attempt = 0
			waitDur = backoffs[0]
		}
		if waitErr := sleepWithContext(ctx, waitDur); waitErr != nil {
			return server.ReviewEvent{}, waitErr
		}
		attempt++
	}
}

func readSSELine(reader *bufio.Reader, maxBytes int) (string, error) {
	frag, err := reader.ReadSlice('\n')
	if !errors.Is(err, bufio.ErrBufferFull) {
		if len(frag) > maxBytes {
			return "", fmt.Errorf("%w (%d bytes)", errMaxSSEEventSize, len(frag))
		}
		return string(frag), err
	}
	var buf strings.Builder
	buf.Write(frag)
	for errors.Is(err, bufio.ErrBufferFull) {
		if buf.Len() > maxBytes {
			return "", fmt.Errorf("%w (%d bytes)", errMaxSSEEventSize, buf.Len())
		}
		frag, err = reader.ReadSlice('\n')
		buf.Write(frag)
	}
	if buf.Len() > maxBytes {
		return "", fmt.Errorf("%w (%d bytes)", errMaxSSEEventSize, buf.Len())
	}
	return buf.String(), err
}

type watchStreamResult struct {
	event          server.ReviewEvent
	progressed     bool
	ignoreApproved bool
}

func readActionableWatchEvent(r io.Reader, ignoreApproved bool, ignoreApprovedRev int, onLine func()) (watchStreamResult, error) {
	reader := bufio.NewReaderSize(r, 64<<10)

	var (
		eventName        string
		dataLines        []string
		eventBytes       int
		progressed       bool
		suppressApproved = ignoreApproved
	)

	dispatch := func() (server.ReviewEvent, bool) {
		if len(dataLines) == 0 {
			eventName = ""
			eventBytes = 0
			return server.ReviewEvent{}, false
		}
		payload := strings.Join(dataLines, "\n")
		curName := eventName
		eventName = ""
		dataLines = nil
		eventBytes = 0

		var ev server.ReviewEvent
		if err := json.Unmarshal([]byte(payload), &ev); err != nil {
			return server.ReviewEvent{}, false
		}
		progressed = true
		if ev.Event == "" {
			ev.Event = curName
		}
		if ev.Event == "revision.created" ||
			ev.Event == "revision.ready" ||
			(ev.Event == "review.status" && ev.Status != store.ReviewStatusApproved) ||
			(ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved && ignoreApprovedRev > 0 && ev.Revision > ignoreApprovedRev) {
			suppressApproved = false
		}
		if isAgentWakeupEvent(&ev, suppressApproved) {
			return ev, true
		}
		return server.ReviewEvent{}, false
	}

	for {
		line, err := readSSELine(reader, maxSSEEventBytes-eventBytes)
		if err != nil && !errors.Is(err, io.EOF) {
			return watchStreamResult{progressed: progressed, ignoreApproved: suppressApproved}, err
		}
		if line != "" {
			if onLine != nil {
				onLine()
			}
			trimmed := strings.TrimRight(line, "\r\n")
			switch {
			case trimmed == "":
				if ev, ok := dispatch(); ok {
					return watchStreamResult{event: ev, progressed: true, ignoreApproved: suppressApproved}, nil
				}
			case strings.HasPrefix(trimmed, ":"):
				if trimmed == ": keepalive" {
					progressed = true
				}
			default:
				eventBytes += len(trimmed)
				if eventBytes > maxSSEEventBytes {
					return watchStreamResult{progressed: progressed, ignoreApproved: suppressApproved}, fmt.Errorf("%w (%d bytes)", errMaxSSEEventSize, eventBytes)
				}
				field, val, hasColon := strings.Cut(trimmed, ":")
				if hasColon {
					val = strings.TrimPrefix(val, " ")
				}
				switch field {
				case "event":
					eventName = val
				case "data":
					dataLines = append(dataLines, val)
				}
			}
		}
		if errors.Is(err, io.EOF) {
			if ev, ok := dispatch(); ok {
				return watchStreamResult{event: ev, progressed: true, ignoreApproved: suppressApproved}, nil
			}
			return watchStreamResult{progressed: progressed, ignoreApproved: suppressApproved}, io.EOF
		}
	}
}

func isAgentWakeupEvent(ev *server.ReviewEvent, ignoreApproved bool) bool {
	switch ev.Event {
	case "comment.created", "comment.replied":
		return ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman
	case "agent_review.ready_for_triage", "findings.fix_approved":
		return true
	case "review.status":
		switch ev.Status {
		case store.ReviewStatusApproved:
			return !ignoreApproved
		case store.ReviewStatusChangesRequested, store.ReviewStatusArchived:
			return true
		}
	case "review.deleted":
		return true
	}
	return false
}

func sleepWithContext(ctx context.Context, d time.Duration) error {
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-t.C:
		return nil
	}
}
