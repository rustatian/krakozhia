package store

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"maps"
	"math"
	"slices"
	"strconv"
	"strings"

	"github.com/jackc/pgx/v5"
	"github.com/pgvector/pgvector-go"
)

const (
	GraphLinkBoost       = 1.08
	maxSupersedeDepth    = 6
	maxRelatedDepth      = 4
	defaultRelatedDepth  = 2
	defaultRelatedLimit  = 5
	maxRelatedLimit      = 50
	maxHitRelatedRefs    = 5
	graphBoostSeedWindow = 5
	maxSeedVectors       = 4
)

// SupersededInfo identifies the terminal superseding document and whether every hop was confirmed.
type SupersededInfo struct {
	SupersededBy string
	Confirmed    bool
}

var (
	validRecordKinds = []string{"doc", "note", "github", "learning", "resource"}
	validLinkRels    = []string{
		"supersedes",
		"possible_supersedes",
		"related_to",
		"implements",
		"evidenced_by",
		"derived_from",
	}
)

// RelatedRef describes a compact 1-hop graph edge attached to a SearchHit.
type RelatedRef struct {
	Kind      string `json:"kind"`
	ID        string `json:"id"`
	Relation  string `json:"relation"`
	Direction string `json:"direction"`
	Title     string `json:"title,omitempty"`
	Note      string `json:"note,omitempty"`
}

// RelatedRecord is one graph-linked or semantically similar neighbor returned by FindRelated.
type RelatedRecord struct {
	Kind      string   `json:"kind"`
	ID        string   `json:"id"`
	Project   string   `json:"project,omitempty"`
	Type      string   `json:"type,omitempty"`
	State     string   `json:"state,omitempty"`
	Title     string   `json:"title"`
	Relation  string   `json:"relation,omitempty"`
	Direction string   `json:"direction,omitempty"`
	Depth     int      `json:"depth,omitzero"`
	Note      string   `json:"note,omitempty"`
	Distance  *float64 `json:"distance,omitempty"`
	URL       string   `json:"url,omitempty"`
}

// RelatedResult combines multi-hop explicit graph links and semantic nearest neighbors for a record.
type RelatedResult struct {
	Kind              string          `json:"kind"`
	ID                string          `json:"id"`
	GraphLinks        []RelatedRecord `json:"graph_links"`
	SemanticNeighbors []RelatedRecord `json:"semantic_neighbors"`
}

type recordMeta struct {
	Project string
	Type    string
	State   string
	Title   string
	URL     string
}

type graphEdge struct {
	PeerKind  string
	PeerID    string
	Relation  string
	Direction string
	Title     string
	Note      string
}

// ValidateRecordLink verifies record kinds, typed relation name, non-empty IDs, and non-self endpoints.
func ValidateRecordLink(link RecordLink) error {
	srcKind := strings.TrimSpace(link.SourceKind)
	srcID := strings.TrimSpace(link.SourceID)
	dstKind := strings.TrimSpace(link.TargetKind)
	dstID := strings.TrimSpace(link.TargetID)
	rel := strings.TrimSpace(link.Relation)

	if srcID == "" || dstID == "" {
		return fmt.Errorf("%w: source_id and target_id are required", ErrInvalidInput)
	}
	if !slices.Contains(validRecordKinds, srcKind) {
		return fmt.Errorf("%w: invalid source_kind %q", ErrInvalidInput, link.SourceKind)
	}
	if !slices.Contains(validRecordKinds, dstKind) {
		return fmt.Errorf("%w: invalid target_kind %q", ErrInvalidInput, link.TargetKind)
	}
	if !slices.Contains(validLinkRels, rel) {
		return fmt.Errorf("%w: invalid relation %q", ErrInvalidInput, link.Relation)
	}
	if srcKind == dstKind && srcID == dstID {
		return fmt.Errorf("%w: record link cannot point to itself (%s:%s)", ErrInvalidInput, srcKind, srcID)
	}
	switch strings.ToLower(strings.TrimSpace(link.Source)) {
	case "", "manual", "auto":
	default:
		return fmt.Errorf("%w: invalid record link source %q", ErrInvalidInput, link.Source)
	}
	return nil
}

func normalizeLinkSource(raw string) string {
	if strings.EqualFold(strings.TrimSpace(raw), "auto") {
		return "auto"
	}
	return "manual"
}

// deleteRecordLinksTx deletes all incoming and outgoing record_links referencing kind and any of ids.
func deleteRecordLinksTx(ctx context.Context, tx pgx.Tx, kind string, ids ...string) error {
	if len(ids) == 0 {
		return nil
	}
	_, err := tx.Exec(ctx, `
		DELETE FROM record_links
		WHERE (source_kind = $1 AND source_id = ANY($2::text[]))
		   OR (target_kind = $1 AND target_id = ANY($2::text[]))`, kind, ids)
	return err
}

