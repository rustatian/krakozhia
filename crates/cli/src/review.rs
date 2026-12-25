//! Review subcommands (`push`, `triage`, `watch`, `list`, `delete`) over Temporal gRPC and RustFS.

use std::fs;
use std::io::{self, Read as _, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use clap::{Args, Subcommand};
use krakozhia_artifacts::{ArtifactKey, ArtifactStore, pack_repo_snapshot_tar_zst_async};
use krakozhia_protocol::audit::{DEFAULT_REASONING_EFFORT, ReviewModelConfig, TriageDecisionInput};
use krakozhia_protocol::error::validate_review_id;
use krakozhia_protocol::finding::{ReviewFindingHumanDecision, ReviewFindingTriageStatus};
use krakozhia_protocol::review::{Review, ReviewStatus, ReviewSummary, RevisionStatus};
use krakozhia_protocol::secrets::scan_secrets;
use krakozhia_protocol::temporal::{
    PushRevisionInput, ReviewPhase, ReviewWorkflowInput, ReviewWorkflowState, SubmitTriageInput,
};
use krakozhia_protocol::temporal_client::{
    ReviewListScope, ReviewTemporalClient, TemporalClientError,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::gitdiff::{ReviewOptions, collect_review_snapshot, evaluate_diff_gate};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_MARKDOWN_FLAG_BYTES: usize = 256 * 1024;
const MAX_TRIAGE_JSON_BYTES: u64 = 4 << 20;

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
    #[arg(long, conflicts_with = "summary_file")]
    pub summary: Option<String>,
    /// Local Markdown file containing the revision summary.
    #[arg(long = "summary-file")]
    pub summary_file: Option<String>,
    /// Concise Markdown summary of changes in this revision step.
    #[arg(long = "step-summary")]
    pub step_summary: Option<String>,
    /// Optional model override for all review steps (defaults to gemini-4-neon-high).
    #[arg(long)]
    pub model: Option<String>,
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
    temporal_task_queue: &str,
    artifacts: Option<&ArtifactStore>,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    match command {
        ReviewCommand::Push(args) => {
            let store = artifacts.ok_or_else(|| anyhow::anyhow!("RustFS store required"))?;
            run_push(*args, temporal, temporal_task_queue, store, stdout).await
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
    temporal_task_queue: &str,
    artifacts: &ArtifactStore,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let model_override = args
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| resolve_model_config(Some(m)));
    let fixed_finding_ids = parse_id_list(&args.fixed)?;
    let timeout = parse_duration(&args.timeout)?;
    let existing_id = args
        .review
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(parse_review_id)
        .transpose()?;

    let (review_id, revision, inherited_design_doc_md) = match &existing_id {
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
            (
                id.clone(),
                current.detail.review.current_revision + 1,
                current.detail.review.design_doc_md,
            )
        }
        None => {
            let short = &Uuid::new_v4().simple().to_string()[..12];
            (format!("rev-{short}"), 1, String::new())
        }
    };

    let explicit_design_doc_md =
        read_and_scan_optional_file_async(args.design_doc.clone(), "--design-doc").await?;
    let effective_design_doc_md =
        resolve_revision_design_doc(&explicit_design_doc_md, &inherited_design_doc_md);
    let summary_md = if let Some(path) = args.summary_file.clone() {
        read_and_scan_optional_file_async(Some(path), "--summary-file").await?
    } else {
        scan_inline_text(args.summary.as_deref(), "--summary")?
    };
    let step_summary_md = scan_inline_text(args.step_summary.as_deref(), "--step-summary")?;

    let mut snap = collect_review_snapshot(&ReviewOptions {
        work_dir: None,
        project: args.project,
        base: args.base,
        range: args.range,
        working_tree: args.working_tree,
        title: args.title.clone(),
    })
    .await?;

    let gate = evaluate_diff_gate(&snap.snapshot_input.meta.changed_files);
    snap.snapshot_input.design_doc_md = effective_design_doc_md;

    let attempt = &Uuid::new_v4().simple().to_string()[..12];
    let snapshot_key = ArtifactKey::revision_snapshot_attempt(&review_id, revision, attempt)?;
    let archive_bytes = pack_repo_snapshot_tar_zst_async(snap.snapshot_input)
        .await
        .context("pack full-repo snapshot")?;
    artifacts
        .put_bytes_create(&snapshot_key, archive_bytes)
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
                expected_revision: Some(revision),
                title: args.title.unwrap_or_default(),
                base_sha: snap.base_sha,
                head_sha: snap.head_sha,
                snapshot_origin: snap.snapshot_origin,
                design_doc_md: explicit_design_doc_md,
                summary_md,
                step_summary_md,
                tests: Vec::new(),
                snapshot_key: snapshot_key.to_string(),
                gate,
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                file_count: snap.file_count,
                models: model_override,
                fixed_finding_ids,
                skip_audit: args.skip_audit,
                source_agent,
            };
            match temporal.push_revision(&id, &input).await {
                Ok(state) => state,
                Err(err) => {
                    if should_delete_snapshot_on_error(&err) {
                        let _ = artifacts.delete_key(&snapshot_key).await;
                    }
                    return Err(err).with_context(|| format!("push revision to {id}"));
                }
            }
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
                design_doc_md: explicit_design_doc_md,
                summary_md,
                tests: Vec::new(),
                snapshot_key: snapshot_key.to_string(),
                gate,
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                file_count: snap.file_count,
                models: model_override.unwrap_or_default(),
                skip_audit: args.skip_audit,
                source_agent,
            };
            let initial_memo = ReviewSummary {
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
            if let Err(err) = temporal
                .start_review(temporal_task_queue, &input, &initial_memo)
                .await
            {
                if should_delete_snapshot_on_error(&err) {
                    let _ = artifacts.delete_key(&snapshot_key).await;
                }
                return Err(err).with_context(|| format!("start ReviewWorkflow for {review_id}"));
            }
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
            return write_timeout_json(stdout, &review_id);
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
    let review_id = parse_review_id(&args.id)?;
    let timeout = if args.no_wait {
        None
    } else {
        parse_duration(&args.timeout)?
    };
    let file_path = args.file.clone();
    let use_stdin = args.stdin;
    let raw_json = tokio::task::spawn_blocking(move || read_triage_source(file_path, use_stdin))
        .await
        .context("join triage reader")??;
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
        if let Some(waited) = poll_until(&review_id, temporal, timeout, |s| {
            is_human_action_complete(s, false)
        })
        .await?
        {
            state = waited;
        } else {
            return write_timeout_json(stdout, &review_id);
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
    let review_id = parse_review_id(&args.id)?;
    let timeout = parse_duration(&args.timeout)?;
    let result = poll_until(&review_id, temporal, timeout, |s| {
        s.phase == ReviewPhase::AwaitingTriage || is_human_action_complete(s, args.ignore_approved)
    })
    .await?;

    match result {
        Some(state) => writeln!(stdout, "{}", serde_json::to_string_pretty(&state)?)?,
        None => write_timeout_json(stdout, &review_id)?,
    }
    Ok(())
}

async fn run_list(
    args: ListArgs,
    temporal: &ReviewTemporalClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let status_filter = StatusFilter::parse(args.status.as_deref())?;
    let mut rows = temporal
        .list_reviews_with_scope(0, status_filter.list_scope())
        .await?;
    if let Some(proj) = args
        .project
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        rows.retain(|r| r.review.project == proj);
    }
    rows.retain(|r| status_filter.matches(r.review.status));
    if args.limit > 0 {
        rows.truncate(args.limit);
    }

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
    let id = parse_review_id(&args.id)?;
    match temporal.terminate_review(&id, "deleted by cli").await {
        Ok(())
        | Err(TemporalClientError::NotFound(_) | TemporalClientError::AlreadyCompleted(_)) => {}
        Err(err) => return Err(err.into()),
    }
    let deleted = artifacts
        .delete_prefix(&format!("reviews/{id}/"))
        .await
        .with_context(|| format!("delete RustFS objects for review {id}"))?;
    writeln!(stdout, "deleted review {id} ({deleted} snapshot object(s))")?;
    Ok(())
}

