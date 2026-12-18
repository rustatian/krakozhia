package store

import (
	"context"
	"time"
)

const (
	defaultRecentActivityLimit = 30
	maxRecentActivityLimit     = 64
)

// WorkspaceProjectSummary aggregates per-project knowledge base, review, tutorial, benchmark, and job metrics.
type WorkspaceProjectSummary struct {
	Project            string    `json:"project"`
	Documents          int64     `json:"documents"`
	Notes              int64     `json:"notes"`
	ActiveLearnings    int64     `json:"active_learnings"`
	CandidateLearnings int64     `json:"candidate_learnings"`
	OpenReviews        int64     `json:"open_reviews"`
	ActiveTutorials    int64     `json:"active_tutorials"`
	ActiveJobs         int64     `json:"active_jobs"`
	FailedJobs         int64     `json:"failed_jobs"`
	Benchmarks         int64     `json:"benchmarks"`
	LastUpdatedAt      time.Time `json:"last_updated_at"`
}

// ActivityRecord holds one historical workspace activity item synthesized across domain tables.
type ActivityRecord struct {
	Kind       string    `json:"kind"`
	Action     string    `json:"action"`
	Project    string    `json:"project"`
	TargetID   string    `json:"target_id"`
	Title      string    `json:"title"`
	Detail     string    `json:"detail"`
	OccurredAt time.Time `json:"occurred_at"`
}

