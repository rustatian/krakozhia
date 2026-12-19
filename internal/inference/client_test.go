package inference_test

import (
	"context"
	json "encoding/json/v2"
	"errors"
	"math"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"cloud.google.com/go/auth"

	"github.com/rustatian/krakozhia/internal/inference"
)

type staticTokenProvider struct {
	token string
	err   error
	calls *atomic.Int32
}

func (p staticTokenProvider) Token(_ context.Context) (*auth.Token, error) {
	if p.calls != nil {
		p.calls.Add(1)
	}
	if p.err != nil {
		return nil, p.err
	}
	return &auth.Token{Value: p.token, Type: "Bearer", Expiry: time.Now().Add(time.Hour)}, nil
}

func testCredentials(token string) *auth.Credentials {
	return auth.NewCredentials(&auth.CredentialsOptions{
		TokenProvider: staticTokenProvider{token: token},
	})
}

func TestNewValidation(t *testing.T) {
	t.Parallel()

	if _, err := inference.New(t.Context(), inference.Config{Credentials: testCredentials("tok")}); err == nil {
		t.Fatalf("expected error when Project is empty")
	}
}

func TestProbToLogit(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		prob    float64
		want    float64
		wantErr bool
	}{
		{name: "midpoint maps to zero", prob: 0.5, want: 0},
		{name: "high confidence positive logit", prob: 0.9, want: math.Log(0.9 / 0.1)},
		{name: "low confidence negative logit", prob: 0.1, want: math.Log(0.1 / 0.9)},
		{name: "zero clamped to lower bound", prob: 0.0, want: math.Log(1e-4 / (1 - 1e-4))},
		{name: "one clamped to upper bound", prob: 1.0, want: math.Log((1 - 1e-4) / 1e-4)},
		{name: "below zero clamped to lower bound", prob: -0.5, want: math.Log(1e-4 / (1 - 1e-4))},
		{name: "above one clamped to upper bound", prob: 1.5, want: math.Log((1 - 1e-4) / 1e-4)},
		{name: "NaN rejected", prob: math.NaN(), wantErr: true},
		{name: "Inf rejected", prob: math.Inf(1), wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := inference.ProbToLogit(tc.prob)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error for %v, got %v", tc.prob, got)
				}
				return
			}
			if err != nil {
				t.Fatalf("ProbToLogit(%v) = %v", tc.prob, err)
			}
			if math.Abs(got-tc.want) > 1e-9 {
				t.Fatalf("ProbToLogit(%v) = %v, want %v", tc.prob, got, tc.want)
			}
		})
	}
}

