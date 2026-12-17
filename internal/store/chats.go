package store

import (
	"context"
	"errors"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
)

// ChatSession tracks an ingested client chat transcript pending learning extraction.
type ChatSession struct {
	ID             string    `json:"id"`
	SourceAgent    string    `json:"source_agent"`
	ExternalID     string    `json:"external_id"`
	Project        string    `json:"project"`
	WorkspacePath  string    `json:"workspace_path"`
	Title          string    `json:"title"`
	TranscriptHash string    `json:"transcript_hash"`
	RawExcerpt     string    `json:"raw_excerpt,omitempty"`
	StartedAt      time.Time `json:"started_at"`
	UpdatedAt      time.Time `json:"updated_at"`
	LearningsHash  string    `json:"learnings_hash"`
}

// IngestChatInput specifies a chat session transcript ready for async learning extraction.
type IngestChatInput struct {
	ID             string     `json:"id,omitempty"`
	SourceAgent    string     `json:"source_agent"`
	ExternalID     string     `json:"external_id"`
	Project        string     `json:"project"`
	WorkspacePath  string     `json:"workspace_path,omitempty"`
	RepoFullName   string     `json:"repo_full_name,omitempty"`
	Title          string     `json:"title,omitempty"`
	TranscriptHash string     `json:"transcript_hash,omitempty"`
	RawExcerpt     string     `json:"raw_excerpt"`
	StartedAt      *time.Time `json:"started_at,omitempty"`
	UpdatedAt      *time.Time `json:"updated_at,omitempty"`
	RetryFailed    bool       `json:"retry_failed,omitzero"`
}

// ExtractLearningsCooldown defers learning extraction after the last chat turn so active sessions are not re-extracted repeatedly.
const ExtractLearningsCooldown = 30 * time.Minute

