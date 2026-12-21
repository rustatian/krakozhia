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
	includeCodex bool
	includeAgy   bool
	nodeOrder    []string
	nodeSpecs    map[string]NodeSpec
	state        AuditWorkflowState
	failedErrors map[string]string
	wakeCh       workflow.Channel
	inFlight     int
	closing      bool
	done         bool
}

func resolveIncludedReviewers(reviewers []Reviewer) (includeCodex, includeAgy bool) {
	if len(reviewers) == 0 {
		return true, true
	}
	for _, r := range reviewers {
		switch strings.ToLower(strings.TrimSpace(string(r))) {
		case string(ReviewerCodex):
			includeCodex = true
		case string(ReviewerAgy):
			includeAgy = true
		}
	}
	return includeCodex, includeAgy
}

func isNonExecutionNodeKey(nodeKey string) bool {
	switch nodeKey {
	case NodeKeyGate, NodeKeyPlanner, NodeKeySynthesizer:
		return true
	default:
		return false
	}
}

// ReviewAuditWorkflow runs Stage 0 Gate, parallel Planner + Codex (or tiny-diff fast path),
// specialist lens fan-out, Stage 2 anchor validation + synthesis, Pass 1 finalization, and interactive follow-ups/retries.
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
	phase := WorkflowPhaseReviewing
	if in.Continued {
		phase = WorkflowPhaseInteractive
	}

	state := AuditWorkflowState{
		AuditID:        in.AuditID,
		ReviewID:       in.ReviewID,
		Revision:       in.Revision,
		Phase:          phase,
		Sessions:       maps.Clone(in.PriorSessions),
		ReviewerStatus: maps.Clone(in.ReviewerStatus),
		NodeSessions:   maps.Clone(in.NodeSessions),
		NodeStatus:     maps.Clone(in.NodeStatus),
	}
	if state.Sessions == nil {
		state.Sessions = make(map[Reviewer]string)
	}
	if state.ReviewerStatus == nil {
		state.ReviewerStatus = make(map[Reviewer]ReviewerStatus)
	}
	if state.NodeSessions == nil {
		state.NodeSessions = make(map[string]string)
	}
	if state.NodeStatus == nil {
		state.NodeStatus = make(map[string]ReviewerStatus)
	}
	failedErrors := maps.Clone(in.NodeFailedErrors)
	if failedErrors == nil {
		failedErrors = make(map[string]string)
	}

	reviewers := slices.Clone(in.Reviewers)
	if len(reviewers) == 0 {
		reviewers = DefaultReviewers()
	}
	for _, rv := range reviewers {
		nk := string(rv)
		if sid := in.PriorSessions[rv]; sid != "" {
			if _, ok := state.NodeSessions[nk]; !ok {
				state.NodeSessions[nk] = sid
			}
		}
		if st, ok := in.ReviewerStatus[rv]; ok {
			if _, exists := state.NodeStatus[nk]; !exists {
				state.NodeStatus[nk] = st
			}
		}
		if msg := in.FailedErrors[rv]; msg != "" {
			if _, exists := failedErrors[nk]; !exists {
				failedErrors[nk] = msg
			}
		}
	}

	nodeSpecs := make(map[string]NodeSpec)
	var nodeOrder []string
	addSpec := func(spec NodeSpec) {
		nk := strings.TrimSpace(spec.NodeKey)
		if nk == "" {
			return
		}
		if _, exists := nodeSpecs[nk]; !exists {
			nodeOrder = append(nodeOrder, nk)
		}
		nodeSpecs[nk] = spec
	}
	for i := range in.NodeSpecs {
		addSpec(in.NodeSpecs[i])
	}
	if in.Continued && len(in.NodeSpecs) == 0 {
		for _, rv := range reviewers {
			nk := string(rv)
			if nk != "" {
				addSpec(NodeSpec{NodeKey: nk, Reviewer: NodeQueueReviewer(nk, rv)})
			}
		}
	}
	if _, ok := state.NodeStatus[NodeKeySynthesizer]; !ok {
		state.NodeStatus[NodeKeySynthesizer] = ReviewerStatusQueued
	}
	includeCodex, includeAgy := resolveIncludedReviewers(in.Reviewers)

	r := &auditWorkflowRunner{
		in:           *in,
		queuePrefix:  cmp.Or(in.ReviewerQueuePrefix, ReviewerTaskQueuePrefix),
		idleTimeout:  cmp.Or(in.IdleTimeout, DefaultAuditIdleTimeout),
		includeCodex: includeCodex,
		includeAgy:   includeAgy,
		nodeOrder:    nodeOrder,
		nodeSpecs:    nodeSpecs,
		state:        state,
		failedErrors: failedErrors,
		wakeCh:       workflow.NewBufferedChannel(ctx, 1),
	}
	for _, nk := range nodeOrder {
		r.syncLegacyNodeState(nk)
	}
	return r
}