fn parse_review_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    validate_review_id(trimmed).map_err(|err| anyhow::anyhow!(err.message))?;
    Ok(trimmed.to_string())
}

fn write_timeout_json(stdout: &mut (dyn Write + Send), review_id: &str) -> Result<()> {
    writeln!(
        stdout,
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "phase": "timeout",
            "review_id": review_id,
        }))?
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusFilter {
    Active,
    All,
    Exact(ReviewStatus),
}

impl StatusFilter {
    fn parse(raw: Option<&str>) -> Result<Self> {
        let normalized = raw
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        match normalized.as_deref() {
            None | Some("active") => Ok(Self::Active),
            Some("all") => Ok(Self::All),
            Some(other) => other.parse::<ReviewStatus>().map(Self::Exact).map_err(|_| {
                anyhow::anyhow!(
                    "invalid --status {other:?}: expected active, open, changes_requested, approved, archived, draft, or all"
                )
            }),
        }
    }

    const fn list_scope(self) -> ReviewListScope {
        match self {
            Self::All | Self::Exact(ReviewStatus::Approved | ReviewStatus::Archived) => {
                ReviewListScope::RunningAndCompleted
            }
            Self::Active
            | Self::Exact(
                ReviewStatus::Open | ReviewStatus::ChangesRequested | ReviewStatus::Draft,
            ) => ReviewListScope::RunningOnly,
        }
    }

