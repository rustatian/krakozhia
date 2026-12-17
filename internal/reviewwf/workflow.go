package reviewwf

import (
	"cmp"
	"maps"
	"slices"
	"strings"
	"time"

	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"
)

type auditWorkflowRunner struct {
	in           ReviewAuditInput
	queuePrefix  string
	idleTimeout  time.Duration
	reviewers    []Reviewer
	state        AuditWorkflowState
	failedErrors map[Reviewer]string
	wakeCh       workflow.Channel
	inFlight     int
	closing      bool
	done         bool
}

// ReviewAuditWorkflow fans out independent CLI reviewers in parallel, finalizes Pass 1,
// and remains durably open for validated rebuttal/follow-up Updates, single-reviewer retries, and completion.
func ReviewAuditWorkflow(ctx workflow.Context, in ReviewAuditInput) (AuditWorkflowState, error) {
	r := newAuditWorkflowRunner(ctx, &in)
	if err := r.registerHandlers(ctx); err != nil {
		return r.state, err
	}

	if !r.in.Continued {
		if err := r.runInitialPass(ctx); err != nil {
			return r.state, err
		}
	}

	return r.runInteractiveLoop(ctx)
}

func newAuditWorkflowRunner(ctx workflow.Context, in *ReviewAuditInput) *auditWorkflowRunner {
	reviewers := slices.Clone(in.Reviewers)
	if len(reviewers) == 0 {
		reviewers = DefaultReviewers()
	}

	phase := WorkflowPhaseReviewing
	if in.Continued {
		phase = WorkflowPhaseInteractive
	}

	state := AuditWorkflowState{
		AuditID:        in.AuditID,
		ReviewID:       in.ReviewID,
		Revision:       in.Revision,
		Phase:          phase,
		Sessions:       make(map[Reviewer]string, len(reviewers)),
		ReviewerStatus: make(map[Reviewer]ReviewerStatus, len(reviewers)),
	}
	failedErrors := make(map[Reviewer]string, len(reviewers))
	for _, reviewer := range reviewers {
		if sid := in.PriorSessions[reviewer]; sid != "" {
			state.Sessions[reviewer] = sid
		}
		state.ReviewerStatus[reviewer] = cmp.Or(in.ReviewerStatus[reviewer], ReviewerStatusQueued)
		if errMsg := in.FailedErrors[reviewer]; errMsg != "" {
			failedErrors[reviewer] = errMsg
		}
	}

	return &auditWorkflowRunner{
		in:           *in,
		queuePrefix:  cmp.Or(in.ReviewerQueuePrefix, ReviewerTaskQueuePrefix),
		idleTimeout:  cmp.Or(in.IdleTimeout, DefaultAuditIdleTimeout),
		reviewers:    reviewers,
		state:        state,
		failedErrors: failedErrors,
		wakeCh:       workflow.NewBufferedChannel(ctx, 1),
	}
}

func (r *auditWorkflowRunner) notifyLoop() {
	r.wakeCh.SendAsync(struct{}{})
}

func (r *auditWorkflowRunner) registerHandlers(ctx workflow.Context) error {
	if err := workflow.SetQueryHandler(ctx, QueryAuditState, func() (AuditWorkflowState, error) {
		snap := r.state
		snap.Sessions = maps.Clone(r.state.Sessions)
		snap.ReviewerStatus = maps.Clone(r.state.ReviewerStatus)
		return snap, nil
	}); err != nil {
		return err
	}

	if err := workflow.SetUpdateHandlerWithOptions(
		ctx,
		UpdateFollowupRequest,
		r.handleFollowup,
		workflow.UpdateHandlerOptions{Validator: r.validateFollowup},
	); err != nil {
		return err
	}

	return workflow.SetUpdateHandlerWithOptions(
		ctx,
		UpdateRetryReviewer,
		r.handleRetry,
		workflow.UpdateHandlerOptions{Validator: r.validateRetry},
	)
}

