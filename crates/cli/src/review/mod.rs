//! Review subcommands (`push`, `dispute`, `watch`, `list`) over Temporal gRPC and RustFS.

mod duration;
mod push;
mod watch;

use std::fs;
use std::io::{self, Read, Write};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use krakozhia_artifacts::ArtifactStore;
use krakozhia_protocol::audit::{DisputeDecisionInput, ReviewDepth};
use krakozhia_protocol::error::validate_review_id;
use krakozhia_protocol::finding::{FindingVerificationStatus, ReviewFindingHumanDecision};
use krakozhia_protocol::review::ReviewStatus;
use krakozhia_protocol::temporal::{ReviewWorkflowState, SubmitDisputeInput};
use krakozhia_protocol::temporal_client::{ReviewListScope, ReviewTemporalClient};
use serde::Deserialize;

use self::duration::parse_duration;
use self::push::run_push;
use self::watch::{is_human_action_complete, poll_until, run_watch, write_timeout_json};
use crate::non_empty;

const MAX_DISPUTE_JSON_BYTES: usize = 4 << 20;

fn parse_review_depth(raw: &str) -> Result<ReviewDepth, String> {
    raw.parse::<ReviewDepth>()
        .map_err(|_| format!("invalid --depth {raw:?}: expected quick, standard, or deep"))
}

#[derive(Debug, Subcommand)]
pub(crate) enum ReviewCommand {
    /// Pack a full-repo snapshot, upload to RustFS, start or update ReviewWorkflow, and wait.
    Push(Box<PushArgs>),
    /// Submit proof disputing one or more Fix Queue findings and wait for human decision.
    Dispute(DisputeArgs),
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
    /// Review depth: quick (single general pass), standard (default, up to 4 specialists), or deep (all 5).
    #[arg(long, value_parser = parse_review_depth)]
    pub(super) depth: Option<ReviewDepth>,
    /// Force a full-branch audit instead of delta mode on revision 2+.
    #[arg(long)]
    pub(super) full: bool,
    /// Optional model override for all review stages (defaults to gemini-4-neon-high).
    #[arg(long)]
    pub(super) model: Option<String>,
    /// Optional model override for the Stage 2 deduplicator.
    #[arg(long = "deduplicator-model")]
    pub(super) deduplicator_model: Option<String>,
    /// Optional model override for Stage 3 adversarial verifiers.
    #[arg(long = "verifier-model")]
    pub(super) verifier_model: Option<String>,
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
pub(crate) struct DisputeArgs {
    /// Review identifier.
    id: String,
    /// Target audit ID (defaults to latest audit from workflow state).
    #[arg(long = "audit-id")]
    audit_id: Option<String>,
    /// Finding ID to dispute (repeatable, paired one-to-one with --note).
    #[arg(long = "finding")]
    findings: Vec<i64>,
    /// Proof note explaining why the disputed finding is a false positive.
    #[arg(long = "note")]
    notes: Vec<String>,
    /// Path to JSON file containing `{ "disputes": [{ "finding_id": 1, "note": "..." }] }`.
    #[arg(long)]
    file: Option<String>,
    /// Read dispute JSON from stdin.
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
struct DisputeFilePayload {
    #[serde(default)]
    disputes: Vec<DisputeDecisionInput>,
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
        ReviewCommand::Dispute(args) => run_dispute(args, temporal, stdout).await,
        ReviewCommand::Watch(args) => run_watch(args, temporal, stdout).await,
        ReviewCommand::List(args) => run_list(args, temporal, stdout).await,
    }
}

async fn run_dispute(
    args: DisputeArgs,
    temporal: &ReviewTemporalClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let review_id = parse_review_id(&args.id)?;
    let timeout = if args.no_wait {
        None
    } else {
        parse_duration(&args.timeout)?
    };
    let disputes = resolve_disputes(args.findings, args.notes, args.file, args.stdin).await?;
    let audit_id = match non_empty(args.audit_id.as_deref()) {
        Some(id) => id.to_string(),
        None => {
            let current = temporal.get_state(&review_id).await?;
            current
                .detail
                .latest_audit
                .map(|a| a.audit.id)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| anyhow::anyhow!("review {review_id} has no audit to dispute"))?
        }
    };