    fn matches(self, status: ReviewStatus) -> bool {
        match self {
            Self::All => true,
            Self::Active => status != ReviewStatus::Archived,
            Self::Exact(want) => status == want,
        }
    }
}

const fn should_delete_snapshot_on_error(err: &TemporalClientError) -> bool {
    match err {
        TemporalClientError::InvalidUrl(_)
        | TemporalClientError::InvalidInput(_)
        | TemporalClientError::Payload(_)
        | TemporalClientError::AlreadyExists(_)
        | TemporalClientError::NotFound(_)
        | TemporalClientError::AlreadyCompleted(_)
        | TemporalClientError::Rejected(_) => true,
        TemporalClientError::Rpc(_) => false,
    }
}

fn resolve_model_config(override_model: Option<&str>) -> ReviewModelConfig {
    let Some(model) = override_model.map(str::trim).filter(|v| !v.is_empty()) else {
        return ReviewModelConfig::default();
    };
    ReviewModelConfig {
        planner_model: model.to_string(),
        reviewer_model: model.to_string(),
        synthesizer_model: model.to_string(),
        reasoning_effort: DEFAULT_REASONING_EFFORT.to_string(),
    }
}

fn resolve_revision_design_doc(explicit: &str, inherited: &str) -> String {
    if !explicit.is_empty() {
        explicit.to_string()
    } else {
        inherited.to_string()
    }
}

fn read_triage_source(file_path: Option<String>, use_stdin: bool) -> Result<String> {
    match (file_path.as_deref(), use_stdin) {
        (Some(path), false) => {
            let file = fs::File::open(path).with_context(|| format!("open {path}"))?;
            let mut buf = String::new();
            file.take(MAX_TRIAGE_JSON_BYTES + 1)
                .read_to_string(&mut buf)
                .with_context(|| format!("read {path}"))?;
            if buf.len() as u64 > MAX_TRIAGE_JSON_BYTES {
                bail!("triage JSON {path} exceeds {MAX_TRIAGE_JSON_BYTES} bytes limit");
            }
            Ok(buf)
        }
        (None, true) => {
            let mut buf = String::new();
            io::stdin()
                .take(MAX_TRIAGE_JSON_BYTES + 1)
                .read_to_string(&mut buf)
                .context("read triage JSON from stdin")?;
            if buf.len() as u64 > MAX_TRIAGE_JSON_BYTES {
                bail!("triage JSON from stdin exceeds {MAX_TRIAGE_JSON_BYTES} bytes limit");
            }
            Ok(buf)
        }
        _ => bail!("pass exactly one of --file <path> or --stdin"),
    }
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
        if let Some(dl) = deadline
            && tokio::time::Instant::now() >= dl
        {
            return Ok(None);
        }
        let state = match deadline {
            Some(dl) => tokio::select! {
                biased;
                () = shutdown_signal() => bail!("watch interrupted"),
                () = tokio::time::sleep_until(dl) => return Ok(None),
                res = temporal.get_state(review_id) => res?,
            },
            None => tokio::select! {
                biased;
                () = shutdown_signal() => bail!("watch interrupted"),
                res = temporal.get_state(review_id) => res?,
            },
        };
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
            biased;
            () = shutdown_signal() => bail!("watch interrupted"),
            () = tokio::time::sleep(sleep_dur) => {}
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
            audit.audit.status.as_str(),
            total,
            confirmed,
            approved
        )?;
    }
    Ok(())
}

async fn read_and_scan_optional_file_async(
    path: Option<String>,
    flag_name: &'static str,
) -> Result<String> {
    let Some(raw_path) = path.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) else {
        return Ok(String::new());
    };
    tokio::task::spawn_blocking(move || read_and_scan_file(&raw_path, flag_name))
        .await
        .context("join markdown flag reader")?
}

