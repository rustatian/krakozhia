package store

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"
	"unicode/utf8"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
)

const bm25NormOffset = 2.0

var bm25IndexDDL = []string{
	`CREATE INDEX IF NOT EXISTS documents_bm25_idx ON documents
		USING bm25 ((title || ' ' || coalesce(summary, '')))
		WITH (text_config = 'english', k1 = 1.2, b = 0.75)`,
	`CREATE INDEX IF NOT EXISTS chunks_bm25_idx ON chunks
		USING bm25 ((heading_path || ' ' || coalesce(context_prefix, '') || ' ' || content))
		WITH (text_config = 'english', k1 = 1.2, b = 0.75)`,
	`CREATE INDEX IF NOT EXISTS notes_bm25_idx ON notes
		USING bm25 ((name || ' ' || description || ' ' || coalesce(summary, '') || ' ' || content))
		WITH (text_config = 'english', k1 = 1.2, b = 0.75)`,
	`CREATE INDEX IF NOT EXISTS github_items_bm25_idx ON github_items
		USING bm25 ((repo_full_name || ' ' || title || ' ' || issue_type || ' ' || milestone_title || ' ' || labels_text || ' ' || body))
		WITH (text_config = 'english', k1 = 1.2, b = 0.75)`,
	`CREATE INDEX IF NOT EXISTS learnings_bm25_idx ON learnings
		USING bm25 ((title || ' ' || content))
		WITH (text_config = 'english', k1 = 1.2, b = 0.75)`,
	`CREATE INDEX IF NOT EXISTS resources_bm25_idx ON resources
		USING bm25 ((title || ' ' || topics_text || ' ' || languages_text || ' ' || when_to_read || ' ' || notes))
		WITH (text_config = 'english', k1 = 1.2, b = 0.75)`,
}

// BM25Enabled reports whether pg_textsearch Okapi BM25 indexes are active for lexical retrieval.
func (s *Store) BM25Enabled() bool {
	return s.bm25Ready.Load()
}

func (s *Store) detectBM25(ctx context.Context) bool {
	var ready bool
	err := s.pool.QueryRow(ctx, `
		SELECT to_regtype('bm25query') IS NOT NULL
		   AND to_regclass('documents_bm25_idx') IS NOT NULL
		   AND to_regclass('chunks_bm25_idx') IS NOT NULL
		   AND to_regclass('notes_bm25_idx') IS NOT NULL
		   AND to_regclass('github_items_bm25_idx') IS NOT NULL
		   AND to_regclass('learnings_bm25_idx') IS NOT NULL
		   AND to_regclass('resources_bm25_idx') IS NOT NULL`).Scan(&ready)
	return err == nil && ready
}

// ensureBM25 enables pg_textsearch and creates BM25 indexes when the extension is preloaded on the server.
// Servers without pg_textsearch or without extension privileges stay on the weighted tsvector + pg_trgm fallback path.
func (s *Store) ensureBM25(ctx context.Context) error {
	var hasType bool
	if err := s.pool.QueryRow(ctx, "SELECT to_regtype('bm25query') IS NOT NULL").Scan(&hasType); err != nil {
		return fmt.Errorf("check pg_textsearch type: %w", err)
	}
	if !hasType {
		var available bool
		if err := s.pool.QueryRow(ctx, `
			SELECT EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'pg_textsearch')
			   AND EXISTS (
					SELECT 1
					FROM pg_settings s,
					     LATERAL regexp_split_to_table(s.setting, '\s*,\s*') AS lib
					WHERE s.name = 'shared_preload_libraries'
					  AND btrim(lib, ' "''') = 'pg_textsearch'
			   )`).Scan(&available); err != nil {
			return fmt.Errorf("check pg_textsearch availability: %w", err)
		}
		if !available {
			s.bm25Ready.Store(false)
			return nil
		}
		if _, err := s.pool.Exec(ctx, "CREATE EXTENSION IF NOT EXISTS pg_textsearch SCHEMA public"); err != nil {
			if pgErr, ok := errors.AsType[*pgconn.PgError](err); ok && pgErr.Code == "42501" {
				s.bm25Ready.Store(false)
				return nil
			}
			return fmt.Errorf("create pg_textsearch extension: %w", err)
		}
	}
	for _, ddl := range bm25IndexDDL {
		if _, err := s.pool.Exec(ctx, ddl); err != nil {
			return fmt.Errorf("create bm25 index: %w", err)
		}
	}
	s.bm25Ready.Store(true)
	return nil
}

