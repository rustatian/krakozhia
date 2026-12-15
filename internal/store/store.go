package store

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/pgvector/pgvector-go"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/secrets"
)

// ErrNotFound is returned when a requested record does not exist.
var ErrNotFound = errors.New("not found")

// ErrInvalidInput is returned when caller-supplied parameters violate domain constraints.
var ErrInvalidInput = errors.New("invalid input")

// ErrConflict is returned when an optimistic concurrency check fails.
var ErrConflict = errors.New("conflict")

// ChunkInput holds one document section and its optional embedding vector.
type ChunkInput struct {
	Section   chunk.Section
	Embedding []float32
}

// SaveDocumentInput specifies a document save request.
type SaveDocumentInput struct {
	Project          string
	Name             string
	DocType          string
	Title            string
	Summary          string
	Tags             []string
	Content          string
	SourceAgent      string
	UpdatedAt        *time.Time
	ExpectedRevision *int
	SkipEnrichDoc    bool
	SkipRefreshBrief bool
	Chunks           []ChunkInput
}

// SaveDocumentResult summarizes a saved document revision.
type SaveDocumentResult struct {
	ID         string `json:"id"`
	Revision   int    `json:"revision"`
	ChunkCount int    `json:"chunk_count"`
	Unchanged  bool   `json:"unchanged"`
}

// Document represents a stored document and its requested revision body.
type Document struct {
	ID              string    `json:"id"`
	Project         string    `json:"project"`
	Name            string    `json:"name"`
	DocType         string    `json:"doc_type"`
	Title           string    `json:"title"`
	Summary         string    `json:"summary"`
	Tags            []string  `json:"tags"`
	CurrentRevision int       `json:"current_revision"`
	Revision        int       `json:"revision"`
	ContentMD       string    `json:"content_md"`
	SourceAgent     string    `json:"source_agent"`
	CreatedAt       time.Time `json:"created_at"`
	UpdatedAt       time.Time `json:"updated_at"`
}

// Chunk holds one document section stored in PostgreSQL.
type Chunk struct {
	ID            string    `json:"id"`
	DocumentID    string    `json:"document_id"`
	SectionIndex  int       `json:"section_index"`
	HeadingPath   string    `json:"heading_path"`
	Content       string    `json:"content"`
	ContextPrefix string    `json:"context_prefix"`
	HasEmbedding  bool      `json:"-"`
	UpdatedAt     time.Time `json:"updated_at"`
}

// DocumentWriteState summarizes the stored revision and chunk embedding completeness for a document.
type DocumentWriteState struct {
	Exists            bool
	CurrentRevision   int
	ContentMatch      bool
	ChunkCount        int
	MissingEmbeddings int
}

// UpsertNoteInput specifies a memory note upsert request.
type UpsertNoteInput struct {
	ID          string
	Project     string
	NoteType    string
	Name        string
	Description string
	Content     string
	SourceAgent string
	UpdatedAt   *time.Time
	Embedding   []float32
}

// Note represents one stored memory note.
type Note struct {
	ID          string    `json:"id"`
	Project     string    `json:"project"`
	NoteType    string    `json:"note_type"`
	Name        string    `json:"name"`
	Description string    `json:"description"`
	Summary     string    `json:"summary"`
	Tags        []string  `json:"tags"`
	Content     string    `json:"content"`
	ContentHash string    `json:"content_hash"`
	SourceAgent string    `json:"source_agent"`
	UpdatedAt   time.Time `json:"updated_at"`
}

// RecordBenchmarkInput specifies a structured benchmark or improvement measurement.
type RecordBenchmarkInput struct {
	Project     string     `json:"project"`
	Suite       string     `json:"suite"`
	Metric      string     `json:"metric"`
	Value       float64    `json:"value"`
	Unit        string     `json:"unit"`
	BaselineID  *int64     `json:"baseline_id,omitempty"`
	DeltaPct    *float64   `json:"delta_pct,omitempty"`
	GitCommit   string     `json:"git_commit,omitempty"`
	Branch      string     `json:"branch,omitempty"`
	Environment string     `json:"environment,omitempty"`
	Status      string     `json:"status,omitempty"`
	Notes       string     `json:"notes,omitempty"`
	DocumentID  *string    `json:"document_id,omitempty"`
	SourceAgent string     `json:"source_agent,omitempty"`
	RecordedAt  *time.Time `json:"recorded_at,omitempty"`
}

// Benchmark represents one stored benchmark row.
type Benchmark struct {
	ID          int64     `json:"id"`
	Project     string    `json:"project"`
	Suite       string    `json:"suite"`
	Metric      string    `json:"metric"`
	Value       float64   `json:"value"`
	Unit        string    `json:"unit"`
	BaselineID  *int64    `json:"baseline_id,omitempty"`
	DeltaPct    *float64  `json:"delta_pct,omitempty"`
	GitCommit   string    `json:"git_commit"`
	Branch      string    `json:"branch"`
	Environment string    `json:"environment"`
	Status      string    `json:"status"`
	Notes       string    `json:"notes"`
	DocumentID  *string   `json:"document_id,omitempty"`
	SourceAgent string    `json:"source_agent"`
	RecordedAt  time.Time `json:"recorded_at"`
}

// BenchmarkFilter narrows benchmark queries.
type BenchmarkFilter struct {
	Project    string
	Suite      string
	Metric     string
	Branch     string
	GitCommit  string
	Status     string
	LatestOnly bool
	Limit      int
}

// ProjectBrief holds an auto-generated Markdown summary for a project.
type ProjectBrief struct {
	Project    string    `json:"project"`
	BriefMD    string    `json:"brief_md"`
	SourceHash string    `json:"source_hash"`
	UpdatedAt  time.Time `json:"updated_at"`
}

// RecordLink links two knowledge records with an advisory relation.
type RecordLink struct {
	ID         int64     `json:"id"`
	SourceKind string    `json:"source_kind"`
	SourceID   string    `json:"source_id"`
	TargetKind string    `json:"target_kind"`
	TargetID   string    `json:"target_id"`
	Relation   string    `json:"relation"`
	Source     string    `json:"source,omitempty"`
	Note       string    `json:"note"`
	CreatedAt  time.Time `json:"created_at"`
}

// DefaultJobLease is the lease duration granted on each enrichment job claim.
const DefaultJobLease = 2 * time.Minute

// EnrichmentJob represents one queued GPU enrichment task.
type EnrichmentJob struct {
	ID             int64      `json:"id"`
	JobType        string     `json:"job_type"`
	TargetKind     string     `json:"target_kind"`
	TargetID       string     `json:"target_id"`
	Project        string     `json:"project"`
	Status         string     `json:"status"`
	Attempts       int        `json:"attempts"`
	LastError      string     `json:"last_error"`
	LeaseOwner     string     `json:"lease_owner,omitempty"`
	LeaseExpiresAt *time.Time `json:"lease_expires_at,omitzero"`
	CreatedAt      time.Time  `json:"created_at"`
	RunAfter       time.Time  `json:"run_after"`
	UpdatedAt      time.Time  `json:"updated_at"`
}

// EnrichmentJobFilter narrows enrichment job list queries.
type EnrichmentJobFilter struct {
	Project string
	Status  string
	Limit   int
}

// ProjectSummary holds aggregate counts for one project on the Web UI index.
type ProjectSummary struct {
	Project       string    `json:"project"`
	Documents     int64     `json:"documents"`
	Notes         int64     `json:"notes"`
	ActiveJobs    int64     `json:"active_jobs"`
	FailedJobs    int64     `json:"failed_jobs"`
	HasBrief      bool      `json:"has_brief"`
	LastUpdatedAt time.Time `json:"last_updated_at"`
}

