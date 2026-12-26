//! Review subcommands (`push`, `triage`, `watch`, `list`) over Temporal gRPC and RustFS.

mod duration;
mod push;
mod watch;

use std::fs;
use std::io::{self, Read, Write};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use krakozhia_artifacts::ArtifactStore;
use krakozhia_protocol::audit::TriageDecisionInput;
use krakozhia_protocol::error::validate_review_id;
use krakozhia_protocol::finding::{ReviewFindingHumanDecision, ReviewFindingTriageStatus};
use krakozhia_protocol::review::ReviewStatus;
use krakozhia_protocol::temporal::{ReviewWorkflowState, SubmitTriageInput};
use krakozhia_protocol::temporal_client::{ReviewListScope, ReviewTemporalClient};
use serde::Deserialize;

use self::duration::parse_duration;
use self::push::run_push;
use self::watch::{is_human_action_complete, poll_until, run_watch, write_timeout_json};
use crate::non_empty;

const MAX_TRIAGE_JSON_BYTES: usize = 4 << 20;

#[derive(Debug, Subcommand)]
pub(crate) enum ReviewCommand {
    /// Pack a full-repo snapshot, upload to RustFS, start or update ReviewWorkflow, and wait.
    Push(Box<PushArgs>),
    /// Submit verified main-agent triage verdicts and wait for the human decision.
    Triage(TriageArgs),
    /// Wait for the next actionable workflow phase or status change.
    Watch(WatchArgs),
    /// List code reviews from Temporal Visibility memos.
    List(ListArgs),
}

#[derive(Debug, Args)]
pub(crate) struct PushArgs {
    /// Existing review ID to push revision N+1 into.
    #[arg(long)]
    pub(super) review: Option<String>,
    /// Project slug override (defaults to canonical repository name).
    #[arg(long)]
    pub(super) project: Option<String>,
    /// Base branch or ref (defaults to origin/HEAD, main, or master).
    #[arg(long)]
    pub(super) base: Option<String>,
    /// Explicit git revision range `<base>..<head>`.
    #[arg(long)]
    pub(super) range: Option<String>,
    /// Include staged, unstaged, and untracked non-ignored changes against base.
    #[arg(long)]
    pub(super) working_tree: bool,
    /// Review title override.
    #[arg(long)]
    pub(super) title: Option<String>,
    /// Inline Markdown summary for the revision.
    #[arg(long, conflicts_with = "summary_file")]
    pub(super) summary: Option<String>,
    /// Local Markdown file containing the revision summary.
    #[arg(long = "summary-file")]
    pub(super) summary_file: Option<String>,
    /// Concise Markdown summary of changes in this revision step.
    #[arg(long = "step-summary")]
    pub(super) step_summary: Option<String>,
    /// Optional model override for all review steps (defaults to gemini-4-neon-high).
    #[arg(long)]
    pub(super) model: Option<String>,
    /// Finding IDs marked fixed by this revision (repeatable or comma-separated).
    #[arg(long = "fixed")]
    pub(super) fixed: Vec<String>,
    /// Return immediately without waiting for audit completion.
    #[arg(long = "no-wait")]
    pub(super) no_wait: bool,
    /// Maximum wait duration before timing out (`0` waits indefinitely).
    #[arg(long, default_value = "30m")]
    pub(super) timeout: String,
    /// Print output as indented JSON.
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct TriageArgs {
    /// Review identifier.
    id: String,
    /// Target audit ID (defaults to latest audit from workflow state).
    #[arg(long = "audit-id")]
    audit_id: Option<String>,
    /// Path to JSON file containing `{ "summary_md": "...", "decisions": [...] }`.
    #[arg(long)]
    file: Option<String>,
    /// Read triage JSON from stdin.
    #[arg(long)]
    stdin: bool,
    /// Return immediately without waiting for human action.
    #[arg(long = "no-wait")]
    no_wait: bool,
    /// Maximum wait duration before timing out (`0` waits indefinitely).
    #[arg(long, default_value = "30m")]
    timeout: String,
    /// Print output as indented JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct WatchArgs {
    /// Review identifier to watch.
    pub(super) id: String,
    /// Maximum wait duration before emitting timeout JSON (`0` waits indefinitely).
    #[arg(long, default_value = "30m")]
    pub(super) timeout: String,
    /// Keep watching when the review is already approved.
    #[arg(long = "ignore-approved")]
    pub(super) ignore_approved: bool,
}

#[derive(Debug, Args)]
pub(crate) struct ListArgs {
    /// Filter to project slug.
    #[arg(long)]
    project: Option<String>,
    /// Filter by status: active (default), open, changes_requested, approved, or all.
    #[arg(long)]
    status: Option<String>,
    /// Maximum number of reviews to fetch from Temporal.
    #[arg(short = 'k', long, default_value_t = 50)]
    limit: usize,
    /// Print output as indented JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Deserialize)]
struct TriageFilePayload {
    #[serde(default)]
    summary_md: String,
    #[serde(default)]
    decisions: Vec<TriageDecisionInput>,
}

pub(crate) async fn execute(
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
    }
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
    let file_path = args.file;
    let use_stdin = args.stdin;
    let raw_json = tokio::task::spawn_blocking(move || read_triage_source(file_path, use_stdin))
        .await
        .context("join triage reader")??;
    let payload: TriageFilePayload =
        serde_json::from_str(&raw_json).context("parse triage JSON payload")?;
    let audit_id = match non_empty(args.audit_id.as_deref()) {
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
        let Some(waited) = poll_until(&review_id, temporal, timeout, |s| {
            is_human_action_complete(s, false)
        })
        .await?
        else {
            return write_timeout_json(stdout, &review_id);
        };
        state = waited;
    }

