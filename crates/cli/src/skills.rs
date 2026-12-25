//! Single review skills bundle packer and RustFS uploader.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use krakozhia_artifacts::{
    ArtifactKey, ArtifactStore, SkillBundleInput, pack_skills_bundle_tar_zst,
};
use krakozhia_protocol::lang::normalize_languages;
use krakozhia_protocol::skill::{
    MAX_SKILL_FILE_BYTES, MAX_SKILL_FILES, MAX_SKILL_OVERLAY_BYTES, MAX_SKILL_TOTAL_BYTES,
    ReviewSkillFileDigest, ReviewSkillFilePayload, SKILL_MAIN_FILE, SkillFrontmatter,
    SkillsBundleEntry, compute_skill_content_hash, normalize_path_patterns,
    parse_skill_frontmatter, validate_skill_lens, validate_skill_name,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Skills command group.
#[derive(Debug, Subcommand)]
pub enum SkillsCommand {
    /// Package all skills from a manifest JSON file into `skills/bundle.tar.zst`.
    Upload(UploadArgs),
}

/// Arguments for `krakozhia skills upload`.
#[derive(Debug, Args)]
pub struct UploadArgs {
    /// Path to the review skills manifest JSON file.
    #[arg(long, default_value = "kb/review-skills.json")]
    pub manifest: PathBuf,
    /// Validate and pack the bundle locally without uploading to RustFS.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Print summary as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Deserialize)]
struct BundleManifestFile {
    skills: Vec<ManifestSkillEntry>,
}

#[derive(Debug, Deserialize)]
struct ManifestSkillEntry {
    name: String,
    source: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    path_patterns: Vec<String>,
    #[serde(default)]
    lenses: Vec<String>,
    #[serde(default)]
    overlay: String,
}

#[derive(Debug, Serialize)]
struct UploadSummary {
    key: String,
    skill_count: usize,
    archive_bytes: usize,
    #[serde(skip_serializing_if = "is_false")]
    dry_run: bool,
    skills: Vec<String>,
}

struct SkillWalkState {
    files: Vec<ReviewSkillFilePayload>,
    total_bytes: u64,
    skill_md_index: Option<usize>,
}

/// Validates and packs `skills/bundle.tar.zst` locally without uploading.
pub fn execute_upload_dry_run(args: &UploadArgs, stdout: &mut (dyn Write + Send)) -> Result<()> {
    let (bundle_bytes, summary) = build_bundle(&args.manifest, true)?;
    let _ = bundle_bytes;
    write_summary(stdout, &summary, args.json)
}

/// Validates, packs, and uploads `skills/bundle.tar.zst` to RustFS.
pub async fn execute_upload(
    args: &UploadArgs,
    artifacts: &ArtifactStore,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let manifest_path = args.manifest.clone();
    let (bundle_bytes, summary) =
        tokio::task::spawn_blocking(move || build_bundle(&manifest_path, false)).await??;
    let key = ArtifactKey::skills_bundle();
    artifacts
        .put_bytes(&key, bundle_bytes)
        .await
        .with_context(|| format!("upload {key} to RustFS"))?;
    write_summary(stdout, &summary, args.json)
}

fn build_bundle(manifest_path: &Path, dry_run: bool) -> Result<(bytes::Bytes, UploadSummary)> {
    let raw = fs::read_to_string(manifest_path)
        .with_context(|| format!("read skills manifest {}", manifest_path.display()))?;
    let manifest: BundleManifestFile =
        serde_json::from_str(&raw).context("parse skills manifest JSON")?;
    if manifest.skills.is_empty() {
        bail!("skills manifest contains zero skills");
    }

    let manifest_abs = fs::canonicalize(manifest_path)
        .with_context(|| format!("resolve manifest path {}", manifest_path.display()))?;
    let repo_root = infer_repo_root(&manifest_abs);
    let agents_skills = resolve_agents_skills_dir()?;

    let mut inputs = Vec::with_capacity(manifest.skills.len());
    let mut seen_names = BTreeSet::new();
    let mut skill_names = Vec::with_capacity(manifest.skills.len());

    for entry in &manifest.skills {
        let name = validate_skill_name(&entry.name).map_err(|err| anyhow::anyhow!(err.message))?;
        if !seen_names.insert(name.clone()) {
            bail!("duplicate skill {name:?} in manifest");
        }
        let source_root = expand_manifest_path(&entry.source, &repo_root, &agents_skills)?;
        let skill_dir = source_root.join(&name);
        let resolved_dir = resolve_skill_dir(&skill_dir, &name)?;

        let mut walk = SkillWalkState {
            files: Vec::new(),
            total_bytes: 0,
            skill_md_index: None,
        };
        walk_skill_dir(&name, &resolved_dir, &resolved_dir, &mut walk)?;
        let Some(skill_md_idx) = walk.skill_md_index else {
            bail!("skill {name:?} missing {SKILL_MAIN_FILE}");
        };
        let fm = validate_skill_frontmatter(&name, &walk.files[skill_md_idx].content)?;
        walk.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

        let overlay_md = if entry.overlay.trim().is_empty() {
            String::new()
        } else {
            let overlay_path = expand_manifest_path(&entry.overlay, &repo_root, &agents_skills)?;
            let text = fs::read_to_string(&overlay_path)
                .with_context(|| format!("read overlay {}", overlay_path.display()))?;
            let trimmed = text.trim().to_string();
            if trimmed.len() > MAX_SKILL_OVERLAY_BYTES {
                bail!("overlay for {name:?} exceeds {MAX_SKILL_OVERLAY_BYTES} bytes");
            }
            trimmed
        };

        let project = normalize_project(&entry.project)?;
        let languages = if entry.languages.is_empty() {
            Vec::new()
        } else {
            normalize_languages(&entry.languages).map_err(|err| anyhow::anyhow!(err.message))?
        };
        let path_patterns = if entry.path_patterns.is_empty() {
            Vec::new()
        } else {
            normalize_path_patterns(&entry.path_patterns)
                .map_err(|err| anyhow::anyhow!(err.message))?
        };
        let lenses = normalize_lenses(&entry.lenses)?;

        let digests: Vec<ReviewSkillFileDigest> = walk
            .files
            .iter()
            .map(|f| ReviewSkillFileDigest {
                rel_path: f.rel_path.clone(),
                executable: f.executable,
                sha256: f.sha256.clone(),
            })
            .collect();
        let content_hash = compute_skill_content_hash(&overlay_md, &digests);

        skill_names.push(name.clone());
        inputs.push(SkillBundleInput {
            meta: SkillsBundleEntry {
                name,
                description: fm.description,
                project,
                languages,
                path_patterns,
                lenses,
                overlay_md,
                content_hash,
            },
            files: walk.files,
        });
    }

    inputs.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
    skill_names.sort();
    let bundle_bytes = pack_skills_bundle_tar_zst(&inputs).context("pack skills bundle")?;
    let summary = UploadSummary {
        key: ArtifactKey::skills_bundle().to_string(),
        skill_count: inputs.len(),
        archive_bytes: bundle_bytes.len(),
        dry_run,
        skills: skill_names,
    };
    Ok((bundle_bytes, summary))
}

fn write_summary(
    stdout: &mut (dyn Write + Send),
    summary: &UploadSummary,
    json: bool,
) -> Result<()> {
    if json {
        writeln!(stdout, "{}", serde_json::to_string_pretty(summary)?)?;
        return Ok(());
    }
    let prefix = if summary.dry_run { "[dry-run] " } else { "" };
    writeln!(
        stdout,
        "{prefix}skills bundle ready: key={} skills={} bytes={}",
        summary.key, summary.skill_count, summary.archive_bytes
    )?;
    Ok(())
}

fn infer_repo_root(manifest_abs: &Path) -> PathBuf {
    let parent = manifest_abs.parent().unwrap_or(manifest_abs);
    if parent.file_name().and_then(|s| s.to_str()) == Some("kb")
        && let Some(grand) = parent.parent()
    {
        return grand.to_path_buf();
    }
    parent.to_path_buf()
}

fn resolve_agents_skills_dir() -> Result<PathBuf> {
    if let Ok(explicit) = std::env::var("AGENTS_SKILLS")
        && !explicit.trim().is_empty()
    {
        return Ok(PathBuf::from(explicit.trim()));
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow::anyhow!("cannot resolve HOME or AGENTS_SKILLS"))?;
    Ok(PathBuf::from(home).join(".agents").join("skills"))
}

fn expand_manifest_path(raw: &str, repo_root: &Path, agents_skills: &Path) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("manifest path entry must not be empty");
    }
    if let Some(rest) = trimmed.strip_prefix("$AGENTS_SKILLS") {
        let suffix = rest.trim_start_matches('/');
        return Ok(if suffix.is_empty() {
            agents_skills.to_path_buf()
        } else {
            agents_skills.join(suffix)
        });
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(repo_root.join(path))
    }
}