    let input = SubmitDisputeInput { audit_id, disputes };
    let mut state = temporal
        .submit_dispute(&review_id, &input)
        .await
        .with_context(|| format!("submit dispute for {review_id}"))?;

    if !args.no_wait {
        let Some(waited) = poll_until(&review_id, temporal, timeout, |s| {
            s.phase != krakozhia_protocol::temporal::ReviewPhase::AwaitingHuman
                && is_human_action_complete(s, false)
        })
        .await?
        else {
            return write_timeout_json(stdout, &review_id);
        };
        state = waited;
    }

    write_state_output(stdout, &state, args.json)
}

async fn resolve_disputes(
    findings: Vec<i64>,
    notes: Vec<String>,
    file_path: Option<String>,
    use_stdin: bool,
) -> Result<Vec<DisputeDecisionInput>> {
    let has_inline = !findings.is_empty() || !notes.is_empty();
    let has_file = file_path.is_some();
    let mode_count = usize::from(has_inline) + usize::from(has_file) + usize::from(use_stdin);
    if mode_count != 1 {
        bail!("pass exactly one of --finding/--note pairs, --file <path>, or --stdin");
    }

    let disputes = if has_inline {
        if findings.is_empty() || findings.len() != notes.len() {
            bail!("each --finding must have a matching --note");
        }
        findings
            .into_iter()
            .zip(notes)
            .map(|(finding_id, note)| DisputeDecisionInput { finding_id, note })
            .collect()
    } else {
        let raw_json =
            tokio::task::spawn_blocking(move || read_dispute_source(file_path, use_stdin))
                .await
                .context("join dispute reader")??;
        let payload: DisputeFilePayload =
            serde_json::from_str(&raw_json).context("parse dispute JSON payload")?;
        payload.disputes
    };

    if disputes.is_empty() {
        bail!("dispute payload must contain at least one finding");
    }
    for item in &disputes {
        if item.finding_id <= 0 {
            bail!("invalid finding_id {}", item.finding_id);
        }
        if item.note.trim().is_empty() {
            bail!(
                "dispute note must not be empty for finding {}",
                item.finding_id
            );
        }
    }
    Ok(disputes)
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

fn read_dispute_source(file_path: Option<String>, use_stdin: bool) -> Result<String> {
    match (file_path.as_deref(), use_stdin) {
        (Some(path), false) => {
            let file = fs::File::open(path).with_context(|| format!("open {path}"))?;
            read_bounded_utf8(
                file,
                MAX_DISPUTE_JSON_BYTES,
                &format!("dispute JSON {path}"),
            )
        }
        (None, true) => read_bounded_utf8(
            io::stdin(),
            MAX_DISPUTE_JSON_BYTES,
            "dispute JSON from stdin",
        ),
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
        "Review ID: {}\nProject: {}\nRevision: {}\nDepth: {}\nStatus: {}\nPhase: {}",
        state.detail.review.id,
        state.detail.review.project,
        state.detail.review.current_revision,
        state.detail.review.depth.as_str(),
        state.detail.review.status.as_str(),
        state.phase.as_str()
    )?;
    if let Some(audit) = &state.detail.latest_audit {
        let mut total = 0usize;
        let mut verified = 0usize;
        let mut unverified = 0usize;
        let mut disputed = 0usize;
        let mut dismissed = 0usize;
        let mut approved = 0usize;
        for finding in audit
            .findings
            .iter()
            .filter(|f| f.duplicate_of_id.is_none())
        {
            total += 1;
            match finding.verification_status {
                FindingVerificationStatus::Verified => verified += 1,
                FindingVerificationStatus::Unverified => unverified += 1,
                FindingVerificationStatus::Disputed => disputed += 1,
                FindingVerificationStatus::VerifierDismissed
                | FindingVerificationStatus::HumanDismissed => dismissed += 1,
                FindingVerificationStatus::Pending => {}
            }
            if finding.human_decision == ReviewFindingHumanDecision::Approved {
                approved += 1;
            }
        }
        writeln!(
            stdout,
            "Audit ID: {} ({})\nFindings: {} primary ({} verified, {} unverified, {} disputed, {} dismissed, {} approved)",
            audit.audit.id,
            audit.audit.status.as_str(),
            total,
            verified,
            unverified,
            disputed,
            dismissed,
            approved
        )?;
        if !audit.audit.error_message.trim().is_empty() {
            writeln!(stdout, "Error: {}", audit.audit.error_message.trim())?;
        }
    }
    for warning in &state.warnings {
        writeln!(stdout, "Warning: {warning}")?;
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
    use krakozhia_protocol::temporal::ReviewPhase;
    use krakozhia_protocol::temporal_client::TemporalClientError;

    use super::push::{
        MAX_MARKDOWN_FLAG_BYTES, parse_id_list, read_markdown_file, resolve_model_config,
        should_delete_snapshot_on_error,
    };
    use super::*;

    #[test]
    fn review_helpers_validate_models_depth_disputes_ids_status_cleanup_and_completion() {
        assert_eq!(resolve_model_config(None, None, None, None), None);
        let custom = resolve_model_config(
            None,
            Some(" gemini-4-neon-xhigh "),
            Some(" gemini-3-flash "),
            Some(" gemini-4-neon-high "),
        )
        .unwrap();
        assert_eq!(custom.planner_model, "gemini-4-neon-xhigh");
        assert_eq!(custom.reviewer_model, "gemini-4-neon-xhigh");
        assert_eq!(custom.deduplicator_model, "gemini-3-flash");
        assert_eq!(custom.verifier_model, "gemini-4-neon-high");

        // Revision 2+ partial stage override preserves existing Rev 1 stage models.
        let rev2_override =
            resolve_model_config(Some(&custom), None, None, Some("gemini-4-neon-xhigh")).unwrap();
        assert_eq!(rev2_override.planner_model, "gemini-4-neon-xhigh");
        assert_eq!(rev2_override.reviewer_model, "gemini-4-neon-xhigh");
        assert_eq!(rev2_override.deduplicator_model, "gemini-3-flash");
        assert_eq!(rev2_override.verifier_model, "gemini-4-neon-xhigh");

        assert_eq!(parse_review_depth("quick").unwrap(), ReviewDepth::Quick);
        assert_eq!(
            parse_review_depth("standard").unwrap(),
            ReviewDepth::Standard
        );
        assert_eq!(parse_review_depth("deep").unwrap(), ReviewDepth::Deep);
        assert!(parse_review_depth("ultra").is_err());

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
        let parsed = TestPushCli::try_parse_from([
            "test",
            "--depth",
            "deep",
            "--full",
            "--review",
            "rev-1",
            "--verifier-model",
            "gemini-4-neon-xhigh",
        ])
        .unwrap();
        assert_eq!(parsed.push.depth, Some(ReviewDepth::Deep));
        assert!(parsed.push.full);
        assert_eq!(
            parsed.push.verifier_model.as_deref(),
            Some("gemini-4-neon-xhigh")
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

    #[tokio::test]
    async fn resolve_disputes_validates_inline_and_file_modes() {
        let inline = resolve_disputes(
            vec![3],
            vec!["Verified by unit test".to_string()],
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(inline.len(), 1);
        assert_eq!(inline[0].finding_id, 3);

        assert!(
            resolve_disputes(vec![3], vec![], None, false)
                .await
                .is_err()
        );
        assert!(
            resolve_disputes(vec![3], vec![" ".to_string()], None, false)
                .await
                .is_err()
        );
        assert!(resolve_disputes(vec![], vec![], None, false).await.is_err());

        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("disputes.json");
        fs::write(
            &file,
            r#"{"disputes":[{"finding_id":7,"note":"Lock dropped before await"}]}"#,
        )
        .unwrap();
        let from_file = resolve_disputes(
            vec![],
            vec![],
            Some(file.to_string_lossy().into_owned()),
            false,
        )
        .await
        .unwrap();
        assert_eq!(from_file.len(), 1);
        assert_eq!(from_file[0].finding_id, 7);

        let warned = ReviewWorkflowState {
            warnings: vec![
                "KB sync skipped: payload 1.60 MiB exceeds 1.50 MiB gate. Move KB sync to RustFS."
                    .to_string(),
            ],
            ..Default::default()
        };
        let mut text_out = Vec::new();
        write_state_output(&mut text_out, &warned, false).unwrap();
        let rendered = String::from_utf8(text_out).unwrap();
        assert!(rendered.contains("Warning: KB sync skipped: payload 1.60 MiB exceeds 1.50 MiB"));
    }
}
