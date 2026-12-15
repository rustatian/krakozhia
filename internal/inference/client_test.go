package inference_test

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/inference"
)

func TestEmbedQueryAndDocument(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name      string
		isQuery   bool
		input     string
		wantInput string
		status    int
		respBody  string
		wantVec   []float32
		wantErr   bool
	}{
		{
			name:      "query adds instruction prefix",
			isQuery:   true,
			input:     "pgvector tuning",
			wantInput: inference.QueryInstruction + "pgvector tuning",
			status:    http.StatusOK,
			respBody:  `{"data":[{"embedding":[0.1,0.2,0.3]}]}`,
			wantVec:   []float32{0.1, 0.2, 0.3},
		},
		{
			name:      "document uses raw input",
			isQuery:   false,
			input:     "chunk text",
			wantInput: "chunk text",
			status:    http.StatusOK,
			respBody:  `{"data":[{"embedding":[0.4,0.5]}]}`,
			wantVec:   []float32{0.4, 0.5},
		},
		{
			name:     "non-200 status fails",
			isQuery:  true,
			input:    "fail",
			status:   http.StatusBadGateway,
			respBody: `upstream error`,
			wantErr:  true,
		},
		{
			name:     "empty embedding fails",
			isQuery:  false,
			input:    "empty",
			status:   http.StatusOK,
			respBody: `{"data":[{"embedding":[]}]}`,
			wantErr:  true,
		},
		{
			name:     "malformed json fails",
			isQuery:  false,
			input:    "bad",
			status:   http.StatusOK,
			respBody: `{not-json`,
			wantErr:  true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.URL.Path != "/v1/embeddings" || r.Method != http.MethodPost {
					t.Fatalf("unexpected request: %s %s", r.Method, r.URL.Path)
				}
				var req struct {
					Model string `json:"model"`
					Input string `json:"input"`
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					t.Fatalf("decode request: %v", err)
				}
				if req.Model != "qwen3-embedding-0.6b" {
					t.Fatalf("model = %q, want qwen3-embedding-0.6b", req.Model)
				}
				if tc.wantInput != "" && req.Input != tc.wantInput {
					t.Fatalf("input = %q, want %q", req.Input, tc.wantInput)
				}
				w.WriteHeader(tc.status)
				_, _ = w.Write([]byte(tc.respBody))
			}))
			defer srv.Close()

			c := inference.New(inference.Config{
				BaseURL:     srv.URL,
				EmbedModel:  "qwen3-embedding-0.6b",
				ChatModel:   "qwen3-4b-instruct",
				RerankModel: "bge-reranker-v2-m3",
				Timeout:     2 * time.Second,
			})

			var (
				got []float32
				err error
			)
			if tc.isQuery {
				got, err = c.EmbedQuery(context.Background(), tc.input)
			} else {
				got, err = c.EmbedDocument(context.Background(), tc.input)
			}
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got nil")
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
			if !slices.Equal(got, tc.wantVec) {
				t.Fatalf("vec = %v, want %v", got, tc.wantVec)
			}
		})
	}
}

