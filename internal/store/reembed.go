package store

import (
	"context"

	pgvector "github.com/pgvector/pgvector-go"
)

// ReembedChunk holds the minimal document chunk fields needed to recompute its vector embedding.
type ReembedChunk struct {
	ID          string
	Revision    int
	HeadingPath string
	Content     string
}

// ReembedNote holds the minimal memory note fields needed to recompute its vector embedding.
type ReembedNote struct {
	ID          string
	ContentHash string
	Name        string
	Description string
	Summary     string
	Tags        []string
	Content     string
}

const (
	// DefaultReembedBatchSize is the default page size for vector backfill queries.
	DefaultReembedBatchSize = 32
	// MaxReembedBatchSize caps the maximum page size for vector backfill queries.
	MaxReembedBatchSize = 128
)

func normalizeReembedLimit(limit int) int {
	if limit <= 0 {
		return DefaultReembedBatchSize
	}
	return min(limit, MaxReembedBatchSize)
}

// ListChunksForReembed returns the next cursor-ordered batch of document chunks with their current document revision.
func (s *Store) ListChunksForReembed(ctx context.Context, afterID string, limit int) ([]ReembedChunk, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT c.id, d.current_revision, c.heading_path, c.content
		FROM chunks c
		JOIN documents d ON d.id = c.document_id
		WHERE c.id > $1
		ORDER BY c.id ASC
		LIMIT $2`, afterID, normalizeReembedLimit(limit))
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []ReembedChunk
	for rows.Next() {
		var item ReembedChunk
		if err := rows.Scan(&item.ID, &item.Revision, &item.HeadingPath, &item.Content); err != nil {
			return nil, err
		}
		out = append(out, item)
	}
	return out, rows.Err()
}

// ListNotesForReembed returns the next cursor-ordered batch of memory notes for vector backfill.
func (s *Store) ListNotesForReembed(ctx context.Context, afterID string, limit int) ([]ReembedNote, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT id, content_hash, name, description, summary, tags, content
		FROM notes
		WHERE id > $1
		ORDER BY id ASC
		LIMIT $2`, afterID, normalizeReembedLimit(limit))
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []ReembedNote
	for rows.Next() {
		var item ReembedNote
		if err := rows.Scan(&item.ID, &item.ContentHash, &item.Name, &item.Description, &item.Summary, &item.Tags, &item.Content); err != nil {
			return nil, err
		}
		out = append(out, item)
	}
	return out, rows.Err()
}

// ListGitHubItemsForReembed returns the next cursor-ordered batch of embedded GitHub items for vector backfill.
func (s *Store) ListGitHubItemsForReembed(ctx context.Context, afterID string, limit int) ([]GitHubItem, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT id, repo_full_name, owner, project, kind, number, state, issue_type,
		       title, body, labels, milestone_title, parent_number,
		       sub_issues_total, sub_issues_completed, url, content_hash,
		       github_created_at, github_updated_at, synced_at
		FROM github_items
		WHERE embedding IS NOT NULL AND id > $1
		ORDER BY id ASC
		LIMIT $2`, afterID, normalizeReembedLimit(limit))
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []GitHubItem
	for rows.Next() {
		var it GitHubItem
		if err := rows.Scan(
			&it.ID, &it.RepoFullName, &it.Owner, &it.Project, &it.Kind, &it.Number, &it.State, &it.IssueType,
			&it.Title, &it.Body, &it.Labels, &it.MilestoneTitle, &it.ParentNumber,
			&it.SubIssuesTotal, &it.SubIssuesCompleted, &it.URL, &it.ContentHash,
			&it.GitHubCreatedAt, &it.GitHubUpdatedAt, &it.SyncedAt); err != nil {
			return nil, err
		}
		out = append(out, it)
	}
	return out, rows.Err()
}

// ListLearningsForReembed returns the next cursor-ordered batch of learnings for vector backfill.
func (s *Store) ListLearningsForReembed(ctx context.Context, afterID string, limit int) ([]Learning, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT id, title, content
		FROM learnings
		WHERE id > $1
		ORDER BY id ASC
		LIMIT $2`, afterID, normalizeReembedLimit(limit))
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Learning
	for rows.Next() {
		var l Learning
		if err := rows.Scan(&l.ID, &l.Title, &l.Content); err != nil {
			return nil, err
		}
		out = append(out, l)
	}
	return out, rows.Err()
}

// ListResourcesForReembed returns the next cursor-ordered batch of curated resources for vector backfill.
func (s *Store) ListResourcesForReembed(ctx context.Context, afterID string, limit int) ([]Resource, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT id, title, languages, topics, when_to_read, notes
		FROM resources
		WHERE id > $1
		ORDER BY id ASC
		LIMIT $2`, afterID, normalizeReembedLimit(limit))
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Resource
	for rows.Next() {
		var r Resource
		if err := rows.Scan(&r.ID, &r.Title, &r.Languages, &r.Topics, &r.WhenToRead, &r.Notes); err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// UpdateResourceEmbedding updates the vector embedding of one curated resource.
func (s *Store) UpdateResourceEmbedding(ctx context.Context, id string, vec []float32) error {
	if len(vec) == 0 {
		return nil
	}
	_, err := s.pool.Exec(ctx, `
		UPDATE resources
		SET embedding = $2
		WHERE id = $1`, id, pgvector.NewVector(vec))
	return err
}
