package store

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"iter"
	"maps"
	"math"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/jackc/pgx/v5"
	"github.com/pgvector/pgvector-go"
)

// GlobalInstructions holds one stored revision of the global instructions Markdown document.
type GlobalInstructions struct {
	Revision    int       `json:"revision"`
	ContentMD   string    `json:"content_md"`
	ContentHash string    `json:"content_hash"`
	SourceAgent string    `json:"source_agent"`
	CreatedAt   time.Time `json:"created_at"`
}

// SaveGlobalInstructionsInput specifies a global instructions upload payload.
type SaveGlobalInstructionsInput struct {
	ContentMD   string `json:"content_md"`
	SourceAgent string `json:"source_agent,omitempty"`
}

// SaveGlobalInstructionsResult reports the stored revision and whether content changed.
type SaveGlobalInstructionsResult struct {
	Revision    int    `json:"revision"`
	ContentHash string `json:"content_hash"`
	Unchanged   bool   `json:"unchanged"`
}

// LearningStatus identifies the lifecycle state of a learning entry.
type LearningStatus string

const (
	LearningStatusActive    LearningStatus = "active"
	LearningStatusCandidate LearningStatus = "candidate"
	LearningStatusPromoted  LearningStatus = "promoted"
	LearningStatusArchived  LearningStatus = "archived"
	LearningStatusRejected  LearningStatus = "rejected"
)

// Learning holds one curated collaboration or workflow learning entry.
// An empty Project means the learning is general and applies to all projects.
// An empty Languages slice means the learning is language-agnostic.
type Learning struct {
	ID          string         `json:"id"`
	Project     string         `json:"project"`
	Languages   []string       `json:"languages,omitempty"`
	Category    string         `json:"category"`
	Title       string         `json:"title"`
	Content     string         `json:"content"`
	Evidence    string         `json:"evidence,omitempty"`
	Status      LearningStatus `json:"status"`
	SourceAgent string         `json:"source_agent"`
	CreatedAt   time.Time      `json:"created_at"`
	UpdatedAt   time.Time      `json:"updated_at"`
}

// SaveLearningInput specifies a learning upsert payload.
type SaveLearningInput struct {
	ID          string         `json:"id"`
	Project     string         `json:"project,omitempty"`
	Languages   []string       `json:"languages,omitempty"`
	Category    string         `json:"category"`
	Title       string         `json:"title"`
	Content     string         `json:"content"`
	Evidence    string         `json:"evidence,omitempty"`
	Status      LearningStatus `json:"status,omitempty"`
	SourceAgent string         `json:"source_agent,omitempty"`
	Embedding   []float32      `json:"-"`
	Deduplicate bool           `json:"-"`
	CreateOnly  bool           `json:"-"`
}

// SimilarLearning pairs one stored learning with its cosine distance to a query vector.
type SimilarLearning struct {
	Learning
	Distance float64
}

// SimilarLearningRef holds a compact overlap pointer for write warnings and UI candidate triage.
type SimilarLearningRef struct {
	ID       string         `json:"id"`
	Project  string         `json:"project,omitempty"`
	Status   LearningStatus `json:"status"`
	Title    string         `json:"title"`
	Distance float64        `json:"distance"`
}

// GlobalRule holds one atomic bullet or rule parsed from GlobalInstructions Markdown.
type GlobalRule struct {
	ID      string
	Section string
	Text    string
}

// MatchedGlobalRule pairs a parsed global instruction rule with its cosine distance to a candidate vector.
type MatchedGlobalRule struct {
	GlobalRule
	Distance float64
}

type embeddedGlobalRule struct {
	GlobalRule
	vec []float32
}

// GlobalRuleCache caches embedded global instruction bullets keyed by content_hash
// and serializes cold-start or revision-change embedding refreshes to prevent thundering herds.
type GlobalRuleCache struct {
	mu     sync.RWMutex
	loadMu sync.Mutex
	loaded bool
	hash   string
	rules  []embeddedGlobalRule
}

// NewGlobalRuleCache returns an empty GlobalRuleCache safe to share across Server and enrichment Workers.
func NewGlobalRuleCache() *GlobalRuleCache {
	return &GlobalRuleCache{}
}

// Reset drops cached global rule embeddings so the next Match re-embeds with the active embedding model.
func (c *GlobalRuleCache) Reset() {
	if c == nil {
		return
	}
	c.mu.Lock()
	c.loaded = false
	c.hash = ""
	c.rules = nil
	c.mu.Unlock()
}

