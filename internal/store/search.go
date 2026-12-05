package store

import (
	"cmp"
	"context"
	"math"
	"slices"
	"strings"
	"time"

	"github.com/pgvector/pgvector-go"
)

// Query forms supported by SearchKnowledge.
const (
	FormText   = "text"
	FormVector = "vector"
	FormHybrid = "hybrid"
)

const (
	rrfK                    = 60.0
	recencyFloor            = 0.70
	recencyDecayDays        = 60.0
	SupersededPenalty       = 0.65
	ClosedGitHubPenalty     = 0.85
	maxHybridVectorDistance = 0.68
)

// SearchQuery configures hybrid retrieval across document chunks, memory notes, GitHub items, learnings, and curated resources.
type SearchQuery struct {
	Form               string
	Text               string
	QueryVector        []float32
	Kind               string // "", "doc", "note", "github", "learning", or "resource"
	Project            string
	ExcludeNoteProject string
	Type               string
	Tag                string
	State              string // optional GitHub item state filter ("open", "closed", "merged", "draft")
	Limit              int
	DedupeDocs         bool
}

// SearchHit is one ranked result from SearchKnowledge.
type SearchHit struct {
	Kind          string       `json:"kind"`
	ID            string       `json:"id"`
	DocumentID    string       `json:"document_id,omitempty"`
	Project       string       `json:"project"`
	Type          string       `json:"type"`
	State         string       `json:"state,omitempty"`
	Title         string       `json:"title"`
	HeadingPath   string       `json:"heading_path,omitempty"`
	ContextPrefix string       `json:"context_prefix,omitempty"`
	Description   string       `json:"description,omitempty"`
	Snippet       string       `json:"snippet"`
	URL           string       `json:"url,omitempty"`
	SupersededBy  string       `json:"superseded_by,omitempty"`
	Related       []RelatedRef `json:"related,omitempty"`
	UpdatedAt     time.Time    `json:"updated_at"`
	Distance      *float64     `json:"distance,omitempty"`
	TextScore     *float64     `json:"text_score,omitempty"`
	RerankScore   *float64     `json:"rerank_score,omitempty"`
	Score         float64      `json:"score"`
}

// ComputeRRF combines 1-based vector and full-text ranks with reciprocal rank fusion (k=60).
func ComputeRRF(vecRank, textRank int) float64 {
	var score float64
	if vecRank > 0 {
		score += 1.0 / (rrfK + float64(vecRank))
	}
	if textRank > 0 {
		score += 1.0 / (rrfK + float64(textRank))
	}
	return score
}

// ComputeRecencyWeight returns a bounded decay factor in [0.70, 1.00] favoring newer records on the same topic.
func ComputeRecencyWeight(updatedAt, now time.Time) float64 {
	if updatedAt.IsZero() || !now.After(updatedAt) {
		return 1.0
	}
	ageDays := math.Floor(now.Sub(updatedAt).Hours() / 24.0)
	if ageDays <= 0 {
		return 1.0
	}
	return recencyFloor + (1.0-recencyFloor)*math.Exp(-ageDays/recencyDecayDays)
}