func hashContent(s string) string {
	sum := sha256.Sum256([]byte(s))
	return hex.EncodeToString(sum[:])
}

func checkSecrets(text string) error {
	if findings := secrets.Scan(text); len(findings) > 0 {
		return &secrets.FindingsError{Findings: findings}
	}
	return nil
}

func optionalVector(v []float32) any {
	if len(v) == 0 {
		return nil
	}
	return pgvector.NewVector(v)
}

type jobExecer interface {
	Exec(ctx context.Context, sql string, arguments ...any) (pgconn.CommandTag, error)
}

func enqueueJobTx(ctx context.Context, tx pgx.Tx, jobType, targetKind, targetID, project string) error {
	return enqueueJob(ctx, tx, jobType, targetKind, targetID, project)
}

func enqueueJobAtTx(ctx context.Context, tx pgx.Tx, jobType, targetKind, targetID, project string, runAfter time.Time, maxDelay time.Duration) error {
	project = strings.TrimSpace(project)
	if project == "" {
		project = inferJobProject(targetKind, targetID)
	}
	_, err := tx.Exec(ctx, `
		INSERT INTO enrichment_jobs (job_type, target_kind, target_id, project, run_after)
		VALUES ($1, $2, $3, $4, GREATEST(NOW(), LEAST(NOW() + ($6 * INTERVAL '1 millisecond'), $5)))
		ON CONFLICT (job_type, target_kind, target_id) WHERE status = 'pending'
		DO UPDATE SET
			project = EXCLUDED.project,
			run_after = EXCLUDED.run_after,
			updated_at = NOW()`, jobType, targetKind, targetID, project, runAfter.UTC(), maxDelay.Milliseconds())
	return err
}

func enqueueJob(ctx context.Context, execer jobExecer, jobType, targetKind, targetID, project string) error {
	project = strings.TrimSpace(project)
	if project == "" {
		project = inferJobProject(targetKind, targetID)
	}
	_, err := execer.Exec(ctx, `
		INSERT INTO enrichment_jobs (job_type, target_kind, target_id, project)
		VALUES ($1, $2, $3, $4)
		ON CONFLICT (job_type, target_kind, target_id) WHERE status = 'pending'
		DO NOTHING`, jobType, targetKind, targetID, project)
	return err
}

func inferJobProject(targetKind, targetID string) string {
	switch targetKind {
	case "project", "org":
		return strings.TrimSpace(targetID)
	case "doc":
		if before, _, ok := strings.Cut(targetID, "/"); ok {
			return strings.TrimSpace(before)
		}
	}
	return ""
}

// GetDocumentWriteState checks whether a document already exists with matching content and complete embeddings.
func (s *Store) GetDocumentWriteState(ctx context.Context, project, name, content string) (DocumentWriteState, error) {
	resolved, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return DocumentWriteState{}, err
	}
	id := resolved + "/" + strings.TrimSpace(name)
	wantHash := hashContent(content)

	var (
		curRev     int
		curHash    string
		chunkCount int
		missingEmb int
	)
	err = s.pool.QueryRow(ctx, `
		SELECT d.current_revision, coalesce(r.content_hash, ''),
		       count(c.id),
		       count(c.id) FILTER (WHERE c.embedding IS NULL)
		FROM documents d
		LEFT JOIN document_revisions r ON r.document_id = d.id AND r.revision = d.current_revision
		LEFT JOIN chunks c ON c.document_id = d.id
		WHERE d.id = $1
		GROUP BY d.id, d.current_revision, r.content_hash`, id).Scan(&curRev, &curHash, &chunkCount, &missingEmb)
	if errors.Is(err, pgx.ErrNoRows) {
		return DocumentWriteState{}, nil
	}
	if err != nil {
		return DocumentWriteState{}, err
	}
	return DocumentWriteState{
		Exists:            true,
		CurrentRevision:   curRev,
		ContentMatch:      curHash == wantHash,
		ChunkCount:        chunkCount,
		MissingEmbeddings: missingEmb,
	}, nil
}

// SaveDocument stores a document, creates a new revision when changed, replaces chunks, and queues enrichment.
func (s *Store) SaveDocument(ctx context.Context, in SaveDocumentInput) (SaveDocumentResult, error) {
	rawProject, err := ValidateProjectName(in.Project)
	if err != nil {
		return SaveDocumentResult{}, err
	}
	name := strings.TrimSpace(in.Name)
	docType := strings.TrimSpace(in.DocType)
	if name == "" || docType == "" {
		return SaveDocumentResult{}, fmt.Errorf("%w: project, name, and doc_type are required", ErrInvalidInput)
	}
	if strings.Contains(name, "#") {
		return SaveDocumentResult{}, fmt.Errorf("%w: document name %q cannot contain '#'", ErrInvalidInput, name)
	}
	if strings.TrimSpace(in.Content) == "" {
		return SaveDocumentResult{}, fmt.Errorf("%w: content is required", ErrInvalidInput)
	}
	if in.ExpectedRevision != nil && *in.ExpectedRevision < 0 {
		return SaveDocumentResult{}, fmt.Errorf("%w: expected_revision must be non-negative", ErrInvalidInput)
	}
	if err := checkSecrets(in.Title + "\n" + name + "\n" + in.Content); err != nil {
		return SaveDocumentResult{}, err
	}
	title := cmp.Or(strings.TrimSpace(in.Title), chunk.Title(in.Content), name)
	hash := hashContent(in.Content)

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return SaveDocumentResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	project, err := resolveProjectForWriteTx(ctx, tx, rawProject)
	if err != nil {
		return SaveDocumentResult{}, err
	}
	id := project + "/" + name

	// Serialize concurrent creates on the same document ID when no existing row is locked yet.
	if in.ExpectedRevision == nil {
		if _, err := tx.Exec(ctx, `SELECT pg_advisory_xact_lock(hashtext($1))`, "doc:"+id); err != nil {
			return SaveDocumentResult{}, err
		}
	}

	var curRev int
	var curHash string
	var curChunks int
	err = tx.QueryRow(ctx, `
		SELECT d.current_revision, coalesce(r.content_hash, ''),
		       (SELECT count(*) FROM chunks c WHERE c.document_id = d.id)
		FROM documents d
		LEFT JOIN document_revisions r ON r.document_id = d.id AND r.revision = d.current_revision
		WHERE d.id = $1
		FOR UPDATE OF d`, id).Scan(&curRev, &curHash, &curChunks)
	if err != nil && !errors.Is(err, pgx.ErrNoRows) {
		return SaveDocumentResult{}, err
	}
	if in.ExpectedRevision != nil && curRev != *in.ExpectedRevision {
		return SaveDocumentResult{}, fmt.Errorf("%w: document %s is at revision %d, expected %d", ErrConflict, id, curRev, *in.ExpectedRevision)
	}
	if err == nil && curHash == hash && curChunks > 0 {
		for _, ch := range in.Chunks {
			if len(ch.Embedding) == 0 {
				continue
			}
			chunkID := fmt.Sprintf("%s#%d", id, ch.Section.Index)
			if _, err := tx.Exec(ctx, `
				UPDATE chunks
				SET embedding = $2, updated_at = NOW()
				WHERE id = $1 AND embedding IS NULL`, chunkID, pgvector.NewVector(ch.Embedding)); err != nil {
				return SaveDocumentResult{}, err
			}
		}
		if err := tx.Commit(ctx); err != nil {
			return SaveDocumentResult{}, err
		}
		return SaveDocumentResult{ID: id, Revision: curRev, ChunkCount: curChunks, Unchanged: true}, nil
	}

	tags := in.Tags
	if tags == nil {
		tags = []string{}
	}
	updatedAt := time.Now().UTC()
	if in.UpdatedAt != nil && !in.UpdatedAt.IsZero() {
		updatedAt = in.UpdatedAt.UTC()
	}
	nextRev := curRev + 1
	if errors.Is(err, pgx.ErrNoRows) {
		nextRev = 1
		if _, err := tx.Exec(ctx, `
			INSERT INTO documents (id, project, name, doc_type, title, summary, tags, current_revision, source_agent, updated_at)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)`,
			id, project, name, docType, title, in.Summary, tags, nextRev, in.SourceAgent, updatedAt); err != nil {
			if pgErr, ok := errors.AsType[*pgconn.PgError](err); ok && pgErr.Code == "23505" && in.ExpectedRevision != nil && *in.ExpectedRevision == 0 {
				return SaveDocumentResult{}, fmt.Errorf("%w: document %s already exists", ErrConflict, id)
			}
			return SaveDocumentResult{}, err
		}
	} else {
		if _, err := tx.Exec(ctx, `
			UPDATE documents
			SET doc_type = $2,
			    title = $3,
			    summary = CASE WHEN $4 <> '' THEN $4 ELSE summary END,
			    tags = CASE WHEN cardinality($5::text[]) > 0 THEN $5 ELSE tags END,
			    current_revision = $6,
			    source_agent = $7,
			    updated_at = $8
			WHERE id = $1`,
			id, docType, title, in.Summary, tags, nextRev, in.SourceAgent, updatedAt); err != nil {
			return SaveDocumentResult{}, err
		}
	}

	if _, err := tx.Exec(ctx, `
		INSERT INTO document_revisions (document_id, revision, content_md, content_hash, source_agent)
		VALUES ($1, $2, $3, $4, $5)`,
		id, nextRev, in.Content, hash, in.SourceAgent); err != nil {
		return SaveDocumentResult{}, err
	}

	if _, err := tx.Exec(ctx, `DELETE FROM chunks WHERE document_id = $1`, id); err != nil {
		return SaveDocumentResult{}, err
	}
	for _, ch := range in.Chunks {
		chunkID := fmt.Sprintf("%s#%d", id, ch.Section.Index)
		if _, err := tx.Exec(ctx, `
			INSERT INTO chunks (id, document_id, section_index, heading_path, content, embedding)
			VALUES ($1, $2, $3, $4, $5, $6)`,
			chunkID, id, ch.Section.Index, ch.Section.HeadingPath, ch.Section.Content, optionalVector(ch.Embedding)); err != nil {
			return SaveDocumentResult{}, err
		}
	}

	if !in.SkipEnrichDoc {
		if err := enqueueJobTx(ctx, tx, "enrich_doc", "doc", id, project); err != nil {
			return SaveDocumentResult{}, err
		}
	}
	if !in.SkipRefreshBrief {
		if err := enqueueJobTx(ctx, tx, "refresh_brief", "project", project, project); err != nil {
			return SaveDocumentResult{}, err
		}
	}
	if err := tx.Commit(ctx); err != nil {
		return SaveDocumentResult{}, err
	}
	return SaveDocumentResult{ID: id, Revision: nextRev, ChunkCount: len(in.Chunks)}, nil
}

