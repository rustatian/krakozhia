package store

import (
	"cmp"
	"context"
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

// Query forms supported by SearchKnowledge.
const (
	FormText   = "text"
	FormVector = "vector"
	FormHybrid = "hybrid"
)

const (
	rrfK                      = 60.0
	recencyFloor              = 0.70
	recencyDecayDays          = 60.0
	SupersededPenalty         = 0.65
	PossibleSupersededPenalty = 0.85
	ClosedGitHubPenalty       = 0.85
	maxHybridVectorDistance   = 0.68
	maxChunksPerDocInPool     = 3
	trgmMinRunes              = 3
	trgmMaxRunes              = 64
	supersederInjectScale     = 0.98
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
	SupersededBy        string       `json:"superseded_by,omitempty"`
	SupersededConfirmed bool         `json:"-"`
	GraphBoosted        bool         `json:"-"`
	Related             []RelatedRef `json:"related,omitempty"`
	UpdatedAt     time.Time    `json:"updated_at"`
	Distance      *float64     `json:"distance,omitempty"`
	TextScore     *float64     `json:"text_score,omitempty"`
	RerankScore   *float64     `json:"rerank_score,omitempty"`
	Score         float64      `json:"score"`
}

type lexicalQuery struct {
	orEn        string
	andEn       string
	phraseEn    string
	termsEn     []string
	orSimple    string
	andSimple   string
	termsSimple []string
}

func (l lexicalQuery) empty() bool {
	return len(l.termsEn) == 0 && len(l.termsSimple) == 0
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

func targetSearchKinds(kind string) []string {
	switch strings.ToLower(strings.TrimSpace(kind)) {
	case "":
		return []string{"doc", "note", "github", "resource"}
	case "doc", "note", "github", "learning", "resource":
		return []string{strings.ToLower(strings.TrimSpace(kind))}
	default:
		return nil
	}
}

func shouldRunTrigram(query string, ftsCount, limit int) bool {
	trimmed := strings.TrimSpace(query)
	n := utf8.RuneCountInString(trimmed)
	if n < trgmMinRunes || n > trgmMaxRunes {
		return false
	}
	if ftsCount < max(limit, 5) {
		return true
	}
	return isIdentifierQuery(trimmed)
}

func isIdentifierQuery(trimmed string) bool {
	fields := strings.Fields(trimmed)
	if len(fields) == 0 || len(fields) > 2 {
		return false
	}
	for _, tok := range fields {
		if strings.ContainsAny(tok, "_-./:") {
			return true
		}
		var prev rune
		for i, r := range tok {
			if i > 0 && unicode.IsLower(prev) && unicode.IsUpper(r) {
				return true
			}
			prev = r
		}
	}
	return false
}

// SearchKnowledge runs vector, full-text, or hybrid RRF search across chunks, notes, GitHub items, learnings, and resources.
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
	kinds := targetSearchKinds(q.Kind)
	if len(kinds) == 0 {
		return []SearchHit{}, nil
	}

	form := cmp.Or(q.Form, FormHybrid)
	limit := q.Limit
	if limit <= 0 {
		limit = 10
	}
	poolLimit := max(limit*4, 40)

	runVec := form != FormText && len(q.QueryVector) > 0
	runText := form != FormVector && strings.TrimSpace(q.Text) != ""

	var (
		vecHits  []SearchHit
		vecErr   error
		textHits []SearchHit
		textErr  error
	)
	switch {
	case runVec && runText:
		searchCtx, cancel := context.WithCancel(ctx)
		defer cancel()
		var wg sync.WaitGroup
		wg.Go(func() {
			vecHits, vecErr = s.searchVector(searchCtx, &q, kinds, poolLimit)
			if vecErr != nil {
				cancel()
			}
		})
		wg.Go(func() {
			textHits, textErr = s.searchFTS(searchCtx, &q, kinds, limit, poolLimit)
			if textErr != nil {
				cancel()
			}
		})
		wg.Wait()
	case runVec:
		vecHits, vecErr = s.searchVector(ctx, &q, kinds, poolLimit)
	case runText:
		textHits, textErr = s.searchFTS(ctx, &q, kinds, limit, poolLimit)
	}
	if vecErr != nil {
		return nil, vecErr
	}
	if textErr != nil {
		return nil, textErr
	}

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

	for i := range textHits {
		h := &textHits[i]
		c := upsert(h)
		c.textRank = i + 1
		c.hit.TextScore = h.TextScore
	}

	var docIDs []string
	seenDoc := map[string]bool{}
	for _, c := range byKey {
		if c.hit.Kind == "doc" && c.hit.DocumentID != "" && !seenDoc[c.hit.DocumentID] {
			seenDoc[c.hit.DocumentID] = true
			docIDs = append(docIDs, c.hit.DocumentID)
		}
	}
	superseded, err := s.ListSupersededDocsDetailed(ctx, docIDs)
	if err != nil {
		return nil, err
	}

	now := time.Now().UTC()
	stateFilter := strings.ToLower(strings.TrimSpace(q.State))
	merged := make([]SearchHit, 0, len(byKey))
	missingSupersederRRF := map[string]float64{}
	for _, c := range byKey {
		baseRRF := ComputeRRF(c.vecRank, c.textRank)
		score := baseRRF * ComputeRecencyWeight(c.hit.UpdatedAt, now)
		if c.hit.Kind == "doc" {
			if info, ok := superseded[c.hit.DocumentID]; ok {
				c.hit.SupersededBy = info.SupersededBy
				c.hit.SupersededConfirmed = info.Confirmed
				if info.Confirmed {
					score *= SupersededPenalty
				} else {
					score *= PossibleSupersededPenalty
				}
				if !seenDoc[info.SupersededBy] && baseRRF > missingSupersederRRF[info.SupersededBy] {
					missingSupersederRRF[info.SupersededBy] = baseRRF
				}
			}
		}
		if c.hit.Kind == "github" && stateFilter == "" && IsClosedGitHubState(c.hit.State) {
			score *= ClosedGitHubPenalty
		}
		c.hit.Score = score
		merged = append(merged, c.hit)
	}

	if len(missingSupersederRRF) > 0 && slices.Contains(kinds, "doc") {
		injected, err := s.loadTerminalSupersederHits(ctx, &q, missingSupersederRRF, now)
		if err != nil {
			return nil, err
		}
		for _, h := range injected {
			merged = append(merged, h)
			if !seenDoc[h.DocumentID] {
				seenDoc[h.DocumentID] = true
				docIDs = append(docIDs, h.DocumentID)
			}
		}
	}
	sortSearchHits(merged)

	edges := s.applyGraphBoost(ctx, merged, docIDs)

	if q.DedupeDocs {
		merged = DedupeDocHits(merged)
	}
	if len(merged) > limit {
		merged = merged[:limit]
	}
	if len(edges) > 0 && len(merged) > 0 {
		s.attachHitRelatedRefs(ctx, merged, edges)
	}
	return merged, nil
}

// DedupeDocHits keeps only the highest-ranked chunk per document while preserving non-document hits.
func DedupeDocHits(hits []SearchHit) []SearchHit {
	seenDocs := make(map[string]bool, len(hits))
	filtered := make([]SearchHit, 0, len(hits))
	for _, h := range hits {
		if h.Kind == "doc" {
			if seenDocs[h.DocumentID] {
				continue
			}
			seenDocs[h.DocumentID] = true
		}
		filtered = append(filtered, h)
	}
	return filtered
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
			hits[i].GraphBoosted = true
			boosted = true
		}
	}
	if boosted {
		sortSearchHits(hits)
	}
	return edges
}