fn resolve_skill_dir(skill_dir: &Path, name: &str) -> Result<PathBuf> {
    let lmeta = fs::symlink_metadata(skill_dir)
        .with_context(|| format!("skill {name:?} not found at {}", skill_dir.display()))?;
    let resolved = if lmeta.file_type().is_symlink() {
        fs::canonicalize(skill_dir)
            .with_context(|| format!("resolve skill symlink {}", skill_dir.display()))?
    } else {
        skill_dir.to_path_buf()
    };
    let meta = fs::metadata(&resolved)
        .with_context(|| format!("stat skill directory {}", resolved.display()))?;
    if !meta.is_dir() {
        bail!(
            "skill {name:?} at {} is not a directory",
            resolved.display()
        );
    }
    Ok(resolved)
}

fn walk_skill_dir(
    name: &str,
    root: &Path,
    current: &Path,
    state: &mut SkillWalkState,
) -> Result<()> {
    let mut entries: Vec<PathBuf> = fs::read_dir(current)?
        .map(|res| res.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    entries.sort();

    for path in entries {
        let rel = path
            .strip_prefix(root)
            .with_context(|| format!("compute relative path for {:?}", path))?;
        let rel_slash = rel.to_string_lossy().replace('\\', "/");
        let base = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let meta = fs::symlink_metadata(&path).with_context(|| format!("lstat {:?}", path))?;
        let file_type = meta.file_type();

        if file_type.is_symlink() {
            bail!("skill {name:?} contains nested symlink {rel_slash:?}");
        }
        if file_type.is_dir() {
            if base == ".git" || rel_slash == ".github" {
                continue;
            }
            walk_skill_dir(name, root, &path, state)?;
            continue;
        }
        if !file_type.is_file() {
            bail!("skill {name:?} contains non-regular file {rel_slash:?}");
        }
        if base == ".DS_Store" || base == "Thumbs.db" || rel_slash == "CHANGELOG.md" {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico"
        ) {
            continue;
        }
        if meta.len() > MAX_SKILL_FILE_BYTES as u64 {
            bail!("skill {name:?} file {rel_slash:?} exceeds {MAX_SKILL_FILE_BYTES} bytes");
        }
        state.total_bytes = state.total_bytes.saturating_add(meta.len());
        if state.total_bytes > MAX_SKILL_TOTAL_BYTES as u64 {
            bail!("skill {name:?} exceeds total size limit of {MAX_SKILL_TOTAL_BYTES} bytes");
        }
        if state.files.len() >= MAX_SKILL_FILES {
            bail!("skill {name:?} exceeds maximum of {MAX_SKILL_FILES} files");
        }

        let content = fs::read(&path).with_context(|| format!("read {:?}", path))?;
        let sha256 = hex::encode(Sha256::digest(&content));
        if rel_slash == SKILL_MAIN_FILE {
            state.skill_md_index = Some(state.files.len());
        }
        state.files.push(ReviewSkillFilePayload {
            rel_path: rel_slash,
            content,
            executable: is_executable(&meta),
            sha256,
        });
    }

    Ok(())
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

fn validate_skill_frontmatter(expected_name: &str, raw: &[u8]) -> Result<SkillFrontmatter> {
    let fm = parse_skill_frontmatter(raw).map_err(|err| anyhow::anyhow!(err.message))?;
    if fm.name.is_empty() {
        bail!("SKILL.md frontmatter must set a non-empty name");
    }
    if fm.name != expected_name {
        bail!(
            "SKILL.md frontmatter name {:?} does not match skill directory {expected_name:?}",
            fm.name
        );
    }
    if fm.description.is_empty() {
        bail!("SKILL.md frontmatter must set a non-empty description");
    }
    Ok(fm)
}

fn normalize_project(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("general") {
        return Ok(String::new());
    }
    if trimmed.contains(['/', '#', ' ', '\t', '\r', '\n']) {
        bail!("project name {trimmed:?} cannot contain '/', '#', or whitespace");
    }
    Ok(trimmed.to_string())
}

fn normalize_lenses(raw: &[String]) -> Result<Vec<String>> {
    let mut set = BTreeSet::new();
    for entry in raw {
        let norm = validate_skill_lens(entry).map_err(|err| anyhow::anyhow!(err.message))?;
        set.insert(norm);
    }
    Ok(set.into_iter().collect())
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use krakozhia_artifacts::extract_skills_bundle;
    use tempfile::TempDir;

    use super::*;

    fn write_valid_skill(root: &Path, name: &str, description: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(SKILL_MAIN_FILE),
            format!("---\nname: {name}\ndescription: {description}\n---\nBody\n"),
        )
        .unwrap();
        dir
    }

    #[test]
    fn build_bundle_merges_overlay_and_rejects_invalid_skills() {
        let tmp = TempDir::new().unwrap();
        let skills_root = tmp.path().join("skills");
        write_valid_skill(&skills_root, "alpha", "Alpha skill");
        let overlay = tmp.path().join("alpha.md");
        fs::write(&overlay, "Extra overlay rule\n").unwrap();

        let manifest = tmp.path().join("manifest.json");
        fs::write(
            &manifest,
            serde_json::json!({
                "skills": [{
                    "name": "alpha",
                    "source": skills_root.to_str().unwrap(),
                    "overlay": overlay.to_str().unwrap()
                }]
            })
            .to_string(),
        )
        .unwrap();
        let (packed, summary) = build_bundle(&manifest, true).unwrap();
        assert_eq!(summary.skill_count, 1);
        let extract_dir = tmp.path().join("out");
        let extracted = extract_skills_bundle(&packed, &extract_dir).unwrap();
        assert_eq!(extracted.skills[0].name, "alpha");
        let merged = fs::read_to_string(extract_dir.join("alpha/SKILL.md")).unwrap();
        assert!(merged.contains("Extra overlay rule"));

        // Duplicate skill names are rejected.
        fs::write(
            &manifest,
            serde_json::json!({
                "skills": [
                    { "name": "alpha", "source": skills_root.to_str().unwrap() },
                    { "name": "alpha", "source": skills_root.to_str().unwrap() }
                ]
            })
            .to_string(),
        )
        .unwrap();
        assert!(
            build_bundle(&manifest, true)
                .unwrap_err()
                .to_string()
                .contains("duplicate skill")
        );

        // Frontmatter name mismatch is rejected.
        let mismatch_dir = skills_root.join("mismatch");
        fs::create_dir_all(&mismatch_dir).unwrap();
        fs::write(
            mismatch_dir.join(SKILL_MAIN_FILE),
            "---\nname: wrong\ndescription: desc\n---\nBody\n",
        )
        .unwrap();
        fs::write(
            &manifest,
            serde_json::json!({
                "skills": [{ "name": "mismatch", "source": skills_root.to_str().unwrap() }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(
            build_bundle(&manifest, true)
                .unwrap_err()
                .to_string()
                .contains("does not match")
        );

        // File exceeding MAX_SKILL_FILE_BYTES is rejected.
        let huge_dir = write_valid_skill(&skills_root, "huge", "Too large");
        fs::write(
            huge_dir.join("big.txt"),
            vec![b'x'; MAX_SKILL_FILE_BYTES + 1],
        )
        .unwrap();
        fs::write(
            &manifest,
            serde_json::json!({
                "skills": [{ "name": "huge", "source": skills_root.to_str().unwrap() }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(
            build_bundle(&manifest, true)
                .unwrap_err()
                .to_string()
                .contains("exceeds")
        );

        // Nested symlink inside skill directory is rejected.
        #[cfg(unix)]
        {
            let link_dir = write_valid_skill(&skills_root, "linked", "Has symlink");
            std::os::unix::fs::symlink("/etc/hosts", link_dir.join("escape.txt")).unwrap();
            fs::write(
                &manifest,
                serde_json::json!({
                    "skills": [{ "name": "linked", "source": skills_root.to_str().unwrap() }]
                })
                .to_string(),
            )
            .unwrap();
            assert!(
                build_bundle(&manifest, true)
                    .unwrap_err()
                    .to_string()
                    .contains("nested symlink")
            );
        }
    }
}
