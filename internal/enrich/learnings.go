package enrich

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	maxExtractedPerSession = 3
	minUserQuoteRunes      = 6
	maxUserTurnRunes       = 4000
	maxAssistantTurnRunes  = 300

	// LearningVerifyMaxDistance bounds existing learning neighbors passed to the Stage 2 judge.
	LearningVerifyMaxDistance = 0.42
	// GlobalInstructionMaxDistance bounds global instruction rules passed to the Stage 2 judge.
	GlobalInstructionMaxDistance = 0.34

	maxVerifyLearningNeighbors = 5
	maxVerifyGlobalRules       = 3
)

// ExtractedLearning holds one collaboration learning candidate extracted from a chat session.
type ExtractedLearning struct {
	ID        string   `json:"id"`
	Scope     string   `json:"scope,omitempty"`
	Languages []string `json:"languages,omitempty"`
	Category  string   `json:"category"`
	Trigger   string   `json:"trigger"`
	AppliesTo string   `json:"applies_to"`
	Title     string   `json:"title"`
	Content   string   `json:"content"`
	UserQuote string   `json:"user_quote"`
}

// LearningVerdict holds the Stage 2 verification and consolidation decision for one candidate learning.
type LearningVerdict struct {
	Verdict  string `json:"verdict"`
	TargetID string `json:"target_id,omitempty"`
	Reason   string `json:"reason,omitempty"`
}

type excerptTurn struct {
	role string // "user", "assistant", "omitted", or "" for truncated unlabeled fragments
	text string
}

func (w *Worker) extractLearnings(ctx context.Context, chatID string) error {
	cs, err := w.store.GetChatSession(ctx, chatID)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil {
		return err
	}
	if cs.LearningsHash == cs.TranscriptHash || strings.TrimSpace(cs.RawExcerpt) == "" {
		return nil
	}

	raw, err := w.inf.ChatJSON(ctx, learningExtractSystemPrompt, buildLearningExtractPrompt(cs), 1024)
	if err != nil {
		return err
	}
	parsed, err := ParseExtractedLearnings(raw)
	if err != nil {
		return err
	}
	candidates := FilterExtractedLearnings(parsed, cs.RawExcerpt)
	if len(candidates) == 0 {
		return w.store.MarkChatLearningsExtracted(ctx, cs.ID, cs.TranscriptHash)
	}

	if err := w.ensureLearningEmbeddings(ctx); err != nil {
		return err
	}

	prefix := fmt.Sprintf("[%s %s %s]", cs.UpdatedAt.UTC().Format(time.DateOnly), cs.Project, cs.ID)
	for i := range candidates {
		item := &candidates[i]
		title, _ := secrets.Redact(item.Title)
		content, _ := secrets.Redact(item.Content)
		quote, _ := secrets.Redact(item.UserQuote)
		evText := prefix
		if quote != "" {
			evText = prefix + " " + quote
		}
		project := cs.Project
		if item.Scope == "general" {
			project = ""
		}

		vec, err := w.inf.EmbedDocument(ctx, store.LearningEmbedText(title, content))
		if err != nil {
			return err
		}
		neighbors, err := w.store.FindSimilarLearnings(ctx, vec, LearningVerifyMaxDistance, maxVerifyLearningNeighbors)
		if err != nil {
			return err
		}
		neighbors, err = w.includeExactIDNeighbor(ctx, item.ID, neighbors)
		if err != nil {
			return err
		}

		redactedCand := *item
		redactedCand.Title = title
		redactedCand.Content = content
		redactedCand.UserQuote = quote
		verdict, err := w.verifyLearningCandidate(ctx, cs.ID, project, &redactedCand, vec, neighbors)
		if err != nil {
			return err
		}

		switch verdict.Verdict {
		case "KEEP":
			saved, created, err := w.store.SaveCandidateLearning(ctx, store.SaveLearningInput{
				ID:          item.ID,
				Project:     project,
				Languages:   item.Languages,
				Category:    item.Category,
				Title:       title,
				Content:     content,
				Evidence:    evText,
				Status:      store.LearningStatusCandidate,
				SourceAgent: cs.SourceAgent,
				Embedding:   vec,
			})
			if err != nil {
				return err
			}
			if created {
				w.publishBusEvent(eventbus.Event{
					Topic:           eventbus.TopicLearning,
					Action:          "candidate.created",
					Project:         saved.Project,
					TargetID:        saved.ID,
					AffectsStats:    true,
					AffectsProjects: true,
					Activity: &eventbus.Activity{
						Topic:  eventbus.TopicLearning,
						Action: "candidate",
						Title:  saved.Title,
						Detail: fmt.Sprintf("%s · candidate", saved.Category),
					},
				})
			}
		case "MERGE":
			merged, ok, err := w.store.MergeCandidateLearning(ctx, verdict.TargetID, evText, cs.SourceAgent)
			if err != nil {
				return err
			}
			if ok {
				w.publishBusEvent(eventbus.Event{
					Topic:           eventbus.TopicLearning,
					Action:          "candidate.merged",
					Project:         merged.Project,
					TargetID:        merged.ID,
					AffectsStats:    true,
					AffectsProjects: true,
					Activity: &eventbus.Activity{
						Topic:  eventbus.TopicLearning,
						Action: string(merged.Status),
						Title:  merged.Title,
						Detail: fmt.Sprintf("%s · evidence merged", merged.Category),
					},
				})
			}
			w.log.Info("merged candidate learning", "chat_id", cs.ID, "candidate_id", item.ID, "target_id", verdict.TargetID, "merged", ok, "merged_id", merged.ID, "reason", verdict.Reason)
		default:
			w.log.Info("dropped candidate learning", "chat_id", cs.ID, "candidate_id", item.ID, "verdict", verdict.Verdict, "target_id", verdict.TargetID, "reason", verdict.Reason)
		}
	}
	return w.store.MarkChatLearningsExtracted(ctx, cs.ID, cs.TranscriptHash)
}

