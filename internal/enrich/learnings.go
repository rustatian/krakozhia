package enrich

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"math"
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
	maxUserTurnRunes       = 4000
	maxAssistantTurnRunes  = 300
	excerptOmissionMarker  = "[... middle turns omitted ...]"

	// LearningSameSessionMaxDistance deduplicates re-extracted paraphrases from the same chat session.
	LearningSameSessionMaxDistance = 0.24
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

// GlobalRule holds one atomic bullet or rule parsed from GlobalInstructions Markdown.
type GlobalRule struct {
	ID      string
	Section string
	Text    string
}

type embeddedGlobalRule struct {
	GlobalRule
	vec []float32
}

type matchedGlobalRule struct {
	GlobalRule
	Distance float64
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
	for _, item := range candidates {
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

		verdict, matched := EvaluateLearningFastPath(item.ID, cs.ID, neighbors)
		if !matched {
			globalMatches, err := w.matchGlobalInstructionRules(ctx, vec)
			if err != nil {
				return err
			}
			neighborStatus := make(map[string]string, len(neighbors)+len(globalMatches))
			for _, n := range neighbors {
				neighborStatus[n.ID] = n.Status
			}
			for _, g := range globalMatches {
				neighborStatus[g.ID] = "active"
			}
			redactedCand := item
			redactedCand.Title = title
			redactedCand.Content = content
			redactedCand.UserQuote = quote
			rawVerdict, err := w.inf.ChatJSON(ctx, learningVerifySystemPrompt, buildLearningVerifyPrompt(redactedCand, project, neighbors, globalMatches), 256)
			if err != nil {
				return err
			}
			verdict, err = ParseLearningVerdict(rawVerdict, neighborStatus)
			if err != nil {
				return err
			}
		}

		switch verdict.Verdict {
		case "KEEP":
			if _, _, err := w.store.SaveCandidateLearning(ctx, store.SaveLearningInput{
				ID:          item.ID,
				Project:     project,
				Languages:   item.Languages,
				Category:    item.Category,
				Title:       title,
				Content:     content,
				Evidence:    evText,
				Status:      "candidate",
				SourceAgent: cs.SourceAgent,
				Embedding:   vec,
			}); err != nil {
				return err
			}
		case "MERGE":
			merged, ok, err := w.store.MergeCandidateLearning(ctx, verdict.TargetID, evText, cs.SourceAgent)
			if err != nil {
				return err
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
		for i, l := range rows {
			texts[i] = store.LearningEmbedText(l.Title, l.Content)
		}
		vecs, err := w.inf.EmbedDocuments(ctx, texts)
		if err != nil {
			return err
		}
		if len(vecs) != len(rows) {
			return fmt.Errorf("inference returned %d embeddings for %d learnings", len(vecs), len(rows))
		}
		for i, l := range rows {
			if len(vecs[i]) == 0 {
				return fmt.Errorf("empty embedding returned for learning %q", l.ID)
			}
			if err := w.store.UpdateLearningEmbedding(ctx, l.ID, vecs[i]); err != nil {
				return err
			}
		}
	}
}

func (w *Worker) includeExactIDNeighbor(ctx context.Context, id string, neighbors []store.SimilarLearning) ([]store.SimilarLearning, error) {
	for _, n := range neighbors {
		if n.ID == id {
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

func (w *Worker) matchGlobalInstructionRules(ctx context.Context, vec []float32) ([]matchedGlobalRule, error) {
	gi, err := w.store.GetGlobalInstructions(ctx, 0)
	if errors.Is(err, store.ErrNotFound) || strings.TrimSpace(gi.ContentMD) == "" {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}

	embedded, err := w.embeddedGlobalRules(ctx, gi)
	if err != nil {
		return nil, err
	}

	var matches []matchedGlobalRule
	for _, r := range embedded {
		dist := CosineDistance(vec, r.vec)
		if dist <= GlobalInstructionMaxDistance {
			matches = append(matches, matchedGlobalRule{
				GlobalRule: r.GlobalRule,
				Distance:   dist,
			})
		}
	}
	slices.SortFunc(matches, func(a, b matchedGlobalRule) int {
		if c := cmp.Compare(a.Distance, b.Distance); c != 0 {
			return c
		}
		return strings.Compare(a.ID, b.ID)
	})
	if len(matches) > maxVerifyGlobalRules {
		matches = matches[:maxVerifyGlobalRules]
	}
	return matches, nil
}

func (w *Worker) embeddedGlobalRules(ctx context.Context, gi store.GlobalInstructions) ([]embeddedGlobalRule, error) {
	w.giMu.Lock()
	if w.giHash == gi.ContentHash && len(w.giRules) > 0 {
		cached := w.giRules
		w.giMu.Unlock()
		return cached, nil
	}
	w.giMu.Unlock()

	rules := ParseGlobalInstructionRules(gi.ContentMD)
	texts := make([]string, len(rules))
	for i, r := range rules {
		text := r.Text
		if r.Section != "" {
			text = r.Section + ": " + r.Text
		}
		texts[i] = text
	}
	vecs, err := w.inf.EmbedDocuments(ctx, texts)
	if err != nil {
		return nil, err
	}
	if len(vecs) != len(rules) {
		return nil, fmt.Errorf("inference returned %d embeddings for %d global rules", len(vecs), len(rules))
	}
	embedded := make([]embeddedGlobalRule, len(rules))
	for i, r := range rules {
		embedded[i] = embeddedGlobalRule{GlobalRule: r, vec: vecs[i]}
	}

	w.giMu.Lock()
	w.giHash = gi.ContentHash
	w.giRules = embedded
	w.giMu.Unlock()
	return embedded, nil
}

// ParseGlobalInstructionRules splits global instructions Markdown into atomic bullet-level rules.
func ParseGlobalInstructionRules(contentMD string) []GlobalRule {
	normalized := strings.ReplaceAll(contentMD, "\r\n", "\n")
	var (
		rules     []GlobalRule
		section   string
		cur       strings.Builder
		fenceChar byte
		fenceLen  int
	)
	flush := func() {
		text := strings.TrimSpace(cur.String())
		cur.Reset()
		if text == "" {
			return
		}
		rules = append(rules, GlobalRule{
			ID:      fmt.Sprintf("G%02d", len(rules)+1),
			Section: section,
			Text:    text,
		})
	}

	for line := range strings.SplitSeq(normalized, "\n") {
		trimmed := strings.TrimSpace(line)
		if isFenceLine(trimmed, &fenceChar, &fenceLen) {
			if cur.Len() > 0 {
				cur.WriteByte(' ')
			}
			cur.WriteString(trimmed)
			continue
		}
		if fenceLen > 0 {
			if cur.Len() > 0 {
				cur.WriteByte(' ')
			}
			if trimmed != "" {
				cur.WriteString(trimmed)
			}
			continue
		}
		if trimmed == "" {
			flush()
			continue
		}
		if strings.HasPrefix(trimmed, "#") {
			flush()
			section = strings.TrimSpace(strings.TrimLeft(trimmed, "#"))
			continue
		}
		if rest, ok := strings.CutPrefix(trimmed, "- "); ok {
			flush()
			cur.WriteString(strings.TrimSpace(rest))
			continue
		}
		if rest, ok := strings.CutPrefix(trimmed, "* "); ok {
			flush()
			cur.WriteString(strings.TrimSpace(rest))
			continue
		}
		if cur.Len() > 0 {
			cur.WriteByte(' ')
		}
		cur.WriteString(trimmed)
	}
	flush()
	return rules
}

func isFenceLine(trimmed string, fenceChar *byte, fenceLen *int) bool {
	if len(trimmed) < 3 {
		return false
	}
	ch := trimmed[0]
	if ch != '`' && ch != '~' {
		return false
	}
	n := 0
	for n < len(trimmed) && trimmed[n] == ch {
		n++
	}
	if n < 3 {
		return false
	}
	if *fenceLen == 0 {
		if ch == '`' && strings.ContainsRune(trimmed[n:], '`') {
			return false
		}
		*fenceChar = ch
		*fenceLen = n
		return true
	}
	if ch == *fenceChar && n >= *fenceLen && strings.TrimSpace(trimmed[n:]) == "" {
		*fenceChar = 0
		*fenceLen = 0
		return true
	}
	return false
}

// CosineDistance computes cosine distance (1 - cosine similarity) matching pgvector's <=> operator.
func CosineDistance(a, b []float32) float64 {
	if len(a) == 0 || len(a) != len(b) {
		return 1.0
	}
	var dot, normA, normB float64
	for i := range a {
		fa := float64(a[i])
		fb := float64(b[i])
		dot += fa * fb
		normA += fa * fa
		normB += fb * fb
	}
	if normA == 0 || normB == 0 {
		return 1.0
	}
	return 1.0 - dot/(math.Sqrt(normA)*math.Sqrt(normB))
}

func verdictForExistingStatus(status, targetID, reason string) LearningVerdict {
	switch status {
	case "candidate":
		return LearningVerdict{Verdict: "MERGE", TargetID: targetID, Reason: reason}
	case "rejected", "archived":
		return LearningVerdict{Verdict: "DROP_REJECTED", TargetID: targetID, Reason: reason}
	default:
		return LearningVerdict{Verdict: "DROP_COVERED", TargetID: targetID, Reason: reason}
	}
}

// EvaluateLearningFastPath resolves deterministic exact-ID, tight-cosine, and same-session matches without calling the LLM judge.
func EvaluateLearningFastPath(candID, chatID string, neighbors []store.SimilarLearning) (LearningVerdict, bool) {
	for _, n := range neighbors {
		if n.ID == candID {
			return verdictForExistingStatus(n.Status, n.ID, "exact learning id match"), true
		}
	}
	for _, n := range neighbors {
		if n.Distance <= store.LearningDedupMaxDistance {
			return verdictForExistingStatus(n.Status, n.ID, fmt.Sprintf("cosine distance %.3f <= %.2f", n.Distance, store.LearningDedupMaxDistance)), true
		}
	}
	if chatID != "" {
		for _, n := range neighbors {
			if n.Distance <= LearningSameSessionMaxDistance && evidenceMentionsChat(n.Evidence, chatID) {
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
func ParseLearningVerdict(raw string, neighborStatus map[string]string) (LearningVerdict, error) {
	cleaned := extractJSONObject(raw)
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
			// Keep the candidate for human review when a deterministic temperature=0 response names an unknown target.
			return LearningVerdict{Verdict: "KEEP", Reason: "fallback: unknown merge target"}, nil
		}
		return verdictForExistingStatus(status, v.TargetID, v.Reason), nil
	default:
		return LearningVerdict{}, fmt.Errorf("invalid learning verdict %q", v.Verdict)
	}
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
	for _, item := range items {
		if !slices.Contains([]string{"explicit_rule", "behavior_correction"}, item.Trigger) {
			continue
		}
		if item.AppliesTo != "standing_policy" {
			continue
		}
		if !quoteMatchesNormalizedTurns(userTexts, item.UserQuote) {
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

	cleaned := make([]excerptTurn, 0, len(turns))
	for _, t := range turns {
		switch t.role {
		case "user":
			cleaned = append(cleaned, excerptTurn{role: "user", text: truncateRunes(strings.TrimSpace(t.text), maxUserTurnRunes)})
		case "assistant":
			cleaned = append(cleaned, excerptTurn{role: "assistant", text: strings.TrimSpace(t.text)})
		case "omitted":
			cleaned = append(cleaned, excerptTurn{role: "omitted", text: excerptOmissionMarker})
		}
	}

	// Stage 1: progressively compact Assistant turns while keeping all User turns intact.
	var budgeted []excerptTurn
	for _, asstCap := range []int{maxAssistantTurnRunes, 140} {
		budgeted = compactExcerptAssistantTurns(cleaned, asstCap)
		if rendered := renderExcerptTurns(budgeted); utf8.RuneCountInString(rendered) <= maxRunes {
			return rendered
		}
	}

	// Stage 2: drop middle Assistant turns (keeping all User turns and final Assistant turn) on turn boundaries.
	if userFocused := dropExcerptMiddleAssistants(budgeted); len(userFocused) > 0 {
		if rendered := renderExcerptTurns(userFocused); utf8.RuneCountInString(rendered) <= maxRunes {
			return rendered
		}
		budgeted = userFocused
	}

	// Stage 3: keep head (40%) and tail (60%) turns around excerptOmissionMarker so late corrections stay intact.
	return fitExcerptHeadTail(budgeted, maxRunes)
}

func compactExcerptAssistantTurns(turns []excerptTurn, maxAsstRunes int) []excerptTurn {
	out := make([]excerptTurn, len(turns))
	for i, t := range turns {
		if t.role == "assistant" {
			t.text = compactAssistantText(t.text, maxAsstRunes)
		}
		out[i] = t
	}
	return out
}

func dropExcerptMiddleAssistants(turns []excerptTurn) []excerptTurn {
	lastAsst := -1
	for i := len(turns) - 1; i >= 0; i-- {
		if turns[i].role == "assistant" {
			lastAsst = i
			break
		}
	}
	var out []excerptTurn
	omitted := false
	for i, t := range turns {
		if t.role == "user" || i == lastAsst {
			if omitted && (len(out) == 0 || out[len(out)-1].role != "omitted") {
				out = append(out, excerptTurn{role: "omitted", text: excerptOmissionMarker})
			}
			omitted = false
			out = append(out, t)
			continue
		}
		omitted = true
	}
	return out
}

func renderExcerptTurns(turns []excerptTurn) string {
	var b strings.Builder
	for i, t := range turns {
		if i > 0 {
			b.WriteString("\n\n")
		}
		switch t.role {
		case "user":
			b.WriteString("User: ")
			b.WriteString(t.text)
		case "assistant":
			b.WriteString("Assistant: ")
			b.WriteString(t.text)
		default:
			b.WriteString(t.text)
		}
	}
	return strings.TrimSpace(b.String())
}

func excerptTurnRuneLen(t excerptTurn) int {
	n := utf8.RuneCountInString(t.text)
	switch t.role {
	case "user":
		n += len("User: ")
	case "assistant":
		n += len("Assistant: ")
	}
	return n
}

func fitExcerptHeadTail(turns []excerptTurn, maxRunes int) string {
	real := make([]excerptTurn, 0, len(turns))
	firstUserIdx := -1
	lastUserIdx := -1
	for _, t := range turns {
		if t.role != "user" && t.role != "assistant" {
			continue
		}
		if t.role == "user" {
			if firstUserIdx < 0 {
				firstUserIdx = len(real)
			}
			lastUserIdx = len(real)
		}
		real = append(real, t)
	}
	if len(real) == 0 {
		return ""
	}
	fallbackTurn := real[0]
	if lastUserIdx >= 0 {
		fallbackTurn = real[lastUserIdx]
	}

	markerRunes := utf8.RuneCountInString(excerptOmissionMarker)
	if maxRunes <= markerRunes+16 || len(real) == 1 {
		return truncateExcerptTurn(fallbackTurn, maxRunes)
	}

	budget := maxRunes - markerRunes - 4
	headBudget := budget * 2 / 5
	tailBudget := budget - headBudget

	var head []excerptTurn
	headUsed := 0
	for _, t := range real {
		cost := excerptTurnRuneLen(t)
		sep := 0
		if len(head) > 0 {
			sep = 2
		}
		if headUsed+sep+cost > headBudget {
			break
		}
		head = append(head, t)
		headUsed += sep + cost
	}

	tailMinIdx := len(head)
	tailBudget += headBudget - headUsed
	var tailRev []excerptTurn
	tailUsed := 0
	for i := len(real) - 1; i >= tailMinIdx; i-- {
		cost := excerptTurnRuneLen(real[i])
		sep := 0
		if len(tailRev) > 0 {
			sep = 2
		}
		if tailUsed+sep+cost > tailBudget {
			break
		}
		tailRev = append(tailRev, real[i])
		tailUsed += sep + cost
	}
	slices.Reverse(tailRev)

	hasUser := slices.ContainsFunc(head, func(t excerptTurn) bool { return t.role == "user" }) ||
		slices.ContainsFunc(tailRev, func(t excerptTurn) bool { return t.role == "user" })
	if !hasUser && firstUserIdx >= 0 {
		return truncateExcerptTurn(real[lastUserIdx], maxRunes)
	}

	var assembled []excerptTurn
	assembled = append(assembled, head...)
	if len(head)+len(tailRev) < len(real) {
		assembled = append(assembled, excerptTurn{role: "omitted", text: excerptOmissionMarker})
	}
	assembled = append(assembled, tailRev...)
	rendered := renderExcerptTurns(assembled)
	if utf8.RuneCountInString(rendered) <= maxRunes {
		return rendered
	}
	return truncateExcerptTurn(fallbackTurn, maxRunes)
}

func truncateExcerptTurn(t excerptTurn, maxRunes int) string {
	switch t.role {
	case "user":
		if maxRunes <= len("User: ") {
			return truncateRunes("User: "+t.text, maxRunes)
		}
		return "User: " + truncateRunes(t.text, maxRunes-len("User: "))
	case "assistant":
		if maxRunes <= len("Assistant: ") {
			return truncateRunes("Assistant: "+t.text, maxRunes)
		}
		return "Assistant: " + truncateRunes(t.text, maxRunes-len("Assistant: "))
	default:
		return truncateRunes(t.text, maxRunes)
	}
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
		if trimmed == excerptOmissionMarker {
			flush()
			turns = append(turns, excerptTurn{role: "omitted", text: excerptOmissionMarker})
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