// SearchKnowledge runs vector, full-text, or hybrid RRF search across chunks and notes.
func (s *Store) SearchKnowledge(ctx context.Context, q SearchQuery) ([]SearchHit, error) {
	if q.Project != "" {
		resolved, err := resolveProjectName(ctx, s.pool, q.Project)
		if err != nil {
			return nil, err
		}
		q.Project = resolved
	}
	if q.ExcludeNoteProject != "" {
		resolved, err := resolveProjectName(ctx, s.pool, q.ExcludeNoteProject)
		if err != nil {
			return nil, err
		}
		q.ExcludeNoteProject = resolved
	}
	form := cmp.Or(q.Form, FormHybrid)
	limit := q.Limit
	if limit <= 0 {
		limit = 10
	}
	poolLimit := max(limit*4, 40)

	type candidate struct {
		hit      SearchHit
		vecRank  int
		textRank int
	}
	byKey := map[string]*candidate{}
	upsert := func(h *SearchHit) *candidate {
		key := h.Kind + ":" + h.ID
		if c, ok := byKey[key]; ok {
			return c
		}
		c := &candidate{hit: *h}
		byKey[key] = c
		return c
	}

	if form != FormText && len(q.QueryVector) > 0 {
		vecHits, err := s.searchVector(ctx, &q, poolLimit)
		if err != nil {
			return nil, err
		}
		vecRank := 0
		for i := range vecHits {
			h := &vecHits[i]
			if form == FormHybrid && h.Distance != nil && *h.Distance > maxHybridVectorDistance {
				continue
			}
			vecRank++
			c := upsert(h)
			c.vecRank = vecRank
			c.hit.Distance = h.Distance
		}
	}

	if form != FormVector && strings.TrimSpace(q.Text) != "" {
		textHits, err := s.searchLexical(ctx, &q, poolLimit)
		if err != nil {
			return nil, err
		}
		for i := range textHits {
			h := &textHits[i]
			c := upsert(h)
			c.textRank = i + 1
			c.hit.TextScore = h.TextScore
		}
	}

	var docIDs []string
	seenDoc := map[string]bool{}
	for _, c := range byKey {
		if c.hit.Kind == "doc" && c.hit.DocumentID != "" && !seenDoc[c.hit.DocumentID] {
			seenDoc[c.hit.DocumentID] = true
			docIDs = append(docIDs, c.hit.DocumentID)
		}
	}
	superseded, err := s.ListSupersededDocs(ctx, docIDs)
	if err != nil {
		return nil, err
	}

	now := time.Now().UTC()
	stateFilter := strings.ToLower(strings.TrimSpace(q.State))
	merged := make([]SearchHit, 0, len(byKey))
	for _, c := range byKey {
		score := ComputeRRF(c.vecRank, c.textRank) * ComputeRecencyWeight(c.hit.UpdatedAt, now)
		if c.hit.Kind == "doc" {
			if newerID, ok := superseded[c.hit.DocumentID]; ok {
				c.hit.SupersededBy = newerID
				score *= SupersededPenalty
			}
		}
		if c.hit.Kind == "github" && stateFilter == "" && IsClosedGitHubState(c.hit.State) {
			score *= ClosedGitHubPenalty
		}
		c.hit.Score = score
		merged = append(merged, c.hit)
	}
	sortSearchHits(merged)

	edges := s.applyGraphBoost(ctx, merged, docIDs)

	if q.DedupeDocs {
		seenDocs := map[string]bool{}
		filtered := merged[:0]
		for _, h := range merged {
			if h.Kind == "doc" {
				if seenDocs[h.DocumentID] {
					continue
				}
				seenDocs[h.DocumentID] = true
			}
			filtered = append(filtered, h)
		}
		merged = filtered
	}
	if len(merged) > limit {
		merged = merged[:limit]
	}
	if len(edges) > 0 && len(merged) > 0 {
		s.attachHitRelatedRefs(ctx, merged, edges)
	}
	return merged, nil
}

func (s *Store) applyGraphBoost(ctx context.Context, hits []SearchHit, docIDs []string) map[string][]graphEdge {
	if len(hits) == 0 {
		return nil
	}
	keySet := make(map[string]bool, len(hits))
	keys := make([]string, 0, len(hits))
	for i := range hits {
		k := searchHitRecordKey(&hits[i])
		if keySet[k] {
			continue
		}
		keySet[k] = true
		keys = append(keys, k)
	}
	edges, err := s.loadOneHopEdges(ctx, keys, docIDs)
	if err != nil || len(edges) == 0 {
		return nil
	}
	seedKeys := make(map[string]bool, graphBoostSeedWindow)
	for i := range hits {
		seedKeys[searchHitRecordKey(&hits[i])] = true
		if len(seedKeys) >= graphBoostSeedWindow {
			break
		}
	}
	boosted := false
	for i := range hits {
		if hits[i].SupersededBy != "" {
			continue
		}
		if hasSeedGraphLink(searchHitRecordKey(&hits[i]), edges, seedKeys) {
			hits[i].Score *= GraphLinkBoost
			boosted = true
		}
	}
	if boosted {
		sortSearchHits(hits)
	}
	return edges
}

func hasSeedGraphLink(selfKey string, edges map[string][]graphEdge, seedKeys map[string]bool) bool {
	for _, e := range edges[selfKey] {
		peerKey := e.PeerKind + ":" + e.PeerID
		if peerKey == selfKey || !seedKeys[peerKey] {
			continue
		}
		if (e.Relation == "supersedes" || e.Relation == "possible_supersedes") && e.Direction != "outgoing" {
			continue
		}
		return true
	}
	return false
}

func sortSearchHits(hits []SearchHit) {
	slices.SortFunc(hits, func(a, b SearchHit) int {
		if c := cmp.Compare(b.Score, a.Score); c != 0 {
			return c
		}
		if a.Distance != nil && b.Distance != nil {
			if c := cmp.Compare(*a.Distance, *b.Distance); c != 0 {
				return c
			}
		}
		return strings.Compare(a.ID, b.ID)
	})
}

