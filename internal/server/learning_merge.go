package server

import (
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/enrich"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

// LearningMergeDraft holds an AI-generated consolidated learning draft.
type LearningMergeDraft struct {
	SourceIDs []string
	ID        string
	Project   string
	Languages []string
	Category  string
	Title     string
	Content   string
	Evidence  string
	Status    store.LearningStatus
	Warnings  []string
}

// LearningMergePrompt describes the server learning consolidation system prompt for OpsService.GetPrompts.
type LearningMergePrompt struct {
	ID          string
	Title       string
	Description string
	BodyMD      string
}

// LearningMergePromptSpec returns the read-only learning merge prompt specification.
func LearningMergePromptSpec() LearningMergePrompt {
	return LearningMergePrompt{
		ID:          "server-learning-merge",
		Title:       "Learning Merge Consolidator",
		Description: "Consolidates overlapping knowledge-base learnings into one concise ASD-STE100 rule.",
		BodyMD:      learningMergeSystemPrompt,
	}
}

const (
	learningMergeMaxTokens = 1024

	learningMergeSystemPrompt = `You consolidate overlapping developer knowledge-base learnings into one concise, non-redundant learning and output one raw JSON object with no extra commentary.
Output format:
{"id": "<slug>", "category": "<category>", "project": "<project_or_general>", "languages": ["<lang>"], "title": "<title>", "content": "<rule>"}
Rules:
- Preserve every concrete rule, command, flag, threshold, and boundary from the input learnings. Never invent new policies or drop concrete details.
- Write "content" in ASD-STE100 Simplified Technical English (short sentences, active voice, literal phrasing, no em-dashes or en-dashes) under 550 characters (1 to 4 tight sentences) so it stays within the 600-character learning budget.
- "id": reuse the most fitting existing active learning ID when it still describes the merged rule, or emit a concise lowercase hyphenated slug of 2 to 6 words.
- "category": one of "style", "discussion", "workflow", "engineering", "communication".
- "project": "general" if any input is "general" or inputs span multiple projects, otherwise the shared project name.
- "languages": [] if any input is language-agnostic, otherwise the combined lowercase language slugs.
- "title": short human-readable title (at most 10 words).`
)

func buildLearningMergePrompt(sources []store.Learning) string {
	var b strings.Builder
	fmt.Fprintf(&b, "## Source Learnings (%d)\n", len(sources))
	for i := range sources {
		l := &sources[i]
		scope := cmp.Or(l.Project, "general")
		langs := "none"
		if len(l.Languages) > 0 {
			langs = strings.Join(l.Languages, ", ")
		}
		fmt.Fprintf(&b, "%d. id: %s\n   status: %s\n   project: %s\n   languages: %s\n   category: %s\n   title: %s\n   content: %s\n",
			i+1, l.ID, l.Status, scope, langs, l.Category, strings.TrimSpace(l.Title), strings.TrimSpace(l.Content))
	}
	return b.String()
}

func parseLearningMergeDraft(raw string, sources []store.Learning) (LearningMergeDraft, error) {
	cleaned := enrich.ExtractJSONObject(raw)
	if cleaned == "" {
		return LearningMergeDraft{}, errors.New("empty merge draft response")
	}
	var wire struct {
		ID        string   `json:"id"`
		Category  string   `json:"category"`
		Project   string   `json:"project"`
		Languages []string `json:"languages"`
		Title     string   `json:"title"`
		Content   string   `json:"content"`
	}
	if err := json.Unmarshal([]byte(cleaned), &wire); err != nil {
		return LearningMergeDraft{}, fmt.Errorf("parse merge draft json: %w", err)
	}

	title := strings.TrimSpace(wire.Title)
	content := strings.TrimSpace(wire.Content)
	if title == "" || content == "" {
		return LearningMergeDraft{}, errors.New("merge draft missing title or content")
	}

	primary := primaryMergeSource(sources)
	id := resolveDraftID(wire.ID, sources, primary.ID)

	category, err := store.NormalizeLearningCategory(wire.Category)
	if err != nil {
		category = primary.Category
	}

	project := resolveDraftProject(wire.Project, sources)
	languages := resolveDraftLanguages(wire.Languages, sources)
	status := store.LearningStatusCandidate
	if primary.Status == store.LearningStatusActive {
		status = store.LearningStatusActive
	}

	evidenceParts := make([]string, 0, len(sources))
	for i := range sources {
		l := &sources[i]
		if l.ID == id {
			evidenceParts = slices.Insert(evidenceParts, 0, l.Evidence)
			continue
		}
		evidenceParts = append(evidenceParts, l.Evidence)
	}

	return LearningMergeDraft{
		ID:        id,
		Project:   project,
		Languages: languages,
		Category:  category,
		Title:     title,
		Content:   content,
		Evidence:  store.MergeEvidenceLines(evidenceParts, 2000),
		Status:    status,
	}, nil
}

func resolveDraftID(raw string, sources []store.Learning, fallback string) string {
	trimmed := strings.TrimSpace(raw)
	for i := range sources {
		if sources[i].ID == trimmed {
			return trimmed
		}
	}
	return cmp.Or(store.SanitizeLearningID(trimmed), fallback)
}

func primaryMergeSource(sources []store.Learning) *store.Learning {
	for i := range sources {
		if sources[i].Status == store.LearningStatusActive {
			return &sources[i]
		}
	}
	return &sources[0]
}

func resolveDraftProject(raw string, sources []store.Learning) string {
	allowed := make(map[string]struct{}, len(sources)+1)
	allowed[""] = struct{}{}
	defaultProject := sources[0].Project
	for i := range sources {
		l := &sources[i]
		allowed[l.Project] = struct{}{}
		if l.Project != defaultProject {
			defaultProject = ""
		}
	}
	if strings.TrimSpace(raw) == "" {
		return defaultProject
	}
	norm, err := store.NormalizeLearningProject(raw)
	if err != nil {
		return defaultProject
	}
	if _, ok := allowed[norm]; !ok {
		return defaultProject
	}
	return norm
}

func resolveDraftLanguages(raw []string, sources []store.Learning) []string {
	if raw != nil {
		seen := make(map[string]struct{}, len(raw))
		for _, item := range raw {
			lang, err := store.NormalizeLearningLanguage(item)
			if err != nil {
				continue
			}
			seen[lang] = struct{}{}
		}
		if len(seen) == 0 {
			return []string{}
		}
		return slices.Sorted(maps.Keys(seen))
	}
	seen := make(map[string]struct{})
	for i := range sources {
		l := &sources[i]
		if len(l.Languages) == 0 {
			return []string{}
		}
		for _, lang := range l.Languages {
			seen[lang] = struct{}{}
		}
	}
	if len(seen) == 0 {
		return []string{}
	}
	return slices.Sorted(maps.Keys(seen))
}

// DraftLearningMerge generates an AI consolidation draft for 2 to 6 active or candidate learnings.
func (s *Server) DraftLearningMerge(ctx context.Context, sourceIDs []string) (LearningMergeDraft, error) {
	if s.inf == nil {
		return LearningMergeDraft{}, httpx.ServiceUnavailableError{Msg: "LLM inference client is not configured"}
	}
	ids, err := store.NormalizeMergeSourceIDs(sourceIDs)
	if err != nil {
		return LearningMergeDraft{}, err
	}
	sources := make([]store.Learning, 0, len(ids))
	for _, id := range ids {
		l, err := s.store.GetLearning(ctx, id)
		if err != nil {
			return LearningMergeDraft{}, err
		}
		if l.Status != store.LearningStatusActive && l.Status != store.LearningStatusCandidate {
			return LearningMergeDraft{}, fmt.Errorf("%w: learning %q has status %q (only active and candidate learnings can be merged)", store.ErrConflict, l.ID, l.Status)
		}
		sources = append(sources, l)
	}
	chatCtx, cancel := context.WithTimeout(ctx, 90*time.Second)
	defer cancel()
	raw, err := s.inf.ChatJSON(chatCtx, learningMergeSystemPrompt, buildLearningMergePrompt(sources), learningMergeMaxTokens)
	if err != nil {
		return LearningMergeDraft{}, err
	}
	draft, err := parseLearningMergeDraft(raw, sources)
	if err != nil {
		return LearningMergeDraft{}, err
	}
	draft.SourceIDs = ids
	if warn := store.LearningLengthWarning(draft.Content); warn != "" {
		draft.Warnings = []string{warn}
	}
	return draft, nil
}

// ApplyLearningMerge validates, secret-scans, embeds, and atomically consolidates learnings into one target learning.
func (s *Server) ApplyLearningMerge(ctx context.Context, in store.ConsolidateLearningsInput) (store.ConsolidateLearningsResult, error) {
	if err := store.ValidateLearningInput(in.Target); err != nil {
		return store.ConsolidateLearningsResult{}, err
	}
	if matches := secrets.Scan(in.Target.Title + "\n" + in.Target.Content + "\n" + in.Target.Evidence); len(matches) > 0 {
		return store.ConsolidateLearningsResult{}, &secrets.FindingsError{Findings: matches}
	}
	if s.inf != nil {
		embedCtx, cancel := context.WithTimeout(ctx, 15*time.Second)
		vec, err := s.inf.EmbedDocument(embedCtx, store.LearningEmbedText(in.Target.Title, in.Target.Content))
		cancel()
		if err == nil {
			in.Target.Embedding = vec
		}
	}
	res, err := s.store.ConsolidateLearnings(ctx, &in)
	if err != nil {
		return store.ConsolidateLearningsResult{}, err
	}
	for _, srcID := range res.DeletedIDs {
		s.publishBusEvent(eventbus.Event{
			Topic:    eventbus.TopicLearning,
			Action:   "deleted",
			TargetID: srcID,
			Deleted:  true,
		})
	}
	s.publishLearningEvent("consolidated", &res.Learning)
	return res, nil
}