fn read_and_scan_file(raw_path: &str, flag_name: &str) -> Result<String> {
    let file = fs::File::open(raw_path).with_context(|| format!("open {flag_name} {raw_path}"))?;
    let mut content = String::new();
    file.take((MAX_MARKDOWN_FLAG_BYTES + 1) as u64)
        .read_to_string(&mut content)
        .with_context(|| format!("read {flag_name} {raw_path}"))?;
    if content.len() > MAX_MARKDOWN_FLAG_BYTES {
        bail!("{flag_name} {raw_path} exceeds {MAX_MARKDOWN_FLAG_BYTES} bytes limit");
    }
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

    #[test]
    fn review_helpers_validate_models_ids_status_cleanup_secrets_and_completion() {
        use clap::Parser;

        assert_eq!(resolve_model_config(None), ReviewModelConfig::default());
        let custom = resolve_model_config(Some(" gemini-4-neon-xhigh "));
        assert_eq!(custom.planner_model, "gemini-4-neon-xhigh");
        assert_eq!(custom.reviewer_model, "gemini-4-neon-xhigh");
        assert_eq!(custom.synthesizer_model, "gemini-4-neon-xhigh");

        assert_eq!(resolve_revision_design_doc("", "old doc"), "old doc");
        assert_eq!(resolve_revision_design_doc("new doc", "old doc"), "new doc");

        assert!(!should_delete_snapshot_on_error(&TemporalClientError::Rpc(
            "timeout".to_string()
        )));
        assert!(should_delete_snapshot_on_error(
            &TemporalClientError::Rejected("stale revision".to_string())
        ));
        assert!(should_delete_snapshot_on_error(
            &TemporalClientError::AlreadyExists("dup".to_string())
        ));

        assert_eq!(
            parse_id_list(&["1,2".to_string(), " 3 ".to_string()]).unwrap(),
            vec![1, 2, 3]
        );
        assert!(parse_id_list(&["1,nope".to_string()]).is_err());

        assert_eq!(StatusFilter::parse(None).unwrap(), StatusFilter::Active);
        assert_eq!(
            StatusFilter::Active.list_scope(),
            ReviewListScope::RunningOnly
        );
        assert_eq!(
            StatusFilter::parse(Some("OPEN")).unwrap(),
            StatusFilter::Exact(ReviewStatus::Open)
        );
        assert_eq!(
            StatusFilter::parse(Some("approved")).unwrap().list_scope(),
            ReviewListScope::RunningAndCompleted
        );
        assert_eq!(
            StatusFilter::parse(Some("all")).unwrap().list_scope(),
            ReviewListScope::RunningAndCompleted
        );
        assert!(StatusFilter::parse(Some("bogus")).is_err());

        let fake_tok = format!("{}{}", "ghp_", "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890");
        assert!(scan_inline_text(Some(&fake_tok), "--summary").is_err());
        assert_eq!(
            scan_inline_text(Some("clean note"), "--step-summary").unwrap(),
            "clean note"
        );

        let tmp = tempfile::TempDir::new().unwrap();
        let secret_file = tmp.path().join("design.md");
        fs::write(&secret_file, format!("key={fake_tok}\n")).unwrap();
        assert!(
            read_and_scan_file(secret_file.to_str().unwrap(), "--design-doc")
                .unwrap_err()
                .to_string()
                .contains("secret detected")
        );

        let oversized_file = tmp.path().join("huge.md");
        fs::write(&oversized_file, vec![b'a'; MAX_MARKDOWN_FLAG_BYTES + 1]).unwrap();
        assert!(
            read_and_scan_file(oversized_file.to_str().unwrap(), "--design-doc")
                .unwrap_err()
                .to_string()
                .contains("exceeds")
        );

        #[derive(Parser)]
        struct TestPushCli {
            #[command(flatten)]
            push: PushArgs,
        }
        assert!(
            TestPushCli::try_parse_from(["test", "--summary", "a", "--summary-file", "b.md"])
                .is_err()
        );

        let mut state = ReviewWorkflowState {
            phase: ReviewPhase::Approved,
            detail: krakozhia_protocol::review::ReviewDetail {
                review: Review::default(),
                revisions: Vec::new(),
                revision: krakozhia_protocol::review::ReviewRevision {
                    review_id: String::new(),
                    revision: 1,
                    base_sha: String::new(),
                    head_sha: String::new(),
                    summary_md: String::new(),
                    step_summary_md: String::new(),
                    tests: Vec::new(),
                    snapshot_origin: krakozhia_protocol::review::SnapshotOrigin::Commit,
                    status: RevisionStatus::Ready,
                    source_agent: String::new(),
                    created_at: Utc::now(),
                },
                latest_audit: None,
            },
        };
        assert!(is_human_action_complete(&state, false));
        assert!(!is_human_action_complete(&state, true));
        state.phase = ReviewPhase::AwaitingHuman;
        state.detail.review.status = ReviewStatus::ChangesRequested;
        assert!(is_human_action_complete(&state, true));
    }
}
