//! Metadata-only review skill persistence backed by RustFS `.tar.zst` bundles.

use std::collections::BTreeSet;

use krakozhia_protocol::lang::normalize_languages;
use krakozhia_protocol::skill::{
    MAX_SKILL_OVERLAY_BYTES, ReviewSkillSummary, normalize_path_patterns, skill_matches_any_path,
    validate_skill_lens, validate_skill_name,
};
use sqlx::Row;

use super::{Store, StoreError, api_err, normalize_project};

/// Filter criteria for listing review skills.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillFilter {
    /// Optional project scope filter (`"general"` selects global skills only).
    pub project: Option<String>,
    /// Include global skills alongside `project`.
    pub include_general: bool,
    /// Optional normalized language filters.
    pub languages: Vec<String>,
    /// Include language-agnostic skills alongside `languages`.
    pub include_language_agnostic: bool,
    /// Select only language-agnostic skills.
    pub language_agnostic_only: bool,
    /// Optional touched file paths matched against skill `path_patterns`.
    pub file_paths: Vec<String>,
    /// Optional specialist lens filter.
    pub lens: Option<String>,
    /// Include disabled skills.
    pub include_disabled: bool,
}

/// Stored skill metadata paired with its content-addressed RustFS tarball key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSkill {
    /// Public skill metadata summary.
    pub summary: ReviewSkillSummary,
    /// RustFS key pointing to the raw `.tar.zst` skill tarball.
    pub artifact_key: String,
}

/// Normalized and validated skill metadata fields ready before packing or upload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidatedSkillMetadata {
    /// Optional normalized project scope.
    pub project: Option<String>,
    /// Optional normalized language list.
    pub languages: Option<Vec<String>>,
    /// Optional normalized path glob list.
    pub path_patterns: Option<Vec<String>>,
    /// Optional normalized lens list.
    pub lenses: Option<Vec<String>>,
    /// Optional trimmed overlay Markdown.
    pub overlay_md: Option<String>,
}

/// Parameters passed to `Store::upsert_skill_metadata` after uploading the tarball to RustFS.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpsertSkillMetadataParams {
    /// Normalized skill name.
    pub name: String,
    /// Description parsed from `SKILL.md` frontmatter.
    pub description: String,
    /// Optional project scope replacement.
    pub project: Option<String>,
    /// Optional language filter replacement.
    pub languages: Option<Vec<String>>,
    /// Optional path pattern replacement.
    pub path_patterns: Option<Vec<String>>,
    /// Optional lens filter replacement.
    pub lenses: Option<Vec<String>>,
    /// Optional overlay Markdown replacement.
    pub overlay_md: Option<String>,
    /// Optimistic existing overlay check used when caller omitted `overlay_md` before hashing.
    pub expected_existing_overlay: Option<String>,
    /// Optional enabled flag replacement.
    pub enabled: Option<bool>,
    /// Deterministic `review-skill-v1` content hash.
    pub content_hash: String,
    /// RustFS object key for the `.tar.zst` bundle.
    pub artifact_key: String,
    /// File count inside the bundle.
    pub file_count: i32,
    /// Uncompressed total byte count inside the bundle.
    pub total_bytes: i64,
}

/// Outcome of `Store::upsert_skill_metadata`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpsertSkillOutcome {
    /// Row was created or updated cleanly.
    Saved(Box<ReviewSkillSummary>),
    /// Existing `overlay_md` changed concurrently; caller should re-hash with `current_overlay`.
    OverlayChanged {
        /// Latest persisted `overlay_md` (`""` when no row exists).
        current_overlay: String,
    },
}

/// Validates and normalizes skill metadata fields without touching PostgreSQL or RustFS.
pub fn validate_skill_metadata_inputs(
    project: Option<&str>,
    languages: Option<&[String]>,
    path_patterns: Option<&[String]>,
    lenses: Option<&[String]>,
    overlay_md: Option<&str>,
) -> Result<ValidatedSkillMetadata, StoreError> {
    let new_project = match project {
        Some(raw) => Some(normalize_project(raw)?),
        None => None,
    };
    let new_languages = match languages {
        Some(list) => Some(normalize_languages(list).map_err(api_err)?),
        None => None,
    };
    let new_patterns = match path_patterns {
        Some(list) => Some(normalize_path_patterns(list).map_err(api_err)?),
        None => None,
    };
    let new_lenses = match lenses {
        Some(list) => Some(normalize_lenses(list)?),
        None => None,
    };
    let new_overlay = match overlay_md {
        Some(raw) => {
            if raw.len() > MAX_SKILL_OVERLAY_BYTES {
                return Err(StoreError::InvalidArgument(format!(
                    "skill overlay exceeds {MAX_SKILL_OVERLAY_BYTES} bytes"
                )));
            }
            Some(raw.trim().to_string())
        }
        None => None,
    };
    Ok(ValidatedSkillMetadata {
        project: new_project,
        languages: new_languages,
        path_patterns: new_patterns,
        lenses: new_lenses,
        overlay_md: new_overlay,
    })
}

