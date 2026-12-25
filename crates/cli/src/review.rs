//! Review subcommands (`push`, `triage`, `watch`, `list`, `delete`) over Temporal gRPC and RustFS.

use std::fs;
use std::io::{self, Read as _, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use clap::{Args, Subcommand};
use krakozhia_artifacts::{ArtifactKey, ArtifactStore, pack_repo_snapshot_tar_zst_async};
use krakozhia_protocol::audit::{ReviewAuditStatus, ReviewerScope, TriageDecisionInput};
use krakozhia_protocol::finding::{ReviewFindingHumanDecision, ReviewFindingTriageStatus};
use krakozhia_protocol::review::{Review, ReviewStatus, ReviewSummary, RevisionStatus};
use krakozhia_protocol::secrets::scan_secrets;
use krakozhia_protocol::temporal::{
    PushRevisionInput, ReviewPhase, ReviewWorkflowInput, ReviewWorkflowState, SubmitTriageInput,
};
use krakozhia_protocol::temporal_client::{ReviewTemporalClient, TemporalClientError};
use krakozhia_review_graph::{
    build_review_file_bundles, evaluate_gate_with_bundles, render_review_bundles_md,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::gitdiff::{ReviewOptions, collect_review_snapshot};

const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Review command group.
#[derive(Debug, Subcommand)]
pub enum ReviewCommand {
    /// Pack a full-repo snapshot, upload to RustFS, start or update ReviewWorkflow, and wait.
    Push(Box<PushArgs>),
    /// Submit verified main-agent triage verdicts and wait for the human decision.
    Triage(TriageArgs),
    /// Wait for the next actionable workflow phase or status change.
    Watch(WatchArgs),
    /// List code reviews from Temporal Visibility memos.
    List(ListArgs),
    /// Terminate a review workflow and delete its RustFS snapshot prefix.
    Delete(DeleteArgs),
}

/// Returns true when `command` requires a RustFS S3 client.
pub const fn command_needs_s3(command: &ReviewCommand) -> bool {
    matches!(command, ReviewCommand::Push(_) | ReviewCommand::Delete(_))
}

/// Arguments for `krakozhia review push`.
#[derive(Debug, Args)]
pub struct PushArgs {
    /// Existing review ID to push revision N+1 into.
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
    /// Include staged, unstaged, and untracked non-ignored changes against base.
    #[arg(long)]
    pub working_tree: bool,
    /// Review title override.
    #[arg(long)]
    pub title: Option<String>,
    /// Optional local Markdown file to store inline as design doc.
    #[arg(long = "design-doc")]
    pub design_doc: Option<String>,
    /// Inline Markdown summary for the revision.
    #[arg(long)]
    pub summary: Option<String>,
    /// Local Markdown file containing the revision summary.
    #[arg(long = "summary-file")]
    pub summary_file: Option<String>,
    /// Concise Markdown summary of changes in this revision step.
    #[arg(long = "step-summary")]
    pub step_summary: Option<String>,
    /// Enabled reviewer scope: `both`, `agy`, or `codex`.
    #[arg(long, default_value = "both")]
    pub reviewers: String,
    /// Finding IDs marked fixed by this revision (repeatable or comma-separated).
    #[arg(long = "fixed")]
    pub fixed: Vec<String>,
    /// Skip starting an automatic audit.
    #[arg(long = "skip-audit")]
    pub skip_audit: bool,
    /// Return immediately without waiting for audit completion.
    #[arg(long = "no-wait")]
    pub no_wait: bool,
    /// Maximum wait duration before timing out (`0` waits indefinitely).
    #[arg(long, default_value = "30m")]
    pub timeout: String,
    /// Source agent identifier.
    #[arg(long, default_value = "cli")]
    pub agent: String,
    /// Print output as indented JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia review triage`.
#[derive(Debug, Args)]
pub struct TriageArgs {
    /// Review identifier.
    pub id: String,
    /// Target audit ID (defaults to latest audit from workflow state).
    #[arg(long = "audit-id")]
    pub audit_id: Option<String>,
    /// Path to JSON file containing `{ "summary_md": "...", "decisions": [...] }`.
    #[arg(long)]
    pub file: Option<String>,
    /// Read triage JSON from stdin.
    #[arg(long)]
    pub stdin: bool,
    /// Return immediately without waiting for human action.
    #[arg(long = "no-wait")]
    pub no_wait: bool,
    /// Maximum wait duration before timing out (`0` waits indefinitely).
    #[arg(long, default_value = "30m")]
    pub timeout: String,
    /// Print output as indented JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia review watch`.
#[derive(Debug, Args)]
pub struct WatchArgs {
    /// Review identifier to watch.
    pub id: String,
    /// Maximum wait duration before emitting timeout JSON (`0` waits indefinitely).
    #[arg(long, default_value = "30m")]
    pub timeout: String,
    /// Keep watching when the review is already approved.
    #[arg(long = "ignore-approved")]
    pub ignore_approved: bool,
}

/// Arguments for `krakozhia review list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Filter to project slug.
    #[arg(long)]
    pub project: Option<String>,
    /// Filter by status: active (default), open, changes_requested, approved, archived, draft, or all.
    #[arg(long)]
    pub status: Option<String>,
    /// Maximum number of reviews to fetch from Temporal.
    #[arg(short = 'k', long, default_value_t = 50)]
    pub limit: usize,
    /// Print output as indented JSON.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `krakozhia review delete`.
#[derive(Debug, Args)]
pub struct DeleteArgs {
    /// Review identifier to delete.
    pub id: String,
}

#[derive(Debug, Deserialize)]
struct TriageFilePayload {
    #[serde(default)]
    summary_md: String,
    #[serde(default)]
    decisions: Vec<TriageDecisionInput>,
}

/// Dispatches a `review` subcommand.
pub async fn execute(
    command: ReviewCommand,
    temporal: &ReviewTemporalClient,
    artifacts: Option<&ArtifactStore>,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    match command {
        ReviewCommand::Push(args) => {
            let store = artifacts.ok_or_else(|| anyhow::anyhow!("RustFS store required"))?;
            run_push(*args, temporal, store, stdout).await
        }
        ReviewCommand::Triage(args) => run_triage(args, temporal, stdout).await,
        ReviewCommand::Watch(args) => run_watch(args, temporal, stdout).await,
        ReviewCommand::List(args) => run_list(args, temporal, stdout).await,
        ReviewCommand::Delete(args) => {
            let store = artifacts.ok_or_else(|| anyhow::anyhow!("RustFS store required"))?;
            run_delete(args, temporal, store, stdout).await
        }
    }
}

async fn run_push(
    args: PushArgs,
    temporal: &ReviewTemporalClient,
    artifacts: &ArtifactStore,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let reviewer_scope = parse_reviewer_scope(&args.reviewers)?;
    let fixed_finding_ids = parse_id_list(&args.fixed)?;
    let timeout = parse_duration(&args.timeout)?;
    let existing_id = args
        .review
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);

    let (review_id, revision) = match &existing_id {
        Some(id) => {
            let current = temporal
                .get_state(id)
                .await
                .with_context(|| format!("load existing review {id}"))?;
            if matches!(
                current.detail.review.status,
                ReviewStatus::Approved | ReviewStatus::Archived
            ) {
                bail!("cannot push a revision to closed review {id}");
            }
            if current.phase == ReviewPhase::Reviewing {
                bail!("cannot push a revision while review {id} has an active audit");
            }
            (id.clone(), current.detail.review.current_revision + 1)
        }
        None => {
            let short = &Uuid::new_v4().simple().to_string()[..12];
            (format!("rev-{short}"), 1)
        }
    };

    let design_doc_md = read_and_scan_optional_file(args.design_doc.as_deref(), "--design-doc")?;
    let summary_md = if let Some(path) = args.summary_file.as_deref() {
        read_and_scan_optional_file(Some(path), "--summary-file")?
    } else {
        scan_inline_text(args.summary.as_deref(), "--summary")?
    };
    let step_summary_md = scan_inline_text(args.step_summary.as_deref(), "--step-summary")?;

    let snap = collect_review_snapshot(&ReviewOptions {
        work_dir: None,
        project: args.project,
        base: args.base,
        range: args.range,
        working_tree: args.working_tree,
        title: args.title.clone(),
    })
    .await?;

    let bundled = build_review_file_bundles(&snap.changed_review_files);
    let bundles_md = render_review_bundles_md(&bundled.bundles, &bundled.skipped);
    let gate = evaluate_gate_with_bundles(&bundled, None);

    let snapshot_key = ArtifactKey::revision_snapshot(&review_id, revision)?;
    let archive_bytes = pack_repo_snapshot_tar_zst_async(snap.snapshot_input)
        .await
        .context("pack full-repo snapshot")?;
    artifacts
        .put_bytes(&snapshot_key, archive_bytes)
        .await
        .with_context(|| format!("upload snapshot {snapshot_key}"))?;

    let source_agent = if args.agent.trim().is_empty() {
        "cli".to_string()
    } else {
        args.agent.trim().to_string()
    };

    let mut state = match existing_id {
        Some(id) => {
            let input = PushRevisionInput {
                title: args.title.unwrap_or_default(),
                base_sha: snap.base_sha,
                head_sha: snap.head_sha,
                snapshot_origin: snap.snapshot_origin,
                design_doc_md,
                summary_md,
                step_summary_md,
                tests: Vec::new(),
                snapshot_key: snapshot_key.to_string(),
                bundles_md,
                gate,
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                file_count: snap.file_count,
                reviewer_scope,
                fixed_finding_ids,
                skip_audit: args.skip_audit,
                source_agent,
            };
            temporal
                .push_revision(&id, &input)
                .await
                .with_context(|| format!("push revision to {id}"))?
        }
        None => {
            let now = Utc::now();
            let input = ReviewWorkflowInput {
                review_id: review_id.clone(),
                project: snap.project.clone(),
                repo_full_name: snap.repo_full_name.clone(),
                title: snap.title.clone(),
                branch: snap.branch.clone(),
                base_ref: snap.base_ref.clone(),
                base_sha: snap.base_sha.clone(),
                head_sha: snap.head_sha.clone(),
                snapshot_origin: snap.snapshot_origin,
                design_doc_md,
                summary_md,
                tests: Vec::new(),
                snapshot_key: snapshot_key.to_string(),
                bundles_md,
                gate,
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                file_count: snap.file_count,
                reviewer_scope,
                skip_audit: args.skip_audit,
                source_agent,
                temporal_ui_url: String::new(),
            };
            let initial_memo = ReviewSummary {
                url: String::new(),
                review: Review {
                    id: review_id.clone(),
                    project: snap.project,
                    repo_full_name: snap.repo_full_name,
                    title: snap.title,
                    branch: snap.branch,
                    base_ref: snap.base_ref,
                    base_sha: snap.base_sha,
                    status: ReviewStatus::Open,
                    current_revision: 1,
                    created_at: now,
                    updated_at: now,
                    ..Default::default()
                },
                file_count: snap.file_count,
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                latest_revision_status: RevisionStatus::Ready,
                audit_summary: None,
            };
            temporal
                .start_review(&input, &initial_memo)
                .await
                .with_context(|| format!("start ReviewWorkflow for {review_id}"))?;
            temporal
                .get_state(&review_id)
                .await
                .with_context(|| format!("query initial state for {review_id}"))?
        }
    };

    if !args.no_wait && !args.skip_audit {
        if let Some(waited) = poll_until(&review_id, temporal, timeout, |s| {
            s.phase != ReviewPhase::Reviewing
        })
        .await?
        {
            state = waited;
        } else {
            writeln!(
                stdout,
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "phase": "timeout",
                    "review_id": review_id,
                }))?
            )?;
            return Ok(());
        }
    }

    if args.json {
        writeln!(stdout, "{}", serde_json::to_string_pretty(&state)?)?;
        return Ok(());
    }
    print_state_summary(stdout, &state)
}

