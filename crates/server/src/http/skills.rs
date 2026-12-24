//! HTTP handlers for database-backed multi-file review skills.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use krakozhia_api::types::{ReviewSkillDetail, ReviewSkillSummary, UpsertReviewSkillRequest};
use serde::Deserialize;

use super::{AppState, HttpError};
use crate::store::skills::SkillFilter;

/// Query parameters for `GET /api/v1/skills`.
#[derive(Debug, Default, Deserialize)]
pub struct ListSkillsQuery {
    /// Optional project scope filter.
    pub project: Option<String>,
    /// Include global skills alongside a project scope filter.
    #[serde(default)]
    pub include_general: bool,
    /// Optional comma-separated language filter list.
    pub languages: Option<String>,
    /// Include language-agnostic skills alongside a language filter.
    #[serde(default)]
    pub include_agnostic: bool,
    /// Return only language-agnostic skills.
    #[serde(default)]
    pub language_agnostic_only: bool,
    /// Optional specialist lens filter.
    pub lens: Option<String>,
    /// Include disabled skills when true.
    #[serde(default)]
    pub include_disabled: bool,
}

/// Handles `GET /api/v1/skills`.
pub async fn handle_list_skills(
    State(state): State<AppState>,
    Query(query): Query<ListSkillsQuery>,
) -> Result<Json<Vec<ReviewSkillSummary>>, HttpError> {
    let languages = query
        .languages
        .as_deref()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let filter = SkillFilter {
        project: query.project,
        include_general: query.include_general,
        languages,
        include_language_agnostic: query.include_agnostic,
        language_agnostic_only: query.language_agnostic_only,
        file_paths: Vec::new(),
        lens: query.lens,
        include_disabled: query.include_disabled,
    };
    let skills = state.store.list_skills(&filter).await?;
    Ok(Json(skills))
}

/// Handles `GET /api/v1/skills/{name}`.
pub async fn handle_get_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<ReviewSkillDetail>, HttpError> {
    let skill = state.store.get_skill(&name).await?;
    Ok(Json(skill))
}

/// Handles `PUT /api/v1/skills/{name}`.
pub async fn handle_upsert_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<UpsertReviewSkillRequest>,
) -> Result<Json<ReviewSkillSummary>, HttpError> {
    let saved = state.store.upsert_skill(&name, &req).await?;
    Ok(Json(saved))
}

/// Handles `DELETE /api/v1/skills/{name}`.
pub async fn handle_delete_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<StatusCode, HttpError> {
    state.store.delete_skill(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}