impl Store {
    /// Lists review skills matching `filter` ordered by name.
    pub async fn list_skills(
        &self,
        filter: &SkillFilter,
    ) -> Result<Vec<ReviewSkillSummary>, StoreError> {
        Ok(self
            .list_stored_skills(filter)
            .await?
            .into_iter()
            .map(|entry| entry.summary)
            .collect())
    }

    /// Lists review skills with their RustFS `artifact_key` values.
    pub async fn list_stored_skills(
        &self,
        filter: &SkillFilter,
    ) -> Result<Vec<StoredSkill>, StoreError> {
        let mut project_mode = "all";
        let mut project_val = String::new();
        if let Some(raw_project) = filter.project.as_deref().map(str::trim)
            && !raw_project.is_empty()
        {
            if raw_project.eq_ignore_ascii_case("general") {
                project_mode = "general";
            } else {
                project_val = raw_project.to_string();
                project_mode = if filter.include_general {
                    "project_or_general"
                } else {
                    "project"
                };
            }
        }

        let mut language_mode = "all";
        let mut filter_langs = Vec::new();
        if filter.language_agnostic_only {
            language_mode = "none";
        } else if !filter.languages.is_empty() {
            let normalized = normalize_languages(&filter.languages).map_err(api_err)?;
            if !normalized.is_empty() {
                filter_langs = normalized;
                language_mode = if filter.include_language_agnostic {
                    "langs_or_none"
                } else {
                    "langs"
                };
            }
        }

        let lens_filter = match filter.lens.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => validate_skill_lens(raw).map_err(api_err)?,
            _ => String::new(),
        };
        let has_file_paths = !filter.file_paths.is_empty();

