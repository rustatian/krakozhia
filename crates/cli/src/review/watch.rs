//! Review polling, `watch` subcommand, transient RPC retry backoff, and signal handling.

use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use krakozhia_protocol::temporal::{ReviewPhase, ReviewWorkflowState};
use krakozhia_protocol::temporal_client::{ReviewTemporalClient, TemporalClientError};

use super::{WatchArgs, parse_review_id};

const POLL_INTERVAL_REVIEWING: Duration = Duration::from_secs(5);
const POLL_INTERVAL_AWAITING_HUMAN: Duration = Duration::from_secs(15);
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(2);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(15);
const MAX_CONSECUTIVE_RPC_ERRORS: u32 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollErrorAction {
    Retry { wait: Duration, log_warning: bool },
    Fail,
}

pub(crate) async fn run_watch(
    args: WatchArgs,
    temporal: &ReviewTemporalClient,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> Result<()> {
    let review_id = parse_review_id(&args.id)?;
    let state = poll_until_actionable(&review_id, temporal, stderr).await?;
    writeln!(stdout, "{}", serde_json::to_string_pretty(&state)?)?;
    Ok(())
}

fn is_actionable_for_agent(state: &ReviewWorkflowState) -> bool {
    matches!(
        state.phase,
        ReviewPhase::FixesApproved | ReviewPhase::Approved | ReviewPhase::Failed
    )
}

const fn poll_interval_for_phase(phase: ReviewPhase) -> Duration {
    match phase {
        ReviewPhase::AwaitingHuman => POLL_INTERVAL_AWAITING_HUMAN,
        ReviewPhase::Reviewing
        | ReviewPhase::FixesApproved
        | ReviewPhase::Approved
        | ReviewPhase::Failed => POLL_INTERVAL_REVIEWING,
    }
}

fn is_retryable_poll_error(err: &TemporalClientError) -> bool {
    matches!(err, TemporalClientError::Rpc(_))
}

fn next_retry_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(MAX_RETRY_BACKOFF)
}

fn classify_poll_error(
    err: &TemporalClientError,
    consecutive_rpc_errors: u32,
    retry_backoff: Duration,
) -> PollErrorAction {
    if !is_retryable_poll_error(err) || consecutive_rpc_errors >= MAX_CONSECUTIVE_RPC_ERRORS {
        return PollErrorAction::Fail;
    }
    let log_warning = consecutive_rpc_errors == 1 || consecutive_rpc_errors.is_multiple_of(10);
    PollErrorAction::Retry {
        wait: retry_backoff,
        log_warning,
    }
}

pub(super) async fn poll_until_actionable(
    review_id: &str,
    temporal: &ReviewTemporalClient,
    stderr: &mut (dyn Write + Send),
) -> Result<ReviewWorkflowState> {
    let mut retry_backoff = INITIAL_RETRY_BACKOFF;
    let mut consecutive_rpc_errors = 0u32;
    loop {
        let state_res = tokio::select! {
            biased;
            () = shutdown_signal() => bail!("watch interrupted"),
            res = temporal.get_state(review_id) => res,
        };
        let sleep_dur = match state_res {
            Ok(state) => {
                retry_backoff = INITIAL_RETRY_BACKOFF;
                consecutive_rpc_errors = 0;
                if is_actionable_for_agent(&state) {
                    return Ok(state);
                }
                poll_interval_for_phase(state.phase)
            }
            Err(err) => {
                consecutive_rpc_errors = consecutive_rpc_errors.saturating_add(1);
                match classify_poll_error(&err, consecutive_rpc_errors, retry_backoff) {
                    PollErrorAction::Retry { wait, log_warning } => {
                        if log_warning {
                            writeln!(
                                stderr,
                                "warning: poll {review_id} failed ({consecutive_rpc_errors}/{MAX_CONSECUTIVE_RPC_ERRORS}), retrying in {}s: {err}",
                                wait.as_secs()
                            )?;
                            stderr.flush()?;
                        }
                        retry_backoff = next_retry_backoff(retry_backoff);
                        wait
                    }
                    PollErrorAction::Fail if is_retryable_poll_error(&err) => {
                        return Err(err).with_context(|| {
                            format!(
                                "poll {review_id} failed after {consecutive_rpc_errors} consecutive RPC errors"
                            )
                        });
                    }
                    PollErrorAction::Fail => return Err(err.into()),
                }
            }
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
    fn actionable_phases_poll_intervals_and_retry_classification_match_contract() {
        let cases = [
            (ReviewPhase::Reviewing, false, POLL_INTERVAL_REVIEWING),
            (
                ReviewPhase::AwaitingHuman,
                false,
                POLL_INTERVAL_AWAITING_HUMAN,
            ),
            (ReviewPhase::FixesApproved, true, POLL_INTERVAL_REVIEWING),
            (ReviewPhase::Approved, true, POLL_INTERVAL_REVIEWING),
            (ReviewPhase::Failed, true, POLL_INTERVAL_REVIEWING),
        ];
        for (phase, expected_actionable, expected_interval) in cases {
            let state = ReviewWorkflowState {
                phase,
                ..Default::default()
            };
            assert_eq!(
                is_actionable_for_agent(&state),
                expected_actionable,
                "{phase}"
            );
            assert_eq!(poll_interval_for_phase(phase), expected_interval, "{phase}");
        }

        let rpc_err = TemporalClientError::Rpc("connection reset".to_string());
        let rejected_err = TemporalClientError::Rejected("query rejected".to_string());
        let completed_err = TemporalClientError::AlreadyCompleted("review-1".to_string());
        assert!(is_retryable_poll_error(&rpc_err));
        assert!(!is_retryable_poll_error(&rejected_err));
        assert!(!is_retryable_poll_error(&completed_err));
        assert!(!is_retryable_poll_error(&TemporalClientError::NotFound(
            "review-1".to_string()
        )));
        assert!(!is_retryable_poll_error(
            &TemporalClientError::InvalidInput("bad".to_string())
        ));

        let wait = Duration::from_secs(4);
        assert_eq!(
            classify_poll_error(&rpc_err, 1, wait),
            PollErrorAction::Retry {
                wait,
                log_warning: true
            }
        );
        assert_eq!(
            classify_poll_error(&rpc_err, 2, wait),
            PollErrorAction::Retry {
                wait,
                log_warning: false
            }
        );
        assert_eq!(
            classify_poll_error(&rpc_err, 10, wait),
            PollErrorAction::Retry {
                wait,
                log_warning: true
            }
        );
        assert_eq!(
            classify_poll_error(&rpc_err, MAX_CONSECUTIVE_RPC_ERRORS - 1, wait),
            PollErrorAction::Retry {
                wait,
                log_warning: false
            }
        );
        assert_eq!(
            classify_poll_error(&rpc_err, MAX_CONSECUTIVE_RPC_ERRORS, wait),
            PollErrorAction::Fail
        );
        assert_eq!(
            classify_poll_error(&rejected_err, 1, wait),
            PollErrorAction::Fail
        );

        let d1 = INITIAL_RETRY_BACKOFF;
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
