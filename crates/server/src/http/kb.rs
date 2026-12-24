//! HTTP handlers for knowledge base projects, documents, hybrid search, and benchmarks.

use std::str::FromStr;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use krakozhia_api::error::ApiError;
use krakozhia_api::kb::{
    KbBenchmark, KbDocumentDetail, KbDocumentKind, KbDocumentSummary, KbProject, KbSearchRequest,
    KbSearchResponse, ListKbDocsRequest, PatchKbProjectRequest, QueryKbBenchmarksRequest,
    QueryKbBenchmarksResponse, RecordKbBenchmarkRequest, SaveKbDocRequest, SaveKbDocResponse,
    UpsertKbProjectRequest,
};
use serde::Deserialize;
use uuid::Uuid;

use super::{AppState, HttpError};

/// Query parameters for `GET /api/v1/kb/projects`.
#[derive(Debug, Default, Deserialize)]
pub struct ListProjectsQuery {
    /// Optional parent project slug filter.
    pub parent_slug: Option<String>,
}

/// Query parameters for `GET /api/v1/kb/docs`.
#[derive(Debug, Default, Deserialize)]
pub struct ListDocsQuery {
    /// Optional project slug scope.
    #[serde(alias = "project")]
    pub project_slug: Option<String>,
    /// Include documents from ancestor projects when true.
    #[serde(default)]
    pub include_parents: bool,
    /// Include documents from descendant projects when true.
    #[serde(default)]
    pub include_children: bool,
    /// Optional exact source reference filter.
    pub source_ref: Option<String>,
    /// Optional document kind filter (`doc` or `note`).
    pub kind: Option<String>,
    /// Optional comma-separated tag filter list.
    pub tags: Option<String>,
    /// Optional maximum number of documents to return.
    pub limit: Option<i64>,
}

/// Query parameters for `GET /api/v1/kb/search`.
#[derive(Debug, Default, Deserialize)]
pub struct SearchDocsQuery {
    /// Search query text.
    #[serde(alias = "query")]
    pub q: Option<String>,
    /// Optional project slug scope.
    #[serde(alias = "project")]
    pub project_slug: Option<String>,
    /// Include documents from ancestor projects when true.
    #[serde(default)]
    pub include_parents: bool,
    /// Include documents from descendant projects when true.
    #[serde(default)]
    pub include_children: bool,
    /// Optional document kind filter (`doc` or `note`).
    pub kind: Option<String>,
    /// Optional comma-separated tag filter list.
    pub tags: Option<String>,
    /// Optional maximum number of search hits to return.
    pub limit: Option<i64>,
}

/// Query parameters for `GET /api/v1/kb/benchmarks` and `/compare`.
#[derive(Debug, Default, Deserialize)]
pub struct QueryBenchmarksQuery {
    /// Required owning project slug.
    #[serde(alias = "project")]
    pub project_slug: Option<String>,
    /// Optional suite filter.
    pub suite: Option<String>,
    /// Optional benchmark name filter.
    pub name: Option<String>,
    /// Optional exact commit SHA filter.
    pub commit_sha: Option<String>,
    /// Optional environment label filter.
    pub env_label: Option<String>,
    /// Optional baseline benchmark UUID.
    pub baseline_id: Option<String>,
    /// Optional baseline commit SHA.
    pub baseline_commit_sha: Option<String>,
    /// Optional maximum number of benchmark rows to return.
    pub limit: Option<i64>,
}

impl QueryBenchmarksQuery {
    fn into_request(self) -> Result<QueryKbBenchmarksRequest, HttpError> {
        let project_slug = self
            .project_slug
            .map(|raw| raw.trim().to_string())
            .filter(|val| !val.is_empty())
            .ok_or_else(|| ApiError::invalid_argument("project_slug is required"))?;
        Ok(QueryKbBenchmarksRequest {
            project_slug,
            suite: self.suite,
            name: self.name,
            commit_sha: self.commit_sha,
            env_label: self.env_label,
            baseline_id: self.baseline_id,
            baseline_commit_sha: self.baseline_commit_sha,
            limit: self.limit,
        })
    }
}

/// Handles `GET /api/v1/kb/projects`.
pub async fn handle_list_projects(
    State(state): State<AppState>,
    Query(query): Query<ListProjectsQuery>,
) -> Result<Json<Vec<KbProject>>, HttpError> {
    let projects = state
        .store
        .list_kb_projects(query.parent_slug.as_deref())
        .await?;
    Ok(Json(projects))
}

/// Handles `POST /api/v1/kb/projects`.
pub async fn handle_upsert_project(
    State(state): State<AppState>,
    Json(req): Json<UpsertKbProjectRequest>,
) -> Result<Json<KbProject>, HttpError> {
    let saved = state.store.upsert_kb_project(&req).await?;
    Ok(Json(saved))
}

