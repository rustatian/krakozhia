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
type Learning struct {
	ID          string    `json:"id"`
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
	ID          string `json:"id"`
	Category    string `json:"category"`
	Title       string `json:"title"`
	Content     string `json:"content"`
	Evidence    string `json:"evidence,omitempty"`
	Status      string `json:"status,omitempty"`
	SourceAgent string `json:"source_agent,omitempty"`
}

// LearningFilter narrows learning list queries.
type LearningFilter struct {
	Category string
	Status   string
	Limit    int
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

// ValidateLearningInput verifies required learning fields, ID format, and status.
func ValidateLearningInput(in SaveLearningInput) error {
	id := strings.TrimSpace(in.ID)
	if id == "" {
		return errors.New("id is required")
	}
	if strings.IndexFunc(id, unicode.IsSpace) >= 0 || strings.ContainsAny(id, `/\#`) {
		return fmt.Errorf("invalid learning id %q: cannot contain whitespace, /, \\, or #", id)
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
	category := strings.ToLower(strings.TrimSpace(in.Category))
	title := strings.TrimSpace(in.Title)
	status := cmp.Or(strings.TrimSpace(in.Status), "active")
	agent := strings.TrimSpace(in.SourceAgent)

	if err := checkSecrets(id + "\n" + title + "\n" + in.Content + "\n" + in.Evidence); err != nil {
		return Learning{}, err
	}

	var l Learning
	err := s.pool.QueryRow(ctx, `
		INSERT INTO learnings (id, category, title, content, evidence, status, source_agent)
		VALUES ($1, $2, $3, $4, $5, $6, $7)
		ON CONFLICT (id) DO UPDATE SET
			category = EXCLUDED.category,
			title = EXCLUDED.title,
			content = EXCLUDED.content,
			evidence = EXCLUDED.evidence,
			status = EXCLUDED.status,
			source_agent = EXCLUDED.source_agent,
			updated_at = NOW()
		RETURNING id, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, category, title, in.Content, in.Evidence, status, agent).Scan(
		&l.ID, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	return l, err
}

// GetLearning fetches one learning entry by ID.
func (s *Store) GetLearning(ctx context.Context, id string) (Learning, error) {
	var l Learning
	err := s.pool.QueryRow(ctx, `
		SELECT id, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE id = $1`, strings.TrimSpace(id)).Scan(
		&l.ID, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	return l, err
}

// SaveCandidateLearning inserts a new candidate learning or updates an existing candidate without overwriting curated or rejected rows.
// It returns saved=false when a non-candidate row with the same ID already exists.
func (s *Store) SaveCandidateLearning(ctx context.Context, in SaveLearningInput) (Learning, bool, error) {
	in.Status = "candidate"
	if err := ValidateLearningInput(in); err != nil {
		return Learning{}, false, err
	}
	id := strings.TrimSpace(in.ID)
	category := strings.ToLower(strings.TrimSpace(in.Category))
	title := strings.TrimSpace(in.Title)
	content := strings.TrimSpace(in.Content)
	evidence := strings.TrimSpace(in.Evidence)
	agent := strings.TrimSpace(in.SourceAgent)

	if err := checkSecrets(id + "\n" + title + "\n" + content + "\n" + evidence); err != nil {
		return Learning{}, false, err
	}

	var l Learning
	err := s.pool.QueryRow(ctx, `
		INSERT INTO learnings (id, category, title, content, evidence, status, source_agent)
		VALUES ($1, $2, $3, $4, $5, 'candidate', $6)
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
			updated_at = NOW()
		WHERE learnings.status = 'candidate'
		RETURNING id, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, category, title, content, evidence, agent).Scan(
		&l.ID, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, false, nil
	}
	if err != nil {
		return Learning{}, false, err
	}
	return l, true, nil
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
		RETURNING id, category, title, content, evidence, status, source_agent, created_at, updated_at`,
		id, status).Scan(
		&l.ID, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Learning{}, ErrNotFound
	}
	return l, err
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

	rows, err := s.pool.Query(ctx, `
		SELECT id, category, title, content, evidence, status, source_agent, created_at, updated_at
		FROM learnings
		WHERE ($1 = '' OR status = $1)
		  AND ($2 = '' OR category = $2)
		ORDER BY updated_at DESC, id ASC
		LIMIT $3`, status, category, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Learning
	for rows.Next() {
		var l Learning
		if err := rows.Scan(
			&l.ID, &l.Category, &l.Title, &l.Content, &l.Evidence, &l.Status, &l.SourceAgent, &l.CreatedAt, &l.UpdatedAt); err != nil {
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
