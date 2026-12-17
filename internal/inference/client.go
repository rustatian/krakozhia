// Package inference calls Vertex AI Gemini and Discovery Engine Ranking endpoints
// for embeddings, JSON chat generation, and cross-encoder reranking.
package inference

import (
	"bytes"
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"math"
	"net"
	"net/http"
	"net/url"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"cloud.google.com/go/auth"
	"cloud.google.com/go/auth/credentials"
	"google.golang.org/genai"
)

const (
	// DefaultLocation is the Vertex AI location used for Gemini 4, gemini-embedding-2, and Discovery Engine Ranking.
	DefaultLocation = "global"
	// DefaultEmbedModel is the Vertex AI multimodal/text embedding model with native MRL 1024-dim output.
	DefaultEmbedModel = "gemini-embedding-2"
	// DefaultChatModel is the Vertex AI Gemini 4 model used for structured enrichment tasks.
	DefaultChatModel = "gemini-4-hydrogen"
	// DefaultRerankModel is the Vertex AI Discovery Engine cross-encoder reranker model.
	DefaultRerankModel = "semantic-ranker-default-004"
	// DefaultEmbedDimension matches the pgvector vector(1024) HNSW columns.
	DefaultEmbedDimension int32 = 1024

	// QueryPromptPrefix formats retrieval search queries for gemini-embedding-2.
	QueryPromptPrefix = "task: search result | query: "
	// DocumentPromptPrefix formats stored knowledge passages for gemini-embedding-2.
	DocumentPromptPrefix = "title: none | text: "

	vertexAuthScope               = "https://www.googleapis.com/auth/cloud-platform"
	defaultDiscoveryEngineBaseURL = "https://discoveryengine.googleapis.com"
	defaultTimeout                = 60 * time.Second
	defaultChatTemperature        = float32(0.2)
	defaultChatTopP               = float32(0.95)
	chatThinkingHeadroom          = 1024
	maxEmbedBatchItems            = 32
	maxEmbedBatchRunes            = 32000
	maxRerankRecords              = 1000
	minRerankProb                 = 1e-4
	maxRerankProb                 = 1 - minRerankProb
)

// Config configures the Vertex AI and Discovery Engine inference client.
type Config struct {
	Project        string
	Location       string
	EmbedModel     string
	ChatModel      string
	RerankModel    string
	EmbedDimension int32
	Timeout        time.Duration
	Credentials    *auth.Credentials
	HTTPClient     *http.Client
	VertexBaseURL  string
	RerankBaseURL  string
}

// RerankResult holds one scored candidate index returned by Rerank.
// Score is expressed as a log-odds logit so downstream sigmoid(logit + ln(prior)) math stays calibrated.
type RerankResult struct {
	Index int
	Score float64
}

// Client calls Vertex AI Gemini and Discovery Engine Ranking endpoints.
type Client struct {
	project       string
	location      string
	embedModel    string
	chatModel     string
	rerankModel   string
	embedDim      int32
	timeout       time.Duration
	creds         *auth.Credentials
	genai         *genai.Client
	rerankHTTP    *http.Client
	rerankBaseURL string
}