        let rows = sqlx::query(
            "SELECT name, description, project, languages, path_patterns, lenses, overlay_md,
                    content_hash, artifact_key, file_count, total_bytes, enabled,
                    created_at, updated_at
             FROM review_skills
             WHERE ($1::boolean OR enabled = TRUE)
               AND (
                   $2 = 'all'
                   OR ($2 = 'general' AND project = '')
                   OR ($2 = 'project' AND project = $3)
                   OR ($2 = 'project_or_general' AND project IN ('', $3))
               )
               AND (
                   ($7::boolean AND cardinality(path_patterns) > 0)
                   OR $4 = 'all'
                   OR ($4 = 'none' AND cardinality(languages) = 0)
                   OR ($4 = 'langs' AND languages && $5::text[])
                   OR ($4 = 'langs_or_none' AND (cardinality(languages) = 0 OR languages && $5::text[]))
               )
               AND ($6 = '' OR cardinality(lenses) = 0 OR $6 = ANY(lenses))
             ORDER BY name ASC",
        )
        .bind(filter.include_disabled)
        .bind(project_mode)
        .bind(project_val)
        .bind(language_mode)
        .bind(&filter_langs)
        .bind(&lens_filter)
        .bind(has_file_paths)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let stored = decode_stored_skill(&row)?;
            if has_file_paths
                && !stored.summary.path_patterns.is_empty()
                && !skill_matches_any_path(&stored.summary.path_patterns, &filter.file_paths)
            {
                continue;
            }
            out.push(stored);
        }
        Ok(out)
    }

    /// Fetches metadata and RustFS `artifact_key` for one review skill.
    pub async fn get_skill_record(&self, name: &str) -> Result<StoredSkill, StoreError> {
        let normalized = validate_skill_name(name).map_err(api_err)?;
        let row = sqlx::query(
            "SELECT name, description, project, languages, path_patterns, lenses, overlay_md,
                    content_hash, artifact_key, file_count, total_bytes, enabled,
                    created_at, updated_at
             FROM review_skills
             WHERE name = $1",
        )
        .bind(&normalized)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "review skill \"{normalized}\" not found"
            )));
        };
        decode_stored_skill(&row)
    }

    /// Atomically creates or replaces skill metadata after its tarball is stored in RustFS.
    pub async fn upsert_skill_metadata(
        &self,
        params: &UpsertSkillMetadataParams,
    ) -> Result<UpsertSkillOutcome, StoreError> {
        let name = validate_skill_name(&params.name).map_err(api_err)?;
        let description = params.description.trim();
        if description.is_empty() {
            return Err(StoreError::InvalidArgument(
                "skill description is required".to_string(),
            ));
        }
        if params.content_hash.trim().is_empty() || params.artifact_key.trim().is_empty() {
            return Err(StoreError::InvalidArgument(
                "content_hash and artifact_key are required".to_string(),
            ));
        }

        let meta = validate_skill_metadata_inputs(
            params.project.as_deref(),
            params.languages.as_deref(),
            params.path_patterns.as_deref(),
            params.lenses.as_deref(),
            params.overlay_md.as_deref(),
        )?;

        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('review_skill:' || $1, 0))")
            .bind(&name)
            .execute(&mut *tx)
            .await?;

        let existing = sqlx::query(
            "SELECT project, languages, path_patterns, lenses, overlay_md, enabled
             FROM review_skills
             WHERE name = $1
             FOR UPDATE",
        )
        .bind(&name)
        .fetch_optional(&mut *tx)
        .await?;

        let current_overlay: String = match &existing {
            Some(row) => row.try_get("overlay_md")?,
            None => String::new(),
        };
        if let Some(expected) = params.expected_existing_overlay.as_deref()
            && expected != current_overlay
        {
            tx.rollback().await?;
            return Ok(UpsertSkillOutcome::OverlayChanged { current_overlay });
        }

        let (project, languages, path_patterns, lenses, overlay_md, enabled) =
            if let Some(row) = existing {
                (
                    match meta.project {
                        Some(v) => v,
                        None => row.try_get("project")?,
                    },
                    match meta.languages {
                        Some(v) => v,
                        None => row.try_get("languages")?,
                    },
                    match meta.path_patterns {
                        Some(v) => v,
                        None => row.try_get("path_patterns")?,
                    },
                    match meta.lenses {
                        Some(v) => v,
                        None => row.try_get("lenses")?,
                    },
                    meta.overlay_md.unwrap_or(current_overlay),
                    match params.enabled {
                        Some(v) => v,
                        None => row.try_get("enabled")?,
                    },
                )
            } else {
                (
                    meta.project.unwrap_or_default(),
                    meta.languages.unwrap_or_default(),
                    meta.path_patterns.unwrap_or_default(),
                    meta.lenses.unwrap_or_default(),
                    meta.overlay_md.unwrap_or_default(),
                    params.enabled.unwrap_or(true),
                )
            };

        let row = sqlx::query(
            "INSERT INTO review_skills (
                name, description, project, languages, path_patterns, lenses, overlay_md,
                content_hash, artifact_key, file_count, total_bytes, enabled
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
            ON CONFLICT (name) DO UPDATE SET
                description = EXCLUDED.description,
                project = EXCLUDED.project,
                languages = EXCLUDED.languages,
                path_patterns = EXCLUDED.path_patterns,
                lenses = EXCLUDED.lenses,
                overlay_md = EXCLUDED.overlay_md,
                content_hash = EXCLUDED.content_hash,
                artifact_key = EXCLUDED.artifact_key,
                file_count = EXCLUDED.file_count,
                total_bytes = EXCLUDED.total_bytes,
                enabled = EXCLUDED.enabled,
                updated_at = NOW()
            RETURNING name, description, project, languages, path_patterns, lenses, overlay_md,
                      content_hash, artifact_key, file_count, total_bytes, enabled,
                      created_at, updated_at",
        )
        .bind(&name)
        .bind(description)
        .bind(&project)
        .bind(&languages)
        .bind(&path_patterns)
        .bind(&lenses)
        .bind(&overlay_md)
        .bind(params.content_hash.trim())
        .bind(params.artifact_key.trim())
        .bind(params.file_count)
        .bind(params.total_bytes)
        .bind(enabled)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(UpsertSkillOutcome::Saved(Box::new(
            decode_stored_skill(&row)?.summary,
        )))
    }

    /// Deletes only the database row so in-flight audits can still read content-addressed tarballs.
    pub async fn delete_skill(&self, name: &str) -> Result<(), StoreError> {
        let normalized = validate_skill_name(name).map_err(api_err)?;
        let res = sqlx::query("DELETE FROM review_skills WHERE name = $1")
            .bind(&normalized)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!(
                "review skill \"{normalized}\" not found"
            )));
        }
        Ok(())
    }
}

fn normalize_lenses(list: &[String]) -> Result<Vec<String>, StoreError> {
    let mut set = BTreeSet::new();
    for raw in list {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            set.insert(validate_skill_lens(trimmed).map_err(api_err)?);
        }
    }
    Ok(set.into_iter().collect())
}

fn decode_stored_skill(row: &sqlx::postgres::PgRow) -> Result<StoredSkill, StoreError> {
    let overlay_md: String = row.try_get("overlay_md")?;
    Ok(StoredSkill {
        summary: ReviewSkillSummary {
            name: row.try_get("name")?,
            description: row.try_get("description")?,
            project: row.try_get("project")?,
            languages: row.try_get("languages")?,
            path_patterns: row.try_get("path_patterns")?,
            lenses: row.try_get("lenses")?,
            has_overlay: !overlay_md.is_empty(),
            overlay_md,
            content_hash: row.try_get("content_hash")?,
            enabled: row.try_get("enabled")?,
            file_count: row.try_get("file_count")?,
            total_bytes: row.try_get("total_bytes")?,
            created_at: Some(row.try_get("created_at")?),
            updated_at: Some(row.try_get("updated_at")?),
        },
        artifact_key: row.try_get("artifact_key")?,
    })
}
