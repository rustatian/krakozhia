# Temporal Core Determinism, Limits, and Patterns

## Payload and History Limits

- Max `2 MB` per individual payload (`TMPRL1103`).
- Max `4 MB` per gRPC message.
- Max `50 MB` complete workflow history (target under `10 MB`).
- Max `51,200` history events (warning threshold: `10,240` events or `10 MB`).
- Max `2,000` incomplete operations of each type: Activities, outbound external Workflow Signals, Child Workflows, external Workflow Cancellation requests.
- Max `10,000` received Signals per Workflow Execution.
- Max `10` in-flight Updates and `2,000` total Updates in history per execution.
- Flag large binary blobs or unbounded lists passed through Workflow history; use references, payload codec compression, or External Storage (Public Preview). Wire gRPC gzip compression does not lift Event History payload limits.

## Error Codes

- `TMPRL1100`: Non-determinism (`WorkflowTaskFailed`).
- `TMPRL1101`: Deadlock (`WorkflowTaskFailed`).
- `TMPRL1102`: Unfinished handlers (`WorkflowTaskFailed` when a Workflow exits while update or signal handlers still run).
- `TMPRL1103`: Payload overflow (default `2 MB`).

## Determinism

- Flag any wall-clock time, non-SDK random or UUID generation, file/env/DB/network/HTTP I/O, non-deterministic map/set iteration, or spawning unsynchronized threads/goroutines inside Workflow code.

## Query, Signal, and Update Rules

- Query: read-only, returns result, cannot block, not recorded in history, runs on worker, works on completed workflows.
- Signal: mutates state, no return value, can block, persisted in history.
- Update: mutates state, returns result, can block, persisted in history.
- Query handlers and Update validators must never mutate state or block (no activities, timers, sleeps, or commands).
- Wait for all running Signal/Update handlers to finish before returning or continuing-as-new to avoid `TMPRL1102`.

## Activities and Local Activities

- Activities and Local Activities execute at-least-once and require idempotency keys (workflow ID, activity ID, or business ID).
- Reserve `maximum_attempts = 1` for truly non-retryable or at-most-once operations. `maximum_attempts` counts total attempts, not retries (`retry: 5` means `maximum_attempts: 6`).
- Cancellable or long-running activities that rely on heartbeats must heartbeat and check cancellation; `heartbeat_timeout` must be shorter than `start_to_close_timeout`.
- Consecutive Local Activities persist completions only when the Workflow Task completes; a worker crash mid-sequence loses completed local steps.
- Polling: for frequent polling (`>= 1/s`), loop inside one Activity with heartbeats; for infrequent polling (`<= 1/min`), fail the Activity with `backoff_coefficient = 1` and `initial_interval = poll_interval`.
- Standalone Activities (Server `v1.32.0+`): top-level single-job primitive; cannot be started from Workflow code; no `TerminateExisting` conflict policy or `TerminateIfRunning` reuse policy; no cron mode (use Schedule to a thin Workflow).
- Flag job-queue anti-patterns: single-activity Workflow wrapper (except Schedule target), long-lived queue-manager Workflow fed by Signals, Activity polling Redis/SQS/DB to dispatch jobs, hand-rolled retry loop inside an Activity, or random UUID Activity ID when a business ID exists.

## Child Workflows, Continue-as-New, Versioning, Priority, and Nexus

- `ParentClosePolicy` defaults to `TERMINATE` (other options: `ABANDON`, `REQUEST_CANCEL`).
- Continue-as-New before approaching `10,240` events or `10 MB`; drain pending Signals first to avoid loss.
- Patching applies only to Command-generating changes (not activity implementations, activity/child args, retry policies, timer durations, or additive signal/query/update handlers), unless repository `AGENTS.md` forbids patching entirely.
- Worker Versioning (Server `v1.31.0+`): Deployment Name plus Build ID (`PINNED` vs `AUTO_UPGRADE`; `AUTO_UPGRADE` still needs patching). Flag deprecated legacy compatibility-set Build ID APIs.
- Priority and Fairness (Server `v1.31.0+`): priority integer `1` to `5` (lower is higher, default `3`); fairness key max `64` bytes; weight `0.001` to `1000` (default `1.0`); up to `1000` key overrides (overrides win over SDK weight). Weights apply at schedule time only.
- Random Streams (Experimental): draws are not recorded in history; renaming breaks replay; adding, removing, or reordering draws requires versioning; never draw in Query handlers or Update validators.
- Nexus: sync ops return in under `10s`; `Operation Error` is terminal (not retried), `Handler Error` carries explicit retryability; cancellation types are `WAIT_COMPLETED` (default), `WAIT_REQUESTED`, `TRY_CANCEL`, `ABANDON`. Handlers must be idempotent with stable workflow IDs and explicit conflict/reuse policies.