// GetDocument returns a document and the Markdown body for revision (0 selects current_revision).
func (s *Store) GetDocument(ctx context.Context, id string, revision int) (Document, error) {
	d, err := s.getDocumentExact(ctx, id, revision)
	if !errors.Is(err, ErrNotFound) {
		return d, err
	}
	rewritten, changed, resolveErr := resolveAliasPrefix(ctx, s.pool, id)
	if resolveErr != nil {
		return Document{}, resolveErr
	}
	if !changed {
		return Document{}, ErrNotFound
	}
	return s.getDocumentExact(ctx, rewritten, revision)
}

func (s *Store) getDocumentExact(ctx context.Context, id string, revision int) (Document, error) {
	var d Document
	err := s.pool.QueryRow(ctx, `
		SELECT d.id, d.project, d.name, d.doc_type, d.title, d.summary, d.tags,
		       d.current_revision, r.revision, r.content_md, d.source_agent, d.created_at, d.updated_at
		FROM documents d
		JOIN document_revisions r
		  ON r.document_id = d.id
		 AND r.revision = CASE WHEN $2 > 0 THEN $2 ELSE d.current_revision END
		WHERE d.id = $1`, id, revision).Scan(
		&d.ID, &d.Project, &d.Name, &d.DocType, &d.Title, &d.Summary, &d.Tags,
		&d.CurrentRevision, &d.Revision, &d.ContentMD, &d.SourceAgent, &d.CreatedAt, &d.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Document{}, ErrNotFound
	}
	return d, err
}

// GetChunk returns a single document section chunk by ID (<project>/<name>#<index>).
func (s *Store) GetChunk(ctx context.Context, chunkID string) (Chunk, error) {
	ch, err := s.getChunkExact(ctx, chunkID)
	if !errors.Is(err, ErrNotFound) {
		return ch, err
	}
	rewritten, changed, resolveErr := resolveAliasPrefix(ctx, s.pool, chunkID)
	if resolveErr != nil {
		return Chunk{}, resolveErr
	}
	if !changed {
		return Chunk{}, ErrNotFound
	}
	return s.getChunkExact(ctx, rewritten)
}

func (s *Store) getChunkExact(ctx context.Context, chunkID string) (Chunk, error) {
	var ch Chunk
	err := s.pool.QueryRow(ctx, `
		SELECT id, document_id, section_index, heading_path, content, context_prefix, updated_at
		FROM chunks
		WHERE id = $1`, chunkID).Scan(
		&ch.ID, &ch.DocumentID, &ch.SectionIndex, &ch.HeadingPath, &ch.Content, &ch.ContextPrefix, &ch.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Chunk{}, ErrNotFound
	}
	return ch, err
}

// GetChunkForRevision returns a single chunk only when its parent document is currently at expectedRev.
func (s *Store) GetChunkForRevision(ctx context.Context, chunkID string, expectedRev int) (Chunk, error) {
	ch, err := s.getChunkForRevisionExact(ctx, chunkID, expectedRev)
	if !errors.Is(err, ErrNotFound) {
		return ch, err
	}
	rewritten, changed, resolveErr := resolveAliasPrefix(ctx, s.pool, chunkID)
	if resolveErr != nil {
		return Chunk{}, resolveErr
	}
	if !changed {
		return Chunk{}, ErrNotFound
	}
	return s.getChunkForRevisionExact(ctx, rewritten, expectedRev)
}

func (s *Store) getChunkForRevisionExact(ctx context.Context, chunkID string, expectedRev int) (Chunk, error) {
	var ch Chunk
	err := s.pool.QueryRow(ctx, `
		SELECT c.id, c.document_id, c.section_index, c.heading_path, c.content, c.context_prefix, (c.embedding IS NOT NULL), c.updated_at
		FROM chunks c
		JOIN documents d ON d.id = c.document_id
		WHERE c.id = $1 AND d.current_revision = $2`, chunkID, expectedRev).Scan(
		&ch.ID, &ch.DocumentID, &ch.SectionIndex, &ch.HeadingPath, &ch.Content, &ch.ContextPrefix, &ch.HasEmbedding, &ch.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Chunk{}, ErrNotFound
	}
	return ch, err
}

// ListDocuments returns document metadata filtered by optional project and docType.
func (s *Store) ListDocuments(ctx context.Context, project, docType string, limit int) ([]Document, error) {
	if limit <= 0 {
		limit = 50
	}
	resolved, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return nil, err
	}
	return s.queryDocuments(ctx, `
		SELECT id, project, name, doc_type, title, summary, tags, current_revision, current_revision, '', source_agent, created_at, updated_at
		FROM documents
		WHERE ($1 = '' OR project = $1)
		  AND ($2 = '' OR doc_type = $2)
		ORDER BY updated_at DESC, id ASC
		LIMIT $3`, resolved, docType, limit)
}