func TestHealthIsNonBillable(t *testing.T) {
	t.Parallel()

	var httpCalls atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		httpCalls.Add(1)
		w.WriteHeader(http.StatusInternalServerError)
	}))
	defer srv.Close()

	var tokenCalls atomic.Int32
	okClient, err := inference.New(t.Context(), inference.Config{
		Project:       "rustatian",
		VertexBaseURL: srv.URL,
		RerankBaseURL: srv.URL,
		Credentials: auth.NewCredentials(&auth.CredentialsOptions{
			TokenProvider: staticTokenProvider{token: "gcp-token", calls: &tokenCalls},
		}),
	})
	if err != nil {
		t.Fatalf("New() = %v", err)
	}
	if err := okClient.Health(t.Context()); err != nil {
		t.Fatalf("Health() = %v", err)
	}
	if httpCalls.Load() != 0 {
		t.Fatalf("Health issued %d HTTP calls, want 0", httpCalls.Load())
	}
	if tokenCalls.Load() != 1 {
		t.Fatalf("Health token calls = %d, want 1", tokenCalls.Load())
	}

	badClient, err := inference.New(t.Context(), inference.Config{
		Project:       "rustatian",
		VertexBaseURL: srv.URL,
		RerankBaseURL: srv.URL,
		Credentials: auth.NewCredentials(&auth.CredentialsOptions{
			TokenProvider: staticTokenProvider{err: errors.New("expired service account key")},
		}),
	})
	if err != nil {
		t.Fatalf("New(bad) = %v", err)
	}
	if err := badClient.Health(t.Context()); err == nil {
		t.Fatalf("expected Health error when token fetch fails")
	}
}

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
			name:      "query adds gemini-embedding-2 query prompt prefix",
			isQuery:   true,
			input:     "pgvector tuning",
			wantInput: inference.QueryPromptPrefix + "pgvector tuning",
			status:    http.StatusOK,
			respBody:  `{"embedding":{"values":[0.1,0.2,0.3]}}`,
			wantVec:   []float32{0.1, 0.2, 0.3},
		},
		{
			name:      "document adds gemini-embedding-2 document prompt prefix",
			isQuery:   false,
			input:     "chunk text",
			wantInput: inference.DocumentPromptPrefix + "chunk text",
			status:    http.StatusOK,
			respBody:  `{"embedding":{"values":[0.4,0.5]}}`,
			wantVec:   []float32{0.4, 0.5},
		},
		{
			name:     "400 error fails",
			isQuery:  true,
			input:    "fail",
			status:   http.StatusBadRequest,
			respBody: `{"error":{"code":400,"message":"bad request"}}`,
			wantErr:  true,
		},
		{
			name:     "empty embedding fails",
			isQuery:  false,
			input:    "empty",
			status:   http.StatusOK,
			respBody: `{"embedding":{"values":[]}}`,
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
				wantPath := "/v1beta1/projects/rustatian/locations/global/publishers/google/models/gemini-embedding-2:embedContent"
				if r.Method != http.MethodPost || r.URL.Path != wantPath {
					t.Errorf("unexpected request: %s %s, want POST %s", r.Method, r.URL.Path, wantPath)
				}
				if gotAuth := r.Header.Get("Authorization"); gotAuth != "Bearer test-token" {
					t.Errorf("Authorization = %q, want Bearer test-token", gotAuth)
				}
				var req struct {
					Content struct {
						Parts []struct {
							Text string `json:"text"`
						} `json:"parts"`
					} `json:"content"`
					EmbedContentConfig struct {
						OutputDimensionality int `json:"outputDimensionality"`
					} `json:"embedContentConfig"`
				}
				if err := json.UnmarshalRead(r.Body, &req); err != nil {
					t.Errorf("decode request: %v", err)
				}
				if req.EmbedContentConfig.OutputDimensionality != 1024 {
					t.Errorf("outputDimensionality = %d, want 1024", req.EmbedContentConfig.OutputDimensionality)
				}
				if len(req.Content.Parts) != 1 || (tc.wantInput != "" && req.Content.Parts[0].Text != tc.wantInput) {
					t.Errorf("content parts = %+v, want %q", req.Content.Parts, tc.wantInput)
				}
				w.Header().Set("Content-Type", "application/json")
				w.WriteHeader(tc.status)
				_, _ = w.Write([]byte(tc.respBody))
			}))
			defer srv.Close()

			c, err := inference.New(t.Context(), inference.Config{
				Project:       "rustatian",
				VertexBaseURL: srv.URL,
				Credentials:   testCredentials("test-token"),
				Timeout:       2 * time.Second,
			})
			if err != nil {
				t.Fatalf("New() = %v", err)
			}

			var got []float32
			if tc.isQuery {
				got, err = c.EmbedQuery(t.Context(), tc.input)
			} else {
				got, err = c.EmbedDocument(t.Context(), tc.input)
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
			handler: func(_ *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, _ *http.Request) {
					calls.Add(1)
					w.WriteHeader(http.StatusInternalServerError)
				}
			},
			wantCalls: 0,
			wantVecs:  nil,
		},
		{
			name:   "batches small texts in one batchEmbedContents request",
			inputs: []string{"doc a", "doc b", "doc c"},
			handler: func(t *testing.T, calls *atomic.Int32) http.HandlerFunc {
				t.Helper()
				return func(w http.ResponseWriter, r *http.Request) {
					calls.Add(1)
					wantPath := "/v1beta1/projects/rustatian/locations/global/publishers/google/models/gemini-embedding-2:batchEmbedContents"
					if r.URL.Path != wantPath {
						t.Errorf("path = %q, want %q", r.URL.Path, wantPath)
					}
					var req struct {
						Requests []struct {
							Content struct {
								Parts []struct {
									Text string `json:"text"`
								} `json:"parts"`
							} `json:"content"`
							EmbedContentConfig struct {
								OutputDimensionality int `json:"outputDimensionality"`
							} `json:"embedContentConfig"`
						} `json:"requests"`
					}
					if err := json.UnmarshalRead(r.Body, &req); err != nil {
						t.Errorf("decode batch request: %v", err)
					}
					if len(req.Requests) != 3 {
						t.Errorf("len(requests) = %d, want 3", len(req.Requests))
					}
					for i, want := range []string{"doc a", "doc b", "doc c"} {
						if len(req.Requests[i].Content.Parts) != 1 || req.Requests[i].Content.Parts[0].Text != inference.DocumentPromptPrefix+want {
							t.Errorf("req[%d].text = %+v, want %q", i, req.Requests[i].Content.Parts, inference.DocumentPromptPrefix+want)
						}
						if req.Requests[i].EmbedContentConfig.OutputDimensionality != 1024 {
							t.Errorf("req[%d].outputDimensionality = %d, want 1024", i, req.Requests[i].EmbedContentConfig.OutputDimensionality)
						}
					}
					w.Header().Set("Content-Type", "application/json")
					_, _ = w.Write([]byte(`{"embeddings":[{"values":[0.1]},{"values":[0.2]},{"values":[0.3]}]}`))
				}
			},
			wantCalls: 1,
			wantVecs:  [][]float32{{0.1}, {0.2}, {0.3}},
		},
		{
			name:   "splits large rune inputs into multiple bounded batches",
			inputs: []string{strings.Repeat("a", 20000), strings.Repeat("b", 20000), strings.Repeat("c", 5000)},
			handler: func(_ *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, r *http.Request) {
					calls.Add(1)
					w.Header().Set("Content-Type", "application/json")
					if strings.HasSuffix(r.URL.Path, ":embedContent") {
						_, _ = w.Write([]byte(`{"embedding":{"values":[1.0]}}`))
						return
					}
					_, _ = w.Write([]byte(`{"embeddings":[{"values":[2.0]},{"values":[3.0]}]}`))
				}
			},
			wantCalls: 2,
			wantVecs:  [][]float32{{1.0}, {2.0}, {3.0}},
		},
		{
			name:   "falls back to single-item embedContent when batchEmbedContents returns 400",
			inputs: []string{"one", "two"},
			handler: func(_ *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, r *http.Request) {
					calls.Add(1)
					w.Header().Set("Content-Type", "application/json")
					if strings.HasSuffix(r.URL.Path, ":batchEmbedContents") {
						w.WriteHeader(http.StatusBadRequest)
						_, _ = w.Write([]byte(`{"error":{"code":400,"message":"batch too large"}}`))
						return
					}
					var req struct {
						Content struct {
							Parts []struct {
								Text string `json:"text"`
							} `json:"parts"`
						} `json:"content"`
					}
					_ = json.UnmarshalRead(r.Body, &req)
					val := float32(0.5)
					if len(req.Content.Parts) > 0 && strings.HasSuffix(req.Content.Parts[0].Text, "two") {
						val = 0.9
					}
					_ = json.MarshalWrite(w, map[string]any{
						"embedding": map[string]any{"values": []float32{val}},
					})
				}
			},
			wantCalls: 3,
			wantVecs:  [][]float32{{0.5}, {0.9}},
		},
		{
			name:   "batch timeout aborts without retrying single-item calls",
			inputs: []string{"slow one", "slow two"},
			handler: func(_ *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, _ *http.Request) {
					calls.Add(1)
					time.Sleep(150 * time.Millisecond)
					w.WriteHeader(http.StatusOK)
				}
			},
			timeout:   40 * time.Millisecond,
			wantCalls: 1,
			wantErr:   true,
		},
		{
			name:   "returns error when both batch and single-item fallback fail",
			inputs: []string{"bad one", "bad two"},
			handler: func(_ *testing.T, calls *atomic.Int32) http.HandlerFunc {
				return func(w http.ResponseWriter, _ *http.Request) {
					calls.Add(1)
					w.Header().Set("Content-Type", "application/json")
					w.WriteHeader(http.StatusBadRequest)
					_, _ = w.Write([]byte(`{"error":{"code":400,"message":"bad input"}}`))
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
			c, err := inference.New(t.Context(), inference.Config{
				Project:       "rustatian",
				VertexBaseURL: srv.URL,
				Credentials:   testCredentials("test-token"),
				Timeout:       timeout,
			})
			if err != nil {
				t.Fatalf("New() = %v", err)
			}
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

func TestChatJSON(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name         string
		maxTokens    int
		finishReason string
		parts        []map[string]any
		wantReply    string
		wantErr      bool
	}{
		{
			name:         "skips thought parts and returns JSON text",
			maxTokens:    256,
			finishReason: "STOP",
			parts: []map[string]any{
				{"text": "internal thought", "thought": true},
				{"text": `  {"summary":"bound \\(\\lfloor \\log_2 h \\rfloor\\)"}  `},
			},
			wantReply: `{"summary":"bound \\(\\lfloor \\log_2 h \\rfloor\\)"}`,
		},
		{
			name:         "unwraps optional json markdown fence",
			maxTokens:    512,
			finishReason: "STOP",
			parts:        []map[string]any{{"text": "```json\n{\"ok\":true}\n```"}},
			wantReply:    `{"ok":true}`,
		},
		{
			name:         "fails on MAX_TOKENS truncation",
			maxTokens:    256,
			finishReason: "MAX_TOKENS",
			parts:        []map[string]any{{"text": `{"summary":"cut off`}},
			wantErr:      true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				wantPath := "/v1beta1/projects/rustatian/locations/global/publishers/google/models/gemini-helium:generateContent"
				if r.Method != http.MethodPost || r.URL.Path != wantPath {
					t.Errorf("unexpected request: %s %s, want POST %s", r.Method, r.URL.Path, wantPath)
				}
				var req struct {
					SystemInstruction struct {
						Parts []struct {
							Text string `json:"text"`
						} `json:"parts"`
					} `json:"systemInstruction"`
					GenerationConfig struct {
						Temperature      *float32 `json:"temperature"`
						TopP             *float32 `json:"topP"`
						MaxOutputTokens  int32    `json:"maxOutputTokens"`
						ResponseMIMEType string   `json:"responseMimeType"`
						ThinkingConfig   struct {
							ThinkingLevel string `json:"thinkingLevel"`
						} `json:"thinkingConfig"`
					} `json:"generationConfig"`
				}
				if err := json.UnmarshalRead(r.Body, &req); err != nil {
					t.Errorf("decode generateContent: %v", err)
				}
				if len(req.SystemInstruction.Parts) != 1 || req.SystemInstruction.Parts[0].Text != "sys prompt" {
					t.Errorf("systemInstruction = %+v", req.SystemInstruction)
				}
				if req.GenerationConfig.Temperature != nil {
					t.Errorf("temperature = %v, want nil", *req.GenerationConfig.Temperature)
				}
				if req.GenerationConfig.TopP != nil {
					t.Errorf("topP = %v, want nil", *req.GenerationConfig.TopP)
				}
				if req.GenerationConfig.ThinkingConfig.ThinkingLevel != "LOW" {
					t.Errorf("thinkingLevel = %q, want LOW", req.GenerationConfig.ThinkingConfig.ThinkingLevel)
				}
				if req.GenerationConfig.ResponseMIMEType != "application/json" {
					t.Errorf("responseMimeType = %q, want application/json", req.GenerationConfig.ResponseMIMEType)
				}
				if wantMax := int32(tc.maxTokens + 1024); req.GenerationConfig.MaxOutputTokens != wantMax {
					t.Errorf("maxOutputTokens = %d, want %d", req.GenerationConfig.MaxOutputTokens, wantMax)
				}
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, map[string]any{
					"candidates": []map[string]any{
						{
							"finishReason": tc.finishReason,
							"content": map[string]any{
								"role":  "model",
								"parts": tc.parts,
							},
						},
					},
				})
			}))
			defer srv.Close()

			c, err := inference.New(t.Context(), inference.Config{
				Project:       "rustatian",
				VertexBaseURL: srv.URL,
				Credentials:   testCredentials("test-token"),
				Timeout:       2 * time.Second,
			})
			if err != nil {
				t.Fatalf("New() = %v", err)
			}

			got, err := c.ChatJSON(t.Context(), "sys prompt", "usr prompt", tc.maxTokens)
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
				t.Fatalf("reply = %q, want %q", got, tc.wantReply)
			}
		})
	}
}