func (s *Store) loadTerminalSupersederHits(ctx context.Context, q *SearchQuery, missingRRF map[string]float64, now time.Time) ([]SearchHit, error) {
	ids := slices.Collect(maps.Keys(missingRRF))
	var (
		rows pgx.Rows
		err  error
	)
	if len(q.QueryVector) > 0 {
		rows, err = s.pool.Query(ctx, `
			SELECT DISTINCT ON (d.id)
			       'doc'::text, c.id, c.document_id, d.project, d.doc_type, ''::text,
			       d.title, c.heading_path, c.context_prefix, d.summary, c.content, ''::text, d.updated_at,
			       CASE WHEN c.embedding IS NOT NULL THEN (c.embedding <=> $5) ELSE NULL END AS distance
			FROM documents d
			JOIN chunks c ON c.document_id = d.id
			WHERE d.id = ANY($1::text[])
			  AND ($2 = '' OR d.project = $2)
			  AND ($3 = '' OR d.doc_type = $3)
			  AND ($4 = '' OR $4 = ANY(d.tags))
			ORDER BY d.id,
			         CASE WHEN c.embedding IS NOT NULL THEN (c.embedding <=> $5) ELSE 2.0 END ASC,
			         c.section_index ASC`,
			ids, q.Project, q.Type, q.Tag, pgvector.NewVector(q.QueryVector))
	} else {
		rows, err = s.pool.Query(ctx, `
			SELECT DISTINCT ON (d.id)
			       'doc'::text, c.id, c.document_id, d.project, d.doc_type, ''::text,
			       d.title, c.heading_path, c.context_prefix, d.summary, c.content, ''::text, d.updated_at,
			       NULL::double precision AS distance
			FROM documents d
			JOIN chunks c ON c.document_id = d.id
			WHERE d.id = ANY($1::text[])
			  AND ($2 = '' OR d.project = $2)
			  AND ($3 = '' OR d.doc_type = $3)
			  AND ($4 = '' OR $4 = ANY(d.tags))
			ORDER BY d.id, c.section_index ASC`,
			ids, q.Project, q.Type, q.Tag)
	}
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []SearchHit
	for rows.Next() {
		var h SearchHit
		var dist *float64
		if err := rows.Scan(
			&h.Kind, &h.ID, &h.DocumentID, &h.Project, &h.Type, &h.State,
			&h.Title, &h.HeadingPath, &h.ContextPrefix, &h.Description, &h.Snippet, &h.URL, &h.UpdatedAt, &dist); err != nil {
			return nil, err
		}
		h.Distance = dist
		h.Score = missingRRF[h.DocumentID] * supersederInjectScale * ComputeRecencyWeight(h.UpdatedAt, now)
		h.GraphBoosted = true
		out = append(out, h)
	}
	return out, rows.Err()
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

func (s *Store) searchVector(ctx context.Context, q *SearchQuery, kinds []string, limit int) ([]SearchHit, error) {
	vec := pgvector.NewVector(q.QueryVector)
	state := strings.ToLower(strings.TrimSpace(q.State))
	var out []SearchHit
	for _, kind := range kinds {
		var (
			hits []SearchHit
			err  error
		)
		switch kind {
		case "doc":
			hits, err = s.searchVectorDoc(ctx, vec, q, limit)
		case "note":
			hits, err = s.searchVectorNote(ctx, vec, q, limit)
		case "github":
			hits, err = s.searchVectorGitHub(ctx, vec, q, state, limit)
		case "learning":
			hits, err = s.searchVectorLearning(ctx, vec, q, limit)
		case "resource":
			hits, err = s.searchVectorResource(ctx, vec, q, limit)
		default:
			continue
		}
		if err != nil {
			return nil, err
		}
		out = append(out, hits...)
	}
	slices.SortFunc(out, func(a, b SearchHit) int {
		if a.Distance != nil && b.Distance != nil {
			if c := cmp.Compare(*a.Distance, *b.Distance); c != 0 {
				return c
			}
		}
		return strings.Compare(a.ID, b.ID)
	})
	if len(out) > limit {
		out = out[:limit]
	}
	return out, nil
}

func (s *Store) searchVectorDoc(ctx context.Context, vec pgvector.Vector, q *SearchQuery, limit int) ([]SearchHit, error) {
	rawLimit := limit * maxChunksPerDocInPool
	rows, err := s.pool.Query(ctx, `
		WITH raw_vec AS MATERIALIZED (
			SELECT c.id, c.document_id, d.project, d.doc_type AS item_type,
			       d.title, c.heading_path, c.context_prefix, d.summary AS description, c.content AS snippet,
			       d.updated_at, (c.embedding <=> $1) AS distance
			FROM chunks c
			JOIN documents d ON d.id = c.document_id
			WHERE ($2 = '' OR d.project = $2)
			  AND ($3 = '' OR d.doc_type = $3)
			  AND ($4 = '' OR $4 = ANY(d.tags))
			  AND c.embedding IS NOT NULL
			ORDER BY (c.embedding <=> $1) ASC
			LIMIT $5
		),
		capped AS (
			SELECT *, ROW_NUMBER() OVER (PARTITION BY document_id ORDER BY distance ASC, id ASC) AS doc_rn
			FROM raw_vec
		)
		SELECT 'doc'::text, id, document_id, project, item_type, ''::text,
		       title, heading_path, context_prefix, description, snippet, ''::text, updated_at, distance
		FROM capped
		WHERE doc_rn <= $6
		ORDER BY distance ASC, id ASC
		LIMIT $7`, vec, q.Project, q.Type, q.Tag, rawLimit, maxChunksPerDocInPool, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanDistanceHits(rows)
}

func (s *Store) searchVectorNote(ctx context.Context, vec pgvector.Vector, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'note'::text, n.id, ''::text, n.project, n.note_type, ''::text,
		       n.name, ''::text, ''::text, n.description, n.content, ''::text, n.updated_at, (n.embedding <=> $1) AS distance
		FROM notes n
		WHERE ($2 = '' OR n.project = $2)
		  AND ($3 = '' OR n.project <> $3)
		  AND ($4 = '' OR n.note_type = $4)
		  AND ($5 = '' OR $5 = ANY(n.tags))
		  AND n.embedding IS NOT NULL
		ORDER BY (n.embedding <=> $1) ASC
		LIMIT $6`, vec, q.Project, q.ExcludeNoteProject, q.Type, q.Tag, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanDistanceHits(rows)
}

func (s *Store) searchVectorGitHub(ctx context.Context, vec pgvector.Vector, q *SearchQuery, state string, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'github'::text, g.id, ''::text, g.project, g.kind, g.state,
		       g.title, (g.repo_full_name || '#' || g.number || ' [' || g.state || ']'),
		       ''::text, g.milestone_title,
		       CASE WHEN g.body <> '' THEN g.body ELSE g.title END,
		       g.url, g.github_updated_at, (g.embedding <=> $1) AS distance
		FROM github_items g
		WHERE ($2 = '' OR g.project = $2 OR g.owner = $2 OR EXISTS (
				SELECT 1 FROM project_repos pr
				WHERE pr.project = $2 AND pr.repo_full_name = g.repo_full_name
		      ))
		  AND ($3 = '' OR g.kind = $3)
		  AND ($4 = '' OR $4 = ANY(g.labels))
		  AND ($5 = '' OR lower(g.state) = $5)
		  AND g.embedding IS NOT NULL
		ORDER BY (g.embedding <=> $1) ASC
		LIMIT $6`, vec, q.Project, q.Type, q.Tag, state, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanDistanceHits(rows)
}

func (s *Store) searchVectorLearning(ctx context.Context, vec pgvector.Vector, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'learning'::text, l.id, ''::text, l.project, l.category, l.status,
		       l.title, ''::text, ''::text, l.evidence, l.content, ''::text, l.updated_at, (l.embedding <=> $1) AS distance
		FROM learnings l
		WHERE l.status = 'active'
		  AND ($2 = '' OR l.project = '' OR l.project = $2)
		  AND ($3 = '' OR l.category = $3)
		  AND ($4 = '' OR $4 = ANY(l.languages))
		  AND l.embedding IS NOT NULL
		ORDER BY (l.embedding <=> $1) ASC
		LIMIT $5`, vec, q.Project, q.Type, q.Tag, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanDistanceHits(rows)
}

func (s *Store) searchVectorResource(ctx context.Context, vec pgvector.Vector, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'resource'::text, r.id, ''::text, r.project, 'resource'::text, ''::text,
		       r.title, trim(concat_ws(' | ', nullif(r.languages_text, ''), nullif(r.topics_text, ''))),
		       ''::text, r.when_to_read,
		       CASE WHEN r.notes <> '' THEN r.when_to_read || E'\n' || r.notes ELSE r.when_to_read END,
		       r.url, r.updated_at, (r.embedding <=> $1) AS distance
		FROM resources r
		WHERE ($2 = '' OR r.project = '' OR r.project = $2)
		  AND ($3 = '' OR $3 = 'resource')
		  AND ($4 = '' OR $4 = ANY(r.topics) OR $4 = ANY(r.languages))
		  AND r.embedding IS NOT NULL
		ORDER BY (r.embedding <=> $1) ASC
		LIMIT $5`, vec, q.Project, q.Type, q.Tag, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanDistanceHits(rows)
}

func (s *Store) prepareLexicalQuery(ctx context.Context, raw string) (lexicalQuery, error) {
	var lq lexicalQuery
	err := s.pool.QueryRow(ctx, `
		WITH en_words AS (
			SELECT w FROM unnest(tsvector_to_array(to_tsvector('english', $1))) AS w
		),
		simple_words AS (
			SELECT w FROM unnest(tsvector_to_array(to_tsvector('simple', $1))) AS w
			WHERE to_tsvector('english', w) <> ''::tsvector
			  AND length(w) >= 2
		)
		SELECT
			coalesce((SELECT string_agg('''' || replace(replace(w, '\', '\\'), '''', '''''') || '''', ' | ') FROM en_words), ''),
			coalesce((SELECT string_agg('''' || replace(replace(w, '\', '\\'), '''', '''''') || '''', ' & ') FROM en_words), ''),
			coalesce(phraseto_tsquery('english', $1)::text, ''),
			coalesce((SELECT array_agg('''' || replace(replace(w, '\', '\\'), '''', '''''') || '''') FROM en_words), '{}'::text[]),
			coalesce((SELECT string_agg('''' || replace(replace(w, '\', '\\'), '''', '''''') || '''', ' | ') FROM simple_words), ''),
			coalesce((SELECT string_agg('''' || replace(replace(w, '\', '\\'), '''', '''''') || '''', ' & ') FROM simple_words), ''),
			coalesce((SELECT array_agg('''' || replace(replace(w, '\', '\\'), '''', '''''') || '''') FROM simple_words), '{}'::text[])`, raw).Scan(
		&lq.orEn, &lq.andEn, &lq.phraseEn, &lq.termsEn,
		&lq.orSimple, &lq.andSimple, &lq.termsSimple)
	return lq, err
}

func (s *Store) searchFTS(ctx context.Context, q *SearchQuery, kinds []string, limit, poolLimit int) ([]SearchHit, error) {
	lq, err := s.prepareLexicalQuery(ctx, q.Text)
	if err != nil {
		return nil, err
	}
	if lq.empty() {
		return nil, nil
	}

	state := strings.ToLower(strings.TrimSpace(q.State))
	var ftsHits []SearchHit
	for _, kind := range kinds {
		var (
			hits []SearchHit
			err  error
		)
		switch kind {
		case "doc":
			hits, err = s.searchFTSDoc(ctx, &lq, q, poolLimit)
		case "note":
			hits, err = s.searchFTSNote(ctx, &lq, q, poolLimit)
		case "github":
			hits, err = s.searchFTSGitHub(ctx, &lq, q, state, poolLimit)
		case "learning":
			hits, err = s.searchFTSLearning(ctx, &lq, q, poolLimit)
		case "resource":
			hits, err = s.searchFTSResource(ctx, &lq, q, poolLimit)
		default:
			continue
		}
		if err != nil {
			return nil, err
		}
		ftsHits = append(ftsHits, hits...)
	}

	if shouldRunTrigram(q.Text, len(ftsHits), limit) {
		trgmHits, err := s.searchTrgm(ctx, q, kinds, state, poolLimit)
		if err != nil {
			return nil, err
		}
		ftsHits = mergeLexicalHits(ftsHits, trgmHits)
	}

	slices.SortFunc(ftsHits, func(a, b SearchHit) int {
		if a.TextScore != nil && b.TextScore != nil {
			if c := cmp.Compare(*b.TextScore, *a.TextScore); c != 0 {
				return c
			}
		}
		return strings.Compare(a.ID, b.ID)
	})
	if len(ftsHits) > poolLimit {
		ftsHits = ftsHits[:poolLimit]
	}
	return ftsHits, nil
}

func mergeLexicalHits(ftsHits, trgmHits []SearchHit) []SearchHit {
	if len(trgmHits) == 0 {
		return ftsHits
	}
	byKey := make(map[string]int, len(ftsHits)+len(trgmHits))
	out := make([]SearchHit, 0, len(ftsHits)+len(trgmHits))
	for _, h := range ftsHits {
		key := h.Kind + ":" + h.ID
		byKey[key] = len(out)
		out = append(out, h)
	}
	for _, h := range trgmHits {
		key := h.Kind + ":" + h.ID
		if idx, ok := byKey[key]; ok {
			if h.TextScore != nil && (out[idx].TextScore == nil || *h.TextScore > *out[idx].TextScore) {
				out[idx].TextScore = h.TextScore
			}
			continue
		}
		byKey[key] = len(out)
		out = append(out, h)
	}
	return out
}

func (s *Store) searchFTSDoc(ctx context.Context, lq *lexicalQuery, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		WITH matched_chunks AS (
			SELECT c.id, c.document_id
			FROM chunks c
			JOIN documents d ON d.id = c.document_id
			WHERE ($1 = '' OR d.project = $1)
			  AND ($2 = '' OR d.doc_type = $2)
			  AND ($3 = '' OR $3 = ANY(d.tags))
			  AND (
				($4 <> '' AND c.tsv_en @@ $4::tsquery)
				OR ($5 <> '' AND c.tsv_simple @@ $5::tsquery)
			  )
			UNION
			SELECT c.id, c.document_id
			FROM documents d
			JOIN chunks c ON c.document_id = d.id
			WHERE ($1 = '' OR d.project = $1)
			  AND ($2 = '' OR d.doc_type = $2)
			  AND ($3 = '' OR $3 = ANY(d.tags))
			  AND (
				($4 <> '' AND d.tsv_en @@ $4::tsquery)
				OR ($5 <> '' AND d.tsv_simple @@ $5::tsquery)
			  )
		),
		scored AS (
			SELECT c.id, c.document_id, d.project, d.doc_type AS item_type,
			       d.title, c.heading_path, c.context_prefix, d.summary AS description, c.content AS snippet,
			       d.updated_at,
			       (
					GREATEST(
						CASE WHEN $5 <> ''
							 THEN 0.5 * (ts_rank_cd(c.tsv_en, $4::tsquery, 1 | 32) + ts_rank_cd(c.tsv_simple, $5::tsquery, 1 | 32))
							 ELSE ts_rank_cd(c.tsv_en, $4::tsquery, 1 | 32)
						END,
						0.85 * CASE WHEN $5 <> ''
							 THEN 0.5 * (ts_rank_cd(d.tsv_en, $4::tsquery, 1 | 32) + ts_rank_cd(d.tsv_simple, $5::tsquery, 1 | 32))
							 ELSE ts_rank_cd(d.tsv_en, $4::tsquery, 1 | 32)
						END
					) * (0.20 + 0.80 * GREATEST(
						CASE WHEN cardinality($9::text[]) > 0
							 THEN (SELECT count(*)::double precision / cardinality($9::text[])
							       FROM unnest($9::text[]) AS qt
							       WHERE c.tsv_en @@ qt::tsquery OR d.tsv_en @@ qt::tsquery)
							 ELSE 0.0
						END,
						CASE WHEN cardinality($10::text[]) > 0
							 THEN (SELECT count(*)::double precision / cardinality($10::text[])
							       FROM unnest($10::text[]) AS qt
							       WHERE c.tsv_simple @@ qt::tsquery OR d.tsv_simple @@ qt::tsquery)
							 ELSE 0.0
						END
					))
					+ CASE WHEN ($6 <> '' AND (c.tsv_en || d.tsv_en) @@ $6::tsquery)
					         OR ($7 <> '' AND (c.tsv_simple || d.tsv_simple) @@ $7::tsquery)
						   THEN 0.25 ELSE 0.0
					  END
					+ CASE WHEN cardinality($9::text[]) >= 2 AND $8 <> ''
					        AND (c.tsv_en @@ $8::tsquery OR d.tsv_en @@ $8::tsquery)
						   THEN 0.15 ELSE 0.0
					  END
			       )::double precision AS score
			FROM matched_chunks mc
			JOIN chunks c ON c.id = mc.id
			JOIN documents d ON d.id = mc.document_id
		),
		capped AS (
			SELECT *, ROW_NUMBER() OVER (PARTITION BY document_id ORDER BY score DESC, id ASC) AS doc_rn
			FROM scored
		)
		SELECT 'doc'::text, id, document_id, project, item_type, ''::text,
		       title, heading_path, context_prefix, description, snippet, ''::text, updated_at, score
		FROM capped
		WHERE doc_rn <= $11
		ORDER BY score DESC, id ASC
		LIMIT $12`,
		q.Project, q.Type, q.Tag,
		lq.orEn, lq.orSimple, lq.andEn, lq.andSimple, lq.phraseEn, lq.termsEn, lq.termsSimple,
		maxChunksPerDocInPool, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func (s *Store) searchFTSNote(ctx context.Context, lq *lexicalQuery, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'note'::text, n.id, ''::text, n.project, n.note_type, ''::text,
		       n.name, ''::text, ''::text, n.description, n.content, ''::text, n.updated_at,
		       (
				(CASE WHEN $6 <> ''
					  THEN 0.5 * (ts_rank_cd(n.tsv_en, $5::tsquery, 1 | 32) + ts_rank_cd(n.tsv_simple, $6::tsquery, 1 | 32))
					  ELSE ts_rank_cd(n.tsv_en, $5::tsquery, 1 | 32)
				 END) * (0.20 + 0.80 * GREATEST(
					CASE WHEN cardinality($10::text[]) > 0
						 THEN (SELECT count(*)::double precision / cardinality($10::text[])
						       FROM unnest($10::text[]) AS qt
						       WHERE n.tsv_en @@ qt::tsquery)
						 ELSE 0.0
					END,
					CASE WHEN cardinality($11::text[]) > 0
						 THEN (SELECT count(*)::double precision / cardinality($11::text[])
						       FROM unnest($11::text[]) AS qt
						       WHERE n.tsv_simple @@ qt::tsquery)
						 ELSE 0.0
					END
				 ))
				+ CASE WHEN ($7 <> '' AND n.tsv_en @@ $7::tsquery)
				         OR ($8 <> '' AND n.tsv_simple @@ $8::tsquery)
					   THEN 0.25 ELSE 0.0
				  END
				+ CASE WHEN cardinality($10::text[]) >= 2 AND $9 <> '' AND n.tsv_en @@ $9::tsquery
					   THEN 0.15 ELSE 0.0
				  END
		       )::double precision AS score
		FROM notes n
		WHERE ($1 = '' OR n.project = $1)
		  AND ($2 = '' OR n.project <> $2)
		  AND ($3 = '' OR n.note_type = $3)
		  AND ($4 = '' OR $4 = ANY(n.tags))
		  AND (
			($5 <> '' AND n.tsv_en @@ $5::tsquery)
			OR ($6 <> '' AND n.tsv_simple @@ $6::tsquery)
		  )
		ORDER BY score DESC, n.id ASC
		LIMIT $12`,
		q.Project, q.ExcludeNoteProject, q.Type, q.Tag,
		lq.orEn, lq.orSimple, lq.andEn, lq.andSimple, lq.phraseEn, lq.termsEn, lq.termsSimple, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func (s *Store) searchFTSGitHub(ctx context.Context, lq *lexicalQuery, q *SearchQuery, state string, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'github'::text, g.id, ''::text, g.project, g.kind, g.state,
		       g.title, (g.repo_full_name || '#' || g.number || ' [' || g.state || ']'),
		       ''::text, g.milestone_title,
		       CASE WHEN g.body <> '' THEN g.body ELSE g.title END,
		       g.url, g.github_updated_at,
		       (
				(CASE WHEN $6 <> ''
					  THEN 0.5 * (ts_rank_cd(g.tsv_en, $5::tsquery, 1 | 32) + ts_rank_cd(g.tsv_simple, $6::tsquery, 1 | 32))
					  ELSE ts_rank_cd(g.tsv_en, $5::tsquery, 1 | 32)
				 END) * (0.20 + 0.80 * GREATEST(
					CASE WHEN cardinality($10::text[]) > 0
						 THEN (SELECT count(*)::double precision / cardinality($10::text[])
						       FROM unnest($10::text[]) AS qt
						       WHERE g.tsv_en @@ qt::tsquery)
						 ELSE 0.0
					END,
					CASE WHEN cardinality($11::text[]) > 0
						 THEN (SELECT count(*)::double precision / cardinality($11::text[])
						       FROM unnest($11::text[]) AS qt
						       WHERE g.tsv_simple @@ qt::tsquery)
						 ELSE 0.0
					END
				 ))
				+ CASE WHEN ($7 <> '' AND g.tsv_en @@ $7::tsquery)
				         OR ($8 <> '' AND g.tsv_simple @@ $8::tsquery)
					   THEN 0.25 ELSE 0.0
				  END
				+ CASE WHEN cardinality($10::text[]) >= 2 AND $9 <> '' AND g.tsv_en @@ $9::tsquery
					   THEN 0.15 ELSE 0.0
				  END
		       )::double precision AS score
		FROM github_items g
		WHERE ($1 = '' OR g.project = $1 OR g.owner = $1 OR EXISTS (
				SELECT 1 FROM project_repos pr
				WHERE pr.project = $1 AND pr.repo_full_name = g.repo_full_name
		      ))
		  AND ($2 = '' OR g.kind = $2)
		  AND ($3 = '' OR $3 = ANY(g.labels))
		  AND ($4 = '' OR lower(g.state) = $4)
		  AND (
			($5 <> '' AND g.tsv_en @@ $5::tsquery)
			OR ($6 <> '' AND g.tsv_simple @@ $6::tsquery)
		  )
		ORDER BY score DESC, g.id ASC
		LIMIT $12`,
		q.Project, q.Type, q.Tag, state,
		lq.orEn, lq.orSimple, lq.andEn, lq.andSimple, lq.phraseEn, lq.termsEn, lq.termsSimple, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func (s *Store) searchFTSLearning(ctx context.Context, lq *lexicalQuery, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'learning'::text, l.id, ''::text, l.project, l.category, l.status,
		       l.title, ''::text, ''::text, l.evidence, l.content, ''::text, l.updated_at,
		       (
				(CASE WHEN $5 <> ''
					  THEN 0.5 * (ts_rank_cd(l.tsv_en, $4::tsquery, 1 | 32) + ts_rank_cd(l.tsv_simple, $5::tsquery, 1 | 32))
					  ELSE ts_rank_cd(l.tsv_en, $4::tsquery, 1 | 32)
				 END) * (0.20 + 0.80 * GREATEST(
					CASE WHEN cardinality($9::text[]) > 0
						 THEN (SELECT count(*)::double precision / cardinality($9::text[])
						       FROM unnest($9::text[]) AS qt
						       WHERE l.tsv_en @@ qt::tsquery)
						 ELSE 0.0
					END,
					CASE WHEN cardinality($10::text[]) > 0
						 THEN (SELECT count(*)::double precision / cardinality($10::text[])
						       FROM unnest($10::text[]) AS qt
						       WHERE l.tsv_simple @@ qt::tsquery)
						 ELSE 0.0
					END
				 ))
				+ CASE WHEN ($6 <> '' AND l.tsv_en @@ $6::tsquery)
				         OR ($7 <> '' AND l.tsv_simple @@ $7::tsquery)
					   THEN 0.25 ELSE 0.0
				  END
				+ CASE WHEN cardinality($9::text[]) >= 2 AND $8 <> '' AND l.tsv_en @@ $8::tsquery
					   THEN 0.15 ELSE 0.0
				  END
		       )::double precision AS score
		FROM learnings l
		WHERE l.status = 'active'
		  AND ($1 = '' OR l.project = '' OR l.project = $1)
		  AND ($2 = '' OR l.category = $2)
		  AND ($3 = '' OR $3 = ANY(l.languages))
		  AND (
			($4 <> '' AND l.tsv_en @@ $4::tsquery)
			OR ($5 <> '' AND l.tsv_simple @@ $5::tsquery)
		  )
		ORDER BY score DESC, l.id ASC
		LIMIT $11`,
		q.Project, q.Type, q.Tag,
		lq.orEn, lq.orSimple, lq.andEn, lq.andSimple, lq.phraseEn, lq.termsEn, lq.termsSimple, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func (s *Store) searchFTSResource(ctx context.Context, lq *lexicalQuery, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'resource'::text, r.id, ''::text, r.project, 'resource'::text, ''::text,
		       r.title, trim(concat_ws(' | ', nullif(r.languages_text, ''), nullif(r.topics_text, ''))),
		       ''::text, r.when_to_read,
		       CASE WHEN r.notes <> '' THEN r.when_to_read || E'\n' || r.notes ELSE r.when_to_read END,
		       r.url, r.updated_at,
		       (
				(CASE WHEN $5 <> ''
					  THEN 0.5 * (ts_rank_cd(r.tsv_en, $4::tsquery, 1 | 32) + ts_rank_cd(r.tsv_simple, $5::tsquery, 1 | 32))
					  ELSE ts_rank_cd(r.tsv_en, $4::tsquery, 1 | 32)
				 END) * (0.20 + 0.80 * GREATEST(
					CASE WHEN cardinality($9::text[]) > 0
						 THEN (SELECT count(*)::double precision / cardinality($9::text[])
						       FROM unnest($9::text[]) AS qt
						       WHERE r.tsv_en @@ qt::tsquery)
						 ELSE 0.0
					END,
					CASE WHEN cardinality($10::text[]) > 0
						 THEN (SELECT count(*)::double precision / cardinality($10::text[])
						       FROM unnest($10::text[]) AS qt
						       WHERE r.tsv_simple @@ qt::tsquery)
						 ELSE 0.0
					END
				 ))
				+ CASE WHEN ($6 <> '' AND r.tsv_en @@ $6::tsquery)
				         OR ($7 <> '' AND r.tsv_simple @@ $7::tsquery)
					   THEN 0.25 ELSE 0.0
				  END
				+ CASE WHEN cardinality($9::text[]) >= 2 AND $8 <> '' AND r.tsv_en @@ $8::tsquery
					   THEN 0.15 ELSE 0.0
				  END
		       )::double precision AS score
		FROM resources r
		WHERE ($1 = '' OR r.project = '' OR r.project = $1)
		  AND ($2 = '' OR $2 = 'resource')
		  AND ($3 = '' OR $3 = ANY(r.topics) OR $3 = ANY(r.languages))
		  AND (
			($4 <> '' AND r.tsv_en @@ $4::tsquery)
			OR ($5 <> '' AND r.tsv_simple @@ $5::tsquery)
		  )
		ORDER BY score DESC, r.id ASC
		LIMIT $11`,
		q.Project, q.Type, q.Tag,
		lq.orEn, lq.orSimple, lq.andEn, lq.andSimple, lq.phraseEn, lq.termsEn, lq.termsSimple, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func (s *Store) searchTrgm(ctx context.Context, q *SearchQuery, kinds []string, state string, limit int) ([]SearchHit, error) {
	var out []SearchHit
	for _, kind := range kinds {
		var (
			hits []SearchHit
			err  error
		)
		switch kind {
		case "doc":
			hits, err = s.searchTrgmDoc(ctx, q, limit)
		case "note":
			hits, err = s.searchTrgmNote(ctx, q, limit)
		case "github":
			hits, err = s.searchTrgmGitHub(ctx, q, state, limit)
		case "learning":
			hits, err = s.searchTrgmLearning(ctx, q, limit)
		case "resource":
			hits, err = s.searchTrgmResource(ctx, q, limit)
		default:
			continue
		}
		if err != nil {
			return nil, err
		}
		out = append(out, hits...)
	}
	return out, nil
}

func (s *Store) searchTrgmDoc(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		WITH matched AS (
			SELECT c.id, c.document_id, d.project, d.doc_type AS item_type,
			       d.title, c.heading_path, c.context_prefix, d.summary AS description, c.content AS snippet,
			       d.updated_at,
			       (0.5 * word_similarity($1, c.heading_path || ' ' || c.content) + 0.25 * word_similarity($1, c.heading_path))::double precision AS score
			FROM chunks c
			JOIN documents d ON d.id = c.document_id
			WHERE ($2 = '' OR d.project = $2)
			  AND ($3 = '' OR d.doc_type = $3)
			  AND ($4 = '' OR $4 = ANY(d.tags))
			  AND ($1 <% (c.heading_path || ' ' || c.content))
		),
		capped AS (
			SELECT *, ROW_NUMBER() OVER (PARTITION BY document_id ORDER BY score DESC, id ASC) AS doc_rn
			FROM matched
		)
		SELECT 'doc'::text, id, document_id, project, item_type, ''::text,
		       title, heading_path, context_prefix, description, snippet, ''::text, updated_at, score
		FROM capped
		WHERE doc_rn <= $5
		ORDER BY score DESC, id ASC
		LIMIT $6`, q.Text, q.Project, q.Type, q.Tag, maxChunksPerDocInPool, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func (s *Store) searchTrgmNote(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'note'::text, n.id, ''::text, n.project, n.note_type, ''::text,
		       n.name, ''::text, ''::text, n.description, n.content, ''::text, n.updated_at,
		       (0.5 * word_similarity($1, n.name || ' ' || n.description || ' ' || n.content) + 0.25 * word_similarity($1, n.name))::double precision AS score
		FROM notes n
		WHERE ($2 = '' OR n.project = $2)
		  AND ($3 = '' OR n.project <> $3)
		  AND ($4 = '' OR n.note_type = $4)
		  AND ($5 = '' OR $5 = ANY(n.tags))
		  AND ($1 <% (n.name || ' ' || n.description || ' ' || n.content))
		ORDER BY score DESC, n.id ASC
		LIMIT $6`, q.Text, q.Project, q.ExcludeNoteProject, q.Type, q.Tag, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func (s *Store) searchTrgmGitHub(ctx context.Context, q *SearchQuery, state string, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'github'::text, g.id, ''::text, g.project, g.kind, g.state,
		       g.title, (g.repo_full_name || '#' || g.number || ' [' || g.state || ']'),
		       ''::text, g.milestone_title,
		       CASE WHEN g.body <> '' THEN g.body ELSE g.title END,
		       g.url, g.github_updated_at,
		       (0.5 * word_similarity($1, g.repo_full_name || ' ' || g.title || ' ' || g.body) + 0.25 * word_similarity($1, g.title))::double precision AS score
		FROM github_items g
		WHERE ($2 = '' OR g.project = $2 OR g.owner = $2 OR EXISTS (
				SELECT 1 FROM project_repos pr
				WHERE pr.project = $2 AND pr.repo_full_name = g.repo_full_name
		      ))
		  AND ($3 = '' OR g.kind = $3)
		  AND ($4 = '' OR $4 = ANY(g.labels))
		  AND ($5 = '' OR lower(g.state) = $5)
		  AND ($1 <% (g.repo_full_name || ' ' || g.title || ' ' || g.body))
		ORDER BY score DESC, g.id ASC
		LIMIT $6`, q.Text, q.Project, q.Type, q.Tag, state, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func (s *Store) searchTrgmLearning(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'learning'::text, l.id, ''::text, l.project, l.category, l.status,
		       l.title, ''::text, ''::text, l.evidence, l.content, ''::text, l.updated_at,
		       (0.5 * word_similarity($1, l.title || ' ' || l.content) + 0.25 * word_similarity($1, l.title))::double precision AS score
		FROM learnings l
		WHERE l.status = 'active'
		  AND ($2 = '' OR l.project = '' OR l.project = $2)
		  AND ($3 = '' OR l.category = $3)
		  AND ($4 = '' OR $4 = ANY(l.languages))
		  AND ($1 <% (l.title || ' ' || l.content))
		ORDER BY score DESC, l.id ASC
		LIMIT $5`, q.Text, q.Project, q.Type, q.Tag, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func (s *Store) searchTrgmResource(ctx context.Context, q *SearchQuery, limit int) ([]SearchHit, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT 'resource'::text, r.id, ''::text, r.project, 'resource'::text, ''::text,
		       r.title, trim(concat_ws(' | ', nullif(r.languages_text, ''), nullif(r.topics_text, ''))),
		       ''::text, r.when_to_read,
		       CASE WHEN r.notes <> '' THEN r.when_to_read || E'\n' || r.notes ELSE r.when_to_read END,
		       r.url, r.updated_at,
		       (0.5 * word_similarity($1, r.title || ' ' || r.topics_text || ' ' || r.languages_text || ' ' || r.when_to_read || ' ' || r.notes) + 0.25 * word_similarity($1, r.title || ' ' || r.topics_text))::double precision AS score
		FROM resources r
		WHERE ($2 = '' OR r.project = '' OR r.project = $2)
		  AND ($3 = '' OR $3 = 'resource')
		  AND ($4 = '' OR $4 = ANY(r.topics) OR $4 = ANY(r.languages))
		  AND ($1 <% (r.title || ' ' || r.topics_text || ' ' || r.languages_text || ' ' || r.when_to_read || ' ' || r.notes))
		ORDER BY score DESC, r.id ASC
		LIMIT $5`, q.Text, q.Project, q.Type, q.Tag, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanScoreHits(rows)
}

func scanDistanceHits(rows pgx.Rows) ([]SearchHit, error) {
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

func scanScoreHits(rows pgx.Rows) ([]SearchHit, error) {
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