func (s *Store) attachHitRelatedRefs(ctx context.Context, hits []SearchHit, edges map[string][]graphEdge) {
	byKind := map[string][]string{}
	seenMeta := map[string]bool{}
	for i := range hits {
		list := edges[searchHitRecordKey(&hits[i])]
		if len(list) == 0 {
			continue
		}
		refs := make([]RelatedRef, 0, min(len(list), maxHitRelatedRefs))
		seenPeer := map[string]bool{}
		for _, e := range list {
			pk := e.PeerKind + ":" + e.PeerID
			if seenPeer[pk] {
				continue
			}
			seenPeer[pk] = true
			ref := RelatedRef{
				Kind:      e.PeerKind,
				ID:        e.PeerID,
				Relation:  e.Relation,
				Direction: e.Direction,
				Title:     e.Title,
				Note:      e.Note,
			}
			if ref.Title == "" && e.PeerKind != "benchmark" && !seenMeta[pk] {
				seenMeta[pk] = true
				byKind[e.PeerKind] = append(byKind[e.PeerKind], e.PeerID)
			}
			refs = append(refs, ref)
			if len(refs) >= maxHitRelatedRefs {
				break
			}
		}
		hits[i].Related = refs
	}
	if len(byKind) == 0 {
		return
	}
	meta, err := s.loadRecordMetaBatch(ctx, byKind)
	if err != nil {
		return
	}
	for i := range hits {
		for j := range hits[i].Related {
			ref := &hits[i].Related[j]
			if ref.Title != "" {
				continue
			}
			if m, ok := meta[ref.Kind+":"+ref.ID]; ok {
				ref.Title = m.Title
			}
		}
	}
}

// IsClosedGitHubState reports whether a GitHub item state represents closed or merged work.
func IsClosedGitHubState(state string) bool {
	switch strings.ToLower(strings.TrimSpace(state)) {
	case "", "open", "draft":
		return false
	default:
		return true
	}
}

