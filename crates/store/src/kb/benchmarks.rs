//! Knowledge base benchmark recording, querying, and baseline comparison.

use krakozhia_protocol::kb::{
    KB_DEFAULT_LIST_LIMIT, KB_MAX_LIST_LIMIT, KbBenchmark, KbBenchmarkComparison,
    QueryKbBenchmarksRequest, QueryKbBenchmarksResponse, RecordKbBenchmarkRequest, clamp_limit,
    compute_metric_deltas, validate_json_object, validate_kb_project_slug,
};
use serde_json::Value;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::{
    map_missing_project_fk, normalize_optional_trimmed, require_non_empty, scan_json_secrets,
};
use crate::{Store, StoreError, api_err, scan_labeled_secrets};

impl Store {
    /// Inserts a benchmark result record for a knowledge base project.
    pub async fn record_kb_benchmark(
        &self,
        req: &RecordKbBenchmarkRequest,
    ) -> Result<KbBenchmark, StoreError> {
        let project_slug = validate_kb_project_slug(&req.project_slug).map_err(api_err)?;
        let suite = require_non_empty("suite", &req.suite)?;
        let name = require_non_empty("name", &req.name)?;
        validate_json_object(&req.metrics_json, "metrics_json", true).map_err(api_err)?;
        validate_json_object(&req.params_json, "params_json", false).map_err(api_err)?;
        let notes_md = req.notes_md.trim();
        let commit_sha = req.commit_sha.trim();
        let branch = req.branch.trim();
        let env_label = req.env_label.trim();
        scan_labeled_secrets("suite", suite)?;
        scan_labeled_secrets("name", name)?;
        scan_labeled_secrets("commit_sha", commit_sha)?;
        scan_labeled_secrets("branch", branch)?;
        scan_labeled_secrets("env_label", env_label)?;
        scan_labeled_secrets("notes_md", notes_md)?;
        scan_json_secrets("metrics_json", &req.metrics_json)?;
        scan_json_secrets("params_json", &req.params_json)?;

        let row = sqlx::query(
            "INSERT INTO kb_benchmarks (
                project_slug, suite, name, commit_sha, branch, env_label,
                metrics_json, params_json, notes_md
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             RETURNING id, project_slug, suite, name, commit_sha, branch, env_label,
                       metrics_json, params_json, notes_md, recorded_at",
        )
        .bind(&project_slug)
        .bind(suite)
        .bind(name)
        .bind(commit_sha)
        .bind(branch)
        .bind(env_label)
        .bind(sqlx::types::Json(&req.metrics_json))
        .bind(sqlx::types::Json(&req.params_json))
        .bind(notes_md)
        .fetch_one(&self.pool)
        .await
        .map_err(|err| map_missing_project_fk(err, &project_slug))?;
        decode_benchmark_row(row)
    }

