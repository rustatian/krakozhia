package server

import (
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"maps"
	"net/http"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/enrich"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	uiLearningMergeChatTimeout = 90 * time.Second
	learningMergeMaxTokens     = 1024
	maxMergeInstructionsRunes  = 500

	learningMergeSystemPrompt = `You consolidate overlapping developer knowledge-base learnings into one concise, non-redundant learning and output one raw JSON object with no extra commentary.
Output format:
{"id": "<slug>", "category": "<category>", "project": "<project_or_general>", "languages": ["<lang>"], "title": "<title>", "content": "<rule>"}
Rules:
- Preserve every concrete rule, command, flag, threshold, and boundary from the input learnings. Never invent new policies or drop concrete details.
- Write "content" in clear, active-voice technical English under 550 characters (1 to 4 tight sentences) so it stays within the 600-character learning budget.
- "id": reuse the most fitting existing active learning ID when it still describes the merged rule, or emit a concise lowercase hyphenated slug of 2 to 6 words.
- "category": one of "style", "discussion", "workflow", "engineering", "communication".
- "project": "general" if any input is "general" or inputs span multiple projects, otherwise the shared project name.
- "languages": [] if any input is language-agnostic, otherwise the combined lowercase language slugs.
- "title": short human-readable title (at most 10 words).
- When optional merge instructions are provided, apply them while keeping all uncontradicted rules from the source learnings.`
)

type uiLearningMergeDraft struct {
	ID        string               `json:"id"`
	Project   string               `json:"project"`
	Languages []string             `json:"languages"`
	Category  string               `json:"category"`
	Title     string               `json:"title"`
	Content   string               `json:"content"`
	Evidence  string               `json:"evidence"`
	Status    store.LearningStatus `json:"status"`
}

type uiLearningMergeDraftResponse struct {
	Sources []store.Learning     `json:"sources"`
	Draft   uiLearningMergeDraft `json:"draft"`
	Warning string               `json:"warning,omitempty"`
}

type uiLearningMergeApplyResponse struct {
	Learning   store.Learning `json:"learning"`
	DeletedIDs []string       `json:"deleted_ids"`
	Warning    string         `json:"warning,omitempty"`
}

func (a *uiAPI) handleLearningMergeDraft(w http.ResponseWriter, r *http.Request) {
	var req struct {
		IDs          []string `json:"ids"`
		Instructions string   `json:"instructions"`
	}
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	ids, err := store.NormalizeMergeSourceIDs(req.IDs)
	if err != nil {
		writeError(w, err)
		return
	}
	instructions := strings.TrimSpace(req.Instructions)
	if utf8.RuneCountInString(instructions) > maxMergeInstructionsRunes {
		writeError(w, badRequestError{msg: fmt.Sprintf("instructions cannot exceed %d characters", maxMergeInstructionsRunes)})
		return
	}
	if a.inf == nil {
		writeError(w, serviceUnavailableError{msg: "local AI inference is not configured"})
		return
	}

	ctx := r.Context()
	sources := make([]store.Learning, 0, len(ids))
	for _, id := range ids {
		l, err := a.store.GetLearning(ctx, id)
		if err != nil {
			writeError(w, err)
			return
		}
		if l.Status != store.LearningStatusCandidate && l.Status != store.LearningStatusActive {
			writeError(w, fmt.Errorf("%w: learning %q has status %q; only candidate or active learnings can be merged",
				store.ErrConflict, l.ID, l.Status))
			return
		}
		sources = append(sources, l)
	}

	chatCtx, cancel := context.WithTimeout(ctx, uiLearningMergeChatTimeout)
	defer cancel()

	raw, err := a.inf.ChatJSON(chatCtx, learningMergeSystemPrompt, buildLearningMergePrompt(sources, instructions), learningMergeMaxTokens)
	if err != nil {
		writeError(w, serviceUnavailableError{msg: fmt.Sprintf("local AI merge failed: %v", err)})
		return
	}
	draft, err := parseLearningMergeDraft(raw, sources)
	if err != nil {
		writeError(w, serviceUnavailableError{msg: fmt.Sprintf("local AI returned invalid merge draft: %v", err)})
		return
	}
	writeJSON(w, http.StatusOK, uiLearningMergeDraftResponse{
		Sources: sources,
		Draft:   draft,
		Warning: store.LearningLengthWarning(draft.Content),
	})
}

func (a *uiAPI) handleLearningMergeApply(w http.ResponseWriter, r *http.Request) {
	var req struct {
		SourceIDs []string             `json:"source_ids"`
		ID        string               `json:"id"`
		Project   string               `json:"project"`
		Languages []string             `json:"languages"`
		Category  string               `json:"category"`
		Title     string               `json:"title"`
		Content   string               `json:"content"`
		Status    store.LearningStatus `json:"status"`
	}
	if err := decodeJSON(w, r, &req); err != nil {
		writeError(w, err)
		return
	}
	sourceIDs, err := store.NormalizeMergeSourceIDs(req.SourceIDs)
	if err != nil {
		writeError(w, err)
		return
	}

	target := store.SaveLearningInput{
		ID:          strings.TrimSpace(req.ID),
		Project:     req.Project,
		Languages:   req.Languages,
		Category:    req.Category,
		Title:       strings.TrimSpace(req.Title),
		Content:     strings.TrimSpace(req.Content),
		Status:      cmp.Or(req.Status.TrimSpace(), store.LearningStatusActive),
		SourceAgent: "webui",
	}
	if err := store.ValidateLearningInput(target); err != nil {
		writeError(w, badRequestError{msg: err.Error()})
		return
	}
	if target.Status != store.LearningStatusCandidate && target.Status != store.LearningStatusActive {
		writeError(w, badRequestError{msg: "merged learning status must be candidate or active"})
		return
	}
	if findings := secrets.Scan(target.ID + "\n" + target.Title + "\n" + target.Content); len(findings) > 0 {
		writeError(w, &secrets.FindingsError{Findings: findings})
		return
	}

	if a.inf != nil {
		embedCtx, cancel := context.WithTimeout(r.Context(), uiResourceEmbedTimeout)
		if vec, embedErr := a.inf.EmbedDocument(embedCtx, store.LearningEmbedText(target.Title, target.Content)); embedErr == nil {
			target.Embedding = vec
		}
		cancel()
	}

	res, err := a.store.ConsolidateLearnings(r.Context(), &store.ConsolidateLearningsInput{
		SourceIDs: sourceIDs,
		Target:    target,
	})
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, uiLearningMergeApplyResponse{
		Learning:   res.Learning,
		DeletedIDs: nonNilSlice(res.DeletedIDs),
		Warning:    store.LearningLengthWarning(res.Learning.Content),
	})
}

func buildLearningMergePrompt(sources []store.Learning, instructions string) string {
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
	if instructions != "" {
		fmt.Fprintf(&b, "\n## Optional Merge Instructions\n%s\n", instructions)
	}
	return b.String()
}

func parseLearningMergeDraft(raw string, sources []store.Learning) (uiLearningMergeDraft, error) {
	cleaned := enrich.ExtractJSONObject(raw)
	if cleaned == "" {
		return uiLearningMergeDraft{}, errors.New("empty merge draft response")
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
		return uiLearningMergeDraft{}, fmt.Errorf("parse merge draft json: %w", err)
	}

	title := strings.TrimSpace(wire.Title)
	content := strings.TrimSpace(wire.Content)
	if title == "" || content == "" {
		return uiLearningMergeDraft{}, errors.New("merge draft missing title or content")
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

	return uiLearningMergeDraft{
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
