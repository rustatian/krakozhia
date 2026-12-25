//! Workspace snapshot and review summary queries backed by the single JSONB `reviews` table.

use chrono::{DateTime, Utc};
use krakozhia_protocol::events::{
    WorkspaceActivityItem, WorkspaceActivityKind, WorkspaceHealth, WorkspaceProjectSummary,
    WorkspaceSnapshot,
};
use krakozhia_protocol::review::ReviewSummary;
use sqlx::Row;

use super::reviews::ReviewState;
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

    /// Loads one review summary from the JSONB `reviews` table.
    pub async fn review_summary(&self, review_id: &str) -> Result<ReviewSummary, StoreError> {
        let state = self.get_review_state(review_id).await?;
        Ok(state.to_summary(""))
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
        let clamped_limit = if limit <= 0 { 20 } else { limit.min(100) } as usize;
        let fetch_cap = (clamped_limit as i64).min(100);
        let rows =
            sqlx::query("SELECT state FROM reviews ORDER BY updated_at DESC, id ASC LIMIT $1")
                .bind(fetch_cap)
                .fetch_all(&self.pool)
                .await?;

        let mut events: Vec<WorkspaceActivityItem> = Vec::new();
        for row in rows {
            let state_json: sqlx::types::Json<ReviewState> = row.try_get("state")?;
            let state = state_json.0;
            events.push(WorkspaceActivityItem {
                seq: 0,
                kind: WorkspaceActivityKind::Review,
                action: state.review.status.as_str().to_string(),
                project: state.review.project.clone(),
                target_id: state.review.id.clone(),
                title: state.review.title.clone(),
                detail: format!("rev {}", state.review.current_revision),
                occurred_at: Some(state.review.updated_at),
            });
            for stored_audit in &state.audits {
                let a = &stored_audit.audit;
                events.push(WorkspaceActivityItem {
                    seq: 0,
                    kind: WorkspaceActivityKind::Audit,
                    action: a.status.as_str().to_string(),
                    project: state.review.project.clone(),
                    target_id: state.review.id.clone(),
                    title: state.review.title.clone(),
                    detail: format!("{} rev {}", a.mode.as_str(), a.revision),
                    occurred_at: Some(a.updated_at),
                });
            }
        }

        events.sort_by(|a, b| {
            let ta: DateTime<Utc> = a.occurred_at.unwrap_or_else(Utc::now);
            let tb: DateTime<Utc> = b.occurred_at.unwrap_or_else(Utc::now);
            tb.cmp(&ta)
                .then_with(|| activity_kind_rank(a.kind).cmp(&activity_kind_rank(b.kind)))
                .then_with(|| a.target_id.cmp(&b.target_id))
        });
        events.truncate(clamped_limit);
        Ok(events)
    }
}

const fn activity_kind_rank(kind: WorkspaceActivityKind) -> u8 {
    match kind {
        WorkspaceActivityKind::Review => 0,
        WorkspaceActivityKind::Audit => 1,
    }
}