async fn run_triage(
    args: TriageArgs,
    temporal: &ReviewTemporalClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let review_id = args.id.trim().to_string();
    if review_id.is_empty() {
        bail!("review id is required");
    }
    let raw_json = match (args.file.as_deref(), args.stdin) {
        (Some(path), false) => fs::read_to_string(path).with_context(|| format!("read {path}"))?,
        (None, true) => {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .context("read triage JSON from stdin")?;
            buf
        }
        _ => bail!("pass exactly one of --file <path> or --stdin"),
    };
    let payload: TriageFilePayload =
        serde_json::from_str(&raw_json).context("parse triage JSON payload")?;
    let audit_id = match args
        .audit_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(id) => id.to_string(),
        None => {
            let current = temporal.get_state(&review_id).await?;
            current
                .detail
                .latest_audit
                .map(|a| a.audit.id)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| anyhow::anyhow!("review {review_id} has no audit to triage"))?
        }
    };

    let input = SubmitTriageInput {
        audit_id,
        summary_md: payload.summary_md,
        decisions: payload.decisions,
    };
    let mut state = temporal
        .submit_triage(&review_id, &input)
        .await
        .with_context(|| format!("submit triage for {review_id}"))?;

    if !args.no_wait {
        let timeout = parse_duration(&args.timeout)?;
        if let Some(waited) = poll_until(&review_id, temporal, timeout, |s| {
            is_human_action_complete(s, false)
        })
        .await?
        {
            state = waited;
        } else {
            writeln!(
                stdout,
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "phase": "timeout",
                    "review_id": review_id,
                }))?
            )?;
            return Ok(());
        }
    }

    if args.json {
        writeln!(stdout, "{}", serde_json::to_string_pretty(&state)?)?;
        return Ok(());
    }
    print_state_summary(stdout, &state)
}

