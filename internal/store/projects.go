package store

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
)

// ProjectAlias maps an alias project name to its canonical project name.
type ProjectAlias struct {
	Alias     string    `json:"alias"`
	Canonical string    `json:"canonical"`
	CreatedAt time.Time `json:"created_at"`
	UpdatedAt time.Time `json:"updated_at"`
}

// RenamedDocument records one document whose name changed to avoid a merge collision.
type RenamedDocument struct {
	FromID string `json:"from_id"`
	ToID   string `json:"to_id"`
}

// MergeProjectResult reports row counts updated by MergeProject.
type MergeProjectResult struct {
	From                  string            `json:"from"`
	To                    string            `json:"to"`
	DocumentsMoved        int64             `json:"documents_moved"`
	DocumentsDeduplicated int64             `json:"documents_deduplicated"`
	DocumentsRenamed      []RenamedDocument `json:"documents_renamed,omitempty"`
	RoadmapsDropped       int64             `json:"roadmaps_dropped"`
	NotesMoved            int64             `json:"notes_moved"`
	BenchmarksMoved       int64             `json:"benchmarks_moved"`
	ChatsMoved            int64             `json:"chats_moved"`
	GitHubReposMoved      int64             `json:"github_repos_moved"`
	ProjectReposMoved     int64             `json:"project_repos_moved"`
	GitHubItemsMoved      int64             `json:"github_items_moved"`
	LearningsMoved        int64             `json:"learnings_moved"`
	ResourcesMoved        int64             `json:"resources_moved"`
	ReviewsMoved          int64             `json:"reviews_moved"`
	TutorialsMoved        int64             `json:"tutorials_moved"`
	JobsMoved             int64             `json:"jobs_moved"`
	BriefDeleted          bool              `json:"brief_deleted"`
}

type queryRower interface {
	QueryRow(ctx context.Context, sql string, args ...any) pgx.Row
}

// ValidateProjectName trims and validates a project name.
func ValidateProjectName(name string) (string, error) {
	p := strings.TrimSpace(name)
	if p == "" {
		return "", fmt.Errorf("%w: project name is required", ErrInvalidInput)
	}
	if strings.ContainsAny(p, "/# \t\r\n") {
		return "", fmt.Errorf("%w: project name %q cannot contain '/', '#', or whitespace", ErrInvalidInput, p)
	}
	return p, nil
}

func resolveProjectName(ctx context.Context, q queryRower, project string) (string, error) {
	p := strings.TrimSpace(project)
	if p == "" {
		return "", nil
	}
	var canonical string
	err := q.QueryRow(ctx, `SELECT canonical FROM project_aliases WHERE alias = $1`, p).Scan(&canonical)
	if errors.Is(err, pgx.ErrNoRows) {
		return p, nil
	}
	if err != nil {
		return "", err
	}
	return canonical, nil
}

// resolveProjectForWriteTx locks project_aliases in ROW EXCLUSIVE mode so concurrent writes serialize against MergeProject without blocking each other.
func resolveProjectForWriteTx(ctx context.Context, tx pgx.Tx, project string) (string, error) {
	if _, err := tx.Exec(ctx, `LOCK TABLE project_aliases IN ROW EXCLUSIVE MODE`); err != nil {
		return "", err
	}
	return resolveProjectName(ctx, tx, project)
}

func resolveAliasPrefix(ctx context.Context, q queryRower, rawID string) (string, bool, error) {
	prefix, rest, ok := strings.Cut(rawID, "/")
	if !ok || prefix == "" || rest == "" {
		return rawID, false, nil
	}
	canonical, err := resolveProjectName(ctx, q, prefix)
	if err != nil {
		return "", false, err
	}
	if canonical == prefix {
		return rawID, false, nil
	}
	return canonical + "/" + rest, true, nil
}

