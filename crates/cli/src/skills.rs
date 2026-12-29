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
    MAX_GLOBAL_RULES_BYTES, MAX_SKILL_FILE_BYTES, MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES,
    ReviewSkillFileDigest, ReviewSkillFilePayload, SKILL_MAIN_FILE, SkillFrontmatter,
    SkillsBundleEntry, compute_skill_content_hash, normalize_path_patterns,
    normalize_repo_patterns, parse_skill_frontmatter, validate_global_rules, validate_skill_lens,
    validate_skill_name,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Subcommand)]
pub(crate) enum SkillsCommand {
    /// Package all skills from a manifest JSON file into `skills/bundle.tar.zst`.
    Upload(UploadArgs),
}

#[derive(Debug, Args)]
pub(crate) struct UploadArgs {
    /// Path to the review skills manifest JSON file.
    #[arg(long, default_value = "review-skills/manifest.json")]
    manifest: PathBuf,
    /// Validate and pack the bundle locally without uploading to RustFS.
    #[arg(long = "dry-run")]
    pub(crate) dry_run: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleManifestFile {
    #[serde(default)]
    global_rules: Option<String>,
    skills: Vec<ManifestSkillEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestSkillEntry {
    name: String,
    #[serde(default)]
    repo_patterns: Vec<String>,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    path_patterns: Vec<String>,
    #[serde(default)]
    lenses: Vec<String>,
}

#[derive(Debug)]
struct UploadSummary {
    key: String,
    skill_count: usize,
    archive_bytes: usize,
    dry_run: bool,
}

#[derive(Debug)]
struct BuiltSkillsBundle {
    bytes: bytes::Bytes,
    summary: UploadSummary,
}

struct SkillWalkState {
    files: Vec<ReviewSkillFilePayload>,
    total_bytes: u64,
    skill_md_index: Option<usize>,
}

pub(crate) async fn execute_upload(
    args: &UploadArgs,
    artifacts: Option<&ArtifactStore>,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let manifest_path = args.manifest.clone();
    let dry_run = args.dry_run;
    let built =
        tokio::task::spawn_blocking(move || build_bundle(&manifest_path, dry_run)).await??;
    if !dry_run {
        let store = artifacts.ok_or_else(|| anyhow::anyhow!("RustFS store required"))?;
        let key = ArtifactKey::skills_bundle();
        store
            .put_bytes(&key, built.bytes)
            .await
            .with_context(|| format!("upload {key} to RustFS"))?;
    }
    write_summary(stdout, &built.summary)
}

fn build_bundle(manifest_path: &Path, dry_run: bool) -> Result<BuiltSkillsBundle> {
    let raw = fs::read_to_string(manifest_path)
        .with_context(|| format!("read skills manifest {}", manifest_path.display()))?;
    let manifest: BundleManifestFile =
        serde_json::from_str(&raw).context("parse skills manifest JSON")?;
    if manifest.skills.is_empty() {
        bail!("skills manifest contains zero skills");
    }

    let manifest_abs = fs::canonicalize(manifest_path)
        .with_context(|| format!("resolve manifest path {}", manifest_path.display()))?;
    let manifest_dir = manifest_abs.parent().unwrap_or(&manifest_abs);
    let global_rules = read_global_rules(manifest.global_rules.as_deref(), manifest_dir)?;

    let mut inputs = Vec::with_capacity(manifest.skills.len());
    let mut seen_names = BTreeSet::new();

    for entry in &manifest.skills {
        let name = validate_skill_name(&entry.name)?;
        if !seen_names.insert(name.clone()) {
            bail!("duplicate skill {name:?} in manifest");
        }
        let resolved_dir = resolve_skill_dir(&manifest_dir.join(&name), &name)?;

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

        let repo_patterns = normalize_repo_patterns(&entry.repo_patterns)?;
        let languages = normalize_languages(&entry.languages)?;
        let path_patterns = normalize_path_patterns(&entry.path_patterns)?;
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
        let content_hash = compute_skill_content_hash(&digests);

        inputs.push(SkillBundleInput {
            meta: SkillsBundleEntry {
                name,
                description: fm.description,
                repo_patterns,
                languages,
                path_patterns,
                lenses,
                content_hash,
            },
            files: walk.files,
        });
    }

    inputs.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
    let bytes = pack_skills_bundle_tar_zst(&inputs, global_rules.as_deref())
        .context("pack skills bundle")?;
    let summary = UploadSummary {
        key: ArtifactKey::skills_bundle().to_string(),
        skill_count: inputs.len(),
        archive_bytes: bytes.len(),
        dry_run,
    };
    Ok(BuiltSkillsBundle { bytes, summary })
}

fn write_summary(stdout: &mut (dyn Write + Send), summary: &UploadSummary) -> Result<()> {
    let prefix = if summary.dry_run { "[dry-run] " } else { "" };
    writeln!(
        stdout,
        "{prefix}skills bundle ready: key={} skills={} bytes={}",
        summary.key, summary.skill_count, summary.archive_bytes
    )?;
    Ok(())
}

fn read_global_rules(raw_path: Option<&str>, manifest_dir: &Path) -> Result<Option<Vec<u8>>> {
    let Some(raw) = raw_path else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let rel_or_abs = Path::new(trimmed);
    let path = if rel_or_abs.is_absolute() {
        rel_or_abs.to_path_buf()
    } else {
        manifest_dir.join(rel_or_abs)
    };
    let meta = fs::symlink_metadata(&path)
        .with_context(|| format!("global rules file not found at {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!("global rules file {} must not be a symlink", path.display());
    }
    if !meta.file_type().is_file() {
        bail!(
            "global rules file {} must be a regular file",
            path.display()
        );
    }
    if meta.len() > MAX_GLOBAL_RULES_BYTES as u64 {
        bail!("global rules file exceeds {MAX_GLOBAL_RULES_BYTES} bytes");
    }
    let bytes = fs::read(&path).with_context(|| format!("read global rules {}", path.display()))?;
    validate_global_rules(&bytes)?;
    Ok(Some(bytes))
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
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                ["png", "jpg", "jpeg", "gif", "webp", "ico"]
                    .iter()
                    .any(|ignored| ext.eq_ignore_ascii_case(ignored))
            })
        {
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
    let fm = parse_skill_frontmatter(raw)?;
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

fn normalize_lenses(raw: &[String]) -> Result<Vec<String>> {
    let set = raw
        .iter()
        .map(|entry| validate_skill_lens(entry))
        .collect::<Result<BTreeSet<_>, _>>()?;
    Ok(set.into_iter().collect())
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
    fn build_bundle_packs_valid_and_rejects_invalid_skills() {
        let tmp = TempDir::new().unwrap();
        write_valid_skill(tmp.path(), "alpha", "Alpha skill");
        fs::write(tmp.path().join("GLOBAL_RULES.md"), "# Global Rules\n").unwrap();

        let manifest = tmp.path().join("manifest.json");
        fs::write(
            &manifest,
            serde_json::json!({
                "global_rules": "GLOBAL_RULES.md",
                "skills": [{
                    "name": "alpha",
                    "repo_patterns": ["Rapira-RS/*"]
                }]
            })
            .to_string(),
        )
        .unwrap();
        let built = build_bundle(&manifest, true).unwrap();
        assert_eq!(built.summary.skill_count, 1);
        let extract_dir = tmp.path().join("out");
        let extracted = extract_skills_bundle(&built.bytes, &extract_dir).unwrap();
        assert_eq!(extracted.skills[0].name, "alpha");
        assert_eq!(extracted.skills[0].repo_patterns, vec!["rapira-rs/*"]);
        let skill_md = fs::read_to_string(extract_dir.join("alpha/SKILL.md")).unwrap();
        assert!(skill_md.contains("Body"));
        assert_eq!(
            fs::read_to_string(extract_dir.join("GLOBAL_RULES.md")).unwrap(),
            "# Global Rules\n"
        );

        fs::write(
            tmp.path().join("GLOBAL_RULES.md"),
            vec![b'g'; MAX_GLOBAL_RULES_BYTES + 1],
        )
        .unwrap();
        assert!(
            build_bundle(&manifest, true)
                .unwrap_err()
                .to_string()
                .contains("exceeds")
        );

        fs::write(tmp.path().join("GLOBAL_RULES.md"), [0xff, 0xfe]).unwrap();
        assert!(
            build_bundle(&manifest, true)
                .unwrap_err()
                .to_string()
                .contains("UTF-8")
        );

        #[cfg(unix)]
        {
            let link_rules = tmp.path().join("rules-link.md");
            std::os::unix::fs::symlink(tmp.path().join("GLOBAL_RULES.md"), &link_rules).unwrap();
            fs::write(
                &manifest,
                serde_json::json!({
                    "global_rules": "rules-link.md",
                    "skills": [{ "name": "alpha" }]
                })
                .to_string(),
            )
            .unwrap();
            assert!(
                build_bundle(&manifest, true)
                    .unwrap_err()
                    .to_string()
                    .contains("symlink")
            );
        }

        fs::write(
            &manifest,
            serde_json::json!({
                "skills": [
                    { "name": "alpha" },
                    { "name": "alpha" }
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

        let mismatch_dir = tmp.path().join("mismatch");
        fs::create_dir_all(&mismatch_dir).unwrap();
        fs::write(
            mismatch_dir.join(SKILL_MAIN_FILE),
            "---\nname: wrong\ndescription: desc\n---\nBody\n",
        )
        .unwrap();
        fs::write(
            &manifest,
            serde_json::json!({
                "skills": [{ "name": "mismatch" }]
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

        let huge_dir = write_valid_skill(tmp.path(), "huge", "Too large");
        fs::write(
            huge_dir.join("big.txt"),
            vec![b'x'; MAX_SKILL_FILE_BYTES + 1],
        )
        .unwrap();
        fs::write(
            &manifest,
            serde_json::json!({
                "skills": [{ "name": "huge" }]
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

        #[cfg(unix)]
        {
            let link_dir = write_valid_skill(tmp.path(), "linked", "Has symlink");
            std::os::unix::fs::symlink("/etc/hosts", link_dir.join("escape.txt")).unwrap();
            fs::write(
                &manifest,
                serde_json::json!({
                    "skills": [{ "name": "linked" }]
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

    #[test]
    fn build_bundle_rejects_unknown_manifest_fields() {
        let tmp = TempDir::new().unwrap();
        write_valid_skill(tmp.path(), "alpha", "Alpha skill");
        let manifest = tmp.path().join("manifest.json");

        let cases = [
            (
                "top_level_extra",
                serde_json::json!({
                    "extra": true,
                    "skills": [{ "name": "alpha" }]
                }),
                "extra",
            ),
            (
                "skill_upstream",
                serde_json::json!({
                    "skills": [{
                        "name": "alpha",
                        "upstream": { "repo": "o/r" }
                    }]
                }),
                "upstream",
            ),
            (
                "skill_typo_language",
                serde_json::json!({
                    "skills": [{
                        "name": "alpha",
                        "language": ["rust"]
                    }]
                }),
                "language",
            ),
        ];

        for (label, payload, field) in cases {
            fs::write(&manifest, payload.to_string()).unwrap();
            let err = format!("{:#}", build_bundle(&manifest, true).unwrap_err());
            assert!(
                err.contains("unknown field") && err.contains(field),
                "case {label}: unexpected error: {err}"
            );
        }
    }
}