// repointRecordLinksTx moves incoming and outgoing record_links from oldID to newID for kind,
// preserving manual provenance and notes on colliding links and dropping self-links.
func repointRecordLinksTx(ctx context.Context, tx pgx.Tx, kind, oldID, newID string) error {
	if _, err := tx.Exec(ctx, `
		UPDATE record_links e
		SET source = 'manual',
		    note = CASE WHEN rl.note <> '' THEN rl.note ELSE e.note END
		FROM record_links rl
		WHERE rl.source_kind = $1 AND rl.source_id = $2 AND rl.source = 'manual'
		  AND e.source_kind = $1 AND e.source_id = $3 AND e.source <> 'manual'
		  AND e.target_kind = rl.target_kind
		  AND e.target_id = rl.target_id
		  AND e.relation = rl.relation`, kind, oldID, newID); err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `
		DELETE FROM record_links rl
		WHERE rl.source_kind = $1 AND rl.source_id = $2
		  AND (
			(rl.target_kind = $1 AND rl.target_id = $3)
			OR EXISTS (
				SELECT 1 FROM record_links e
				WHERE e.source_kind = $1 AND e.source_id = $3
				  AND e.target_kind = rl.target_kind
				  AND e.target_id = rl.target_id
				  AND e.relation = rl.relation
			)
		  )`, kind, oldID, newID); err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `UPDATE record_links SET source_id = $3 WHERE source_kind = $1 AND source_id = $2`, kind, oldID, newID); err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `
		UPDATE record_links e
		SET source = 'manual',
		    note = CASE WHEN rl.note <> '' THEN rl.note ELSE e.note END
		FROM record_links rl
		WHERE rl.target_kind = $1 AND rl.target_id = $2 AND rl.source = 'manual'
		  AND e.target_kind = $1 AND e.target_id = $3 AND e.source <> 'manual'
		  AND e.source_kind = rl.source_kind
		  AND e.source_id = rl.source_id
		  AND e.relation = rl.relation`, kind, oldID, newID); err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `
		DELETE FROM record_links rl
		WHERE rl.target_kind = $1 AND rl.target_id = $2
		  AND (
			(rl.source_kind = $1 AND rl.source_id = $3)
			OR EXISTS (
				SELECT 1 FROM record_links e
				WHERE e.target_kind = $1 AND e.target_id = $3
				  AND e.source_kind = rl.source_kind
				  AND e.source_id = rl.source_id
				  AND e.relation = rl.relation
			)
		  )`, kind, oldID, newID); err != nil {
		return err
	}
	_, err := tx.Exec(ctx, `UPDATE record_links SET target_id = $3 WHERE target_kind = $1 AND target_id = $2`, kind, oldID, newID)
	return err
}

// AddRecordLink validates and records a typed link between two knowledge records.
// Manual links and their notes are never downgraded or overwritten by auto links on conflict.
func (s *Store) AddRecordLink(ctx context.Context, link RecordLink) error {
	if err := ValidateRecordLink(link); err != nil {
		return err
	}
	source := normalizeLinkSource(link.Source)
	_, err := s.pool.Exec(ctx, `
		INSERT INTO record_links (source_kind, source_id, target_kind, target_id, relation, source, note)
		VALUES ($1, $2, $3, $4, $5, $6, $7)
		ON CONFLICT (source_kind, source_id, target_kind, target_id, relation)
		DO UPDATE SET
			note = CASE
				WHEN record_links.source = 'manual' AND EXCLUDED.source <> 'manual' THEN record_links.note
				ELSE EXCLUDED.note
			END,
			source = CASE
				WHEN record_links.source = 'manual' OR EXCLUDED.source = 'manual' THEN 'manual'
				ELSE EXCLUDED.source
			END`,
		strings.TrimSpace(link.SourceKind),
		strings.TrimSpace(link.SourceID),
		strings.TrimSpace(link.TargetKind),
		strings.TrimSpace(link.TargetID),
		strings.TrimSpace(link.Relation),
		source,
		strings.TrimSpace(link.Note),
	)
	return err
}

