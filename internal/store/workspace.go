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
	OpenPRs            int64     `json:"open_prs"`
	OpenIssues         int64     `json:"open_issues"`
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
		WITH job_scope AS (
			SELECT id, project, status, updated_at
			FROM enrichment_jobs
			WHERE project <> '' AND target_kind <> 'github'
			UNION
			SELECT j.id, pr.project, j.status, j.updated_at
			FROM enrichment_jobs j
			JOIN github_items gi ON j.target_kind = 'github' AND gi.id = j.target_id
			JOIN project_repos pr ON pr.repo_full_name = gi.repo_full_name
			WHERE pr.project <> ''
		),
		per_table AS (
			SELECT project,
			       count(*) AS docs, 0::bigint AS notes,
			       0::bigint AS active_learnings, 0::bigint AS cand_learnings,
			       0::bigint AS open_reviews, 0::bigint AS active_tutorials,
			       0::bigint AS active_jobs, 0::bigint AS failed_jobs,
			       0::bigint AS benchmarks, max(updated_at) AS last_at
			FROM documents
			WHERE project <> ''
			GROUP BY project
			UNION ALL
			SELECT project,
			       0, count(*),
			       0, 0,
			       0, 0,
			       0, 0,
			       0, max(updated_at)
			FROM notes
			WHERE project <> ''
			GROUP BY project
			UNION ALL
			SELECT project,
			       0, 0,
			       count(*) FILTER (WHERE status = 'active'),
			       count(*) FILTER (WHERE status = 'candidate'),
			       0, 0,
			       0, 0,
			       0, max(updated_at)
			FROM learnings
			WHERE project <> ''
			GROUP BY project
			UNION ALL
			SELECT project,
			       0, 0,
			       0, 0,
			       count(*) FILTER (WHERE status IN ('draft', 'open', 'changes_requested')),
			       0,
			       0, 0,
			       0, max(updated_at)
			FROM reviews
			WHERE project <> ''
			GROUP BY project
			UNION ALL
			SELECT project,
			       0, 0,
			       0, 0,
			       0, count(*) FILTER (WHERE status IN ('requested', 'generating', 'ready')),
			       0, 0,
			       0, max(updated_at)
			FROM tutorials
			WHERE project <> ''
			GROUP BY project
			UNION ALL
			SELECT project,
			       0, 0,
			       0, 0,
			       0, 0,
			       count(*) FILTER (WHERE status IN ('running', 'pending')),
			       count(*) FILTER (WHERE status = 'failed'),
			       0, max(updated_at)
			FROM job_scope
			GROUP BY project
			UNION ALL
			SELECT project,
			       0, 0,
			       0, 0,
			       0, 0,
			       0, 0,
			       count(*), max(recorded_at)
			FROM benchmarks
			WHERE project <> ''
			GROUP BY project
			UNION ALL
			SELECT project,
			       0, 0,
			       0, 0,
			       0, 0,
			       0, 0,
			       0, max(updated_at)
			FROM chat_sessions
			WHERE project <> ''
			GROUP BY project
			UNION ALL
			SELECT project,
			       0, 0,
			       0, 0,
			       0, 0,
			       0, 0,
			       0, max(updated_at)
			FROM resources
			WHERE project <> ''
			GROUP BY project
		),
		kb_projects AS (
			SELECT project,
			       sum(docs)::bigint AS docs,
			       sum(notes)::bigint AS notes,
			       sum(active_learnings)::bigint AS active_learnings,
			       sum(cand_learnings)::bigint AS cand_learnings,
			       sum(open_reviews)::bigint AS open_reviews,
			       sum(active_tutorials)::bigint AS active_tutorials,
			       sum(active_jobs)::bigint AS active_jobs,
			       sum(failed_jobs)::bigint AS failed_jobs,
			       sum(benchmarks)::bigint AS benchmarks,
			       coalesce(max(last_at), TO_TIMESTAMP(0)) AS last_updated_at
			FROM per_table
			GROUP BY project
		),
		project_repo_map AS (
			SELECT project, repo_full_name
			FROM project_repos
			WHERE project <> ''
			UNION
			SELECT project, full_name AS repo_full_name
			FROM github_repos
			WHERE project <> ''
		),
		github_counts AS (
			SELECT m.project,
			       count(*) FILTER (WHERE gi.kind = 'pr')::bigint AS open_prs,
			       count(*) FILTER (WHERE gi.kind = 'issue')::bigint AS open_issues
			FROM project_repo_map m
			JOIN github_repos gr ON gr.full_name = m.repo_full_name AND NOT gr.is_archived
			JOIN github_items gi ON gi.repo_full_name = gr.full_name AND gi.state IN ('open', 'draft')
			GROUP BY m.project
		)
		SELECT kp.project,
		       kp.docs,
		       kp.notes,
		       kp.active_learnings,
		       kp.cand_learnings,
		       kp.open_reviews,
		       kp.active_tutorials,
		       kp.active_jobs,
		       kp.failed_jobs,
		       kp.benchmarks,
		       coalesce(gc.open_prs, 0)::bigint,
		       coalesce(gc.open_issues, 0)::bigint,
		       kp.last_updated_at
		FROM kb_projects kp
		LEFT JOIN github_counts gc ON gc.project = kp.project
		ORDER BY (kp.open_reviews + kp.active_tutorials + kp.cand_learnings + kp.active_jobs + kp.failed_jobs) DESC,
		         kp.last_updated_at DESC,
		         kp.project ASC`)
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
			&item.OpenPRs,
			&item.OpenIssues,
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