func TestEmbedDocumentsBatchingAndFallback(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name      string
		inputs    []string
		handler   func(t *testing.T, calls *atomic.Int32) http.HandlerFunc
		timeout   time.Duration
		wantCalls int32
		wantVecs  [][]float32
		wantErr   bool
	}{
		{
			name:   "empty input skips http",
			inputs: nil,
			handler: func(t *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, r *http.Request) {
					calls.Add(1)
					w.WriteHeader(http.StatusInternalServerError)
				}
			},
			wantCalls: 0,
			wantVecs:  nil,
		},
		{
			name:   "batches small texts in one request and respects out-of-order indices",
			inputs: []string{"doc a", "doc b", "doc c"},
			handler: func(t *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, r *http.Request) {
					calls.Add(1)
					var req struct {
						Model string   `json:"model"`
						Input []string `json:"input"`
					}
					if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
						t.Errorf("decode batch request: %v", err)
						w.WriteHeader(http.StatusBadRequest)
						return
					}
					if req.Model != "qwen3-embedding-0.6b" || !slices.Equal(req.Input, []string{"doc a", "doc b", "doc c"}) {
						t.Errorf("unexpected batch payload: %+v", req)
					}
					_, _ = w.Write([]byte(`{"data":[{"index":2,"embedding":[0.3]},{"index":0,"embedding":[0.1]},{"index":1,"embedding":[0.2]}]}`))
				}
			},
			wantCalls: 1,
			wantVecs:  [][]float32{{0.1}, {0.2}, {0.3}},
		},
		{
			name:   "splits large rune inputs into multiple bounded batches",
			inputs: []string{strings.Repeat("a", 2500), strings.Repeat("b", 2500), strings.Repeat("c", 1000)},
			handler: func(t *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, r *http.Request) {
					calls.Add(1)
					var raw struct {
						Input json.RawMessage `json:"input"`
					}
					if err := json.NewDecoder(r.Body).Decode(&raw); err != nil {
						w.WriteHeader(http.StatusBadRequest)
						return
					}
					var single string
					if json.Unmarshal(raw.Input, &single) == nil {
						_, _ = w.Write([]byte(`{"data":[{"index":0,"embedding":[1.0]}]}`))
						return
					}
					var list []string
					if err := json.Unmarshal(raw.Input, &list); err != nil {
						w.WriteHeader(http.StatusBadRequest)
						return
					}
					data := make([]map[string]any, len(list))
					for i := range list {
						data[i] = map[string]any{"index": i, "embedding": []float32{float32(i + 2)}}
					}
					_ = json.NewEncoder(w).Encode(map[string]any{"data": data})
				}
			},
			wantCalls: 2,
			wantVecs:  [][]float32{{1.0}, {2.0}, {3.0}},
		},
		{
			name:   "falls back to single-item calls when batch endpoint rejects array input",
			inputs: []string{"one", "two"},
			handler: func(t *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, r *http.Request) {
					calls.Add(1)
					var raw struct {
						Input json.RawMessage `json:"input"`
					}
					if err := json.NewDecoder(r.Body).Decode(&raw); err != nil {
						w.WriteHeader(http.StatusBadRequest)
						return
					}
					var single string
					if json.Unmarshal(raw.Input, &single) != nil {
						w.WriteHeader(http.StatusBadRequest)
						_, _ = w.Write([]byte(`batch input unsupported`))
						return
					}
					val := float32(0.5)
					if single == "two" {
						val = 0.9
					}
					_ = json.NewEncoder(w).Encode(map[string]any{
						"data": []map[string]any{{"index": 0, "embedding": []float32{val}}},
					})
				}
			},
			wantCalls: 3,
			wantVecs:  [][]float32{{0.5}, {0.9}},
		},
		{
			name:   "batch timeout aborts without retrying single-item calls",
			inputs: []string{"slow one", "slow two"},
			handler: func(t *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, r *http.Request) {
					calls.Add(1)
					time.Sleep(120 * time.Millisecond)
					w.WriteHeader(http.StatusOK)
				}
			},
			timeout:   30 * time.Millisecond,
			wantCalls: 1,
			wantErr:   true,
		},
		{
			name:   "returns error when both batch and single-item fallback fail",
			inputs: []string{"bad one", "bad two"},
			handler: func(t *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, r *http.Request) {
					calls.Add(1)
					w.WriteHeader(http.StatusBadRequest)
					_, _ = w.Write([]byte(`bad request`))
				}
			},
			wantCalls: 2,
			wantErr:   true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			var calls atomic.Int32
			srv := httptest.NewServer(tc.handler(t, &calls))
			defer srv.Close()

			timeout := tc.timeout
			if timeout == 0 {
				timeout = 2 * time.Second
			}
			c := inference.New(inference.Config{
				BaseURL:    srv.URL,
				EmbedModel: "qwen3-embedding-0.6b",
				Timeout:    timeout,
			})
			got, err := c.EmbedDocuments(t.Context(), tc.inputs)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got %v", got)
				}
				if gotCalls := calls.Load(); gotCalls != tc.wantCalls {
					t.Fatalf("HTTP calls on error = %d, want %d", gotCalls, tc.wantCalls)
				}
				return
			}
			if err != nil {
				t.Fatalf("EmbedDocuments() err = %v", err)
			}
			if gotCalls := calls.Load(); gotCalls != tc.wantCalls {
				t.Fatalf("HTTP calls = %d, want %d", gotCalls, tc.wantCalls)
			}
			if len(got) != len(tc.wantVecs) {
				t.Fatalf("len(got) = %d, want %d", len(got), len(tc.wantVecs))
			}
			for i := range got {
				if !slices.Equal(got[i], tc.wantVecs[i]) {
					t.Fatalf("vec[%d] = %v, want %v", i, got[i], tc.wantVecs[i])
				}
			}
		})
	}
}