func (r *auditWorkflowRunner) validateFollowup(ctx workflow.Context, req FollowupRequest) error {
	if r.closing || ctx.Err() != nil {
		return temporal.NewNonRetryableApplicationError("audit workflow is closing", ErrTypeUpdateRejected, nil)
	}
	reviewer := Reviewer(strings.TrimSpace(string(req.Reviewer)))
	if reviewer == "" || req.FindingID <= 0 || req.MessageID <= 0 {
		return temporal.NewNonRetryableApplicationError("reviewer, finding_id, and message_id are required", ErrTypeUpdateRejected, nil)
	}
	status, ok := r.state.ReviewerStatus[reviewer]
	if !ok {
		return temporal.NewNonRetryableApplicationError("unknown reviewer for audit", ErrTypeUpdateRejected, nil)
	}
	if status != ReviewerStatusCompleted {
		return temporal.NewNonRetryableApplicationError("reviewer has not completed review yet", ErrTypeUpdateRejected, nil)
	}
	if req.Author != FollowupAuthorHuman && r.state.Phase != WorkflowPhaseInteractive {
		return temporal.NewNonRetryableApplicationError("audit is still running initial review", ErrTypeUpdateRejected, nil)
	}
	return nil
}

func (r *auditWorkflowRunner) validateRetry(ctx workflow.Context, req RetryReviewerRequest) error {
	if r.closing || ctx.Err() != nil {
		return temporal.NewNonRetryableApplicationError("audit workflow is closing", ErrTypeUpdateRejected, nil)
	}
	if r.state.Phase != WorkflowPhaseInteractive {
		return temporal.NewNonRetryableApplicationError("audit is still running initial review", ErrTypeUpdateRejected, nil)
	}
	reviewer := Reviewer(strings.TrimSpace(string(req.Reviewer)))
	if reviewer == "" {
		return temporal.NewNonRetryableApplicationError("reviewer is required", ErrTypeUpdateRejected, nil)
	}
	if _, ok := r.state.ReviewerStatus[reviewer]; !ok {
		return temporal.NewNonRetryableApplicationError("unknown reviewer for audit", ErrTypeUpdateRejected, nil)
	}
	return nil
}

func (r *auditWorkflowRunner) reviewerActivityOptions(reviewer Reviewer) workflow.ActivityOptions {
	return workflow.ActivityOptions{
		TaskQueue:           ReviewerTaskQueue(r.queuePrefix, reviewer),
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

func (r *auditWorkflowRunner) followupActivityOptions(reviewer Reviewer) workflow.ActivityOptions {
	return workflow.ActivityOptions{
		TaskQueue:              ReviewerTaskQueue(r.queuePrefix, reviewer),
		StartToCloseTimeout:    DefaultFollowupRunTimeout,
		ScheduleToCloseTimeout: DefaultFollowupScheduleTimeout,
		HeartbeatTimeout:       DefaultReviewerHeartbeat,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:        5 * time.Second,
			BackoffCoefficient:     2.0,
			MaximumInterval:        time.Minute,
			MaximumAttempts:        3,
			NonRetryableErrorTypes: []string{ErrTypeAuthExpired, ErrTypeInvalidInput},
		},
	}
}

func (r *auditWorkflowRunner) cancelAudit(ctx workflow.Context, reason string) {
	discCtx, _ := workflow.NewDisconnectedContext(ctx)
	discCtx = workflow.WithActivityOptions(discCtx, workflow.ActivityOptions{
		StartToCloseTimeout:    DefaultFinalizeHTTPTimeout,
		ScheduleToCloseTimeout: DefaultCancelScheduleTimeout,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:        2 * time.Second,
			BackoffCoefficient:     2.0,
			MaximumInterval:        30 * time.Second,
			NonRetryableErrorTypes: []string{ErrTypeInvalidInput, ErrTypeAuthExpired},
		},
	})
	if err := workflow.ExecuteActivity(discCtx, ActivityCancelAudit, CancelAuditInput{
		ReviewID: r.in.ReviewID,
		AuditID:  r.in.AuditID,
		Reason:   reason,
	}).Get(discCtx, nil); err != nil {
		workflow.GetLogger(ctx).Error("cancel audit activity failed", "audit_id", r.in.AuditID, "reason", reason, "error", err)
	}
}

