//! HTTP handlers for RustFS-backed multi-file review skills.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use krakozhia_artifacts::{ArtifactKey, pack_skill_bundle_tar_zst_async, unpack_skill_files};
use krakozhia_protocol::error::ApiError;
use krakozhia_protocol::skill::{
    ReviewSkillDetail, ReviewSkillSummary, UpsertReviewSkillRequest, compute_skill_content_hash,
    parse_skill_frontmatter, validate_skill_name,
};
use krakozhia_store::{
    SkillFilter, StoreError, UpsertSkillMetadataParams, UpsertSkillOutcome,
    validate_skill_metadata_inputs,
};
use serde::Deserialize;

use super::{AppState, HttpError};

const MAX_OVERLAY_CAS_RETRIES: usize = 3;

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

/// Handles `GET /api/v1/skills/{name}` by downloading and unpacking the RustFS tarball.
pub async fn handle_get_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<ReviewSkillDetail>, HttpError> {
    let stored = state.store.get_skill_record(&name).await?;
    let key = ArtifactKey::parse(&stored.artifact_key)
        .map_err(|err| ApiError::internal(format!("invalid skill artifact key: {err}")))?;
    let archive = state.artifacts.get_bytes(&key).await.map_err(|err| {
        if err.is_not_found() {
            ApiError::not_found(format!("skill bundle for \"{name}\" not found"))
        } else {
            ApiError::internal(format!("failed to load skill bundle: {err}"))
        }
    })?;
    let files = tokio::task::spawn_blocking(move || unpack_skill_files(&archive))
        .await
        .map_err(|err| ApiError::internal(format!("skill unpack task failed: {err}")))?
        .map_err(|err| ApiError::internal(format!("failed to unpack skill bundle: {err}")))?;
    Ok(Json(ReviewSkillDetail {
        skill: stored.summary,
        files,
    }))
}

/// Handles `PUT /api/v1/skills/{name}` by validating metadata first, packing once, and using CAS overlay retries.
pub async fn handle_upsert_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<UpsertReviewSkillRequest>,
) -> Result<Json<ReviewSkillSummary>, HttpError> {
    let normalized_name = validate_skill_name(&name)?;
    let meta = validate_skill_metadata_inputs(
        req.project.as_deref(),
        req.languages.as_deref(),
        req.path_patterns.as_deref(),
        req.lenses.as_deref(),
        req.overlay_md.as_deref(),
    )?;
    let packed = pack_skill_bundle_tar_zst_async(req.files)
        .await
        .map_err(|err| ApiError::invalid_argument(err.to_string()))?;
    let fm = parse_skill_frontmatter(&packed.skill_md_bytes)?;
    if !fm.name.is_empty() && !fm.name.eq_ignore_ascii_case(&normalized_name) {
        return Err(ApiError::invalid_argument(format!(
            "SKILL.md frontmatter name \"{}\" does not match \"{normalized_name}\"",
            fm.name
        ))
        .into());
    }
    if fm.description.trim().is_empty() {
        return Err(ApiError::invalid_argument(
            "SKILL.md frontmatter must include a non-empty description",
        )
        .into());
    }

    let explicit_overlay = meta.overlay_md.clone();
    let mut current_overlay = match &explicit_overlay {
        Some(ov) => ov.clone(),
        None => match state.store.get_skill_record(&normalized_name).await {
            Ok(existing) => existing.summary.overlay_md,
            Err(StoreError::NotFound(_)) => String::new(),
            Err(err) => return Err(err.into()),
        },
    };

    for _attempt in 0..MAX_OVERLAY_CAS_RETRIES {
        let content_hash = compute_skill_content_hash(&current_overlay, &packed.digests);
        let key = ArtifactKey::skill_bundle(&normalized_name, &content_hash)
            .map_err(|err| ApiError::invalid_argument(err.to_string()))?;
        state
            .artifacts
            .put_bytes(&key, packed.tarball.clone())
            .await
            .map_err(|err| ApiError::internal(format!("failed to upload skill bundle: {err}")))?;

        let expected_existing_overlay = explicit_overlay.is_none().then(|| current_overlay.clone());
        match state
            .store
            .upsert_skill_metadata(&UpsertSkillMetadataParams {
                name: normalized_name.clone(),
                description: fm.description.clone(),
                metadata: krakozhia_store::ValidatedSkillMetadata {
                    project: meta.project.clone(),
                    languages: meta.languages.clone(),
                    path_patterns: meta.path_patterns.clone(),
                    lenses: meta.lenses.clone(),
                    overlay_md: Some(current_overlay.clone()),
                },
                expected_existing_overlay,
                enabled: req.enabled,
                content_hash,
                artifact_key: key.to_string(),
                file_count: packed.file_count,
                total_bytes: packed.total_bytes,
            })
            .await?
        {
            UpsertSkillOutcome::Saved(summary) => return Ok(Json(*summary)),
            UpsertSkillOutcome::OverlayChanged {
                current_overlay: latest,
            } => {
                current_overlay = latest;
            }
        }
    }

    Err(ApiError::conflict("skill overlay changed concurrently; retry upload").into())
}

/// Handles `DELETE /api/v1/skills/{name}` by deleting only the DB row.
pub async fn handle_delete_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<StatusCode, HttpError> {
    state.store.delete_skill(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}
