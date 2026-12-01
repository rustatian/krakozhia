package store

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"
	"unicode"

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

// Learning holds one curated collaboration or workflow learning entry.
// An empty Project means the learning is general and applies to all projects.
type Learning struct {
	ID          string    `json:"id"`
	Project     string    `json:"project"`
	Category    string    `json:"category"`
	Title       string    `json:"title"`
	Content     string    `json:"content"`
	Evidence    string    `json:"evidence"`
	Status      string    `json:"status"`
	SourceAgent string    `json:"source_agent"`
	CreatedAt   time.Time `json:"created_at"`
	UpdatedAt   time.Time `json:"updated_at"`
}

// SaveLearningInput specifies a learning upsert payload.
type SaveLearningInput struct {
	ID          string    `json:"id"`
	Project     string    `json:"project,omitempty"`
	Category    string    `json:"category"`
	Title       string    `json:"title"`
	Content     string    `json:"content"`
	Evidence    string    `json:"evidence,omitempty"`
	Status      string    `json:"status,omitempty"`
	SourceAgent string    `json:"source_agent,omitempty"`
	Embedding   []float32 `json:"-"`
}

// SimilarLearning pairs one stored learning with its cosine distance to a query vector.
type SimilarLearning struct {
	Learning
	Distance float64
}

// LearningFilter narrows learning list queries.
type LearningFilter struct {
	Category       string
	Status         string
	Project        string
	Query          string
	GeneralOnly    bool
	IncludeGeneral bool
	Limit          int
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
		return errors.New("content_md is required")
	}
	return nil
}

// ValidateLearningStatus verifies an optional learning status filter or value.
func ValidateLearningStatus(status string) error {
	if status == "" {
		return nil
	}
	if !slices.Contains([]string{"candidate", "active", "promoted", "archived", "rejected"}, status) {
		return fmt.Errorf("invalid learning status %q", status)
	}
	return nil
}

