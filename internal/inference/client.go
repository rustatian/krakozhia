// Package inference calls an OpenAI-compatible llama-server endpoint for embeddings, chat, and reranking.
package inference

import (
	"bytes"
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"slices"
	"strings"
	"time"
	"unicode/utf8"
)

const (
	maxEmbedBatchItems     = 8
	maxEmbedBatchRunes     = 4000
	defaultChatTemperature = 0.2
	defaultChatTopP        = 0.95
)

// QueryInstruction is prepended to search queries for Qwen3-Embedding models.
const QueryInstruction = "Instruct: Given a search query, retrieve relevant technical documents, memory notes, and benchmark records\nQuery: "

// jsonObjectGrammar enforces a UTF-8 JSON object in llama-server GBNF
// (https://github.com/ggml-org/llama.cpp/blob/master/grammars/README.md#gbnf-guide).
// The root allows an optional ```json fence so instruction-tuned models keep their trained JSON formatting,
// and string escapes allow only \", \\, \n, and \t so backslash-heavy text such as LaTeX stays valid UTF-8.
const jsonObjectGrammar = `root   ::= ("` + "```json\\n" + `" object "` + "```" + `" ws) | object
value  ::= object | array | string | number | ("true" | "false" | "null") ws
object ::= "{" ws ( string ":" ws value ("," ws string ":" ws value)* )? "}" ws
array  ::= "[" ws ( value ("," ws value)* )? "]" ws
string ::= "\"" ( [^"\\\x7F\x00-\x1F] | "\\" ["\\nt] )* "\"" ws
number ::= ("-"? ([0-9] | [1-9] [0-9]{0,15})) ("." [0-9]+)? ([eE] [-+]? [0-9]{1,4})? ws
ws     ::= | " " | "\n" [ \t]{0,20}`

// Config configures the inference HTTP client.
type Config struct {
	BaseURL     string
	EmbedModel  string
	ChatModel   string
	RerankModel string
	Timeout     time.Duration
	HTTPClient  *http.Client
}

// RerankResult holds one scored candidate index returned by /v1/rerank.
type RerankResult struct {
	Index int
	Score float64
}

// Client calls llama-server endpoints.
type Client struct {
	baseURL     string
	embedModel  string
	chatModel   string
	rerankModel string
	timeout     time.Duration
	http        *http.Client
}

// New returns a configured inference Client.
func New(cfg Config) *Client {
	timeout := cfg.Timeout
	if timeout <= 0 {
		timeout = 30 * time.Second
	}
	hc := cfg.HTTPClient
	if hc == nil {
		hc = &http.Client{Timeout: timeout}
	}
	return &Client{
		baseURL:     strings.TrimRight(cfg.BaseURL, "/"),
		embedModel:  cfg.EmbedModel,
		chatModel:   cfg.ChatModel,
		rerankModel: cfg.RerankModel,
		timeout:     timeout,
		http:        hc,
	}
}

// Health checks GET /health on the inference server.
func (c *Client) Health(ctx context.Context) error {
	var resp struct {
		Status string `json:"status"`
	}
	if err := c.doJSON(ctx, http.MethodGet, "/health", nil, &resp); err != nil {
		return err
	}
	if resp.Status != "" && resp.Status != "ok" {
		return fmt.Errorf("inference health status %q", resp.Status)
	}
	return nil
}

// EmbedQuery embeds a search query with the Qwen3 query instruction prefix.
func (c *Client) EmbedQuery(ctx context.Context, text string) ([]float32, error) {
	return c.embed(ctx, QueryInstruction+text)
}

// EmbedDocument embeds a document chunk or memory note without a query prefix.
func (c *Client) EmbedDocument(ctx context.Context, text string) ([]float32, error) {
	return c.embed(ctx, text)
}