async fn run_watch(
    args: WatchArgs,
    temporal: &ReviewTemporalClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let review_id = args.id.trim().to_string();
    if review_id.is_empty() {
        bail!("review id is required");
    }
    let timeout = parse_duration(&args.timeout)?;
    let result = poll_until(&review_id, temporal, timeout, |s| {
        s.phase == ReviewPhase::AwaitingTriage || is_human_action_complete(s, args.ignore_approved)
    })
    .await?;

    match result {
        Some(state) => writeln!(stdout, "{}", serde_json::to_string_pretty(&state)?)?,
        None => writeln!(
            stdout,
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "phase": "timeout",
                "review_id": review_id,
            }))?
        )?,
    }
    Ok(())
}

async fn run_list(
    args: ListArgs,
    temporal: &ReviewTemporalClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let mut rows = temporal.list_reviews(args.limit).await?;
    if let Some(proj) = args
        .project
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        rows.retain(|r| r.review.project == proj);
    }
    let status_filter = args
        .status
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "active".to_string());
    rows.retain(|r| match status_filter.as_str() {
        "all" => true,
        "active" | "" => r.review.status != ReviewStatus::Archived,
        other => r.review.status.as_str() == other,
    });

    if args.json {
        writeln!(stdout, "{}", serde_json::to_string_pretty(&rows)?)?;
        return Ok(());
    }
    if rows.is_empty() {
        writeln!(stdout, "No reviews.")?;
        return Ok(());
    }
    for row in &rows {
        let audit_label = row
            .audit_summary
            .as_ref()
            .map_or("-", |a| a.status.as_str());
        writeln!(
            stdout,
            "{}  [{} rev={} {} audit={}]  {}  (+{} -{})  {}",
            row.review.id,
            row.review.project,
            row.review.current_revision,
            row.review.status.as_str(),
            audit_label,
            row.review.title,
            row.added_lines,
            row.deleted_lines,
            row.review.branch
        )?;
    }
    Ok(())
}

