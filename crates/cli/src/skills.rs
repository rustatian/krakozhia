//! Review skills subcommands (`sync`, `list`, `show`, `delete`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use krakozhia_api::skills::{
    ReviewSkillFileDigest, compute_skill_content_hash, validate_skill_lens, validate_skill_name,
};
use krakozhia_api::types::{ReviewSkillFilePayload, ReviewSkillSummary, UpsertReviewSkillRequest};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::client::{CliClient, ListSkillsParams};

const MAX_SKILL_FILES: usize = 512;
const MAX_SKILL_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SKILL_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SKILL_FRONTMATTER_BYTES: usize = 64 * 1024;
const MAX_SKILL_OVERLAY_BYTES: usize = 256 * 1024;
const MAX_LANGUAGE_LEN: usize = 32;
const SKILL_MAIN_FILE: &str = "SKILL.md";

/// Skills command group.
#[derive(Debug, Subcommand)]
pub enum SkillsCommand {
    /// Validate and upload review skills from local directories.
    Sync(SyncArgs),
    /// List database-backed review skills.
    List(ListArgs),
    /// Show metadata and files for one review skill.
    Show(ShowArgs),
    /// Delete one database-backed review skill.
    Delete(DeleteArgs),
}

/// Arguments for `krakozhia skills sync`.
#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Optional subset of skill names to sync.
    pub names: Vec<String>,
    /// Skills root directory or single skill directory (default `~/.agents/skills`).
    #[arg(long)]
    pub from: Option<String>,
    /// Comma-separated subset of skill names to sync.
    #[arg(long)]
    pub only: Option<String>,
    /// Optional project scope (empty or `general` means all projects).
    #[arg(long)]
    pub project: Option<String>,
    /// Optional comma-separated language scopes (empty clears languages when set).
    #[arg(long)]
    pub languages: Option<String>,
    /// Optional repeatable `**`-aware glob pattern or comma-separated list (single empty value clears path_patterns).
    #[arg(long = "path-pattern")]
    pub path_pattern: Vec<String>,
    /// Optional repeatable specialist lens name or comma-separated list (single empty value clears lenses).
    #[arg(long = "lens")]
    pub lens: Vec<String>,
    /// Optional Markdown file stored as overlay_md (empty clears overlay_md; allowed only when syncing 1 skill).
    #[arg(long)]
    pub overlay: Option<String>,
    /// Set whether synced skills are enabled (`--enabled`, `--enabled=true`, or `--enabled=false`).
    #[arg(
        long,
        require_equals = true,
        num_args = 0..=1,
        default_missing_value = "true"
    )]
    pub enabled: Option<bool>,
    /// Delete remote skills absent from `--from` (full root sync only).
    #[arg(long)]
    pub prune: bool,
    /// Validate and report planned changes without contacting or writing to the server.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Print sync summary as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia skills list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Filter by project.
    #[arg(long)]
    pub project: Option<String>,
    /// Include general skills alongside `--project`.
    #[arg(long = "include-general")]
    pub include_general: bool,
    /// Filter by comma-separated languages (or `none` for language-agnostic skills).
    #[arg(long)]
    pub languages: Option<String>,
    /// Filter by specialist lens name.
    #[arg(long)]
    pub lens: Option<String>,
    /// Include language-agnostic skills alongside `--languages`.
    #[arg(long = "include-agnostic")]
    pub include_agnostic: bool,
    /// Include disabled skills.
    #[arg(long = "include-disabled")]
    pub include_disabled: bool,
    /// Print skills as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia skills show`.
#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Skill name to inspect.
    pub name: String,
    /// Print full skill detail as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia skills delete`.
#[derive(Debug, Args)]
pub struct DeleteArgs {
    /// Skill name to delete.
    pub name: String,
}

#[derive(Debug, Serialize)]
struct SkillsSyncSummary {
    created: usize,
    updated: usize,
    unchanged: usize,
    deleted: usize,
    #[serde(skip_serializing_if = "is_false")]
    dry_run: bool,
    skills: Vec<String>,
}

struct LocalSkillPackage {
    name: String,
    files: Vec<ReviewSkillFilePayload>,
}

struct PreparedSync {
    packages: Vec<LocalSkillPackage>,
    meta: UpsertReviewSkillRequest,
    prune: bool,
}

struct SkillDiscovery {
    packages: Vec<LocalSkillPackage>,
    single_skill_mode: bool,
}

