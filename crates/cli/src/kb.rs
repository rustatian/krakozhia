//! Knowledge base subcommands (`projects`, `docs`, `search`, `bench`).

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use krakozhia_client::KrakozhiaClient;
use krakozhia_protocol::kb::{
    KbBenchmark, KbDocumentDetail, KbDocumentKind, KbSearchRequest, ListKbDocsRequest,
    QueryKbBenchmarksRequest, RecordKbBenchmarkRequest, SaveKbDocRequest, UpsertKbProjectRequest,
    normalize_kb_tags, validate_json_object,
};
use serde_json::{Map, Value};

/// Knowledge base command group.
#[derive(Debug, Subcommand)]
pub enum KbCommand {
    /// Manage knowledge base projects.
    Projects {
        #[command(subcommand)]
        command: ProjectsCommand,
    },
    /// Save, get, list, and delete knowledge base documents.
    Docs {
        #[command(subcommand)]
        command: DocsCommand,
    },
    /// Search knowledge base documents using hybrid or lexical ranking.
    Search(SearchArgs),
    /// Record, list, and compare benchmark runs.
    Bench {
        #[command(subcommand)]
        command: BenchCommand,
    },
}

/// Project subcommands under `krakozhia kb projects`.
#[derive(Debug, Subcommand)]
pub enum ProjectsCommand {
    /// List knowledge base projects.
    List(ListProjectsArgs),
    /// Create or update a knowledge base project.
    Upsert(UpsertProjectArgs),
    /// Delete a knowledge base project by slug.
    Delete(DeleteProjectArgs),
}

