//! Review subcommands (`push`, `list`, `watch`, `audit`, `delete`).

use std::fs;
use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use krakozhia_api::events::ReviewEvent;
use krakozhia_api::secrets::scan_secrets;
use krakozhia_api::types::{
    AddRevisionRequest, CreateReviewRequest, CreateReviewResponse, ReviewAuditMode,
    ReviewFindingSide, StartAuditRequest,
};
use serde::Serialize;

use crate::client::{CliClient, ListReviewsParams};
use crate::gitdiff::{ReviewOptions, collect_review_snapshot};
use crate::impact::analyze_snapshot;

/// Review command group.
#[derive(Debug, Subcommand)]
pub enum ReviewCommand {
    /// Upload a git diff and full-file snapshot as a review revision.
    Push(PushArgs),
    /// Analyze untouched callers and tests impacted by local changes without contacting a server.
    Impact(ImpactArgs),
    /// List stored code reviews.
    List(ListArgs),
    /// Wait for the next AI audit milestone or status event on a review.
    Watch(WatchArgs),
    /// Trigger a multi-agent review audit (full or delta).
    Audit(AuditArgs),
    /// Permanently delete a code review.
    Delete(DeleteArgs),
}

/// Arguments for `krakozhia review impact`.
#[derive(Debug, Args)]
pub struct ImpactArgs {
    /// Base branch or ref (defaults to origin/HEAD, main, or master).
    #[arg(long)]
    pub base: Option<String>,
    /// Explicit git revision range `<base>..<head>`.
    #[arg(long)]
    pub range: Option<String>,
    /// Include staged, unstaged, and untracked changes against base.
    #[arg(long)]
    pub working_tree: bool,
    /// Print impact analysis as indented JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Serialize)]
struct PushJsonResponse {
    #[serde(flatten)]
    response: CreateReviewResponse,
    affected_tests: Vec<String>,
}

/// Arguments for `krakozhia review push`.
#[derive(Debug, Args)]
pub struct PushArgs {
    /// Existing review ID to upload revision N+1 into.
    #[arg(long)]
    pub review: Option<String>,
    /// Project slug override (defaults to canonical repository name).
    #[arg(long)]
    pub project: Option<String>,
    /// Base branch or ref (defaults to origin/HEAD, main, or master).
    #[arg(long)]
    pub base: Option<String>,
    /// Explicit git revision range `<base>..<head>`.
    #[arg(long)]
    pub range: Option<String>,
    /// Include staged, unstaged, and untracked changes against base.
    #[arg(long)]
    pub working_tree: bool,
    /// Review title override.
    #[arg(long)]
    pub title: Option<String>,
    /// Optional local Markdown file to store inline as design doc.
    #[arg(long = "design-doc")]
    pub design_doc: Option<String>,
    /// Unchanged repository-relative files to attach as context (repeatable or comma-separated).
    #[arg(long = "context")]
    pub context: Vec<String>,
    /// Source agent name (defaults to `source_agent` in config, or `cli`).
    #[arg(long)]
    pub agent: Option<String>,
    /// Print the server response as indented JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia review list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Filter to project slug.
    #[arg(long)]
    pub project: Option<String>,
    /// Filter by status: draft, open, changes_requested, approved, archived, or all.
    #[arg(long)]
    pub status: Option<String>,
    /// Maximum number of reviews to return.
    #[arg(short = 'k', long, default_value_t = 50)]
    pub limit: i64,
}

/// Arguments for `krakozhia review watch`.
#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Review identifier to watch.
    pub id: String,
    /// Maximum wait duration before emitting timeout JSON (`0` waits without timeout).
    #[arg(long, default_value = "30m")]
    pub timeout: String,
    /// Keep watching when the current revision is already approved.
    #[arg(long = "ignore-approved")]
    pub ignore_approved: bool,
}

