package server

import (
	"slices"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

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