/// Arguments for `krakozhia kb projects list`.
#[derive(Debug, Args)]
pub struct ListProjectsArgs {
    /// Optional parent project slug filter.
    #[arg(long)]
    pub parent: Option<String>,
    /// Print projects as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia kb projects upsert`.
#[derive(Debug, Args)]
pub struct UpsertProjectArgs {
    /// Canonical project slug.
    pub slug: String,
    /// Human-readable project name.
    #[arg(long)]
    pub name: String,
    /// Optional parent project slug.
    #[arg(long)]
    pub parent: Option<String>,
    /// Optional project description.
    #[arg(long)]
    pub description: Option<String>,
    /// Optional repository full name in `owner/repo` format.
    #[arg(long)]
    pub repo: Option<String>,
    /// Optional JSON object metadata.
    #[arg(long)]
    pub metadata: Option<String>,
    /// Print the saved project as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia kb projects delete`.
#[derive(Debug, Args)]
pub struct DeleteProjectArgs {
    /// Canonical project slug to delete.
    pub slug: String,
}

/// Document subcommands under `krakozhia kb docs`.
#[derive(Debug, Subcommand)]
pub enum DocsCommand {
    /// Create or update a knowledge base document.
    Save(SaveDocArgs),
    /// Fetch a full knowledge base document by ID or project and source reference.
    Get(GetDocArgs),
    /// List knowledge base document summaries.
    List(ListDocsArgs),
    /// Delete a knowledge base document by ID.
    Delete(DeleteDocArgs),
}

/// Arguments for `krakozhia kb docs save`.
#[derive(Debug, Args)]
pub struct SaveDocArgs {
    /// Owning project slug.
    #[arg(long)]
    pub project: String,
    /// Document title.
    #[arg(long)]
    pub title: String,
    /// Document kind (`doc` or `note`).
    #[arg(long, value_name = "doc|note")]
    pub kind: Option<String>,
    /// Logical source reference for idempotent updates.
    #[arg(long = "source-ref")]
    pub source_ref: Option<String>,
    /// Repeatable tag to attach to the document.
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Path to a local Markdown file containing the document body.
    #[arg(long)]
    pub file: Option<String>,
    /// Inline Markdown document body.
    #[arg(long)]
    pub body: Option<String>,
    /// Print save result as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia kb docs get`.
#[derive(Debug, Args)]
pub struct GetDocArgs {
    /// Document UUID.
    pub id: Option<String>,
    /// Project slug used with `--source-ref`.
    #[arg(long)]
    pub project: Option<String>,
    /// Source reference used with `--project`.
    #[arg(long = "source-ref")]
    pub source_ref: Option<String>,
    /// Print the document as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia kb docs list`.
#[derive(Debug, Args)]
pub struct ListDocsArgs {
    /// Optional project slug scope.
    #[arg(long)]
    pub project: Option<String>,
    /// Include documents from ancestor projects.
    #[arg(long = "include-parents")]
    pub include_parents: bool,
    /// Include documents from descendant projects.
    #[arg(long = "include-children")]
    pub include_children: bool,
    /// Optional exact source reference filter.
    #[arg(long = "source-ref")]
    pub source_ref: Option<String>,
    /// Optional document kind filter (`doc` or `note`).
    #[arg(long, value_name = "doc|note")]
    pub kind: Option<String>,
    /// Repeatable tag filter.
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Optional maximum number of documents to return.
    #[arg(long)]
    pub limit: Option<i64>,
    /// Print document summaries as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia kb docs delete`.
#[derive(Debug, Args)]
pub struct DeleteDocArgs {
    /// Document UUID to delete.
    pub id: String,
}

/// Arguments for `krakozhia kb search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Search query text.
    pub query: String,
    /// Optional project slug scope.
    #[arg(long)]
    pub project: Option<String>,
    /// Include documents from ancestor projects.
    #[arg(long = "include-parents")]
    pub include_parents: bool,
    /// Include documents from descendant projects.
    #[arg(long = "include-children")]
    pub include_children: bool,
    /// Optional document kind filter (`doc` or `note`).
    #[arg(long, value_name = "doc|note")]
    pub kind: Option<String>,
    /// Repeatable tag filter.
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Optional maximum number of search hits to return.
    #[arg(long)]
    pub limit: Option<i64>,
    /// Print search response as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Benchmark subcommands under `krakozhia kb bench`.
#[derive(Debug, Subcommand)]
pub enum BenchCommand {
    /// Record one benchmark run.
    Record(RecordBenchArgs),
    /// List stored benchmark runs.
    List(ListBenchArgs),
    /// Compare stored benchmark runs against a baseline run or commit.
    Compare(CompareBenchArgs),
}

/// Arguments for `krakozhia kb bench record`.
#[derive(Debug, Args)]
pub struct RecordBenchArgs {
    /// Owning project slug.
    #[arg(long)]
    pub project: String,
    /// Benchmark suite name.
    #[arg(long)]
    pub suite: String,
    /// Benchmark case name.
    #[arg(long)]
    pub name: String,
    /// Non-empty JSON object of measured metrics.
    #[arg(long)]
    pub metrics: String,
    /// Optional Git commit SHA.
    #[arg(long)]
    pub commit: Option<String>,
    /// Optional Git branch name.
    #[arg(long)]
    pub branch: Option<String>,
    /// Optional environment label.
    #[arg(long)]
    pub env: Option<String>,
    /// Optional JSON object of benchmark parameters.
    #[arg(long)]
    pub params: Option<String>,
    /// Optional Markdown notes.
    #[arg(long)]
    pub notes: Option<String>,
    /// Print recorded benchmark as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia kb bench list`.
#[derive(Debug, Args)]
pub struct ListBenchArgs {
    /// Owning project slug.
    #[arg(long)]
    pub project: String,
    /// Optional benchmark suite filter.
    #[arg(long)]
    pub suite: Option<String>,
    /// Optional benchmark name filter.
    #[arg(long)]
    pub name: Option<String>,
    /// Optional exact commit SHA filter.
    #[arg(long)]
    pub commit: Option<String>,
    /// Optional environment label filter.
    #[arg(long)]
    pub env: Option<String>,
    /// Optional maximum number of benchmark records to return.
    #[arg(long)]
    pub limit: Option<i64>,
    /// Print benchmark query response as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia kb bench compare`.
#[derive(Debug, Args)]
pub struct CompareBenchArgs {
    /// Owning project slug.
    #[arg(long)]
    pub project: String,
    /// Optional benchmark suite filter.
    #[arg(long)]
    pub suite: Option<String>,
    /// Optional benchmark name filter.
    #[arg(long)]
    pub name: Option<String>,
    /// Optional exact commit SHA filter.
    #[arg(long)]
    pub commit: Option<String>,
    /// Optional environment label filter.
    #[arg(long)]
    pub env: Option<String>,
    /// Baseline benchmark ID.
    #[arg(long = "baseline-id")]
    pub baseline_id: Option<String>,
    /// Baseline Git commit SHA.
    #[arg(long = "baseline-commit")]
    pub baseline_commit: Option<String>,
    /// Optional maximum number of benchmark records to return.
    #[arg(long)]
    pub limit: Option<i64>,
    /// Print benchmark comparison response as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Dispatches a `kb` subcommand against `client`.
pub async fn execute(
    command: KbCommand,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    match command {
        KbCommand::Projects { command } => execute_projects(command, client, stdout).await,
        KbCommand::Docs { command } => execute_docs(command, client, stdout).await,
        KbCommand::Search(args) => run_search(args, client, stdout).await,
        KbCommand::Bench { command } => execute_bench(command, client, stdout).await,
    }
}

async fn execute_projects(
    command: ProjectsCommand,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    match command {
        ProjectsCommand::List(args) => run_projects_list(args, client, stdout).await,
        ProjectsCommand::Upsert(args) => run_projects_upsert(args, client, stdout).await,
        ProjectsCommand::Delete(args) => run_projects_delete(args, client, stdout).await,
    }
}

async fn execute_docs(
    command: DocsCommand,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    match command {
        DocsCommand::Save(args) => run_docs_save(args, client, stdout).await,
        DocsCommand::Get(args) => run_docs_get(args, client, stdout).await,
        DocsCommand::List(args) => run_docs_list(args, client, stdout).await,
        DocsCommand::Delete(args) => run_docs_delete(args, client, stdout).await,
    }
}

async fn execute_bench(
    command: BenchCommand,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    match command {
        BenchCommand::Record(args) => run_bench_record(args, client, stdout).await,
        BenchCommand::List(args) => run_bench_list(args, client, stdout).await,
        BenchCommand::Compare(args) => run_bench_compare(args, client, stdout).await,
    }
}

async fn run_projects_list(
    args: ListProjectsArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let projects = client.list_kb_projects(args.parent.as_deref()).await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&projects)?)?;
        return Ok(());
    }
    if projects.is_empty() {
        writeln!(stdout, "no kb projects found")?;
        return Ok(());
    }
    for project in projects {
        let parent = non_empty_or_dash(project.parent_slug.as_deref());
        let repo = non_empty_or_dash(Some(&project.repo_full_name));
        writeln!(
            stdout,
            "{}\t{}\tparent={parent}\trepo={repo}",
            project.slug, project.name
        )?;
    }
    Ok(())
}

async fn run_projects_upsert(
    args: UpsertProjectArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let metadata_json = parse_json_object_flag(args.metadata.as_deref(), "metadata_json", false)?;
    let req = UpsertKbProjectRequest {
        slug: args.slug,
        name: args.name,
        parent_slug: args.parent,
        description: args.description.unwrap_or_default(),
        repo_full_name: args.repo.unwrap_or_default(),
        metadata_json,
    };
    let saved = client.upsert_kb_project(&req).await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&saved)?)?;
        return Ok(());
    }
    writeln!(stdout, "saved kb project {} ({})", saved.slug, saved.name)?;
    Ok(())
}

async fn run_projects_delete(
    args: DeleteProjectArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    client.delete_kb_project(&args.slug).await?;
    writeln!(stdout, "deleted kb project {}", args.slug)?;
    Ok(())
}

async fn run_docs_save(
    args: SaveDocArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let body_md = read_doc_body(args.file.as_deref(), args.body.as_deref())?;
    let kind = parse_optional_kind(args.kind.as_deref())?.unwrap_or_default();
    let tags = normalize_kb_tags(&args.tags).map_err(|err| anyhow!(err.message))?;
    let req = SaveKbDocRequest {
        project_slug: args.project,
        kind,
        title: args.title,
        body_md,
        source_ref: args.source_ref.unwrap_or_default(),
        tags,
    };
    let saved = client.save_kb_doc(&req).await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&saved)?)?;
        return Ok(());
    }
    let doc = &saved.document;
    let source_ref = non_empty_or_dash(Some(&doc.source_ref));
    writeln!(
        stdout,
        "saved kb doc {}\tproject={}\tkind={}\tsource_ref={source_ref}\tchunks={}\tembedded={}\ttitle={}",
        doc.id, doc.project_slug, doc.kind, saved.chunk_count, saved.embedded_chunks, doc.title
    )?;
    if let Some(warning) = &saved.warning {
        writeln!(stdout, "warning: {warning}")?;
    }
    Ok(())
}

