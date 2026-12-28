//! Idempotent PostgreSQL upsert and retrieval for persisted review history.

use std::collections::BTreeMap;

use krakozhia_protocol::audit::{ReviewAudit, ReviewAuditDetailResponse, ReviewAuditRun};
use krakozhia_protocol::error::validate_review_id;
use krakozhia_protocol::kb::{
    KbReviewDetailResponse, KbReviewSyncPayload, repo_slug_from_full_name, sanitize_kb_project_slug,
};
use krakozhia_protocol::review::{Review, ReviewRevision, normalize_repo_full_name};
use pgvector::Vector;
use sqlx::{Postgres, Row, Transaction};

use super::{build_finding_search_text, decode_finding_row, normalize_review_project_slug};
use crate::store::kb::{find_kb_project_slug_by_repo_tx, lock_kb_projects_tx, validate_vector};
use crate::store::{Store, StoreError, api_err, parse_enum};

/// Existing persisted embedding metadata for one finding, used to skip redundant re-embedding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingFindingEmbedding {
    pub embedding_sha256: String,
    pub embedding_model: String,
    pub has_embedding: bool,
}

/// Optional freshly computed embedding for one finding during sync.
#[derive(Debug, Clone)]
pub struct FindingEmbeddingUpdate {
    pub vector: Vec<f32>,
    pub embedding_model: String,
}

/// Summary returned after one atomic review sync transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReviewSyncResult {
    pub project_slug: String,
    pub revisions_synced: usize,
    pub audits_synced: usize,
    pub findings_synced: usize,
}

async fn resolve_or_create_review_project_tx(
    tx: &mut Transaction<'_, Postgres>,
    raw_project: &str,
    repo_full_name: &str,
) -> Result<String, StoreError> {
    if repo_full_name.is_empty() {
        let slug = normalize_review_project_slug(raw_project);
        let name = match raw_project.trim() {
            "" => slug.as_str(),
            trimmed => trimmed,
        };
        sqlx::query(
            "INSERT INTO kb_projects (slug, name, repo_full_name)
             VALUES ($1, $2, '')
             ON CONFLICT (slug) DO NOTHING",
        )
        .bind(&slug)
        .bind(name)
        .execute(&mut **tx)
        .await?;
        return Ok(slug);
    }

    if let Some(existing_slug) = find_kb_project_slug_by_repo_tx(tx, repo_full_name).await? {
        return Ok(existing_slug);
    }

    lock_kb_projects_tx(tx).await?;
    if let Some(existing_slug) = find_kb_project_slug_by_repo_tx(tx, repo_full_name).await? {
        return Ok(existing_slug);
    }

    let mut candidates = Vec::with_capacity(3);
    for candidate in [
        repo_slug_from_full_name(repo_full_name),
        sanitize_kb_project_slug(raw_project),
        sanitize_kb_project_slug(&repo_full_name.replace('/', "-")),
    ]
    .into_iter()
    .flatten()
    {
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }

    for candidate in candidates {
        let existing_repo: Option<String> =
            sqlx::query_scalar("SELECT repo_full_name FROM kb_projects WHERE slug = $1")
                .bind(&candidate)
                .fetch_optional(&mut **tx)
                .await?;
        match existing_repo {
            None => {
                sqlx::query(
                    "INSERT INTO kb_projects (slug, name, repo_full_name)
                     VALUES ($1, $1, $2)",
                )
                .bind(&candidate)
                .bind(repo_full_name)
                .execute(&mut **tx)
                .await?;
                return Ok(candidate);
            }
            Some(repo) if repo.eq_ignore_ascii_case(repo_full_name) => {
                return Ok(candidate);
            }
            Some(repo) if repo.is_empty() && candidate != "general" => {
                sqlx::query(
                    "UPDATE kb_projects
                     SET repo_full_name = $2, updated_at = NOW()
                     WHERE slug = $1 AND repo_full_name = ''",
                )
                .bind(&candidate)
                .bind(repo_full_name)
                .execute(&mut **tx)
                .await?;
                return Ok(candidate);
            }
            Some(_) => {}
        }
    }

    Err(StoreError::InvalidArgument(format!(
        "cannot allocate unique project slug for repo_full_name \"{repo_full_name}\""
    )))
}