func (s *Store) searchVector(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	vec := pgvector.NewVector(q.QueryVector)
	state := strings.ToLower(strings.TrimSpace(q.State))
	rows, err := s.pool.Query(ctx, `
		SELECT kind, id, document_id, project, item_type, item_state, title, heading_path, context_prefix, description, snippet, url, updated_at, distance
		FROM (
			(SELECT 'doc'::text AS kind, c.id, c.document_id, d.project, d.doc_type AS item_type, ''::text AS item_state,
			        d.title, c.heading_path, c.context_prefix, d.summary AS description, c.content AS snippet,
			        ''::text AS url, d.updated_at, (c.embedding <=> $1) AS distance
			 FROM chunks c
			 JOIN documents d ON d.id = c.document_id
			 WHERE ($2 = '' OR $2 = 'doc')
			   AND ($3 = '' OR d.project = $3)
			   AND ($5 = '' OR d.doc_type = $5)
			   AND ($6 = '' OR $6 = ANY(d.tags))
			   AND c.embedding IS NOT NULL
			 ORDER BY (c.embedding <=> $1) ASC, c.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'note'::text AS kind, n.id, ''::text AS document_id, n.project, n.note_type AS item_type, ''::text AS item_state,
			        n.name AS title, ''::text AS heading_path, ''::text AS context_prefix, n.description, n.content AS snippet,
			        ''::text AS url, n.updated_at, (n.embedding <=> $1) AS distance
			 FROM notes n
			 WHERE ($2 = '' OR $2 = 'note')
			   AND ($3 = '' OR n.project = $3)
			   AND ($4 = '' OR n.project <> $4)
			   AND ($5 = '' OR n.note_type = $5)
			   AND ($6 = '' OR $6 = ANY(n.tags))
			   AND n.embedding IS NOT NULL
			 ORDER BY (n.embedding <=> $1) ASC, n.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'github'::text AS kind, g.id, ''::text AS document_id, g.project, g.kind AS item_type, g.state AS item_state,
			        g.title, (g.repo_full_name || '#' || g.number || ' [' || g.state || ']') AS heading_path,
			        ''::text AS context_prefix, g.milestone_title AS description,
			        CASE WHEN g.body <> '' THEN g.body ELSE g.title END AS snippet,
			        g.url, g.github_updated_at AS updated_at, (g.embedding <=> $1) AS distance
			 FROM github_items g
			 WHERE ($2 = '' OR $2 = 'github')
			   AND ($3 = '' OR g.project = $3 OR g.owner = $3 OR EXISTS (
					SELECT 1 FROM project_repos pr
					WHERE pr.project = $3 AND pr.repo_full_name = g.repo_full_name
			       ))
			   AND ($5 = '' OR g.kind = $5)
			   AND ($6 = '' OR $6 = ANY(g.labels))
			   AND ($7 = '' OR lower(g.state) = $7)
			   AND g.embedding IS NOT NULL
			 ORDER BY (g.embedding <=> $1) ASC, g.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'learning'::text AS kind, l.id, ''::text AS document_id, l.project, l.category AS item_type, l.status AS item_state,
			        l.title, ''::text AS heading_path, ''::text AS context_prefix, l.evidence AS description,
			        l.content AS snippet, ''::text AS url, l.updated_at, (l.embedding <=> $1) AS distance
			 FROM learnings l
			 WHERE $2 = 'learning'
			   AND l.status = 'active'
			   AND ($3 = '' OR l.project = '' OR l.project = $3)
			   AND ($5 = '' OR l.category = $5)
			   AND ($6 = '' OR $6 = ANY(l.languages))
			   AND l.embedding IS NOT NULL
			 ORDER BY (l.embedding <=> $1) ASC, l.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'resource'::text AS kind, r.id, ''::text AS document_id, r.project, 'resource'::text AS item_type, ''::text AS item_state,
			        r.title, trim(concat_ws(' | ', nullif(r.languages_text, ''), nullif(r.topics_text, ''))) AS heading_path,
			        ''::text AS context_prefix, r.when_to_read AS description,
			        CASE WHEN r.notes <> '' THEN r.when_to_read || E'\n' || r.notes ELSE r.when_to_read END AS snippet,
			        r.url, r.updated_at, (r.embedding <=> $1) AS distance
			 FROM resources r
			 WHERE ($2 = '' OR $2 = 'resource')
			   AND ($3 = '' OR r.project = '' OR r.project = $3)
			   AND ($5 = '' OR $5 = 'resource')
			   AND ($6 = '' OR $6 = ANY(r.topics) OR $6 = ANY(r.languages))
			   AND r.embedding IS NOT NULL
			 ORDER BY (r.embedding <=> $1) ASC, r.id ASC
			 LIMIT $8)
		) AS candidates
		ORDER BY distance ASC, id ASC
		LIMIT $8`, vec, q.Kind, q.Project, q.ExcludeNoteProject, q.Type, q.Tag, state, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []SearchHit
	for rows.Next() {
		var h SearchHit
		var dist float64
		if err := rows.Scan(
			&h.Kind, &h.ID, &h.DocumentID, &h.Project, &h.Type, &h.State,
			&h.Title, &h.HeadingPath, &h.ContextPrefix, &h.Description, &h.Snippet, &h.URL, &h.UpdatedAt, &dist); err != nil {
			return nil, err
		}
		h.Distance = &dist
		out = append(out, h)
	}
	return out, rows.Err()
}

func (s *Store) searchFTS(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	state := strings.ToLower(strings.TrimSpace(q.State))
	rows, err := s.pool.Query(ctx, `
		WITH raw_queries AS (
			-- Build OR-combined tsquery lexemes so long prompts match partial terms without ANDing every word.
			SELECT
				coalesce(
					(SELECT string_agg('''' || replace(replace(w, '\', '\\'), '''', '''''') || '''', ' | ')::tsquery
					 FROM unnest(tsvector_to_array(to_tsvector('english', $1))) AS w),
					''::tsquery
				) AS q_en,
				coalesce(
					(SELECT string_agg('''' || replace(replace(w, '\', '\\'), '''', '''''') || '''', ' | ')::tsquery
					 FROM unnest(tsvector_to_array(to_tsvector('simple', $1))) AS w
					 WHERE to_tsvector('english', w) <> ''::tsvector
					   AND length(w) >= 2),
					''::tsquery
				) AS q_simple
		),
		queries AS (
			SELECT
				q_en,
				q_simple,
				((q_en <> ''::tsquery OR q_simple <> ''::tsquery) AND length(btrim($1)) BETWEEN 3 AND 80) AS use_trgm
			FROM raw_queries
		)
		SELECT kind, id, document_id, project, item_type, item_state, title, heading_path, context_prefix, description, snippet, url, updated_at, score
		FROM (
			(SELECT 'doc'::text AS kind, c.id, c.document_id, d.project, d.doc_type AS item_type, ''::text AS item_state,
			        d.title, c.heading_path, c.context_prefix, d.summary AS description, c.content AS snippet,
			        ''::text AS url, d.updated_at,
			        (
						ts_rank_cd(c.tsv_en, queries.q_en, 1 | 32)
						+ ts_rank_cd(c.tsv_simple, queries.q_simple, 1 | 32)
						+ 0.5 * (ts_rank_cd(d.tsv_en, queries.q_en, 1 | 32) + ts_rank_cd(d.tsv_simple, queries.q_simple, 1 | 32))
						+ CASE WHEN queries.use_trgm AND ($1 <% (c.heading_path || ' ' || c.content))
							   THEN 0.5 * word_similarity($1, c.heading_path || ' ' || c.content) + 0.25 * word_similarity($1, c.heading_path)
							   ELSE 0.0
						  END
					)::double precision AS score
			 FROM chunks c
			 JOIN documents d ON d.id = c.document_id
			 CROSS JOIN queries
			 WHERE ($2 = '' OR $2 = 'doc')
			   AND ($3 = '' OR d.project = $3)
			   AND ($5 = '' OR d.doc_type = $5)
			   AND ($6 = '' OR $6 = ANY(d.tags))
			   AND (
					c.tsv_en @@ queries.q_en
					OR c.tsv_simple @@ queries.q_simple
					OR d.tsv_en @@ queries.q_en
					OR d.tsv_simple @@ queries.q_simple
					OR (queries.use_trgm AND ($1 <% (c.heading_path || ' ' || c.content)))
			   )
			 ORDER BY score DESC, c.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'note'::text AS kind, n.id, ''::text AS document_id, n.project, n.note_type AS item_type, ''::text AS item_state,
			        n.name AS title, ''::text AS heading_path, ''::text AS context_prefix, n.description, n.content AS snippet,
			        ''::text AS url, n.updated_at,
			        (
						ts_rank_cd(n.tsv_en, queries.q_en, 1 | 32)
						+ ts_rank_cd(n.tsv_simple, queries.q_simple, 1 | 32)
						+ CASE WHEN queries.use_trgm AND ($1 <% (n.name || ' ' || n.description || ' ' || n.content))
							   THEN 0.5 * word_similarity($1, n.name || ' ' || n.description || ' ' || n.content) + 0.25 * word_similarity($1, n.name)
							   ELSE 0.0
						  END
					)::double precision AS score
			 FROM notes n
			 CROSS JOIN queries
			 WHERE ($2 = '' OR $2 = 'note')
			   AND ($3 = '' OR n.project = $3)
			   AND ($4 = '' OR n.project <> $4)
			   AND ($5 = '' OR n.note_type = $5)
			   AND ($6 = '' OR $6 = ANY(n.tags))
			   AND (
					n.tsv_en @@ queries.q_en
					OR n.tsv_simple @@ queries.q_simple
					OR (queries.use_trgm AND ($1 <% (n.name || ' ' || n.description || ' ' || n.content)))
			   )
			 ORDER BY score DESC, n.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'github'::text AS kind, g.id, ''::text AS document_id, g.project, g.kind AS item_type, g.state AS item_state,
			        g.title, (g.repo_full_name || '#' || g.number || ' [' || g.state || ']') AS heading_path,
			        ''::text AS context_prefix, g.milestone_title AS description,
			        CASE WHEN g.body <> '' THEN g.body ELSE g.title END AS snippet,
			        g.url, g.github_updated_at AS updated_at,
			        (
						ts_rank_cd(g.tsv_en, queries.q_en, 1 | 32)
						+ ts_rank_cd(g.tsv_simple, queries.q_simple, 1 | 32)
						+ CASE WHEN queries.use_trgm AND ($1 <% (g.repo_full_name || ' ' || g.title || ' ' || g.body))
							   THEN 0.5 * word_similarity($1, g.repo_full_name || ' ' || g.title || ' ' || g.body) + 0.25 * word_similarity($1, g.title)
							   ELSE 0.0
						  END
					)::double precision AS score
			 FROM github_items g
			 CROSS JOIN queries
			 WHERE ($2 = '' OR $2 = 'github')
			   AND ($3 = '' OR g.project = $3 OR g.owner = $3 OR EXISTS (
					SELECT 1 FROM project_repos pr
					WHERE pr.project = $3 AND pr.repo_full_name = g.repo_full_name
			       ))
			   AND ($5 = '' OR g.kind = $5)
			   AND ($6 = '' OR $6 = ANY(g.labels))
			   AND ($7 = '' OR lower(g.state) = $7)
			   AND (
					g.tsv_en @@ queries.q_en
					OR g.tsv_simple @@ queries.q_simple
					OR (queries.use_trgm AND ($1 <% (g.repo_full_name || ' ' || g.title || ' ' || g.body)))
			   )
			 ORDER BY score DESC, g.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'learning'::text AS kind, l.id, ''::text AS document_id, l.project, l.category AS item_type, l.status AS item_state,
			        l.title, ''::text AS heading_path, ''::text AS context_prefix, l.evidence AS description,
			        l.content AS snippet, ''::text AS url, l.updated_at,
			        (
						ts_rank_cd(l.tsv_en, queries.q_en, 1 | 32)
						+ ts_rank_cd(l.tsv_simple, queries.q_simple, 1 | 32)
						+ CASE WHEN queries.use_trgm AND ($1 <% (l.title || ' ' || l.content))
							   THEN 0.5 * word_similarity($1, l.title || ' ' || l.content) + 0.25 * word_similarity($1, l.title)
							   ELSE 0.0
						  END
					)::double precision AS score
			 FROM learnings l
			 CROSS JOIN queries
			 WHERE $2 = 'learning'
			   AND l.status = 'active'
			   AND ($3 = '' OR l.project = '' OR l.project = $3)
			   AND ($5 = '' OR l.category = $5)
			   AND ($6 = '' OR $6 = ANY(l.languages))
			   AND (
					l.tsv_en @@ queries.q_en
					OR l.tsv_simple @@ queries.q_simple
					OR (queries.use_trgm AND ($1 <% (l.title || ' ' || l.content)))
			   )
			 ORDER BY score DESC, l.id ASC
			 LIMIT $8)
			UNION ALL
			(SELECT 'resource'::text AS kind, r.id, ''::text AS document_id, r.project, 'resource'::text AS item_type, ''::text AS item_state,
			        r.title, trim(concat_ws(' | ', nullif(r.languages_text, ''), nullif(r.topics_text, ''))) AS heading_path,
			        ''::text AS context_prefix, r.when_to_read AS description,
			        CASE WHEN r.notes <> '' THEN r.when_to_read || E'\n' || r.notes ELSE r.when_to_read END AS snippet,
			        r.url, r.updated_at,
			        (
						ts_rank_cd(r.tsv_en, queries.q_en, 1 | 32)
						+ ts_rank_cd(r.tsv_simple, queries.q_simple, 1 | 32)
						+ CASE WHEN queries.use_trgm AND ($1 <% (r.title || ' ' || r.topics_text || ' ' || r.languages_text || ' ' || r.when_to_read || ' ' || r.notes))
							   THEN 0.5 * word_similarity($1, r.title || ' ' || r.topics_text || ' ' || r.languages_text || ' ' || r.when_to_read || ' ' || r.notes) + 0.25 * word_similarity($1, r.title || ' ' || r.topics_text)
							   ELSE 0.0
						  END
					)::double precision AS score
			 FROM resources r
			 CROSS JOIN queries
			 WHERE ($2 = '' OR $2 = 'resource')
			   AND ($3 = '' OR r.project = '' OR r.project = $3)
			   AND ($5 = '' OR $5 = 'resource')
			   AND ($6 = '' OR $6 = ANY(r.topics) OR $6 = ANY(r.languages))
			   AND (
					r.tsv_en @@ queries.q_en
					OR r.tsv_simple @@ queries.q_simple
					OR (queries.use_trgm AND ($1 <% (r.title || ' ' || r.topics_text || ' ' || r.languages_text || ' ' || r.when_to_read || ' ' || r.notes)))
			   )
			 ORDER BY score DESC, r.id ASC
			 LIMIT $8)
		) AS candidates
		ORDER BY score DESC, id ASC
		LIMIT $8`, q.Text, q.Kind, q.Project, q.ExcludeNoteProject, q.Type, q.Tag, state, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []SearchHit
	for rows.Next() {
		var h SearchHit
		var score float64
		if err := rows.Scan(
			&h.Kind, &h.ID, &h.DocumentID, &h.Project, &h.Type, &h.State,
			&h.Title, &h.HeadingPath, &h.ContextPrefix, &h.Description, &h.Snippet, &h.URL, &h.UpdatedAt, &score); err != nil {
			return nil, err
		}
		h.TextScore = &score
		out = append(out, h)
	}
	return out, rows.Err()
}