// ValidateLearningInput verifies required learning fields, ID format, project scope, and status.
func ValidateLearningInput(in SaveLearningInput) error {
	id := strings.TrimSpace(in.ID)
	if id == "" {
		return errors.New("id is required")
	}
	if strings.IndexFunc(id, unicode.IsSpace) >= 0 || strings.ContainsAny(id, `/\#`) {
		return fmt.Errorf("invalid learning id %q: cannot contain whitespace, /, \\, or #", id)
	}
	if _, err := NormalizeLearningProject(in.Project); err != nil {
		return err
	}
	if strings.TrimSpace(in.Category) == "" || strings.TrimSpace(in.Title) == "" || strings.TrimSpace(in.Content) == "" {
		return errors.New("category, title, and content are required")
	}
	status := cmp.Or(strings.TrimSpace(in.Status), "active")
	return ValidateLearningStatus(status)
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
	var gi GlobalInstructions
	var err error
	if revision > 0 {
		err = s.pool.QueryRow(ctx, `
			SELECT revision, content_md, content_hash, source_agent, created_at
			FROM global_instructions
			WHERE revision = $1`, revision).Scan(
			&gi.Revision, &gi.ContentMD, &gi.ContentHash, &gi.SourceAgent, &gi.CreatedAt)
	} else {
		err = s.pool.QueryRow(ctx, `
			SELECT revision, content_md, content_hash, source_agent, created_at
			FROM global_instructions
			ORDER BY revision DESC
			LIMIT 1`).Scan(
			&gi.Revision, &gi.ContentMD, &gi.ContentHash, &gi.SourceAgent, &gi.CreatedAt)
	}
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
	category := strings.ToLower(strings.TrimSpace(in.Category))
	title := strings.TrimSpace(in.Title)
	status := cmp.Or(strings.TrimSpace(in.Status), "active")
	agent := strings.TrimSpace(in.SourceAgent)

	if err := checkSecrets(id + "\n" + title + "\n" + in.Content + "\n" + in.Evidence); err != nil {
		return Learning{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Learning{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if project != "" {
		project, err = resolveProjectForWriteTx(ctx, tx, project)
		if err != nil {
			return Learning{}, err
		}
	}

	var l Learning
	err = tx.QueryRow(ctx, `
		INSERT INTO learnings (id, project, category, title, content, evidence, status, source_agent, embedding)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
		ON CONFLICT (id) DO UPDATE SET
			project = EXCLUDED.project,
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
		RETURNING id, project, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, project, category, title, in.Content, in.Evidence, status, agent, optionalVector(in.Embedding)).Scan(
		&l.ID, &l.Project, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if err != nil {
		return Learning{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Learning{}, err
	}
	return l, nil
}

// GetLearning fetches one learning entry by ID.
func (s *Store) GetLearning(ctx context.Context, id string) (Learning, error) {
	var l Learning
	err := s.pool.QueryRow(ctx, `
		SELECT id, project, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE id = $1`, strings.TrimSpace(id)).Scan(
		&l.ID, &l.Project, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	return l, err
}

// SaveCandidateLearning inserts a new candidate learning or updates an existing candidate without overwriting curated, rejected, or manually assigned rows.
// It returns saved=false when a non-candidate row with the same ID already exists.
func (s *Store) SaveCandidateLearning(ctx context.Context, in SaveLearningInput) (Learning, bool, error) {
	in.Status = "candidate"
	if err := ValidateLearningInput(in); err != nil {
		return Learning{}, false, err
	}
	id := strings.TrimSpace(in.ID)
	project, err := NormalizeLearningProject(in.Project)
	if err != nil {
		return Learning{}, false, err
	}
	category := strings.ToLower(strings.TrimSpace(in.Category))
	title := strings.TrimSpace(in.Title)
	content := strings.TrimSpace(in.Content)
	evidence := strings.TrimSpace(in.Evidence)
	agent := strings.TrimSpace(in.SourceAgent)

	if err := checkSecrets(id + "\n" + title + "\n" + content + "\n" + evidence); err != nil {
		return Learning{}, false, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Learning{}, false, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if project != "" {
		project, err = resolveProjectForWriteTx(ctx, tx, project)
		if err != nil {
			return Learning{}, false, err
		}
	}

	var l Learning
	err = tx.QueryRow(ctx, `
		INSERT INTO learnings (id, project, category, title, content, evidence, status, source_agent, embedding)
		VALUES ($1, $2, $3, $4, $5, $6, 'candidate', $7, $8)
		ON CONFLICT (id) DO UPDATE SET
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
		RETURNING id, project, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, project, category, title, content, evidence, agent, optionalVector(in.Embedding)).Scan(
		&l.ID, &l.Project, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, false, nil
	}
	if err != nil {
		return Learning{}, false, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Learning{}, false, err
	}
	return l, true, nil
}

// MergeCandidateLearning appends deduplicated evidence to an existing candidate row without altering curated or rejected entries.
// It returns merged=false when no candidate with targetID exists.
func (s *Store) MergeCandidateLearning(ctx context.Context, targetID, evidence, sourceAgent string) (Learning, bool, error) {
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
	err := s.pool.QueryRow(ctx, `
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
		RETURNING id, project, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, evidence, agent).Scan(
		&l.ID, &l.Project, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, false, nil
	}
	if err != nil {
		return Learning{}, false, err
	}
	return l, true, nil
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
		SELECT id, project, category, title, content, evidence, status, source_agent, created_at, updated_at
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
			&l.ID, &l.Project, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, l)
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
		SELECT id, project, category, title, content, evidence, status, source_agent, created_at, updated_at,
		       (embedding <=> $1) AS distance
		FROM learnings
		WHERE embedding IS NOT NULL
		  AND ($2::double precision <= 0 OR (embedding <=> $1) <= $2::double precision)
		ORDER BY distance ASC, id ASC
		LIMIT $3`, pgvector.NewVector(vec), maxDistance, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []SimilarLearning
	for rows.Next() {
		var sl SimilarLearning
		if err := rows.Scan(
			&sl.ID, &sl.Project, &sl.Category, &sl.Title, &sl.Content, &sl.Evidence, &sl.Status, &sl.SourceAgent, &sl.CreatedAt, &sl.UpdatedAt,
			&sl.Distance); err != nil {
			return nil, err
		}
		out = append(out, sl)
	}
	return out, rows.Err()
}

// UpdateLearningStatus updates the lifecycle status of an existing learning entry.
func (s *Store) UpdateLearningStatus(ctx context.Context, id, status string) (Learning, error) {
	id = strings.TrimSpace(id)
	status = strings.TrimSpace(status)
	if id == "" {
		return Learning{}, errors.New("id is required")
	}
	if status == "" {
		return Learning{}, errors.New("status is required")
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
		RETURNING id, project, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, status).Scan(
		&l.ID, &l.Project, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	return l, err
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
		RETURNING id, project, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, normalized).Scan(
		&l.ID, &l.Project, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	if err != nil {
		return Learning{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Learning{}, err
	}
	return l, nil
}

// ListLearnings returns learning rows matching filter ordered newest first.
func (s *Store) ListLearnings(ctx context.Context, filter LearningFilter) ([]Learning, error) {
	status := strings.TrimSpace(filter.Status)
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

	queryTerms := strings.Fields(filter.Query)

	rows, err := s.pool.Query(ctx, `
		SELECT id, project, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE ($1 = '' OR status = $1)
		  AND ($2 = '' OR category = $2)
		  AND (
			$3 = 'all'
			OR ($3 = 'general' AND project = '')
			OR ($3 = 'project' AND project = $4)
			OR ($3 = 'project_or_general' AND project IN ('', $4))
		  )
		  AND NOT EXISTS (
			SELECT 1
			FROM unnest($5::text[]) AS q(term)
			WHERE strpos(lower(concat_ws(' ', id, project, category, title, content, evidence, source_agent)), lower(q.term)) = 0
		  )
		ORDER BY updated_at DESC, id ASC
		LIMIT $6`, status, category, projectMode, projectVal, queryTerms, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Learning
	for rows.Next() {
		var l Learning
		if err := rows.Scan(
			&l.ID, &l.Project, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, l)
	}
	return out, rows.Err()
}

// DeleteLearning deletes one learning entry by ID.
func (s *Store) DeleteLearning(ctx context.Context, id string) error {
	tag, err := s.pool.Exec(ctx, `DELETE FROM learnings WHERE id = $1`, strings.TrimSpace(id))
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}