func (w *Worker) ensureLearningEmbeddings(ctx context.Context) error {
	for {
		rows, err := w.store.ListUnembeddedLearnings(ctx, 16)
		if err != nil {
			return err
		}
		if len(rows) == 0 {
			return nil
		}
		texts := make([]string, len(rows))
		for i := range rows {
			texts[i] = store.LearningEmbedText(rows[i].Title, rows[i].Content)
		}
		vecs, err := w.inf.EmbedDocuments(ctx, texts)
		if err != nil {
			return err
		}
		if len(vecs) != len(rows) {
			return fmt.Errorf("inference returned %d embeddings for %d learnings", len(vecs), len(rows))
		}
		for i := range rows {
			if len(vecs[i]) == 0 {
				return fmt.Errorf("empty embedding returned for learning %q", rows[i].ID)
			}
			if err := w.store.UpdateLearningEmbedding(ctx, rows[i].ID, vecs[i]); err != nil {
				return err
			}
		}
	}
}

func (w *Worker) includeExactIDNeighbor(ctx context.Context, id string, neighbors []store.SimilarLearning) ([]store.SimilarLearning, error) {
	for i := range neighbors {
		if neighbors[i].ID == id {
			return neighbors, nil
		}
	}
	existing, err := w.store.GetLearning(ctx, id)
	if errors.Is(err, store.ErrNotFound) {
		return neighbors, nil
	}
	if err != nil {
		return nil, err
	}
	return append([]store.SimilarLearning{{Learning: existing, Distance: 1.0}}, neighbors...), nil
}

