//! Review polling, `watch` subcommand, transient RPC retry backoff, and signal handling.

use std::io::Write;
use std::time::Duration;

use anyhow::{Result, bail};
use krakozhia_protocol::review::ReviewStatus;
use krakozhia_protocol::temporal::{ReviewPhase, ReviewWorkflowState};
use krakozhia_protocol::temporal_client::{ReviewTemporalClient, TemporalClientError};

use super::duration::parse_duration;
use super::{WatchArgs, parse_review_id};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(15);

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

fn is_retryable_poll_error(err: &TemporalClientError) -> bool {
    matches!(err, TemporalClientError::Rpc(_))
}

fn next_retry_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(MAX_RETRY_BACKOFF)
}

pub(super) async fn poll_until(
    review_id: &str,
    temporal: &ReviewTemporalClient,
    timeout: Option<Duration>,
    mut predicate: impl FnMut(&ReviewWorkflowState) -> bool,
) -> Result<Option<ReviewWorkflowState>> {
    let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
    let mut retry_backoff = POLL_INTERVAL;
    loop {
        if let Some(dl) = deadline
            && tokio::time::Instant::now() >= dl
        {
            return Ok(None);
        }
        let state_res = match deadline {
            Some(dl) => tokio::select! {
                biased;
                () = shutdown_signal() => bail!("watch interrupted"),
                () = tokio::time::sleep_until(dl) => return Ok(None),
                res = temporal.get_state(review_id) => res,
            },
            None => tokio::select! {
                biased;
                () = shutdown_signal() => bail!("watch interrupted"),
                res = temporal.get_state(review_id) => res,
            },
        };
        let sleep_base = match state_res {
            Ok(state) => {
                retry_backoff = POLL_INTERVAL;
                if predicate(&state) {
                    return Ok(Some(state));
                }
                POLL_INTERVAL
            }
            Err(err) if is_retryable_poll_error(&err) => {
                let wait = retry_backoff;
                retry_backoff = next_retry_backoff(retry_backoff);
                wait
            }
            Err(err) => return Err(err.into()),
        };

        let sleep_dur = match deadline {
            Some(dl) => {
                let now = tokio::time::Instant::now();
                if now >= dl {
                    return Ok(None);
                }
                sleep_base.min(dl - now)
            }
            None => sleep_base,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_and_error_classification_follow_schedule() {
        assert!(is_retryable_poll_error(&TemporalClientError::Rpc(
            "connection reset".to_string()
        )));
        assert!(!is_retryable_poll_error(&TemporalClientError::NotFound(
            "review-1".to_string()
        )));
        assert!(!is_retryable_poll_error(
            &TemporalClientError::InvalidInput("bad".to_string())
        ));

        let d1 = POLL_INTERVAL;
        let d2 = next_retry_backoff(d1);
        let d3 = next_retry_backoff(d2);
        let d4 = next_retry_backoff(d3);
        let d5 = next_retry_backoff(d4);
        assert_eq!(d1, Duration::from_secs(2));
        assert_eq!(d2, Duration::from_secs(4));
        assert_eq!(d3, Duration::from_secs(8));
        assert_eq!(d4, Duration::from_secs(15));
        assert_eq!(d5, Duration::from_secs(15));
    }
}