    /// Queries benchmarks with optional filtering and baseline metric comparisons.
    pub async fn query_kb_benchmarks(
        &self,
        req: &QueryKbBenchmarksRequest,
    ) -> Result<QueryKbBenchmarksResponse, StoreError> {
        let project_slug = validate_kb_project_slug(&req.project_slug).map_err(api_err)?;
        let limit =
            clamp_limit(req.limit, KB_DEFAULT_LIST_LIMIT, KB_MAX_LIST_LIMIT).map_err(api_err)?;
        let suite = normalize_optional_trimmed(req.suite.as_deref());
        let name = normalize_optional_trimmed(req.name.as_deref());
        let commit_sha = normalize_optional_trimmed(req.commit_sha.as_deref());
        let env_label = normalize_optional_trimmed(req.env_label.as_deref());
        let baseline_id = normalize_optional_trimmed(req.baseline_id.as_deref());
        let baseline_commit_sha = normalize_optional_trimmed(req.baseline_commit_sha.as_deref());
        if baseline_id.is_some() && baseline_commit_sha.is_some() {
            return Err(StoreError::InvalidArgument(
                "specify at most one of baseline_id or baseline_commit_sha".to_string(),
            ));
        }

        let rows = sqlx::query(
            "SELECT id, project_slug, suite, name, commit_sha, branch, env_label,
                    metrics_json, params_json, notes_md, recorded_at
             FROM kb_benchmarks
             WHERE project_slug = $1
               AND ($2::text IS NULL OR suite = $2::text)
               AND ($3::text IS NULL OR name = $3::text)
               AND ($4::text IS NULL OR commit_sha = $4::text)
               AND ($5::text IS NULL OR env_label = $5::text)
             ORDER BY recorded_at DESC, id DESC
             LIMIT $6",
        )
        .bind(&project_slug)
        .bind(suite)
        .bind(name)
        .bind(commit_sha)
        .bind(env_label)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let benchmarks: Vec<KbBenchmark> = rows
            .into_iter()
            .map(decode_benchmark_row)
            .collect::<Result<_, _>>()?;

        let baseline = if let Some(raw_id) = baseline_id {
            let uuid = Uuid::parse_str(raw_id).map_err(|_| {
                StoreError::InvalidArgument(format!("invalid baseline_id UUID \"{raw_id}\""))
            })?;
            let row = sqlx::query(
                "SELECT id, project_slug, suite, name, commit_sha, branch, env_label,
                        metrics_json, params_json, notes_md, recorded_at
                 FROM kb_benchmarks
                 WHERE id = $1 AND project_slug = $2",
            )
            .bind(uuid)
            .bind(&project_slug)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| {
                StoreError::NotFound(format!(
                    "baseline benchmark \"{uuid}\" in project \"{project_slug}\" not found"
                ))
            })?;
            Some(decode_benchmark_row(row)?)
        } else if let Some(sha) = baseline_commit_sha {
            let row = sqlx::query(
                "SELECT id, project_slug, suite, name, commit_sha, branch, env_label,
                        metrics_json, params_json, notes_md, recorded_at
                 FROM kb_benchmarks
                 WHERE project_slug = $1
                   AND ($2::text IS NULL OR suite = $2::text)
                   AND ($3::text IS NULL OR name = $3::text)
                   AND commit_sha = $4
                   AND ($5::text IS NULL OR env_label = $5::text)
                 ORDER BY recorded_at DESC, id DESC
                 LIMIT 1",
            )
            .bind(&project_slug)
            .bind(suite)
            .bind(name)
            .bind(sha)
            .bind(env_label)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| {
                StoreError::NotFound(format!(
                    "baseline benchmark for commit \"{sha}\" in project \"{project_slug}\" not found"
                ))
            })?;
            Some(decode_benchmark_row(row)?)
        } else {
            None
        };

        let comparisons = match baseline.as_ref() {
            Some(base) => benchmarks
                .iter()
                .map(|bench| KbBenchmarkComparison {
                    benchmark_id: bench.id.clone(),
                    deltas: compute_metric_deltas(&base.metrics_json, &bench.metrics_json),
                })
                .collect(),
            None => Vec::new(),
        };
        Ok(QueryKbBenchmarksResponse {
            benchmarks,
            baseline,
            comparisons,
        })
    }
}

fn decode_benchmark_row(row: PgRow) -> Result<KbBenchmark, StoreError> {
    let id: Uuid = row.get("id");
    let metrics_json: sqlx::types::Json<Value> = row.get("metrics_json");
    let params_json: sqlx::types::Json<Value> = row.get("params_json");
    Ok(KbBenchmark {
        id: id.to_string(),
        project_slug: row.get("project_slug"),
        suite: row.get("suite"),
        name: row.get("name"),
        commit_sha: row.get("commit_sha"),
        branch: row.get("branch"),
        env_label: row.get("env_label"),
        metrics_json: metrics_json.0,
        params_json: params_json.0,
        notes_md: row.get("notes_md"),
        recorded_at: row.get("recorded_at"),
    })
}