// ListBriefDocuments returns stratified project documents for brief synthesis:
// foundational records (spec, decision, guide, plan) separately from recent chats and reports.
func (s *Store) ListBriefDocuments(ctx context.Context, project string, foundationalLimit, activityLimit int) (foundational, activity []Document, err error) {
	if foundationalLimit <= 0 {
		foundationalLimit = 12
	}
	if activityLimit <= 0 {
		activityLimit = 12
	}
	resolved, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return nil, nil, err
	}
	foundational, err = s.queryDocuments(ctx, `
		SELECT id, project, name, doc_type, title, summary, tags, current_revision, current_revision, '', source_agent, created_at, updated_at
		FROM documents
		WHERE project = $1
		  AND lower(doc_type) IN ('spec', 'decision', 'guide', 'plan')
		ORDER BY updated_at DESC, id ASC
		LIMIT $2`, resolved, foundationalLimit)
	if err != nil {
		return nil, nil, err
	}
	activity, err = s.queryDocuments(ctx, `
		SELECT id, project, name, doc_type, title, summary, tags, current_revision, current_revision, '', source_agent, created_at, updated_at
		FROM documents
		WHERE project = $1
		  AND lower(doc_type) NOT IN ('roadmap', 'spec', 'decision', 'guide', 'plan')
		ORDER BY updated_at DESC, id ASC
		LIMIT $2`, resolved, activityLimit)
	if err != nil {
		return nil, nil, err
	}
	return foundational, activity, nil
}

func (s *Store) queryDocuments(ctx context.Context, query string, args ...any) ([]Document, error) {
	rows, err := s.pool.Query(ctx, query, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Document
	for rows.Next() {
		var d Document
		if err := rows.Scan(
			&d.ID, &d.Project, &d.Name, &d.DocType, &d.Title, &d.Summary, &d.Tags,
			&d.CurrentRevision, &d.Revision, &d.ContentMD, &d.SourceAgent, &d.CreatedAt, &d.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, d)
	}
	return out, rows.Err()
}

// DeleteDocument removes a document, its revisions and chunks, matching record_links, and pending jobs,
// and queues a project brief refresh for the affected project.
func (s *Store) DeleteDocument(ctx context.Context, id string) error {
	trimmed := strings.TrimSpace(id)
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	targetID, err := resolveDocumentIDTx(ctx, tx, trimmed)
	if err != nil {
		return err
	}
	var deletedProject, deletedName string
	err = tx.QueryRow(ctx, `DELETE FROM documents WHERE id = $1 RETURNING project, name`, targetID).Scan(&deletedProject, &deletedName)
	if errors.Is(err, pgx.ErrNoRows) {
		return ErrNotFound
	}
	if err != nil {
		return err
	}
	if err := deleteRecordLinksTx(ctx, tx, "doc", targetID); err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `
		DELETE FROM enrichment_jobs
		WHERE target_kind = 'doc' AND target_id = $1 AND status = 'pending'`, targetID); err != nil {
		return err
	}
	if deletedName == "org-roadmap" {
		rows, err := tx.Query(ctx, `
			SELECT DISTINCT p.project
			FROM (
				SELECT project FROM project_repos WHERE owner = $1
				UNION
				SELECT project FROM github_repos WHERE owner = $1 AND NOT is_archived
			) p
			WHERE EXISTS (SELECT 1 FROM chat_sessions cs WHERE cs.project = p.project)
			ORDER BY p.project ASC`, deletedProject)
		if err != nil {
			return err
		}
		var childProjects []string
		for rows.Next() {
			var cp string
			if err := rows.Scan(&cp); err != nil {
				rows.Close()
				return err
			}
			childProjects = append(childProjects, cp)
		}
		if err := rows.Err(); err != nil {
			rows.Close()
			return err
		}
		rows.Close()
		for _, cp := range childProjects {
			if err := enqueueJobTx(ctx, tx, "refresh_brief", "project", cp, cp); err != nil {
				return err
			}
		}
	} else if deletedProject != "" {
		canonical, err := resolveProjectName(ctx, tx, deletedProject)
		if err != nil {
			return err
		}
		if err := enqueueJobTx(ctx, tx, "refresh_brief", "project", canonical, canonical); err != nil {
			return err
		}
	}
	return tx.Commit(ctx)
}