impl Store {
    /// Returns existing finding embedding metadata for `review_id` keyed by `finding_id`.
    pub(crate) async fn fetch_existing_finding_embeddings(
        &self,
        review_id: &str,
    ) -> Result<BTreeMap<i64, ExistingFindingEmbedding>, StoreError> {
        let review_id = review_id.trim();
        validate_review_id(review_id).map_err(api_err)?;
        let rows = sqlx::query(
            "SELECT finding_id, embedding_sha256, embedding_model, (embedding IS NOT NULL) AS has_embedding
             FROM kb_review_findings
             WHERE review_id = $1",
        )
        .bind(review_id)
        .fetch_all(&self.pool)
        .await?;
        let mut out = BTreeMap::new();
        for row in rows {
            out.insert(
                row.get("finding_id"),
                ExistingFindingEmbedding {
                    embedding_sha256: row.get("embedding_sha256"),
                    embedding_model: row.get("embedding_model"),
                    has_embedding: row.get("has_embedding"),
                },
            );
        }
        Ok(out)
    }

    /// Atomically upserts a complete review snapshot (project, review, revisions, audits, findings).
    pub(crate) async fn upsert_review_sync(
        &self,
        payload: &KbReviewSyncPayload,
        embeddings: &BTreeMap<i64, FindingEmbeddingUpdate>,
    ) -> Result<ReviewSyncResult, StoreError> {
        let review_id = payload.review.id.trim();
        validate_review_id(review_id).map_err(api_err)?;
        for update in embeddings.values() {
            validate_vector(&update.vector)?;
        }
        let repo_full_name = normalize_repo_full_name(&payload.review.repo_full_name);

        let mut tx = self.pool.begin().await?;
        let project_slug =
            resolve_or_create_review_project_tx(&mut tx, &payload.review.project, &repo_full_name)
                .await?;

        sqlx::query(
            "INSERT INTO kb_reviews (
                id, project_slug, repo_full_name, title, branch, base_ref, base_sha,
                status, depth, current_revision, file_count, added_lines, deleted_lines,
                created_at, updated_at
            ) VALUES (
                $1, $2, $3, $4, $5, $6, $7,
                $8, $9, $10, $11, $12, $13,
                $14, $15
            )
            ON CONFLICT (id) DO UPDATE SET
                project_slug = EXCLUDED.project_slug,
                repo_full_name = EXCLUDED.repo_full_name,
                title = EXCLUDED.title,
                branch = EXCLUDED.branch,
                base_ref = EXCLUDED.base_ref,
                base_sha = EXCLUDED.base_sha,
                status = EXCLUDED.status,
                depth = EXCLUDED.depth,
                current_revision = EXCLUDED.current_revision,
                file_count = EXCLUDED.file_count,
                added_lines = EXCLUDED.added_lines,
                deleted_lines = EXCLUDED.deleted_lines,
                updated_at = EXCLUDED.updated_at",
        )
        .bind(review_id)
        .bind(&project_slug)
        .bind(&repo_full_name)
        .bind(payload.review.title.trim())
        .bind(payload.review.branch.trim())
        .bind(payload.review.base_ref.trim())
        .bind(payload.review.base_sha.trim())
        .bind(payload.review.status.as_str())
        .bind(payload.review.depth.as_str())
        .bind(payload.review.current_revision)
        .bind(payload.file_count)
        .bind(payload.added_lines)
        .bind(payload.deleted_lines)
        .bind(payload.review.created_at)
        .bind(payload.review.updated_at)
        .execute(&mut *tx)
        .await?;

        let mut result = ReviewSyncResult {
            project_slug,
            ..Default::default()
        };

