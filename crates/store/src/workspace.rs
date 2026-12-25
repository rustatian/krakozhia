//! Workspace snapshot and review summary queries.

use krakozhia_protocol::events::{
    WorkspaceActivityItem, WorkspaceActivityKind, WorkspaceHealth, WorkspaceProjectSummary,
    WorkspaceSnapshot,
};
use krakozhia_protocol::review::ReviewSummary;
use sqlx::Row;

use super::reviews::decode::decode_review_summary_row;
use super::{Store, StoreError};

impl Store {
    /// Builds the initial workspace snapshot excluding archived reviews from the review list.
    pub async fn workspace_snapshot(
        &self,
        reviews_limit: i64,
        activity_limit: i64,
    ) -> Result<WorkspaceSnapshot, StoreError> {
        let stats = self.stats().await?;
        let reviews = self.list_reviews(None, None, false, reviews_limit).await?;
        let projects = self.list_workspace_projects().await?;
        let recent_activity = self.list_recent_activity(activity_limit).await?;
        Ok(WorkspaceSnapshot {
            seq: 0,
            health: WorkspaceHealth {
                database_status: "ok".to_string(),
                ..Default::default()
            },
            stats,
            reviews,
            projects,
            recent_activity,
        })
    }

    /// Loads one review summary row with latest file counts and audit summary.
    pub async fn review_summary(&self, review_id: &str) -> Result<ReviewSummary, StoreError> {
        let clean_id = review_id.trim();
        if clean_id.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review id is required".to_string(),
            ));
        }

        let row = sqlx::query(
            "SELECT r.id, r.project, r.repo_full_name, r.title, r.branch, r.base_ref, r.base_sha,
                    r.design_doc_md, r.status, r.current_revision, r.created_at, r.updated_at,
                    COALESCE(f.file_count, 0)::int AS file_count,
                    COALESCE(f.added_lines, 0)::int AS added_lines,
                    COALESCE(f.deleted_lines, 0)::int AS deleted_lines,
                    COALESCE(rev.status, 'draft') AS latest_revision_status
             FROM reviews r
             LEFT JOIN review_revisions rev
               ON rev.review_id = r.id AND rev.revision = r.current_revision
             LEFT JOIN (
                 SELECT review_id, revision,
                        COUNT(*) FILTER (WHERE change_type <> 'context') AS file_count,
                        COALESCE(SUM(added_lines), 0) AS added_lines,
                        COALESCE(SUM(deleted_lines), 0) AS deleted_lines
                 FROM review_files
                 WHERE review_id = $1
                 GROUP BY review_id, revision
             ) f ON f.review_id = r.id AND f.revision = r.current_revision
             WHERE r.id = $1",
        )
        .bind(clean_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "review \"{clean_id}\" not found"
            )));
        };

        let mut summary = decode_review_summary_row(&row)?;
        let audit_map = self
            .load_audit_summaries(std::slice::from_ref(&summary.review.id))
            .await?;
        summary.audit_summary = audit_map.get(&summary.review.id).cloned();
        Ok(summary)
    }

    async fn list_workspace_projects(&self) -> Result<Vec<WorkspaceProjectSummary>, StoreError> {
        let rows = sqlx::query(
            "SELECT project,
                    COUNT(*) FILTER (
                        WHERE status IN ('draft', 'open', 'changes_requested', 'approved')
                    ) AS open_reviews,
                    MAX(updated_at) AS last_updated_at
             FROM reviews
             GROUP BY project
             ORDER BY open_reviews DESC, last_updated_at DESC, project ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(WorkspaceProjectSummary {
                project: row.try_get("project")?,
                open_reviews: row.try_get("open_reviews")?,
                last_updated_at: Some(row.try_get("last_updated_at")?),
            });
        }
        Ok(out)
    }

    async fn list_recent_activity(
        &self,
        limit: i64,
    ) -> Result<Vec<WorkspaceActivityItem>, StoreError> {
        let clamped_limit = if limit <= 0 { 20 } else { limit.min(100) };
        let rows = sqlx::query(
            "WITH events AS (
                 SELECT 'review' AS kind,
                        status AS action,
                        project,
                        id AS target_id,
                        title,
                        'rev ' || current_revision::text AS detail,
                        updated_at AS occurred_at
                 FROM reviews
                 UNION ALL
                 SELECT 'audit' AS kind,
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
             LIMIT $1",
        )
        .bind(clamped_limit)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let kind_raw: String = row.try_get("kind")?;
            let kind = if kind_raw == "audit" {
                WorkspaceActivityKind::Audit
            } else {
                WorkspaceActivityKind::Review
            };
            out.push(WorkspaceActivityItem {
                seq: 0,
                kind,
                action: row.try_get("action")?,
                project: row.try_get("project")?,
                target_id: row.try_get("target_id")?,
                title: row.try_get("title")?,
                detail: row.try_get("detail")?,
                occurred_at: Some(row.try_get("occurred_at")?),
            });
        }
        Ok(out)
    }
}