async fn run_docs_get(
    args: GetDocArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let doc = match (args.id, args.project, args.source_ref) {
        (Some(id), None, None) => {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                bail!("document id must not be empty");
            }
            client.get_kb_doc(trimmed).await?
        }
        (None, Some(project), Some(source_ref)) => {
            let project_trimmed = project.trim();
            let ref_trimmed = source_ref.trim();
            if project_trimmed.is_empty() || ref_trimmed.is_empty() {
                bail!("both --project and --source-ref must be non-empty");
            }
            let docs = client
                .list_kb_docs(&ListKbDocsRequest {
                    project_slug: Some(project_trimmed.to_string()),
                    source_ref: Some(ref_trimmed.to_string()),
                    limit: Some(1),
                    ..Default::default()
                })
                .await?;
            let Some(first) = docs.first() else {
                bail!("document not found");
            };
            client.get_kb_doc(&first.id).await?
        }
        (Some(_), _, _) => {
            bail!("pass either <id> or --project with --source-ref, not both");
        }
        (None, _, _) => {
            bail!("pass either <id> or both --project and --source-ref");
        }
    };
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&doc)?)?;
        return Ok(());
    }
    write_doc_detail(stdout, &doc)
}

fn write_doc_detail(stdout: &mut (dyn Write + Send), doc: &KbDocumentDetail) -> Result<()> {
    let source_ref = non_empty_or_dash(Some(&doc.source_ref));
    let tags = if doc.tags.is_empty() {
        "-".to_string()
    } else {
        doc.tags.join(",")
    };
    let model = non_empty_or_dash(Some(&doc.embedding_model));
    writeln!(
        stdout,
        "id: {}\nproject: {}\nkind: {}\ntitle: {}\nsource_ref: {source_ref}\ntags: {tags}\nembedding_model: {model}\ncontent_sha256: {}\nupdated_at: {}\n\n{}",
        doc.id,
        doc.project_slug,
        doc.kind,
        doc.title,
        doc.content_sha256,
        doc.updated_at.to_rfc3339(),
        doc.body_md
    )?;
    Ok(())
}