// ReplaceAutoRecordLinks atomically replaces auto-generated outgoing links for sourceKind:sourceID
// while preserving manual links and guarding document updates against revision drift.
func (s *Store) ReplaceAutoRecordLinks(ctx context.Context, sourceKind, sourceID string, expectedDocRev int, links []RecordLink) (bool, error) {
	sourceKind = strings.TrimSpace(sourceKind)
	sourceID = strings.TrimSpace(sourceID)
	if !slices.Contains(validRecordKinds, sourceKind) || sourceID == "" {
		return false, fmt.Errorf("%w: valid source_kind and source_id are required", ErrInvalidInput)
	}
	normalized := make([]RecordLink, len(links))
	for i := range links {
		normalized[i] = links[i]
		normalized[i].SourceKind = sourceKind
		normalized[i].SourceID = sourceID
		normalized[i].Source = "auto"
		if err := ValidateRecordLink(normalized[i]); err != nil {
			return false, err
		}
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return false, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if sourceKind == "doc" && expectedDocRev > 0 {
		var curRev int
		err := tx.QueryRow(ctx, `SELECT current_revision FROM documents WHERE id = $1 FOR NO KEY UPDATE`, sourceID).Scan(&curRev)
		if errors.Is(err, pgx.ErrNoRows) {
			return false, nil
		}
		if err != nil {
			return false, err
		}
		if curRev != expectedDocRev {
			return false, nil
		}
	}

	if _, err := tx.Exec(ctx, `
		DELETE FROM record_links
		WHERE source_kind = $1 AND source_id = $2 AND source = 'auto'`, sourceKind, sourceID); err != nil {
		return false, err
	}
	for i := range normalized {
		link := &normalized[i]
		if _, err := tx.Exec(ctx, `
			INSERT INTO record_links (source_kind, source_id, target_kind, target_id, relation, source, note)
			VALUES ($1, $2, $3, $4, $5, 'auto', $6)
			ON CONFLICT (source_kind, source_id, target_kind, target_id, relation)
			DO UPDATE SET
				note = CASE WHEN record_links.source = 'manual' THEN record_links.note ELSE EXCLUDED.note END`,
			sourceKind, sourceID,
			strings.TrimSpace(link.TargetKind),
			strings.TrimSpace(link.TargetID),
			strings.TrimSpace(link.Relation),
			strings.TrimSpace(link.Note),
		); err != nil {
			return false, err
		}
	}
	if err := tx.Commit(ctx); err != nil {
		return false, err
	}
	return true, nil
}

// ListSupersededDocs resolves multi-hop supersede chains (up to 6 hops, cycle-guarded)
// and returns a map of superseded document ID to the newest terminal superseding document ID.
func (s *Store) ListSupersededDocs(ctx context.Context, docIDs []string) (map[string]string, error) {
	detailed, err := s.ListSupersededDocsDetailed(ctx, docIDs)
	if err != nil {
		return nil, err
	}
	out := make(map[string]string, len(detailed))
	for id, info := range detailed {
		out[id] = info.SupersededBy
	}
	return out, nil
}

// ListSupersededDocsDetailed resolves multi-hop supersede chains (up to 6 hops, cycle-guarded),
// prioritizing confirmed supersedes chains over speculative possible_supersedes chains.
func (s *Store) ListSupersededDocsDetailed(ctx context.Context, docIDs []string) (map[string]SupersededInfo, error) {
	out := map[string]SupersededInfo{}
	if len(docIDs) == 0 {
		return out, nil
	}
	rows, err := s.pool.Query(ctx, `
		WITH RECURSIVE chain AS (
			SELECT
				rl.target_id AS origin_id,
				rl.source_id AS current_id,
				1 AS depth,
				(rl.relation = 'supersedes') AS is_confirmed,
				ARRAY[rl.target_id, rl.source_id] AS visited,
				rl.created_at,
				rl.id
			FROM record_links rl
			WHERE rl.target_kind = 'doc'
			  AND rl.source_kind = 'doc'
			  AND rl.relation IN ('possible_supersedes', 'supersedes')
			  AND rl.target_id = ANY($1)
			UNION ALL
			SELECT
				c.origin_id,
				rl.source_id AS current_id,
				c.depth + 1,
				(c.is_confirmed AND rl.relation = 'supersedes') AS is_confirmed,
				c.visited || rl.source_id,
				rl.created_at,
				rl.id
			FROM chain c
			JOIN record_links rl
			  ON rl.target_kind = 'doc'
			 AND rl.source_kind = 'doc'
			 AND rl.relation IN ('possible_supersedes', 'supersedes')
			 AND rl.target_id = c.current_id
			WHERE c.depth < $2
			  AND NOT (rl.source_id = ANY(c.visited))
		)
		SELECT DISTINCT ON (origin_id) origin_id, current_id, is_confirmed
		FROM chain
		ORDER BY origin_id, is_confirmed DESC, depth DESC, created_at DESC, id DESC`, docIDs, maxSupersedeDepth)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var targetID, sourceID string
		var confirmed bool
		if err := rows.Scan(&targetID, &sourceID, &confirmed); err != nil {
			return nil, err
		}
		out[targetID] = SupersededInfo{
			SupersededBy: sourceID,
			Confirmed:    confirmed,
		}
	}
	return out, rows.Err()
}