/// Arguments for `krakozhia review audit`.
#[derive(Debug, Args)]
pub struct AuditArgs {
    /// Review identifier to audit.
    pub review_id: String,
    /// Audit mode: `full` or `delta`.
    #[arg(long, default_value = "full")]
    pub mode: String,
    /// Target revision (`0` uses latest ready revision).
    #[arg(long, default_value_t = 0)]
    pub revision: i32,
    /// Base revision for delta mode (`0` uses revision-1).
    #[arg(long = "base-revision", default_value_t = 0)]
    pub base_revision: i32,
    /// Optional comma-separated reviewer list override.
    #[arg(long)]
    pub reviewers: Option<String>,
    /// Print JSON response.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia review delete`.
#[derive(Debug, Args)]
pub struct DeleteArgs {
    /// Review identifier to delete.
    pub id: String,
}

/// Dispatches a `review` subcommand.
pub async fn execute(
    command: ReviewCommand,
    client: &CliClient,
    default_agent: Option<&str>,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    match command {
        ReviewCommand::Push(args) => run_push(args, client, default_agent, stdout).await,
        ReviewCommand::Impact(args) => execute_impact(args, stdout).await,
        ReviewCommand::List(args) => run_list(args, client, stdout).await,
        ReviewCommand::Watch(args) => run_watch(args, client, stdout).await,
        ReviewCommand::Audit(args) => run_audit(args, client, stdout).await,
        ReviewCommand::Delete(args) => run_delete(args, client, stdout).await,
    }
}

/// Runs the offline deterministic `IMPACT.md` analyzer for local changes.
pub async fn execute_impact(args: ImpactArgs, stdout: &mut (dyn Write + Send)) -> Result<()> {
    let snap = collect_review_snapshot(&ReviewOptions {
        work_dir: None,
        project: None,
        base: args.base,
        range: args.range,
        working_tree: args.working_tree,
        title: None,
        context: Vec::new(),
    })
    .await?;
    let analysis = analyze_snapshot(&snap).await?;
    if args.json {
        writeln!(stdout, "{}", serde_json::to_string_pretty(&analysis)?)?;
        return Ok(());
    }
    if analysis.impact_md.is_empty() {
        writeln!(stdout, "No untouched files impacted.")?;
    } else {
        write!(stdout, "{}", analysis.impact_md)?;
    }
    Ok(())
}

async fn run_push(
    args: PushArgs,
    client: &CliClient,
    default_agent: Option<&str>,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let source_agent = args
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| default_agent.map(str::trim).filter(|v| !v.is_empty()))
        .unwrap_or("cli")
        .to_string();

    let mut context_paths = Vec::new();
    for entry in &args.context {
        for item in entry.split(',') {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                context_paths.push(trimmed.to_string());
            }
        }
    }

    let snap = collect_review_snapshot(&ReviewOptions {
        work_dir: None,
        project: args.project,
        base: args.base,
        range: args.range,
        working_tree: args.working_tree,
        title: args.title.clone(),
        context: context_paths,
    })
    .await?;

    let design_doc_md = match args
        .design_doc
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(path) => {
            let raw =
                fs::read_to_string(path).with_context(|| format!("read --design-doc {path}"))?;
            let trimmed = raw.trim().to_string();
            if let Some(hit) = scan_secrets(&trimmed) {
                bail!(
                    "secret detected in --design-doc {path} (line {}: {})",
                    hit.line,
                    hit.rule
                );
            }
            trimmed
        }
        None => String::new(),
    };

    let impact = analyze_snapshot(&snap).await?;

    let existing_id = args
        .review
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let resp = match existing_id {
        Some(review_id) => {
            let req = AddRevisionRequest {
                repo_full_name: snap.repo_full_name,
                title: args
                    .title
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string(),
                base_sha: snap.base_sha,
                head_sha: snap.head_sha,
                design_doc_md,
                impact_md: impact.impact_md,
                snapshot_origin: snap.snapshot_origin,
                source_agent,
                files: snap.files,
            };
            client.add_review_revision(review_id, &req).await?
        }
        None => {
            let req = CreateReviewRequest {
                project: snap.project,
                repo_full_name: snap.repo_full_name,
                title: snap.title,
                branch: snap.branch,
                base_ref: snap.base_ref,
                base_sha: snap.base_sha,
                head_sha: snap.head_sha,
                design_doc_md,
                impact_md: impact.impact_md,
                snapshot_origin: snap.snapshot_origin,
                source_agent,
                files: snap.files,
            };
            client.create_review(&req).await?
        }
    };

    if args.json {
        let payload = PushJsonResponse {
            response: resp,
            affected_tests: impact.affected_tests,
        };
        writeln!(stdout, "{}", serde_json::to_string_pretty(&payload)?)?;
        return Ok(());
    }
    print_push_summary(stdout, &resp, &impact.affected_tests)
}