async fn run_delete(
    args: DeleteArgs,
    temporal: &ReviewTemporalClient,
    artifacts: &ArtifactStore,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let id = args.id.trim();
    if id.is_empty() {
        bail!("review id is required");
    }
    match temporal.terminate_review(id, "deleted by cli").await {
        Ok(()) | Err(TemporalClientError::NotFound(_)) => {}
        Err(err) => {
            let text = err.to_string().to_ascii_lowercase();
            if !text.contains("already completed") && !text.contains("terminated") {
                return Err(err.into());
            }
        }
    }
    let deleted = artifacts
        .delete_prefix(&format!("reviews/{id}/"))
        .await
        .with_context(|| format!("delete RustFS objects for review {id}"))?;
    writeln!(stdout, "deleted review {id} ({deleted} snapshot object(s))")?;
    Ok(())
}

fn is_human_action_complete(state: &ReviewWorkflowState, ignore_approved: bool) -> bool {
    matches!(
        state.phase,
        ReviewPhase::FixesApproved | ReviewPhase::Archived | ReviewPhase::Failed
    ) || (state.phase == ReviewPhase::Approved && !ignore_approved)
        || state.detail.review.status == ReviewStatus::ChangesRequested
}

async fn poll_until(
    review_id: &str,
    temporal: &ReviewTemporalClient,
    timeout: Option<Duration>,
    mut predicate: impl FnMut(&ReviewWorkflowState) -> bool,
) -> Result<Option<ReviewWorkflowState>> {
    let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
    loop {
        let state = temporal.get_state(review_id).await?;
        if predicate(&state) {
            return Ok(Some(state));
        }
        let sleep_dur = match deadline {
            Some(dl) => {
                let now = tokio::time::Instant::now();
                if now >= dl {
                    return Ok(None);
                }
                POLL_INTERVAL.min(dl - now)
            }
            None => POLL_INTERVAL,
        };
        tokio::select! {
            () = tokio::time::sleep(sleep_dur) => {}
            () = shutdown_signal() => bail!("watch interrupted"),
        }
    }
}