func (r *auditWorkflowRunner) finalizePass(targetCtx workflow.Context, rebuttalFailure string) error {
	failedList := make([]FailedReviewerError, 0, len(r.failedErrors))
	for _, reviewer := range r.reviewers {
		if msg, ok := r.failedErrors[reviewer]; ok {
			failedList = append(failedList, FailedReviewerError{
				Reviewer: reviewer,
				Error:    msg,
			})
		}
	}
	finCtx := workflow.WithActivityOptions(targetCtx, workflow.ActivityOptions{
		StartToCloseTimeout:    DefaultFinalizeHTTPTimeout,
		ScheduleToCloseTimeout: DefaultFinalizeScheduleTimeout,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:        2 * time.Second,
			BackoffCoefficient:     2.0,
			MaximumInterval:        time.Minute,
			NonRetryableErrorTypes: []string{ErrTypeInvalidInput, ErrTypeAuthExpired},
		},
	})
	var finRes FinalizeAuditResult
	if err := workflow.ExecuteActivity(finCtx, ActivityFinalizeAudit, FinalizeAuditInput{
		ReviewID:        r.in.ReviewID,
		AuditID:         r.in.AuditID,
		FailedReviewers: failedList,
		RebuttalFailure: rebuttalFailure,
	}).Get(finCtx, &finRes); err != nil {
		return err
	}
	for _, reviewer := range r.reviewers {
		if r.state.ReviewerStatus[reviewer] != ReviewerStatusFailed {
			continue
		}
		sid, ok := finRes.CompletedSessions[reviewer]
		if !ok {
			continue
		}
		r.state.ReviewerStatus[reviewer] = ReviewerStatusCompleted
		delete(r.failedErrors, reviewer)
		if sid != "" {
			r.state.Sessions[reviewer] = sid
		}
	}
	return nil
}

func (r *auditWorkflowRunner) failHumanFollowup(targetCtx workflow.Context, req FollowupRequest, reviewer Reviewer, errMsg string) {
	failCtx := workflow.WithActivityOptions(targetCtx, workflow.ActivityOptions{
		StartToCloseTimeout:    DefaultFinalizeHTTPTimeout,
		ScheduleToCloseTimeout: DefaultCancelScheduleTimeout,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:        2 * time.Second,
			BackoffCoefficient:     2.0,
			MaximumInterval:        30 * time.Second,
			NonRetryableErrorTypes: []string{ErrTypeInvalidInput, ErrTypeAuthExpired},
		},
	})
	if err := workflow.ExecuteActivity(failCtx, ActivityFailFollowup, FailFollowupInput{
		ReviewID:  r.in.ReviewID,
		AuditID:   r.in.AuditID,
		FindingID: req.FindingID,
		MessageID: req.MessageID,
		Reviewer:  reviewer,
		Error:     errMsg,
	}).Get(failCtx, nil); err != nil {
		workflow.GetLogger(targetCtx).Error("fail followup activity failed",
			"audit_id", r.in.AuditID,
			"finding_id", req.FindingID,
			"message_id", req.MessageID,
			"error", err,
		)
	}
}

func (r *auditWorkflowRunner) runInitialPass(ctx workflow.Context) error {
	logger := workflow.GetLogger(ctx)
	futures := make([]workflow.Future, len(r.reviewers))
	for i, reviewer := range r.reviewers {
		r.state.ReviewerStatus[reviewer] = ReviewerStatusRunning
		actCtx := workflow.WithActivityOptions(ctx, r.reviewerActivityOptions(reviewer))
		futures[i] = workflow.ExecuteActivity(actCtx, ActivityRunReviewer, ReviewerTaskInput{
			AuditID:        r.in.AuditID,
			ReviewID:       r.in.ReviewID,
			Revision:       r.in.Revision,
			Mode:           cmp.Or(r.in.Mode, AuditModeFull),
			BaseRevision:   r.in.BaseRevision,
			Reviewer:       reviewer,
			PriorSessionID: r.state.Sessions[reviewer],
		})
	}

	sel := workflow.NewSelector(ctx)
	var canceledErr error
	for i, reviewer := range r.reviewers {
		sel.AddFuture(futures[i], func(f workflow.Future) {
			var res ReviewerTaskResult
			err := f.Get(ctx, &res)
			if err != nil {
				if temporal.IsCanceledError(ctx.Err()) {
					canceledErr = ctx.Err()
					return
				}
				logger.Warn("reviewer activity failed", "reviewer", reviewer, "error", err)
				r.state.ReviewerStatus[reviewer] = ReviewerStatusFailed
				r.failedErrors[reviewer] = err.Error()
				return
			}
			if res.SessionID != "" {
				r.state.Sessions[reviewer] = res.SessionID
			}
			r.state.ReviewerStatus[reviewer] = ReviewerStatusCompleted
			delete(r.failedErrors, reviewer)
		})
	}
	for range len(r.reviewers) {
		sel.Select(ctx)
		if canceledErr != nil {
			r.closing = true
			r.state.Phase = WorkflowPhaseCancelled
			r.state.CompletedReason = "cancelled"
			r.cancelAudit(ctx, "workflow cancelled")
			return canceledErr
		}
	}

	if err := r.finalizePass(ctx, ""); err != nil {
		r.closing = true
		if temporal.IsCanceledError(ctx.Err()) {
			r.state.Phase = WorkflowPhaseCancelled
			r.state.CompletedReason = "cancelled"
			r.cancelAudit(ctx, "workflow cancelled")
			return ctx.Err()
		}
		if awaitErr := workflow.Await(ctx, func() bool {
			return workflow.AllHandlersFinished(ctx) && r.inFlight == 0
		}); awaitErr != nil && temporal.IsCanceledError(ctx.Err()) {
			r.state.Phase = WorkflowPhaseCancelled
			r.state.CompletedReason = "cancelled"
			r.cancelAudit(ctx, "workflow cancelled")
			return ctx.Err()
		}
		return err
	}
	return nil
}