struct SkillWalkState {
    files: Vec<ReviewSkillFilePayload>,
    total_bytes: u64,
    skill_md: Option<Vec<u8>>,
}

struct SkillFrontmatter {
    name: String,
    description: String,
}

/// Runs `skills sync --dry-run` locally without contacting the server.
pub fn execute_dry_run_sync(args: &SyncArgs, stdout: &mut (dyn Write + Send)) -> Result<()> {
    let prepared = prepare_sync(args)?;
    let summary = SkillsSyncSummary {
        created: prepared.packages.len(),
        updated: 0,
        unchanged: 0,
        deleted: 0,
        dry_run: true,
        skills: prepared.packages.into_iter().map(|pkg| pkg.name).collect(),
    };
    write_sync_summary(stdout, &summary, args.json)
}

/// Dispatches a `skills` subcommand against `client`.
pub async fn execute(
    command: SkillsCommand,
    client: &CliClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    match command {
        SkillsCommand::Sync(args) => run_sync(args, client, stdout).await,
        SkillsCommand::List(args) => run_list(args, client, stdout).await,
        SkillsCommand::Show(args) => run_show(args, client, stdout).await,
        SkillsCommand::Delete(args) => run_delete(args, client, stdout).await,
    }
}

async fn run_sync(
    args: SyncArgs,
    client: &CliClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    if args.dry_run {
        return execute_dry_run_sync(&args, stdout);
    }
    let prepared = prepare_sync(&args)?;
    let existing_list = client
        .list_skills(&ListSkillsParams {
            include_disabled: true,
            ..Default::default()
        })
        .await?;
    let existing_by_name: HashMap<&str, &ReviewSkillSummary> = existing_list
        .iter()
        .map(|sk| (sk.name.as_str(), sk))
        .collect();

    let mut summary = SkillsSyncSummary {
        created: 0,
        updated: 0,
        unchanged: 0,
        deleted: 0,
        dry_run: false,
        skills: Vec::with_capacity(prepared.packages.len()),
    };
    let mut local_names = HashSet::with_capacity(prepared.packages.len());

    for pkg in prepared.packages {
        local_names.insert(pkg.name.clone());
        summary.skills.push(pkg.name.clone());

        let existing = existing_by_name.get(pkg.name.as_str()).copied();
        let effective_overlay = match prepared.meta.overlay_md.as_deref() {
            Some(overlay) => overlay,
            None => existing.map_or("", |sk| sk.overlay_md.as_str()),
        };
        let meta_changed = existing.is_some_and(|sk| metadata_changed(&prepared.meta, sk));
        let digests: Vec<ReviewSkillFileDigest> = pkg
            .files
            .iter()
            .map(|f| ReviewSkillFileDigest {
                rel_path: f.rel_path.clone(),
                executable: f.executable,
                sha256: f.sha256.clone(),
            })
            .collect();
        let local_hash = compute_skill_content_hash(effective_overlay, &digests);

        if let Some(sk) = existing
            && local_hash == sk.content_hash
            && !meta_changed
        {
            summary.unchanged += 1;
            continue;
        }
        if existing.is_some() {
            summary.updated += 1;
        } else {
            summary.created += 1;
        }

        let mut req = prepared.meta.clone();
        req.files = pkg.files;
        client
            .upsert_skill(&pkg.name, &req)
            .await
            .with_context(|| format!("sync skill {:?}", pkg.name))?;
    }

    if prepared.prune {
        for remote in &existing_list {
            if local_names.contains(&remote.name) {
                continue;
            }
            summary.deleted += 1;
            client
                .delete_skill(&remote.name)
                .await
                .with_context(|| format!("prune skill {:?}", remote.name))?;
        }
    }

    write_sync_summary(stdout, &summary, args.json)
}

fn metadata_changed(meta: &UpsertReviewSkillRequest, existing: &ReviewSkillSummary) -> bool {
    let project_changed = meta
        .project
        .as_deref()
        .is_some_and(|want| want != existing.project);
    let langs_changed = meta
        .languages
        .as_ref()
        .is_some_and(|want| want != &existing.languages);
    let paths_changed = meta
        .path_patterns
        .as_ref()
        .is_some_and(|want| want != &existing.path_patterns);
    let lenses_changed = meta
        .lenses
        .as_ref()
        .is_some_and(|want| want != &existing.lenses);
    let enabled_changed = meta.enabled.is_some_and(|want| want != existing.enabled);
    project_changed || langs_changed || paths_changed || lenses_changed || enabled_changed
}

