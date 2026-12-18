package store

import (
	"context"
	"errors"
	"fmt"
	"iter"
	"maps"
	"net/url"
	"slices"
	"strings"
	"time"
	"unicode"

	"github.com/jackc/pgx/v5"
)

// Resource holds one curated external reading pointer scoped by optional project, languages, and topics.
type Resource struct {
	ID          string    `json:"id"`
	Project     string    `json:"project"`
	Languages   []string  `json:"languages,omitempty"`
	Topics      []string  `json:"topics,omitempty"`
	Title       string    `json:"title"`
	URL         string    `json:"url"`
	WhenToRead  string    `json:"when_to_read"`
	Notes       string    `json:"notes,omitempty"`
	SourceAgent string    `json:"source_agent,omitempty"`
	CreatedAt   time.Time `json:"created_at"`
	UpdatedAt   time.Time `json:"updated_at"`
}

// SaveResourceInput specifies a curated resource upsert payload.
type SaveResourceInput struct {
	ID          string    `json:"id"`
	Project     string    `json:"project,omitempty"`
	Languages   []string  `json:"languages,omitempty"`
	Topics      []string  `json:"topics,omitempty"`
	Title       string    `json:"title"`
	URL         string    `json:"url"`
	WhenToRead  string    `json:"when_to_read"`
	Notes       string    `json:"notes,omitempty"`
	SourceAgent string    `json:"source_agent,omitempty"`
	Embedding   []float32 `json:"-"`
	AutoSlug    bool      `json:"-"`
}

// ResourceFilter narrows curated resource list queries.
type ResourceFilter struct {
	Project                 string
	Languages               []string
	Topics                  []string
	Query                   string
	GeneralOnly             bool
	IncludeGeneral          bool
	IncludeLanguageAgnostic bool
	LanguageAgnosticOnly    bool
	Limit                   int
}

const (
	maxResourceTopicLen = 64
	maxResourceSlugLen  = 64
)

// SlugifyResourceID derives a canonical URL-safe resource ID slug from title, falling back to URL host and path.
func SlugifyResourceID(title, rawURL string) string {
	if s := slugifyASCII(title, maxResourceSlugLen); s != "" {
		return s
	}
	if u, err := url.Parse(strings.TrimSpace(rawURL)); err == nil {
		if s := slugifyASCII(u.Hostname()+" "+u.Path, maxResourceSlugLen); s != "" {
			return s
		}
	}
	return "resource"
}

