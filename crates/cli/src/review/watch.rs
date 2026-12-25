//! Review polling, `watch` subcommand, and graceful signal handling.

use std::io::Write;
use std::time::Duration;

use anyhow::{Result, bail};
use krakozhia_protocol::review::ReviewStatus;
use krakozhia_protocol::temporal::{ReviewPhase, ReviewWorkflowState};
use krakozhia_protocol::temporal_client::ReviewTemporalClient;

use super::duration::parse_duration;
use super::{WatchArgs, parse_review_id};

const POLL_INTERVAL: Duration = Duration::from_secs(2);

pub(super) async fn run_watch(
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

pub(super) fn write_timeout_json(stdout: &mut (dyn Write + Send), review_id: &str) -> Result<()> {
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

pub(super) fn is_human_action_complete(state: &ReviewWorkflowState, ignore_approved: bool) -> bool {
    matches!(
        state.phase,
        ReviewPhase::FixesApproved | ReviewPhase::Archived | ReviewPhase::Failed
    ) || (state.phase == ReviewPhase::Approved && !ignore_approved)
        || state.detail.review.status == ReviewStatus::ChangesRequested
}

pub(super) async fn poll_until(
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