// New constructs a Vertex AI inference Client using Application Default Credentials when cfg.Credentials is nil.
func New(ctx context.Context, cfg Config) (*Client, error) {
	project := strings.TrimSpace(cfg.Project)
	if project == "" {
		return nil, errors.New("vertex AI project is required")
	}
	location := cmp.Or(strings.TrimSpace(cfg.Location), DefaultLocation)
	embedModel := cmp.Or(strings.TrimSpace(cfg.EmbedModel), DefaultEmbedModel)
	chatModel := cmp.Or(strings.TrimSpace(cfg.ChatModel), DefaultChatModel)
	rerankModel := cmp.Or(strings.TrimSpace(cfg.RerankModel), DefaultRerankModel)
	embedDim := cfg.EmbedDimension
	if embedDim <= 0 {
		embedDim = DefaultEmbedDimension
	}
	timeout := cfg.Timeout
	if timeout <= 0 {
		timeout = defaultTimeout
	}

	creds := cfg.Credentials
	if creds == nil {
		var err error
		creds, err = credentials.DetectDefault(&credentials.DetectOptions{
			Scopes: []string{vertexAuthScope},
		})
		if err != nil {
			return nil, fmt.Errorf("detect google cloud credentials: %w", err)
		}
	}

	rerankHTTP := cfg.HTTPClient
	if rerankHTTP == nil {
		rerankHTTP = &http.Client{Timeout: timeout}
	}

	genaiClient, err := genai.NewClient(ctx, &genai.ClientConfig{
		Backend:     genai.BackendVertexAI,
		Project:     project,
		Location:    location,
		Credentials: creds,
		HTTPClient:  cfg.HTTPClient,
		HTTPOptions: genai.HTTPOptions{
			BaseURL: strings.TrimRight(strings.TrimSpace(cfg.VertexBaseURL), "/"),
			Timeout: &timeout,
		},
	})
	if err != nil {
		return nil, fmt.Errorf("create vertex AI client: %w", err)
	}

	rerankBase := strings.TrimRight(cmp.Or(strings.TrimSpace(cfg.RerankBaseURL), defaultDiscoveryEngineBaseURL), "/")

	return &Client{
		project:       project,
		location:      location,
		embedModel:    embedModel,
		chatModel:     chatModel,
		rerankModel:   rerankModel,
		embedDim:      embedDim,
		timeout:       timeout,
		creds:         creds,
		genai:         genaiClient,
		rerankHTTP:    rerankHTTP,
		rerankBaseURL: rerankBase,
	}, nil
}

// Health verifies configuration and GCP token availability without issuing billable inference calls.
func (c *Client) Health(ctx context.Context) error {
	if c.creds == nil {
		return errors.New("google cloud credentials are not configured")
	}
	ctx, cancel := context.WithTimeout(ctx, c.timeout)
	defer cancel()
	tok, err := c.creds.Token(ctx)
	if err != nil {
		return fmt.Errorf("fetch google cloud token: %w", err)
	}
	if tok == nil || strings.TrimSpace(tok.Value) == "" {
		return errors.New("google cloud credentials returned empty access token")
	}
	return nil
}

// EmbedQuery embeds a search query with the gemini-embedding-2 retrieval query prompt prefix.
func (c *Client) EmbedQuery(ctx context.Context, text string) ([]float32, error) {
	return c.embedSingle(ctx, QueryPromptPrefix+text)
}

// EmbedDocument embeds a stored passage with the gemini-embedding-2 document prompt prefix.
func (c *Client) EmbedDocument(ctx context.Context, text string) ([]float32, error) {
	return c.embedSingle(ctx, DocumentPromptPrefix+text)
}

// EmbedDocuments embeds multiple passages in bounded batches via batchEmbedContents,
// falling back to single-item calls when a batch request fails with a non-timeout error.
func (c *Client) EmbedDocuments(ctx context.Context, texts []string) ([][]float32, error) {
	if len(texts) == 0 {
		return nil, nil
	}

	out := make([][]float32, 0, len(texts))
	for start := 0; start < len(texts); {
		end := start
		batchRunes := 0
		for end < len(texts) && end-start < maxEmbedBatchItems {
			n := utf8.RuneCountInString(texts[end])
			if end > start && batchRunes+n > maxEmbedBatchRunes {
				break
			}
			batchRunes += n
			end++
		}
		batch := texts[start:end]
		if len(batch) == 1 {
			vec, err := c.embedSingle(ctx, DocumentPromptPrefix+batch[0])
			if err != nil {
				return nil, err
			}
			out = append(out, vec)
			start = end
			continue
		}

		prefixed := make([]string, len(batch))
		for i, t := range batch {
			prefixed[i] = DocumentPromptPrefix + t
		}
		vecs, err := c.embedBatch(ctx, prefixed)
		if err == nil {
			out = append(out, vecs...)
			start = end
			continue
		}
		if ctx.Err() != nil || isTimeoutOrCancel(err) {
			return nil, err
		}
		for _, text := range prefixed {
			vec, singleErr := c.embedSingle(ctx, text)
			if singleErr != nil {
				return nil, singleErr
			}
			out = append(out, vec)
		}
		start = end
	}
	return out, nil
}