// ListWorkspaceProjects returns unified per-project counts across all workspace tables,
// ordered by active work items first and then most recent activity.
func (s *Store) ListWorkspaceProjects(ctx context.Context) ([]WorkspaceProjectSummary, error) {
	rows, err := s.pool.Query(ctx, `
		WITH projects AS (
			SELECT project FROM documents WHERE project <> ''
			UNION
			SELECT project FROM notes WHERE project <> ''
			UNION
			SELECT project FROM learnings WHERE project <> ''
			UNION
			SELECT project FROM reviews WHERE project <> ''
			UNION
			SELECT project FROM tutorials WHERE project <> ''
			UNION
			SELECT project FROM benchmarks WHERE project <> ''
			UNION
			SELECT project FROM enrichment_jobs WHERE project <> ''
			UNION
			SELECT project FROM chat_sessions WHERE project <> ''
			UNION
			SELECT project FROM resources WHERE project <> ''
		),
		doc_agg AS (
			SELECT project, count(*) AS cnt, max(updated_at) AS last_at
			FROM documents
			WHERE project <> ''
			GROUP BY project
		),
		note_agg AS (
			SELECT project, count(*) AS cnt, max(updated_at) AS last_at
			FROM notes
			WHERE project <> ''
			GROUP BY project
		),
		learning_agg AS (
			SELECT project,
			       count(*) FILTER (WHERE status = 'active') AS active_cnt,
			       count(*) FILTER (WHERE status = 'candidate') AS cand_cnt,
			       max(updated_at) AS last_at
			FROM learnings
			WHERE project <> ''
			GROUP BY project
		),
		review_agg AS (
			SELECT project,
			       count(*) FILTER (WHERE status IN ('draft', 'open', 'changes_requested')) AS open_cnt,
			       max(updated_at) AS last_at
			FROM reviews
			WHERE project <> ''
			GROUP BY project
		),
		tut_agg AS (
			SELECT project,
			       count(*) FILTER (WHERE status IN ('requested', 'generating', 'ready')) AS active_cnt,
			       max(updated_at) AS last_at
			FROM tutorials
			WHERE project <> ''
			GROUP BY project
		),
		job_agg AS (
			SELECT project,
			       count(*) FILTER (WHERE status IN ('running', 'pending')) AS active_cnt,
			       count(*) FILTER (WHERE status = 'failed') AS failed_cnt,
			       max(updated_at) AS last_at
			FROM enrichment_jobs
			WHERE project <> ''
			GROUP BY project
		),
		bench_agg AS (
			SELECT project, count(*) AS cnt, max(recorded_at) AS last_at
			FROM benchmarks
			WHERE project <> ''
			GROUP BY project
		),
		chat_agg AS (
			SELECT project, max(updated_at) AS last_at
			FROM chat_sessions
			WHERE project <> ''
			GROUP BY project
		),
		res_agg AS (
			SELECT project, max(updated_at) AS last_at
			FROM resources
			WHERE project <> ''
			GROUP BY project
		)
		SELECT p.project,
		       coalesce(d.cnt, 0),
		       coalesce(n.cnt, 0),
		       coalesce(l.active_cnt, 0),
		       coalesce(l.cand_cnt, 0),
		       coalesce(rv.open_cnt, 0),
		       coalesce(t.active_cnt, 0),
		       coalesce(j.active_cnt, 0),
		       coalesce(j.failed_cnt, 0),
		       coalesce(b.cnt, 0),
		       coalesce(GREATEST(d.last_at, n.last_at, l.last_at, rv.last_at, t.last_at, j.last_at, b.last_at, c.last_at, rs.last_at), TO_TIMESTAMP(0)) AS last_updated_at
		FROM projects p
		LEFT JOIN doc_agg d ON d.project = p.project
		LEFT JOIN note_agg n ON n.project = p.project
		LEFT JOIN learning_agg l ON l.project = p.project
		LEFT JOIN review_agg rv ON rv.project = p.project
		LEFT JOIN tut_agg t ON t.project = p.project
		LEFT JOIN job_agg j ON j.project = p.project
		LEFT JOIN bench_agg b ON b.project = p.project
		LEFT JOIN chat_agg c ON c.project = p.project
		LEFT JOIN res_agg rs ON rs.project = p.project
		ORDER BY (coalesce(rv.open_cnt, 0) + coalesce(t.active_cnt, 0) + coalesce(l.cand_cnt, 0) + coalesce(j.active_cnt, 0) + coalesce(j.failed_cnt, 0)) DESC,
		         last_updated_at DESC,
		         p.project ASC`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []WorkspaceProjectSummary{}
	for rows.Next() {
		var item WorkspaceProjectSummary
		if err := rows.Scan(
			&item.Project,
			&item.Documents,
			&item.Notes,
			&item.ActiveLearnings,
			&item.CandidateLearnings,
			&item.OpenReviews,
			&item.ActiveTutorials,
			&item.ActiveJobs,
			&item.FailedJobs,
			&item.Benchmarks,
			&item.LastUpdatedAt,
		); err != nil {
			return nil, err
		}
		out = append(out, item)
	}
	return out, rows.Err()
}

// ListRecentActivity queries recent timeline milestones across reviews, audits, learnings, tutorials, documents, and benchmarks.
func (s *Store) ListRecentActivity(ctx context.Context, limit int) ([]ActivityRecord, error) {
	if limit <= 0 {
		limit = defaultRecentActivityLimit
	}
	limit = min(limit, maxRecentActivityLimit)

	rows, err := s.pool.Query(ctx, `
		(
			SELECT 'review' AS kind, status AS action, project, id AS target_id, title,
			       ('rev ' || current_revision::text || ' · ' || status) AS detail,
			       updated_at AS occurred_at
			FROM reviews
			ORDER BY updated_at DESC
			LIMIT $1
		)
		UNION ALL
		(
			SELECT 'audit' AS kind, a.status AS action, coalesce(r.project, ''), a.review_id AS target_id,
			       coalesce(r.title, a.review_id) AS title,
			       ('audit rev ' || a.revision::text || ' · ' || a.status) AS detail,
			       a.updated_at AS occurred_at
			FROM review_audits a
			LEFT JOIN reviews r ON r.id = a.review_id
			ORDER BY a.updated_at DESC
			LIMIT $1
		)
		UNION ALL
		(
			SELECT 'learning' AS kind, status AS action, project, id AS target_id, title,
			       (category || ' · ' || status) AS detail,
			       updated_at AS occurred_at
			FROM learnings
			ORDER BY updated_at DESC
			LIMIT $1
		)
		UNION ALL
		(
			SELECT 'tutorial' AS kind, status AS action, project, id AS target_id, title,
			       status AS detail,
			       updated_at AS occurred_at
			FROM tutorials
			ORDER BY updated_at DESC
			LIMIT $1
		)
		UNION ALL
		(
			SELECT 'document' AS kind, doc_type AS action, project, id AS target_id, title,
			       doc_type AS detail,
			       updated_at AS occurred_at
			FROM documents
			ORDER BY updated_at DESC
			LIMIT $1
		)
		UNION ALL
		(
			SELECT 'benchmark' AS kind, status AS action, project, id::text AS target_id,
			       (suite || ' / ' || metric) AS title,
			       (value::text || ' ' || unit) AS detail,
			       recorded_at AS occurred_at
			FROM benchmarks
			ORDER BY recorded_at DESC
			LIMIT $1
		)
		ORDER BY occurred_at DESC
		LIMIT $1`, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ActivityRecord{}
	for rows.Next() {
		var item ActivityRecord
		if err := rows.Scan(
			&item.Kind,
			&item.Action,
			&item.Project,
			&item.TargetID,
			&item.Title,
			&item.Detail,
			&item.OccurredAt,
		); err != nil {
			return nil, err
		}
		out = append(out, item)
	}
	return out, rows.Err()
}