async fn run_docs_list(
    args: ListDocsArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let kind = parse_optional_kind(args.kind.as_deref())?;
    let tags = normalize_kb_tags(&args.tags).map_err(|err| anyhow!(err.message))?;
    let docs = client
        .list_kb_docs(&ListKbDocsRequest {
            project_slug: args.project,
            include_parents: args.include_parents,
            include_children: args.include_children,
            source_ref: args.source_ref,
            kind,
            tags,
            limit: args.limit,
        })
        .await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&docs)?)?;
        return Ok(());
    }
    if docs.is_empty() {
        writeln!(stdout, "no kb documents found")?;
        return Ok(());
    }
    for doc in docs {
        let source_ref = non_empty_or_dash(Some(&doc.source_ref));
        let tags = if doc.tags.is_empty() {
            "-".to_string()
        } else {
            doc.tags.join(",")
        };
        writeln!(
            stdout,
            "{}\t{}\t{}\t{source_ref}\ttags={tags}\t{}",
            doc.id, doc.project_slug, doc.kind, doc.title
        )?;
    }
    Ok(())
}

async fn run_docs_delete(
    args: DeleteDocArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    client.delete_kb_doc(&args.id).await?;
    writeln!(stdout, "deleted kb doc {}", args.id)?;
    Ok(())
}