func (r *auditWorkflowRunner) registerNodeSpec(spec NodeSpec) {
	nk := strings.TrimSpace(spec.NodeKey)
	if nk == "" {
		return
	}
	if _, exists := r.nodeSpecs[nk]; !exists {
		r.nodeOrder = append(r.nodeOrder, nk)
	}
	r.nodeSpecs[nk] = spec
}

func (r *auditWorkflowRunner) setNodeStatus(nodeKey string, st ReviewerStatus) {
	r.state.NodeStatus[nodeKey] = st
	r.syncLegacyNodeState(nodeKey)
}

func (r *auditWorkflowRunner) setNodeSession(nodeKey, sessionID string) {
	if sessionID == "" {
		return
	}
	r.state.NodeSessions[nodeKey] = sessionID
	r.syncLegacyNodeState(nodeKey)
}

func (r *auditWorkflowRunner) syncLegacyNodeState(nodeKey string) {
	var rv Reviewer
	switch nodeKey {
	case NodeKeyCodexFull, string(ReviewerCodex):
		rv = ReviewerCodex
	case NodeKeyAgyGeneral, string(ReviewerAgy):
		rv = ReviewerAgy
	default:
		return
	}
	if st, ok := r.state.NodeStatus[nodeKey]; ok {
		r.state.ReviewerStatus[rv] = st
	}
	if sid, ok := r.state.NodeSessions[nodeKey]; ok && sid != "" {
		r.state.Sessions[rv] = sid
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
		snap.NodeSessions = maps.Clone(r.state.NodeSessions)
		snap.NodeStatus = maps.Clone(r.state.NodeStatus)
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

func (r *auditWorkflowRunner) resolveExistingNodeKey(nodeKey string, reviewer Reviewer) string {
	if clean := strings.TrimSpace(nodeKey); clean != "" {
		return clean
	}
	rv := strings.TrimSpace(string(reviewer))
	if _, ok := r.state.NodeStatus[rv]; ok {
		return rv
	}
	switch rv {
	case string(ReviewerCodex):
		if _, ok := r.state.NodeStatus[NodeKeyCodexFull]; ok {
			return NodeKeyCodexFull
		}
	case string(ReviewerAgy):
		if _, ok := r.state.NodeStatus[NodeKeyAgyGeneral]; ok {
			return NodeKeyAgyGeneral
		}
	}
	return rv
}

func (r *auditWorkflowRunner) validateFollowup(ctx workflow.Context, req FollowupRequest) error {
	if r.closing || ctx.Err() != nil {
		return temporal.NewNonRetryableApplicationError("audit workflow is closing", ErrTypeUpdateRejected, nil)
	}
	nodeKey := r.resolveExistingNodeKey(req.NodeKey, req.Reviewer)
	if nodeKey == "" || req.FindingID <= 0 || req.MessageID <= 0 {
		return temporal.NewNonRetryableApplicationError("node_key or reviewer, finding_id, and message_id are required", ErrTypeUpdateRejected, nil)
	}
	if isNonExecutionNodeKey(nodeKey) {
		return temporal.NewNonRetryableApplicationError("follow-up is not supported for non-execution graph nodes", ErrTypeUpdateRejected, nil)
	}
	status, ok := r.state.NodeStatus[nodeKey]
	if !ok {
		return temporal.NewNonRetryableApplicationError("unknown node for audit", ErrTypeUpdateRejected, nil)
	}
	if status != ReviewerStatusCompleted {
		return temporal.NewNonRetryableApplicationError("node has not completed review yet", ErrTypeUpdateRejected, nil)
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
	nodeKey := r.resolveExistingNodeKey(req.NodeKey, req.Reviewer)
	if nodeKey == "" {
		return temporal.NewNonRetryableApplicationError("node_key or reviewer is required", ErrTypeUpdateRejected, nil)
	}
	if _, ok := r.state.NodeStatus[nodeKey]; !ok {
		return temporal.NewNonRetryableApplicationError("unknown node for audit", ErrTypeUpdateRejected, nil)
	}
	return nil
}

func (r *auditWorkflowRunner) controlActivityOptions(scheduleTimeout time.Duration) workflow.ActivityOptions {
	return workflow.ActivityOptions{
		StartToCloseTimeout:    DefaultFinalizeHTTPTimeout,
		ScheduleToCloseTimeout: scheduleTimeout,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:        2 * time.Second,
			BackoffCoefficient:     2.0,
			MaximumInterval:        30 * time.Second,
			NonRetryableErrorTypes: []string{ErrTypeInvalidInput, ErrTypeAuthExpired},
		},
	}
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

func (r *auditWorkflowRunner) plannerActivityOptions() workflow.ActivityOptions {
	return workflow.ActivityOptions{
		TaskQueue:           ReviewerTaskQueue(r.queuePrefix, ReviewerAgy),
		StartToCloseTimeout: DefaultPlannerRunTimeout,
		HeartbeatTimeout:    DefaultReviewerHeartbeat,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:        5 * time.Second,
			BackoffCoefficient:     2.0,
			MaximumInterval:        time.Minute,
			MaximumAttempts:        2,
			NonRetryableErrorTypes: []string{ErrTypeAuthExpired, ErrTypeInvalidInput},
		},
	}
}

func (r *auditWorkflowRunner) synthesizerActivityOptions() workflow.ActivityOptions {
	return workflow.ActivityOptions{
		TaskQueue:           ReviewerTaskQueue(r.queuePrefix, ReviewerAgy),
		StartToCloseTimeout: DefaultSynthesizerRunTimeout,
		HeartbeatTimeout:    DefaultReviewerHeartbeat,
		RetryPolicy: &temporal.RetryPolicy{
			InitialInterval:        5 * time.Second,
			BackoffCoefficient:     2.0,
			MaximumInterval:        time.Minute,
			MaximumAttempts:        2,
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
	discCtx = workflow.WithActivityOptions(discCtx, r.controlActivityOptions(DefaultCancelScheduleTimeout))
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
	for _, nk := range r.nodeOrder {
		msg, ok := r.failedErrors[nk]
		if !ok {
			continue
		}
		spec := r.nodeSpecs[nk]
		failedList = append(failedList, FailedReviewerError{
			Reviewer: NodeQueueReviewer(nk, spec.Reviewer),
			NodeKey:  nk,
			Error:    msg,
		})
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
	for _, nk := range r.nodeOrder {
		if r.state.NodeStatus[nk] != ReviewerStatusFailed {
			continue
		}
		sid, ok := finRes.CompletedNodeSessions[nk]
		if !ok {
			if legacySid, legacyOk := finRes.CompletedSessions[NodeQueueReviewer(nk, r.nodeSpecs[nk].Reviewer)]; legacyOk && (nk == string(ReviewerCodex) || nk == string(ReviewerAgy) || nk == NodeKeyCodexFull || nk == NodeKeyAgyGeneral) {
				sid = legacySid
				ok = true
			}
		}
		if !ok {
			continue
		}
		r.setNodeStatus(nk, ReviewerStatusCompleted)
		delete(r.failedErrors, nk)
		r.setNodeSession(nk, sid)
	}
	return nil
}

func (r *auditWorkflowRunner) failHumanFollowup(targetCtx workflow.Context, req FollowupRequest, nodeKey string, reviewer Reviewer, errMsg string) {
	failCtx := workflow.WithActivityOptions(targetCtx, r.controlActivityOptions(DefaultCancelScheduleTimeout))
	if err := workflow.ExecuteActivity(failCtx, ActivityFailFollowup, FailFollowupInput{
		ReviewID:  r.in.ReviewID,
		AuditID:   r.in.AuditID,
		FindingID: req.FindingID,
		MessageID: req.MessageID,
		Reviewer:  reviewer,
		NodeKey:   nodeKey,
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

func (r *auditWorkflowRunner) abortPass(ctx workflow.Context, err error) error {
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

func (r *auditWorkflowRunner) runReviewerActivity(ctx workflow.Context, spec NodeSpec) workflow.Future {
	r.registerNodeSpec(spec)
	r.setNodeStatus(spec.NodeKey, ReviewerStatusRunning)
	priorSid := r.state.NodeSessions[spec.NodeKey]
	if priorSid == "" && (spec.NodeKey == NodeKeyCodexFull || spec.NodeKey == NodeKeyAgyGeneral) {
		priorSid = r.state.NodeSessions[string(spec.Reviewer)]
	}
	actCtx := workflow.WithActivityOptions(ctx, r.reviewerActivityOptions(spec.Reviewer))
	return workflow.ExecuteActivity(actCtx, ActivityRunReviewer, ReviewerTaskInput{
		AuditID:         r.in.AuditID,
		ReviewID:        r.in.ReviewID,
		Revision:        r.in.Revision,
		Mode:            cmp.Or(r.in.Mode, AuditModeFull),
		BaseRevision:    r.in.BaseRevision,
		Reviewer:        spec.Reviewer,
		NodeKey:         spec.NodeKey,
		Lens:            spec.Lens,
		Model:           spec.Model,
		ReasoningEffort: spec.ReasoningEffort,
		FocusMD:         spec.FocusMD,
		TargetBundles:   slices.Clone(spec.TargetBundles),
		AssignedSkills:  slices.Clone(spec.AssignedSkills),
		EnableSubagents: spec.EnableSubagents,
		CodexProfile:    spec.CodexProfile,
		PriorSessionID:  priorSid,
	})
}

func (r *auditWorkflowRunner) applyPlan(ctx workflow.Context, in ApplyAuditPlanInput) error {
	actCtx := workflow.WithActivityOptions(ctx, r.controlActivityOptions(DefaultCancelScheduleTimeout))
	return workflow.ExecuteActivity(actCtx, ActivityApplyAuditPlan, in).Get(actCtx, nil)
}

func (r *auditWorkflowRunner) runAnchorAndSynthesis(ctx workflow.Context) error {
	logger := workflow.GetLogger(ctx)
	valCtx := workflow.WithActivityOptions(ctx, r.controlActivityOptions(DefaultCancelScheduleTimeout))
	var anchorRes AnchorValidationResult
	if err := workflow.ExecuteActivity(valCtx, ActivityValidateAnchors, ValidateAnchorsInput{
		ReviewID: r.in.ReviewID,
		AuditID:  r.in.AuditID,
		Revision: r.in.Revision,
	}).Get(valCtx, &anchorRes); err != nil {
		return err
	}

	if anchorRes.TotalFindings == 0 {
		skipCtx := workflow.WithActivityOptions(ctx, r.controlActivityOptions(DefaultCancelScheduleTimeout))
		err := workflow.ExecuteActivity(skipCtx, ActivitySkipSynthesizer, SkipSynthesizerInput{
			ReviewID: r.in.ReviewID,
			AuditID:  r.in.AuditID,
			Reason:   "no raw findings",
		}).Get(skipCtx, nil)
		if err == nil {
			r.setNodeStatus(NodeKeySynthesizer, ReviewerStatusSkipped)
		}
		return err
	}

	r.setNodeStatus(NodeKeySynthesizer, ReviewerStatusRunning)
	synthCtx := workflow.WithActivityOptions(ctx, r.synthesizerActivityOptions())
	var synthRes SynthesizeAuditResult
	synthErr := workflow.ExecuteActivity(synthCtx, ActivitySynthesizeAudit, SynthesizeAuditTaskInput{
		ReviewID:        r.in.ReviewID,
		AuditID:         r.in.AuditID,
		Revision:        r.in.Revision,
		Mode:            cmp.Or(r.in.Mode, AuditModeFull),
		BaseRevision:    r.in.BaseRevision,
		Model:           ModelGeminiHeliumMedium,
		ReasoningEffort: EffortMedium,
	}).Get(synthCtx, &synthRes)
	if synthErr != nil {
		if temporal.IsCanceledError(ctx.Err()) {
			return ctx.Err()
		}
		logger.Warn("synthesizer activity failed; preserving raw findings", "audit_id", r.in.AuditID, "error", synthErr)
		synthRes = SynthesizeAuditResult{FailedMessage: synthErr.Error()}
	}

	applyCtx := workflow.WithActivityOptions(ctx, r.controlActivityOptions(DefaultCancelScheduleTimeout))
	if err := workflow.ExecuteActivity(applyCtx, ActivityApplyAuditSynthesis, ApplyAuditSynthesisInput{
		ReviewID: r.in.ReviewID,
		AuditID:  r.in.AuditID,
		Result:   synthRes,
	}).Get(applyCtx, nil); err != nil {
		return err
	}
	if synthRes.FailedMessage != "" {
		r.setNodeStatus(NodeKeySynthesizer, ReviewerStatusFailed)
	} else {
		r.setNodeStatus(NodeKeySynthesizer, ReviewerStatusCompleted)
		r.setNodeSession(NodeKeySynthesizer, synthRes.SessionID)
	}
	return nil
}

func (r *auditWorkflowRunner) recordReviewerFuture(ctx workflow.Context, nodeKey string, f workflow.Future) error {
	var res ReviewerTaskResult
	err := f.Get(ctx, &res)
	if err != nil {
		if temporal.IsCanceledError(ctx.Err()) {
			return ctx.Err()
		}
		workflow.GetLogger(ctx).Warn("reviewer node activity failed", "node_key", nodeKey, "error", err)
		r.setNodeStatus(nodeKey, ReviewerStatusFailed)
		r.failedErrors[nodeKey] = err.Error()
		return nil
	}
	r.setNodeSession(nodeKey, res.SessionID)
	r.setNodeStatus(nodeKey, ReviewerStatusCompleted)
	delete(r.failedErrors, nodeKey)
	return nil
}

func (r *auditWorkflowRunner) runTinyDiffPass(ctx workflow.Context, gate AuditGateResult) error {
	plan := BuildDeterministicFallbackPlan(&gate, "Tiny-diff fast path")
	if err := r.applyPlan(ctx, ApplyAuditPlanInput{
		ReviewID: r.in.ReviewID,
		AuditID:  r.in.AuditID,
		Gate:     gate,
		Plan:     plan,
	}); err != nil {
		return r.abortPass(ctx, err)
	}

	var specs []NodeSpec
	if r.includeCodex {
		specs = append(specs, CodexFullNodeSpec())
	}
	if r.includeAgy {
		specs = append(specs, AgyGeneralNodeSpec())
	}
	if len(specs) == 0 {
		return nil
	}
	sel := workflow.NewSelector(ctx)
	var canceledErr error
	for i := range specs {
		spec := &specs[i]
		nk := spec.NodeKey
		fut := r.runReviewerActivity(ctx, *spec)
		sel.AddFuture(fut, func(f workflow.Future) {
			if err := r.recordReviewerFuture(ctx, nk, f); err != nil {
				canceledErr = err
			}
		})
	}
	for range specs {
		sel.Select(ctx)
		if canceledErr != nil {
			return r.abortPass(ctx, canceledErr)
		}
	}
	return nil
}

func (r *auditWorkflowRunner) runStandardGraphPass(ctx workflow.Context, gate AuditGateResult) error {
	logger := workflow.GetLogger(ctx)
	sel := workflow.NewSelector(ctx)
	var (
		plannerDone        = !r.includeAgy
		planApplied        = !r.includeAgy
		codexDone          = !r.includeCodex
		pendingSpecialists int
		plannerErr         string
		plannerSessionID   string
		plannerRaw         *AuditPlan
		canceledErr        error
	)

	if r.includeCodex {
		codexSpec := CodexFullNodeSpec()
		codexFuture := r.runReviewerActivity(ctx, codexSpec)
		sel.AddFuture(codexFuture, func(f workflow.Future) {
			codexDone = true
			if err := r.recordReviewerFuture(ctx, codexSpec.NodeKey, f); err != nil {
				canceledErr = err
			}
		})
	}
	if r.includeAgy {
		planCtx := workflow.WithActivityOptions(ctx, r.plannerActivityOptions())
		plannerFuture := workflow.ExecuteActivity(planCtx, ActivityPlanAudit, PlanAuditTaskInput{
			ReviewID:        r.in.ReviewID,
			AuditID:         r.in.AuditID,
			Revision:        r.in.Revision,
			Mode:            cmp.Or(r.in.Mode, AuditModeFull),
			BaseRevision:    r.in.BaseRevision,
			Model:           ModelGeminiNeonHigh,
			ReasoningEffort: EffortHigh,
			Gate:            gate,
		})
		sel.AddFuture(plannerFuture, func(f workflow.Future) {
			plannerDone = true
			var planOut PlanAuditTaskResult
			if err := f.Get(ctx, &planOut); err != nil {
				if temporal.IsCanceledError(ctx.Err()) {
					canceledErr = ctx.Err()
					return
				}
				logger.Warn("planner activity failed; using deterministic fallback plan", "audit_id", r.in.AuditID, "error", err)
				plannerErr = err.Error()
				return
			}
			plannerSessionID = planOut.SessionID
			plannerRaw = &planOut.Plan
		})
	} else {
		if applyErr := r.applyPlan(ctx, ApplyAuditPlanInput{
			ReviewID: r.in.ReviewID,
			AuditID:  r.in.AuditID,
			Gate:     gate,
			Plan:     AuditPlan{Summary: "codex-only review"},
		}); applyErr != nil {
			return r.abortPass(ctx, applyErr)
		}
	}

	for !plannerDone || !codexDone || pendingSpecialists > 0 {
		sel.Select(ctx)
		if canceledErr != nil {
			return r.abortPass(ctx, canceledErr)
		}
		if !plannerDone || planApplied {
			continue
		}
		planApplied = true
		var plan AuditPlan
		if plannerRaw != nil {
			validated, valErr := ValidateAuditPlan(plannerRaw, &gate)
			if valErr != nil {
				logger.Warn("planner output invalid; using deterministic fallback plan", "audit_id", r.in.AuditID, "error", valErr)
				plannerErr = valErr.Error()
				plan = BuildDeterministicFallbackPlan(&gate, valErr.Error())
			} else {
				plan = validated
			}
		} else {
			plan = BuildDeterministicFallbackPlan(&gate, plannerErr)
		}
		if applyErr := r.applyPlan(ctx, ApplyAuditPlanInput{
			ReviewID:         r.in.ReviewID,
			AuditID:          r.in.AuditID,
			Gate:             gate,
			Plan:             plan,
			PlannerSessionID: plannerSessionID,
			PlannerError:     plannerErr,
		}); applyErr != nil {
			return r.abortPass(ctx, applyErr)
		}
		for i := range plan.Selected {
			spec := SpecialistNodeSpec(&plan.Selected[i])
			nk := spec.NodeKey
			fut := r.runReviewerActivity(ctx, spec)
			pendingSpecialists++
			sel.AddFuture(fut, func(f workflow.Future) {
				pendingSpecialists--
				if err := r.recordReviewerFuture(ctx, nk, f); err != nil {
					canceledErr = err
				}
			})
		}
	}
	return nil
}

func (r *auditWorkflowRunner) runInitialPass(ctx workflow.Context) error {
	gateCtx := workflow.WithActivityOptions(ctx, r.controlActivityOptions(DefaultGateScheduleTimeout))
	var gate AuditGateResult
	if err := workflow.ExecuteActivity(gateCtx, ActivityPlanAuditGate, PlanAuditGateInput{
		ReviewID:     r.in.ReviewID,
		AuditID:      r.in.AuditID,
		Revision:     r.in.Revision,
		Mode:         cmp.Or(r.in.Mode, AuditModeFull),
		BaseRevision: r.in.BaseRevision,
	}).Get(gateCtx, &gate); err != nil {
		return r.abortPass(ctx, err)
	}

	var err error
	if gate.TinyDiff {
		err = r.runTinyDiffPass(ctx, gate)
	} else {
		err = r.runStandardGraphPass(ctx, gate)
	}
	if err != nil {
		return err
	}

	if err := r.runAnchorAndSynthesis(ctx); err != nil {
		return r.abortPass(ctx, err)
	}

	if err := r.finalizePass(ctx, ""); err != nil {
		return r.abortPass(ctx, err)
	}
	return nil
}

func (r *auditWorkflowRunner) handleFollowup(uCtx workflow.Context, req FollowupRequest) error {
	logger := workflow.GetLogger(uCtx)
	nodeKey := r.resolveExistingNodeKey(req.NodeKey, req.Reviewer)
	spec := r.nodeSpecs[nodeKey]
	reviewer := NodeQueueReviewer(nodeKey, cmp.Or(spec.Reviewer, req.Reviewer))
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
		AuditID:         r.in.AuditID,
		ReviewID:        r.in.ReviewID,
		Revision:        r.in.Revision,
		FindingID:       req.FindingID,
		Reviewer:        reviewer,
		NodeKey:         nodeKey,
		Lens:            cmp.Or(spec.Lens, LensSlugForNodeKey(nodeKey)),
		Model:           cmp.Or(req.Model, spec.Model),
		ReasoningEffort: cmp.Or(req.ReasoningEffort, spec.ReasoningEffort),
		Author:          req.Author,
		MessageID:       req.MessageID,
		SessionID:       cmp.Or(r.state.NodeSessions[nodeKey], req.SessionID),
	}).Get(actCtx, &res)
	if err != nil {
		if temporal.IsCanceledError(uCtx.Err()) {
			return uCtx.Err()
		}
		logger.Warn("followup activity failed", "node_key", nodeKey, "finding_id", req.FindingID, "error", err)
		switch req.Author {
		case FollowupAuthorMainAgent:
			if finErr := r.finalizePass(uCtx, err.Error()); finErr != nil {
				logger.Error("finalize audit after failed rebuttal failed", "audit_id", r.in.AuditID, "error", finErr)
				return finErr
			}
		case FollowupAuthorHuman:
			r.failHumanFollowup(uCtx, req, nodeKey, reviewer, err.Error())
		}
		return err
	}
	r.setNodeSession(nodeKey, res.SessionID)
	return nil
}

func (r *auditWorkflowRunner) handleRetry(uCtx workflow.Context, req RetryReviewerRequest) error {
	logger := workflow.GetLogger(uCtx)
	nodeKey := r.resolveExistingNodeKey(req.NodeKey, req.Reviewer)
	if nodeKey == NodeKeySynthesizer {
		r.inFlight++
		r.state.PendingFollowups = r.inFlight
		r.notifyLoop()
		defer func() {
			r.inFlight--
			r.state.PendingFollowups = r.inFlight
			r.notifyLoop()
		}()
		synthErr := r.runAnchorAndSynthesis(uCtx)
		if synthErr != nil && temporal.IsCanceledError(uCtx.Err()) {
			return uCtx.Err()
		}
		if finErr := r.finalizePass(uCtx, ""); finErr != nil {
			logger.Error("finalize audit after synthesizer retry failed", "audit_id", r.in.AuditID, "error", finErr)
			return finErr
		}
		return synthErr
	}
	spec, ok := r.nodeSpecs[nodeKey]
	if !ok {
		reviewer := NodeQueueReviewer(nodeKey, req.Reviewer)
		spec = NodeSpec{NodeKey: nodeKey, Reviewer: reviewer}
	}
	r.inFlight++
	r.state.PendingFollowups = r.inFlight
	r.setNodeStatus(nodeKey, ReviewerStatusRunning)
	r.notifyLoop()
	defer func() {
		r.inFlight--
		r.state.PendingFollowups = r.inFlight
		r.notifyLoop()
	}()

	var res ReviewerTaskResult
	err := r.runReviewerActivity(uCtx, spec).Get(uCtx, &res)
	if err != nil {
		if temporal.IsCanceledError(uCtx.Err()) {
			return uCtx.Err()
		}
		logger.Warn("retry reviewer node activity failed", "node_key", nodeKey, "error", err)
		r.setNodeStatus(nodeKey, ReviewerStatusFailed)
		r.failedErrors[nodeKey] = err.Error()
	} else {
		r.setNodeSession(nodeKey, res.SessionID)
		r.setNodeStatus(nodeKey, ReviewerStatusCompleted)
		delete(r.failedErrors, nodeKey)
		if synthErr := r.runAnchorAndSynthesis(uCtx); synthErr != nil {
			if temporal.IsCanceledError(uCtx.Err()) {
				return uCtx.Err()
			}
			logger.Warn("anchor/synthesis after retry failed", "audit_id", r.in.AuditID, "node_key", nodeKey, "error", synthErr)
		}
	}
	if !temporal.IsCanceledError(uCtx.Err()) {
		if finErr := r.finalizePass(uCtx, ""); finErr != nil {
			logger.Error("finalize audit after reviewer retry failed", "audit_id", r.in.AuditID, "node_key", nodeKey, "error", finErr)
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
				nextSpecs := make([]NodeSpec, 0, len(r.nodeOrder))
				for _, nk := range r.nodeOrder {
					nextSpecs = append(nextSpecs, r.nodeSpecs[nk])
				}
				nextIn := r.in
				nextIn.Continued = true
				nextIn.PriorSessions = maps.Clone(r.state.Sessions)
				nextIn.ReviewerStatus = maps.Clone(r.state.ReviewerStatus)
				nextIn.NodeSpecs = nextSpecs
				nextIn.NodeSessions = maps.Clone(r.state.NodeSessions)
				nextIn.NodeStatus = maps.Clone(r.state.NodeStatus)
				nextIn.NodeFailedErrors = maps.Clone(r.failedErrors)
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