fn write_sync_summary(
    stdout: &mut (dyn Write + Send),
    summary: &SkillsSyncSummary,
    json_out: bool,
) -> Result<()> {
    if json_out {
        writeln!(stdout, "{}", serde_json::to_string(summary)?)?;
        return Ok(());
    }
    let prefix = if summary.dry_run { "[dry-run] " } else { "" };
    writeln!(
        stdout,
        "{prefix}skills sync complete: created={} updated={} unchanged={} deleted={}",
        summary.created, summary.updated, summary.unchanged, summary.deleted
    )?;
    Ok(())
}

fn prepare_sync(args: &SyncArgs) -> Result<PreparedSync> {
    let (requested, explicit_selection) =
        parse_requested_skill_names(&args.names, args.only.as_deref())?;

    let project_set = args.project.is_some();
    let langs_set = args.languages.is_some();
    let paths_set = !args.path_pattern.is_empty();
    let lenses_set = !args.lens.is_empty();
    let overlay_set = args.overlay.is_some();
    let enabled_set = args.enabled.is_some();

    if args.prune
        && (explicit_selection
            || project_set
            || langs_set
            || paths_set
            || lenses_set
            || overlay_set
            || enabled_set)
    {
        bail!(
            "--prune requires an unscoped full root sync and cannot be combined with skill names, --only, --project, --languages, --path-pattern, --lens, --overlay, or --enabled"
        );
    }

    let src_dir = match args
        .from
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(dir) => PathBuf::from(dir),
        None => default_skills_source_dir()?,
    };

    let discovery = discover_local_skill_packages(&src_dir, &requested)?;
    if args.prune && (discovery.single_skill_mode || discovery.packages.is_empty()) {
        bail!("--prune requires a skills root directory containing at least 1 local skill");
    }

    let mut meta = UpsertReviewSkillRequest::default();
    if let Some(raw_project) = &args.project {
        meta.project = Some(normalize_project(raw_project)?);
    }
    if let Some(raw_langs) = &args.languages {
        meta.languages = Some(parse_languages(raw_langs)?);
    }
    if paths_set {
        let parsed = parse_skill_scope_flag(&args.path_pattern, "--path-pattern")?;
        meta.path_patterns = Some(normalize_path_patterns(&parsed)?);
    }
    if lenses_set {
        let parsed = parse_skill_scope_flag(&args.lens, "--lens")?;
        meta.lenses = Some(normalize_lenses(&parsed)?);
    }
    if let Some(raw_overlay_path) = &args.overlay {
        if discovery.packages.len() != 1 {
            bail!(
                "--overlay requires exactly 1 selected skill (matched {})",
                discovery.packages.len()
            );
        }
        let trimmed_path = raw_overlay_path.trim();
        let overlay_md = if trimmed_path.is_empty() {
            String::new()
        } else {
            let content = fs::read_to_string(trimmed_path)
                .with_context(|| format!("read --overlay {trimmed_path}"))?;
            let trimmed = content.trim().to_string();
            if trimmed.len() > MAX_SKILL_OVERLAY_BYTES {
                bail!("overlay exceeds {MAX_SKILL_OVERLAY_BYTES} bytes");
            }
            trimmed
        };
        meta.overlay_md = Some(overlay_md);
    }
    if let Some(flag) = args.enabled {
        meta.enabled = Some(flag);
    }

    Ok(PreparedSync {
        packages: discovery.packages,
        meta,
        prune: args.prune,
    })
}

