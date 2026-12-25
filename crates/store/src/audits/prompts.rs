//! Prompt archive key history persistence backed by RustFS.

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::ReviewAuditPromptPhase;
use sqlx::{Postgres, Transaction};

use super::decode::decode_prompt_record_row;
use crate::{Store, StoreError, normalize_node_key};

/// Stored metadata row pointing to one compressed prompt archive in RustFS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPromptRecord {
    /// Database row identifier.
    pub id: i64,
    /// Owning audit identifier.
    pub audit_id: String,
    /// Graph node key.
    pub node_key: String,
    /// Per-phase attempt number.
    pub attempt: i32,
    /// Prompt phase.
    pub phase: ReviewAuditPromptPhase,
    /// RustFS key pointing to the compressed `PromptArchive`.
    pub artifact_key: String,
    /// Creation timestamp.
    pub created_at: DateTime<Utc>,
}

/// Result returned after recording one prompt archive key attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedPrompt {
    /// Database row identifier.
    pub id: i64,
    /// 1-based attempt number for this `(audit_id, node_key, phase)`.
    pub attempt: i32,
}

impl Store {
    /// Records an immutable prompt archive `artifact_key` outside a transaction.
    pub async fn record_audit_prompt_key(
        &self,
        audit_id: &str,
        node_key: &str,
        phase: ReviewAuditPromptPhase,
        artifact_key: &str,
    ) -> Result<RecordedPrompt, StoreError> {
        let mut tx = self.pool.begin().await?;
        let recorded =
            insert_prompt_key_tx(&mut tx, audit_id, node_key, phase, artifact_key).await?;
        tx.commit().await?;
        Ok(recorded)
    }

    /// Lists recorded prompt archive entries for an audit, optionally filtered by `node_key`.
    pub async fn get_audit_prompts(
        &self,
        audit_id: &str,
        node_key: Option<&str>,
    ) -> Result<Vec<StoredPromptRecord>, StoreError> {
        let clean_audit = audit_id.trim();
        if clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "audit_id is required".to_string(),
            ));
        }
        let clean_node = match node_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => normalize_node_key(raw)?,
            None => String::new(),
        };
        let rows = sqlx::query(
            "SELECT id, audit_id, node_key, attempt, phase, artifact_key, created_at
             FROM review_audit_prompt_history
             WHERE audit_id = $1 AND ($2 = '' OR node_key = $2)
             ORDER BY id DESC",
        )
        .bind(clean_audit)
        .bind(clean_node)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(decode_prompt_record_row).collect()
    }
}

pub(crate) async fn insert_prompt_key_tx(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
    node_key: &str,
    phase: ReviewAuditPromptPhase,
    artifact_key: &str,
) -> Result<RecordedPrompt, StoreError> {
    let clean_audit = audit_id.trim();
    let clean_node = normalize_node_key(node_key)?;
    let clean_key = artifact_key.trim();
    if clean_audit.is_empty() || clean_key.is_empty() {
        return Err(StoreError::InvalidArgument(
            "audit_id and artifact_key are required".to_string(),
        ));
    }

    let existing: Option<(i64, i32)> = sqlx::query_as(
        "SELECT id, attempt
         FROM review_audit_prompt_history
         WHERE audit_id = $1 AND node_key = $2 AND phase = $3 AND artifact_key = $4
         LIMIT 1",
    )
    .bind(clean_audit)
    .bind(&clean_node)
    .bind(phase.as_str())
    .bind(clean_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((id, attempt)) = existing {
        return Ok(RecordedPrompt { id, attempt });
    }

    let (next_attempt,): (i32,) = sqlx::query_as(
        "SELECT COALESCE(MAX(attempt), 0)::int + 1
         FROM review_audit_prompt_history
         WHERE audit_id = $1 AND node_key = $2 AND phase = $3",
    )
    .bind(clean_audit)
    .bind(&clean_node)
    .bind(phase.as_str())
    .fetch_one(&mut **tx)
    .await?;

    let (id,): (i64,) = sqlx::query_as(
        "INSERT INTO review_audit_prompt_history (
            audit_id, node_key, attempt, phase, prompt_md, artifact_key
        ) VALUES ($1, $2, $3, $4, '', $5)
        RETURNING id",
    )
    .bind(clean_audit)
    .bind(&clean_node)
    .bind(next_attempt)
    .bind(phase.as_str())
    .bind(clean_key)
    .fetch_one(&mut **tx)
    .await?;

    Ok(RecordedPrompt {
        id,
        attempt: next_attempt,
    })
}