func TestChatAndRerankAndHealth(t *testing.T) {
	t.Parallel()

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/health":
			w.WriteHeader(http.StatusOK)
			_, _ = w.Write([]byte(`{"status":"ok"}`))
		case "/v1/chat/completions":
			var req struct {
				Model           string  `json:"model"`
				Temperature     float64 `json:"temperature"`
				TopP            float64 `json:"top_p"`
				MaxTokens       int     `json:"max_tokens"`
				ReasoningEffort string  `json:"reasoning_effort"`
				Grammar         string  `json:"grammar"`
				ResponseFormat  *struct {
					Type string `json:"type"`
				} `json:"response_format"`
				Messages []struct {
					Role    string `json:"role"`
					Content string `json:"content"`
				} `json:"messages"`
			}
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				t.Fatalf("decode chat: %v", err)
			}
			if req.Model != "qwen3-4b-instruct" || req.MaxTokens != 64 || req.Temperature != 0.2 || req.TopP != 0.95 || req.ReasoningEffort != "none" || len(req.Messages) != 2 {
				t.Fatalf("unexpected chat payload: %+v", req)
			}
			if req.ResponseFormat != nil {
				t.Fatalf("unexpected response_format: %+v", req.ResponseFormat)
			}
			if req.Grammar != "" {
				_, _ = w.Write([]byte(`{"choices":[{"finish_reason":"stop","message":{"content":"{\"ok\":true}"}}]}`))
				return
			}
			_, _ = w.Write([]byte(`{"choices":[{"finish_reason":"stop","message":{"content":"  Summary line.  "}}]}`))
		case "/v1/rerank":
			var req struct {
				Model     string   `json:"model"`
				Query     string   `json:"query"`
				Documents []string `json:"documents"`
			}
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				t.Fatalf("decode rerank: %v", err)
			}
			if req.Model != "bge-reranker-v2-m3" || req.Query != "pgvector" || len(req.Documents) != 2 {
				t.Fatalf("unexpected rerank payload: %+v", req)
			}
			_, _ = w.Write([]byte(`{"results":[{"index":1,"relevance_score":0.12},{"index":0,"relevance_score":0.95}]}`))
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer srv.Close()

	c := inference.New(inference.Config{
		BaseURL:     srv.URL,
		EmbedModel:  "qwen3-embedding-0.6b",
		ChatModel:   "qwen3-4b-instruct",
		RerankModel: "bge-reranker-v2-m3",
		Timeout:     2 * time.Second,
	})

	if err := c.Health(t.Context()); err != nil {
		t.Fatalf("Health() = %v", err)
	}
	reply, err := c.Chat(t.Context(), "sys", "usr", 64)
	if err != nil {
		t.Fatalf("Chat() = %v", err)
	}
	if reply != "Summary line." {
		t.Fatalf("Chat() = %q, want %q", reply, "Summary line.")
	}
	jsonReply, err := c.ChatJSON(t.Context(), "sys", "usr", 64)
	if err != nil {
		t.Fatalf("ChatJSON() = %v", err)
	}
	if jsonReply != `{"ok":true}` {
		t.Fatalf("ChatJSON() = %q, want %q", jsonReply, `{"ok":true}`)
	}
	ranked, err := c.Rerank(t.Context(), "pgvector", []string{"doc a", "doc b"})
	if err != nil {
		t.Fatalf("Rerank() = %v", err)
	}
	wantRanked := []inference.RerankResult{{Index: 0, Score: 0.95}, {Index: 1, Score: 0.12}}
	if !slices.Equal(ranked, wantRanked) {
		t.Fatalf("Rerank() = %+v, want %+v", ranked, wantRanked)
	}
}

func TestClientTimeout(t *testing.T) {
	t.Parallel()

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		time.Sleep(150 * time.Millisecond)
		_, _ = w.Write([]byte(`{"status":"ok"}`))
	}))
	defer srv.Close()

	c := inference.New(inference.Config{
		BaseURL: srv.URL,
		Timeout: 30 * time.Millisecond,
	})
	err := c.Health(context.Background())
	if err == nil || !strings.Contains(strings.ToLower(err.Error()), "deadline") && !strings.Contains(strings.ToLower(err.Error()), "timeout") {
		t.Fatalf("expected timeout error, got %v", err)
	}
}

