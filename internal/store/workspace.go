package store

import (
	"context"
	"time"
)

// WorkspaceProjectSummary holds review activity counts for one project.
type WorkspaceProjectSummary struct {
	Project       string    `json:"project"`
	OpenReviews   int64     `json:"open_reviews"`
	LastUpdatedAt time.Time `json:"last_updated_at"`
}

// WorkspaceActivityItem represents one review or audit activity item for the dashboard feed.
type WorkspaceActivityItem struct {
	Seq        uint64    `json:"seq"`
	Kind       string    `json:"kind"`
	Action     string    `json:"action"`
	Project    string    `json:"project"`
	TargetID   string    `json:"target_id"`
	Title      string    `json:"title"`
	Detail     string    `json:"detail"`
	OccurredAt time.Time `json:"occurred_at"`
}

// ListWorkspaceProjects aggregates open review counts and latest update timestamp per project.
func (s *Store) ListWorkspaceProjects(ctx context.Context) ([]WorkspaceProjectSummary, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT
			project,
			COUNT(*) FILTER (WHERE status IN ('draft', 'open', 'changes_requested', 'approved')) AS open_reviews,
			MAX(updated_at) AS last_updated_at
		FROM reviews
		GROUP BY project
		ORDER BY open_reviews DESC, last_updated_at DESC, project ASC`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []WorkspaceProjectSummary{}
	for rows.Next() {
		var p WorkspaceProjectSummary
		if err := rows.Scan(&p.Project, &p.OpenReviews, &p.LastUpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, p)
	}
	return out, rows.Err()
}

// ListRecentActivity returns the most recent review and audit updates for initial dashboard seeding.
func (s *Store) ListRecentActivity(ctx context.Context, limit int) ([]WorkspaceActivityItem, error) {
	if limit <= 0 {
		limit = 20
	}
	if limit > 100 {
		limit = 100
	}
	rows, err := s.pool.Query(ctx, `
		WITH events AS (
			SELECT
				'review' AS kind,
				status AS action,
				project,
				id AS target_id,
				title,
				'rev ' || current_revision::text AS detail,
				updated_at AS occurred_at
			FROM reviews
			UNION ALL
			SELECT
				'audit' AS kind,
				a.status AS action,
				r.project,
				a.review_id AS target_id,
				r.title,
				a.mode || ' rev ' || a.revision::text AS detail,
				a.updated_at AS occurred_at
			FROM review_audits a
			JOIN reviews r ON r.id = a.review_id
		)
		SELECT kind, action, project, target_id, title, detail, occurred_at
		FROM events
		ORDER BY occurred_at DESC, kind ASC, target_id ASC
		LIMIT $1`, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []WorkspaceActivityItem{}
	for rows.Next() {
		var item WorkspaceActivityItem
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