func (s *Store) searchLexical(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	if s.bm25Ready.Load() {
		return s.searchBM25(ctx, q, limit)
	}
	return s.searchFTS(ctx, q, limit)
}

func (s *Store) searchBM25(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	bm25Hits, err := s.queryBM25(ctx, q, limit)
	if err != nil {
		return nil, err
	}

	byKey := make(map[string]*SearchHit, len(bm25Hits))
	for i := range bm25Hits {
		h := &bm25Hits[i]
		key := h.Kind + ":" + h.ID
		if prev, ok := byKey[key]; ok && prev.TextScore != nil && h.TextScore != nil && *prev.TextScore >= *h.TextScore {
			continue
		}
		byKey[key] = h
	}

	if trimmedRunes := utf8.RuneCountInString(strings.TrimSpace(q.Text)); trimmedRunes >= 3 && trimmedRunes <= 80 {
		trgmHits, err := s.queryTrgm(ctx, q, limit)
		if err != nil {
			return nil, err
		}
		for i := range trgmHits {
			h := &trgmHits[i]
			key := h.Kind + ":" + h.ID
			if _, exists := byKey[key]; exists {
				continue
			}
			byKey[key] = h
		}
	}

	ranked := slices.Collect(maps.Values(byKey))
	slices.SortFunc(ranked, func(a, b *SearchHit) int {
		var sa, sb float64
		if a.TextScore != nil {
			sa = *a.TextScore
		}
		if b.TextScore != nil {
			sb = *b.TextScore
		}
		if c := cmp.Compare(sb, sa); c != 0 {
			return c
		}
		return strings.Compare(a.ID, b.ID)
	})
	if len(ranked) > limit {
		ranked = ranked[:limit]
	}
	out := make([]SearchHit, len(ranked))
	for i, h := range ranked {
		out[i] = *h
	}
	return out, nil
}

