package server

import (
	"bytes"
	"context"
	json "encoding/json/v2"
	"errors"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

type fakeUIInference struct {
	embedVec  []float32
	embedErr  error
	embedText string
	chatResp  string
	chatErr   error
	chatSys   string
	chatUser  string
	chatMax   int
}

func (f *fakeUIInference) EmbedDocument(_ context.Context, text string) ([]float32, error) {
	f.embedText = text
	if f.embedErr != nil {
		return nil, f.embedErr
	}
	if len(f.embedVec) > 0 {
		return slices.Clone(f.embedVec), nil
	}
	return []float32{0.5, 0.5}, nil
}

func (f *fakeUIInference) ChatJSON(_ context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error) {
	f.chatSys = systemPrompt
	f.chatUser = userPrompt
	f.chatMax = maxTokens
	if f.chatErr != nil {
		return "", f.chatErr
	}
	return f.chatResp, nil
}

func TestParseLearningMergeDraft(t *testing.T) {
	t.Parallel()

	sourcesMixed := []store.Learning{
		{
			ID:        "open-draft-pr-with-krakozhia-review",
			Project:   "",
			Languages: []string{},
			Category:  "workflow",
			Title:     "Open draft PR alongside review",
			Content:   "Open a draft PR with gh pr create --draft alongside krakozhia review.",
			Evidence:  "Quote candidate",
			Status:    "candidate",
		},
		{
			ID:        "push-draft-pr-for-review",
			Project:   "",
			Languages: []string{},
			Category:  "workflow",
			Title:     "Push draft PRs for review",
			Content:   "Push draft PRs so CI runs.",
			Evidence:  "Quote active 1",
			Status:    "active",
		},
		{
			ID:        "pr-html-why-walkthrough-review",
			Project:   "krakozhia",
			Languages: []string{"go"},
			Category:  "workflow",
			Title:     "Publish WHY review before PR",
			Content:   "Publish a krakozhia review before marking PR ready.",
			Evidence:  "Quote active 1\nQuote active 2",
			Status:    "active",
		},
	}

	sourcesCandidates := []store.Learning{
		{
			ID:        "cand-go-1",
			Project:   "krakozhia",
			Languages: []string{"go"},
			Category:  "style",
			Title:     "Cand Go 1",
			Content:   "Use switch.",
			Evidence:  "Ev 1",
			Status:    "candidate",
		},
		{
			ID:        "cand-go-2",
			Project:   "krakozhia",
			Languages: []string{"rust"},
			Category:  "engineering",
			Title:     "Cand Go 2",
			Content:   "Prefer early returns.",
			Evidence:  "Ev 2",
			Status:    "candidate",
		},
	}

	tests := []struct {
		name         string
		raw          string
		sources      []store.Learning
		wantID       string
		wantProject  string
		wantLangs    []string
		wantCategory string
		wantStatus   store.LearningStatus
		wantEvidence string
		wantErr      bool
	}{
		{
			name: "valid merged draft reuses active ID and keeps deterministic evidence",
			raw: `{
				"id": "push-draft-pr-for-review",
				"category": "workflow",
				"project": "general",
				"languages": [],
				"title": "Publish krakozhia review and draft PR together",
				"content": "Publish the krakozhia WHY review and open a draft PR with gh pr create --draft in parallel."
			}`,
			sources:      sourcesMixed,
			wantID:       "push-draft-pr-for-review",
			wantProject:  "",
			wantLangs:    []string{},
			wantCategory: "workflow",
			wantStatus:   "active",
			wantEvidence: "Quote active 1\nQuote candidate\nQuote active 2",
		},
		{
			name: "sanitizes slug and falls back on invalid category and hallucinated project",
			raw: `{
				"id": "  Merge / Draft PR & Review!! ",
				"category": "collaboration",
				"project": "invented-repo",
				"languages": ["Golang", "bad/lang", "rs"],
				"title": "Merged candidate rule",
				"content": "Use switch and early returns."
			}`,
			sources:      sourcesCandidates,
			wantID:       "merge-draft-pr-review",
			wantProject:  "krakozhia",
			wantLangs:    []string{"go", "rust"},
			wantCategory: "style",
			wantStatus:   "candidate",
			wantEvidence: "Ev 1\nEv 2",
		},
		{
			name: "falls back to primary ID and default languages when omitted",
			raw: `{
				"id": "   ",
				"category": "engineering",
				"project": "krakozhia",
				"title": "Combined rule",
				"content": "Keep functions short."
			}`,
			sources:      sourcesCandidates,
			wantID:       "cand-go-1",
			wantProject:  "krakozhia",
			wantLangs:    []string{"go", "rust"},
			wantCategory: "engineering",
			wantStatus:   "candidate",
			wantEvidence: "Ev 1\nEv 2",
		},
		{
			name: "preserves exact reused source ID containing underscores and strips thought blocks",
			raw: `<think>draft {ignore me}</think>
{"id":"go_early_returns","category":"engineering","project":"krakozhia","languages":["go"],"title":"Use early returns","content":"Invert nested if-else blocks."}`,
			sources: []store.Learning{
				{ID: "cand-1", Project: "krakozhia", Languages: []string{"go"}, Category: "style", Title: "Cand", Content: "Early returns", Evidence: "Cand ev", Status: "candidate"},
				{ID: "go_early_returns", Project: "krakozhia", Languages: []string{"go"}, Category: "engineering", Title: "Early returns", Content: "Invert if-else", Evidence: "Active ev", Status: "active"},
			},
			wantID:       "go_early_returns",
			wantProject:  "krakozhia",
			wantLangs:    []string{"go"},
			wantCategory: "engineering",
			wantStatus:   "active",
			wantEvidence: "Active ev\nCand ev",
		},
		{
			name:    "empty response fails",
			raw:     "   ",
			sources: sourcesCandidates,
			wantErr: true,
		},
		{
			name:    "missing content fails",
			raw:     `{"id":"x","title":"Only title","content":"   "}`,
			sources: sourcesCandidates,
			wantErr: true,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := parseLearningMergeDraft(tc.raw, tc.sources)
			if (err != nil) != tc.wantErr {
				t.Fatalf("parseLearningMergeDraft() err = %v, wantErr %v", err, tc.wantErr)
			}
			if tc.wantErr {
				return
			}
			if got.ID != tc.wantID || got.Project != tc.wantProject || got.Category != tc.wantCategory || got.Status != tc.wantStatus {
				t.Fatalf("draft = %+v, want id=%q project=%q category=%q status=%q", got, tc.wantID, tc.wantProject, tc.wantCategory, tc.wantStatus)
			}
			if !slices.Equal(got.Languages, tc.wantLangs) {
				t.Fatalf("draft.Languages = %v, want %v", got.Languages, tc.wantLangs)
			}
			if got.Evidence != tc.wantEvidence {
				t.Fatalf("draft.Evidence = %q, want %q", got.Evidence, tc.wantEvidence)
			}
		})
	}
}

