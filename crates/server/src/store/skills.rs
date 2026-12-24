//! Database-backed multi-file review skill storage and filtering.

use std::collections::{BTreeSet, HashSet};

use krakozhia_api::skills::{
    ReviewSkillFileDigest, compute_skill_content_hash, skill_matches_any_path, validate_skill_lens,
    validate_skill_name,
};
use krakozhia_api::types::{
    ReviewSkillDetail, ReviewSkillFilePayload, ReviewSkillSummary, UpsertReviewSkillRequest,
};
use sha2::{Digest, Sha256};
use sqlx::Row;

use super::{Store, StoreError, normalize_languages, normalize_project, normalize_review_path};

const MAX_SKILL_FILES: usize = 512;
const MAX_SKILL_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SKILL_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_SKILL_FRONTMATTER_BYTES: usize = 64 * 1024;
const MAX_SKILL_OVERLAY_BYTES: usize = 256 * 1024;
const SKILL_MAIN_FILE: &str = "SKILL.md";

/// Filter criteria for listing database-backed review skills.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillFilter {
    /// Optional project scope filter (`"general"` selects global skills only).
    pub project: Option<String>,
    /// When true and `project` is set, also includes global skills (`project = ''`).
    pub include_general: bool,
    /// Optional normalized language filters.
    pub languages: Vec<String>,
    /// When true and `languages` is non-empty, also includes language-agnostic skills.
    pub include_language_agnostic: bool,
    /// When true, selects only language-agnostic skills.
    pub language_agnostic_only: bool,
    /// Optional touched file paths matched against skill `path_patterns`.
    pub file_paths: Vec<String>,
    /// Optional specialist lens filter.
    pub lens: Option<String>,
    /// When true, includes disabled skills.
    pub include_disabled: bool,
}

struct PreparedSkillFiles {
    files: Vec<ReviewSkillFilePayload>,
    description: String,
    total_bytes: i64,
}

struct SkillFrontmatter {
    name: String,
    description: String,
}

impl Store {
    /// Lists review skills matching `filter` ordered by name.
    pub async fn list_skills(
        &self,
        filter: &SkillFilter,
    ) -> Result<Vec<ReviewSkillSummary>, StoreError> {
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
            let normalized = normalize_languages(&filter.languages)?;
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
            Some(raw) if !raw.is_empty() => {
                validate_skill_lens(raw).map_err(|err| StoreError::InvalidArgument(err.message))?
            }
            _ => String::new(),
        };
        let has_file_paths = !filter.file_paths.is_empty();