// EmbedDocuments embeds multiple document texts in bounded batches, falling back to single-item calls on batch rejection.
func (c *Client) EmbedDocuments(ctx context.Context, texts []string) ([][]float32, error) {
	if len(texts) == 0 {
		return nil, nil
	}
	if c.embedModel == "" {
		return nil, errors.New("embed model is not configured")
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
			vec, err := c.embed(ctx, batch[0])
			if err != nil {
				return nil, err
			}
			out = append(out, vec)
			start = end
			continue
		}

		vecs, err := c.embedBatch(ctx, batch)
		if err == nil {
			out = append(out, vecs...)
			start = end
			continue
		}
		if ctx.Err() != nil || isTimeoutOrCancel(err) {
			return nil, err
		}
		for _, text := range batch {
			vec, singleErr := c.embed(ctx, text)
			if singleErr != nil {
				return nil, singleErr
			}
			out = append(out, vec)
		}
		start = end
	}
	return out, nil
}

func isTimeoutOrCancel(err error) bool {
	if errors.Is(err, context.DeadlineExceeded) || errors.Is(err, context.Canceled) {
		return true
	}
	netErr, ok := errors.AsType[net.Error](err)
	return ok && netErr.Timeout()
}

func (c *Client) embedBatch(ctx context.Context, inputs []string) ([][]float32, error) {
	req := struct {
		Model string   `json:"model"`
		Input []string `json:"input"`
	}{Model: c.embedModel, Input: inputs}

	var resp struct {
		Data []struct {
			Index     *int      `json:"index"`
			Embedding []float32 `json:"embedding"`
		} `json:"data"`
	}
	if err := c.doJSON(ctx, http.MethodPost, "/v1/embeddings", req, &resp); err != nil {
		return nil, err
	}
	if len(resp.Data) != len(inputs) {
		return nil, fmt.Errorf("inference returned %d embeddings for %d inputs", len(resp.Data), len(inputs))
	}
	out := make([][]float32, len(inputs))
	for i, item := range resp.Data {
		idx := i
		if item.Index != nil {
			idx = *item.Index
		}
		if idx < 0 || idx >= len(inputs) || out[idx] != nil || len(item.Embedding) == 0 {
			return nil, fmt.Errorf("inference returned invalid batch embedding at index %d", idx)
		}
		out[idx] = item.Embedding
	}
	return out, nil
}

func (c *Client) embed(ctx context.Context, input string) ([]float32, error) {
	if c.embedModel == "" {
		return nil, errors.New("embed model is not configured")
	}
	req := struct {
		Model string `json:"model"`
		Input string `json:"input"`
	}{Model: c.embedModel, Input: input}

	var resp struct {
		Data []struct {
			Embedding []float32 `json:"embedding"`
		} `json:"data"`
	}
	if err := c.doJSON(ctx, http.MethodPost, "/v1/embeddings", req, &resp); err != nil {
		return nil, err
	}
	if len(resp.Data) == 0 || len(resp.Data[0].Embedding) == 0 {
		return nil, errors.New("inference returned empty embedding")
	}
	return resp.Data[0].Embedding, nil
}

// Chat sends a low-temperature chat completion request with reasoning disabled and returns the trimmed reply text.
func (c *Client) Chat(ctx context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error) {
	return c.chat(ctx, systemPrompt, userPrompt, maxTokens, false)
}

// ChatJSON sends a low-temperature chat completion request with UTF-8 JSON object grammar enforcement.
func (c *Client) ChatJSON(ctx context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error) {
	return c.chat(ctx, systemPrompt, userPrompt, maxTokens, true)
}