async fn run_list(
    args: ListArgs,
    client: &CliClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let mut language_agnostic_only = false;
    let mut languages = Vec::new();
    if let Some(raw) = &args.languages {
        if raw.trim().eq_ignore_ascii_case("none") {
            language_agnostic_only = true;
        } else {
            languages = parse_languages(raw)?;
        }
    }

    let skills = client
        .list_skills(&ListSkillsParams {
            project: args.project.map(|v| v.trim().to_string()),
            include_general: args.include_general,
            languages,
            lens: args.lens.map(|v| v.trim().to_string()),
            include_agnostic: args.include_agnostic,
            language_agnostic_only,
            include_disabled: args.include_disabled,
        })
        .await?;

    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&skills)?)?;
        return Ok(());
    }
    if skills.is_empty() {
        writeln!(stdout, "no review skills found")?;
        return Ok(());
    }
    for sk in &skills {
        let scope = if sk.project.is_empty() {
            "general"
        } else {
            sk.project.as_str()
        };
        let lang_label = if sk.languages.is_empty() {
            "any".to_string()
        } else {
            sk.languages.join(",")
        };
        let state = if sk.enabled { "enabled" } else { "disabled" };
        let mut extra = String::new();
        if !sk.path_patterns.is_empty() {
            extra.push_str("\tpaths=");
            extra.push_str(&sk.path_patterns.join(","));
        }
        if !sk.lenses.is_empty() {
            extra.push_str("\tlenses=");
            extra.push_str(&sk.lenses.join(","));
        }
        let short_hash = &sk.content_hash[..sk.content_hash.len().min(12)];
        writeln!(
            stdout,
            "{}\t{}\tproject={}\tlangs={}{}\tfiles={}\thash={}",
            sk.name, state, scope, lang_label, extra, sk.file_count, short_hash
        )?;
    }
    Ok(())
}

async fn run_show(
    args: ShowArgs,
    client: &CliClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let detail = client.get_skill(&args.name).await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&detail)?)?;
        return Ok(());
    }
    let sk = &detail.skill;
    let project = if sk.project.is_empty() {
        "general"
    } else {
        sk.project.as_str()
    };
    let langs = if sk.languages.is_empty() {
        "any".to_string()
    } else {
        sk.languages.join(",")
    };
    let paths = if sk.path_patterns.is_empty() {
        "any".to_string()
    } else {
        sk.path_patterns.join(",")
    };
    let lenses = if sk.lenses.is_empty() {
        "any".to_string()
    } else {
        sk.lenses.join(",")
    };
    writeln!(
        stdout,
        "name: {}\ndescription: {}\nproject: {}\nlanguages: {}\npath_patterns: {}\nlenses: {}\nenabled: {}\ncontent_hash: {}\nfiles: {} ({} bytes)",
        sk.name,
        sk.description,
        project,
        langs,
        paths,
        lenses,
        sk.enabled,
        sk.content_hash,
        sk.file_count,
        sk.total_bytes
    )?;
    if !sk.overlay_md.is_empty() {
        writeln!(stdout, "\n--- overlay_md ---\n{}", sk.overlay_md)?;
    }
    writeln!(stdout, "\n--- files ---")?;
    for file in &detail.files {
        let exec_tag = if file.executable { " (exec)" } else { "" };
        let short_sha = &file.sha256[..file.sha256.len().min(12)];
        writeln!(
            stdout,
            "  {}{exec_tag} ({} bytes, sha256={short_sha})",
            file.rel_path,
            file.content.len()
        )?;
    }
    Ok(())
}

async fn run_delete(
    args: DeleteArgs,
    client: &CliClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    client.delete_skill(&args.name).await?;
    writeln!(stdout, "deleted review skill {:?}", args.name)?;
    Ok(())
}

fn default_skills_source_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow::anyhow!("could not resolve home directory; pass --from"))?;
    Ok(PathBuf::from(home).join(".agents").join("skills"))
}

fn parse_requested_skill_names(args: &[String], only: Option<&str>) -> Result<(Vec<String>, bool)> {
    let mut set = BTreeSet::new();
    for arg in args {
        let trimmed = arg.trim();
        if !trimmed.is_empty() {
            let norm = validate_skill_name(trimmed).map_err(|err| anyhow::anyhow!(err.message))?;
            set.insert(norm);
        }
    }
    if let Some(raw_only) = only {
        for item in raw_only.split(',') {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                let norm =
                    validate_skill_name(trimmed).map_err(|err| anyhow::anyhow!(err.message))?;
                set.insert(norm);
            }
        }
    }
    let explicit = !args.is_empty() || only.is_some();
    if explicit && set.is_empty() {
        bail!(
            "skill selection cannot be empty; omit --only and positional arguments to sync all skills"
        );
    }
    Ok((set.into_iter().collect(), explicit))
}

fn parse_skill_scope_flag(raw: &[String], flag_name: &str) -> Result<Vec<String>> {
    if raw.len() == 1 && raw[0].trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in raw {
        let parts: Vec<String> = entry
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect();
        if parts.is_empty() {
            bail!("{flag_name} cannot mix empty values with scope entries");
        }
        out.extend(parts);
    }
    Ok(out)
}