func slugifyASCII(raw string, maxLen int) string {
	var b strings.Builder
	prevDash := false
	for _, r := range strings.ToLower(strings.TrimSpace(raw)) {
		isAlnum := (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9')
		if isAlnum {
			if b.Len() >= maxLen {
				break
			}
			b.WriteRune(r)
			prevDash = false
			continue
		}
		if !prevDash && b.Len() > 0 && b.Len() < maxLen {
			b.WriteByte('-')
			prevDash = true
		}
	}
	return strings.TrimRight(b.String(), "-")
}

// NormalizeResourceTopic validates and canonicalizes a single topic slug.
func NormalizeResourceTopic(raw string) (string, error) {
	topic := strings.ToLower(strings.TrimSpace(raw))
	if topic == "" {
		return "", fmt.Errorf("%w: topic cannot be empty", ErrInvalidInput)
	}
	if topic == "none" || topic == "all" {
		return "", fmt.Errorf("%w: reserved topic keyword %q", ErrInvalidInput, raw)
	}
	if len(topic) > maxResourceTopicLen {
		return "", fmt.Errorf("%w: topic %q exceeds %d characters", ErrInvalidInput, raw, maxResourceTopicLen)
	}
	for i, r := range topic {
		isAlnum := (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9')
		if i == 0 && !isAlnum {
			return "", fmt.Errorf("%w: invalid topic %q", ErrInvalidInput, raw)
		}
		if !isAlnum && r != '-' && r != '_' {
			return "", fmt.Errorf("%w: invalid topic %q", ErrInvalidInput, raw)
		}
	}
	return topic, nil
}

// NormalizeResourceTopics validates, deduplicates, and sorts a list of topic slugs.
// Blank entries are ignored. It always returns a non-nil slice.
func NormalizeResourceTopics(raw []string) ([]string, error) {
	if len(raw) == 0 {
		return []string{}, nil
	}
	return normalizeResourceTopicSeq(slices.Values(raw))
}

// ParseResourceTopics parses a comma-separated list of topic slugs.
func ParseResourceTopics(raw string) ([]string, error) {
	if strings.TrimSpace(raw) == "" {
		return []string{}, nil
	}
	return normalizeResourceTopicSeq(strings.SplitSeq(raw, ","))
}

func normalizeResourceTopicSeq(seq iter.Seq[string]) ([]string, error) {
	seen := make(map[string]struct{})
	for item := range seq {
		if strings.TrimSpace(item) == "" {
			continue
		}
		topic, err := NormalizeResourceTopic(item)
		if err != nil {
			return nil, err
		}
		seen[topic] = struct{}{}
	}
	if len(seen) == 0 {
		return []string{}, nil
	}
	return slices.Sorted(maps.Keys(seen)), nil
}

// NormalizeResourceURL validates that raw is an HTTP or HTTPS URL with a non-empty hostname.
func NormalizeResourceURL(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", fmt.Errorf("%w: url is required", ErrInvalidInput)
	}
	if strings.IndexFunc(trimmed, func(r rune) bool {
		return unicode.IsSpace(r) || unicode.IsControl(r)
	}) >= 0 {
		return "", fmt.Errorf("%w: url cannot contain whitespace or control characters", ErrInvalidInput)
	}
	u, err := url.Parse(trimmed)
	if err != nil {
		return "", fmt.Errorf("%w: invalid url: %w", ErrInvalidInput, err)
	}
	scheme := strings.ToLower(u.Scheme)
	if scheme != "http" && scheme != "https" {
		return "", fmt.Errorf("%w: url scheme must be http or https", ErrInvalidInput)
	}
	if u.Hostname() == "" {
		return "", fmt.Errorf("%w: url host is required", ErrInvalidInput)
	}
	u.Scheme = scheme
	return u.String(), nil
}

// ValidateResourceInput verifies required resource fields, slug format, scopes, and URL.
func ValidateResourceInput(in *SaveResourceInput) error {
	if in == nil {
		return fmt.Errorf("%w: resource input is required", ErrInvalidInput)
	}
	id := strings.TrimSpace(in.ID)
	if id == "" {
		if !in.AutoSlug {
			return fmt.Errorf("%w: id is required", ErrInvalidInput)
		}
	} else if strings.IndexFunc(id, unicode.IsSpace) >= 0 || strings.ContainsAny(id, `/\#`) {
		return fmt.Errorf("%w: invalid resource id %q: cannot contain whitespace, /, \\, or #", ErrInvalidInput, id)
	}
	if _, err := NormalizeLearningProject(in.Project); err != nil {
		return err
	}
	if _, err := NormalizeLearningLanguages(in.Languages); err != nil {
		return err
	}
	if _, err := NormalizeResourceTopics(in.Topics); err != nil {
		return err
	}
	if strings.TrimSpace(in.Title) == "" {
		return fmt.Errorf("%w: title is required", ErrInvalidInput)
	}
	if _, err := NormalizeResourceURL(in.URL); err != nil {
		return err
	}
	if strings.TrimSpace(in.WhenToRead) == "" {
		return fmt.Errorf("%w: when_to_read is required", ErrInvalidInput)
	}
	return nil
}

// ResourceEmbedText builds the searchable text embedded for semantic retrieval of a curated resource.
func ResourceEmbedText(title string, languages, topics []string, whenToRead, notes string) string {
	var b strings.Builder
	b.WriteString(strings.TrimSpace(title))
	if len(languages) > 0 {
		b.WriteString("\nLanguages: ")
		b.WriteString(strings.Join(languages, ", "))
	}
	if len(topics) > 0 {
		b.WriteString("\nTopics: ")
		b.WriteString(strings.Join(topics, ", "))
	}
	if w := strings.TrimSpace(whenToRead); w != "" {
		b.WriteString("\nWhen to read: ")
		b.WriteString(w)
	}
	if n := strings.TrimSpace(notes); n != "" {
		b.WriteString("\n")
		b.WriteString(n)
	}
	return b.String()
}

// CheckResourceSecrets scans all user-authored text fields of a resource for embedded credentials.
func CheckResourceSecrets(in *SaveResourceInput) error {
	if in == nil {
		return nil
	}
	return checkSecrets(strings.TrimSpace(in.ID) + "\n" +
		strings.TrimSpace(in.Title) + "\n" +
		strings.TrimSpace(in.URL) + "\n" +
		strings.TrimSpace(in.WhenToRead) + "\n" +
		strings.TrimSpace(in.Notes))
}

// SaveResource validates, secret-scans, and upserts one curated reading resource.
func (s *Store) SaveResource(ctx context.Context, in *SaveResourceInput) (Resource, error) {
	if err := ValidateResourceInput(in); err != nil {
		return Resource{}, err
	}
	id := strings.TrimSpace(in.ID)
	project, err := NormalizeLearningProject(in.Project)
	if err != nil {
		return Resource{}, err
	}
	languages, err := NormalizeLearningLanguages(in.Languages)
	if err != nil {
		return Resource{}, err
	}
	topics, err := NormalizeResourceTopics(in.Topics)
	if err != nil {
		return Resource{}, err
	}
	title := strings.TrimSpace(in.Title)
	normURL, err := NormalizeResourceURL(in.URL)
	if err != nil {
		return Resource{}, err
	}
	whenToRead := strings.TrimSpace(in.WhenToRead)
	notes := strings.TrimSpace(in.Notes)
	agent := strings.TrimSpace(in.SourceAgent)

	if err := CheckResourceSecrets(in); err != nil {
		return Resource{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Resource{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if project != "" {
		project, err = resolveProjectForWriteTx(ctx, tx, project)
		if err != nil {
			return Resource{}, err
		}
	}

	languagesText := strings.Join(languages, " ")
	topicsText := strings.Join(topics, " ")
	optVec := optionalVector(in.Embedding)

	upsertResource := func(candidate string, allowURLChange bool) (Resource, error) {
		var r Resource
		err := tx.QueryRow(ctx, `
			INSERT INTO resources (id, project, languages, languages_text, topics, topics_text, title, url, when_to_read, notes, source_agent, embedding)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
			ON CONFLICT (id) DO UPDATE SET
				project = EXCLUDED.project,
				languages = EXCLUDED.languages,
				languages_text = EXCLUDED.languages_text,
				topics = EXCLUDED.topics,
				topics_text = EXCLUDED.topics_text,
				title = EXCLUDED.title,
				url = EXCLUDED.url,
				when_to_read = EXCLUDED.when_to_read,
				notes = EXCLUDED.notes,
				source_agent = EXCLUDED.source_agent,
				embedding = CASE
					WHEN EXCLUDED.embedding IS NOT NULL THEN EXCLUDED.embedding
					WHEN resources.title = EXCLUDED.title
					 AND resources.languages_text = EXCLUDED.languages_text
					 AND resources.topics_text = EXCLUDED.topics_text
					 AND resources.when_to_read = EXCLUDED.when_to_read
					 AND resources.notes = EXCLUDED.notes THEN resources.embedding
					ELSE NULL
				END,
				updated_at = NOW()
			WHERE ($13::boolean OR resources.url = EXCLUDED.url)
			RETURNING id, project, languages, topics, title, url, when_to_read, notes, source_agent, created_at, updated_at`,
			candidate, project, languages, languagesText, topics, topicsText, title, normURL, whenToRead, notes, agent, optVec, allowURLChange).Scan(
			&r.ID, &r.Project, &r.Languages, &r.Topics, &r.Title, &r.URL, &r.WhenToRead, &r.Notes, &r.SourceAgent, &r.CreatedAt, &r.UpdatedAt)
		return r, err
	}

	var r Resource
	if id != "" {
		r, err = upsertResource(id, true)
		if err != nil {
			return Resource{}, err
		}
	} else {
		const maxAutoSlugAttempts = 100
		const maxNanoFallbackAttempts = 5
		base := SlugifyResourceID(title, normURL)
		allocated := false
		for n := 1; n <= maxAutoSlugAttempts+maxNanoFallbackAttempts; n++ {
			candidate := base
			switch {
			case n > maxAutoSlugAttempts:
				candidate = fmt.Sprintf("%s-%d", base, time.Now().UTC().UnixNano()+int64(n-maxAutoSlugAttempts))
			case n > 1:
				candidate = fmt.Sprintf("%s-%d", base, n)
			}
			r, err = upsertResource(candidate, false)
			if errors.Is(err, pgx.ErrNoRows) {
				continue
			}
			if err != nil {
				return Resource{}, err
			}
			allocated = true
			break
		}
		if !allocated {
			return Resource{}, fmt.Errorf("%w: failed to allocate unique resource id for %q", ErrConflict, base)
		}
	}
	if err := tx.Commit(ctx); err != nil {
		return Resource{}, err
	}
	return normalizeScannedResource(r), nil
}

// GetResource fetches one curated reading resource by ID.
func (s *Store) GetResource(ctx context.Context, id string) (Resource, error) {
	var r Resource
	err := s.pool.QueryRow(ctx, `
		SELECT id, project, languages, topics, title, url, when_to_read, notes, source_agent, created_at, updated_at
		FROM resources
		WHERE id = $1`, strings.TrimSpace(id)).Scan(
		&r.ID, &r.Project, &r.Languages, &r.Topics, &r.Title, &r.URL, &r.WhenToRead, &r.Notes, &r.SourceAgent, &r.CreatedAt, &r.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Resource{}, ErrNotFound
	}
	return normalizeScannedResource(r), err
}

// ListResources returns curated resources matching filter ordered newest first.
func (s *Store) ListResources(ctx context.Context, filter *ResourceFilter) ([]Resource, error) {
	if filter == nil {
		filter = &ResourceFilter{}
	}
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

	filterTopics := []string{}
	if len(filter.Topics) > 0 {
		normalized, err := NormalizeResourceTopics(filter.Topics)
		if err != nil {
			return nil, err
		}
		filterTopics = normalized
	}

	queryTerms := strings.Fields(filter.Query)

	rows, err := s.pool.Query(ctx, `
		SELECT id, project, languages, topics, title, url, when_to_read, notes, source_agent, created_at, updated_at
		FROM resources
		WHERE (
			$1 = 'all'
			OR ($1 = 'general' AND project = '')
			OR ($1 = 'project' AND project = $2)
			OR ($1 = 'project_or_general' AND project IN ('', $2))
		)
		  AND (
			$3 = 'all'
			OR ($3 = 'none' AND cardinality(languages) = 0)
			OR ($3 = 'langs' AND languages && $4::text[])
			OR ($3 = 'langs_or_none' AND (cardinality(languages) = 0 OR languages && $4::text[]))
		  )
		  AND (cardinality($5::text[]) = 0 OR topics && $5::text[])
		  AND NOT EXISTS (
			SELECT 1
			FROM unnest($6::text[]) AS q(term)
			WHERE strpos(lower(concat_ws(' ', id, project, languages_text, topics_text, title, url, when_to_read, notes, source_agent)), lower(q.term)) = 0
		  )
		ORDER BY updated_at DESC, id ASC
		LIMIT $7`, projectMode, projectVal, languageMode, filterLangs, filterTopics, queryTerms, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Resource
	for rows.Next() {
		var r Resource
		if err := rows.Scan(
			&r.ID, &r.Project, &r.Languages, &r.Topics, &r.Title, &r.URL, &r.WhenToRead, &r.Notes, &r.SourceAgent, &r.CreatedAt, &r.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, normalizeScannedResource(r))
	}
	return out, rows.Err()
}

// DeleteResource deletes one curated reading resource and any record_links referencing it.
func (s *Store) DeleteResource(ctx context.Context, id string) error {
	trimmed := strings.TrimSpace(id)
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	tag, err := tx.Exec(ctx, `DELETE FROM resources WHERE id = $1`, trimmed)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	if err := deleteRecordLinksTx(ctx, tx, "resource", trimmed); err != nil {
		return err
	}
	return tx.Commit(ctx)
}

// ListResourceProjects returns sorted distinct non-empty project slugs stored across curated resources.
func (s *Store) ListResourceProjects(ctx context.Context) ([]string, error) {
	return s.listDistinctArrayColumn(ctx, `SELECT DISTINCT project FROM resources WHERE project <> '' ORDER BY project ASC`)
}

// ListResourceLanguages returns sorted distinct language tags stored across curated resources.
func (s *Store) ListResourceLanguages(ctx context.Context) ([]string, error) {
	return s.listDistinctArrayColumn(ctx, `SELECT DISTINCT unnest(languages) AS token FROM resources ORDER BY token ASC`)
}

// ListResourceTopics returns sorted distinct topic tags stored across curated resources.
func (s *Store) ListResourceTopics(ctx context.Context) ([]string, error) {
	return s.listDistinctArrayColumn(ctx, `SELECT DISTINCT unnest(topics) AS token FROM resources ORDER BY token ASC`)
}

func (s *Store) listDistinctArrayColumn(ctx context.Context, query string) ([]string, error) {
	rows, err := s.pool.Query(ctx, query)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []string{}
	for rows.Next() {
		var tok string
		if err := rows.Scan(&tok); err != nil {
			return nil, err
		}
		if tok != "" {
			out = append(out, tok)
		}
	}
	return out, rows.Err()
}

func normalizeScannedResource(r Resource) Resource {
	if r.Languages == nil {
		r.Languages = []string{}
	}
	if r.Topics == nil {
		r.Topics = []string{}
	}
	return r
}