/// Handles `GET /api/v1/kb/projects/{slug}`.
pub async fn handle_get_project(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Json<KbProject>, HttpError> {
    let project = state.store.get_kb_project(&slug).await?;
    Ok(Json(project))
}

/// Handles `PATCH /api/v1/kb/projects/{slug}`.
pub async fn handle_patch_project(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Json(req): Json<PatchKbProjectRequest>,
) -> Result<Json<KbProject>, HttpError> {
    let updated = state.store.patch_kb_project(&slug, &req).await?;
    Ok(Json(updated))
}

/// Handles `DELETE /api/v1/kb/projects/{slug}`.
pub async fn handle_delete_project(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<StatusCode, HttpError> {
    state.store.delete_kb_project(&slug).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Handles `GET /api/v1/kb/docs`.
pub async fn handle_list_docs(
    State(state): State<AppState>,
    Query(query): Query<ListDocsQuery>,
) -> Result<Json<Vec<KbDocumentSummary>>, HttpError> {
    let req = ListKbDocsRequest {
        project_slug: query.project_slug,
        include_parents: query.include_parents,
        include_children: query.include_children,
        source_ref: query.source_ref,
        kind: parse_optional_kind(query.kind.as_deref())?,
        tags: parse_csv_tags(query.tags.as_deref()),
        limit: query.limit,
    };
    let docs = state.store.list_kb_documents(&req).await?;
    Ok(Json(docs))
}

/// Handles `POST /api/v1/kb/docs`.
pub async fn handle_save_doc(
    State(state): State<AppState>,
    Json(req): Json<SaveKbDocRequest>,
) -> Result<Json<SaveKbDocResponse>, HttpError> {
    let saved = crate::kb::save_document(&state.store, &state.embedder, &req).await?;
    Ok(Json(saved))
}

/// Handles `GET /api/v1/kb/docs/{id}`.
pub async fn handle_get_doc(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<KbDocumentDetail>, HttpError> {
    let doc_id = parse_doc_id(&id)?;
    let doc = state.store.get_kb_document_by_id(doc_id).await?;
    Ok(Json(doc))
}

/// Handles `DELETE /api/v1/kb/docs/{id}`.
pub async fn handle_delete_doc(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, HttpError> {
    let doc_id = parse_doc_id(&id)?;
    state.store.delete_kb_document(doc_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Handles `GET /api/v1/kb/search`.
pub async fn handle_search(
    State(state): State<AppState>,
    Query(query): Query<SearchDocsQuery>,
) -> Result<Json<KbSearchResponse>, HttpError> {
    let q = query
        .q
        .map(|raw| raw.trim().to_string())
        .filter(|val| !val.is_empty())
        .ok_or_else(|| ApiError::invalid_argument("query parameter q is required"))?;
    let req = KbSearchRequest {
        query: q,
        project_slug: query.project_slug,
        include_parents: query.include_parents,
        include_children: query.include_children,
        kind: parse_optional_kind(query.kind.as_deref())?,
        tags: parse_csv_tags(query.tags.as_deref()),
        limit: query.limit,
    };
    let response = crate::kb::search_documents(&state.store, &state.embedder, &req).await?;
    Ok(Json(response))
}

/// Handles `GET /api/v1/kb/benchmarks`.
pub async fn handle_list_benchmarks(
    State(state): State<AppState>,
    Query(query): Query<QueryBenchmarksQuery>,
) -> Result<Json<QueryKbBenchmarksResponse>, HttpError> {
    let req = query.into_request()?;
    let response = state.store.query_kb_benchmarks(&req).await?;
    Ok(Json(response))
}

/// Handles `POST /api/v1/kb/benchmarks`.
pub async fn handle_record_benchmark(
    State(state): State<AppState>,
    Json(req): Json<RecordKbBenchmarkRequest>,
) -> Result<Json<KbBenchmark>, HttpError> {
    let saved = state.store.record_kb_benchmark(&req).await?;
    Ok(Json(saved))
}

/// Handles `GET /api/v1/kb/benchmarks/compare`.
pub async fn handle_compare_benchmarks(
    State(state): State<AppState>,
    Query(query): Query<QueryBenchmarksQuery>,
) -> Result<Json<QueryKbBenchmarksResponse>, HttpError> {
    let req = query.into_request()?;
    let has_baseline = req
        .baseline_id
        .as_deref()
        .is_some_and(|raw| !raw.trim().is_empty())
        || req
            .baseline_commit_sha
            .as_deref()
            .is_some_and(|raw| !raw.trim().is_empty());
    if !has_baseline {
        return Err(
            ApiError::invalid_argument("baseline_id or baseline_commit_sha is required").into(),
        );
    }
    let response = state.store.query_kb_benchmarks(&req).await?;
    Ok(Json(response))
}

fn parse_doc_id(raw: &str) -> Result<Uuid, HttpError> {
    Uuid::parse_str(raw.trim())
        .map_err(|_| ApiError::invalid_argument("invalid document id").into())
}

fn parse_optional_kind(raw: Option<&str>) -> Result<Option<KbDocumentKind>, HttpError> {
    raw.map(str::trim)
        .filter(|val| !val.is_empty())
        .map(KbDocumentKind::from_str)
        .transpose()
        .map_err(HttpError::from)
}

fn parse_csv_tags(raw: Option<&str>) -> Vec<String> {
    raw.map(|text| {
        text.split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    })
    .unwrap_or_default()
}