func resolveDocumentIDTx(ctx context.Context, q queryRower, docID string) (string, error) {
	trimmed := strings.TrimSpace(docID)
	if trimmed == "" {
		return "", nil
	}
	var exists bool
	if err := q.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM documents WHERE id = $1)`, trimmed).Scan(&exists); err != nil {
		return "", err
	}
	if exists {
		return trimmed, nil
	}
	rewritten, _, err := resolveAliasPrefix(ctx, q, trimmed)
	return rewritten, err
}

// ResolveProjectAlias returns the canonical project name for project, or the trimmed name when no alias exists.
func (s *Store) ResolveProjectAlias(ctx context.Context, project string) (string, error) {
	return resolveProjectName(ctx, s.pool, project)
}

func setProjectAliasTx(ctx context.Context, tx pgx.Tx, alias, canonical string) (ProjectAlias, error) {
	if _, err := tx.Exec(ctx, `LOCK TABLE project_aliases IN SHARE ROW EXCLUSIVE MODE`); err != nil {
		return ProjectAlias{}, err
	}
	resolvedCanonical, err := resolveProjectName(ctx, tx, canonical)
	if err != nil {
		return ProjectAlias{}, err
	}
	if alias == resolvedCanonical {
		return ProjectAlias{}, fmt.Errorf("%w: cannot alias %q to %q because %q maps to %q",
			ErrInvalidInput, alias, canonical, canonical, resolvedCanonical)
	}
	// Flatten existing aliases pointing to alias so every lookup stays single-hop.
	if _, err := tx.Exec(ctx, `
		UPDATE project_aliases
		SET canonical = $2, updated_at = NOW()
		WHERE canonical = $1`, alias, resolvedCanonical); err != nil {
		return ProjectAlias{}, err
	}
	var pa ProjectAlias
	if err := tx.QueryRow(ctx, `
		INSERT INTO project_aliases (alias, canonical, created_at, updated_at)
		VALUES ($1, $2, NOW(), NOW())
		ON CONFLICT (alias) DO UPDATE SET
			canonical = EXCLUDED.canonical,
			updated_at = NOW()
		RETURNING alias, canonical, created_at, updated_at`,
		alias, resolvedCanonical).Scan(&pa.Alias, &pa.Canonical, &pa.CreatedAt, &pa.UpdatedAt); err != nil {
		return ProjectAlias{}, err
	}
	return pa, nil
}

// SetProjectAlias binds alias to canonical and flattens any alias chains pointing to alias.
func (s *Store) SetProjectAlias(ctx context.Context, alias, canonical string) (ProjectAlias, error) {
	a, err := ValidateProjectName(alias)
	if err != nil {
		return ProjectAlias{}, err
	}
	c, err := ValidateProjectName(canonical)
	if err != nil {
		return ProjectAlias{}, err
	}
	if a == c {
		return ProjectAlias{}, fmt.Errorf("%w: alias and canonical project must differ (%q)", ErrInvalidInput, a)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ProjectAlias{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	pa, err := setProjectAliasTx(ctx, tx, a, c)
	if err != nil {
		return ProjectAlias{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ProjectAlias{}, err
	}
	return pa, nil
}

// DeleteProjectAlias removes one project alias mapping.
func (s *Store) DeleteProjectAlias(ctx context.Context, alias string) error {
	a, err := ValidateProjectName(alias)
	if err != nil {
		return err
	}
	tag, err := s.pool.Exec(ctx, `DELETE FROM project_aliases WHERE alias = $1`, a)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// ListProjectAliases returns all configured project aliases ordered by alias name.
func (s *Store) ListProjectAliases(ctx context.Context) ([]ProjectAlias, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT alias, canonical, created_at, updated_at
		FROM project_aliases
		ORDER BY alias ASC`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ProjectAlias{}
	for rows.Next() {
		var pa ProjectAlias
		if err := rows.Scan(&pa.Alias, &pa.Canonical, &pa.CreatedAt, &pa.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, pa)
	}
	return out, rows.Err()
}