// UpsertNote creates or updates a memory note after secret scanning and queues enrichment.
func (s *Store) UpsertNote(ctx context.Context, in UpsertNoteInput) error {
	if strings.TrimSpace(in.ID) == "" || strings.TrimSpace(in.Project) == "" || strings.TrimSpace(in.NoteType) == "" || strings.TrimSpace(in.Name) == "" {
		return fmt.Errorf("%w: id, project, note_type, and name are required", ErrInvalidInput)
	}
	if err := checkSecrets(in.ID + "\n" + in.Name + "\n" + in.Description + "\n" + in.Content); err != nil {
		return err
	}
	hash := hashContent(in.Content)
	updatedAt := time.Now().UTC()
	if in.UpdatedAt != nil && !in.UpdatedAt.IsZero() {
		updatedAt = in.UpdatedAt.UTC()
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	project, err := resolveProjectForWriteTx(ctx, tx, in.Project)
	if err != nil {
		return err
	}

	if _, err := tx.Exec(ctx, `
		INSERT INTO notes (id, project, note_type, name, description, content, content_hash, source_agent, embedding, updated_at)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
		ON CONFLICT (id) DO UPDATE SET
			project = EXCLUDED.project,
			note_type = EXCLUDED.note_type,
			name = EXCLUDED.name,
			description = EXCLUDED.description,
			content = EXCLUDED.content,
			content_hash = EXCLUDED.content_hash,
			source_agent = EXCLUDED.source_agent,
			embedding = CASE
				WHEN EXCLUDED.embedding IS NOT NULL THEN EXCLUDED.embedding
				WHEN notes.content_hash = EXCLUDED.content_hash THEN notes.embedding
				ELSE NULL
			END,
			updated_at = EXCLUDED.updated_at`,
		in.ID, project, in.NoteType, in.Name, in.Description, in.Content, hash, in.SourceAgent, optionalVector(in.Embedding), updatedAt); err != nil {
		return err
	}
	if err := enqueueJobTx(ctx, tx, "enrich_note", "note", in.ID, project); err != nil {
		return err
	}
	if err := enqueueJobTx(ctx, tx, "refresh_brief", "project", project, project); err != nil {
		return err
	}
	return tx.Commit(ctx)
}

// GetNote returns a stored note by ID.
func (s *Store) GetNote(ctx context.Context, id string) (Note, error) {
	var n Note
	err := s.pool.QueryRow(ctx, `
		SELECT id, project, note_type, name, description, summary, tags, content, content_hash, source_agent, updated_at
		FROM notes
		WHERE id = $1`, id).Scan(
		&n.ID, &n.Project, &n.NoteType, &n.Name, &n.Description, &n.Summary, &n.Tags, &n.Content, &n.ContentHash, &n.SourceAgent, &n.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Note{}, ErrNotFound
	}
	return n, err
}

// ListNoteHashes returns a map of stored note ID to SHA-256 content hash.
func (s *Store) ListNoteHashes(ctx context.Context) (map[string]string, error) {
	rows, err := s.pool.Query(ctx, `SELECT id, content_hash FROM notes`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	hashes := map[string]string{}
	for rows.Next() {
		var id, hash string
		if err := rows.Scan(&id, &hash); err != nil {
			return nil, err
		}
		hashes[id] = hash
	}
	return hashes, rows.Err()
}

// DeleteNotes deletes notes by ID, cleans up matching record_links and pending jobs,
// and queues project brief refreshes for affected projects.
func (s *Store) DeleteNotes(ctx context.Context, ids []string) error {
	if len(ids) == 0 {
		return nil
	}
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	rows, err := tx.Query(ctx, `DELETE FROM notes WHERE id = ANY($1) RETURNING project`, ids)
	if err != nil {
		return err
	}
	affectedProjects := map[string]bool{}
	for rows.Next() {
		var proj string
		if err := rows.Scan(&proj); err != nil {
			rows.Close()
			return err
		}
		if proj != "" {
			affectedProjects[proj] = true
		}
	}
	if err := rows.Err(); err != nil {
		rows.Close()
		return err
	}
	rows.Close()

	if err := deleteRecordLinksTx(ctx, tx, "note", ids...); err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `
		DELETE FROM enrichment_jobs
		WHERE target_kind = 'note' AND target_id = ANY($1) AND status = 'pending'`, ids); err != nil {
		return err
	}
	canonicalProjects := make(map[string]bool, len(affectedProjects))
	for proj := range affectedProjects {
		canonical, err := resolveProjectName(ctx, tx, proj)
		if err != nil {
			return err
		}
		if canonical != "" {
			canonicalProjects[canonical] = true
		}
	}
	for _, proj := range slices.Sorted(maps.Keys(canonicalProjects)) {
		if err := enqueueJobTx(ctx, tx, "refresh_brief", "project", proj, proj); err != nil {
			return err
		}
	}
	return tx.Commit(ctx)
}

// ValidateBenchmarkInput verifies required fields and allowed status values.
func ValidateBenchmarkInput(in RecordBenchmarkInput) error {
	if strings.TrimSpace(in.Project) == "" || strings.TrimSpace(in.Suite) == "" ||
		strings.TrimSpace(in.Metric) == "" || strings.TrimSpace(in.Unit) == "" {
		return fmt.Errorf("%w: project, suite, metric, and unit are required", ErrInvalidInput)
	}
	status := cmp.Or(in.Status, "info")
	if !slices.Contains([]string{"baseline", "kept", "reverted", "info"}, status) {
		return fmt.Errorf("%w: invalid benchmark status %q", ErrInvalidInput, status)
	}
	return nil
}

// RecordBenchmark inserts a typed benchmark run and computes delta_pct from baseline_id when omitted.
func (s *Store) RecordBenchmark(ctx context.Context, in RecordBenchmarkInput) (Benchmark, error) {
	if err := ValidateBenchmarkInput(in); err != nil {
		return Benchmark{}, err
	}
	if err := checkSecrets(in.Notes); err != nil {
		return Benchmark{}, err
	}
	status := cmp.Or(in.Status, "info")
	recordedAt := time.Now().UTC()
	if in.RecordedAt != nil && !in.RecordedAt.IsZero() {
		recordedAt = in.RecordedAt.UTC()
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Benchmark{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	project, err := resolveProjectForWriteTx(ctx, tx, in.Project)
	if err != nil {
		return Benchmark{}, err
	}
	var docID *string
	if in.DocumentID != nil {
		if trimmed := strings.TrimSpace(*in.DocumentID); trimmed != "" {
			resolvedDocID, err := resolveDocumentIDTx(ctx, tx, trimmed)
			if err != nil {
				return Benchmark{}, err
			}
			docID = &resolvedDocID
		}
	}

	delta := in.DeltaPct
	if in.BaselineID != nil && delta == nil {
		var baseVal float64
		err := tx.QueryRow(ctx, `SELECT value FROM benchmarks WHERE id = $1`, *in.BaselineID).Scan(&baseVal)
		if errors.Is(err, pgx.ErrNoRows) {
			return Benchmark{}, fmt.Errorf("baseline %d: %w", *in.BaselineID, ErrNotFound)
		}
		if err != nil {
			return Benchmark{}, err
		}
		if baseVal != 0 {
			delta = new(((in.Value - baseVal) / baseVal) * 100.0)
		}
	}

	var b Benchmark
	err = tx.QueryRow(ctx, `
		INSERT INTO benchmarks (
			project, suite, metric, value, unit, baseline_id, delta_pct,
			git_commit, branch, environment, status, notes, document_id, source_agent, recorded_at
		) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)
		RETURNING id, project, suite, metric, value, unit, baseline_id, delta_pct,
		          git_commit, branch, environment, status, notes, document_id, source_agent, recorded_at`,
		project, in.Suite, in.Metric, in.Value, in.Unit, in.BaselineID, delta,
		in.GitCommit, in.Branch, in.Environment, status, in.Notes, docID, in.SourceAgent, recordedAt).Scan(
		&b.ID, &b.Project, &b.Suite, &b.Metric, &b.Value, &b.Unit, &b.BaselineID, &b.DeltaPct,
		&b.GitCommit, &b.Branch, &b.Environment, &b.Status, &b.Notes, &b.DocumentID, &b.SourceAgent, &b.RecordedAt)
	if err != nil {
		if pgErr, ok := errors.AsType[*pgconn.PgError](err); ok && pgErr.Code == "23503" && pgErr.ConstraintName == "benchmarks_document_id_fkey" && docID != nil {
			return Benchmark{}, fmt.Errorf("document %s: %w", *docID, ErrNotFound)
		}
		return Benchmark{}, err
	}
	if err := enqueueJobTx(ctx, tx, "refresh_brief", "project", project, project); err != nil {
		return Benchmark{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Benchmark{}, err
	}
	return b, nil
}

// QueryBenchmarks returns structured benchmark rows matching filter.
func (s *Store) QueryBenchmarks(ctx context.Context, filter BenchmarkFilter) ([]Benchmark, error) {
	limit := filter.Limit
	if limit <= 0 {
		limit = 50
	}
	project, err := resolveProjectName(ctx, s.pool, filter.Project)
	if err != nil {
		return nil, err
	}
	query := `
		SELECT id, project, suite, metric, value, unit, baseline_id, delta_pct,
		       git_commit, branch, environment, status, notes, document_id, source_agent, recorded_at
		FROM benchmarks
		WHERE ($1 = '' OR project = $1)
		  AND ($2 = '' OR suite = $2)
		  AND ($3 = '' OR metric = $3)
		  AND ($4 = '' OR branch = $4)
		  AND ($5 = '' OR git_commit = $5)
		  AND ($6 = '' OR status = $6)
		ORDER BY recorded_at DESC, id DESC
		LIMIT $7`
	if filter.LatestOnly {
		query = `
			SELECT DISTINCT ON (project, suite, metric)
			       id, project, suite, metric, value, unit, baseline_id, delta_pct,
			       git_commit, branch, environment, status, notes, document_id, source_agent, recorded_at
			FROM benchmarks
			WHERE ($1 = '' OR project = $1)
			  AND ($2 = '' OR suite = $2)
			  AND ($3 = '' OR metric = $3)
			  AND ($4 = '' OR branch = $4)
			  AND ($5 = '' OR git_commit = $5)
			  AND ($6 = '' OR status = $6)
			ORDER BY project, suite, metric, recorded_at DESC, id DESC
			LIMIT $7`
	}
	rows, err := s.pool.Query(ctx, query, project, filter.Suite, filter.Metric, filter.Branch, filter.GitCommit, filter.Status, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanBenchmarks(rows)
}

// CompareBenchmarks returns chronological benchmark runs for one project, suite, and metric.
func (s *Store) CompareBenchmarks(ctx context.Context, project, suite, metric string, limit int) ([]Benchmark, error) {
	if limit <= 0 {
		limit = 50
	}
	resolved, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return nil, err
	}
	rows, err := s.pool.Query(ctx, `
		SELECT id, project, suite, metric, value, unit, baseline_id, delta_pct,
		       git_commit, branch, environment, status, notes, document_id, source_agent, recorded_at
		FROM benchmarks
		WHERE project = $1 AND suite = $2 AND metric = $3
		ORDER BY recorded_at ASC, id ASC
		LIMIT $4`, resolved, suite, metric, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanBenchmarks(rows)
}

func scanBenchmarks(rows pgx.Rows) ([]Benchmark, error) {
	var out []Benchmark
	for rows.Next() {
		var b Benchmark
		if err := rows.Scan(
			&b.ID, &b.Project, &b.Suite, &b.Metric, &b.Value, &b.Unit, &b.BaselineID, &b.DeltaPct,
			&b.GitCommit, &b.Branch, &b.Environment, &b.Status, &b.Notes, &b.DocumentID, &b.SourceAgent, &b.RecordedAt); err != nil {
			return nil, err
		}
		out = append(out, b)
	}
	return out, rows.Err()
}

// GetProjectBrief returns the stored brief for project.
func (s *Store) GetProjectBrief(ctx context.Context, project string) (ProjectBrief, error) {
	resolved, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return ProjectBrief{}, err
	}
	var b ProjectBrief
	err = s.pool.QueryRow(ctx, `
		SELECT project, brief_md, source_hash, updated_at
		FROM project_briefs
		WHERE project = $1`, resolved).Scan(&b.Project, &b.BriefMD, &b.SourceHash, &b.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return ProjectBrief{}, ErrNotFound
	}
	return b, err
}

// DeleteProjectBrief removes a project's stored brief when all inputs disappear.
func (s *Store) DeleteProjectBrief(ctx context.Context, project string) error {
	resolved, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return err
	}
	_, err = s.pool.Exec(ctx, `DELETE FROM project_briefs WHERE project = $1`, resolved)
	return err
}

// UpsertProjectBrief stores or replaces a project brief.
func (s *Store) UpsertProjectBrief(ctx context.Context, project, briefMD, sourceHash string) error {
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	resolved, err := resolveProjectForWriteTx(ctx, tx, project)
	if err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `
		INSERT INTO project_briefs (project, brief_md, source_hash, updated_at)
		VALUES ($1, $2, $3, NOW())
		ON CONFLICT (project) DO UPDATE SET
			brief_md = EXCLUDED.brief_md,
			source_hash = EXCLUDED.source_hash,
			updated_at = NOW()`, resolved, briefMD, sourceHash); err != nil {
		return err
	}
	return tx.Commit(ctx)
}

// ReclaimRunningJobs resets expired running jobs left behind by a prior server crash without disturbing live claims.
func (s *Store) ReclaimRunningJobs(ctx context.Context) error {
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	// Mark expired running rows done when a newer pending or running job exists for the same target.
	if _, err := tx.Exec(ctx, `
		UPDATE enrichment_jobs r
		SET status = 'done', lease_owner = '', lease_expires_at = NULL, updated_at = NOW()
		WHERE r.status = 'running'
		  AND (r.lease_expires_at IS NULL OR r.lease_expires_at <= NOW())
		  AND EXISTS (
			SELECT 1 FROM enrichment_jobs p
			WHERE p.id <> r.id
			  AND p.job_type = r.job_type
			  AND p.target_kind = r.target_kind
			  AND p.target_id = r.target_id
			  AND (p.status = 'pending' OR (p.status = 'running' AND p.id > r.id))
		  )`); err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `
		UPDATE enrichment_jobs
		SET status = 'pending', lease_owner = '', lease_expires_at = NULL, run_after = NOW(), updated_at = NOW()
		WHERE status = 'running'
		  AND (lease_expires_at IS NULL OR lease_expires_at <= NOW())`); err != nil {
		return err
	}
	return tx.Commit(ctx)
}

// ClaimNextJob claims one ready pending enrichment job (or expired running job) using SKIP LOCKED,
// ordering interactive enrichment ahead of downstream roadmaps, briefs, and bulk background jobs.
func (s *Store) ClaimNextJob(ctx context.Context) (*EnrichmentJob, error) {
	owner, err := generatePrefixedID("wrk_")
	if err != nil {
		return nil, err
	}
	var j EnrichmentJob
	err = s.pool.QueryRow(ctx, `
		WITH next_job AS (
			SELECT id
			FROM enrichment_jobs
			WHERE (status = 'pending' AND run_after <= NOW())
			   OR (status = 'running' AND (
					(lease_expires_at IS NOT NULL AND lease_expires_at <= NOW())
					OR (lease_expires_at IS NULL AND updated_at < NOW() - INTERVAL '15 minutes')
			      ))
			ORDER BY
				CASE job_type
					WHEN 'enrich_doc' THEN 0
					WHEN 'enrich_note' THEN 0
					WHEN 'distill_chat' THEN 1
					WHEN 'distill_org_roadmap' THEN 2
					WHEN 'distill_project_roadmap' THEN 3
					WHEN 'refresh_brief' THEN 4
					ELSE 5
				END ASC,
				run_after ASC,
				id ASC
			FOR UPDATE SKIP LOCKED
			LIMIT 1
		)
		UPDATE enrichment_jobs e
		SET status = 'running',
		    attempts = e.attempts + 1,
		    lease_owner = $1,
		    lease_expires_at = NOW() + ($2 * INTERVAL '1 millisecond'),
		    updated_at = NOW()
		FROM next_job
		WHERE e.id = next_job.id
		RETURNING e.id, e.job_type, e.target_kind, e.target_id, e.project, e.status, e.attempts, e.last_error, e.lease_owner, e.lease_expires_at, e.created_at, e.run_after, e.updated_at`,
		owner, DefaultJobLease.Milliseconds()).Scan(
		&j.ID, &j.JobType, &j.TargetKind, &j.TargetID, &j.Project, &j.Status, &j.Attempts, &j.LastError,
		&j.LeaseOwner, &j.LeaseExpiresAt, &j.CreatedAt, &j.RunAfter, &j.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return &j, nil
}

// RenewJobLease extends lease_expires_at while the caller still owns the running claim.
func (s *Store) RenewJobLease(ctx context.Context, id int64, owner string, attempts int, lease time.Duration) (bool, error) {
	if lease <= 0 {
		lease = DefaultJobLease
	}
	tag, err := s.pool.Exec(ctx, `
		UPDATE enrichment_jobs
		SET lease_expires_at = NOW() + ($4 * INTERVAL '1 millisecond'),
		    updated_at = NOW()
		WHERE id = $1 AND status = 'running' AND lease_owner = $2 AND attempts = $3`,
		id, owner, attempts, lease.Milliseconds())
	if err != nil {
		return false, err
	}
	return tag.RowsAffected() > 0, nil
}

// CompleteJob marks an enrichment job done only if the caller still holds the active claim.
func (s *Store) CompleteJob(ctx context.Context, id int64, owner string, attempts int) error {
	_, err := s.pool.Exec(ctx, `
		UPDATE enrichment_jobs
		SET status = 'done', last_error = '', lease_owner = '', lease_expires_at = NULL, updated_at = NOW()
		WHERE id = $1 AND status = 'running' AND lease_owner = $2 AND attempts = $3`,
		id, owner, attempts)
	return err
}

// FailJob schedules a retry or marks a job failed only if the caller still holds the active claim.
func (s *Store) FailJob(ctx context.Context, id int64, owner string, attempts int, errMsg string, retryDelay time.Duration) error {
	const maxAttempts = 5
	_, err := s.pool.Exec(ctx, `
		UPDATE enrichment_jobs e
		SET status = CASE
				WHEN EXISTS (
					SELECT 1 FROM enrichment_jobs p
					WHERE p.id <> e.id
					  AND p.job_type = e.job_type
					  AND p.target_kind = e.target_kind
					  AND p.target_id = e.target_id
					  AND p.status = 'pending'
				) THEN 'done'
				WHEN e.attempts >= $4 THEN 'failed'
				ELSE 'pending'
			END,
		    last_error = $2,
		    lease_owner = '',
		    lease_expires_at = NULL,
		    run_after = NOW() + ($3 * INTERVAL '1 millisecond'),
		    updated_at = NOW()
		WHERE e.id = $1 AND e.status = 'running' AND e.lease_owner = $5 AND e.attempts = $6`,
		id, errMsg, retryDelay.Milliseconds(), maxAttempts, owner, attempts)
	return err
}

// ListEnrichmentJobs returns enrichment jobs filtered by optional project and status, prioritizing running, pending, failed, then done.
func (s *Store) ListEnrichmentJobs(ctx context.Context, filter EnrichmentJobFilter) ([]EnrichmentJob, error) {
	limit := filter.Limit
	if limit <= 0 {
		limit = 100
	}
	status := strings.TrimSpace(filter.Status)
	project, err := resolveProjectName(ctx, s.pool, filter.Project)
	if err != nil {
		return nil, err
	}
	rows, err := s.pool.Query(ctx, `
		SELECT j.id, j.job_type, j.target_kind, j.target_id, j.project, j.status, j.attempts, j.last_error, j.lease_owner, j.lease_expires_at, j.created_at, j.run_after, j.updated_at
		FROM enrichment_jobs j
		WHERE ($1 = '' OR j.status = $1)
		  AND ($2 = '' OR j.project = $2 OR (
				j.target_kind = 'github' AND j.target_id IN (
					SELECT gi.id FROM github_items gi
					JOIN project_repos pr ON pr.repo_full_name = gi.repo_full_name
					WHERE pr.project = $2
				)
		      ))
		ORDER BY
			CASE j.status
				WHEN 'running' THEN 0
				WHEN 'pending' THEN 1
				WHEN 'failed' THEN 2
				ELSE 3
			END ASC,
			CASE WHEN j.status = 'pending' THEN j.run_after END ASC,
			j.updated_at DESC,
			j.id DESC
		LIMIT $3`, status, project, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []EnrichmentJob
	for rows.Next() {
		var j EnrichmentJob
		if err := rows.Scan(
			&j.ID, &j.JobType, &j.TargetKind, &j.TargetID, &j.Project, &j.Status,
			&j.Attempts, &j.LastError, &j.LeaseOwner, &j.LeaseExpiresAt, &j.CreatedAt, &j.RunAfter, &j.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, j)
	}
	return out, rows.Err()
}

// JobStats returns enrichment job counts by status, globally when project is empty or scoped to one project.
func (s *Store) JobStats(ctx context.Context, project string) (map[string]int64, error) {
	counts := map[string]int64{
		"pending": 0,
		"running": 0,
		"done":    0,
		"failed":  0,
	}
	resolved, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return counts, err
	}
	rows, err := s.pool.Query(ctx, `
		SELECT j.status, count(*)
		FROM enrichment_jobs j
		WHERE ($1 = '' OR j.project = $1 OR (
				j.target_kind = 'github' AND j.target_id IN (
					SELECT gi.id FROM github_items gi
					JOIN project_repos pr ON pr.repo_full_name = gi.repo_full_name
					WHERE pr.project = $1
				)
		      ))
		GROUP BY j.status`, resolved)
	if err != nil {
		return counts, err
	}
	defer rows.Close()

	for rows.Next() {
		var status string
		var cnt int64
		if err := rows.Scan(&status, &cnt); err != nil {
			return counts, err
		}
		counts[status] = cnt
	}
	return counts, rows.Err()
}

// NoteEmbedText builds structured embedding text for a memory note, stripping leading YAML frontmatter.
func NoteEmbedText(name, description, summary string, tags []string, content string) string {
	var header []string
	if n := strings.TrimSpace(name); n != "" {
		header = append(header, n)
	}
	desc := strings.TrimSpace(description)
	if desc != "" {
		header = append(header, desc)
	}
	if sum := strings.TrimSpace(summary); sum != "" && !strings.EqualFold(sum, desc) {
		header = append(header, "Summary: "+sum)
	}
	if len(tags) > 0 {
		header = append(header, "Tags: "+strings.Join(tags, ", "))
	}
	body := stripLeadingFrontmatter(content)
	if len(header) == 0 {
		return body
	}
	if body == "" {
		return strings.Join(header, "\n")
	}
	return strings.Join(header, "\n") + "\n\n" + body
}

func stripLeadingFrontmatter(content string) string {
	normalized := strings.ReplaceAll(content, "\r\n", "\n")
	firstLine, rest, ok := strings.Cut(normalized, "\n")
	if !ok || strings.TrimSpace(firstLine) != "---" {
		return strings.TrimSpace(content)
	}
	offset := 0
	for line := range strings.SplitSeq(rest, "\n") {
		nextOffset := offset + len(line)
		if nextOffset < len(rest) && rest[nextOffset] == '\n' {
			nextOffset++
		}
		if strings.TrimSpace(line) == "---" {
			return strings.TrimSpace(rest[nextOffset:])
		}
		offset = nextOffset
	}
	return strings.TrimSpace(content)
}

// UpdateDocumentEnrichment writes derived summary and tags onto documents without altering source updated_at.
// When expectedRev > 0, the update runs only while current_revision still matches expectedRev.
func (s *Store) UpdateDocumentEnrichment(ctx context.Context, docID string, expectedRev int, summary string, tags []string) (bool, error) {
	if tags == nil {
		tags = []string{}
	}
	tag, err := s.pool.Exec(ctx, `
		UPDATE documents
		SET summary = $2, tags = $3
		WHERE id = $1
		  AND ($4 <= 0 OR current_revision = $4)`, docID, summary, tags, expectedRev)
	if err != nil {
		return false, err
	}
	return tag.RowsAffected() > 0, nil
}

// UpdateChunkEnrichment writes a contextual prefix and updated embedding onto one chunk.
// When expectedRev > 0, the update runs only while the parent document stays at expectedRev.
func (s *Store) UpdateChunkEnrichment(ctx context.Context, chunkID string, expectedRev int, prefix string, emb []float32) (bool, error) {
	tag, err := s.pool.Exec(ctx, `
		UPDATE chunks c
		SET context_prefix = $2, embedding = $3, updated_at = NOW()
		FROM documents d
		WHERE c.id = $1
		  AND d.id = c.document_id
		  AND ($4 <= 0 OR d.current_revision = $4)`,
		chunkID, prefix, optionalVector(emb), expectedRev)
	if err != nil {
		return false, err
	}
	return tag.RowsAffected() > 0, nil
}

// UpdateChunkEmbedding writes an embedding vector onto one chunk without altering its context_prefix.
// When expectedRev > 0, the update runs only while the parent document stays at expectedRev.
func (s *Store) UpdateChunkEmbedding(ctx context.Context, chunkID string, expectedRev int, emb []float32) (bool, error) {
	if len(emb) == 0 {
		return false, fmt.Errorf("%w: chunk embedding is required", ErrInvalidInput)
	}
	tag, err := s.pool.Exec(ctx, `
		UPDATE chunks c
		SET embedding = $2, updated_at = NOW()
		FROM documents d
		WHERE c.id = $1
		  AND d.id = c.document_id
		  AND ($3 <= 0 OR d.current_revision = $3)`,
		chunkID, pgvector.NewVector(emb), expectedRev)
	if err != nil {
		return false, err
	}
	return tag.RowsAffected() > 0, nil
}

// UpdateNoteEnrichment writes derived summary and tags onto a memory note without altering source updated_at.
// When expectedHash is non-empty, the update runs only while content_hash still matches expectedHash.
func (s *Store) UpdateNoteEnrichment(ctx context.Context, noteID, expectedHash, summary string, tags []string) (bool, error) {
	if tags == nil {
		tags = []string{}
	}
	tag, err := s.pool.Exec(ctx, `
		UPDATE notes
		SET summary = $2, tags = $3
		WHERE id = $1
		  AND ($4 = '' OR content_hash = $4)`, noteID, summary, tags, expectedHash)
	if err != nil {
		return false, err
	}
	return tag.RowsAffected() > 0, nil
}

// ListChunks returns all chunks of a document ordered by section_index.
func (s *Store) ListChunks(ctx context.Context, docID string) ([]Chunk, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT id, document_id, section_index, heading_path, content, context_prefix, (embedding IS NOT NULL), updated_at
		FROM chunks
		WHERE document_id = $1
		ORDER BY section_index ASC`, docID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Chunk
	for rows.Next() {
		var ch Chunk
		if err := rows.Scan(&ch.ID, &ch.DocumentID, &ch.SectionIndex, &ch.HeadingPath, &ch.Content, &ch.ContextPrefix, &ch.HasEmbedding, &ch.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, ch)
	}
	return out, rows.Err()
}

// ListNotes returns notes filtered by optional project and noteType ordered newest first.
func (s *Store) ListNotes(ctx context.Context, project, noteType string, limit int) ([]Note, error) {
	if limit <= 0 {
		limit = 50
	}
	resolved, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return nil, err
	}
	rows, err := s.pool.Query(ctx, `
		SELECT id, project, note_type, name, description, summary, tags, content, content_hash, source_agent, updated_at
		FROM notes
		WHERE ($1 = '' OR project = $1)
		  AND ($2 = '' OR note_type = $2)
		ORDER BY updated_at DESC, id ASC
		LIMIT $3`, resolved, noteType, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []Note
	for rows.Next() {
		var n Note
		if err := rows.Scan(
			&n.ID, &n.Project, &n.NoteType, &n.Name, &n.Description, &n.Summary,
			&n.Tags, &n.Content, &n.ContentHash, &n.SourceAgent, &n.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, n)
	}
	return out, rows.Err()
}

// UpdateNoteEmbedding writes an embedding vector onto an existing memory note without altering source updated_at.
// When expectedHash is non-empty, the update runs only while content_hash still matches expectedHash.
func (s *Store) UpdateNoteEmbedding(ctx context.Context, noteID, expectedHash string, emb []float32) (bool, error) {
	tag, err := s.pool.Exec(ctx, `
		UPDATE notes
		SET embedding = $2
		WHERE id = $1
		  AND ($3 = '' OR content_hash = $3)`, noteID, optionalVector(emb), expectedHash)
	if err != nil {
		return false, err
	}
	return tag.RowsAffected() > 0, nil
}

// ListProjectSummaries returns per-project record and job counts for projects with at least one chat session, ordered by active jobs then recency.
func (s *Store) ListProjectSummaries(ctx context.Context) ([]ProjectSummary, error) {
	rows, err := s.pool.Query(ctx, `
		WITH chat_agg AS (
			SELECT project, max(updated_at) AS last_at
			FROM chat_sessions
			WHERE project <> ''
			GROUP BY project
		),
		doc_agg AS (
			SELECT project, count(*) AS cnt, max(updated_at) AS last_at
			FROM documents
			WHERE name <> 'org-roadmap'
			GROUP BY project
		),
		note_agg AS (
			SELECT project, count(*) AS cnt, max(updated_at) AS last_at
			FROM notes
			GROUP BY project
		),
		bench_agg AS (
			SELECT project, max(recorded_at) AS last_at
			FROM benchmarks
			GROUP BY project
		),
		review_agg AS (
			SELECT project, max(updated_at) AS last_at
			FROM reviews
			GROUP BY project
		),
		job_agg AS (
			SELECT project,
			       count(*) FILTER (WHERE status IN ('running', 'pending')) AS active_cnt,
			       count(*) FILTER (WHERE status = 'failed') AS failed_cnt,
			       max(updated_at) AS last_at
			FROM enrichment_jobs
			WHERE project <> '' AND target_kind <> 'org'
			GROUP BY project
		)
		SELECT c.project,
		       coalesce(d.cnt, 0),
		       coalesce(n.cnt, 0),
		       coalesce(j.active_cnt, 0),
		       coalesce(j.failed_cnt, 0),
		       (pb.project IS NOT NULL),
		       coalesce(GREATEST(c.last_at, d.last_at, n.last_at, b.last_at, rv.last_at, j.last_at, pb.updated_at), TO_TIMESTAMP(0)) AS last_updated_at
		FROM chat_agg c
		LEFT JOIN doc_agg d ON d.project = c.project
		LEFT JOIN note_agg n ON n.project = c.project
		LEFT JOIN bench_agg b ON b.project = c.project
		LEFT JOIN review_agg rv ON rv.project = c.project
		LEFT JOIN job_agg j ON j.project = c.project
		LEFT JOIN project_briefs pb ON pb.project = c.project
		ORDER BY coalesce(j.active_cnt, 0) DESC,
		         last_updated_at DESC,
		         c.project ASC`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var out []ProjectSummary
	for rows.Next() {
		var ps ProjectSummary
		if err := rows.Scan(
			&ps.Project, &ps.Documents, &ps.Notes,
			&ps.ActiveJobs, &ps.FailedJobs, &ps.HasBrief, &ps.LastUpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, ps)
	}
	return out, rows.Err()
}

// StoreStats reports row counts across knowledge base tables and job statuses.
type StoreStats struct {
	Documents          int64
	Chunks             int64
	Notes              int64
	Benchmarks         int64
	GitHubRepos        int64
	GitHubItems        int64
	Learnings          int64
	CandidateLearnings int64
	Resources          int64
	Reviews            int64
	JobsByStatus       map[string]int64
}

// Stats returns aggregate counts of records and enrichment jobs.
func (s *Store) Stats(ctx context.Context) (StoreStats, error) {
	stats := StoreStats{
		JobsByStatus: map[string]int64{
			"pending": 0,
			"running": 0,
			"done":    0,
			"failed":  0,
		},
	}
	err := s.pool.QueryRow(ctx, `
		SELECT
			(SELECT count(*) FROM documents),
			(SELECT count(*) FROM chunks),
			(SELECT count(*) FROM notes),
			(SELECT count(*) FROM benchmarks),
			(SELECT count(*) FROM github_repos WHERE NOT is_archived),
			(SELECT count(*) FROM github_items),
			(SELECT count(*) FROM learnings WHERE status = 'active'),
			(SELECT count(*) FROM learnings WHERE status = 'candidate'),
			(SELECT count(*) FROM resources),
			(SELECT count(*) FROM reviews)`).Scan(
		&stats.Documents, &stats.Chunks, &stats.Notes, &stats.Benchmarks,
		&stats.GitHubRepos, &stats.GitHubItems, &stats.Learnings, &stats.CandidateLearnings, &stats.Resources, &stats.Reviews)
	if err != nil {
		return stats, err
	}

	counts, err := s.JobStats(ctx, "")
	if err != nil {
		return stats, err
	}
	stats.JobsByStatus = counts
	return stats, nil
}