    write_state_output(stdout, &state, args.json)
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
    if let Some(proj) = non_empty(args.project.as_deref()) {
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

pub(super) fn parse_review_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    validate_review_id(trimmed)?;
    Ok(trimmed.to_string())
}

pub(super) fn read_bounded_utf8(reader: impl Read, limit: usize, label: &str) -> Result<String> {
    let mut buf = String::new();
    reader
        .take((limit + 1) as u64)
        .read_to_string(&mut buf)
        .with_context(|| format!("read {label}"))?;
    if buf.len() > limit {
        bail!("{label} exceeds {limit} bytes limit");
    }
    Ok(buf)
}

fn read_triage_source(file_path: Option<String>, use_stdin: bool) -> Result<String> {
    match (file_path.as_deref(), use_stdin) {
        (Some(path), false) => {
            let file = fs::File::open(path).with_context(|| format!("open {path}"))?;
            read_bounded_utf8(file, MAX_TRIAGE_JSON_BYTES, &format!("triage JSON {path}"))
        }
        (None, true) => {
            read_bounded_utf8(io::stdin(), MAX_TRIAGE_JSON_BYTES, "triage JSON from stdin")
        }
        _ => bail!("pass exactly one of --file <path> or --stdin"),
    }
}

pub(super) fn write_state_output(
    stdout: &mut (dyn Write + Send),
    state: &ReviewWorkflowState,
    json: bool,
) -> Result<()> {
    if json {
        writeln!(stdout, "{}", serde_json::to_string_pretty(state)?)?;
        return Ok(());
    }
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
        let mut total = 0usize;
        let mut confirmed = 0usize;
        let mut approved = 0usize;
        for finding in audit
            .findings
            .iter()
            .filter(|f| f.duplicate_of_id.is_none())
        {
            total += 1;
            if finding.triage_status == ReviewFindingTriageStatus::Confirmed {
                confirmed += 1;
            }
            if finding.human_decision == ReviewFindingHumanDecision::Approved {
                approved += 1;
            }
        }
        writeln!(
            stdout,
            "Audit ID: {} ({})\nFindings: {} primary ({} confirmed, {} approved)",
            audit.audit.id,
            audit.audit.status.as_str(),
            total,
            confirmed,
            approved
        )?;
        if !audit.audit.error_message.trim().is_empty() {
            writeln!(stdout, "Error: {}", audit.audit.error_message.trim())?;
        }
    }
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
        let normalized = non_empty(raw).map(str::to_ascii_lowercase);
        match normalized.as_deref() {
            None | Some("active") => Ok(Self::Active),
            Some("all") => Ok(Self::All),
            Some(other) => other.parse::<ReviewStatus>().map(Self::Exact).map_err(|_| {
                anyhow::anyhow!(
                    "invalid --status {other:?}: expected active, open, changes_requested, approved, or all"
                )
            }),
        }
    }