func TestRerankDiscoveryEngine(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name      string
		docs      []string
		status    int
		respBody  string
		wantOrder []int
		wantErr   bool
	}{
		{
			name:   "converts calibrated scores to logits and sorts highest first",
			docs:   []string{"PGVector Spec\nUses HNSW cosine indexes.", "Single line snippet without heading"},
			status: http.StatusOK,
			respBody: `{"records":[
				{"id":"1","score":0.2},
				{"id":"0","score":0.9}
			]}`,
			wantOrder: []int{0, 1},
		},
		{
			name:      "empty docs skips request",
			docs:      nil,
			status:    http.StatusInternalServerError,
			wantOrder: nil,
		},
		{
			name:     "non-200 status fails",
			docs:     []string{"Title\nBody"},
			status:   http.StatusForbidden,
			respBody: `{"error":{"code":403,"message":"permission denied"}}`,
			wantErr:  true,
		},
		{
			name:     "out of range record id fails",
			docs:     []string{"Title\nBody"},
			status:   http.StatusOK,
			respBody: `{"records":[{"id":"5","score":0.8}]}`,
			wantErr:  true,
		},
		{
			name:     "duplicate record id fails",
			docs:     []string{"A\nOne", "B\nTwo"},
			status:   http.StatusOK,
			respBody: `{"records":[{"id":"0","score":0.8},{"id":"0","score":0.5}]}`,
			wantErr:  true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				wantPath := "/v1/projects/rustatian/locations/global/rankingConfigs/default_ranking_config:rank"
				if r.Method != http.MethodPost || r.URL.Path != wantPath {
					t.Errorf("unexpected request: %s %s, want POST %s", r.Method, r.URL.Path, wantPath)
				}
				if gotAuth := r.Header.Get("Authorization"); gotAuth != "Bearer rank-token" {
					t.Errorf("Authorization = %q, want Bearer rank-token", gotAuth)
				}
				var req struct {
					Model                         string `json:"model"`
					TopN                          int    `json:"topN"`
					Query                         string `json:"query"`
					IgnoreRecordDetailsInResponse bool   `json:"ignoreRecordDetailsInResponse"`
					Records                       []struct {
						ID      string `json:"id"`
						Title   string `json:"title"`
						Content string `json:"content"`
					} `json:"records"`
				}
				if err := json.UnmarshalRead(r.Body, &req); err != nil {
					t.Errorf("decode rank request: %v", err)
				}
				if req.Model != "semantic-ranker-default-004" || req.TopN != len(tc.docs) || !req.IgnoreRecordDetailsInResponse {
					t.Errorf("unexpected rank request: %+v", req)
				}
				if len(tc.docs) == 2 && tc.status == http.StatusOK && len(tc.wantOrder) == 2 {
					if req.Records[0].Title != "PGVector Spec" || req.Records[0].Content != "Uses HNSW cosine indexes." {
						t.Errorf("record[0] = %+v", req.Records[0])
					}
					if req.Records[1].Title != "" || req.Records[1].Content != "Single line snippet without heading" {
						t.Errorf("record[1] = %+v", req.Records[1])
					}
				}
				w.Header().Set("Content-Type", "application/json")
				w.WriteHeader(tc.status)
				_, _ = w.Write([]byte(tc.respBody))
			}))
			defer srv.Close()

			c, err := inference.New(t.Context(), inference.Config{
				Project:       "rustatian",
				VertexBaseURL: srv.URL,
				RerankBaseURL: srv.URL,
				Credentials:   testCredentials("rank-token"),
				Timeout:       2 * time.Second,
			})
			if err != nil {
				t.Fatalf("New() = %v", err)
			}

			got, err := c.Rerank(t.Context(), "pgvector", tc.docs)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got %+v", got)
				}
				return
			}
			if err != nil {
				t.Fatalf("Rerank() = %v", err)
			}
			if len(got) != len(tc.wantOrder) {
				t.Fatalf("len(got) = %d, want %d", len(got), len(tc.wantOrder))
			}
			for i, wantIdx := range tc.wantOrder {
				if got[i].Index != wantIdx {
					t.Fatalf("got[%d].Index = %d, want %d", i, got[i].Index, wantIdx)
				}
			}
			if len(got) == 2 {
				want0, _ := inference.ProbToLogit(0.9)
				want1, _ := inference.ProbToLogit(0.2)
				if math.Abs(got[0].Score-want0) > 1e-9 || math.Abs(got[1].Score-want1) > 1e-9 {
					t.Fatalf("logits = [%v, %v], want [%v, %v]", got[0].Score, got[1].Score, want0, want1)
				}
			}
		})
	}
}