fn print_push_summary(
    stdout: &mut (dyn Write + Send),
    resp: &CreateReviewResponse,
    affected_tests: &[String],
) -> Result<()> {
    writeln!(
        stdout,
        "Review URL: {}\nReview ID: {}\nProject: {}\nRevision: {}\nStatus: {}\nFiles ({}):",
        resp.url,
        resp.review_id,
        resp.project,
        resp.revision,
        format_review_status(resp.status),
        resp.files.len()
    )?;
    for file in &resp.files {
        let extra = if !file.omitted_reason.is_empty() {
            format!(" omitted={}", file.omitted_reason)
        } else if !file.hunks.is_empty() {
            let hunks: Vec<String> = file
                .hunks
                .iter()
                .map(|h| format!("{}:{}-{}", format_side(h.side), h.start_line, h.end_line))
                .collect();
            format!(" hunks={}", hunks.join(","))
        } else {
            String::new()
        };
        writeln!(
            stdout,
            "- {} ({} +{} -{}{})",
            file.path,
            format_change_type(file.change_type),
            file.added_lines,
            file.deleted_lines,
            extra
        )?;
    }
    if !affected_tests.is_empty() {
        writeln!(stdout, "Affected tests ({}):", affected_tests.len())?;
        for path in affected_tests {
            writeln!(stdout, "- {path}")?;
        }
    }
    Ok(())
}

async fn run_list(
    args: ListArgs,
    client: &CliClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let rows = client
        .list_reviews(&ListReviewsParams {
            project: args.project,
            status: args.status,
            limit: args.limit,
        })
        .await?;
    if rows.is_empty() {
        writeln!(stdout, "No reviews.")?;
        return Ok(());
    }
    for row in &rows {
        let url = if row.url.is_empty() {
            format!("/reviews/{}", row.review.id)
        } else {
            row.url.clone()
        };
        writeln!(
            stdout,
            "{}  [{} rev={} {}]  {}  (+{} -{})  {}  {}",
            row.review.id,
            row.review.project,
            row.review.current_revision,
            format_review_status(row.review.status),
            row.review.title,
            row.added_lines,
            row.deleted_lines,
            row.review.branch,
            url
        )?;
    }
    Ok(())
}

async fn run_watch(
    args: WatchArgs,
    client: &CliClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let timeout = parse_duration(&args.timeout)?;
    let review_id = args.id.trim().to_string();
    if review_id.is_empty() {
        bail!("review id is required");
    }

    let watch_fut = client.watch_review(&review_id, args.ignore_approved);
    let event = if let Some(limit) = timeout {
        tokio::select! {
            res = tokio::time::timeout(limit, watch_fut) => {
                match res {
                    Ok(inner) => inner?,
                    Err(_) => ReviewEvent {
                        event: "timeout".to_string(),
                        review_id,
                        revision: 0,
                        status: String::new(),
                        audit_id: String::new(),
                        audit_status: String::new(),
                        finding_id: 0,
                        agent_status: None,
                        watchers: 0,
                        audit_detail: None,
                        review_summary: None,
                    },
                }
            }
            _ = shutdown_signal() => bail!("watch interrupted"),
        }
    } else {
        tokio::select! {
            res = watch_fut => res?,
            _ = shutdown_signal() => bail!("watch interrupted"),
        }
    };

    writeln!(stdout, "{}", serde_json::to_string_pretty(&event)?)?;
    Ok(())
}

async fn run_audit(
    args: AuditArgs,
    client: &CliClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let mode = match args.mode.trim().to_ascii_lowercase().as_str() {
        "full" => ReviewAuditMode::Full,
        "delta" => ReviewAuditMode::Delta,
        other => bail!("invalid --mode {other:?}: expected full or delta"),
    };
    let reviewers: Vec<String> = args
        .reviewers
        .as_deref()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let detail = client
        .start_review_audit(
            args.review_id.trim(),
            &StartAuditRequest {
                revision: args.revision,
                mode,
                base_revision: args.base_revision,
                reviewers,
            },
        )
        .await?;

    if args.json {
        writeln!(stdout, "{}", serde_json::to_string(&detail)?)?;
        return Ok(());
    }
    let mode_label = match detail.audit.mode {
        ReviewAuditMode::Full => "full",
        ReviewAuditMode::Delta => "delta",
    };
    writeln!(
        stdout,
        "Audit ID: {}\nReview ID: {}\nRevision: {} ({})\nStatus: {}\nWorkflow ID: {}",
        detail.audit.id,
        detail.audit.review_id,
        detail.audit.revision,
        mode_label,
        format_audit_status(detail.audit.status),
        detail.audit.workflow_id
    )?;
    if !detail.workflow_url.is_empty() {
        writeln!(stdout, "Temporal UI: {}", detail.workflow_url)?;
    }
    Ok(())
}

async fn run_delete(
    args: DeleteArgs,
    client: &CliClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let id = args.id.trim();
    if id.is_empty() {
        bail!("review id is required");
    }
    client.delete_review(id).await?;
    writeln!(stdout, "deleted review {id}")?;
    Ok(())
}