func (s *Store) queryBM25(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	state := strings.ToLower(strings.TrimSpace(q.State))
	rows, err := s.pool.Query(ctx, `
		SELECT kind, id, document_id, project, item_type, item_state, title, heading_path, context_prefix, description, snippet, url, updated_at, raw_bm25
		FROM (
			(SELECT kind, id, document_id, project, item_type, item_state, title, heading_path, context_prefix, description, snippet, url, updated_at, raw_bm25
			 FROM (
				SELECT 'doc'::text AS kind, c.id, c.document_id, d.project, d.doc_type AS item_type, ''::text AS item_state,
				       d.title, c.heading_path, c.context_prefix, d.summary AS description, c.content AS snippet,
				       ''::text AS url, d.updated_at,
				       (
				           GREATEST(0.0, -((c.heading_path || ' ' || coalesce(c.context_prefix, '') || ' ' || c.content) <@> to_bm25query($1, 'chunks_bm25_idx')))
				           + 0.5 * GREATEST(0.0, -((d.title || ' ' || coalesce(d.summary, '')) <@> to_bm25query($1, 'documents_bm25_idx')))
				       )::double precision AS raw_bm25
				FROM chunks c
				JOIN documents d ON d.id = c.document_id
				WHERE ($2 = '' OR $2 = 'doc')
				  AND ($3 = '' OR d.project = $3)
				  AND ($5 = '' OR d.doc_type = $5)
				  AND ($6 = '' OR $6 = ANY(d.tags))
				ORDER BY (c.heading_path || ' ' || coalesce(c.context_prefix, '') || ' ' || c.content) <@> to_bm25query($1, 'chunks_bm25_idx') ASC
				LIMIT $8
			 ) AS chunk_bm25
			 WHERE raw_bm25 > 0)
			UNION ALL
			(SELECT 'doc'::text AS kind, c.id, c.document_id, dm.project, dm.doc_type AS item_type, ''::text AS item_state,
			        dm.title, c.heading_path, c.context_prefix, dm.summary AS description, c.content AS snippet,
			        ''::text AS url, dm.updated_at,
			        (0.5 * dm.doc_bm25)::double precision AS raw_bm25
			 FROM (
				SELECT d.id, d.project, d.doc_type, d.title, d.summary, d.updated_at,
				       (-((d.title || ' ' || coalesce(d.summary, '')) <@> to_bm25query($1, 'documents_bm25_idx')))::double precision AS doc_bm25
				FROM documents d
				WHERE ($2 = '' OR $2 = 'doc')
				  AND ($3 = '' OR d.project = $3)
				  AND ($5 = '' OR d.doc_type = $5)
				  AND ($6 = '' OR $6 = ANY(d.tags))
				ORDER BY (d.title || ' ' || coalesce(d.summary, '')) <@> to_bm25query($1, 'documents_bm25_idx') ASC
				LIMIT $8
			 ) AS dm
			 JOIN chunks c ON c.document_id = dm.id
			 WHERE dm.doc_bm25 > 0
			 ORDER BY raw_bm25 DESC, c.section_index ASC
			 LIMIT $8)
			UNION ALL
			(SELECT kind, id, document_id, project, item_type, item_state, title, heading_path, context_prefix, description, snippet, url, updated_at, raw_bm25
			 FROM (
				SELECT 'note'::text AS kind, n.id, ''::text AS document_id, n.project, n.note_type AS item_type, ''::text AS item_state,
				       n.name AS title, ''::text AS heading_path, ''::text AS context_prefix, n.description, n.content AS snippet,
				       ''::text AS url, n.updated_at,
				       (-((n.name || ' ' || n.description || ' ' || coalesce(n.summary, '') || ' ' || n.content) <@> to_bm25query($1, 'notes_bm25_idx')))::double precision AS raw_bm25
				FROM notes n
				WHERE ($2 = '' OR $2 = 'note')
				  AND ($3 = '' OR n.project = $3)
				  AND ($4 = '' OR n.project <> $4)
				  AND ($5 = '' OR n.note_type = $5)
				  AND ($6 = '' OR $6 = ANY(n.tags))
				ORDER BY (n.name || ' ' || n.description || ' ' || coalesce(n.summary, '') || ' ' || n.content) <@> to_bm25query($1, 'notes_bm25_idx') ASC
				LIMIT $8
			 ) AS note_bm25
			 WHERE raw_bm25 > 0)
			UNION ALL
			(SELECT kind, id, document_id, project, item_type, item_state, title, heading_path, context_prefix, description, snippet, url, updated_at, raw_bm25
			 FROM (
				SELECT 'github'::text AS kind, g.id, ''::text AS document_id, g.project, g.kind AS item_type, g.state AS item_state,
				       g.title, (g.repo_full_name || '#' || g.number || ' [' || g.state || ']') AS heading_path,
				       ''::text AS context_prefix, g.milestone_title AS description,
				       CASE WHEN g.body <> '' THEN g.body ELSE g.title END AS snippet,
				       g.url, g.github_updated_at AS updated_at,
				       (-((g.repo_full_name || ' ' || g.title || ' ' || g.issue_type || ' ' || g.milestone_title || ' ' || g.labels_text || ' ' || g.body) <@> to_bm25query($1, 'github_items_bm25_idx')))::double precision AS raw_bm25
				FROM github_items g
				WHERE ($2 = '' OR $2 = 'github')
				  AND ($3 = '' OR g.project = $3 OR g.owner = $3 OR EXISTS (
						SELECT 1 FROM project_repos pr
						WHERE pr.project = $3 AND pr.repo_full_name = g.repo_full_name
				      ))
				  AND ($5 = '' OR g.kind = $5)
				  AND ($6 = '' OR $6 = ANY(g.labels))
				  AND ($7 = '' OR lower(g.state) = $7)
				ORDER BY (g.repo_full_name || ' ' || g.title || ' ' || g.issue_type || ' ' || g.milestone_title || ' ' || g.labels_text || ' ' || g.body) <@> to_bm25query($1, 'github_items_bm25_idx') ASC
				LIMIT $8
			 ) AS gh_bm25
			 WHERE raw_bm25 > 0)
			UNION ALL
			(SELECT kind, id, document_id, project, item_type, item_state, title, heading_path, context_prefix, description, snippet, url, updated_at, raw_bm25
			 FROM (
				SELECT 'learning'::text AS kind, l.id, ''::text AS document_id, l.project, l.category AS item_type, l.status AS item_state,
				       l.title, ''::text AS heading_path, ''::text AS context_prefix, l.evidence AS description,
				       l.content AS snippet, ''::text AS url, l.updated_at,
				       (-((l.title || ' ' || l.content) <@> to_bm25query($1, 'learnings_bm25_idx')))::double precision AS raw_bm25
				FROM learnings l
				WHERE $2 = 'learning'
				  AND l.status = 'active'
				  AND ($3 = '' OR l.project = '' OR l.project = $3)
				  AND ($5 = '' OR l.category = $5)
				  AND ($6 = '' OR $6 = ANY(l.languages))
				ORDER BY (l.title || ' ' || l.content) <@> to_bm25query($1, 'learnings_bm25_idx') ASC
				LIMIT $8
			 ) AS learning_bm25
			 WHERE raw_bm25 > 0)
			UNION ALL
			(SELECT kind, id, document_id, project, item_type, item_state, title, heading_path, context_prefix, description, snippet, url, updated_at, raw_bm25
			 FROM (
				SELECT 'resource'::text AS kind, r.id, ''::text AS document_id, r.project, 'resource'::text AS item_type, ''::text AS item_state,
				       r.title, trim(concat_ws(' | ', nullif(r.languages_text, ''), nullif(r.topics_text, ''))) AS heading_path,
				       ''::text AS context_prefix, r.when_to_read AS description,
				       CASE WHEN r.notes <> '' THEN r.when_to_read || E'\n' || r.notes ELSE r.when_to_read END AS snippet,
				       r.url, r.updated_at,
				       (-((r.title || ' ' || r.topics_text || ' ' || r.languages_text || ' ' || r.when_to_read || ' ' || r.notes) <@> to_bm25query($1, 'resources_bm25_idx')))::double precision AS raw_bm25
				FROM resources r
				WHERE ($2 = '' OR $2 = 'resource')
				  AND ($3 = '' OR r.project = '' OR r.project = $3)
				  AND ($5 = '' OR $5 = 'resource')
				  AND ($6 = '' OR $6 = ANY(r.topics) OR $6 = ANY(r.languages))
				ORDER BY (r.title || ' ' || r.topics_text || ' ' || r.languages_text || ' ' || r.when_to_read || ' ' || r.notes) <@> to_bm25query($1, 'resources_bm25_idx') ASC
				LIMIT $8
			 ) AS resource_bm25
			 WHERE raw_bm25 > 0)
		) AS candidates
		ORDER BY raw_bm25 DESC, id ASC`, q.Text, q.Kind, q.Project, q.ExcludeNoteProject, q.Type, q.Tag, state, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	// Monotonic saturation maps [0, +inf) into [0, 1) to match ts_rank_cd normalization and RecallGate calibration.
	return scanLexicalHits(rows, func(raw float64) float64 {
		return raw / (raw + bm25NormOffset)
	})
}

func (s *Store) queryTrgm(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	state := strings.ToLower(strings.TrimSpace(q.State))
	rows, err := s.pool.Query(ctx, `
		WITH qcheck AS (
			SELECT to_tsvector('english', $1) <> ''::tsvector AS enabled
		)
		SELECT kind, id, document_id, project, item_type, item_state, title, heading_path, context_prefix, description, snippet, url, updated_at, score
		FROM (
			(SELECT 'doc'::text AS kind, c.id, c.document_id, d.project, d.doc_type AS item_type, ''::text AS item_state,
			        d.title, c.heading_path, c.context_prefix, d.summary AS description, c.content AS snippet,
			        ''::text AS url, d.updated_at,
			        (0.35 * word_similarity($1, c.heading_path || ' ' || c.content) + 0.15 * word_similarity($1, c.heading_path))::double precision AS score
			 FROM chunks c
			 JOIN documents d ON d.id = c.document_id
			 CROSS JOIN qcheck
			 WHERE qcheck.enabled
			   AND ($2 = '' OR $2 = 'doc')
			   AND ($3 = '' OR d.project = $3)
			   AND ($5 = '' OR d.doc_type = $5)
			   AND ($6 = '' OR $6 = ANY(d.tags))
			   AND ($1 <% (c.heading_path || ' ' || c.content))
			 ORDER BY score DESC, c.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'note'::text AS kind, n.id, ''::text AS document_id, n.project, n.note_type AS item_type, ''::text AS item_state,
			        n.name AS title, ''::text AS heading_path, ''::text AS context_prefix, n.description, n.content AS snippet,
			        ''::text AS url, n.updated_at,
			        (0.35 * word_similarity($1, n.name || ' ' || n.description || ' ' || n.content) + 0.15 * word_similarity($1, n.name))::double precision AS score
			 FROM notes n
			 CROSS JOIN qcheck
			 WHERE qcheck.enabled
			   AND ($2 = '' OR $2 = 'note')
			   AND ($3 = '' OR n.project = $3)
			   AND ($4 = '' OR n.project <> $4)
			   AND ($5 = '' OR n.note_type = $5)
			   AND ($6 = '' OR $6 = ANY(n.tags))
			   AND ($1 <% (n.name || ' ' || n.description || ' ' || n.content))
			 ORDER BY score DESC, n.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'github'::text AS kind, g.id, ''::text AS document_id, g.project, g.kind AS item_type, g.state AS item_state,
			        g.title, (g.repo_full_name || '#' || g.number || ' [' || g.state || ']') AS heading_path,
			        ''::text AS context_prefix, g.milestone_title AS description,
			        CASE WHEN g.body <> '' THEN g.body ELSE g.title END AS snippet,
			        g.url, g.github_updated_at AS updated_at,
			        (0.35 * word_similarity($1, g.repo_full_name || ' ' || g.title || ' ' || g.body) + 0.15 * word_similarity($1, g.title))::double precision AS score
			 FROM github_items g
			 CROSS JOIN qcheck
			 WHERE qcheck.enabled
			   AND ($2 = '' OR $2 = 'github')
			   AND ($3 = '' OR g.project = $3 OR g.owner = $3 OR EXISTS (
					SELECT 1 FROM project_repos pr
					WHERE pr.project = $3 AND pr.repo_full_name = g.repo_full_name
			       ))
			   AND ($5 = '' OR g.kind = $5)
			   AND ($6 = '' OR $6 = ANY(g.labels))
			   AND ($7 = '' OR lower(g.state) = $7)
			   AND ($1 <% (g.repo_full_name || ' ' || g.title || ' ' || g.body))
			 ORDER BY score DESC, g.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'learning'::text AS kind, l.id, ''::text AS document_id, l.project, l.category AS item_type, l.status AS item_state,
			        l.title, ''::text AS heading_path, ''::text AS context_prefix, l.evidence AS description,
			        l.content AS snippet, ''::text AS url, l.updated_at,
			        (0.35 * word_similarity($1, l.title || ' ' || l.content) + 0.15 * word_similarity($1, l.title))::double precision AS score
			 FROM learnings l
			 CROSS JOIN qcheck
			 WHERE qcheck.enabled
			   AND $2 = 'learning'
			   AND l.status = 'active'
			   AND ($3 = '' OR l.project = '' OR l.project = $3)
			   AND ($5 = '' OR l.category = $5)
			   AND ($6 = '' OR $6 = ANY(l.languages))
			   AND ($1 <% (l.title || ' ' || l.content))
			 ORDER BY score DESC, l.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'resource'::text AS kind, r.id, ''::text AS document_id, r.project, 'resource'::text AS item_type, ''::text AS item_state,
			        r.title, trim(concat_ws(' | ', nullif(r.languages_text, ''), nullif(r.topics_text, ''))) AS heading_path,
			        ''::text AS context_prefix, r.when_to_read AS description,
			        CASE WHEN r.notes <> '' THEN r.when_to_read || E'\n' || r.notes ELSE r.when_to_read END AS snippet,
			        r.url, r.updated_at,
			        (0.35 * word_similarity($1, r.title || ' ' || r.topics_text || ' ' || r.languages_text || ' ' || r.when_to_read || ' ' || r.notes) + 0.15 * word_similarity($1, r.title || ' ' || r.topics_text))::double precision AS score
			 FROM resources r
			 CROSS JOIN qcheck
			 WHERE qcheck.enabled
			   AND ($2 = '' OR $2 = 'resource')
			   AND ($3 = '' OR r.project = '' OR r.project = $3)
			   AND ($5 = '' OR $5 = 'resource')
			   AND ($6 = '' OR $6 = ANY(r.topics) OR $6 = ANY(r.languages))
			   AND ($1 <% (r.title || ' ' || r.topics_text || ' ' || r.languages_text || ' ' || r.when_to_read || ' ' || r.notes))
			 ORDER BY score DESC, r.id ASC
			 LIMIT $8)
		) AS candidates
		ORDER BY score DESC, id ASC
		LIMIT $8`, q.Text, q.Kind, q.Project, q.ExcludeNoteProject, q.Type, q.Tag, state, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	return scanLexicalHits(rows, func(score float64) float64 {
		return score
	})
}

func scanLexicalHits(rows pgx.Rows, scoreFn func(float64) float64) ([]SearchHit, error) {
	var out []SearchHit
	for rows.Next() {
		var h SearchHit
		var raw float64
		if err := rows.Scan(
			&h.Kind, &h.ID, &h.DocumentID, &h.Project, &h.Type, &h.State,
			&h.Title, &h.HeadingPath, &h.ContextPrefix, &h.Description, &h.Snippet, &h.URL, &h.UpdatedAt, &raw); err != nil {
			return nil, err
		}
		h.TextScore = new(scoreFn(raw))
		out = append(out, h)
	}
	return out, rows.Err()
}
