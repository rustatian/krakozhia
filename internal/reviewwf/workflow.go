package reviewwf

import (
	"cmp"
	"maps"
	"slices"
	"time"

	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"
)

// ReviewAuditWorkflow fans out independent CLI reviewers in parallel, finalizes Pass 1,
// and remains durably open for rebuttal/follow-up Signals, single-reviewer retries, and completion.
func ReviewAuditWorkflow(ctx workflow.Context, in ReviewAuditInput) (AuditWorkflowState, error) {
	logger := workflow.GetLogger(ctx)
	queuePrefix := cmp.Or(in.ReviewerQueuePrefix, ReviewerTaskQueuePrefix)
	idleTimeout := cmp.Or(in.IdleTimeout, DefaultAuditIdleTimeout)

	reviewers := slices.Clone(in.Reviewers)
	if len(reviewers) == 0 {
		reviewers = []string{"agy", "codex"}
	}

	state := AuditWorkflowState{
		AuditID:        in.AuditID,
		ReviewID:       in.ReviewID,
		Revision:       in.Revision,
		Phase:          "reviewing",
		Sessions:       make(map[string]string, len(reviewers)),
		ReviewerStatus: make(map[string]string, len(reviewers)),
	}
	if in.PriorSessions != nil {
		maps.Copy(state.Sessions, in.PriorSessions)
	}
	for _, r := range reviewers {
		state.ReviewerStatus[r] = "queued"
	}
	if in.ReviewerStatus != nil {
		maps.Copy(state.ReviewerStatus, in.ReviewerStatus)
	}

	if err := workflow.SetQueryHandler(ctx, QueryAuditState, func() (AuditWorkflowState, error) {
		snap := state
		snap.Sessions = maps.Clone(state.Sessions)
		snap.ReviewerStatus = maps.Clone(state.ReviewerStatus)
		return snap, nil
	}); err != nil {
		return state, err
	}

	cancelAudit := func(reason string) {
		discCtx, _ := workflow.NewDisconnectedContext(ctx)
		discCtx = workflow.WithActivityOptions(discCtx, workflow.ActivityOptions{
			StartToCloseTimeout: DefaultFinalizeHTTPTimeout,
			RetryPolicy: &temporal.RetryPolicy{
				InitialInterval: 2 * time.Second,
				MaximumAttempts: 3,
			},
		})
		_ = workflow.ExecuteActivity(discCtx, ActivityCancelAudit, CancelAuditInput{
			ReviewID: in.ReviewID,
			AuditID:  in.AuditID,
			Reason:   reason,
		}).Get(discCtx, nil)
	}

	runReviewerOpts := func(reviewer string) workflow.ActivityOptions {
		return workflow.ActivityOptions{
			TaskQueue:           ReviewerTaskQueue(queuePrefix, reviewer),
			StartToCloseTimeout: DefaultReviewerRunTimeout,
			HeartbeatTimeout:    DefaultReviewerHeartbeat,
			RetryPolicy: &temporal.RetryPolicy{
				InitialInterval:        10 * time.Second,
				BackoffCoefficient:     2.0,
				MaximumInterval:        2 * time.Minute,
				MaximumAttempts:        3,
				NonRetryableErrorTypes: []string{ErrTypeAuthExpired, ErrTypeInvalidInput},
			},
		}
	}

	failedErrors := make(map[string]string, len(reviewers))

	finalizePass := func(targetCtx workflow.Context, rebuttalFailure string) error {
		failedList := make([]FailedReviewerError, 0, len(failedErrors))
		for _, r := range reviewers {
			if msg, ok := failedErrors[r]; ok {
				failedList = append(failedList, FailedReviewerError{
					Reviewer: r,
					Error:    msg,
				})
			}
		}
		finCtx := workflow.WithActivityOptions(targetCtx, workflow.ActivityOptions{
			StartToCloseTimeout: DefaultFinalizeHTTPTimeout,
			RetryPolicy: &temporal.RetryPolicy{
				InitialInterval: 2 * time.Second,
				MaximumAttempts: 5,
			},
		})
		return workflow.ExecuteActivity(finCtx, ActivityFinalizeAudit, FinalizeAuditInput{
			ReviewID:        in.ReviewID,
			AuditID:         in.AuditID,
			FailedReviewers: failedList,
			RebuttalFailure: rebuttalFailure,
		}).Get(finCtx, nil)
	}

	if !in.Continued {
		futures := make([]workflow.Future, len(reviewers))
		for i, reviewer := range reviewers {
			state.ReviewerStatus[reviewer] = "running"
			actCtx := workflow.WithActivityOptions(ctx, runReviewerOpts(reviewer))
			futures[i] = workflow.ExecuteActivity(actCtx, ActivityRunReviewer, ReviewerTaskInput{
				AuditID:        in.AuditID,
				ReviewID:       in.ReviewID,
				Revision:       in.Revision,
				Mode:           cmp.Or(in.Mode, "full"),
				BaseRevision:   in.BaseRevision,
				Reviewer:       reviewer,
				PriorSessionID: state.Sessions[reviewer],
			})
		}

		for i, reviewer := range reviewers {
			var res ReviewerTaskResult
			err := futures[i].Get(ctx, &res)
			if err != nil {
				if temporal.IsCanceledError(ctx.Err()) || temporal.IsCanceledError(err) {
					state.Phase = "cancelled"
					state.CompletedReason = "cancelled"
					cancelAudit("workflow cancelled")
					return state, ctx.Err()
				}
				logger.Warn("reviewer activity failed", "reviewer", reviewer, "error", err)
				state.ReviewerStatus[reviewer] = "failed"
				failedErrors[reviewer] = err.Error()
				continue
			}
			if res.SessionID != "" {
				state.Sessions[reviewer] = res.SessionID
			}
			if res.Failed {
				state.ReviewerStatus[reviewer] = "failed"
				failedErrors[reviewer] = cmp.Or(res.ErrorMessage, "reviewer failed")
			} else {
				state.ReviewerStatus[reviewer] = "completed"
				delete(failedErrors, reviewer)
			}
		}

		if err := finalizePass(ctx, ""); err != nil {
			if temporal.IsCanceledError(ctx.Err()) || temporal.IsCanceledError(err) {
				state.Phase = "cancelled"
				state.CompletedReason = "cancelled"
				cancelAudit("workflow cancelled")
				return state, ctx.Err()
			}
			return state, err
		}
	}

	state.Phase = "interactive"

	followupCh := workflow.GetSignalChannel(ctx, SignalFollowupRequest)
	retryCh := workflow.GetSignalChannel(ctx, SignalRetryReviewer)
	completeCh := workflow.GetSignalChannel(ctx, SignalCompleteAudit)

	inFlight := 0
	done := false

	dispatchFollowup := func(sig FollowupSignal) {
		if sig.Reviewer == "" || sig.FindingID <= 0 {
			return
		}
		inFlight++
		state.PendingFollowups = inFlight
		workflow.Go(ctx, func(gCtx workflow.Context) {
			defer func() {
				inFlight--
				state.PendingFollowups = inFlight
			}()
			opts := workflow.ActivityOptions{
				TaskQueue:           ReviewerTaskQueue(queuePrefix, sig.Reviewer),
				StartToCloseTimeout: DefaultFollowupRunTimeout,
				HeartbeatTimeout:    DefaultReviewerHeartbeat,
				RetryPolicy: &temporal.RetryPolicy{
					InitialInterval:        5 * time.Second,
					BackoffCoefficient:     2.0,
					MaximumInterval:        time.Minute,
					MaximumAttempts:        3,
					NonRetryableErrorTypes: []string{ErrTypeAuthExpired, ErrTypeInvalidInput},
				},
			}
			actCtx := workflow.WithActivityOptions(gCtx, opts)
			var res FollowupTaskResult
			err := workflow.ExecuteActivity(actCtx, ActivityRunReviewerFollowup, FollowupTaskInput{
				AuditID:   in.AuditID,
				ReviewID:  in.ReviewID,
				Revision:  in.Revision,
				FindingID: sig.FindingID,
				Reviewer:  sig.Reviewer,
				Author:    sig.Author,
				MessageID: sig.MessageID,
				Prompt:    sig.Prompt,
				SessionID: cmp.Or(state.Sessions[sig.Reviewer], sig.SessionID),
			}).Get(actCtx, &res)
			if err != nil {
				logger.Warn("followup activity failed", "reviewer", sig.Reviewer, "finding_id", sig.FindingID, "error", err)
				if sig.Author == "main_agent" && !temporal.IsCanceledError(gCtx.Err()) {
					_ = finalizePass(gCtx, err.Error())
				}
				return
			}
			if res.SessionID != "" {
				state.Sessions[sig.Reviewer] = res.SessionID
			}
		})
	}

	dispatchRetry := func(sig RetryReviewerSignal) {
		if sig.Reviewer == "" {
			return
		}
		inFlight++
		state.PendingFollowups = inFlight
		state.ReviewerStatus[sig.Reviewer] = "running"
		workflow.Go(ctx, func(gCtx workflow.Context) {
			defer func() {
				inFlight--
				state.PendingFollowups = inFlight
			}()
			actCtx := workflow.WithActivityOptions(gCtx, runReviewerOpts(sig.Reviewer))
			var res ReviewerTaskResult
			err := workflow.ExecuteActivity(actCtx, ActivityRunReviewer, ReviewerTaskInput{
				AuditID:        in.AuditID,
				ReviewID:       in.ReviewID,
				Revision:       in.Revision,
				Mode:           cmp.Or(in.Mode, "full"),
				BaseRevision:   in.BaseRevision,
				Reviewer:       sig.Reviewer,
				PriorSessionID: state.Sessions[sig.Reviewer],
			}).Get(actCtx, &res)
			if err != nil {
				logger.Warn("retry reviewer activity failed", "reviewer", sig.Reviewer, "error", err)
				state.ReviewerStatus[sig.Reviewer] = "failed"
				failedErrors[sig.Reviewer] = err.Error()
			} else {
				if res.SessionID != "" {
					state.Sessions[sig.Reviewer] = res.SessionID
				}
				if res.Failed {
					state.ReviewerStatus[sig.Reviewer] = "failed"
					failedErrors[sig.Reviewer] = cmp.Or(res.ErrorMessage, "reviewer failed")
				} else {
					state.ReviewerStatus[sig.Reviewer] = "completed"
					delete(failedErrors, sig.Reviewer)
				}
			}
			if !temporal.IsCanceledError(gCtx.Err()) {
				_ = finalizePass(gCtx, "")
			}
		})
	}

	drainPendingSignals := func() {
		for {
			var comp CompleteAuditSignal
			if completeCh.ReceiveAsync(&comp) {
				state.CompletedReason = cmp.Or(comp.Reason, "completed")
				done = true
				continue
			}
			var follow FollowupSignal
			if followupCh.ReceiveAsync(&follow) {
				dispatchFollowup(follow)
				continue
			}
			var retry RetryReviewerSignal
			if retryCh.ReceiveAsync(&retry) {
				dispatchRetry(retry)
				continue
			}
			return
		}
	}

	for !done {
		if ctx.Err() != nil {
			state.Phase = "cancelled"
			state.CompletedReason = "cancelled"
			break
		}
		if inFlight == 0 && workflow.GetInfo(ctx).GetContinueAsNewSuggested() {
			drainPendingSignals()
			if done {
				break
			}
			if inFlight == 0 {
				nextIn := in
				nextIn.Continued = true
				nextIn.PriorSessions = maps.Clone(state.Sessions)
				nextIn.ReviewerStatus = maps.Clone(state.ReviewerStatus)
				return state, workflow.NewContinueAsNewError(ctx, ReviewAuditWorkflow, nextIn)
			}
		}

		timerCtx, cancelTimer := workflow.WithCancel(ctx)
		idleTimer := workflow.NewTimer(timerCtx, idleTimeout)

		sel := workflow.NewSelector(ctx)
		sel.AddReceive(ctx.Done(), func(c workflow.ReceiveChannel, _ bool) {
			c.Receive(ctx, nil)
			cancelTimer()
			state.Phase = "cancelled"
			state.CompletedReason = "cancelled"
			done = true
		})
		sel.AddReceive(followupCh, func(c workflow.ReceiveChannel, _ bool) {
			var sig FollowupSignal
			c.Receive(ctx, &sig)
			cancelTimer()
			dispatchFollowup(sig)
		})
		sel.AddReceive(retryCh, func(c workflow.ReceiveChannel, _ bool) {
			var sig RetryReviewerSignal
			c.Receive(ctx, &sig)
			cancelTimer()
			dispatchRetry(sig)
		})
		sel.AddReceive(completeCh, func(c workflow.ReceiveChannel, _ bool) {
			var sig CompleteAuditSignal
			c.Receive(ctx, &sig)
			cancelTimer()
			state.CompletedReason = cmp.Or(sig.Reason, "completed")
			done = true
		})
		sel.AddFuture(idleTimer, func(f workflow.Future) {
			if err := f.Get(ctx, nil); err == nil {
				if inFlight == 0 {
					state.CompletedReason = "idle_timeout"
					done = true
				}
			} else if ctx.Err() != nil {
				state.Phase = "cancelled"
				state.CompletedReason = "cancelled"
				done = true
			}
		})
		sel.Select(ctx)
	}

	if temporal.IsCanceledError(ctx.Err()) {
		cancelAudit("workflow cancelled")
		return state, ctx.Err()
	}

	if err := workflow.Await(ctx, func() bool { return inFlight == 0 }); err != nil {
		if temporal.IsCanceledError(ctx.Err()) {
			cancelAudit("workflow cancelled")
		}
		return state, err
	}

	state.Phase = "completed"
	return state, nil
}