/// Parses a non-negative Go-style duration string (`0`, `5s`, `30m`, `1h30m`, `500ms`).
/// Returns `Ok(None)` when the duration is zero (wait indefinitely).
pub fn parse_duration(raw: &str) -> Result<Option<Duration>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--timeout cannot be empty");
    }
    if trimmed.starts_with('-') {
        bail!("--timeout must be non-negative");
    }
    if trimmed == "0" {
        return Ok(None);
    }

    let mut total_nanos: u128 = 0;
    let mut rest = trimmed;
    while !rest.is_empty() {
        let num_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if num_end == 0 {
            bail!("invalid --timeout duration {raw:?}");
        }
        let value: u128 = rest[..num_end]
            .parse()
            .with_context(|| format!("invalid --timeout duration {raw:?}"))?;
        rest = &rest[num_end..];
        let unit_end = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let unit = &rest[..unit_end];
        let factor: u128 = match unit {
            "ns" => 1,
            "us" | "\u{00b5}s" | "\u{03bc}s" => 1_000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60 * 1_000_000_000,
            "h" => 3600 * 1_000_000_000,
            _ => bail!("invalid --timeout duration {raw:?}"),
        };
        total_nanos = total_nanos
            .checked_add(
                value
                    .checked_mul(factor)
                    .ok_or_else(|| anyhow::anyhow!("--timeout duration overflow"))?,
            )
            .ok_or_else(|| anyhow::anyhow!("--timeout duration overflow"))?;
        rest = &rest[unit_end..];
    }

    if total_nanos == 0 {
        return Ok(None);
    }
    let secs = u64::try_from(total_nanos / 1_000_000_000)
        .map_err(|_| anyhow::anyhow!("--timeout duration overflow"))?;
    let nanos = (total_nanos % 1_000_000_000) as u32;
    Ok(Some(Duration::new(secs, nanos)))
}

#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut sigterm = signal(SignalKind::terminate()).ok();
    match sigterm.as_mut() {
        Some(term) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        None => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

fn format_audit_status(status: krakozhia_api::types::ReviewAuditStatus) -> &'static str {
    match status {
        krakozhia_api::types::ReviewAuditStatus::Queued => "queued",
        krakozhia_api::types::ReviewAuditStatus::Reviewing => "reviewing",
        krakozhia_api::types::ReviewAuditStatus::AwaitingTriage => "awaiting_triage",
        krakozhia_api::types::ReviewAuditStatus::AwaitingHuman => "awaiting_human",
        krakozhia_api::types::ReviewAuditStatus::FixesApproved => "fixes_approved",
        krakozhia_api::types::ReviewAuditStatus::Completed => "completed",
        krakozhia_api::types::ReviewAuditStatus::Failed => "failed",
        krakozhia_api::types::ReviewAuditStatus::Cancelled => "cancelled",
    }
}

fn format_review_status(status: krakozhia_api::types::ReviewStatus) -> &'static str {
    match status {
        krakozhia_api::types::ReviewStatus::Draft => "draft",
        krakozhia_api::types::ReviewStatus::Open => "open",
        krakozhia_api::types::ReviewStatus::ChangesRequested => "changes_requested",
        krakozhia_api::types::ReviewStatus::Approved => "approved",
        krakozhia_api::types::ReviewStatus::Archived => "archived",
    }
}

fn format_change_type(ct: krakozhia_api::types::FileChangeType) -> &'static str {
    match ct {
        krakozhia_api::types::FileChangeType::Added => "added",
        krakozhia_api::types::FileChangeType::Modified => "modified",
        krakozhia_api::types::FileChangeType::Deleted => "deleted",
        krakozhia_api::types::FileChangeType::Renamed => "renamed",
        krakozhia_api::types::FileChangeType::Context => "context",
    }
}

fn format_side(side: ReviewFindingSide) -> &'static str {
    match side {
        ReviewFindingSide::After => "after",
        ReviewFindingSide::Before => "before",
        ReviewFindingSide::General => "general",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_handles_go_units_and_rejects_invalid_values() {
        let cases = [
            ("zero", "0", Some(None)),
            ("zero_seconds", "0s", Some(None)),
            ("seconds", "5s", Some(Some(Duration::from_secs(5)))),
            ("minutes", "30m", Some(Some(Duration::from_secs(1800)))),
            (
                "compound",
                "1h2m3s4ms",
                Some(Some(Duration::new(3723, 4_000_000))),
            ),
            ("negative", "-5s", None),
            ("missing_unit", "10", None),
            ("unknown_unit", "10d", None),
            ("empty", "", None),
        ];

        for (name, input, expected) in cases {
            let actual = parse_duration(input);
            match expected {
                Some(want) => assert_eq!(actual.unwrap(), want, "case {name}"),
                None => assert!(actual.is_err(), "case {name} expected err"),
            }
        }
    }
}