func TestUIAPILearningMergeDraft(t *testing.T) {
	t.Parallel()

	validReply := `{"id":"act-1","category":"workflow","project":"general","languages":["go"],"title":"Unified rule","content":"Use switch and avoid unwrap."}`

	tests := []struct {
		name       string
		body       any
		inf        uiInference
		origin     string
		wantStatus int
		wantSubstr string
	}{
		{
			name: "drafts merged learning across candidate and active sources",
			body: map[string]any{
				"ids":          []string{"cand-1", "cand-2", "act-1"},
				"instructions": "Keep switch preference.",
			},
			inf:        &fakeUIInference{chatResp: validReply},
			wantStatus: http.StatusOK,
			wantSubstr: `"title":"Unified rule"`,
		},
		{
			name:       "fewer than two IDs returns 400",
			body:       map[string]any{"ids": []string{"cand-1"}},
			inf:        &fakeUIInference{chatResp: validReply},
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "instructions exceeding limit return 400",
			body:       map[string]any{"ids": []string{"cand-1", "act-1"}, "instructions": strings.Repeat("a", 501)},
			inf:        &fakeUIInference{chatResp: validReply},
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "missing learning returns 404",
			body:       map[string]any{"ids": []string{"cand-1", "does-not-exist"}},
			inf:        &fakeUIInference{chatResp: validReply},
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "rejected learning returns 409",
			body:       map[string]any{"ids": []string{"cand-1", "rej-1"}},
			inf:        &fakeUIInference{chatResp: validReply},
			wantStatus: http.StatusConflict,
		},
		{
			name:       "nil inference returns 503",
			body:       map[string]any{"ids": []string{"cand-1", "act-1"}},
			inf:        nil,
			wantStatus: http.StatusServiceUnavailable,
		},
		{
			name:       "inference failure returns 503",
			body:       map[string]any{"ids": []string{"cand-1", "act-1"}},
			inf:        &fakeUIInference{chatErr: errors.New("llama-server offline")},
			wantStatus: http.StatusServiceUnavailable,
		},
		{
			name:       "invalid model JSON returns 503",
			body:       map[string]any{"ids": []string{"cand-1", "act-1"}},
			inf:        &fakeUIInference{chatResp: `{"title":""}`},
			wantStatus: http.StatusServiceUnavailable,
		},
		{
			name:       "cross-origin draft request is rejected",
			body:       map[string]any{"ids": []string{"cand-1", "act-1"}},
			inf:        &fakeUIInference{chatResp: validReply},
			origin:     "https://evil.example",
			wantStatus: http.StatusForbidden,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			api := newUIAPI(newFakeUIStore(), tc.inf)
			raw, err := json.Marshal(tc.body)
			if err != nil {
				t.Fatalf("marshal body: %v", err)
			}
			req := httptest.NewRequest(http.MethodPost, "/ui/api/learnings/merge/draft", bytes.NewReader(raw))
			req.Host = "krakozhia.local"
			req.Header.Set("Content-Type", "application/json")
			if tc.origin != "" {
				req.Header.Set("Origin", tc.origin)
				req.Header.Set("Sec-Fetch-Site", "cross-site")
			}
			rec := httptest.NewRecorder()
			api.ServeHTTP(rec, req)

			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantSubstr != "" && !strings.Contains(rec.Body.String(), tc.wantSubstr) {
				t.Fatalf("body = %s, want substring %q", rec.Body.String(), tc.wantSubstr)
			}
			if tc.wantStatus == http.StatusOK {
				fi := tc.inf.(*fakeUIInference)
				if !strings.Contains(fi.chatUser, "cand-1") || !strings.Contains(fi.chatUser, "act-1") || !strings.Contains(fi.chatUser, "Keep switch preference.") {
					t.Fatalf("chatUser missing sources or instructions: %s", fi.chatUser)
				}
			}
		})
	}
}

