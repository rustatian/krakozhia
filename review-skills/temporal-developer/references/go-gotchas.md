# Temporal Go SDK Review Traps

Go has no runtime workflow sandbox. Check workflow code manually for every forbidden construct below:

| Forbidden in Go workflow | Required replacement |
| --- | --- |
| `go func()` | `workflow.Go(ctx, func(ctx workflow.Context) { ... })` |
| `chan T` | `workflow.NewChannel(ctx)` or `workflow.NewBufferedChannel(ctx, size)` |
| `select` | `workflow.NewSelector(ctx)` |
| `time.Now()` | `workflow.Now(ctx)` |
| `time.Sleep(d)` | `workflow.Sleep(ctx, d)` |
| `time.After(d)` | `workflow.NewTimer(ctx, d)` |
| `math/rand`, `math/rand/v2` top-level | `workflow.SideEffect` or `workflow.GetRandomStream(ctx, name)` (`v1.48.0+`, experimental; guard shared helpers with `workflow.IsReadOnly(ctx)`) |
| `crypto/rand.Reader` | Activity |
| `fmt.Println`, `log.Println`, `os.Std*` | `workflow.GetLogger(ctx)` |
| `for k, v := range m` | Sort map keys before iterating |
| Anonymous function as local activity | Named function (derived name changes across builds) |

Also check for global variable mutation, reflection-based non-determinism, and runtime-conditional branching that static checks miss.

## Registration and Execution Chains

- Register activity structs with `w.RegisterActivity(&Activities{})`, not individual bound methods (`w.RegisterActivity(a.MyMethod)`).
- Use `run.GetFirstExecutionRunID()` with `CancelWorkflowWithOptions` or `TerminateWorkflowWithOptions` to target a Continue-as-New chain (`GetWorkflow` leaves it empty).
- Require either `StartToCloseTimeout` or `ScheduleToCloseTimeout` in `ActivityOptions`.

## Error Handling

- Returning any error from a Go Workflow fails the execution by default with no automatic retry (unlike Python or TypeScript). Set `RetryPolicy` on `StartWorkflowOptions` if Workflow retry is intended.
- Activity errors arrive wrapped in `*temporal.ActivityError`; unwrap with `errors.As` for `*temporal.ApplicationError`, `*temporal.TimeoutError`, `*temporal.CanceledError`, and `*temporal.PanicError`.
- Wrap terminal Activity errors in `temporal.NewNonRetryableApplicationError` when retrying would corrupt state or waste attempts.

## Handlers, Cancellation, and Versioning

- Drain `workflow.GetSignalChannel(ctx, name)` with `ReceiveAsync` before returning `workflow.NewContinueAsNewError`.
- Query handlers and Update validators must not mutate state or call `workflow.Go`, `workflow.NewChannel`, or blocking APIs.
- Await `workflow.AllHandlersFinished(ctx)` before returning or continuing-as-new.
- Run cancellation cleanup and saga compensations inside `workflow.NewDisconnectedContext(ctx)`.
- For `ABANDON` child workflows, wait on `future.GetChildWorkflowExecution().Get(ctx, nil)` before the parent exits.
- If using `workflow.GetVersion` (only when repo `AGENTS.md` allows patching): `DefaultVersion` is `-1`; append the iteration index inside loops; keep the `GetVersion` call even when collapsed (`min == max`).
- Upgrade on Continue-as-New: check `workflow.GetInfo(ctx).GetTargetWorkerDeploymentVersionChanged()` and continue with `ContinueAsNewVersioningBehaviorAutoUpgrade` instead of busy-polling on a timer.
- Async activity completion returns `activity.ErrResultPending`; external completers send heartbeats only when `HeartbeatTimeout` is set.
- Sessions are client-side only, do not survive worker restarts, and limit concurrency per process; verify `defer workflow.CompleteSession(sessionCtx)`.
- SDK `1.50+`: `workflow.NewLocalVar[T](ctx)` and `workflow.ChildWorkflowOptions.VersioningOverride` (requires Server `1.32+`).