func (c *Client) embedSingle(ctx context.Context, input string) ([]float32, error) {
	vecs, err := c.embedBatch(ctx, []string{input})
	if err != nil {
		return nil, err
	}
	return vecs[0], nil
}

func (c *Client) embedBatch(ctx context.Context, inputs []string) ([][]float32, error) {
	ctx, cancel := context.WithTimeout(ctx, c.timeout)
	defer cancel()

	contents := make([]*genai.Content, len(inputs))
	for i, text := range inputs {
		contents[i] = genai.NewContentFromText(text, genai.RoleUser)
	}
	resp, err := c.genai.Models.EmbedContent(ctx, c.embedModel, contents, &genai.EmbedContentConfig{
		OutputDimensionality: new(c.embedDim),
	})
	if err != nil {
		return nil, fmt.Errorf("vertex embedContent: %w", err)
	}
	if resp == nil || len(resp.Embeddings) != len(inputs) {
		got := 0
		if resp != nil {
			got = len(resp.Embeddings)
		}
		return nil, fmt.Errorf("inference returned %d embeddings for %d inputs", got, len(inputs))
	}
	out := make([][]float32, len(inputs))
	for i, emb := range resp.Embeddings {
		if emb == nil || len(emb.Values) == 0 {
			return nil, fmt.Errorf("inference returned empty embedding at index %d", i)
		}
		out[i] = emb.Values
	}
	return out, nil
}

// ChatJSON sends a low-thinking Gemini 4 request with JSON MIME type enforcement and returns the trimmed JSON text.
func (c *Client) ChatJSON(ctx context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error) {
	ctx, cancel := context.WithTimeout(ctx, c.timeout)
	defer cancel()

	cfg := &genai.GenerateContentConfig{
		Temperature:      new(defaultChatTemperature),
		TopP:             new(defaultChatTopP),
		ResponseMIMEType: "application/json",
		ThinkingConfig: &genai.ThinkingConfig{
			ThinkingLevel: genai.ThinkingLevelLow,
		},
	}
	if strings.TrimSpace(systemPrompt) != "" {
		cfg.SystemInstruction = genai.NewContentFromText(systemPrompt, genai.RoleUser)
	}
	if maxTokens > 0 {
		// Gemini 4 includes low-level thinking tokens in MaxOutputTokens, so add fixed headroom.
		total := min(maxTokens, math.MaxInt32-chatThinkingHeadroom) + chatThinkingHeadroom
		cfg.MaxOutputTokens = int32(total)
	}

	resp, err := c.genai.Models.GenerateContent(ctx, c.chatModel, []*genai.Content{
		genai.NewContentFromText(userPrompt, genai.RoleUser),
	}, cfg)
	if err != nil {
		return "", fmt.Errorf("vertex generateContent: %w", err)
	}
	if resp == nil || len(resp.Candidates) == 0 {
		return "", errors.New("inference returned no chat candidates")
	}
	if resp.Candidates[0].FinishReason == genai.FinishReasonMaxTokens {
		return "", errors.New("inference truncated JSON response at max_tokens")
	}
	content := strings.TrimSpace(resp.Text())
	if rest, ok := strings.CutPrefix(content, "```"); ok {
		if _, after, ok := strings.Cut(rest, "\n"); ok {
			rest = after
		}
		content = strings.TrimSpace(strings.TrimSuffix(strings.TrimSpace(rest), "```"))
	}
	return content, nil
}

// ProbToLogit maps a calibrated [0, 1] probability into a clamped log-odds logit.
func ProbToLogit(p float64) (float64, error) {
	if math.IsNaN(p) || math.IsInf(p, 0) {
		return 0, fmt.Errorf("invalid rerank probability %v", p)
	}
	clamped := min(max(p, minRerankProb), maxRerankProb)
	return math.Log(clamped / (1 - clamped)), nil
}