        let rows = sqlx::query(
            "SELECT s.name, s.description, s.project, s.languages, s.path_patterns,
                    s.lenses, s.overlay_md, s.content_hash, s.enabled,
                    COALESCE(f.file_count, 0)::int AS file_count,
                    COALESCE(f.total_bytes, 0)::bigint AS total_bytes,
                    s.created_at, s.updated_at
             FROM review_skills s
             LEFT JOIN (
                 SELECT skill_name,
                        COUNT(*)::int AS file_count,
                        COALESCE(SUM(octet_length(content)), 0)::bigint AS total_bytes
                 FROM review_skill_files
                 GROUP BY skill_name
             ) f ON f.skill_name = s.name
             WHERE ($1::boolean OR s.enabled = TRUE)
               AND (
                   $2 = 'all'
                   OR ($2 = 'general' AND s.project = '')
                   OR ($2 = 'project' AND s.project = $3)
                   OR ($2 = 'project_or_general' AND s.project IN ('', $3))
               )
               AND (
                   ($7::boolean AND cardinality(s.path_patterns) > 0)
                   OR $4 = 'all'
                   OR ($4 = 'none' AND cardinality(s.languages) = 0)
                   OR ($4 = 'langs' AND s.languages && $5::text[])
                   OR ($4 = 'langs_or_none' AND (cardinality(s.languages) = 0 OR s.languages && $5::text[]))
               )
               AND ($6 = '' OR cardinality(s.lenses) = 0 OR $6 = ANY(s.lenses))
             ORDER BY s.name ASC",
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
            let overlay_md: String = row.try_get("overlay_md")?;
            let path_patterns: Vec<String> = row.try_get("path_patterns")?;
            if has_file_paths
                && !path_patterns.is_empty()
                && !skill_matches_any_path(&path_patterns, &filter.file_paths)
            {
                continue;
            }
            out.push(ReviewSkillSummary {
                name: row.try_get("name")?,
                description: row.try_get("description")?,
                project: row.try_get("project")?,
                languages: row.try_get("languages")?,
                path_patterns,
                lenses: row.try_get("lenses")?,
                has_overlay: !overlay_md.is_empty(),
                overlay_md,
                content_hash: row.try_get("content_hash")?,
                enabled: row.try_get("enabled")?,
                file_count: row.try_get("file_count")?,
                total_bytes: row.try_get("total_bytes")?,
                created_at: Some(row.try_get("created_at")?),
                updated_at: Some(row.try_get("updated_at")?),
            });
        }
        Ok(out)
    }

    /// Fetches one review skill and all stored file payloads.
    pub async fn get_skill(&self, name: &str) -> Result<ReviewSkillDetail, StoreError> {
        let normalized =
            validate_skill_name(name).map_err(|err| StoreError::InvalidArgument(err.message))?;

        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;

        let row = sqlx::query(
            "SELECT name, description, project, languages, path_patterns, lenses,
                    overlay_md, content_hash, enabled, created_at, updated_at
             FROM review_skills
             WHERE name = $1",
        )
        .bind(&normalized)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "review skill \"{normalized}\" not found"
            )));
        };

        let file_rows = sqlx::query(
            "SELECT rel_path, content, executable, sha256
             FROM review_skill_files
             WHERE skill_name = $1
             ORDER BY rel_path COLLATE \"C\" ASC",
        )
        .bind(&normalized)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let mut total_bytes: i64 = 0;
        let mut files = Vec::with_capacity(file_rows.len());
        for frow in file_rows {
            let content: Vec<u8> = frow.try_get("content")?;
            total_bytes += content.len() as i64;
            files.push(ReviewSkillFilePayload {
                rel_path: frow.try_get("rel_path")?,
                content,
                executable: frow.try_get("executable")?,
                sha256: frow.try_get("sha256")?,
            });
        }

        let overlay_md: String = row.try_get("overlay_md")?;
        let file_count = i32::try_from(files.len()).unwrap_or(i32::MAX);
        Ok(ReviewSkillDetail {
            skill: ReviewSkillSummary {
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
                file_count,
                total_bytes,
                created_at: Some(row.try_get("created_at")?),
                updated_at: Some(row.try_get("updated_at")?),
            },
            files,
        })
    }

    /// Validates and atomically creates or replaces a review skill.
    pub async fn upsert_skill(
        &self,
        name: &str,
        req: &UpsertReviewSkillRequest,
    ) -> Result<ReviewSkillSummary, StoreError> {
        let normalized =
            validate_skill_name(name).map_err(|err| StoreError::InvalidArgument(err.message))?;
        let prepared = prepare_skill_files(&normalized, &req.files)?;

        let new_project = match req.project.as_deref() {
            Some(raw) => Some(normalize_project(raw)?),
            None => None,
        };
        let new_languages = match req.languages.as_deref() {
            Some(list) => Some(normalize_languages(list)?),
            None => None,
        };
        let new_patterns = match req.path_patterns.as_deref() {
            Some(list) => Some(normalize_path_patterns(list)?),
            None => None,
        };
        let new_lenses = match req.lenses.as_deref() {
            Some(list) => Some(normalize_lenses(list)?),
            None => None,
        };

        let mut tx = self.pool.begin().await?;
        // Serialize concurrent first inserts because FOR UPDATE locks nothing when absent.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('review_skill:' || $1, 0))")
            .bind(&normalized)
            .execute(&mut *tx)
            .await?;

        let existing = sqlx::query(
            "SELECT project, languages, path_patterns, lenses, overlay_md, enabled
             FROM review_skills
             WHERE name = $1
             FOR UPDATE",
        )
        .bind(&normalized)
        .fetch_optional(&mut *tx)
        .await?;

        let (
            mut project,
            mut languages,
            mut path_patterns,
            mut lenses,
            mut overlay_md,
            mut enabled,
        ) = match existing {
            Some(row) => (
                row.try_get::<String, _>("project")?,
                row.try_get::<Vec<String>, _>("languages")?,
                row.try_get::<Vec<String>, _>("path_patterns")?,
                row.try_get::<Vec<String>, _>("lenses")?,
                row.try_get::<String, _>("overlay_md")?,
                row.try_get::<bool, _>("enabled")?,
            ),
            None => (
                String::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                String::new(),
                true,
            ),
        };

        if let Some(val) = new_project {
            project = val;
        }
        if let Some(val) = new_languages {
            languages = val;
        }
        if let Some(val) = new_patterns {
            path_patterns = val;
        }
        if let Some(val) = new_lenses {
            lenses = val;
        }
        if let Some(raw_overlay) = req.overlay_md.as_deref() {
            overlay_md = raw_overlay.trim().to_string();
        }
        if overlay_md.len() > MAX_SKILL_OVERLAY_BYTES {
            return Err(StoreError::InvalidArgument(format!(
                "overlay_md exceeds {MAX_SKILL_OVERLAY_BYTES} bytes"
            )));
        }
        if let Some(flag) = req.enabled {
            enabled = flag;
        }

        let digests: Vec<ReviewSkillFileDigest> = prepared
            .files
            .iter()
            .map(|f| ReviewSkillFileDigest {
                rel_path: f.rel_path.clone(),
                executable: f.executable,
                sha256: f.sha256.clone(),
            })
            .collect();
        let content_hash = compute_skill_content_hash(&overlay_md, &digests);

        let saved = sqlx::query(
            "INSERT INTO review_skills (
                name, description, project, languages, path_patterns, lenses,
                overlay_md, content_hash, enabled
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (name) DO UPDATE SET
                description = EXCLUDED.description,
                project = EXCLUDED.project,
                languages = EXCLUDED.languages,
                path_patterns = EXCLUDED.path_patterns,
                lenses = EXCLUDED.lenses,
                overlay_md = EXCLUDED.overlay_md,
                content_hash = EXCLUDED.content_hash,
                enabled = EXCLUDED.enabled,
                updated_at = NOW()
            RETURNING name, description, project, languages, path_patterns, lenses,
                      overlay_md, content_hash, enabled, created_at, updated_at",
        )
        .bind(&normalized)
        .bind(&prepared.description)
        .bind(&project)
        .bind(&languages)
        .bind(&path_patterns)
        .bind(&lenses)
        .bind(&overlay_md)
        .bind(&content_hash)
        .bind(enabled)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query("DELETE FROM review_skill_files WHERE skill_name = $1")
            .bind(&normalized)
            .execute(&mut *tx)
            .await?;
        for file in &prepared.files {
            sqlx::query(
                "INSERT INTO review_skill_files (skill_name, rel_path, content, executable, sha256)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(&normalized)
            .bind(&file.rel_path)
            .bind(&file.content)
            .bind(file.executable)
            .bind(&file.sha256)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        let saved_overlay: String = saved.try_get("overlay_md")?;
        Ok(ReviewSkillSummary {
            name: saved.try_get("name")?,
            description: saved.try_get("description")?,
            project: saved.try_get("project")?,
            languages: saved.try_get("languages")?,
            path_patterns: saved.try_get("path_patterns")?,
            lenses: saved.try_get("lenses")?,
            has_overlay: !saved_overlay.is_empty(),
            overlay_md: saved_overlay,
            content_hash: saved.try_get("content_hash")?,
            enabled: saved.try_get("enabled")?,
            file_count: i32::try_from(prepared.files.len()).unwrap_or(i32::MAX),
            total_bytes: prepared.total_bytes,
            created_at: Some(saved.try_get("created_at")?),
            updated_at: Some(saved.try_get("updated_at")?),
        })
    }

    /// Deletes a review skill by name, returning `StoreError::NotFound` if absent.
    pub async fn delete_skill(&self, name: &str) -> Result<(), StoreError> {
        let normalized =
            validate_skill_name(name).map_err(|err| StoreError::InvalidArgument(err.message))?;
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

fn prepare_skill_files(
    skill_name: &str,
    inputs: &[ReviewSkillFilePayload],
) -> Result<PreparedSkillFiles, StoreError> {
    if inputs.is_empty() {
        return Err(StoreError::InvalidArgument(
            "at least one skill file is required".to_string(),
        ));
    }
    if inputs.len() > MAX_SKILL_FILES {
        return Err(StoreError::InvalidArgument(format!(
            "skill \"{skill_name}\" exceeds maximum of {MAX_SKILL_FILES} files"
        )));
    }

    let mut seen = HashSet::with_capacity(inputs.len());
    let mut files = Vec::with_capacity(inputs.len());
    let mut total_bytes: usize = 0;
    let mut skill_md: Option<&[u8]> = None;

    for input in inputs {
        let clean_path = normalize_review_path(&input.rel_path)?;
        if !seen.insert(clean_path.clone()) {
            return Err(StoreError::InvalidArgument(format!(
                "duplicate skill file path \"{clean_path}\""
            )));
        }
        if input.content.len() > MAX_SKILL_FILE_BYTES {
            return Err(StoreError::InvalidArgument(format!(
                "skill file \"{clean_path}\" exceeds {MAX_SKILL_FILE_BYTES} bytes"
            )));
        }
        total_bytes = total_bytes.saturating_add(input.content.len());
        if total_bytes > MAX_SKILL_TOTAL_BYTES {
            return Err(StoreError::InvalidArgument(format!(
                "skill \"{skill_name}\" exceeds total size limit of {MAX_SKILL_TOTAL_BYTES} bytes"
            )));
        }
        if clean_path == SKILL_MAIN_FILE {
            skill_md = Some(input.content.as_slice());
        }
        let sha256 = hex::encode(Sha256::digest(&input.content));
        files.push(ReviewSkillFilePayload {
            rel_path: clean_path,
            content: input.content.clone(),
            executable: input.executable,
            sha256,
        });
    }

    let Some(skill_md_bytes) = skill_md else {
        return Err(StoreError::InvalidArgument(format!(
            "skill \"{skill_name}\" must include {SKILL_MAIN_FILE}"
        )));
    };
    let fm = validate_skill_frontmatter(skill_name, skill_md_bytes)?;
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(PreparedSkillFiles {
        files,
        description: fm.description,
        total_bytes: total_bytes as i64,
    })
}

fn validate_skill_frontmatter(
    expected_name: &str,
    raw: &[u8],
) -> Result<SkillFrontmatter, StoreError> {
    let fm = parse_skill_frontmatter(raw)?;
    if fm.name.is_empty() {
        return Err(StoreError::InvalidArgument(
            "SKILL.md frontmatter must set a non-empty name".to_string(),
        ));
    }
    if fm.name != expected_name {
        return Err(StoreError::InvalidArgument(format!(
            "SKILL.md frontmatter name \"{}\" does not match skill directory \"{expected_name}\"",
            fm.name
        )));
    }
    if fm.description.is_empty() {
        return Err(StoreError::InvalidArgument(
            "SKILL.md frontmatter must set a non-empty description".to_string(),
        ));
    }
    Ok(fm)
}

fn parse_skill_frontmatter(raw: &[u8]) -> Result<SkillFrontmatter, StoreError> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| StoreError::InvalidArgument("SKILL.md must be valid UTF-8".to_string()))?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized = stripped.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return Err(StoreError::InvalidArgument(
            "SKILL.md must start with YAML frontmatter delimiter ---".to_string(),
        ));
    };
    let bounded = if rest.len() > MAX_SKILL_FRONTMATTER_BYTES {
        let mut cut = MAX_SKILL_FRONTMATTER_BYTES;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        &rest[..cut]
    } else {
        rest
    };

    let mut header_lines = Vec::new();
    let mut closed = false;
    for line in bounded.split('\n') {
        if line.trim_end_matches([' ', '\t']) == "---" {
            closed = true;
            break;
        }
        header_lines.push(line);
    }
    if !closed {
        return Err(StoreError::InvalidArgument(
            "SKILL.md frontmatter is missing closing --- delimiter".to_string(),
        ));
    }

    let mut name = String::new();
    let mut description = String::new();
    let mut idx = 0;
    while idx < header_lines.len() {
        let line = header_lines[idx];
        let trimmed = line.trim();
        idx += 1;
        if trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            return Err(StoreError::InvalidArgument(
                "invalid SKILL.md YAML frontmatter line".to_string(),
            ));
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if key != "name" && key != "description" {
            continue;
        }
        let parsed = if matches!(val, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
            let mut block = Vec::new();
            while idx < header_lines.len() {
                let next = header_lines[idx];
                if next.starts_with([' ', '\t']) || next.trim().is_empty() {
                    block.push(next.trim());
                    idx += 1;
                } else {
                    break;
                }
            }
            block.join(" ")
        } else {
            unquote_yaml_scalar(val)?
        };
        if key == "name" {
            name = parsed.trim().to_string();
        } else {
            description = parsed.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }

    Ok(SkillFrontmatter { name, description })
}

fn unquote_yaml_scalar(raw: &str) -> Result<String, StoreError> {
    if let Some(rest) = raw.strip_prefix('\'') {
        let Some(inner) = rest.strip_suffix('\'') else {
            return Err(StoreError::InvalidArgument(
                "unterminated single-quoted YAML value in SKILL.md".to_string(),
            ));
        };
        return Ok(inner.replace("''", "'"));
    }
    if let Some(rest) = raw.strip_prefix('"') {
        let Some(inner) = rest.strip_suffix('"') else {
            return Err(StoreError::InvalidArgument(
                "unterminated double-quoted YAML value in SKILL.md".to_string(),
            ));
        };
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => {
                        return Err(StoreError::InvalidArgument(
                            "dangling escape in SKILL.md YAML frontmatter".to_string(),
                        ));
                    }
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }
    Ok(raw.to_string())
}

fn normalize_path_patterns(raw: &[String]) -> Result<Vec<String>, StoreError> {
    let mut set = BTreeSet::new();
    for entry in raw {
        let clean = entry.replace('\\', "/");
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            return Err(StoreError::InvalidArgument(
                "empty skill path pattern".to_string(),
            ));
        }
        if trimmed.starts_with('/') {
            return Err(StoreError::InvalidArgument(format!(
                "skill path pattern \"{entry}\" must be relative"
            )));
        }
        for seg in trimmed.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(StoreError::InvalidArgument(format!(
                    "invalid segment \"{seg}\" in skill path pattern \"{entry}\""
                )));
            }
            if seg != "**" && !has_balanced_char_class(seg) {
                return Err(StoreError::InvalidArgument(format!(
                    "invalid skill path pattern \"{entry}\""
                )));
            }
        }
        set.insert(trimmed.to_string());
    }
    Ok(set.into_iter().collect())
}

fn has_balanced_char_class(seg: &str) -> bool {
    let mut chars = seg.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if chars.next().is_none() {
                return false;
            }
            continue;
        }
        if ch == '[' {
            let mut closed = false;
            let mut first = true;
            while let Some(next) = chars.next() {
                if next == '\\' {
                    if chars.next().is_none() {
                        return false;
                    }
                    first = false;
                    continue;
                }
                if next == ']' && !first {
                    closed = true;
                    break;
                }
                first = false;
            }
            if !closed {
                return false;
            }
        }
    }
    true
}

fn normalize_lenses(raw: &[String]) -> Result<Vec<String>, StoreError> {
    let mut set = BTreeSet::new();
    for entry in raw {
        let normalized =
            validate_skill_lens(entry).map_err(|err| StoreError::InvalidArgument(err.message))?;
        set.insert(normalized);
    }
    Ok(set.into_iter().collect())
}