fn discover_local_skill_packages(raw_from: &Path, requested: &[String]) -> Result<SkillDiscovery> {
    let meta = fs::metadata(raw_from)
        .with_context(|| format!("skills path {:?} is not a readable directory", raw_from))?;
    if !meta.is_dir() {
        bail!("skills path {:?} is not a readable directory", raw_from);
    }
    let abs_from = fs::canonicalize(raw_from)
        .with_context(|| format!("resolve skills path {:?}", raw_from))?;

    let single_skill_file = abs_from.join(SKILL_MAIN_FILE);
    match fs::metadata(&single_skill_file) {
        Ok(skill_meta) => {
            if skill_meta.is_dir() {
                bail!(
                    "{SKILL_MAIN_FILE} at {:?} is a directory, want regular file",
                    single_skill_file
                );
            }
            let logical_from = std::path::absolute(raw_from)
                .with_context(|| format!("resolve skills path {:?}", raw_from))?;
            let base = logical_from
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| anyhow::anyhow!("invalid single skill directory {:?}", raw_from))?;
            let name = validate_skill_name(base).map_err(|err| anyhow::anyhow!(err.message))?;
            if !requested.is_empty() && (requested.len() != 1 || requested[0] != name) {
                bail!(
                    "single skill directory {name:?} does not match requested skills {requested:?}"
                );
            }
            let pkg = load_local_skill_package(&name, &abs_from)?;
            return Ok(SkillDiscovery {
                packages: vec![pkg],
                single_skill_mode: true,
            });
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| format!("stat {:?}", single_skill_file)),
    }

    let mut found_dirs: BTreeMap<String, PathBuf> = BTreeMap::new();
    for entry_res in fs::read_dir(&abs_from)? {
        let entry = entry_res?;
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        if dir_name.starts_with('.') || dir_name.eq_ignore_ascii_case("krakozhia") {
            continue;
        }
        let entry_path = entry.path();
        let lmeta =
            fs::symlink_metadata(&entry_path).with_context(|| format!("lstat {:?}", entry_path))?;
        let resolved = if lmeta.file_type().is_symlink() {
            fs::canonicalize(&entry_path)
                .with_context(|| format!("resolve skill symlink {:?}", entry_path))?
        } else {
            entry_path
        };
        let rmeta = fs::metadata(&resolved)
            .with_context(|| format!("stat skill directory {:?}", resolved))?;
        if !rmeta.is_dir() {
            continue;
        }
        let skill_file = resolved.join(SKILL_MAIN_FILE);
        match fs::metadata(&skill_file) {
            Ok(skill_meta) => {
                if skill_meta.is_dir() {
                    bail!(
                        "{SKILL_MAIN_FILE} at {:?} is a directory, want regular file",
                        skill_file
                    );
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("stat {:?}", skill_file)),
        }
        let norm = validate_skill_name(&dir_name).map_err(|err| {
            anyhow::anyhow!("invalid skill directory {dir_name:?}: {}", err.message)
        })?;
        if let Some(prev) = found_dirs.insert(norm.clone(), resolved.clone()) {
            bail!(
                "duplicate skill name {norm:?}: {:?} collides with {:?}",
                resolved,
                prev
            );
        }
    }

    let names: Vec<String> = if requested.is_empty() {
        found_dirs.keys().cloned().collect()
    } else {
        requested.to_vec()
    };
    let mut packages = Vec::with_capacity(names.len());
    for name in names {
        let Some(dir) = found_dirs.get(&name) else {
            bail!(
                "skill {name:?} with {SKILL_MAIN_FILE} not found under {:?}",
                abs_from
            );
        };
        packages.push(load_local_skill_package(&name, dir)?);
    }

    Ok(SkillDiscovery {
        packages,
        single_skill_mode: false,
    })
}