async fn run_search(
    args: SearchArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let query = args.query.trim();
    if query.is_empty() {
        bail!("search query must not be empty");
    }
    let kind = parse_optional_kind(args.kind.as_deref())?;
    let tags = normalize_kb_tags(&args.tags).map_err(|err| anyhow!(err.message))?;
    let resp = client
        .search_kb(&KbSearchRequest {
            query: query.to_string(),
            project_slug: args.project,
            include_parents: args.include_parents,
            include_children: args.include_children,
            kind,
            tags,
            limit: args.limit,
        })
        .await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
        return Ok(());
    }
    if let Some(warning) = &resp.warning {
        writeln!(stdout, "warning: {warning}")?;
    }
    if resp.hits.is_empty() {
        writeln!(stdout, "no kb matches found")?;
        return Ok(());
    }
    for hit in resp.hits {
        let source_ref = non_empty_or_dash(Some(&hit.source_ref));
        writeln!(
            stdout,
            "[{:.4}] {}/{} {} (doc={}, source_ref={source_ref})",
            hit.score, hit.project_slug, hit.kind, hit.title, hit.doc_id
        )?;
        if !hit.heading.is_empty() {
            writeln!(stdout, "  heading: {}", hit.heading)?;
        }
        if !hit.excerpt.is_empty() {
            writeln!(stdout, "  {}", hit.excerpt)?;
        }
    }
    Ok(())
}

async fn run_bench_record(
    args: RecordBenchArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let metrics_json = parse_json_object_flag(Some(&args.metrics), "metrics_json", true)?;
    let params_json = parse_json_object_flag(args.params.as_deref(), "params_json", false)?;
    let req = RecordKbBenchmarkRequest {
        project_slug: args.project,
        suite: args.suite,
        name: args.name,
        metrics_json,
        commit_sha: args.commit.unwrap_or_default(),
        branch: args.branch.unwrap_or_default(),
        env_label: args.env.unwrap_or_default(),
        params_json,
        notes_md: args.notes.unwrap_or_default(),
    };
    let saved = client.record_kb_benchmark(&req).await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&saved)?)?;
        return Ok(());
    }
    let commit = non_empty_or_dash(Some(&saved.commit_sha));
    writeln!(
        stdout,
        "recorded kb benchmark {}\tproject={}\tsuite={}\tname={}\tcommit={commit}\tmetrics={}",
        saved.id,
        saved.project_slug,
        saved.suite,
        saved.name,
        serde_json::to_string(&saved.metrics_json)?
    )?;
    Ok(())
}

async fn run_bench_list(
    args: ListBenchArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let resp = client
        .list_kb_benchmarks(&QueryKbBenchmarksRequest {
            project_slug: args.project,
            suite: args.suite,
            name: args.name,
            commit_sha: args.commit,
            env_label: args.env,
            baseline_id: None,
            baseline_commit_sha: None,
            limit: args.limit,
        })
        .await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
        return Ok(());
    }
    if resp.benchmarks.is_empty() {
        writeln!(stdout, "no kb benchmarks found")?;
        return Ok(());
    }
    for bench in &resp.benchmarks {
        write_benchmark_line(stdout, bench)?;
    }
    Ok(())
}