// ListRecordLinks returns advisory links pointing to targetKind and targetID.
func (s *Store) ListRecordLinks(ctx context.Context, targetKind, targetID string) ([]RecordLink, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT id, source_kind, source_id, target_kind, target_id, relation, source, note, created_at
		FROM record_links
		WHERE target_kind = $1 AND target_id = $2
		ORDER BY created_at DESC, id DESC`, targetKind, targetID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []RecordLink
	for rows.Next() {
		var l RecordLink
		if err := rows.Scan(&l.ID, &l.SourceKind, &l.SourceID, &l.TargetKind, &l.TargetID, &l.Relation, &l.Source, &l.Note, &l.CreatedAt); err != nil {
			return nil, err
		}
		out = append(out, l)
	}
	return out, rows.Err()
}

// FindSimilarProjectDocuments returns up to limit peer documents in the same project ordered by
// MaxSim semantic chunk proximity to representative chunks of docID, backfilling remaining slots with recent project documents.
func (s *Store) FindSimilarProjectDocuments(ctx context.Context, docID, project string, limit int) ([]Document, error) {
	if limit <= 0 {
		limit = 12
	}
	resolved, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return nil, err
	}
	seedVecs, err := s.loadSeedVectorsAndCheckExists(ctx, "doc", docID)
	if err != nil && !errors.Is(err, ErrNotFound) {
		return nil, err
	}

	out := make([]Document, 0, limit)
	seen := map[string]bool{docID: true}
	if len(seedVecs) > 0 {
		type docMatch struct {
			doc  Document
			dist float64
		}
		byID := map[string]*docMatch{}
		rawLimit := max(limit*10, 80)
		for _, sv := range seedVecs {
			rows, err := s.pool.Query(ctx, `
				WITH raw_chunks AS MATERIALIZED (
					SELECT c.document_id, (c.embedding <=> $3) AS distance
					FROM chunks c
					JOIN documents d ON d.id = c.document_id
					WHERE d.project = $1
					  AND d.id <> $2
					  AND c.embedding IS NOT NULL
					ORDER BY (c.embedding <=> $3) ASC
					LIMIT $4
				)
				SELECT DISTINCT ON (d.id)
				       d.id, d.project, d.name, d.doc_type, d.title, d.summary, d.tags,
				       d.current_revision, d.current_revision, '', d.source_agent, d.created_at, d.updated_at,
				       rc.distance
				FROM raw_chunks rc
				JOIN documents d ON d.id = rc.document_id
				ORDER BY d.id, rc.distance ASC`, resolved, docID, pgvector.NewVector(sv), rawLimit)
			if err != nil {
				return nil, err
			}
			for rows.Next() {
				var d Document
				var dist float64
				if err := rows.Scan(
					&d.ID, &d.Project, &d.Name, &d.DocType, &d.Title, &d.Summary, &d.Tags,
					&d.CurrentRevision, &d.Revision, &d.ContentMD, &d.SourceAgent, &d.CreatedAt, &d.UpdatedAt, &dist); err != nil {
					rows.Close()
					return nil, err
				}
				if prev, ok := byID[d.ID]; !ok || dist < prev.dist {
					byID[d.ID] = &docMatch{doc: d, dist: dist}
				}
			}
			if err := rows.Err(); err != nil {
				rows.Close()
				return nil, err
			}
			rows.Close()
		}

		ranked := slices.Collect(maps.Values(byID))
		slices.SortFunc(ranked, func(a, b *docMatch) int {
			return cmp.Or(
				cmp.Compare(a.dist, b.dist),
				b.doc.UpdatedAt.Compare(a.doc.UpdatedAt),
				strings.Compare(a.doc.ID, b.doc.ID),
			)
		})
		for _, m := range ranked {
			seen[m.doc.ID] = true
			out = append(out, m.doc)
			if len(out) >= limit {
				break
			}
		}
	}

	if len(out) >= limit {
		return out, nil
	}
	recent, err := s.ListDocuments(ctx, resolved, "", limit+len(seen))
	if err != nil {
		return nil, err
	}
	for i := range recent {
		d := &recent[i]
		if seen[d.ID] {
			continue
		}
		seen[d.ID] = true
		out = append(out, *d)
		if len(out) >= limit {
			break
		}
	}
	return out, nil
}

// FindRelated returns multi-hop explicit graph links and semantic nearest neighbors for a knowledge record.
func (s *Store) FindRelated(ctx context.Context, kind, id string, depth, limit int) (RelatedResult, error) {
	kind = strings.ToLower(strings.TrimSpace(kind))
	id = strings.TrimSpace(id)
	if !slices.Contains(validRecordKinds, kind) {
		return RelatedResult{}, fmt.Errorf("%w: kind must be one of doc, note, github, learning, or resource", ErrInvalidInput)
	}
	if id == "" {
		return RelatedResult{}, fmt.Errorf("%w: id is required", ErrInvalidInput)
	}
	if depth <= 0 {
		depth = defaultRelatedDepth
	}
	depth = min(depth, maxRelatedDepth)
	if limit <= 0 {
		limit = defaultRelatedLimit
	}
	limit = min(limit, maxRelatedLimit)

	if kind == "doc" {
		if base, _, ok := strings.Cut(id, "#"); ok {
			id = base
		}
		resolved, err := resolveDocumentIDTx(ctx, s.pool, id)
		if err != nil {
			return RelatedResult{}, err
		}
		id = resolved
	}

	seedVecs, err := s.loadSeedVectorsAndCheckExists(ctx, kind, id)
	if err != nil {
		return RelatedResult{}, err
	}

	graphLinks, err := s.traverseGraphLinks(ctx, kind, id, depth)
	if err != nil {
		return RelatedResult{}, err
	}
	structural, err := s.loadStructuralLinks(ctx, kind, id)
	if err != nil {
		return RelatedResult{}, err
	}

	seen := map[string]bool{kind + ":" + id: true}
	combined := make([]RelatedRecord, 0, len(graphLinks)+len(structural))
	for i := range graphLinks {
		r := &graphLinks[i]
		key := r.Kind + ":" + r.ID
		if seen[key] {
			continue
		}
		seen[key] = true
		combined = append(combined, *r)
	}
	for i := range structural {
		r := &structural[i]
		key := r.Kind + ":" + r.ID
		if seen[key] {
			continue
		}
		seen[key] = true
		combined = append(combined, *r)
	}

	if err := s.enrichRelatedRecords(ctx, combined); err != nil {
		return RelatedResult{}, err
	}
	slices.SortFunc(combined, func(a, b RelatedRecord) int {
		if c := cmp.Compare(a.Depth, b.Depth); c != 0 {
			return c
		}
		if c := strings.Compare(a.Relation, b.Relation); c != 0 {
			return c
		}
		return strings.Compare(a.ID, b.ID)
	})

	excludeKeys := slices.Collect(maps.Keys(seen))
	semantic, err := s.findSemanticNeighbors(ctx, seedVecs, excludeKeys, limit)
	if err != nil {
		return RelatedResult{}, err
	}
	if semantic == nil {
		semantic = []RelatedRecord{}
	}

	return RelatedResult{
		Kind:              kind,
		ID:                id,
		GraphLinks:        combined,
		SemanticNeighbors: semantic,
	}, nil
}

func (s *Store) loadSeedVectorsAndCheckExists(ctx context.Context, kind, id string) ([][]float32, error) {
	switch kind {
	case "doc":
		var exists bool
		if err := s.pool.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM documents WHERE id = $1)`, id).Scan(&exists); err != nil {
			return nil, err
		}
		if !exists {
			return nil, ErrNotFound
		}
		rows, err := s.pool.Query(ctx, `SELECT embedding FROM chunks WHERE document_id = $1 AND embedding IS NOT NULL ORDER BY section_index ASC`, id)
		if err != nil {
			return nil, err
		}
		defer rows.Close()
		var vecs [][]float32
		for rows.Next() {
			var v pgvector.Vector
			if err := rows.Scan(&v); err != nil {
				return nil, err
			}
			vecs = append(vecs, v.Slice())
		}
		if err := rows.Err(); err != nil {
			return nil, err
		}
		return selectRepresentativeVectors(vecs, maxSeedVectors), nil
	case "note":
		return s.loadSingleSeedVector(ctx, "notes", id)
	case "github":
		return s.loadSingleSeedVector(ctx, "github_items", id)
	case "learning":
		return s.loadSingleSeedVector(ctx, "learnings", id)
	case "resource":
		return s.loadSingleSeedVector(ctx, "resources", id)
	default:
		return nil, ErrInvalidInput
	}
}