fn print_state_summary(stdout: &mut (dyn Write + Send), state: &ReviewWorkflowState) -> Result<()> {
    writeln!(
        stdout,
        "Review ID: {}\nProject: {}\nRevision: {}\nStatus: {}\nPhase: {}",
        state.detail.review.id,
        state.detail.review.project,
        state.detail.review.current_revision,
        state.detail.review.status.as_str(),
        state.phase.as_str()
    )?;
    if let Some(audit) = &state.detail.latest_audit {
        let total = audit
            .findings
            .iter()
            .filter(|f| f.duplicate_of_id.is_none())
            .count();
        let confirmed = audit
            .findings
            .iter()
            .filter(|f| f.triage_status == ReviewFindingTriageStatus::Confirmed)
            .count();
        let approved = audit
            .findings
            .iter()
            .filter(|f| f.human_decision == ReviewFindingHumanDecision::Approved)
            .count();
        writeln!(
            stdout,
            "Audit ID: {} ({})\nFindings: {} primary ({} confirmed, {} approved)",
            audit.audit.id,
            match audit.audit.status {
                ReviewAuditStatus::Queued => "queued",
                other => other.as_str(),
            },
            total,
            confirmed,
            approved
        )?;
    }
    Ok(())
}

fn read_and_scan_optional_file(path: Option<&str>, flag_name: &str) -> Result<String> {
    let Some(raw_path) = path.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(String::new());
    };
    let content =
        fs::read_to_string(raw_path).with_context(|| format!("read {flag_name} {raw_path}"))?;
    let trimmed = content.trim().to_string();
    if let Some(hit) = scan_secrets(&trimmed) {
        bail!(
            "secret detected in {flag_name} {raw_path} (line {}: {})",
            hit.line,
            hit.rule
        );
    }
    Ok(trimmed)
}

fn scan_inline_text(raw: Option<&str>, flag_name: &str) -> Result<String> {
    let Some(text) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(String::new());
    };
    if let Some(hit) = scan_secrets(text) {
        bail!(
            "secret detected in {flag_name} (line {}: {})",
            hit.line,
            hit.rule
        );
    }
    Ok(text.to_string())
}

fn parse_reviewer_scope(raw: &str) -> Result<ReviewerScope> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "both" | "" => Ok(ReviewerScope::Both),
        "agy" => Ok(ReviewerScope::AgyOnly),
        "codex" => Ok(ReviewerScope::CodexOnly),
        other => bail!("invalid --reviewers {other:?}: expected both, agy, or codex"),
    }
}

fn parse_id_list(values: &[String]) -> Result<Vec<i64>> {
    let mut out = Vec::new();
    for entry in values {
        for part in entry.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let id: i64 = trimmed
                .parse()
                .with_context(|| format!("invalid finding ID {trimmed:?} in --fixed"))?;
            out.push(id);
        }
    }
    Ok(out)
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