func TestChatJSONGrammarAndTruncation(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name         string
		jsonMode     bool
		finishReason string
		content      string
		wantGrammar  bool
		wantReply    string
		wantErr      bool
	}{
		{
			name:         "ChatJSON enforces UTF-8 JSON object GBNF without unicode escapes",
			jsonMode:     true,
			finishReason: "stop",
			content:      `{"summary":"bound \\(\\lfloor \\log_2 h \\rfloor\\)"}`,
			wantGrammar:  true,
			wantReply:    `{"summary":"bound \\(\\lfloor \\log_2 h \\rfloor\\)"}`,
		},
		{
			name:         "ChatJSON unwraps optional json code fence",
			jsonMode:     true,
			finishReason: "stop",
			content:      "```json\n{\n  \"ok\": true\n}\n```",
			wantGrammar:  true,
			wantReply:    "{\n  \"ok\": true\n}",
		},
		{
			name:         "ChatJSON succeeds when finish_reason is omitted",
			jsonMode:     true,
			finishReason: "",
			content:      `{"ok":true}`,
			wantGrammar:  true,
			wantReply:    `{"ok":true}`,
		},
		{
			name:         "ChatJSON fails when llama-server truncates at max_tokens",
			jsonMode:     true,
			finishReason: "length",
			content:      `{"summary":"truncated`,
			wantGrammar:  true,
			wantErr:      true,
		},
		{
			name:         "Chat omits grammar and returns reply even on length finish_reason",
			jsonMode:     false,
			finishReason: "length",
			content:      "  plain markdown body  ",
			wantGrammar:  false,
			wantReply:    "plain markdown body",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				var req struct {
					Temperature     float64 `json:"temperature"`
					TopP            float64 `json:"top_p"`
					ReasoningEffort string  `json:"reasoning_effort"`
					Grammar         string  `json:"grammar"`
					ResponseFormat  any     `json:"response_format"`
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					t.Errorf("decode request: %v", err)
					http.Error(w, err.Error(), http.StatusBadRequest)
					return
				}
				if req.Temperature != 0.2 || req.TopP != 0.95 || req.ReasoningEffort != "none" {
					t.Errorf("sampling/reasoning = (temp=%v top_p=%v reasoning_effort=%q), want (0.2, 0.95, none)", req.Temperature, req.TopP, req.ReasoningEffort)
				}
				if req.ResponseFormat != nil {
					t.Errorf("response_format = %#v, want nil", req.ResponseFormat)
				}
				if tc.wantGrammar {
					if req.Grammar == "" {
						t.Errorf("expected non-empty grammar")
					}
					wantRoot := `root   ::= ("` + "```json\\n" + `" object "` + "```" + `" ws) | object`
					if !strings.Contains(req.Grammar, wantRoot) {
						t.Errorf("grammar missing fence-optional object root %q: %s", wantRoot, req.Grammar)
					}
					if !strings.Contains(req.Grammar, `["\\nt]`) {
						t.Errorf("grammar missing restricted escape class: %s", req.Grammar)
					}
					if strings.Contains(req.Grammar, "[0-9a-fA-F]") {
						t.Errorf("grammar must not allow \\uXXXX escapes: %s", req.Grammar)
					}
				} else if req.Grammar != "" {
					t.Errorf("unexpected grammar for Chat: %q", req.Grammar)
				}

				resp := map[string]any{
					"choices": []map[string]any{
						{
							"finish_reason": tc.finishReason,
							"message":       map[string]string{"content": tc.content},
						},
					},
				}
				if err := json.NewEncoder(w).Encode(resp); err != nil {
					t.Errorf("encode response: %v", err)
				}
			}))
			defer srv.Close()

			c := inference.New(inference.Config{
				BaseURL:   srv.URL,
				ChatModel: "gemma-4-12b-it",
				Timeout:   2 * time.Second,
			})

			var (
				got string
				err error
			)
			if tc.jsonMode {
				got, err = c.ChatJSON(t.Context(), "sys", "usr", 256)
			} else {
				got, err = c.Chat(t.Context(), "sys", "usr", 256)
			}
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got %q", got)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
			if got != tc.wantReply {
				t.Fatalf("got %q, want %q", got, tc.wantReply)
			}
		})
	}
}