func (c *Client) chat(ctx context.Context, systemPrompt, userPrompt string, maxTokens int, jsonObject bool) (string, error) {
	if c.chatModel == "" {
		return "", errors.New("chat model is not configured")
	}
	type msg struct {
		Role    string `json:"role"`
		Content string `json:"content"`
	}
	req := struct {
		Model           string  `json:"model"`
		Temperature     float64 `json:"temperature"`
		TopP            float64 `json:"top_p,omitzero"`
		MaxTokens       int     `json:"max_tokens,omitzero"`
		ReasoningEffort string  `json:"reasoning_effort,omitempty"`
		Grammar         string  `json:"grammar,omitempty"`
		Messages        []msg   `json:"messages"`
	}{
		Model:           c.chatModel,
		Temperature:     defaultChatTemperature,
		TopP:            defaultChatTopP,
		MaxTokens:       maxTokens,
		ReasoningEffort: "none",
		Messages: []msg{
			{Role: "system", Content: systemPrompt},
			{Role: "user", Content: userPrompt},
		},
	}
	if jsonObject {
		req.Grammar = jsonObjectGrammar
	}

	var resp struct {
		Choices []struct {
			FinishReason string `json:"finish_reason"`
			Message      struct {
				Content string `json:"content"`
			} `json:"message"`
		} `json:"choices"`
	}
	if err := c.doJSON(ctx, http.MethodPost, "/v1/chat/completions", req, &resp); err != nil {
		return "", err
	}
	if len(resp.Choices) == 0 {
		return "", errors.New("inference returned no chat choices")
	}
	if jsonObject && resp.Choices[0].FinishReason == "length" {
		return "", errors.New("inference truncated JSON response at max_tokens")
	}
	content := strings.TrimSpace(resp.Choices[0].Message.Content)
	if jsonObject {
		content = stripJSONCodeFence(content)
	}
	return content, nil
}

func stripJSONCodeFence(s string) string {
	rest, ok := strings.CutPrefix(s, "```")
	if !ok {
		return s
	}
	if _, after, ok := strings.Cut(rest, "\n"); ok {
		rest = after
	}
	return strings.TrimSpace(strings.TrimSuffix(strings.TrimSpace(rest), "```"))
}

// Rerank scores documents against query via POST /v1/rerank and sorts highest score first.
func (c *Client) Rerank(ctx context.Context, query string, docs []string) ([]RerankResult, error) {
	if c.rerankModel == "" {
		return nil, errors.New("rerank model is not configured")
	}
	if len(docs) == 0 {
		return nil, nil
	}
	req := struct {
		Model     string   `json:"model"`
		Query     string   `json:"query"`
		Documents []string `json:"documents"`
	}{Model: c.rerankModel, Query: query, Documents: docs}

	var resp struct {
		Results []struct {
			Index          int     `json:"index"`
			RelevanceScore float64 `json:"relevance_score"`
		} `json:"results"`
	}
	if err := c.doJSON(ctx, http.MethodPost, "/v1/rerank", req, &resp); err != nil {
		return nil, err
	}
	out := make([]RerankResult, 0, len(resp.Results))
	for _, r := range resp.Results {
		out = append(out, RerankResult{Index: r.Index, Score: r.RelevanceScore})
	}
	slices.SortFunc(out, func(a, b RerankResult) int {
		return cmp.Or(cmp.Compare(b.Score, a.Score), cmp.Compare(a.Index, b.Index))
	})
	return out, nil
}

func (c *Client) doJSON(ctx context.Context, method, path string, body any, out any) error {
	if c.baseURL == "" {
		return errors.New("inference base URL is not configured")
	}
	ctx, cancel := context.WithTimeout(ctx, c.timeout)
	defer cancel()

	var reader io.Reader
	if body != nil {
		payload, err := json.Marshal(body)
		if err != nil {
			return fmt.Errorf("marshal request: %w", err)
		}
		reader = bytes.NewReader(payload)
	}
	req, err := http.NewRequestWithContext(ctx, method, c.baseURL+path, reader)
	if err != nil {
		return err
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	resp, err := c.http.Do(req)
	if err != nil {
		return fmt.Errorf("inference %s %s: %w", method, path, err)
	}
	defer func() { _ = resp.Body.Close() }()

	const maxInferenceBody = 4 << 20
	raw, err := io.ReadAll(io.LimitReader(resp.Body, maxInferenceBody+1))
	if err != nil {
		return fmt.Errorf("read %s response: %w", path, err)
	}
	if len(raw) > maxInferenceBody {
		return fmt.Errorf("inference %s %s response exceeded %d bytes", method, path, maxInferenceBody)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return fmt.Errorf("inference %s %s returned %d: %s", method, path, resp.StatusCode, strings.TrimSpace(string(raw)))
	}
	if out != nil {
		if err := json.Unmarshal(raw, out); err != nil {
			return fmt.Errorf("decode %s response: %w", path, err)
		}
	}
	return nil
}