func (w *Worker) verifyLearningCandidate(
	ctx context.Context,
	chatID, project string,
	cand *ExtractedLearning,
	vec []float32,
	neighbors []store.SimilarLearning,
) (LearningVerdict, error) {
	if verdict, matched := EvaluateLearningFastPath(cand.ID, chatID, neighbors); matched {
		return verdict, nil
	}
	globalMatches, err := w.globalRules.Match(ctx, w.store, w.inf.EmbedDocuments, vec, GlobalInstructionMaxDistance, maxVerifyGlobalRules)
	if err != nil {
		return LearningVerdict{}, err
	}
	if len(globalMatches) > 0 && globalMatches[0].Distance <= store.LearningDedupMaxDistance {
		return LearningVerdict{
			Verdict:  "DROP_COVERED",
			TargetID: globalMatches[0].ID,
			Reason:   fmt.Sprintf("global instruction match at cosine distance %.3f <= %.2f", globalMatches[0].Distance, store.LearningDedupMaxDistance),
		}, nil
	}
	neighborStatus := make(map[string]store.LearningStatus, len(neighbors)+len(globalMatches))
	for i := range neighbors {
		neighborStatus[neighbors[i].ID] = neighbors[i].Status
	}
	for _, g := range globalMatches {
		neighborStatus[g.ID] = store.LearningStatusActive
	}
	rawVerdict, err := w.inf.ChatJSON(ctx, learningVerifySystemPrompt, buildLearningVerifyPrompt(cand, project, neighbors, globalMatches), 256)
	if err != nil {
		return LearningVerdict{}, err
	}
	return ParseLearningVerdict(rawVerdict, neighborStatus)
}

func verdictForExistingStatus(status store.LearningStatus, targetID, reason string) LearningVerdict {
	switch status {
	case store.LearningStatusCandidate:
		return LearningVerdict{Verdict: "MERGE", TargetID: targetID, Reason: reason}
	case store.LearningStatusRejected, store.LearningStatusArchived:
		return LearningVerdict{Verdict: "DROP_REJECTED", TargetID: targetID, Reason: reason}
	default:
		return LearningVerdict{Verdict: "DROP_COVERED", TargetID: targetID, Reason: reason}
	}
}

// EvaluateLearningFastPath resolves deterministic exact-ID, tight-cosine, and same-session matches without calling the LLM judge.
func EvaluateLearningFastPath(candID, chatID string, neighbors []store.SimilarLearning) (LearningVerdict, bool) {
	for i := range neighbors {
		n := &neighbors[i]
		if n.ID == candID {
			return verdictForExistingStatus(n.Status, n.ID, "exact learning id match"), true
		}
	}
	for i := range neighbors {
		n := &neighbors[i]
		if n.Distance <= store.LearningDedupMaxDistance {
			return verdictForExistingStatus(n.Status, n.ID, fmt.Sprintf("cosine distance %.3f <= %.2f", n.Distance, store.LearningDedupMaxDistance)), true
		}
	}
	if chatID != "" {
		for i := range neighbors {
			n := &neighbors[i]
			if n.Distance <= store.LearningSameSessionMaxDistance && evidenceMentionsChat(n.Evidence, chatID) {
				return verdictForExistingStatus(n.Status, n.ID, fmt.Sprintf("same session match at cosine distance %.3f", n.Distance)), true
			}
		}
	}
	return LearningVerdict{}, false
}

func evidenceMentionsChat(evidence, chatID string) bool {
	if chatID == "" {
		return false
	}
	for rest := evidence; ; {
		idx := strings.Index(rest, chatID)
		if idx < 0 {
			return false
		}
		beforeOK := idx == 0 || !isSessionIDByte(rest[idx-1])
		afterIdx := idx + len(chatID)
		afterOK := afterIdx == len(rest) || !isSessionIDByte(rest[afterIdx])
		if beforeOK && afterOK {
			return true
		}
		rest = rest[idx+1:]
	}
}