    const fn list_scope(self) -> ReviewListScope {
        match self {
            Self::All => ReviewListScope::RunningAndCompleted,
            Self::Exact(status) if status.is_closed() => ReviewListScope::CompletedOnly,
            Self::Active | Self::Exact(_) => ReviewListScope::RunningOnly,
        }
    }

    fn matches(self, status: ReviewStatus) -> bool {
        match self {
            Self::All => true,
            Self::Active => !status.is_closed(),
            Self::Exact(want) => status == want,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use krakozhia_protocol::audit::ReviewModelConfig;
    use krakozhia_protocol::temporal::ReviewPhase;
    use krakozhia_protocol::temporal_client::TemporalClientError;

    use super::push::{
        MAX_MARKDOWN_FLAG_BYTES, parse_id_list, read_markdown_file, resolve_model_config,
        should_delete_snapshot_on_error,
    };
    use super::*;

    #[test]
    fn review_helpers_validate_models_ids_status_cleanup_and_completion() {
        assert_eq!(resolve_model_config(None), ReviewModelConfig::default());
        let custom = resolve_model_config(Some(" gemini-4-neon-xhigh "));
        assert_eq!(custom.planner_model, "gemini-4-neon-xhigh");
        assert_eq!(custom.reviewer_model, "gemini-4-neon-xhigh");
        assert_eq!(custom.synthesizer_model, "gemini-4-neon-xhigh");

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
        assert!(StatusFilter::Active.matches(ReviewStatus::Open));
        assert!(StatusFilter::Active.matches(ReviewStatus::ChangesRequested));
        assert!(!StatusFilter::Active.matches(ReviewStatus::Approved));
        assert_eq!(
            StatusFilter::parse(Some("OPEN")).unwrap(),
            StatusFilter::Exact(ReviewStatus::Open)
        );
        assert_eq!(
            StatusFilter::parse(Some("approved")).unwrap().list_scope(),
            ReviewListScope::CompletedOnly
        );
        assert_eq!(
            StatusFilter::parse(Some("all")).unwrap().list_scope(),
            ReviewListScope::RunningAndCompleted
        );
        assert!(StatusFilter::parse(Some("archived")).is_err());
        assert!(StatusFilter::parse(Some("draft")).is_err());
        assert!(StatusFilter::parse(Some("bogus")).is_err());

        let tmp = tempfile::TempDir::new().unwrap();
        let oversized_file = tmp.path().join("huge.md");
        fs::write(&oversized_file, vec![b'a'; MAX_MARKDOWN_FLAG_BYTES + 1]).unwrap();
        assert!(
            read_markdown_file(oversized_file.to_str().unwrap(), "--summary-file")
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
            ..Default::default()
        };
        assert!(is_human_action_complete(&state, false));
        assert!(!is_human_action_complete(&state, true));
        state.phase = ReviewPhase::AwaitingHuman;
        state.detail.review.status = ReviewStatus::ChangesRequested;
        assert!(is_human_action_complete(&state, true));
    }
}