// MergeProject moves all records from project from into canonical project to and records from -> to as an alias.
func (s *Store) MergeProject(ctx context.Context, from, to string) (MergeProjectResult, error) {
	src, err := ValidateProjectName(from)
	if err != nil {
		return MergeProjectResult{}, err
	}
	dst, err := ValidateProjectName(to)
	if err != nil {
		return MergeProjectResult{}, err
	}
	if src == dst {
		return MergeProjectResult{}, fmt.Errorf("%w: source and target project must differ (%q)", ErrInvalidInput, src)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return MergeProjectResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	pa, err := setProjectAliasTx(ctx, tx, src, dst)
	if err != nil {
		return MergeProjectResult{}, err
	}
	target := pa.Canonical
	res := MergeProjectResult{
		From: src,
		To:   target,
	}

	type docRow struct {
		id   string
		name string
		hash string
	}
	rows, err := tx.Query(ctx, `
		SELECT d.id, d.name, coalesce(r.content_hash, '')
		FROM documents d
		LEFT JOIN document_revisions r
		  ON r.document_id = d.id AND r.revision = d.current_revision
		WHERE d.project = $1
		ORDER BY d.name ASC
		FOR UPDATE OF d`, src)
	if err != nil {
		return MergeProjectResult{}, err
	}
	var srcDocs []docRow
	for rows.Next() {
		var d docRow
		if err := rows.Scan(&d.id, &d.name, &d.hash); err != nil {
			rows.Close()
			return MergeProjectResult{}, err
		}
		srcDocs = append(srcDocs, d)
	}
	if err := rows.Err(); err != nil {
		rows.Close()
		return MergeProjectResult{}, err
	}
	rows.Close()

	needRoadmapRefresh := false
	for _, d := range srcDocs {
		var existingID, existingHash string
		err := tx.QueryRow(ctx, `
			SELECT d.id, coalesce(r.content_hash, '')
			FROM documents d
			LEFT JOIN document_revisions r
			  ON r.document_id = d.id AND r.revision = d.current_revision
			WHERE d.project = $1 AND d.name = $2
			FOR UPDATE OF d`, target, d.name).Scan(&existingID, &existingHash)
		if err != nil && !errors.Is(err, pgx.ErrNoRows) {
			return MergeProjectResult{}, err
		}

		if errors.Is(err, pgx.ErrNoRows) {
			newID := target + "/" + d.name
			jobsMoved, err := moveDocumentTx(ctx, tx, d.id, newID, target, d.name)
			if err != nil {
				return MergeProjectResult{}, err
			}
			res.DocumentsMoved++
			res.JobsMoved += jobsMoved
			continue
		}

		if d.name == "roadmap" {
			jobsMoved, err := dropDuplicateDocumentTx(ctx, tx, d.id, existingID, target)
			if err != nil {
				return MergeProjectResult{}, err
			}
			res.RoadmapsDropped++
			res.JobsMoved += jobsMoved
			needRoadmapRefresh = true
			continue
		}

		if d.hash != "" && d.hash == existingHash {
			jobsMoved, err := dropDuplicateDocumentTx(ctx, tx, d.id, existingID, target)
			if err != nil {
				return MergeProjectResult{}, err
			}
			res.DocumentsDeduplicated++
			res.JobsMoved += jobsMoved
			continue
		}

		newName, err := pickUniqueDocNameTx(ctx, tx, target, d.name, src)
		if err != nil {
			return MergeProjectResult{}, err
		}
		newID := target + "/" + newName
		jobsMoved, err := moveDocumentTx(ctx, tx, d.id, newID, target, newName)
		if err != nil {
			return MergeProjectResult{}, err
		}
		res.DocumentsMoved++
		res.JobsMoved += jobsMoved
		res.DocumentsRenamed = append(res.DocumentsRenamed, RenamedDocument{
			FromID: d.id,
			ToID:   newID,
		})
	}

	tag, err := tx.Exec(ctx, `UPDATE notes SET project = $2 WHERE project = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.NotesMoved = tag.RowsAffected()

	tag, err = tx.Exec(ctx, `UPDATE benchmarks SET project = $2 WHERE project = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.BenchmarksMoved = tag.RowsAffected()

	tag, err = tx.Exec(ctx, `UPDATE chat_sessions SET project = $2 WHERE project = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.ChatsMoved = tag.RowsAffected()

	tag, err = tx.Exec(ctx, `UPDATE github_repos SET project = $2, updated_at = NOW() WHERE project = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.GitHubReposMoved = tag.RowsAffected()

	if _, err := tx.Exec(ctx, `
		INSERT INTO project_repos (project, repo_full_name, owner, updated_at)
		SELECT $2, repo_full_name, owner, updated_at
		FROM project_repos
		WHERE project = $1
		ON CONFLICT (project, repo_full_name) DO UPDATE SET
			owner = EXCLUDED.owner,
			updated_at = GREATEST(project_repos.updated_at, EXCLUDED.updated_at)`, src, target); err != nil {
		return MergeProjectResult{}, err
	}
	tag, err = tx.Exec(ctx, `DELETE FROM project_repos WHERE project = $1`, src)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.ProjectReposMoved = tag.RowsAffected()

	tag, err = tx.Exec(ctx, `UPDATE github_items SET project = $2 WHERE project = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.GitHubItemsMoved = tag.RowsAffected()

	tag, err = tx.Exec(ctx, `UPDATE learnings SET project = $2, updated_at = NOW() WHERE project = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.LearningsMoved = tag.RowsAffected()

	tag, err = tx.Exec(ctx, `UPDATE resources SET project = $2, updated_at = NOW() WHERE project = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.ResourcesMoved = tag.RowsAffected()

	tag, err = tx.Exec(ctx, `UPDATE reviews SET project = $2, updated_at = NOW() WHERE project = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.ReviewsMoved = tag.RowsAffected()

	tag, err = tx.Exec(ctx, `UPDATE tutorials SET project = $2, updated_at = NOW() WHERE project = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.TutorialsMoved = tag.RowsAffected()

	tag, err = tx.Exec(ctx, `DELETE FROM project_briefs WHERE project = $1`, src)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.BriefDeleted = tag.RowsAffected() > 0

	if _, err := tx.Exec(ctx, `
		DELETE FROM enrichment_jobs j
		WHERE j.target_kind = 'project' AND j.target_id = $1 AND j.status = 'pending'
		  AND EXISTS (
			SELECT 1 FROM enrichment_jobs e
			WHERE e.job_type = j.job_type
			  AND e.target_kind = 'project'
			  AND e.target_id = $2
			  AND e.status = 'pending'
		  )`, src, target); err != nil {
		return MergeProjectResult{}, err
	}
	tag, err = tx.Exec(ctx, `
		UPDATE enrichment_jobs
		SET target_id = $2, project = $2
		WHERE target_kind = 'project' AND target_id = $1`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.JobsMoved += tag.RowsAffected()

	tag, err = tx.Exec(ctx, `UPDATE enrichment_jobs SET project = $2 WHERE project = $1 AND target_kind <> 'org'`, src, target)
	if err != nil {
		return MergeProjectResult{}, err
	}
	res.JobsMoved += tag.RowsAffected()

	hasContent := res.DocumentsMoved > 0 || res.DocumentsDeduplicated > 0 || res.RoadmapsDropped > 0 ||
		res.NotesMoved > 0 || res.BenchmarksMoved > 0 || res.ChatsMoved > 0 ||
		res.GitHubReposMoved > 0 || res.ProjectReposMoved > 0 || res.GitHubItemsMoved > 0 || res.BriefDeleted
	if hasContent {
		if err := enqueueJobTx(ctx, tx, "refresh_brief", "project", target, target); err != nil {
			return MergeProjectResult{}, err
		}
	}

	if !needRoadmapRefresh && (res.ProjectReposMoved > 0 || res.GitHubReposMoved > 0) {
		if err := tx.QueryRow(ctx, `
			SELECT EXISTS (
				SELECT 1 FROM github_repos r
				LEFT JOIN project_repos pr ON pr.repo_full_name = r.full_name
				WHERE (pr.project = $1 OR r.project = $1)
				  AND NOT r.is_archived
				  AND r.sync_hash <> ''
			) AND NOT EXISTS (
				SELECT 1 FROM documents WHERE id = $2
			)`, target, target+"/roadmap").Scan(&needRoadmapRefresh); err != nil {
			return MergeProjectResult{}, err
		}
	}
	if needRoadmapRefresh {
		if err := enqueueJobTx(ctx, tx, "distill_project_roadmap", "project", target, target); err != nil {
			return MergeProjectResult{}, err
		}
	}

	if err := tx.Commit(ctx); err != nil {
		return MergeProjectResult{}, err
	}
	return res, nil
}

func moveDocumentTx(ctx context.Context, tx pgx.Tx, oldID, newID, targetProject, newName string) (int64, error) {
	if _, err := tx.Exec(ctx, `
		INSERT INTO documents (
			id, project, name, doc_type, title, summary, tags,
			current_revision, source_agent, created_at, updated_at
		)
		SELECT $2, $3, $4, doc_type, title, summary, tags,
		       current_revision, source_agent, created_at, updated_at
		FROM documents
		WHERE id = $1`, oldID, newID, targetProject, newName); err != nil {
		return 0, err
	}
	if _, err := tx.Exec(ctx, `UPDATE document_revisions SET document_id = $2 WHERE document_id = $1`, oldID, newID); err != nil {
		return 0, err
	}
	if _, err := tx.Exec(ctx, `
		UPDATE chunks
		SET id = $2 || '#' || section_index, document_id = $2
		WHERE document_id = $1`, oldID, newID); err != nil {
		return 0, err
	}
	jobsMoved, err := repointDocRefsTx(ctx, tx, oldID, newID, targetProject, false)
	if err != nil {
		return 0, err
	}
	if _, err := tx.Exec(ctx, `DELETE FROM documents WHERE id = $1`, oldID); err != nil {
		return 0, err
	}
	return jobsMoved, nil
}

func dropDuplicateDocumentTx(ctx context.Context, tx pgx.Tx, oldID, keepID, targetProject string) (int64, error) {
	jobsMoved, err := repointDocRefsTx(ctx, tx, oldID, keepID, targetProject, true)
	if err != nil {
		return 0, err
	}
	if _, err := tx.Exec(ctx, `DELETE FROM documents WHERE id = $1`, oldID); err != nil {
		return 0, err
	}
	return jobsMoved, nil
}

func repointDocRefsTx(ctx context.Context, tx pgx.Tx, oldID, newID, targetProject string, dropPendingJobs bool) (int64, error) {
	if _, err := tx.Exec(ctx, `UPDATE benchmarks SET document_id = $2 WHERE document_id = $1`, oldID, newID); err != nil {
		return 0, err
	}
	if _, err := tx.Exec(ctx, `UPDATE chat_sessions SET document_id = $2 WHERE document_id = $1`, oldID, newID); err != nil {
		return 0, err
	}

	// Preserve manual provenance and notes on colliding links before deleting oldID duplicates.
	if _, err := tx.Exec(ctx, `
		UPDATE record_links e
		SET source = 'manual',
		    note = CASE WHEN rl.note <> '' THEN rl.note ELSE e.note END
		FROM record_links rl
		WHERE rl.source_kind = 'doc' AND rl.source_id = $1 AND rl.source = 'manual'
		  AND e.source_kind = 'doc' AND e.source_id = $2 AND e.source <> 'manual'
		  AND e.target_kind = rl.target_kind
		  AND e.target_id = rl.target_id
		  AND e.relation = rl.relation`, oldID, newID); err != nil {
		return 0, err
	}
	if _, err := tx.Exec(ctx, `
		DELETE FROM record_links rl
		WHERE rl.source_kind = 'doc' AND rl.source_id = $1
		  AND (
			(rl.target_kind = 'doc' AND rl.target_id = $2)
			OR EXISTS (
				SELECT 1 FROM record_links e
				WHERE e.source_kind = 'doc' AND e.source_id = $2
				  AND e.target_kind = rl.target_kind
				  AND e.target_id = rl.target_id
				  AND e.relation = rl.relation
			)
		  )`, oldID, newID); err != nil {
		return 0, err
	}
	if _, err := tx.Exec(ctx, `UPDATE record_links SET source_id = $2 WHERE source_kind = 'doc' AND source_id = $1`, oldID, newID); err != nil {
		return 0, err
	}

	if _, err := tx.Exec(ctx, `
		UPDATE record_links e
		SET source = 'manual',
		    note = CASE WHEN rl.note <> '' THEN rl.note ELSE e.note END
		FROM record_links rl
		WHERE rl.target_kind = 'doc' AND rl.target_id = $1 AND rl.source = 'manual'
		  AND e.target_kind = 'doc' AND e.target_id = $2 AND e.source <> 'manual'
		  AND e.source_kind = rl.source_kind
		  AND e.source_id = rl.source_id
		  AND e.relation = rl.relation`, oldID, newID); err != nil {
		return 0, err
	}
	if _, err := tx.Exec(ctx, `
		DELETE FROM record_links rl
		WHERE rl.target_kind = 'doc' AND rl.target_id = $1
		  AND (
			(rl.source_kind = 'doc' AND rl.source_id = $2)
			OR EXISTS (
				SELECT 1 FROM record_links e
				WHERE e.source_kind = rl.source_kind
				  AND e.source_id = rl.source_id
				  AND e.target_kind = 'doc' AND e.target_id = $2
				  AND e.relation = rl.relation
			)
		  )`, oldID, newID); err != nil {
		return 0, err
	}
	if _, err := tx.Exec(ctx, `UPDATE record_links SET target_id = $2 WHERE target_kind = 'doc' AND target_id = $1`, oldID, newID); err != nil {
		return 0, err
	}

	if dropPendingJobs {
		if _, err := tx.Exec(ctx, `
			DELETE FROM enrichment_jobs
			WHERE target_kind = 'doc' AND target_id = $1 AND status = 'pending'`, oldID); err != nil {
			return 0, err
		}
	} else {
		if _, err := tx.Exec(ctx, `
			DELETE FROM enrichment_jobs j
			WHERE j.target_kind = 'doc' AND j.target_id = $1 AND j.status = 'pending'
			  AND EXISTS (
				SELECT 1 FROM enrichment_jobs e
				WHERE e.job_type = j.job_type
				  AND e.target_kind = 'doc'
				  AND e.target_id = $2
				  AND e.status = 'pending'
			  )`, oldID, newID); err != nil {
			return 0, err
		}
	}

	tag, err := tx.Exec(ctx, `
		UPDATE enrichment_jobs
		SET target_id = $2, project = $3
		WHERE target_kind = 'doc' AND target_id = $1`, oldID, newID, targetProject)
	if err != nil {
		return 0, err
	}
	return tag.RowsAffected(), nil
}

func pickUniqueDocNameTx(ctx context.Context, tx pgx.Tx, targetProject, baseName, fromProject string) (string, error) {
	base := baseName + "-" + fromProject
	for n := 1; ; n++ {
		candidate := base
		if n > 1 {
			candidate = fmt.Sprintf("%s-%d", base, n)
		}
		var exists bool
		if err := tx.QueryRow(ctx, `
			SELECT EXISTS (SELECT 1 FROM documents WHERE project IN ($1, $2) AND name = $3)`,
			targetProject, fromProject, candidate).Scan(&exists); err != nil {
			return "", err
		}
		if !exists {
			return candidate, nil
		}
	}
}