func isSessionIDByte(b byte) bool {
	return (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9') || b == '-' || b == '_' || b == ':'
}

// ParseLearningVerdict parses Stage 2 judge JSON and enforces candidate-only merge safety.
func ParseLearningVerdict(raw string, neighborStatus map[string]store.LearningStatus) (LearningVerdict, error) {
	cleaned := ExtractJSONObject(raw)
	if cleaned == "" {
		return LearningVerdict{}, errors.New("empty learning verdict response")
	}
	var v LearningVerdict
	if err := json.Unmarshal([]byte(cleaned), &v); err != nil {
		return LearningVerdict{}, fmt.Errorf("parse learning verdict json: %w", err)
	}
	v.Verdict = strings.ToUpper(strings.TrimSpace(v.Verdict))
	v.TargetID = strings.TrimSpace(v.TargetID)
	v.Reason = strings.TrimSpace(v.Reason)

	switch v.Verdict {
	case "KEEP", "DROP_TACTICAL", "DROP_COVERED", "DROP_REJECTED":
		return v, nil
	case "MERGE":
		status, ok := neighborStatus[v.TargetID]
		if !ok {
			// Keep the candidate for human review when the judge names an unknown target.
			return LearningVerdict{Verdict: "KEEP", Reason: "fallback: unknown merge target"}, nil
		}
		return verdictForExistingStatus(status, v.TargetID, v.Reason), nil
	default:
		return LearningVerdict{}, fmt.Errorf("invalid learning verdict %q", v.Verdict)
	}
}

// ParseExtractedLearnings parses structured JSON collaboration learning candidates from Stage 1 output.
func ParseExtractedLearnings(raw string) ([]ExtractedLearning, error) {
	cleaned := ExtractJSONObject(raw)
	if cleaned == "" {
		return nil, errors.New("empty learning extraction response")
	}
	var wire struct {
		Learnings *[]ExtractedLearning `json:"learnings"`
	}
	if err := json.Unmarshal([]byte(cleaned), &wire); err != nil {
		return nil, fmt.Errorf("parse extracted learnings json: %w", err)
	}
	if wire.Learnings == nil {
		return nil, errors.New("learning extraction response missing learnings array")
	}

	seen := make(map[string]bool, len(*wire.Learnings))
	var out []ExtractedLearning
	for i := range *wire.Learnings {
		item := &(*wire.Learnings)[i]
		id := store.SanitizeLearningID(item.ID)
		title := strings.TrimSpace(item.Title)
		content := strings.TrimSpace(item.Content)
		quote := strings.TrimSpace(item.UserQuote)
		if id == "" || title == "" || content == "" || quote == "" || seen[id] {
			continue
		}
		cat, err := store.NormalizeLearningCategory(item.Category)
		if err != nil {
			cat = "workflow"
		}
		scope := "project"
		if strings.EqualFold(strings.TrimSpace(item.Scope), "general") {
			scope = "general"
		}
		seen[id] = true
		out = append(out, ExtractedLearning{
			ID:        id,
			Scope:     scope,
			Languages: sanitizeExtractedLanguages(item.Languages),
			Category:  cat,
			Trigger:   strings.ToLower(strings.TrimSpace(item.Trigger)),
			AppliesTo: strings.ToLower(strings.TrimSpace(item.AppliesTo)),
			Title:     title,
			Content:   content,
			UserQuote: quote,
		})
	}
	return out, nil
}

func sanitizeExtractedLanguages(raw []string) []string {
	if len(raw) == 0 {
		return nil
	}
	seen := make(map[string]struct{}, len(raw))
	for _, item := range raw {
		lang, err := store.NormalizeLearningLanguage(item)
		if err != nil {
			continue
		}
		seen[lang] = struct{}{}
	}
	if len(seen) == 0 {
		return nil
	}
	return slices.Sorted(maps.Keys(seen))
}

// FilterExtractedLearnings keeps only durable, user-quoted rules or corrections and caps output per session.
func FilterExtractedLearnings(items []ExtractedLearning, rawExcerpt string) []ExtractedLearning {
	userTexts := normalizedUserTurnTexts(rawExcerpt)
	var out []ExtractedLearning
	for i := range items {
		item := &items[i]
		if !slices.Contains([]string{"explicit_rule", "behavior_correction"}, item.Trigger) {
			continue
		}
		if item.AppliesTo != "standing_policy" {
			continue
		}
		if !quoteMatchesNormalizedTurns(userTexts, item.UserQuote) {
			continue
		}
		out = append(out, *item)
		if len(out) == maxExtractedPerSession {
			break
		}
	}
	return out
}

// QuoteMatchesUserTurns reports whether quote appears verbatim (case- and whitespace-normalized) inside a User turn.
func QuoteMatchesUserTurns(rawExcerpt, quote string) bool {
	return quoteMatchesNormalizedTurns(normalizedUserTurnTexts(rawExcerpt), quote)
}

func normalizedUserTurnTexts(rawExcerpt string) []string {
	var out []string
	for _, t := range parseExcerptTurns(rawExcerpt) {
		if t.role == "user" {
			out = append(out, store.NormalizeLearningMatchText(t.text))
		}
	}
	return out
}

func quoteMatchesNormalizedTurns(userTexts []string, quote string) bool {
	normQuote := store.NormalizeLearningMatchText(stripOuterQuotes(quote))
	if utf8.RuneCountInString(normQuote) < minUserQuoteRunes {
		return false
	}
	for _, text := range userTexts {
		if strings.Contains(text, normQuote) {
			return true
		}
	}
	return false
}

// FormatUserFocusedExcerpt keeps User turns on clean turn boundaries and compacts or drops Assistant turns first
// so Stage 1 sees early and late user feedback without mid-turn head truncation.
func FormatUserFocusedExcerpt(rawExcerpt string, maxRunes int) string {
	if maxRunes <= 0 {
		maxRunes = 16000
	}
	turns := parseExcerptTurns(rawExcerpt)
	if !slices.ContainsFunc(turns, func(t excerptTurn) bool { return t.role == "user" }) {
		return truncateRunes(rawExcerpt, maxRunes)
	}

	cleaned := make([]chats.Turn, 0, len(turns))
	for _, t := range turns {
		switch t.role {
		case "user":
			cleaned = append(cleaned, chats.Turn{Role: "User", Text: truncateRunes(strings.TrimSpace(t.text), maxUserTurnRunes)})
		case "assistant":
			cleaned = append(cleaned, chats.Turn{Role: "Assistant", Text: strings.TrimSpace(t.text)})
		case "omitted":
			cleaned = append(cleaned, chats.Turn{Text: chats.OmissionMarker})
		}
	}
	return chats.FormatUserFocusedTurns(cleaned, maxRunes, maxAssistantTurnRunes, 140)
}

func parseExcerptTurns(rawExcerpt string) []excerptTurn {
	normalized := strings.ReplaceAll(rawExcerpt, "\r\n", "\n")
	var (
		turns   []excerptTurn
		curRole string
		curBuf  strings.Builder
	)
	flush := func() {
		if curRole == "" && curBuf.Len() == 0 {
			return
		}
		turns = append(turns, excerptTurn{
			role: curRole,
			text: strings.TrimSpace(curBuf.String()),
		})
		curRole = ""
		curBuf.Reset()
	}

	for line := range strings.SplitSeq(normalized, "\n") {
		trimmed := strings.TrimSpace(line)
		if trimmed == chats.OmissionMarker {
			flush()
			turns = append(turns, excerptTurn{role: "omitted", text: chats.OmissionMarker})
			continue
		}
		if rest, ok := strings.CutPrefix(line, "User: "); ok {
			flush()
			curRole = "user"
			curBuf.WriteString(rest)
			continue
		}
		if rest, ok := strings.CutPrefix(line, "Assistant: "); ok {
			flush()
			curRole = "assistant"
			curBuf.WriteString(rest)
			continue
		}
		if curBuf.Len() > 0 {
			curBuf.WriteByte('\n')
		}
		curBuf.WriteString(line)
	}
	flush()
	return turns
}

func stripOuterQuotes(s string) string {
	s = strings.TrimSpace(s)
	pairs := [][2]string{
		{`"`, `"`},
		{`'`, `'`},
		{"`", "`"},
		{"“", "”"},
		{"‘", "’"},
	}
	for {
		trimmed := false
		for _, p := range pairs {
			if strings.HasPrefix(s, p[0]) && strings.HasSuffix(s, p[1]) && len(s) > len(p[0])+len(p[1]) {
				s = strings.TrimSpace(s[len(p[0]) : len(s)-len(p[1])])
				trimmed = true
			}
		}
		if !trimmed {
			return s
		}
	}
}
