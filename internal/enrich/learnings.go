package enrich

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	maxExtractedPerSession = 3
	minUserQuoteRunes      = 6
	maxUserTurnRunes       = 2000
	maxAssistantTurnRunes  = 300
	excerptOmissionMarker  = "[... middle turns omitted ...]"
)

// ExtractedLearning holds one collaboration learning candidate extracted from a chat session.
type ExtractedLearning struct {
	ID        string `json:"id"`
	Scope     string `json:"scope,omitempty"`
	Category  string `json:"category"`
	Trigger   string `json:"trigger"`
	AppliesTo string `json:"applies_to"`
	Title     string `json:"title"`
	Content   string `json:"content"`
	UserQuote string `json:"user_quote"`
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

	prefix := fmt.Sprintf("[%s %s %s]", cs.UpdatedAt.UTC().Format(time.DateOnly), cs.Project, cs.ID)
	for _, item := range candidates {
		title, _ := secrets.Redact(item.Title)
		content, _ := secrets.Redact(item.Content)
		evText := prefix
		if item.UserQuote != "" {
			evText = prefix + " " + item.UserQuote
		}
		evText, _ = secrets.Redact(evText)
		project := cs.Project
		if item.Scope == "general" {
			project = ""
		}
		if _, _, err := w.store.SaveCandidateLearning(ctx, store.SaveLearningInput{
			ID:          item.ID,
			Project:     project,
			Category:    item.Category,
			Title:       title,
			Content:     content,
			Evidence:    evText,
			Status:      "candidate",
			SourceAgent: cs.SourceAgent,
		}); err != nil {
			return err
		}
	}
	return w.store.MarkChatLearningsExtracted(ctx, cs.ID, cs.TranscriptHash)
}

// ParseExtractedLearnings parses structured JSON collaboration learning candidates from Stage 1 output.
func ParseExtractedLearnings(raw string) ([]ExtractedLearning, error) {
	cleaned := extractJSONObject(raw)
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
	for _, item := range *wire.Learnings {
		id := sanitizeLearningID(item.ID)
		title := strings.TrimSpace(item.Title)
		content := strings.TrimSpace(item.Content)
		quote := strings.TrimSpace(item.UserQuote)
		if id == "" || title == "" || content == "" || quote == "" || seen[id] {
			continue
		}
		cat := strings.ToLower(strings.TrimSpace(item.Category))
		if cat == "" {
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

// FilterExtractedLearnings keeps only durable, user-quoted rules or corrections and caps output per session.
func FilterExtractedLearnings(items []ExtractedLearning, rawExcerpt string) []ExtractedLearning {
	var out []ExtractedLearning
	for _, item := range items {
		if !slices.Contains([]string{"explicit_rule", "behavior_correction"}, item.Trigger) {
			continue
		}
		if item.AppliesTo != "standing_policy" {
			continue
		}
		if !QuoteMatchesUserTurns(rawExcerpt, item.UserQuote) {
			continue
		}
		out = append(out, item)
		if len(out) == maxExtractedPerSession {
			break
		}
	}
	return out
}

// QuoteMatchesUserTurns reports whether quote appears verbatim (case- and whitespace-normalized) inside a User turn.
func QuoteMatchesUserTurns(rawExcerpt, quote string) bool {
	normQuote := normalizeMatchText(stripOuterQuotes(quote))
	if utf8.RuneCountInString(normQuote) < minUserQuoteRunes {
		return false
	}
	for _, t := range parseExcerptTurns(rawExcerpt) {
		if t.role != "user" {
			continue
		}
		if strings.Contains(normalizeMatchText(t.text), normQuote) {
			return true
		}
	}
	return false
}

// FormatUserFocusedExcerpt keeps User turns in full and compacts long Assistant turns so Stage 1 sees all user feedback.
func FormatUserFocusedExcerpt(rawExcerpt string, maxRunes int) string {
	if maxRunes <= 0 {
		maxRunes = 16000
	}
	turns := parseExcerptTurns(rawExcerpt)
	hasUser := false
	for _, t := range turns {
		if t.role == "user" {
			hasUser = true
			break
		}
	}
	if !hasUser {
		return truncateRunes(rawExcerpt, maxRunes)
	}

	var b strings.Builder
	for _, t := range turns {
		var block string
		switch t.role {
		case "user":
			block = "User: " + truncateRunes(strings.TrimSpace(t.text), maxUserTurnRunes)
		case "assistant":
			block = "Assistant: " + compactAssistantText(strings.TrimSpace(t.text), maxAssistantTurnRunes)
		case "omitted":
			block = excerptOmissionMarker
		default:
			continue
		}
		if b.Len() > 0 {
			b.WriteString("\n\n")
		}
		b.WriteString(block)
	}
	return truncateRunes(b.String(), maxRunes)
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
		switch {
		case trimmed == excerptOmissionMarker:
			flush()
			turns = append(turns, excerptTurn{role: "omitted", text: excerptOmissionMarker})
		case strings.HasPrefix(line, "User: "):
			flush()
			curRole = "user"
			curBuf.WriteString(strings.TrimPrefix(line, "User: "))
		case strings.HasPrefix(line, "Assistant: "):
			flush()
			curRole = "assistant"
			curBuf.WriteString(strings.TrimPrefix(line, "Assistant: "))
		default:
			if curBuf.Len() > 0 {
				curBuf.WriteByte('\n')
			}
			curBuf.WriteString(line)
		}
	}
	flush()
	return turns
}

func compactAssistantText(s string, maxRunes int) string {
	rs := []rune(s)
	if len(rs) <= maxRunes {
		return s
	}
	const sep = " ... "
	keep := max((maxRunes-len(sep))/2, 1)
	return string(rs[:keep]) + sep + string(rs[len(rs)-keep:])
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

func normalizeMatchText(s string) string {
	var b strings.Builder
	for word := range strings.FieldsSeq(strings.ToLower(s)) {
		if b.Len() > 0 {
			b.WriteByte(' ')
		}
		b.WriteString(word)
	}
	return b.String()
}

func sanitizeLearningID(raw string) string {
	var b strings.Builder
	prevDash := true
	for _, r := range strings.ToLower(strings.TrimSpace(raw)) {
		switch {
		case (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9'):
			b.WriteRune(r)
			prevDash = false
		case r == '-' || r == '_' || r == '/' || r == '\\' || r == '.' || r == ':' || r == ' ' || r == '\t' || r == '\n':
			if !prevDash {
				b.WriteByte('-')
				prevDash = true
			}
		}
		if b.Len() >= 64 {
			break
		}
	}
	return strings.Trim(b.String(), "-")
}