fn load_local_skill_package(name: &str, skill_dir: &Path) -> Result<LocalSkillPackage> {
    let mut state = SkillWalkState {
        files: Vec::new(),
        total_bytes: 0,
        skill_md: None,
    };
    walk_skill_dir(name, skill_dir, skill_dir, &mut state)?;
    let Some(skill_md) = state.skill_md else {
        bail!("skill {name:?} missing {SKILL_MAIN_FILE}");
    };
    validate_skill_frontmatter(name, &skill_md)?;
    state.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(LocalSkillPackage {
        name: name.to_string(),
        files: state.files,
    })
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
        if meta.len() > MAX_SKILL_FILE_BYTES {
            bail!("skill {name:?} file {rel_slash:?} exceeds {MAX_SKILL_FILE_BYTES} bytes");
        }
        state.total_bytes = state.total_bytes.saturating_add(meta.len());
        if state.total_bytes > MAX_SKILL_TOTAL_BYTES {
            bail!("skill {name:?} exceeds total size limit of {MAX_SKILL_TOTAL_BYTES} bytes");
        }
        if state.files.len() >= MAX_SKILL_FILES {
            bail!("skill {name:?} exceeds maximum of {MAX_SKILL_FILES} files");
        }

        let content = fs::read(&path).with_context(|| format!("read {:?}", path))?;
        if rel_slash == SKILL_MAIN_FILE {
            state.skill_md = Some(content.clone());
        }
        let sha256 = hex::encode(Sha256::digest(&content));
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

fn parse_skill_frontmatter(raw: &[u8]) -> Result<SkillFrontmatter> {
    let text = std::str::from_utf8(raw).context("SKILL.md must be valid UTF-8")?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized = stripped.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        bail!("SKILL.md must start with YAML frontmatter delimiter ---");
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
        bail!("SKILL.md frontmatter is missing closing --- delimiter");
    }

    let mut name = String::new();
    let mut description = String::new();
    let mut idx = 0usize;
    while idx < header_lines.len() {
        let line = header_lines[idx];
        let trimmed = line.trim();
        idx += 1;
        if trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            bail!("invalid SKILL.md YAML frontmatter line");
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

fn unquote_yaml_scalar(raw: &str) -> Result<String> {
    if let Some(rest) = raw.strip_prefix('\'') {
        let Some(inner) = rest.strip_suffix('\'') else {
            bail!("unterminated single-quoted YAML value in SKILL.md");
        };
        return Ok(inner.replace("''", "'"));
    }
    if let Some(rest) = raw.strip_prefix('"') {
        let Some(inner) = rest.strip_suffix('"') else {
            bail!("unterminated double-quoted YAML value in SKILL.md");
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
                    None => bail!("dangling escape in SKILL.md YAML frontmatter"),
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }
    Ok(raw.to_string())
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

fn parse_languages(raw: &str) -> Result<Vec<String>> {
    let mut set = BTreeSet::new();
    for item in raw.split(',') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        set.insert(normalize_language(trimmed)?);
    }
    Ok(set.into_iter().collect())
}

fn normalize_language(raw: &str) -> Result<String> {
    let lowered = raw.trim().to_ascii_lowercase();
    if lowered.is_empty() {
        bail!("language cannot be empty");
    }
    let canonical = match lowered.as_str() {
        "golang" => "go",
        "rs" => "rust",
        "c++" | "cxx" | "cc" => "cpp",
        "c#" | "cs" => "csharp",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "tf" | "hcl" => "terraform",
        "sh" | "bash" | "zsh" | "fish" => "shell",
        "dockerfile" => "docker",
        "k8s" => "kubernetes",
        "yml" => "yaml",
        "rb" => "ruby",
        "kt" => "kotlin",
        "md" => "markdown",
        other => other,
    };
    if canonical == "none" || canonical == "all" {
        bail!("reserved language keyword {raw:?}");
    }
    if canonical.len() > MAX_LANGUAGE_LEN {
        bail!("language {raw:?} exceeds {MAX_LANGUAGE_LEN} characters");
    }
    for (idx, byte) in canonical.bytes().enumerate() {
        let is_alnum = byte.is_ascii_lowercase() || byte.is_ascii_digit();
        if idx == 0 && !is_alnum {
            bail!("invalid language {raw:?}");
        }
        if !is_alnum && byte != b'-' && byte != b'_' {
            bail!("invalid language {raw:?}");
        }
    }
    Ok(canonical.to_string())
}

fn normalize_path_patterns(raw: &[String]) -> Result<Vec<String>> {
    let mut set = BTreeSet::new();
    for entry in raw {
        let clean = entry.replace('\\', "/");
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            bail!("empty skill path pattern");
        }
        if trimmed.starts_with('/') {
            bail!("skill path pattern {entry:?} must be relative");
        }
        for seg in trimmed.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                bail!("invalid segment {seg:?} in skill path pattern {entry:?}");
            }
            if seg != "**" && !has_balanced_char_class(seg) {
                bail!("invalid skill path pattern {entry:?}");
            }
        }
        set.insert(trimmed.to_string());
    }
    Ok(set.into_iter().collect())
}

fn has_balanced_char_class(seg: &str) -> bool {
    let mut chars = seg.chars();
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