func (r *auditWorkflowRunner) handleFollowup(uCtx workflow.Context, req FollowupRequest) error {
	logger := workflow.GetLogger(uCtx)
	reviewer := Reviewer(strings.TrimSpace(string(req.Reviewer)))
	r.inFlight++
	r.state.PendingFollowups = r.inFlight
	r.notifyLoop()
	defer func() {
		r.inFlight--
		r.state.PendingFollowups = r.inFlight
		r.notifyLoop()
	}()

	actCtx := workflow.WithActivityOptions(uCtx, r.followupActivityOptions(reviewer))
	var res FollowupTaskResult
	err := workflow.ExecuteActivity(actCtx, ActivityRunReviewerFollowup, FollowupTaskInput{
		AuditID:   r.in.AuditID,
		ReviewID:  r.in.ReviewID,
		Revision:  r.in.Revision,
		FindingID: req.FindingID,
		Reviewer:  reviewer,
		Author:    req.Author,
		MessageID: req.MessageID,
		SessionID: cmp.Or(r.state.Sessions[reviewer], req.SessionID),
	}).Get(actCtx, &res)
	if err != nil {
		if temporal.IsCanceledError(uCtx.Err()) {
			return uCtx.Err()
		}
		logger.Warn("followup activity failed", "reviewer", reviewer, "finding_id", req.FindingID, "error", err)
		switch req.Author {
		case FollowupAuthorMainAgent:
			if finErr := r.finalizePass(uCtx, err.Error()); finErr != nil {
				logger.Error("finalize audit after failed rebuttal failed", "audit_id", r.in.AuditID, "error", finErr)
				return finErr
			}
		case FollowupAuthorHuman:
			r.failHumanFollowup(uCtx, req, reviewer, err.Error())
		}
		return err
	}
	if res.SessionID != "" {
		r.state.Sessions[reviewer] = res.SessionID
	}
	return nil
}

func (r *auditWorkflowRunner) handleRetry(uCtx workflow.Context, req RetryReviewerRequest) error {
	logger := workflow.GetLogger(uCtx)
	reviewer := Reviewer(strings.TrimSpace(string(req.Reviewer)))
	r.inFlight++
	r.state.PendingFollowups = r.inFlight
	r.state.ReviewerStatus[reviewer] = ReviewerStatusRunning
	r.notifyLoop()
	defer func() {
		r.inFlight--
		r.state.PendingFollowups = r.inFlight
		r.notifyLoop()
	}()

	actCtx := workflow.WithActivityOptions(uCtx, r.reviewerActivityOptions(reviewer))
	var res ReviewerTaskResult
	err := workflow.ExecuteActivity(actCtx, ActivityRunReviewer, ReviewerTaskInput{
		AuditID:        r.in.AuditID,
		ReviewID:       r.in.ReviewID,
		Revision:       r.in.Revision,
		Mode:           cmp.Or(r.in.Mode, AuditModeFull),
		BaseRevision:   r.in.BaseRevision,
		Reviewer:       reviewer,
		PriorSessionID: r.state.Sessions[reviewer],
	}).Get(actCtx, &res)
	if err != nil {
		if temporal.IsCanceledError(uCtx.Err()) {
			return uCtx.Err()
		}
		logger.Warn("retry reviewer activity failed", "reviewer", reviewer, "error", err)
		r.state.ReviewerStatus[reviewer] = ReviewerStatusFailed
		r.failedErrors[reviewer] = err.Error()
	} else {
		if res.SessionID != "" {
			r.state.Sessions[reviewer] = res.SessionID
		}
		r.state.ReviewerStatus[reviewer] = ReviewerStatusCompleted
		delete(r.failedErrors, reviewer)
	}
	if !temporal.IsCanceledError(uCtx.Err()) {
		if finErr := r.finalizePass(uCtx, ""); finErr != nil {
			logger.Error("finalize audit after reviewer retry failed", "audit_id", r.in.AuditID, "reviewer", reviewer, "error", finErr)
			return finErr
		}
	}
	return err
}

