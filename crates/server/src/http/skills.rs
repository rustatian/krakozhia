//! HTTP handlers for RustFS-backed multi-file review skills.

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use krakozhia_artifacts::{
    ArtifactKey, pack_skill_tar_zst_async, unpack_skill_files, validate_relative_path,
};
use krakozhia_protocol::error::ApiError;
use krakozhia_protocol::skill::{
    MAX_SKILL_FILE_BYTES, MAX_SKILL_FILES, MAX_SKILL_OVERLAY_BYTES, MAX_SKILL_TOTAL_BYTES,
    ReviewSkillDetail, ReviewSkillFileDigest, ReviewSkillFilePayload, ReviewSkillSummary,
    SKILL_MAIN_FILE, UpsertReviewSkillRequest, compute_skill_content_hash, parse_skill_frontmatter,
    validate_skill_name,
};
use krakozhia_store::{SkillFilter, StoreError, UpsertSkillMetadataParams};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{AppState, HttpError};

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

/// Handles `PUT /api/v1/skills/{name}` by hashing with effective overlay and storing in RustFS.
pub async fn handle_upsert_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<UpsertReviewSkillRequest>,
) -> Result<Json<ReviewSkillSummary>, HttpError> {
    let normalized_name = validate_skill_name(&name)?;
    let prepared = normalize_and_validate_skill_files(&normalized_name, &req.files)?;

    // Resolve existing overlay_md BEFORE hashing so DB overlay_md, DB content_hash, and extraction agree.
    let effective_overlay = match req.overlay_md.as_deref() {
        Some(raw) => {
            if raw.len() > MAX_SKILL_OVERLAY_BYTES {
                return Err(ApiError::invalid_argument(format!(
                    "skill overlay exceeds {MAX_SKILL_OVERLAY_BYTES} bytes"
                ))
                .into());
            }
            raw.trim().to_string()
        }
        None => match state.store.get_skill_record(&normalized_name).await {
            Ok(existing) => existing.summary.overlay_md,
            Err(StoreError::NotFound(_)) => String::new(),
            Err(err) => return Err(err.into()),
        },
    };

    let content_hash = compute_skill_content_hash(&effective_overlay, &prepared.digests);
    let key = ArtifactKey::skill_bundle(&normalized_name, &content_hash)
        .map_err(|err| ApiError::invalid_argument(err.to_string()))?;
    let tarball = pack_skill_tar_zst_async(prepared.files)
        .await
        .map_err(|err| ApiError::invalid_argument(err.to_string()))?;
    state
        .artifacts
        .put_bytes(&key, tarball)
        .await
        .map_err(|err| ApiError::internal(format!("failed to upload skill bundle: {err}")))?;

    let saved = state
        .store
        .upsert_skill_metadata(&UpsertSkillMetadataParams {
            name: normalized_name,
            description: prepared.description,
            project: req.project.clone(),
            languages: req.languages.clone(),
            path_patterns: req.path_patterns.clone(),
            lenses: req.lenses.clone(),
            overlay_md: Some(effective_overlay),
            enabled: req.enabled,
            content_hash,
            artifact_key: key.to_string(),
            file_count: prepared.file_count,
            total_bytes: prepared.total_bytes,
        })
        .await?;
    Ok(Json(saved))
}

/// Handles `DELETE /api/v1/skills/{name}` by deleting only the DB row.
pub async fn handle_delete_skill(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<StatusCode, HttpError> {
    state.store.delete_skill(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}

struct PreparedSkillFiles {
    description: String,
    files: Vec<ReviewSkillFilePayload>,
    digests: Vec<ReviewSkillFileDigest>,
    file_count: i32,
    total_bytes: i64,
}

fn normalize_and_validate_skill_files(
    skill_name: &str,
    raw_files: &[ReviewSkillFilePayload],
) -> Result<PreparedSkillFiles, HttpError> {
    if raw_files.is_empty() {
        return Err(
            ApiError::invalid_argument("skill bundle must contain at least SKILL.md").into(),
        );
    }
    if raw_files.len() > MAX_SKILL_FILES {
        return Err(ApiError::invalid_argument(format!(
            "skill bundle exceeds {MAX_SKILL_FILES} files"
        ))
        .into());
    }

    let mut seen = BTreeSet::new();
    let mut files = Vec::with_capacity(raw_files.len());
    let mut digests = Vec::with_capacity(raw_files.len());
    let mut total_bytes = 0usize;
    let mut main_bytes: Option<&[u8]> = None;

    for raw in raw_files {
        let rel_path = validate_relative_path(&raw.rel_path)
            .map_err(|err| ApiError::invalid_argument(err.to_string()))?;
        if !seen.insert(rel_path.clone()) {
            return Err(ApiError::invalid_argument(format!(
                "duplicate skill file path \"{rel_path}\""
            ))
            .into());
        }
        if raw.content.len() > MAX_SKILL_FILE_BYTES {
            return Err(ApiError::invalid_argument(format!(
                "skill file \"{rel_path}\" exceeds {MAX_SKILL_FILE_BYTES} bytes"
            ))
            .into());
        }
        total_bytes = total_bytes.saturating_add(raw.content.len());
        if total_bytes > MAX_SKILL_TOTAL_BYTES {
            return Err(ApiError::invalid_argument(format!(
                "skill bundle exceeds {MAX_SKILL_TOTAL_BYTES} total bytes"
            ))
            .into());
        }
        let sha256 = hex::encode(Sha256::digest(&raw.content));
        if !raw.sha256.trim().is_empty() && raw.sha256.trim().to_ascii_lowercase() != sha256 {
            return Err(ApiError::invalid_argument(format!(
                "skill file \"{rel_path}\" sha256 mismatch"
            ))
            .into());
        }
        if rel_path == SKILL_MAIN_FILE {
            main_bytes = Some(&raw.content);
        }
        digests.push(ReviewSkillFileDigest {
            rel_path: rel_path.clone(),
            executable: raw.executable,
            sha256: sha256.clone(),
        });
        files.push(ReviewSkillFilePayload {
            rel_path,
            content: raw.content.clone(),
            executable: raw.executable,
            sha256,
        });
    }

    let Some(skill_md) = main_bytes else {
        return Err(ApiError::invalid_argument("skill bundle is missing SKILL.md").into());
    };
    let fm = parse_skill_frontmatter(skill_md)?;
    if !fm.name.is_empty() && !fm.name.eq_ignore_ascii_case(skill_name) {
        return Err(ApiError::invalid_argument(format!(
            "SKILL.md frontmatter name \"{}\" does not match \"{skill_name}\"",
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

    Ok(PreparedSkillFiles {
        description: fm.description,
        file_count: i32::try_from(files.len()).unwrap_or(i32::MAX),
        total_bytes: i64::try_from(total_bytes).unwrap_or(i64::MAX),
        files,
        digests,
    })
}