// Match embeds global instructions on cache miss and returns up to limit rules within maxDistance ordered by distance.
func (c *GlobalRuleCache) Match(
	ctx context.Context,
	st *Store,
	embedFn func(context.Context, []string) ([][]float32, error),
	vec []float32,
	maxDistance float64,
	limit int,
) ([]MatchedGlobalRule, error) {
	if c == nil || st == nil || embedFn == nil || len(vec) == 0 {
		return nil, nil
	}
	gi, err := st.GetGlobalInstructions(ctx, 0)
	if errors.Is(err, ErrNotFound) || strings.TrimSpace(gi.ContentMD) == "" {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	embedded, err := c.load(ctx, &gi, embedFn)
	if err != nil || len(embedded) == 0 {
		return nil, err
	}

	var matches []MatchedGlobalRule
	for _, r := range embedded {
		dist := CosineDistance(vec, r.vec)
		if dist <= maxDistance {
			matches = append(matches, MatchedGlobalRule{
				GlobalRule: r.GlobalRule,
				Distance:   dist,
			})
		}
	}
	slices.SortFunc(matches, func(a, b MatchedGlobalRule) int {
		return cmp.Or(cmp.Compare(a.Distance, b.Distance), strings.Compare(a.ID, b.ID))
	})
	if limit > 0 && len(matches) > limit {
		matches = matches[:limit]
	}
	return matches, nil
}

func (c *GlobalRuleCache) load(ctx context.Context, gi *GlobalInstructions, embedFn func(context.Context, []string) ([][]float32, error)) ([]embeddedGlobalRule, error) {
	c.mu.RLock()
	if c.loaded && c.hash == gi.ContentHash {
		cached := c.rules
		c.mu.RUnlock()
		return cached, nil
	}
	c.mu.RUnlock()

	c.loadMu.Lock()
	defer c.loadMu.Unlock()

	c.mu.RLock()
	if c.loaded && c.hash == gi.ContentHash {
		cached := c.rules
		c.mu.RUnlock()
		return cached, nil
	}
	c.mu.RUnlock()

	rules := ParseGlobalInstructionRules(gi.ContentMD)
	if len(rules) == 0 {
		c.mu.Lock()
		c.loaded = true
		c.hash = gi.ContentHash
		c.rules = nil
		c.mu.Unlock()
		return nil, nil
	}

	texts := make([]string, len(rules))
	for i, r := range rules {
		if r.Section != "" {
			texts[i] = r.Section + ": " + r.Text
		} else {
			texts[i] = r.Text
		}
	}
	vecs, err := embedFn(ctx, texts)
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

	c.mu.Lock()
	c.loaded = true
	c.hash = gi.ContentHash
	c.rules = embedded
	c.mu.Unlock()
	return embedded, nil
}

// LearningFilter narrows learning list queries.
type LearningFilter struct {
	Category                string
	Status                  LearningStatus
	Project                 string
	Languages               []string
	Query                   string
	GeneralOnly             bool
	IncludeGeneral          bool
	IncludeLanguageAgnostic bool
	LanguageAgnosticOnly    bool
	Limit                   int
}

const maxLearningLanguageLen = 32

var learningLanguageAliases = map[string]string{
	"golang":     "go",
	"rs":         "rust",
	"c++":        "cpp",
	"cxx":        "cpp",
	"cc":         "cpp",
	"c#":         "csharp",
	"cs":         "csharp",
	"ts":         "typescript",
	"tsx":        "typescript",
	"js":         "javascript",
	"jsx":        "javascript",
	"mjs":        "javascript",
	"cjs":        "javascript",
	"py":         "python",
	"tf":         "terraform",
	"hcl":        "terraform",
	"sh":         "shell",
	"bash":       "shell",
	"zsh":        "shell",
	"fish":       "shell",
	"dockerfile": "docker",
	"k8s":        "kubernetes",
	"yml":        "yaml",
	"rb":         "ruby",
	"kt":         "kotlin",
	"md":         "markdown",
}

// NormalizeLearningLanguage validates and canonicalizes a single language token.
func NormalizeLearningLanguage(raw string) (string, error) {
	lang := strings.ToLower(strings.TrimSpace(raw))
	if lang == "" {
		return "", fmt.Errorf("%w: language cannot be empty", ErrInvalidInput)
	}
	if canonical, ok := learningLanguageAliases[lang]; ok {
		lang = canonical
	}
	if lang == "none" || lang == "all" {
		return "", fmt.Errorf("%w: reserved language keyword %q", ErrInvalidInput, raw)
	}
	if len(lang) > maxLearningLanguageLen {
		return "", fmt.Errorf("%w: language %q exceeds %d characters", ErrInvalidInput, raw, maxLearningLanguageLen)
	}
	for i, r := range lang {
		isAlnum := (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9')
		if i == 0 && !isAlnum {
			return "", fmt.Errorf("%w: invalid language %q", ErrInvalidInput, raw)
		}
		if !isAlnum && r != '-' && r != '_' {
			return "", fmt.Errorf("%w: invalid language %q", ErrInvalidInput, raw)
		}
	}
	return lang, nil
}

// NormalizeLearningLanguages validates, canonicalizes, deduplicates, and sorts a list of language tokens.
// Blank entries are ignored. It always returns a non-nil slice.
func NormalizeLearningLanguages(raw []string) ([]string, error) {
	if len(raw) == 0 {
		return []string{}, nil
	}
	return normalizeLearningLanguageSeq(slices.Values(raw))
}

// ParseLearningLanguages parses a comma-separated list of language tokens.
func ParseLearningLanguages(raw string) ([]string, error) {
	if strings.TrimSpace(raw) == "" {
		return []string{}, nil
	}
	return normalizeLearningLanguageSeq(strings.SplitSeq(raw, ","))
}

func normalizeLearningLanguageSeq(seq iter.Seq[string]) ([]string, error) {
	seen := make(map[string]struct{})
	for item := range seq {
		if strings.TrimSpace(item) == "" {
			continue
		}
		lang, err := NormalizeLearningLanguage(item)
		if err != nil {
			return nil, err
		}
		seen[lang] = struct{}{}
	}
	if len(seen) == 0 {
		return []string{}, nil
	}
	return slices.Sorted(maps.Keys(seen)), nil
}

// NormalizeLearningProject validates an optional learning project scope.
// Empty input or "general" normalizes to "" (applies to all projects).
func NormalizeLearningProject(raw string) (string, error) {
	p := strings.TrimSpace(raw)
	if p == "" || strings.EqualFold(p, "general") {
		return "", nil
	}
	return ValidateProjectName(p)
}

// ValidateGlobalInstructionsInput verifies that global instructions content is non-empty.
func ValidateGlobalInstructionsInput(in SaveGlobalInstructionsInput) error {
	if strings.TrimSpace(in.ContentMD) == "" {
		return fmt.Errorf("%w: content_md is required", ErrInvalidInput)
	}
	return nil
}

var validLearningCategories = []string{"style", "discussion", "workflow", "engineering", "communication"}

// NormalizeLearningCategory validates and canonicalizes a learning category.
func NormalizeLearningCategory(raw string) (string, error) {
	cat := strings.ToLower(strings.TrimSpace(raw))
	if !slices.Contains(validLearningCategories, cat) {
		return "", fmt.Errorf("%w: invalid learning category %q (want one of: %s)", ErrInvalidInput, raw, strings.Join(validLearningCategories, ", "))
	}
	return cat, nil
}

// TrimSpace returns the learning status with leading and trailing whitespace removed.
func (s LearningStatus) TrimSpace() LearningStatus {
	return LearningStatus(strings.TrimSpace(string(s)))
}

// ValidateLearningStatus verifies an optional learning status filter or value.
func ValidateLearningStatus(status LearningStatus) error {
	switch status {
	case "", LearningStatusCandidate, LearningStatusActive, LearningStatusPromoted, LearningStatusArchived, LearningStatusRejected:
		return nil
	default:
		return fmt.Errorf("%w: invalid learning status %q", ErrInvalidInput, status)
	}
}

// SanitizeLearningID normalizes raw text into a lowercase hyphenated learning slug up to 64 bytes.
func SanitizeLearningID(raw string) string {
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

// SlugifyLearningID converts a learning title into a lowercase ASCII hyphenated slug up to 72 bytes.
// It returns an empty string when title contains no ASCII alphanumeric characters.
func SlugifyLearningID(title string) string {
	var b strings.Builder
	prevDash := true
	for _, r := range strings.ToLower(strings.TrimSpace(title)) {
		switch {
		case (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9'):
			b.WriteRune(r)
			prevDash = false
		case unicode.IsSpace(r), r == '-', r == '_', r == '/', r == '.':
			if !prevDash && b.Len() < 72 {
				b.WriteByte('-')
				prevDash = true
			}
		}
		if b.Len() >= 72 {
			break
		}
	}
	return strings.TrimRight(b.String(), "-")
}

// ValidateLearningInput verifies required learning fields, ID format, project scope, category, and status.
func ValidateLearningInput(in SaveLearningInput) error {
	id := strings.TrimSpace(in.ID)
	if id == "" {
		return fmt.Errorf("%w: id is required", ErrInvalidInput)
	}
	if strings.IndexFunc(id, unicode.IsSpace) >= 0 || strings.ContainsAny(id, `/\#`) {
		return fmt.Errorf("%w: invalid learning id %q: cannot contain whitespace, /, \\, or #", ErrInvalidInput, id)
	}
	if _, err := NormalizeLearningProject(in.Project); err != nil {
		return err
	}
	if _, err := NormalizeLearningLanguages(in.Languages); err != nil {
		return err
	}
	if strings.TrimSpace(in.Category) == "" || strings.TrimSpace(in.Title) == "" || strings.TrimSpace(in.Content) == "" {
		return fmt.Errorf("%w: category, title, and content are required", ErrInvalidInput)
	}
	if _, err := NormalizeLearningCategory(in.Category); err != nil {
		return err
	}
	status := cmp.Or(in.Status.TrimSpace(), LearningStatusActive)
	return ValidateLearningStatus(status)
}

// MaxRecommendedLearningRunes is the soft rune limit above which save_learning warns callers
// to move detailed procedures into a guide document instead of inflating session startup context.
const MaxRecommendedLearningRunes = 600

// MaxMergeLearnings bounds the number of learnings consolidated in one merge operation.
const MaxMergeLearnings = 6

// ConsolidateLearningsInput describes an atomic multi-learning merge into one surviving learning.
type ConsolidateLearningsInput struct {
	SourceIDs []string
	Target    SaveLearningInput
}

// ConsolidateLearningsResult reports the surviving learning and deleted superseded source IDs.
type ConsolidateLearningsResult struct {
	Learning   Learning `json:"learning"`
	DeletedIDs []string `json:"deleted_ids"`
}

// LearningDedupMaxDistance is the calibrated cosine-distance threshold used to reject
// duplicate or near-duplicate learnings during write-time checks and background extraction.
const LearningDedupMaxDistance = 0.14

// LearningSameSessionMaxDistance bounds semantic distance for same-session or shared-evidence deduplication.
const LearningSameSessionMaxDistance = 0.24

// LearningOverlapMaxDistance bounds soft overlap warnings returned on write and candidate curation hints.
const LearningOverlapMaxDistance = 0.32

const (
	learningsWriteLockKey   = "krakozhia_learnings_write"
	minEvidenceOverlapRunes = 24
)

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
		if isGlobalRuleFenceLine(trimmed, &fenceChar, &fenceLen) {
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

func isGlobalRuleFenceLine(trimmed string, fenceChar *byte, fenceLen *int) bool {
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

// LearningEmbedText formats a learning title and body for semantic embedding.
func LearningEmbedText(title, content string) string {
	return strings.TrimSpace(title) + "\n" + strings.TrimSpace(content)
}

// LearningConflictError reports that a learning write conflicted with an existing row
// (either a protected non-candidate status on the same ID, or an exact/semantic duplicate on another ID).
type LearningConflictError struct {
	Reason   string
	Existing Learning
	Distance *float64
}

func (e *LearningConflictError) Error() string {
	scope := cmp.Or(e.Existing.Project, "general")
	switch e.Reason {
	case "protected_status":
		switch e.Existing.Status {
		case LearningStatusRejected:
			return fmt.Sprintf("learning %q was already rejected; do not recreate dismissed learnings", e.Existing.ID)
		case LearningStatusArchived:
			return fmt.Sprintf("learning %q is archived; do not recreate archived learnings", e.Existing.ID)
		default:
			return fmt.Sprintf("learning %q already exists with status %q (project=%s); MCP save_learning can only propose new or update pending candidate learnings", e.Existing.ID, e.Existing.Status, scope)
		}
	default:
		distSuffix := ""
		if e.Distance != nil {
			distSuffix = fmt.Sprintf(", cosine_distance=%.3f", *e.Distance)
		}
		switch e.Existing.Status {
		case LearningStatusRejected:
			return fmt.Sprintf("learning matches existing rejected learning %q (project=%s, title=%q%s); do not recreate dismissed learnings", e.Existing.ID, scope, e.Existing.Title, distSuffix)
		case LearningStatusArchived:
			return fmt.Sprintf("learning matches existing archived learning %q (project=%s, title=%q%s); do not recreate archived learnings", e.Existing.ID, scope, e.Existing.Title, distSuffix)
		default:
			return fmt.Sprintf("learning duplicates existing %s learning %q (project=%s, title=%q%s); do not duplicate learnings across projects (use project=\"general\" for cross-repo rules)", e.Existing.Status, e.Existing.ID, scope, e.Existing.Title, distSuffix)
		}
	}
}

// Unwrap allows errors.Is(err, ErrConflict) matching for HTTP 409 mapping.
func (e *LearningConflictError) Unwrap() error { return ErrConflict }

// LearningLengthWarning returns an advisory warning when trimmed learning content exceeds
// MaxRecommendedLearningRunes, or an empty string when within budget.
func LearningLengthWarning(content string) string {
	n := utf8.RuneCountInString(strings.TrimSpace(content))
	if n <= MaxRecommendedLearningRunes {
		return ""
	}
	return fmt.Sprintf("learning content is %d chars (recommended max %d); move detailed procedures into a guide document via save_document and keep the learning as a concise trigger", n, MaxRecommendedLearningRunes)
}

// SaveGlobalInstructions stores a new revision when content changed, or reports unchanged.
func (s *Store) SaveGlobalInstructions(ctx context.Context, in SaveGlobalInstructionsInput) (SaveGlobalInstructionsResult, error) {
	if err := ValidateGlobalInstructionsInput(in); err != nil {
		return SaveGlobalInstructionsResult{}, err
	}
	if err := checkSecrets(in.ContentMD); err != nil {
		return SaveGlobalInstructionsResult{}, err
	}
	hash := hashContent(in.ContentMD)
	agent := strings.TrimSpace(in.SourceAgent)

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return SaveGlobalInstructionsResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	// Serialize concurrent revision writes, including the initial insert into an empty table.
	if _, err := tx.Exec(ctx, `SELECT pg_advisory_xact_lock(hashtext('krakozhia_global_instructions'))`); err != nil {
		return SaveGlobalInstructionsResult{}, err
	}

	var latestRev int
	var latestHash string
	err = tx.QueryRow(ctx, `
		SELECT revision, content_hash
		FROM global_instructions
		ORDER BY revision DESC
		LIMIT 1`).Scan(&latestRev, &latestHash)
	if err != nil && !errors.Is(err, pgx.ErrNoRows) {
		return SaveGlobalInstructionsResult{}, err
	}
	if err == nil && latestHash == hash {
		return SaveGlobalInstructionsResult{
			Revision:    latestRev,
			ContentHash: hash,
			Unchanged:   true,
		}, nil
	}

	nextRev := latestRev + 1
	if _, err := tx.Exec(ctx, `
		INSERT INTO global_instructions (revision, content_md, content_hash, source_agent)
		VALUES ($1, $2, $3, $4)`, nextRev, in.ContentMD, hash, agent); err != nil {
		return SaveGlobalInstructionsResult{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return SaveGlobalInstructionsResult{}, err
	}
	return SaveGlobalInstructionsResult{
		Revision:    nextRev,
		ContentHash: hash,
		Unchanged:   false,
	}, nil
}

// GetGlobalInstructions fetches a specific revision, or the latest revision when revision <= 0.
func (s *Store) GetGlobalInstructions(ctx context.Context, revision int) (GlobalInstructions, error) {
	var row pgx.Row
	if revision > 0 {
		row = s.pool.QueryRow(ctx, `
			SELECT revision, content_md, content_hash, source_agent, created_at
			FROM global_instructions
			WHERE revision = $1`, revision)
	} else {
		row = s.pool.QueryRow(ctx, `
			SELECT revision, content_md, content_hash, source_agent, created_at
			FROM global_instructions
			ORDER BY revision DESC
			LIMIT 1`)
	}
	var gi GlobalInstructions
	err := row.Scan(&gi.Revision, &gi.ContentMD, &gi.ContentHash, &gi.SourceAgent, &gi.CreatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return GlobalInstructions{}, ErrNotFound
	}
	return gi, err
}

// SaveLearning validates, secret-scans, and upserts one learning entry.
func (s *Store) SaveLearning(ctx context.Context, in SaveLearningInput) (Learning, error) {
	if err := ValidateLearningInput(in); err != nil {
		return Learning{}, err
	}
	id := strings.TrimSpace(in.ID)
	project, err := NormalizeLearningProject(in.Project)
	if err != nil {
		return Learning{}, err
	}
	languages, err := NormalizeLearningLanguages(in.Languages)
	if err != nil {
		return Learning{}, err
	}
	category := strings.ToLower(strings.TrimSpace(in.Category))
	title := strings.TrimSpace(in.Title)
	status := cmp.Or(in.Status.TrimSpace(), LearningStatusActive)
	agent := strings.TrimSpace(in.SourceAgent)

	if err := checkSecrets(id + "\n" + title + "\n" + in.Content + "\n" + in.Evidence); err != nil {
		return Learning{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Learning{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if in.Deduplicate || in.CreateOnly {
		if err := lockLearningsWriteTx(ctx, tx); err != nil {
			return Learning{}, err
		}
		if in.CreateOnly {
			if _, err := getLearningTx(ctx, tx, id); err == nil {
				return Learning{}, fmt.Errorf("%w: learning %q already exists", ErrConflict, id)
			} else if !errors.Is(err, ErrNotFound) {
				return Learning{}, err
			}
		}
		if in.Deduplicate {
			if err := rejectDuplicateLearningTx(ctx, tx, id, title, in.Content, in.Evidence, in.Embedding); err != nil {
				return Learning{}, err
			}
		}
	}

	if project != "" {
		project, err = resolveProjectForWriteTx(ctx, tx, project)
		if err != nil {
			return Learning{}, err
		}
	}

	var l Learning
	err = tx.QueryRow(ctx, `
		INSERT INTO learnings (id, project, languages, category, title, content, evidence, status, source_agent, embedding)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
		ON CONFLICT (id) DO UPDATE SET
			project = EXCLUDED.project,
			languages = EXCLUDED.languages,
			category = EXCLUDED.category,
			title = EXCLUDED.title,
			content = EXCLUDED.content,
			evidence = EXCLUDED.evidence,
			status = EXCLUDED.status,
			source_agent = EXCLUDED.source_agent,
			embedding = CASE
				WHEN EXCLUDED.embedding IS NOT NULL THEN EXCLUDED.embedding
				WHEN learnings.title = EXCLUDED.title AND learnings.content = EXCLUDED.content THEN learnings.embedding
				ELSE NULL
			END,
			updated_at = NOW()
		RETURNING id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, project, languages, category, title, in.Content, in.Evidence, status, agent, optionalVector(in.Embedding)).Scan(
		&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if err != nil {
		return Learning{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Learning{}, err
	}
	return normalizeScannedLearning(l), nil
}

// GetLearning fetches one learning entry by ID.
func (s *Store) GetLearning(ctx context.Context, id string) (Learning, error) {
	var l Learning
	err := s.pool.QueryRow(ctx, `
		SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE id = $1`, strings.TrimSpace(id)).Scan(
		&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	return normalizeScannedLearning(l), err
}

// SaveCandidateLearning inserts a new candidate learning or updates an existing candidate without overwriting curated, rejected, or manually assigned rows.
// Under the learnings write lock, exact or semantic duplicates of an existing candidate merge evidence into that candidate,
// while duplicates of curated/rejected rows return saved=false without error.
func (s *Store) SaveCandidateLearning(ctx context.Context, in SaveLearningInput) (Learning, bool, error) {
	cand, err := prepareCandidateLearningInput(&in)
	if err != nil {
		return Learning{}, false, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Learning{}, false, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if err := lockLearningsWriteTx(ctx, tx); err != nil {
		return Learning{}, false, err
	}
	existing, err := getLearningTx(ctx, tx, cand.id)
	if err != nil && !errors.Is(err, ErrNotFound) {
		return Learning{}, false, err
	}
	if err == nil && existing.Status != LearningStatusCandidate {
		return Learning{}, false, nil
	}
	if dupErr := rejectDuplicateLearningTx(ctx, tx, cand.id, cand.title, cand.content, cand.evidence, cand.embedding); dupErr != nil {
		ce, ok := errors.AsType[*LearningConflictError](dupErr)
		if !ok {
			return Learning{}, false, dupErr
		}
		if ce.Existing.Status != LearningStatusCandidate {
			return Learning{}, false, nil
		}
		merged, ok, mergeErr := mergeCandidateLearningTx(ctx, tx, ce.Existing.ID, cand.evidence, cand.sourceAgent)
		if mergeErr != nil || !ok {
			return Learning{}, false, mergeErr
		}
		if err := tx.Commit(ctx); err != nil {
			return Learning{}, false, err
		}
		return merged, true, nil
	}
	if cand.project != "" {
		cand.project, err = resolveProjectForWriteTx(ctx, tx, cand.project)
		if err != nil {
			return Learning{}, false, err
		}
	}

	l, saved, err := upsertCandidateLearningTx(ctx, tx, &cand)
	if err != nil || !saved {
		return Learning{}, false, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Learning{}, false, err
	}
	return l, true, nil
}

// ProposeLearning stores a new or updates a pending candidate learning while blocking overwrites of
// curated/rejected rows and rejecting exact or semantic duplicates across all projects and statuses.
func (s *Store) ProposeLearning(ctx context.Context, in *SaveLearningInput) (Learning, error) {
	if in == nil {
		return Learning{}, fmt.Errorf("%w: input is required", ErrInvalidInput)
	}
	cand, err := prepareCandidateLearningInput(in)
	if err != nil {
		return Learning{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Learning{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if err := lockLearningsWriteTx(ctx, tx); err != nil {
		return Learning{}, err
	}
	existing, err := getLearningTx(ctx, tx, cand.id)
	if err != nil && !errors.Is(err, ErrNotFound) {
		return Learning{}, err
	}
	if err == nil && existing.Status != LearningStatusCandidate {
		return Learning{}, &LearningConflictError{
			Reason:   "protected_status",
			Existing: existing,
		}
	}

	if err := rejectDuplicateLearningTx(ctx, tx, cand.id, cand.title, cand.content, cand.evidence, cand.embedding); err != nil {
		return Learning{}, err
	}

	if cand.project != "" {
		cand.project, err = resolveProjectForWriteTx(ctx, tx, cand.project)
		if err != nil {
			return Learning{}, err
		}
	}

	l, saved, err := upsertCandidateLearningTx(ctx, tx, &cand)
	if err != nil {
		return Learning{}, err
	}
	if !saved {
		return Learning{}, fmt.Errorf("%w: learning %q cannot be updated as candidate", ErrConflict, cand.id)
	}
	if err := tx.Commit(ctx); err != nil {
		return Learning{}, err
	}
	return l, nil
}

type preparedCandidateLearning struct {
	id          string
	project     string
	languages   []string
	category    string
	title       string
	content     string
	evidence    string
	sourceAgent string
	embedding   []float32
}

func prepareCandidateLearningInput(in *SaveLearningInput) (preparedCandidateLearning, error) {
	copyIn := *in
	copyIn.Status = LearningStatusCandidate
	if err := ValidateLearningInput(copyIn); err != nil {
		return preparedCandidateLearning{}, err
	}
	project, err := NormalizeLearningProject(copyIn.Project)
	if err != nil {
		return preparedCandidateLearning{}, err
	}
	languages, err := NormalizeLearningLanguages(copyIn.Languages)
	if err != nil {
		return preparedCandidateLearning{}, err
	}
	cand := preparedCandidateLearning{
		id:          strings.TrimSpace(copyIn.ID),
		project:     project,
		languages:   languages,
		category:    strings.ToLower(strings.TrimSpace(copyIn.Category)),
		title:       strings.TrimSpace(copyIn.Title),
		content:     strings.TrimSpace(copyIn.Content),
		evidence:    strings.TrimSpace(copyIn.Evidence),
		sourceAgent: strings.TrimSpace(copyIn.SourceAgent),
		embedding:   copyIn.Embedding,
	}
	if err := checkSecrets(cand.id + "\n" + cand.title + "\n" + cand.content + "\n" + cand.evidence); err != nil {
		return preparedCandidateLearning{}, err
	}
	return cand, nil
}

func lockLearningsWriteTx(ctx context.Context, tx pgx.Tx) error {
	_, err := tx.Exec(ctx, `SELECT pg_advisory_xact_lock(hashtext($1))`, learningsWriteLockKey)
	return err
}

func getLearningTx(ctx context.Context, tx pgx.Tx, id string) (Learning, error) {
	var l Learning
	err := tx.QueryRow(ctx, `
		SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE id = $1`, id).Scan(
		&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	return normalizeScannedLearning(l), err
}

// NormalizeLearningMatchText lowercases s and collapses all whitespace runs to single ASCII spaces.
func NormalizeLearningMatchText(s string) string {
	var b strings.Builder
	for word := range strings.FieldsSeq(strings.ToLower(s)) {
		if b.Len() > 0 {
			b.WriteByte(' ')
		}
		b.WriteString(word)
	}
	return b.String()
}

// stripEvidencePrefix removes a worker evidence metadata header ("[YYYY-MM-DD project chat_id] ")
// so quote overlap compares actual user quotes and ignores session prefixes.
func stripEvidencePrefix(line string) string {
	trimmed := strings.TrimSpace(line)
	if !strings.HasPrefix(trimmed, "[") {
		return trimmed
	}
	end := strings.IndexByte(trimmed, ']')
	if end < 0 {
		// Drop truncated prefix-only lines (for example "[2026-12-13 proj agent:").
		if len(trimmed) >= 11 && trimmed[5] == '-' && trimmed[8] == '-' {
			return ""
		}
		return trimmed
	}
	header := trimmed[1:end]
	if len(header) >= 10 && header[4] == '-' && header[7] == '-' {
		return strings.TrimSpace(trimmed[end+1:])
	}
	return trimmed
}

func evidenceQuoteLines(raw string) []string {
	var out []string
	for line := range strings.SplitSeq(raw, "\n") {
		quote := NormalizeLearningMatchText(stripEvidencePrefix(line))
		if utf8.RuneCountInString(quote) >= minEvidenceOverlapRunes {
			out = append(out, quote)
		}
	}
	return out
}

func evidenceOverlaps(incoming, existing string) bool {
	inQuotes := evidenceQuoteLines(incoming)
	exQuotes := evidenceQuoteLines(existing)
	if len(inQuotes) == 0 || len(exQuotes) == 0 {
		return false
	}
	for _, inQ := range inQuotes {
		for _, exQ := range exQuotes {
			if strings.Contains(exQ, inQ) || strings.Contains(inQ, exQ) {
				return true
			}
		}
	}
	return false
}

func rejectDuplicateLearningTx(ctx context.Context, tx pgx.Tx, excludeID, title, content, evidence string, vec []float32) error {
	var exact Learning
	err := tx.QueryRow(ctx, `
		SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE id <> $1
		  AND (
			btrim(regexp_replace(lower(title), '[[:space:]]+', ' ', 'g')) = $2
			OR btrim(regexp_replace(lower(content), '[[:space:]]+', ' ', 'g')) = $3
		  )
		ORDER BY
			CASE status
				WHEN 'active' THEN 0
				WHEN 'promoted' THEN 1
				WHEN 'rejected' THEN 2
				WHEN 'archived' THEN 3
				ELSE 4
			END,
			updated_at DESC,
			id ASC
		LIMIT 1`, excludeID, NormalizeLearningMatchText(title), NormalizeLearningMatchText(content)).Scan(
		&exact.ID, &exact.Project, &exact.Languages, &exact.Category, &exact.Title, &exact.Content, &exact.Evidence, &exact.Status, &exact.SourceAgent, &exact.CreatedAt, &exact.UpdatedAt)
	if err == nil {
		return &LearningConflictError{
			Reason:   "duplicate",
			Existing: normalizeScannedLearning(exact),
		}
	}
	if !errors.Is(err, pgx.ErrNoRows) {
		return err
	}

	if len(vec) == 0 {
		return nil
	}

	rows, err := tx.Query(ctx, `
		WITH nearest AS MATERIALIZED (
			SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at,
			       (embedding <=> $1) AS distance
			FROM learnings
			WHERE id <> $2
			  AND embedding IS NOT NULL
			ORDER BY (embedding <=> $1) ASC
			LIMIT 5
		)
		SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at, distance
		FROM nearest
		WHERE distance <= $3::double precision
		ORDER BY distance + 0 ASC, id ASC`, pgvector.NewVector(vec), excludeID, LearningSameSessionMaxDistance)
	if err != nil {
		return err
	}
	defer rows.Close()

	// Rows are ordered by ascending distance, so any <= 0.14 match is visited before any (0.14, 0.24] evidence match.
	for rows.Next() {
		var sl SimilarLearning
		if err := rows.Scan(
			&sl.ID, &sl.Project, &sl.Languages, &sl.Category, &sl.Title, &sl.Content, &sl.Evidence, &sl.Status, &sl.SourceAgent, &sl.CreatedAt, &sl.UpdatedAt, &sl.Distance); err != nil {
			return err
		}
		sl.Learning = normalizeScannedLearning(sl.Learning)
		if sl.Distance <= LearningDedupMaxDistance || evidenceOverlaps(evidence, sl.Evidence) {
			return &LearningConflictError{
				Reason:   "duplicate",
				Existing: sl.Learning,
				Distance: new(sl.Distance),
			}
		}
	}
	return rows.Err()
}

func upsertCandidateLearningTx(ctx context.Context, tx pgx.Tx, cand *preparedCandidateLearning) (Learning, bool, error) {
	var l Learning
	err := tx.QueryRow(ctx, `
		INSERT INTO learnings (id, project, languages, category, title, content, evidence, status, source_agent, embedding)
		VALUES ($1, $2, $3, $4, $5, $6, $7, 'candidate', $8, $9)
		ON CONFLICT (id) DO UPDATE SET
			languages = CASE
				WHEN cardinality(learnings.languages) > 0 THEN learnings.languages
				ELSE EXCLUDED.languages
			END,
			category = EXCLUDED.category,
			title = EXCLUDED.title,
			content = EXCLUDED.content,
			evidence = CASE
				WHEN EXCLUDED.evidence = '' THEN learnings.evidence
				WHEN learnings.evidence = '' THEN EXCLUDED.evidence
				WHEN position(EXCLUDED.evidence in learnings.evidence) > 0 THEN learnings.evidence
				ELSE left(learnings.evidence || E'\n' || EXCLUDED.evidence, 2000)
			END,
			source_agent = EXCLUDED.source_agent,
			embedding = CASE
				WHEN EXCLUDED.embedding IS NOT NULL THEN EXCLUDED.embedding
				WHEN learnings.title = EXCLUDED.title AND learnings.content = EXCLUDED.content THEN learnings.embedding
				ELSE NULL
			END,
			updated_at = NOW()
		WHERE learnings.status = 'candidate'
		RETURNING id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		cand.id, cand.project, cand.languages, cand.category, cand.title, cand.content, cand.evidence, cand.sourceAgent, optionalVector(cand.embedding)).Scan(
		&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, false, nil
	}
	if err != nil {
		return Learning{}, false, err
	}
	return normalizeScannedLearning(l), true, nil
}

// MergeCandidateLearning appends deduplicated evidence to an existing candidate row without altering curated or rejected entries.
// It returns merged=false when no candidate with targetID exists.
func (s *Store) MergeCandidateLearning(ctx context.Context, targetID, evidence, sourceAgent string) (Learning, bool, error) {
	return mergeCandidateLearningTx(ctx, s.pool, targetID, evidence, sourceAgent)
}

func mergeCandidateLearningTx(ctx context.Context, q queryRower, targetID, evidence, sourceAgent string) (Learning, bool, error) {
	id := strings.TrimSpace(targetID)
	if id == "" {
		return Learning{}, false, nil
	}
	evidence = strings.TrimSpace(evidence)
	agent := strings.TrimSpace(sourceAgent)
	if evidence != "" {
		if err := checkSecrets(evidence); err != nil {
			return Learning{}, false, err
		}
	}

	var l Learning
	err := q.QueryRow(ctx, `
		UPDATE learnings
		SET evidence = CASE
				WHEN $2 = '' THEN learnings.evidence
				WHEN learnings.evidence = '' THEN $2
				WHEN position($2 in learnings.evidence) > 0 THEN learnings.evidence
				ELSE left(learnings.evidence || E'\n' || $2, 2000)
			END,
		    source_agent = CASE WHEN $3 <> '' THEN $3 ELSE learnings.source_agent END,
		    updated_at = NOW()
		WHERE id = $1 AND status = 'candidate'
		RETURNING id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, evidence, agent).Scan(
		&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, false, nil
	}
	if err != nil {
		return Learning{}, false, err
	}
	return normalizeScannedLearning(l), true, nil
}

// UpdateLearningEmbedding stores the 1024-dim vector embedding for one learning entry.
func (s *Store) UpdateLearningEmbedding(ctx context.Context, id string, vec []float32) error {
	if len(vec) == 0 {
		return nil
	}
	_, err := s.pool.Exec(ctx, `
		UPDATE learnings
		SET embedding = $2
		WHERE id = $1`, strings.TrimSpace(id), pgvector.NewVector(vec))
	return err
}

// ListUnembeddedLearnings returns learnings that do not yet have a stored embedding vector.
func (s *Store) ListUnembeddedLearnings(ctx context.Context, limit int) ([]Learning, error) {
	if limit <= 0 {
		limit = 200
	}
	rows, err := s.pool.Query(ctx, `
		SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE embedding IS NULL
		ORDER BY updated_at DESC, id ASC
		LIMIT $1`, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Learning
	for rows.Next() {
		var l Learning
		if err := rows.Scan(
			&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, normalizeScannedLearning(l))
	}
	return out, rows.Err()
}

// FindSimilarLearnings returns nearest embedded learnings across all statuses ordered by cosine distance.
func (s *Store) FindSimilarLearnings(ctx context.Context, vec []float32, maxDistance float64, limit int) ([]SimilarLearning, error) {
	if len(vec) == 0 {
		return nil, nil
	}
	if limit <= 0 {
		limit = 5
	}
	rows, err := s.pool.Query(ctx, `
		WITH nearest AS MATERIALIZED (
			SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at,
			       (embedding <=> $1) AS distance
			FROM learnings
			WHERE embedding IS NOT NULL
			ORDER BY (embedding <=> $1) ASC
			LIMIT $3
		)
		SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at, distance
		FROM nearest
		WHERE ($2::double precision <= 0 OR distance <= $2::double precision)
		ORDER BY distance + 0 ASC, id ASC`, pgvector.NewVector(vec), maxDistance, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []SimilarLearning
	for rows.Next() {
		var sl SimilarLearning
		if err := rows.Scan(
			&sl.ID, &sl.Project, &sl.Languages, &sl.Category, &sl.Title, &sl.Content, &sl.Evidence, &sl.Status, &sl.SourceAgent, &sl.CreatedAt, &sl.UpdatedAt,
			&sl.Distance); err != nil {
			return nil, err
		}
		sl.Learning = normalizeScannedLearning(sl.Learning)
		out = append(out, sl)
	}
	return out, rows.Err()
}

// FindSimilarLearningsBatch returns up to perIDLimit nearest embedded learnings (within maxDistance)
// for each learning ID in ids, excluding self matches. When targetStatuses is non-empty, only
// neighbors with one of those statuses are considered before applying perIDLimit.
func (s *Store) FindSimilarLearningsBatch(ctx context.Context, ids []string, maxDistance float64, perIDLimit int, targetStatuses ...LearningStatus) (map[string][]SimilarLearningRef, error) {
	out := make(map[string][]SimilarLearningRef)
	if len(ids) == 0 {
		return out, nil
	}
	if perIDLimit <= 0 {
		perIDLimit = 2
	}
	unique := make([]string, 0, len(ids))
	seen := make(map[string]struct{}, len(ids))
	for _, raw := range ids {
		id := strings.TrimSpace(raw)
		if id == "" {
			continue
		}
		if _, ok := seen[id]; ok {
			continue
		}
		seen[id] = struct{}{}
		unique = append(unique, id)
	}
	if len(unique) == 0 {
		return out, nil
	}
	statuses := make([]LearningStatus, 0, len(targetStatuses))
	for _, raw := range targetStatuses {
		if status := raw.TrimSpace(); status != "" && !slices.Contains(statuses, status) {
			statuses = append(statuses, status)
		}
	}

	rows, err := s.pool.Query(ctx, `
		SELECT src.id, nb.id, nb.project, nb.status, nb.title, nb.distance
		FROM unnest($1::text[]) AS req(id)
		JOIN learnings src ON src.id = req.id AND src.embedding IS NOT NULL
		CROSS JOIN LATERAL (
			SELECT l.id, l.project, l.status, l.title, (l.embedding <=> src.embedding) AS distance
			FROM learnings l
			WHERE l.id <> src.id
			  AND l.embedding IS NOT NULL
			  AND (coalesce(cardinality($4::text[]), 0) = 0 OR l.status = ANY($4::text[]))
			ORDER BY (l.embedding <=> src.embedding) ASC
			LIMIT $3
		) nb
		WHERE ($2::double precision <= 0 OR nb.distance <= $2::double precision)
		ORDER BY src.id ASC, nb.distance + 0 ASC, nb.id ASC`, unique, maxDistance, perIDLimit, statuses)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	for rows.Next() {
		var srcID string
		var ref SimilarLearningRef
		if err := rows.Scan(&srcID, &ref.ID, &ref.Project, &ref.Status, &ref.Title, &ref.Distance); err != nil {
			return nil, err
		}
		out[srcID] = append(out[srcID], ref)
	}
	return out, rows.Err()
}

func lockLearningsByIDsTx(ctx context.Context, tx pgx.Tx, ids []string) (map[string]Learning, error) {
	rows, err := tx.Query(ctx, `
		SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE id = ANY($1::text[])
		ORDER BY id ASC
		FOR UPDATE`, ids)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	locked := make(map[string]Learning, len(ids))
	for rows.Next() {
		var l Learning
		if err := rows.Scan(
			&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt); err != nil {
			return nil, err
		}
		locked[l.ID] = normalizeScannedLearning(l)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	return locked, nil
}

// NormalizeMergeSourceIDs trims and deduplicates learning IDs while preserving input order.
func NormalizeMergeSourceIDs(raw []string) ([]string, error) {
	unique := make([]string, 0, len(raw))
	seen := make(map[string]struct{}, len(raw))
	for _, item := range raw {
		id := strings.TrimSpace(item)
		if id == "" {
			return nil, fmt.Errorf("%w: source_ids cannot contain empty values", ErrInvalidInput)
		}
		if _, ok := seen[id]; ok {
			continue
		}
		seen[id] = struct{}{}
		unique = append(unique, id)
	}
	if len(unique) < 2 {
		return nil, fmt.Errorf("%w: at least 2 distinct learning IDs are required to merge", ErrInvalidInput)
	}
	if len(unique) > MaxMergeLearnings {
		return nil, fmt.Errorf("%w: cannot merge more than %d learnings at once", ErrInvalidInput, MaxMergeLearnings)
	}
	return unique, nil
}

// ConsolidateLearnings atomically replaces 2..MaxMergeLearnings candidate or active learnings with one
// merged learning, folding deduplicated evidence, repointing record_links, and deleting superseded rows.
func (s *Store) ConsolidateLearnings(ctx context.Context, in *ConsolidateLearningsInput) (ConsolidateLearningsResult, error) {
	if in == nil {
		return ConsolidateLearningsResult{}, fmt.Errorf("%w: merge input is required", ErrInvalidInput)
	}
	sourceIDs, err := NormalizeMergeSourceIDs(in.SourceIDs)
	if err != nil {
		return ConsolidateLearningsResult{}, err
	}

	target := in.Target
	target.Status = cmp.Or(target.Status.TrimSpace(), LearningStatusActive)
	if err := ValidateLearningInput(target); err != nil {
		return ConsolidateLearningsResult{}, err
	}
	if target.Status != LearningStatusCandidate && target.Status != LearningStatusActive {
		return ConsolidateLearningsResult{}, fmt.Errorf("%w: merged learning status must be candidate or active", ErrInvalidInput)
	}

	targetID := strings.TrimSpace(target.ID)
	project, err := NormalizeLearningProject(target.Project)
	if err != nil {
		return ConsolidateLearningsResult{}, err
	}
	languages, err := NormalizeLearningLanguages(target.Languages)
	if err != nil {
		return ConsolidateLearningsResult{}, err
	}
	category := strings.ToLower(strings.TrimSpace(target.Category))
	title := strings.TrimSpace(target.Title)
	content := strings.TrimSpace(target.Content)
	extraEvidence := strings.TrimSpace(target.Evidence)
	agent := strings.TrimSpace(target.SourceAgent)

	if err := checkSecrets(targetID + "\n" + title + "\n" + content + "\n" + extraEvidence); err != nil {
		return ConsolidateLearningsResult{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ConsolidateLearningsResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	// Lock order matches SaveLearning, DeleteLearning, and MergeProject:
	// krakozhia_learnings_write -> project_aliases (ROW EXCLUSIVE) -> learnings (ID ASC FOR UPDATE) -> record_links.
	if err := lockLearningsWriteTx(ctx, tx); err != nil {
		return ConsolidateLearningsResult{}, err
	}
	if _, err := tx.Exec(ctx, `LOCK TABLE project_aliases IN ROW EXCLUSIVE MODE`); err != nil {
		return ConsolidateLearningsResult{}, err
	}
	if project != "" {
		project, err = resolveProjectForWriteTx(ctx, tx, project)
		if err != nil {
			return ConsolidateLearningsResult{}, err
		}
	}

	targetInSources := slices.Contains(sourceIDs, targetID)
	lockIDs := slices.Clone(sourceIDs)
	if !targetInSources {
		lockIDs = append(lockIDs, targetID)
	}
	locked, err := lockLearningsByIDsTx(ctx, tx, lockIDs)
	if err != nil {
		return ConsolidateLearningsResult{}, err
	}

	for _, srcID := range sourceIDs {
		src, ok := locked[srcID]
		if !ok {
			return ConsolidateLearningsResult{}, fmt.Errorf("%w: learning %q", ErrNotFound, srcID)
		}
		if src.Status != LearningStatusCandidate && src.Status != LearningStatusActive {
			return ConsolidateLearningsResult{}, fmt.Errorf("%w: learning %q has status %q; only candidate or active learnings can be merged",
				ErrConflict, src.ID, src.Status)
		}
	}
	if !targetInSources {
		if existing, exists := locked[targetID]; exists {
			return ConsolidateLearningsResult{}, fmt.Errorf("%w: target learning %q already exists with status %q and is not part of this merge",
				ErrConflict, existing.ID, existing.Status)
		}
	}

	evidenceParts := make([]string, 0, len(sourceIDs)+1)
	if targetInSources {
		evidenceParts = append(evidenceParts, locked[targetID].Evidence)
	}
	for _, srcID := range sourceIDs {
		if srcID == targetID {
			continue
		}
		evidenceParts = append(evidenceParts, locked[srcID].Evidence)
	}
	if extraEvidence != "" {
		evidenceParts = append(evidenceParts, extraEvidence)
	}
	mergedEvidence := MergeEvidenceLines(evidenceParts, 2000)

	var saved Learning
	err = tx.QueryRow(ctx, `
		INSERT INTO learnings (id, project, languages, category, title, content, evidence, status, source_agent, embedding)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
		ON CONFLICT (id) DO UPDATE SET
			project = EXCLUDED.project,
			languages = EXCLUDED.languages,
			category = EXCLUDED.category,
			title = EXCLUDED.title,
			content = EXCLUDED.content,
			evidence = EXCLUDED.evidence,
			status = EXCLUDED.status,
			source_agent = EXCLUDED.source_agent,
			embedding = CASE
				WHEN EXCLUDED.embedding IS NOT NULL THEN EXCLUDED.embedding
				WHEN learnings.title = EXCLUDED.title AND learnings.content = EXCLUDED.content THEN learnings.embedding
				ELSE NULL
			END,
			updated_at = NOW()
		RETURNING id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		targetID, project, languages, category, title, content, mergedEvidence, target.Status, agent, optionalVector(target.Embedding)).Scan(
		&saved.ID, &saved.Project, &saved.Languages, &saved.Category, &saved.Title, &saved.Content, &saved.Evidence, &saved.Status, &saved.SourceAgent, &saved.CreatedAt, &saved.UpdatedAt)
	if err != nil {
		return ConsolidateLearningsResult{}, err
	}

	deletedIDs := make([]string, 0, len(sourceIDs))
	for _, srcID := range sourceIDs {
		if srcID == targetID {
			continue
		}
		if _, err := tx.Exec(ctx, `DELETE FROM learnings WHERE id = $1`, srcID); err != nil {
			return ConsolidateLearningsResult{}, err
		}
		if err := repointRecordLinksTx(ctx, tx, "learning", srcID, targetID); err != nil {
			return ConsolidateLearningsResult{}, err
		}
		deletedIDs = append(deletedIDs, srcID)
	}

	if err := tx.Commit(ctx); err != nil {
		return ConsolidateLearningsResult{}, err
	}
	return ConsolidateLearningsResult{
		Learning:   normalizeScannedLearning(saved),
		DeletedIDs: deletedIDs,
	}, nil
}

// MergeAndDeleteCandidateLearning folds a duplicate candidate's evidence, languages (when target has none),
// and record_links into targetID, then deletes sourceID. Both records must have status="candidate".
func (s *Store) MergeAndDeleteCandidateLearning(ctx context.Context, sourceID, targetID string) (Learning, error) {
	srcID := strings.TrimSpace(sourceID)
	dstID := strings.TrimSpace(targetID)
	if srcID == "" || dstID == "" {
		return Learning{}, fmt.Errorf("%w: source_id and target_id are required", ErrInvalidInput)
	}
	if srcID == dstID {
		return Learning{}, fmt.Errorf("%w: cannot merge learning %q into itself", ErrInvalidInput, srcID)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Learning{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	// Lock order matches SaveLearning, DeleteLearning, and MergeProject:
	// krakozhia_learnings_write -> project_aliases (ROW EXCLUSIVE) -> learnings (ID ASC FOR UPDATE) -> record_links.
	if err := lockLearningsWriteTx(ctx, tx); err != nil {
		return Learning{}, err
	}
	if _, err := tx.Exec(ctx, `LOCK TABLE project_aliases IN ROW EXCLUSIVE MODE`); err != nil {
		return Learning{}, err
	}

	locked, err := lockLearningsByIDsTx(ctx, tx, []string{srcID, dstID})
	if err != nil {
		return Learning{}, err
	}

	src, hasSrc := locked[srcID]
	dst, hasDst := locked[dstID]
	if !hasSrc || !hasDst {
		return Learning{}, ErrNotFound
	}
	if src.Status != LearningStatusCandidate || dst.Status != LearningStatusCandidate {
		return Learning{}, fmt.Errorf("%w: both %q (%s) and %q (%s) must be candidate learnings to merge",
			ErrConflict, src.ID, src.Status, dst.ID, dst.Status)
	}

	mergedEvidence := MergeEvidenceLines([]string{dst.Evidence, src.Evidence}, 2000)
	mergedLangs := dst.Languages
	if len(mergedLangs) == 0 && len(src.Languages) > 0 {
		mergedLangs = src.Languages
	}

	var updated Learning
	err = tx.QueryRow(ctx, `
		UPDATE learnings
		SET evidence = $2,
		    languages = $3,
		    updated_at = NOW()
		WHERE id = $1 AND status = 'candidate'
		RETURNING id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		dstID, mergedEvidence, mergedLangs).Scan(
		&updated.ID, &updated.Project, &updated.Languages, &updated.Category, &updated.Title, &updated.Content, &updated.Evidence, &updated.Status, &updated.SourceAgent, &updated.CreatedAt, &updated.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, fmt.Errorf("%w: target learning %q is no longer a candidate", ErrConflict, dstID)
	}
	if err != nil {
		return Learning{}, err
	}

	tag, err := tx.Exec(ctx, `DELETE FROM learnings WHERE id = $1 AND status = 'candidate'`, srcID)
	if err != nil {
		return Learning{}, err
	}
	if tag.RowsAffected() == 0 {
		return Learning{}, fmt.Errorf("%w: source learning %q is no longer a candidate", ErrConflict, srcID)
	}
	if err := repointRecordLinksTx(ctx, tx, "learning", srcID, dstID); err != nil {
		return Learning{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Learning{}, err
	}
	return normalizeScannedLearning(updated), nil
}

// MergeEvidenceLines combines non-empty lines from parts in order, deduplicating by normalized text up to maxRunes.
func MergeEvidenceLines(parts []string, maxRunes int) string {
	var lines []string
	seen := make(map[string]struct{})
	totalRunes := 0
	for _, raw := range parts {
		for line := range strings.SplitSeq(raw, "\n") {
			trimmed := strings.TrimSpace(line)
			if trimmed == "" {
				continue
			}
			key := NormalizeLearningMatchText(trimmed)
			if _, ok := seen[key]; ok {
				continue
			}
			lineRunes := utf8.RuneCountInString(trimmed)
			sep := 0
			if len(lines) > 0 {
				sep = 1
			}
			if maxRunes > 0 && totalRunes+sep+lineRunes > maxRunes {
				if len(lines) == 0 {
					lines = append(lines, string([]rune(trimmed)[:maxRunes]))
				}
				return strings.Join(lines, "\n")
			}
			seen[key] = struct{}{}
			lines = append(lines, trimmed)
			totalRunes += sep + lineRunes
		}
	}
	return strings.Join(lines, "\n")
}

// UpdateLearningStatus updates the lifecycle status of an existing learning entry.
func (s *Store) UpdateLearningStatus(ctx context.Context, id string, status LearningStatus) (Learning, error) {
	id = strings.TrimSpace(id)
	status = status.TrimSpace()
	if id == "" {
		return Learning{}, fmt.Errorf("%w: id is required", ErrInvalidInput)
	}
	if status == "" {
		return Learning{}, fmt.Errorf("%w: status is required", ErrInvalidInput)
	}
	if err := ValidateLearningStatus(status); err != nil {
		return Learning{}, err
	}

	var l Learning
	err := s.pool.QueryRow(ctx, `
		UPDATE learnings
		SET status = $2,
		    updated_at = NOW()
		WHERE id = $1
		RETURNING id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, status).Scan(
		&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	return normalizeScannedLearning(l), err
}

// UpdateLearningProject assigns an existing learning entry to a canonical project or to general ("").
func (s *Store) UpdateLearningProject(ctx context.Context, id, project string) (Learning, error) {
	id = strings.TrimSpace(id)
	if id == "" {
		return Learning{}, fmt.Errorf("%w: id is required", ErrInvalidInput)
	}
	normalized, err := NormalizeLearningProject(project)
	if err != nil {
		return Learning{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Learning{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if normalized != "" {
		normalized, err = resolveProjectForWriteTx(ctx, tx, normalized)
		if err != nil {
			return Learning{}, err
		}
	}

	var l Learning
	err = tx.QueryRow(ctx, `
		UPDATE learnings
		SET project = $2,
		    updated_at = NOW()
		WHERE id = $1
		RETURNING id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, normalized).Scan(
		&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	if err != nil {
		return Learning{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Learning{}, err
	}
	return normalizeScannedLearning(l), nil
}

// UpdateLearningLanguages assigns normalized programming languages to an existing learning entry.
// Passing an empty slice makes the learning language-agnostic.
func (s *Store) UpdateLearningLanguages(ctx context.Context, id string, languages []string) (Learning, error) {
	id = strings.TrimSpace(id)
	if id == "" {
		return Learning{}, fmt.Errorf("%w: id is required", ErrInvalidInput)
	}
	normalized, err := NormalizeLearningLanguages(languages)
	if err != nil {
		return Learning{}, err
	}

	var l Learning
	err = s.pool.QueryRow(ctx, `
		UPDATE learnings
		SET languages = $2,
		    updated_at = NOW()
		WHERE id = $1
		RETURNING id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, normalized).Scan(
		&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	return normalizeScannedLearning(l), err
}

// UpdateLearningScope atomically updates both project and languages for a candidate or active learning.
func (s *Store) UpdateLearningScope(ctx context.Context, id, project string, languages []string) (Learning, error) {
	id = strings.TrimSpace(id)
	if id == "" {
		return Learning{}, fmt.Errorf("%w: id is required", ErrInvalidInput)
	}
	normProject, err := NormalizeLearningProject(project)
	if err != nil {
		return Learning{}, err
	}
	normLangs, err := NormalizeLearningLanguages(languages)
	if err != nil {
		return Learning{}, err
	}

	var curStatus LearningStatus
	if err := s.pool.QueryRow(ctx, `SELECT status FROM learnings WHERE id = $1`, id).Scan(&curStatus); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return Learning{}, ErrNotFound
		}
		return Learning{}, err
	}
	if curStatus != LearningStatusCandidate && curStatus != LearningStatusActive {
		return Learning{}, fmt.Errorf("%w: only candidate or active learnings can change scope", ErrConflict)
	}

	var l Learning
	err = s.pool.QueryRow(ctx, `
		UPDATE learnings
		SET project = $2,
		    languages = $3,
		    updated_at = NOW()
		WHERE id = $1
		RETURNING id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, normProject, normLangs).Scan(
		&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	return normalizeScannedLearning(l), err
}

// ListLearningProjects returns sorted distinct non-empty project names referenced by learnings.
func (s *Store) ListLearningProjects(ctx context.Context) ([]string, error) {
	rows, err := s.pool.Query(ctx, `SELECT DISTINCT project FROM learnings WHERE project <> '' ORDER BY project ASC`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var p string
		if err := rows.Scan(&p); err != nil {
			return nil, err
		}
		out = append(out, p)
	}
	return out, rows.Err()
}

// ListLearningLanguages returns sorted distinct language tags currently stored across learnings.
func (s *Store) ListLearningLanguages(ctx context.Context) ([]string, error) {
	return s.listDistinctArrayColumn(ctx, `SELECT DISTINCT unnest(languages) AS token FROM learnings ORDER BY token ASC`)
}

// ListLearnings returns learning rows matching filter ordered newest first.
func (s *Store) ListLearnings(ctx context.Context, filter LearningFilter) ([]Learning, error) {
	status := filter.Status.TrimSpace()
	if err := ValidateLearningStatus(status); err != nil {
		return nil, err
	}
	category := strings.ToLower(strings.TrimSpace(filter.Category))
	limit := filter.Limit
	if limit <= 0 {
		limit = 100
	}

	projectMode := "all"
	projectVal := ""
	if filter.GeneralOnly {
		projectMode = "general"
	} else if rawProject := strings.TrimSpace(filter.Project); rawProject != "" {
		if strings.EqualFold(rawProject, "general") {
			projectMode = "general"
		} else {
			resolved, err := resolveProjectName(ctx, s.pool, rawProject)
			if err != nil {
				return nil, err
			}
			projectVal = resolved
			if filter.IncludeGeneral {
				projectMode = "project_or_general"
			} else {
				projectMode = "project"
			}
		}
	}

	languageMode := "all"
	filterLangs := []string{}
	if filter.LanguageAgnosticOnly {
		languageMode = "none"
	} else if len(filter.Languages) > 0 {
		normalized, err := NormalizeLearningLanguages(filter.Languages)
		if err != nil {
			return nil, err
		}
		if len(normalized) > 0 {
			filterLangs = normalized
			if filter.IncludeLanguageAgnostic {
				languageMode = "langs_or_none"
			} else {
				languageMode = "langs"
			}
		}
	}

	queryTerms := strings.Fields(filter.Query)

	rows, err := s.pool.Query(ctx, `
		SELECT id, project, languages, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE ($1 = '' OR status = $1)
		  AND ($2 = '' OR category = $2)
		  AND (
			$3 = 'all'
			OR ($3 = 'general' AND project = '')
			OR ($3 = 'project' AND project = $4)
			OR ($3 = 'project_or_general' AND project IN ('', $4))
		  )
		  AND (
			$5 = 'all'
			OR ($5 = 'none' AND cardinality(languages) = 0)
			OR ($5 = 'langs' AND languages && $6::text[])
			OR ($5 = 'langs_or_none' AND (cardinality(languages) = 0 OR languages && $6::text[]))
		  )
		  AND NOT EXISTS (
			SELECT 1
			FROM unnest($7::text[]) AS q(term)
			WHERE strpos(lower(concat_ws(' ', id, project, array_to_string(languages, ' '), category, title, content, evidence, source_agent)), lower(q.term)) = 0
		  )
		ORDER BY updated_at DESC, id ASC
		LIMIT $8`, status, category, projectMode, projectVal, languageMode, filterLangs, queryTerms, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Learning
	for rows.Next() {
		var l Learning
		if err := rows.Scan(
			&l.ID, &l.Project, &l.Languages, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, normalizeScannedLearning(l))
	}
	return out, rows.Err()
}

func normalizeScannedLearning(l Learning) Learning {
	if l.Languages == nil {
		l.Languages = []string{}
	}
	return l
}

// DeleteLearning deletes one learning entry by ID and cleans up matching record_links.
func (s *Store) DeleteLearning(ctx context.Context, id string) error {
	trimmed := strings.TrimSpace(id)
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if err := lockLearningsWriteTx(ctx, tx); err != nil {
		return err
	}
	tag, err := tx.Exec(ctx, `DELETE FROM learnings WHERE id = $1`, trimmed)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	if err := deleteRecordLinksTx(ctx, tx, "learning", trimmed); err != nil {
		return err
	}
	return tx.Commit(ctx)
}