func (r *auditWorkflowRunner) runInteractiveLoop(ctx workflow.Context) (AuditWorkflowState, error) {
	r.state.Phase = WorkflowPhaseInteractive
	completeCh := workflow.GetSignalChannel(ctx, SignalCompleteAudit)

	for !r.done {
		if ctx.Err() != nil {
			r.closing = true
			r.state.Phase = WorkflowPhaseCancelled
			r.state.CompletedReason = "cancelled"
			break
		}
		if r.inFlight == 0 && workflow.GetInfo(ctx).GetContinueAsNewSuggested() {
			if err := workflow.Await(ctx, func() bool { return workflow.AllHandlersFinished(ctx) }); err != nil {
				r.closing = true
				r.state.Phase = WorkflowPhaseCancelled
				r.state.CompletedReason = "cancelled"
				break
			}
			if r.inFlight == 0 {
				var comp CompleteAuditSignal
				if completeCh.ReceiveAsync(&comp) {
					r.closing = true
					r.state.CompletedReason = cmp.Or(comp.Reason, "completed")
					r.done = true
					break
				}
				nextIn := r.in
				nextIn.Continued = true
				nextIn.PriorSessions = maps.Clone(r.state.Sessions)
				nextIn.ReviewerStatus = maps.Clone(r.state.ReviewerStatus)
				nextIn.FailedErrors = maps.Clone(r.failedErrors)
				return r.state, workflow.NewContinueAsNewError(ctx, ReviewAuditWorkflow, nextIn)
			}
		}

		timerCtx, cancelTimer := workflow.WithCancel(ctx)
		idleTimer := workflow.NewTimer(timerCtx, r.idleTimeout)

		sel := workflow.NewSelector(ctx)
		sel.AddReceive(ctx.Done(), func(c workflow.ReceiveChannel, _ bool) {
			c.Receive(ctx, nil)
			cancelTimer()
			r.closing = true
			r.state.Phase = WorkflowPhaseCancelled
			r.state.CompletedReason = "cancelled"
			r.done = true
		})
		sel.AddReceive(completeCh, func(c workflow.ReceiveChannel, _ bool) {
			var sig CompleteAuditSignal
			c.Receive(ctx, &sig)
			cancelTimer()
			r.closing = true
			r.state.CompletedReason = cmp.Or(sig.Reason, "completed")
			r.done = true
		})
		sel.AddReceive(r.wakeCh, func(c workflow.ReceiveChannel, _ bool) {
			c.Receive(ctx, nil)
			cancelTimer()
		})
		sel.AddFuture(idleTimer, func(f workflow.Future) {
			if err := f.Get(ctx, nil); err == nil {
				if r.inFlight == 0 && workflow.AllHandlersFinished(ctx) {
					r.closing = true
					r.state.CompletedReason = "idle_timeout"
					r.done = true
				}
			} else if ctx.Err() != nil {
				r.closing = true
				r.state.Phase = WorkflowPhaseCancelled
				r.state.CompletedReason = "cancelled"
				r.done = true
			}
		})
		sel.Select(ctx)
	}

	r.closing = true
	if temporal.IsCanceledError(ctx.Err()) {
		r.cancelAudit(ctx, "workflow cancelled")
		return r.state, ctx.Err()
	}

	if err := workflow.Await(ctx, func() bool { return workflow.AllHandlersFinished(ctx) && r.inFlight == 0 }); err != nil {
		if temporal.IsCanceledError(ctx.Err()) {
			r.cancelAudit(ctx, "workflow cancelled")
		}
		return r.state, err
	}

	if r.state.CompletedReason == "idle_timeout" {
		r.cancelAudit(ctx, "audit workflow expired after idle timeout")
	}

	r.state.Phase = WorkflowPhaseCompleted
	return r.state, nil
}
