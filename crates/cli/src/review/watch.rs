//! Review polling, `watch` subcommand, transient RPC retry backoff, and signal handling.

use std::io::Write;
use std::time::Duration;

use anyhow::{Result, bail};
use krakozhia_protocol::temporal::{ReviewPhase, ReviewWorkflowState};
use krakozhia_protocol::temporal_client::{ReviewTemporalClient, TemporalClientError};

use super::{WatchArgs, parse_review_id};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(15);

pub(crate) async fn run_watch(
    args: WatchArgs,
    temporal: &ReviewTemporalClient,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let review_id = parse_review_id(&args.id)?;
    let state = poll_until(&review_id, temporal, is_actionable_for_agent).await?;
    writeln!(stdout, "{}", serde_json::to_string_pretty(&state)?)?;
    Ok(())
}

pub(super) fn is_actionable_for_agent(state: &ReviewWorkflowState) -> bool {
    matches!(
        state.phase,
        ReviewPhase::FixesApproved | ReviewPhase::Approved | ReviewPhase::Failed
    )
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
    mut predicate: impl FnMut(&ReviewWorkflowState) -> bool,
) -> Result<ReviewWorkflowState> {
    let mut retry_backoff = POLL_INTERVAL;
    loop {
        let state_res = tokio::select! {
            biased;
            () = shutdown_signal() => bail!("watch interrupted"),
            res = temporal.get_state(review_id) => res,
        };
        let sleep_dur = match state_res {
            Ok(state) => {
                retry_backoff = POLL_INTERVAL;
                if predicate(&state) {
                    return Ok(state);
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
    let Ok(mut sigterm) = signal(SignalKind::terminate()) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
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
    fn actionable_phases_and_retry_backoff_match_contract() {
        let cases = [
            (ReviewPhase::Reviewing, false),
            (ReviewPhase::AwaitingHuman, false),
            (ReviewPhase::FixesApproved, true),
            (ReviewPhase::Approved, true),
            (ReviewPhase::Failed, true),
        ];
        for (phase, expected) in cases {
            let state = ReviewWorkflowState {
                phase,
                ..Default::default()
            };
            assert_eq!(is_actionable_for_agent(&state), expected, "{phase}");
        }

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