        for rev in &payload.revisions {
            sqlx::query(
                "INSERT INTO kb_review_revisions (
                    review_id, revision, base_sha, head_sha, summary_md, step_summary_md,
                    snapshot_origin, depth, created_at
                ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                ON CONFLICT (review_id, revision) DO UPDATE SET
                    base_sha = EXCLUDED.base_sha,
                    head_sha = EXCLUDED.head_sha,
                    summary_md = EXCLUDED.summary_md,
                    step_summary_md = EXCLUDED.step_summary_md,
                    snapshot_origin = EXCLUDED.snapshot_origin,
                    depth = EXCLUDED.depth",
            )
            .bind(review_id)
            .bind(rev.revision)
            .bind(rev.base_sha.trim())
            .bind(rev.head_sha.trim())
            .bind(&rev.summary_md)
            .bind(&rev.step_summary_md)
            .bind(rev.snapshot_origin.as_str())
            .bind(rev.depth.as_str())
            .bind(rev.created_at)
            .execute(&mut *tx)
            .await?;
            result.revisions_synced += 1;
        }

        for audit_detail in &payload.audits {
            let audit = &audit_detail.audit;
            let audit_id = audit.id.trim();
            if audit_id.is_empty() {
                continue;
            }
            sqlx::query(
                "INSERT INTO kb_review_audits (
                    id, review_id, revision, mode, depth, base_revision, status,
                    summary_md, error_message, runs_json, created_at, updated_at
                ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                ON CONFLICT (id) DO UPDATE SET
                    mode = EXCLUDED.mode,
                    depth = EXCLUDED.depth,
                    base_revision = EXCLUDED.base_revision,
                    status = EXCLUDED.status,
                    summary_md = EXCLUDED.summary_md,
                    error_message = EXCLUDED.error_message,
                    runs_json = EXCLUDED.runs_json,
                    updated_at = EXCLUDED.updated_at",
            )
            .bind(audit_id)
            .bind(review_id)
            .bind(audit.revision)
            .bind(audit.mode.as_str())
            .bind(audit.depth.as_str())
            .bind(audit.base_revision)
            .bind(audit.status.as_str())
            .bind(&audit.summary_md)
            .bind(&audit.error_message)
            .bind(sqlx::types::Json(&audit_detail.runs))
            .bind(audit.created_at)
            .bind(audit.updated_at)
            .execute(&mut *tx)
            .await?;
            result.audits_synced += 1;

            for finding in &audit_detail.findings {
                let verification_status = finding.verification_status;
                let verifier_note = finding.verifier_note.trim();
                let prepared = build_finding_search_text(finding);
                let embed_update = embeddings.get(&finding.id);
                let new_vector = embed_update.map(|u| Vector::from(u.vector.clone()));
                let new_model = embed_update.map(|u| u.embedding_model.as_str());

                sqlx::query(
                    "INSERT INTO kb_review_findings (
                        review_id, finding_id, audit_id, revision, node_key, found_by_nodes,
                        anchor_verified, duplicate_of_id, severity, original_severity,
                        likelihood, category, file_path, side, start_line, end_line,
                        code_snippet, title, body_md, trigger_md, suggested_fix_md,
                        references_json, verification_status, verifier_note, dispute_note,
                        human_decision, fixed_in_revision, embedding_sha256, embedding_model,
                        search_text, embedding, created_at, updated_at
                    ) VALUES (
                        $1, $2, $3, $4, $5, $6,
                        $7, $8, $9, $10,
                        $11, $12, $13, $14, $15, $16,
                        $17, $18, $19, $20, $21,
                        $22, $23, $24, $25,
                        $26, $27, $28, $29,
                        $30, $31, $32, $33
                    )
                    ON CONFLICT (review_id, finding_id) DO UPDATE SET
                        audit_id = EXCLUDED.audit_id,
                        revision = EXCLUDED.revision,
                        node_key = EXCLUDED.node_key,
                        found_by_nodes = EXCLUDED.found_by_nodes,
                        anchor_verified = EXCLUDED.anchor_verified,
                        duplicate_of_id = EXCLUDED.duplicate_of_id,
                        severity = EXCLUDED.severity,
                        original_severity = EXCLUDED.original_severity,
                        likelihood = EXCLUDED.likelihood,
                        category = EXCLUDED.category,
                        file_path = EXCLUDED.file_path,
                        side = EXCLUDED.side,
                        start_line = EXCLUDED.start_line,
                        end_line = EXCLUDED.end_line,
                        code_snippet = EXCLUDED.code_snippet,
                        title = EXCLUDED.title,
                        body_md = EXCLUDED.body_md,
                        trigger_md = EXCLUDED.trigger_md,
                        suggested_fix_md = EXCLUDED.suggested_fix_md,
                        references_json = EXCLUDED.references_json,
                        verification_status = EXCLUDED.verification_status,
                        verifier_note = EXCLUDED.verifier_note,
                        dispute_note = EXCLUDED.dispute_note,
                        human_decision = EXCLUDED.human_decision,
                        fixed_in_revision = EXCLUDED.fixed_in_revision,
                        search_text = EXCLUDED.search_text,
                        embedding = CASE
                            WHEN EXCLUDED.embedding IS NOT NULL THEN EXCLUDED.embedding
                            WHEN kb_review_findings.embedding_sha256 = EXCLUDED.embedding_sha256 THEN kb_review_findings.embedding
                            ELSE NULL
                        END,
                        embedding_model = CASE
                            WHEN EXCLUDED.embedding IS NOT NULL THEN EXCLUDED.embedding_model
                            WHEN kb_review_findings.embedding_sha256 = EXCLUDED.embedding_sha256 THEN kb_review_findings.embedding_model
                            ELSE ''
                        END,
                        embedding_sha256 = EXCLUDED.embedding_sha256,
                        updated_at = EXCLUDED.updated_at",
                )
                .bind(review_id)
                .bind(finding.id)
                .bind(audit_id)
                .bind(finding.revision)
                .bind(&finding.node_key)
                .bind(&finding.found_by_nodes)
                .bind(finding.anchor_verified)
                .bind(finding.duplicate_of_id)
                .bind(finding.severity.as_str())
                .bind(finding.original_severity.map(|s| s.as_str()))
                .bind(finding.likelihood.as_str())
                .bind(finding.category.as_str())
                .bind(&finding.file_path)
                .bind(finding.side.as_str())
                .bind(finding.start_line)
                .bind(finding.end_line)
                .bind(&finding.code_snippet)
                .bind(&finding.title)
                .bind(&finding.body_md)
                .bind(&finding.trigger_md)
                .bind(&finding.suggested_fix_md)
                .bind(sqlx::types::Json(&finding.references))
                .bind(verification_status.as_str())
                .bind(verifier_note)
                .bind(&finding.dispute_note)
                .bind(finding.human_decision.as_str())
                .bind(finding.fixed_in_revision)
                .bind(&prepared.sha256)
                .bind(new_model.unwrap_or(""))
                .bind(&prepared.text)
                .bind(new_vector)
                .bind(finding.created_at)
                .bind(finding.updated_at)
                .execute(&mut *tx)
                .await?;
                result.findings_synced += 1;
            }
        }

        tx.commit().await?;
        Ok(result)
    }

    /// Fetches a complete persisted review history by `review_id`.
    pub async fn get_kb_review(
        &self,
        review_id: &str,
    ) -> Result<KbReviewDetailResponse, StoreError> {
        let review_id = review_id.trim();
        validate_review_id(review_id).map_err(api_err)?;

        let Some(review_row) = sqlx::query(
            "SELECT id, project_slug, repo_full_name, title, branch, base_ref, base_sha,
                    status, depth, current_revision, file_count, added_lines, deleted_lines,
                    created_at, updated_at
             FROM kb_reviews
             WHERE id = $1",
        )
        .bind(review_id)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Err(StoreError::NotFound(format!(
                "review \"{review_id}\" not found"
            )));
        };

        let project_slug: String = review_row.get("project_slug");
        let review = Review {
            id: review_row.get("id"),
            project: project_slug.clone(),
            repo_full_name: review_row.get("repo_full_name"),
            title: review_row.get("title"),
            branch: review_row.get("branch"),
            base_ref: review_row.get("base_ref"),
            base_sha: review_row.get("base_sha"),
            status: parse_enum(review_row.get("status"))?,
            depth: parse_enum(review_row.get("depth"))?,
            current_revision: review_row.get("current_revision"),
            created_at: review_row.get("created_at"),
            updated_at: review_row.get("updated_at"),
        };
        let file_count: i32 = review_row.get("file_count");
        let added_lines: i32 = review_row.get("added_lines");
        let deleted_lines: i32 = review_row.get("deleted_lines");

        let rev_rows = sqlx::query(
            "SELECT review_id, revision, base_sha, head_sha, summary_md, step_summary_md,
                    snapshot_origin, depth, created_at
             FROM kb_review_revisions
             WHERE review_id = $1
             ORDER BY revision ASC",
        )
        .bind(review_id)
        .fetch_all(&self.pool)
        .await?;
        let mut revisions = Vec::with_capacity(rev_rows.len());
        for row in rev_rows {
            revisions.push(ReviewRevision {
                review_id: row.get("review_id"),
                revision: row.get("revision"),
                base_sha: row.get("base_sha"),
                head_sha: row.get("head_sha"),
                summary_md: row.get("summary_md"),
                step_summary_md: row.get("step_summary_md"),
                snapshot_origin: parse_enum(row.get("snapshot_origin"))?,
                depth: parse_enum(row.get("depth"))?,
                created_at: row.get("created_at"),
            });
        }

        let audit_rows = sqlx::query(
            "SELECT id, review_id, revision, mode, depth, base_revision, status,
                    summary_md, error_message, runs_json, created_at, updated_at
             FROM kb_review_audits
             WHERE review_id = $1
             ORDER BY revision ASC, created_at ASC, id ASC",
        )
        .bind(review_id)
        .fetch_all(&self.pool)
        .await?;

        let finding_rows = sqlx::query(
            "SELECT review_id, finding_id, audit_id, revision, node_key, found_by_nodes,
                    anchor_verified, duplicate_of_id, severity, original_severity,
                    likelihood, category, file_path, side, start_line, end_line,
                    code_snippet, title, body_md, trigger_md, suggested_fix_md,
                    references_json, verification_status, verifier_note, dispute_note,
                    human_decision, fixed_in_revision, created_at, updated_at
             FROM kb_review_findings
             WHERE review_id = $1
             ORDER BY finding_id ASC",
        )
        .bind(review_id)
        .fetch_all(&self.pool)
        .await?;

        let mut findings_by_audit: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for row in &finding_rows {
            let finding = decode_finding_row(row)?;
            findings_by_audit
                .entry(finding.audit_id.clone())
                .or_default()
                .push(finding);
        }

        let mut audits = Vec::with_capacity(audit_rows.len());
        for row in audit_rows {
            let audit_id: String = row.get("id");
            let runs: sqlx::types::Json<Vec<ReviewAuditRun>> = row.get("runs_json");
            let audit = ReviewAudit {
                id: audit_id.clone(),
                review_id: row.get("review_id"),
                revision: row.get("revision"),
                mode: parse_enum(row.get("mode"))?,
                depth: parse_enum(row.get("depth"))?,
                base_revision: row.get("base_revision"),
                status: parse_enum(row.get("status"))?,
                summary_md: row.get("summary_md"),
                error_message: row.get("error_message"),
                created_at: row.get("created_at"),
                updated_at: row.get("updated_at"),
            };
            audits.push(ReviewAuditDetailResponse {
                audit,
                runs: runs.0,
                findings: findings_by_audit.remove(&audit_id).unwrap_or_default(),
            });
        }

        Ok(KbReviewDetailResponse {
            review,
            project_slug,
            file_count,
            added_lines,
            deleted_lines,
            revisions,
            audits,
        })
    }
}