func TestUIAPILearningMergeApply(t *testing.T) {
	t.Parallel()

	tests := []struct {
		name       string
		body       any
		inf        uiInference
		origin     string
		wantStatus int
		wantSubstr string
	}{
		{
			name: "applies merged learning, embeds text, and deletes superseded sources",
			body: map[string]any{
				"source_ids": []string{"cand-1", "cand-2", "act-1"},
				"id":         "act-1",
				"project":    "",
				"languages":  []string{"go", "rust"},
				"category":   "engineering",
				"title":      "Merged engineering rule",
				"content":    "Use switch cases in Go and avoid unwrap in Rust.",
				"status":     "active",
			},
			inf:        &fakeUIInference{embedVec: []float32{0.1, 0.9}},
			wantStatus: http.StatusOK,
			wantSubstr: `"deleted_ids":["cand-1","cand-2"]`,
		},
		{
			name: "succeeds when embedding fails best-effort",
			body: map[string]any{
				"source_ids": []string{"cand-1", "cand-2"},
				"id":         "merged-cand",
				"project":    "krakozhia",
				"languages":  []string{"go"},
				"category":   "style",
				"title":      "Merged candidate",
				"content":    "Use switch cases.",
				"status":     "candidate",
			},
			inf:        &fakeUIInference{embedErr: errors.New("embed offline")},
			wantStatus: http.StatusOK,
			wantSubstr: `"id":"merged-cand"`,
		},
		{
			name: "rejects non-candidate-or-active target status",
			body: map[string]any{
				"source_ids": []string{"cand-1", "cand-2"},
				"id":         "cand-1",
				"category":   "style",
				"title":      "Bad status",
				"content":    "Should fail.",
				"status":     "archived",
			},
			wantStatus: http.StatusBadRequest,
		},
		{
			name: "secret in merged content returns 422 without calling embedder",
			body: map[string]any{
				"source_ids": []string{"cand-1", "cand-2"},
				"id":         "cand-1",
				"category":   "style",
				"title":      "Leaked secret",
				"content":    "ghp_" + "1234567890abcdefghijklmnopqrstuvwxyz",
				"status":     "active",
			},
			inf:        &fakeUIInference{},
			wantStatus: http.StatusUnprocessableEntity,
		},
		{
			name: "non-mergeable source returns 409",
			body: map[string]any{
				"source_ids": []string{"cand-1", "rej-1"},
				"id":         "cand-1",
				"category":   "style",
				"title":      "Merged",
				"content":    "Combined.",
				"status":     "active",
			},
			wantStatus: http.StatusConflict,
		},
		{
			name: "cross-origin apply request is rejected",
			body: map[string]any{
				"source_ids": []string{"cand-1", "cand-2"},
				"id":         "cand-1",
				"category":   "style",
				"title":      "Merged",
				"content":    "Combined.",
				"status":     "active",
			},
			origin:     "https://evil.example",
			wantStatus: http.StatusForbidden,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			st := newFakeUIStore()
			api := newUIAPI(st, tc.inf)
			raw, err := json.Marshal(tc.body)
			if err != nil {
				t.Fatalf("marshal body: %v", err)
			}
			req := httptest.NewRequest(http.MethodPost, "/ui/api/learnings/merge/apply", bytes.NewReader(raw))
			req.Host = "krakozhia.local"
			req.Header.Set("Content-Type", "application/json")
			if tc.origin != "" {
				req.Header.Set("Origin", tc.origin)
				req.Header.Set("Sec-Fetch-Site", "cross-site")
			}
			rec := httptest.NewRecorder()
			api.ServeHTTP(rec, req)

			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantSubstr != "" && !strings.Contains(rec.Body.String(), tc.wantSubstr) {
				t.Fatalf("body = %s, want substring %q", rec.Body.String(), tc.wantSubstr)
			}
			if tc.wantStatus == http.StatusUnprocessableEntity && tc.inf != nil {
				fi := tc.inf.(*fakeUIInference)
				if fi.embedText != "" {
					t.Fatalf("embedder was called despite secret finding: %q", fi.embedText)
				}
			}
		})
	}
}