// UpsertChatSession stores a pending chat excerpt after secret scanning and queues extract_learnings when changed.
// It returns true when a learning extraction job was queued and false when the transcript hash is unchanged.
func (s *Store) UpsertChatSession(ctx context.Context, in IngestChatInput) (bool, error) {
	agent := strings.TrimSpace(in.SourceAgent)
	extID := strings.TrimSpace(in.ExternalID)
	project := strings.TrimSpace(in.Project)
	if agent == "" || extID == "" || project == "" || strings.TrimSpace(in.RawExcerpt) == "" {
		return false, errors.New("source_agent, external_id, project, and raw_excerpt are required")
	}
	if err := checkSecrets(in.RawExcerpt); err != nil {
		return false, err
	}
	id := strings.TrimSpace(in.ID)
	if id == "" {
		id = agent + ":" + extID
	}
	hash := strings.TrimSpace(in.TranscriptHash)
	if hash == "" {
		hash = hashContent(in.RawExcerpt)
	}
	now := time.Now().UTC()
	startedAt := now
	if in.StartedAt != nil && !in.StartedAt.IsZero() {
		startedAt = in.StartedAt.UTC()
	}
	updatedAt := now
	if in.UpdatedAt != nil && !in.UpdatedAt.IsZero() {
		updatedAt = in.UpdatedAt.UTC()
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return false, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	project, err = resolveProjectForWriteTx(ctx, tx, project)
	if err != nil {
		return false, err
	}

	var prevHash, prevLearnings, prevExcerpt string
	err = tx.QueryRow(ctx, `
		SELECT transcript_hash, learnings_hash, raw_excerpt
		FROM chat_sessions
		WHERE id = $1
		FOR UPDATE`, id).Scan(&prevHash, &prevLearnings, &prevExcerpt)
	if err != nil && !errors.Is(err, pgx.ErrNoRows) {
		return false, err
	}
	unchanged := err == nil && prevHash == hash
	if unchanged {
		if prevLearnings == hash || (!in.RetryFailed && prevExcerpt != "") {
			if err := upsertProjectRepoTx(ctx, tx, project, in.RepoFullName); err != nil {
				return false, err
			}
			return false, tx.Commit(ctx)
		}
		needRetry, errActive := needsChatLearningsRetryTx(ctx, tx, id)
		if errActive != nil {
			return false, errActive
		}
		if !needRetry {
			if err := upsertProjectRepoTx(ctx, tx, project, in.RepoFullName); err != nil {
				return false, err
			}
			return false, tx.Commit(ctx)
		}
		if prevExcerpt == "" {
			if _, err := tx.Exec(ctx, `UPDATE chat_sessions SET raw_excerpt = $2 WHERE id = $1`, id, in.RawExcerpt); err != nil {
				return false, err
			}
		}
	} else {
		if _, err := tx.Exec(ctx, `
			INSERT INTO chat_sessions (
				id, source_agent, external_id, project, workspace_path, title,
				transcript_hash, raw_excerpt, started_at, updated_at
			) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
			ON CONFLICT (id) DO UPDATE SET
				project = EXCLUDED.project,
				workspace_path = EXCLUDED.workspace_path,
				title = CASE WHEN EXCLUDED.title <> '' THEN EXCLUDED.title ELSE chat_sessions.title END,
				transcript_hash = EXCLUDED.transcript_hash,
				raw_excerpt = EXCLUDED.raw_excerpt,
				updated_at = EXCLUDED.updated_at`,
			id, agent, extID, project, in.WorkspacePath, in.Title, hash, in.RawExcerpt, startedAt, updatedAt); err != nil {
			return false, err
		}
	}

	if err := upsertProjectRepoTx(ctx, tx, project, in.RepoFullName); err != nil {
		return false, err
	}
	runAfter := updatedAt.Add(ExtractLearningsCooldown)
	if err := enqueueJobAtTx(ctx, tx, "extract_learnings", "chat", id, project, runAfter, ExtractLearningsCooldown); err != nil {
		return false, err
	}
	if err := tx.Commit(ctx); err != nil {
		return false, err
	}
	return true, nil
}

// ListChatHashes returns stored chat session IDs mapped to their transcript hashes.
func (s *Store) ListChatHashes(ctx context.Context) (map[string]string, error) {
	rows, err := s.pool.Query(ctx, `SELECT id, transcript_hash FROM chat_sessions`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := map[string]string{}
	for rows.Next() {
		var id, h string
		if err := rows.Scan(&id, &h); err != nil {
			return nil, err
		}
		out[id] = h
	}
	return out, rows.Err()
}

// GetChatSession fetches one chat session by ID.
func (s *Store) GetChatSession(ctx context.Context, id string) (ChatSession, error) {
	var cs ChatSession
	err := s.pool.QueryRow(ctx, `
		SELECT id, source_agent, external_id, project, workspace_path, title,
		       transcript_hash, raw_excerpt, started_at, updated_at, learnings_hash
		FROM chat_sessions
		WHERE id = $1`, id).Scan(
		&cs.ID, &cs.SourceAgent, &cs.ExternalID, &cs.Project, &cs.WorkspacePath, &cs.Title,
		&cs.TranscriptHash, &cs.RawExcerpt, &cs.StartedAt, &cs.UpdatedAt, &cs.LearningsHash)
	if errors.Is(err, pgx.ErrNoRows) {
		return ChatSession{}, ErrNotFound
	}
	return cs, err
}

// MarkChatLearningsExtracted records learning extraction completion and clears raw_excerpt once learnings_hash matches transcript_hash.
func (s *Store) MarkChatLearningsExtracted(ctx context.Context, id, learningsHash string) error {
	_, err := s.pool.Exec(ctx, `
		UPDATE chat_sessions
		SET learnings_hash = $2,
		    raw_excerpt = ''
		WHERE id = $1 AND transcript_hash = $2`, id, learningsHash)
	return err
}

func needsChatLearningsRetryTx(ctx context.Context, tx pgx.Tx, targetID string) (bool, error) {
	var exists bool
	err := tx.QueryRow(ctx, `
		SELECT EXISTS (
			SELECT 1
			FROM enrichment_jobs
			WHERE job_type = 'extract_learnings'
			  AND target_kind = 'chat'
			  AND target_id = $1
			  AND status IN ('pending', 'running')
		)`, targetID).Scan(&exists)
	return !exists, err
}

// ListChatProjects returns the set of non-empty canonical project names with at least one chat session.
func (s *Store) ListChatProjects(ctx context.Context) (map[string]bool, error) {
	rows, err := s.pool.Query(ctx, `SELECT DISTINCT project FROM chat_sessions WHERE project <> ''`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := map[string]bool{}
	for rows.Next() {
		var proj string
		if err := rows.Scan(&proj); err != nil {
			return nil, err
		}
		out[proj] = true
	}
	return out, rows.Err()
}