async fn run_bench_compare(
    args: CompareBenchArgs,
    client: &KrakozhiaClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let (baseline_id, baseline_commit_sha) = match (args.baseline_id, args.baseline_commit) {
        (Some(_), Some(_)) => {
            bail!("pass either --baseline-id or --baseline-commit, not both");
        }
        (Some(id), None) => {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                bail!("--baseline-id must not be empty");
            }
            (Some(trimmed.to_string()), None)
        }
        (None, Some(commit)) => {
            let trimmed = commit.trim();
            if trimmed.is_empty() {
                bail!("--baseline-commit must not be empty");
            }
            (None, Some(trimmed.to_string()))
        }
        (None, None) => {
            bail!("either --baseline-id or --baseline-commit is required");
        }
    };

    let resp = client
        .compare_kb_benchmarks(&QueryKbBenchmarksRequest {
            project_slug: args.project,
            suite: args.suite,
            name: args.name,
            commit_sha: args.commit,
            env_label: args.env,
            baseline_id,
            baseline_commit_sha,
            limit: args.limit,
        })
        .await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
        return Ok(());
    }
    if let Some(baseline) = &resp.baseline {
        let commit = non_empty_or_dash(Some(&baseline.commit_sha));
        writeln!(
            stdout,
            "baseline: {}\t{}\t{}\tcommit={commit}",
            baseline.id, baseline.suite, baseline.name
        )?;
    } else {
        writeln!(stdout, "baseline: not found")?;
    }
    if resp.benchmarks.is_empty() {
        writeln!(stdout, "no kb benchmarks found")?;
        return Ok(());
    }
    let comparisons_by_id: HashMap<&str, _> = resp
        .comparisons
        .iter()
        .map(|cmp| (cmp.benchmark_id.as_str(), cmp))
        .collect();
    for bench in &resp.benchmarks {
        write_benchmark_line(stdout, bench)?;
        if let Some(cmp) = comparisons_by_id.get(bench.id.as_str()) {
            for delta in &cmp.deltas {
                let pct = delta
                    .delta_pct
                    .map_or_else(|| "n/a".to_string(), |val| format!("{val:+.2}%"));
                writeln!(
                    stdout,
                    "  {}: {} -> {} (delta={:+.4}, {pct})",
                    delta.metric, delta.baseline, delta.current, delta.delta
                )?;
            }
        }
    }
    Ok(())
}

fn write_benchmark_line(stdout: &mut (dyn Write + Send), bench: &KbBenchmark) -> Result<()> {
    let commit = non_empty_or_dash(Some(&bench.commit_sha));
    let env_label = non_empty_or_dash(Some(&bench.env_label));
    writeln!(
        stdout,
        "{}\t{}\t{}\tcommit={commit}\tenv={env_label}\tmetrics={}",
        bench.id,
        bench.suite,
        bench.name,
        serde_json::to_string(&bench.metrics_json)?
    )?;
    Ok(())
}

fn read_doc_body(file: Option<&str>, body: Option<&str>) -> Result<String> {
    let content = match (file, body) {
        (Some(_), Some(_)) => bail!("pass either --file or --body, not both"),
        (None, None) => bail!("either --file or --body is required"),
        (Some(path), None) => fs::read_to_string(path).with_context(|| format!("read {path:?}"))?,
        (None, Some(text)) => text.to_string(),
    };
    if content.trim().is_empty() {
        bail!("document body must not be empty");
    }
    Ok(content)
}

fn parse_optional_kind(raw: Option<&str>) -> Result<Option<KbDocumentKind>> {
    match raw {
        Some(value) => KbDocumentKind::from_str(value)
            .map(Some)
            .map_err(|err| anyhow!(err.message)),
        None => Ok(None),
    }
}

fn parse_json_object_flag(
    raw: Option<&str>,
    field: &str,
    require_non_empty: bool,
) -> Result<Value> {
    let value = match raw {
        Some(text) => {
            serde_json::from_str::<Value>(text).with_context(|| format!("parse {field} as JSON"))?
        }
        None => Value::Object(Map::new()),
    };
    validate_json_object(&value, field, require_non_empty).map_err(|err| anyhow!(err.message))?;
    Ok(value)
}

fn non_empty_or_dash(value: Option<&str>) -> &str {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("-")
}