// Rerank scores candidate passages against query using the Vertex AI Discovery Engine Ranking API
// and returns results sorted by descending log-odds score.
func (c *Client) Rerank(ctx context.Context, query string, docs []string) ([]RerankResult, error) {
	if len(docs) == 0 {
		return nil, nil
	}
	if len(docs) > maxRerankRecords {
		return nil, fmt.Errorf("rerank accepts at most %d records, got %d", maxRerankRecords, len(docs))
	}

	ctx, cancel := context.WithTimeout(ctx, c.timeout)
	defer cancel()

	tok, err := c.creds.Token(ctx)
	if err != nil {
		return nil, fmt.Errorf("fetch google cloud token for rerank: %w", err)
	}
	if tok == nil || strings.TrimSpace(tok.Value) == "" {
		return nil, errors.New("google cloud credentials returned empty access token")
	}

	type rankingRecord struct {
		ID      string `json:"id"`
		Title   string `json:"title,omitempty"`
		Content string `json:"content"`
	}
	records := make([]rankingRecord, len(docs))
	for i, doc := range docs {
		title, content := splitRerankRecord(doc)
		records[i] = rankingRecord{
			ID:      strconv.Itoa(i),
			Title:   title,
			Content: content,
		}
	}
	payload, err := json.Marshal(struct {
		Model                         string          `json:"model"`
		TopN                          int             `json:"topN"`
		Query                         string          `json:"query"`
		IgnoreRecordDetailsInResponse bool            `json:"ignoreRecordDetailsInResponse"`
		Records                       []rankingRecord `json:"records"`
	}{
		Model:                         c.rerankModel,
		TopN:                          len(docs),
		Query:                         query,
		IgnoreRecordDetailsInResponse: true,
		Records:                       records,
	})
	if err != nil {
		return nil, fmt.Errorf("marshal rerank request: %w", err)
	}

	// Discovery Engine's global endpoint always uses locations/global even when Gemini runs in a regional Vertex location.
	endpoint := fmt.Sprintf(
		"%s/v1/projects/%s/locations/%s/rankingConfigs/default_ranking_config:rank",
		c.rerankBaseURL,
		url.PathEscape(c.project),
		DefaultLocation,
	)
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, bytes.NewReader(payload))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer "+tok.Value)

	resp, err := c.rerankHTTP.Do(req)
	if err != nil {
		return nil, fmt.Errorf("discovery engine rank: %w", err)
	}
	defer func() { _ = resp.Body.Close() }()

	const maxRerankBody = 4 << 20
	raw, err := io.ReadAll(io.LimitReader(resp.Body, maxRerankBody+1))
	if err != nil {
		return nil, fmt.Errorf("read rank response: %w", err)
	}
	if len(raw) > maxRerankBody {
		return nil, fmt.Errorf("discovery engine rank response exceeded %d bytes", maxRerankBody)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, fmt.Errorf("discovery engine rank returned %d: %s", resp.StatusCode, strings.TrimSpace(string(raw)))
	}

	var decoded struct {
		Records []struct {
			ID    string  `json:"id"`
			Score float64 `json:"score"`
		} `json:"records"`
	}
	if err := json.Unmarshal(raw, &decoded); err != nil {
		return nil, fmt.Errorf("decode rank response: %w", err)
	}

	seen := make([]bool, len(docs))
	out := make([]RerankResult, 0, len(decoded.Records))
	for _, rec := range decoded.Records {
		idx, convErr := strconv.Atoi(rec.ID)
		if convErr != nil || idx < 0 || idx >= len(docs) || seen[idx] {
			return nil, fmt.Errorf("discovery engine returned invalid record id %q", rec.ID)
		}
		logit, scoreErr := ProbToLogit(rec.Score)
		if scoreErr != nil {
			return nil, scoreErr
		}
		seen[idx] = true
		out = append(out, RerankResult{Index: idx, Score: logit})
	}
	slices.SortFunc(out, func(a, b RerankResult) int {
		return cmp.Or(cmp.Compare(b.Score, a.Score), cmp.Compare(a.Index, b.Index))
	})
	return out, nil
}

func splitRerankRecord(doc string) (title, content string) {
	if before, after, ok := strings.Cut(doc, "\n"); ok {
		t := strings.TrimSpace(before)
		c := strings.TrimSpace(after)
		if t != "" && c != "" {
			return t, c
		}
	}
	return "", strings.TrimSpace(doc)
}

func isTimeoutOrCancel(err error) bool {
	if errors.Is(err, context.DeadlineExceeded) || errors.Is(err, context.Canceled) {
		return true
	}
	netErr, ok := errors.AsType[net.Error](err)
	return ok && netErr.Timeout()
}