func (s *Store) loadSingleSeedVector(ctx context.Context, table, id string) ([][]float32, error) {
	var v *pgvector.Vector
	err := s.pool.QueryRow(ctx, `SELECT embedding FROM `+table+` WHERE id = $1`, id).Scan(&v)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil || v == nil {
		return nil, err
	}
	return [][]float32{v.Slice()}, nil
}

func (s *Store) traverseGraphLinks(ctx context.Context, kind, id string, maxDepth int) ([]RelatedRecord, error) {
	rows, err := s.pool.Query(ctx, `
		WITH RECURSIVE walk AS (
			SELECT
				rl.target_kind AS node_kind,
				rl.target_id AS node_id,
				rl.relation,
				'outgoing'::text AS direction,
				rl.note,
				1 AS depth,
				ARRAY[$1 || ':' || $2, rl.target_kind || ':' || rl.target_id] AS visited
			FROM record_links rl
			WHERE rl.source_kind = $1 AND rl.source_id = $2
			UNION ALL
			SELECT
				rl.source_kind AS node_kind,
				rl.source_id AS node_id,
				rl.relation,
				'incoming'::text AS direction,
				rl.note,
				1 AS depth,
				ARRAY[$1 || ':' || $2, rl.source_kind || ':' || rl.source_id] AS visited
			FROM record_links rl
			WHERE rl.target_kind = $1 AND rl.target_id = $2
			UNION ALL
			SELECT
				e.next_kind AS node_kind,
				e.next_id AS node_id,
				e.relation,
				e.direction,
				e.note,
				w.depth + 1 AS depth,
				w.visited || (e.next_kind || ':' || e.next_id) AS visited
			FROM walk w
			JOIN LATERAL (
				SELECT rl.target_kind AS next_kind, rl.target_id AS next_id, rl.relation, 'outgoing'::text AS direction, rl.note
				FROM record_links rl
				WHERE rl.source_kind = w.node_kind AND rl.source_id = w.node_id
				UNION ALL
				SELECT rl.source_kind AS next_kind, rl.source_id AS next_id, rl.relation, 'incoming'::text AS direction, rl.note
				FROM record_links rl
				WHERE rl.target_kind = w.node_kind AND rl.target_id = w.node_id
			) e ON TRUE
			WHERE w.depth < $3
			  AND NOT ((e.next_kind || ':' || e.next_id) = ANY(w.visited))
		)
		SELECT DISTINCT ON (node_kind, node_id) node_kind, node_id, relation, direction, note, depth
		FROM walk
		ORDER BY node_kind, node_id, depth ASC, relation ASC, direction ASC, note ASC`, kind, id, maxDepth)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []RelatedRecord
	for rows.Next() {
		var r RelatedRecord
		if err := rows.Scan(&r.Kind, &r.ID, &r.Relation, &r.Direction, &r.Note, &r.Depth); err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

func (s *Store) loadStructuralLinks(ctx context.Context, kind, id string) ([]RelatedRecord, error) {
	switch kind {
	case "doc":
		rows, err := s.pool.Query(ctx, `
			SELECT id, project, suite, metric, value, unit, status
			FROM benchmarks
			WHERE document_id = $1
			ORDER BY recorded_at DESC, id DESC
			LIMIT 20`, id)
		if err != nil {
			return nil, err
		}
		defer rows.Close()
		var out []RelatedRecord
		for rows.Next() {
			var bID int64
			var proj, suite, metric, unit, status string
			var val float64
			if err := rows.Scan(&bID, &proj, &suite, &metric, &val, &unit, &status); err != nil {
				return nil, err
			}
			out = append(out, RelatedRecord{
				Kind:      "benchmark",
				ID:        strconv.FormatInt(bID, 10),
				Project:   proj,
				Type:      status,
				Title:     fmt.Sprintf("%s/%s: %g %s [%s]", suite, metric, val, unit, status),
				Relation:  "evidenced_by",
				Direction: "incoming",
				Depth:     1,
			})
		}
		return out, rows.Err()
	case "github":
		var repo string
		var num int
		var parentNum *int
		err := s.pool.QueryRow(ctx, `
			SELECT repo_full_name, number, parent_number
			FROM github_items
			WHERE id = $1`, id).Scan(&repo, &num, &parentNum)
		if err != nil {
			return nil, err
		}
		var out []RelatedRecord
		if parentNum != nil {
			rows, err := s.pool.Query(ctx, `
				SELECT id, project, kind, state, title, url
				FROM github_items
				WHERE repo_full_name = $1 AND number = $2 AND id <> $3`, repo, *parentNum, id)
			if err != nil {
				return nil, err
			}
			for rows.Next() {
				var r RelatedRecord
				r.Kind = "github"
				r.Relation = "parent_of"
				r.Direction = "incoming"
				r.Depth = 1
				if err := rows.Scan(&r.ID, &r.Project, &r.Type, &r.State, &r.Title, &r.URL); err != nil {
					rows.Close()
					return nil, err
				}
				out = append(out, r)
			}
			if err := rows.Err(); err != nil {
				rows.Close()
				return nil, err
			}
			rows.Close()
		}
		rows, err := s.pool.Query(ctx, `
			SELECT id, project, kind, state, title, url
			FROM github_items
			WHERE repo_full_name = $1 AND parent_number = $2 AND id <> $3
			ORDER BY number ASC
			LIMIT 20`, repo, num, id)
		if err != nil {
			return nil, err
		}
		defer rows.Close()
		for rows.Next() {
			var r RelatedRecord
			r.Kind = "github"
			r.Relation = "sub_issue_of"
			r.Direction = "incoming"
			r.Depth = 1
			if err := rows.Scan(&r.ID, &r.Project, &r.Type, &r.State, &r.Title, &r.URL); err != nil {
				return nil, err
			}
			out = append(out, r)
		}
		return out, rows.Err()
	default:
		return nil, nil
	}
}

func (s *Store) findSemanticNeighbors(ctx context.Context, seedVecs [][]float32, excludeKeys []string, limit int) ([]RelatedRecord, error) {
	if len(seedVecs) == 0 || limit <= 0 {
		return nil, nil
	}
	rawDocLimit := max(limit*8, 40)
	byKey := map[string]RelatedRecord{}

	for _, vec := range seedVecs {
		if len(vec) == 0 {
			continue
		}
		qv := pgvector.NewVector(vec)
		rows, err := s.pool.Query(ctx, `
			WITH raw_doc_chunks AS MATERIALIZED (
				SELECT c.document_id, (c.embedding <=> $1) AS distance
				FROM chunks c
				WHERE c.embedding IS NOT NULL
				  AND NOT (('doc:' || c.document_id) = ANY($2::text[]))
				ORDER BY (c.embedding <=> $1) ASC
				LIMIT $4
			),
			doc_neighbors AS (
				SELECT DISTINCT ON (d.id)
				       'doc'::text AS kind, d.id, d.project, d.doc_type AS item_type, ''::text AS item_state,
				       d.title, ''::text AS url, rc.distance
				FROM raw_doc_chunks rc
				JOIN documents d ON d.id = rc.document_id
				ORDER BY d.id, rc.distance ASC
			)
			SELECT kind, id, project, item_type, item_state, title, url, distance
			FROM (
				(SELECT kind, id, project, item_type, item_state, title, url, distance
				 FROM doc_neighbors
				 ORDER BY distance ASC, id ASC
				 LIMIT $3)
				UNION ALL
				(SELECT 'note'::text AS kind, n.id, n.project, n.note_type AS item_type, ''::text AS item_state,
				        n.name AS title, ''::text AS url, (n.embedding <=> $1) AS distance
				 FROM notes n
				 WHERE n.embedding IS NOT NULL
				   AND NOT (('note:' || n.id) = ANY($2::text[]))
				 ORDER BY (n.embedding <=> $1) ASC
				 LIMIT $3)
				UNION ALL
				(SELECT 'github'::text AS kind, g.id, g.project, g.kind AS item_type, g.state AS item_state,
				        g.title, g.url, (g.embedding <=> $1) AS distance
				 FROM github_items g
				 WHERE g.embedding IS NOT NULL
				   AND NOT (('github:' || g.id) = ANY($2::text[]))
				 ORDER BY (g.embedding <=> $1) ASC
				 LIMIT $3)
				UNION ALL
				(SELECT 'learning'::text AS kind, l.id, l.project, l.category AS item_type, l.status AS item_state,
				        l.title, ''::text AS url, (l.embedding <=> $1) AS distance
				 FROM learnings l
				 WHERE l.status = 'active'
				   AND l.embedding IS NOT NULL
				   AND NOT (('learning:' || l.id) = ANY($2::text[]))
				 ORDER BY (l.embedding <=> $1) ASC
				 LIMIT $3)
				UNION ALL
				(SELECT 'resource'::text AS kind, r.id, r.project, 'resource'::text AS item_type, ''::text AS item_state,
				        r.title, r.url, (r.embedding <=> $1) AS distance
				 FROM resources r
				 WHERE r.embedding IS NOT NULL
				   AND NOT (('resource:' || r.id) = ANY($2::text[]))
				 ORDER BY (r.embedding <=> $1) ASC
				 LIMIT $3)
			) AS neighbors
			ORDER BY distance ASC, id ASC
			LIMIT $3`, qv, excludeKeys, limit, rawDocLimit)
		if err != nil {
			return nil, err
		}
		for rows.Next() {
			var r RelatedRecord
			var dist float64
			if err := rows.Scan(&r.Kind, &r.ID, &r.Project, &r.Type, &r.State, &r.Title, &r.URL, &dist); err != nil {
				rows.Close()
				return nil, err
			}
			r.Distance = new(dist)
			key := r.Kind + ":" + r.ID
			if prev, ok := byKey[key]; !ok || (prev.Distance != nil && dist < *prev.Distance) {
				byKey[key] = r
			}
		}
		if err := rows.Err(); err != nil {
			rows.Close()
			return nil, err
		}
		rows.Close()
	}

	out := slices.Collect(maps.Values(byKey))
	slices.SortFunc(out, func(a, b RelatedRecord) int {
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

func (s *Store) loadOneHopEdges(ctx context.Context, keys, docIDs []string) (map[string][]graphEdge, error) {
	edges := map[string][]graphEdge{}
	if len(keys) == 0 {
		return edges, nil
	}

	kinds := make([]string, 0, len(keys))
	ids := make([]string, 0, len(keys))
	keySet := make(map[string]bool, len(keys))
	for _, k := range keys {
		kind, id, ok := strings.Cut(k, ":")
		if !ok {
			continue
		}
		kinds = append(kinds, kind)
		ids = append(ids, id)
		keySet[k] = true
	}
	if len(kinds) == 0 {
		return edges, nil
	}

	rows, err := s.pool.Query(ctx, `
		WITH targets AS (
			SELECT kind, id FROM unnest($1::text[], $2::text[]) AS u(kind, id)
		)
		SELECT source_kind, source_id, target_kind, target_id, relation, note
		FROM (
			SELECT rl.source_kind, rl.source_id, rl.target_kind, rl.target_id, rl.relation, rl.note, rl.created_at, rl.id
			FROM record_links rl
			JOIN targets t ON rl.source_kind = t.kind AND rl.source_id = t.id
			UNION
			SELECT rl.source_kind, rl.source_id, rl.target_kind, rl.target_id, rl.relation, rl.note, rl.created_at, rl.id
			FROM record_links rl
			JOIN targets t ON rl.target_kind = t.kind AND rl.target_id = t.id
		) AS matched
		ORDER BY created_at DESC, id DESC`, kinds, ids)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	for rows.Next() {
		var sk, sid, tk, tid, rel, note string
		if err := rows.Scan(&sk, &sid, &tk, &tid, &rel, &note); err != nil {
			return nil, err
		}
		sKey := sk + ":" + sid
		tKey := tk + ":" + tid
		if keySet[sKey] {
			edges[sKey] = append(edges[sKey], graphEdge{
				PeerKind: tk, PeerID: tid, Relation: rel, Direction: "outgoing", Note: note,
			})
		}
		if keySet[tKey] {
			edges[tKey] = append(edges[tKey], graphEdge{
				PeerKind: sk, PeerID: sid, Relation: rel, Direction: "incoming", Note: note,
			})
		}
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}

	if len(docIDs) > 0 {
		bRows, err := s.pool.Query(ctx, `
			SELECT id, document_id, suite, metric, value, unit, status
			FROM benchmarks
			WHERE document_id = ANY($1::text[])
			ORDER BY recorded_at DESC, id DESC`, docIDs)
		if err != nil {
			return nil, err
		}
		defer bRows.Close()
		for bRows.Next() {
			var bID int64
			var docID, suite, metric, unit, status string
			var val float64
			if err := bRows.Scan(&bID, &docID, &suite, &metric, &val, &unit, &status); err != nil {
				return nil, err
			}
			edges["doc:"+docID] = append(edges["doc:"+docID], graphEdge{
				PeerKind:  "benchmark",
				PeerID:    strconv.FormatInt(bID, 10),
				Relation:  "evidenced_by",
				Direction: "incoming",
				Title:     fmt.Sprintf("%s/%s: %g %s [%s]", suite, metric, val, unit, status),
			})
		}
		if err := bRows.Err(); err != nil {
			return nil, err
		}
	}
	return edges, nil
}

func (s *Store) loadRecordMetaBatch(ctx context.Context, kindIDs map[string][]string) (map[string]recordMeta, error) {
	meta := map[string]recordMeta{}
	if ids := kindIDs["doc"]; len(ids) > 0 {
		rows, err := s.pool.Query(ctx, `SELECT id, project, doc_type, title FROM documents WHERE id = ANY($1::text[])`, ids)
		if err != nil {
			return nil, err
		}
		for rows.Next() {
			var id, proj, typ, title string
			if err := rows.Scan(&id, &proj, &typ, &title); err != nil {
				rows.Close()
				return nil, err
			}
			meta["doc:"+id] = recordMeta{Project: proj, Type: typ, Title: title}
		}
		if err := rows.Err(); err != nil {
			rows.Close()
			return nil, err
		}
		rows.Close()
	}
	if ids := kindIDs["note"]; len(ids) > 0 {
		rows, err := s.pool.Query(ctx, `SELECT id, project, note_type, name FROM notes WHERE id = ANY($1::text[])`, ids)
		if err != nil {
			return nil, err
		}
		for rows.Next() {
			var id, proj, typ, title string
			if err := rows.Scan(&id, &proj, &typ, &title); err != nil {
				rows.Close()
				return nil, err
			}
			meta["note:"+id] = recordMeta{Project: proj, Type: typ, Title: title}
		}
		if err := rows.Err(); err != nil {
			rows.Close()
			return nil, err
		}
		rows.Close()
	}
	if ids := kindIDs["github"]; len(ids) > 0 {
		rows, err := s.pool.Query(ctx, `SELECT id, project, kind, state, title, url FROM github_items WHERE id = ANY($1::text[])`, ids)
		if err != nil {
			return nil, err
		}
		for rows.Next() {
			var id, proj, typ, state, title, url string
			if err := rows.Scan(&id, &proj, &typ, &state, &title, &url); err != nil {
				rows.Close()
				return nil, err
			}
			meta["github:"+id] = recordMeta{Project: proj, Type: typ, State: state, Title: title, URL: url}
		}
		if err := rows.Err(); err != nil {
			rows.Close()
			return nil, err
		}
		rows.Close()
	}
	if ids := kindIDs["learning"]; len(ids) > 0 {
		rows, err := s.pool.Query(ctx, `SELECT id, project, category, status, title FROM learnings WHERE id = ANY($1::text[])`, ids)
		if err != nil {
			return nil, err
		}
		for rows.Next() {
			var id, proj, typ, state, title string
			if err := rows.Scan(&id, &proj, &typ, &state, &title); err != nil {
				rows.Close()
				return nil, err
			}
			meta["learning:"+id] = recordMeta{Project: proj, Type: typ, State: state, Title: title}
		}
		if err := rows.Err(); err != nil {
			rows.Close()
			return nil, err
		}
		rows.Close()
	}
	if ids := kindIDs["resource"]; len(ids) > 0 {
		rows, err := s.pool.Query(ctx, `SELECT id, project, title, url FROM resources WHERE id = ANY($1::text[])`, ids)
		if err != nil {
			return nil, err
		}
		for rows.Next() {
			var id, proj, title, rawURL string
			if err := rows.Scan(&id, &proj, &title, &rawURL); err != nil {
				rows.Close()
				return nil, err
			}
			meta["resource:"+id] = recordMeta{Project: proj, Type: "resource", Title: title, URL: rawURL}
		}
		if err := rows.Err(); err != nil {
			rows.Close()
			return nil, err
		}
		rows.Close()
	}
	return meta, nil
}

func (s *Store) enrichRelatedRecords(ctx context.Context, records []RelatedRecord) error {
	if len(records) == 0 {
		return nil
	}
	byKind := map[string][]string{}
	seen := map[string]bool{}
	for i := range records {
		r := &records[i]
		if r.Title != "" || r.Kind == "benchmark" {
			continue
		}
		key := r.Kind + ":" + r.ID
		if seen[key] {
			continue
		}
		seen[key] = true
		byKind[r.Kind] = append(byKind[r.Kind], r.ID)
	}
	meta, err := s.loadRecordMetaBatch(ctx, byKind)
	if err != nil {
		return err
	}
	for i := range records {
		m, ok := meta[records[i].Kind+":"+records[i].ID]
		if !ok {
			continue
		}
		records[i].Project = cmp.Or(records[i].Project, m.Project)
		records[i].Type = cmp.Or(records[i].Type, m.Type)
		records[i].State = cmp.Or(records[i].State, m.State)
		records[i].Title = cmp.Or(records[i].Title, m.Title)
		records[i].URL = cmp.Or(records[i].URL, m.URL)
	}
	return nil
}

func searchHitRecordKey(h *SearchHit) string {
	if h.Kind == "doc" && h.DocumentID != "" {
		return "doc:" + h.DocumentID
	}
	return h.Kind + ":" + h.ID
}

// selectRepresentativeVectors picks up to maxCount diverse unit-normalized chunk vectors
// using farthest-point sampling starting from section 0 so multi-topic documents avoid centroid dilution.
func selectRepresentativeVectors(vecs [][]float32, maxCount int) [][]float32 {
	if len(vecs) == 0 || maxCount <= 0 {
		return nil
	}
	var unique [][]float32
	for _, raw := range vecs {
		normed := normalizeVector(raw)
		if len(normed) == 0 {
			continue
		}
		if slices.ContainsFunc(unique, func(u []float32) bool {
			return unitCosineDistance(normed, u) < 1e-6
		}) {
			continue
		}
		unique = append(unique, normed)
	}
	if len(unique) <= maxCount {
		return unique
	}

	selected := make([][]float32, 0, maxCount)
	used := make([]bool, len(unique))
	selected = append(selected, unique[0])
	used[0] = true

	for len(selected) < maxCount {
		bestIdx := -1
		bestMinDist := -1.0
		for i, cand := range unique {
			if used[i] {
				continue
			}
			minDist := 2.0
			for _, sel := range selected {
				minDist = min(minDist, unitCosineDistance(cand, sel))
			}
			if minDist > bestMinDist {
				bestMinDist = minDist
				bestIdx = i
			}
		}
		if bestIdx < 0 {
			break
		}
		used[bestIdx] = true
		selected = append(selected, unique[bestIdx])
	}
	return selected
}

func normalizeVector(v []float32) []float32 {
	if len(v) == 0 {
		return nil
	}
	var normSq float64
	for _, x := range v {
		f := float64(x)
		normSq += f * f
	}
	if normSq == 0 {
		return nil
	}
	inv := 1.0 / math.Sqrt(normSq)
	out := make([]float32, len(v))
	for i, x := range v {
		out[i] = float32(float64(x) * inv)
	}
	return out
}

func unitCosineDistance(a, b []float32) float64 {
	if len(a) == 0 || len(a) != len(b) {
		return 1.0
	}
	var dot float64
	for i := range a {
		dot += float64(a[i]) * float64(b[i])
	}
	return 1.0 - dot
}
