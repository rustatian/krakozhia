package reviewwf

import (
	"context"
	"errors"
	"sync"
	"testing"
	"time"

	"go.temporal.io/api/serviceerror"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/client"
	"go.temporal.io/sdk/converter"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
	"go.temporal.io/sdk/workflow"
)

type testUpdateCallbacks struct {
	mu          sync.Mutex
	accepted    bool
	rejectedErr error
	completed   bool
	completeErr error
}

func (c *testUpdateCallbacks) Accept() {
	c.mu.Lock()
	c.accepted = true
	c.mu.Unlock()
}

func (c *testUpdateCallbacks) Reject(err error) {
	c.mu.Lock()
	c.rejectedErr = err
	c.mu.Unlock()
}

func (c *testUpdateCallbacks) Complete(_ any, err error) {
	c.mu.Lock()
	c.completed = true
	c.completeErr = err
	c.mu.Unlock()
}

func (c *testUpdateCallbacks) snapshot() (accepted bool, rejectedErr error, completed bool, completeErr error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.accepted, c.rejectedErr, c.completed, c.completeErr
}

func registerGraphPassThroughActivities(env *testsuite.TestWorkflowEnvironment) {
	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditGateInput) (AuditGateResult, error) {
		return AuditGateResult{TinyDiff: true}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAuditGate})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ApplyAuditPlanInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityApplyAuditPlan})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ValidateAnchorsInput) (AnchorValidationResult, error) {
		return AnchorValidationResult{TotalFindings: 0}, nil
	}, activity.RegisterOptions{Name: ActivityValidateAnchors})
	env.RegisterActivityWithOptions(func(_ context.Context, _ SkipSynthesizerInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivitySkipSynthesizer})
}

func TestReviewAuditWorkflowFanoutAndComplete(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	registerGraphPassThroughActivities(env)

	var (
		mu             sync.Mutex
		ranReviewers   []Reviewer
		finalizedCalls int
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		mu.Lock()
		ranReviewers = append(ranReviewers, in.Reviewer)
		mu.Unlock()
		return ReviewerTaskResult{
			Reviewer:  in.Reviewer,
			SessionID: string(in.Reviewer) + "-sess-1",
		}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		mu.Lock()
		finalizedCalls++
		mu.Unlock()
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	env.RegisterDelayedCallback(func() {
		raw, err := env.QueryWorkflow(QueryAuditState)
		if err != nil {
			t.Errorf("QueryWorkflow(get_state): %v", err)
			return
		}
		var st AuditWorkflowState
		if err := raw.Get(&st); err != nil {
			t.Errorf("decode AuditWorkflowState: %v", err)
			return
		}
		if st.NodeSessions[NodeKeyCodexFull] != "codex-sess-1" || st.NodeSessions[NodeKeyAgyGeneral] != "agy-sess-1" {
			t.Errorf("unexpected node sessions in query: %+v", st.NodeSessions)
		}
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "approved"})
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_test1",
		ReviewID:    "rev_test1",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
		IdleTimeout: time.Hour,
	})

	if !env.IsWorkflowCompleted() {
		t.Fatal("expected workflow to complete")
	}
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if out.Phase != WorkflowPhaseCompleted || out.CompletedReason != "approved" {
		t.Fatalf("unexpected final state: %+v", out)
	}

	mu.Lock()
	defer mu.Unlock()
	if len(ranReviewers) != 2 || finalizedCalls != 1 {
		t.Fatalf("ranReviewers=%v finalizedCalls=%d, want 2 and 1", ranReviewers, finalizedCalls)
	}
}

func TestReviewAuditWorkflowPartialFailureAndSingleReviewerRetry(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	registerGraphPassThroughActivities(env)

	var (
		mu              sync.Mutex
		codexAttempts   int
		finalizedInputs []FinalizeAuditInput
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerCodex {
			mu.Lock()
			codexAttempts++
			attempt := codexAttempts
			mu.Unlock()
			if attempt == 1 {
				return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("login expired", ErrTypeAuthExpired, nil)
			}
		}
		return ReviewerTaskResult{
			Reviewer:  in.Reviewer,
			SessionID: string(in.Reviewer) + "-sess-ok",
		}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, in FinalizeAuditInput) (FinalizeAuditResult, error) {
		mu.Lock()
		finalizedInputs = append(finalizedInputs, in)
		mu.Unlock()
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	unknownCB := &testUpdateCallbacks{}
	retryCB := &testUpdateCallbacks{}

	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateRetryReviewer, "retry-unknown", unknownCB, RetryReviewerRequest{Reviewer: Reviewer("unknown")})
		env.UpdateWorkflow(UpdateRetryReviewer, "retry-codex", retryCB, RetryReviewerRequest{Reviewer: ReviewerCodex})
	}, time.Second)

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, 2*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_partial",
		ReviewID:    "rev_partial",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
		IdleTimeout: time.Hour,
	})

	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if out.NodeStatus[NodeKeyAgyGeneral] != ReviewerStatusCompleted || out.NodeStatus[NodeKeyCodexFull] != ReviewerStatusCompleted {
		t.Fatalf("expected both completed after retry, got %+v", out.NodeStatus)
	}
	if acc, rejErr, _, _ := unknownCB.snapshot(); acc || rejErr == nil {
		t.Fatalf("expected unknown reviewer retry Update rejected, accepted=%v err=%v", acc, rejErr)
	}
	if acc, rejErr, comp, compErr := retryCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("expected codex retry Update completed, accepted=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}

	mu.Lock()
	defer mu.Unlock()
	if codexAttempts != 2 || len(finalizedInputs) != 2 {
		t.Fatalf("codexAttempts=%d finalizedInputs=%d, want 2 and 2", codexAttempts, len(finalizedInputs))
	}
	if len(finalizedInputs[0].FailedReviewers) != 1 || finalizedInputs[0].FailedReviewers[0].Reviewer != ReviewerCodex {
		t.Fatalf("expected pass 1 finalize to report codex failure, got %+v", finalizedInputs[0].FailedReviewers)
	}
	if len(finalizedInputs[1].FailedReviewers) != 0 {
		t.Fatalf("expected retry finalize to clear failed reviewers, got %+v", finalizedInputs[1].FailedReviewers)
	}
}

func TestReviewAuditWorkflowContinueAsNewCarriesStateAndResumes(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	registerGraphPassThroughActivities(env)

	var (
		mu            sync.Mutex
		codexAttempts int
	)
	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerCodex {
			mu.Lock()
			codexAttempts++
			attempt := codexAttempts
			mu.Unlock()
			if attempt == 1 {
				return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("codex auth expired", ErrTypeAuthExpired, nil)
			}
			return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: "codex-sess-2"}, nil
		}
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: "agy-sess-1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	retryCB := &testUpdateCallbacks{}
	env.RegisterDelayedCallback(func() {
		env.SetContinueAsNewSuggested(true)
		env.UpdateWorkflow(UpdateRetryReviewer, "upd-can", retryCB, RetryReviewerRequest{
			NodeKey:  NodeKeyCodexFull,
			Reviewer: ReviewerCodex,
		})
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_can",
		ReviewID:    "rev_can",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
		IdleTimeout: time.Hour,
	})

	wfErr := env.GetWorkflowError()
	var canErr *workflow.ContinueAsNewError
	if !errors.As(wfErr, &canErr) {
		t.Fatalf("expected ContinueAsNewError after interactive update finishes, got %v", wfErr)
	}
	if acc, rejErr, comp, compErr := retryCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("expected retry Update finished before ContinueAsNew, accepted=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}

	var nextIn ReviewAuditInput
	if err := converter.GetDefaultDataConverter().FromPayloads(canErr.Input, &nextIn); err != nil {
		t.Fatalf("decode ContinueAsNew input: %v", err)
	}
	if !nextIn.Continued || nextIn.PriorSessions != nil || nextIn.NodeStatus[NodeKeyCodexFull] != ReviewerStatusCompleted || nextIn.NodeSessions[NodeKeyCodexFull] != "codex-sess-2" || nextIn.NodeSessions[NodeKeyAgyGeneral] != "agy-sess-1" {
		t.Fatalf("unexpected ContinueAsNew handoff input: %+v", nextIn)
	}
	if _, hasBareCodex := nextIn.NodeStatus[string(ReviewerCodex)]; hasBareCodex {
		t.Fatalf("phantom bare codex key in ContinueAsNew NodeStatus: %+v", nextIn.NodeStatus)
	}
	if _, hasBareAgy := nextIn.NodeStatus[string(ReviewerAgy)]; hasBareAgy {
		t.Fatalf("phantom bare agy key in ContinueAsNew NodeStatus: %+v", nextIn.NodeStatus)
	}

	// Execute the continued run and verify Pass 1 is skipped and interactive Updates work immediately.
	env2 := suite.NewTestWorkflowEnvironment()
	pass1Called := false
	env2.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		pass1Called = true
		return ReviewerTaskResult{Reviewer: in.Reviewer}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env2.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})
	env2.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	env2.RegisterDelayedCallback(func() {
		env2.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done_after_can"})
	}, time.Second)

	env2.ExecuteWorkflow(ReviewAuditWorkflow, nextIn)
	if err := env2.GetWorkflowError(); err != nil {
		t.Fatalf("continued workflow error: %v", err)
	}
	if pass1Called {
		t.Fatal("expected continued run to skip Pass 1 fan-out")
	}
	var out2 AuditWorkflowState
	if err := env2.GetWorkflowResult(&out2); err != nil {
		t.Fatalf("GetWorkflowResult(continued): %v", err)
	}
	if out2.Phase != WorkflowPhaseCompleted || out2.CompletedReason != "done_after_can" || out2.NodeSessions[NodeKeyAgyGeneral] != "agy-sess-1" || out2.NodeSessions[NodeKeyCodexFull] != "codex-sess-2" {
		t.Fatalf("unexpected continued final state: %+v", out2)
	}
}

func TestReviewAuditWorkflowIdleTimeoutCancelsAudit(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	registerGraphPassThroughActivities(env)

	var (
		mu          sync.Mutex
		cancelInput CancelAuditInput
		cancelCalls int
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: "agy-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})
	env.RegisterActivityWithOptions(func(_ context.Context, in CancelAuditInput) error {
		mu.Lock()
		cancelCalls++
		cancelInput = in
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_idle",
		ReviewID:    "rev_idle",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy},
		IdleTimeout: 5 * time.Second,
	})

	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if out.CompletedReason != "idle_timeout" || out.Phase != WorkflowPhaseCompleted {
		t.Fatalf("unexpected idle timeout final state: %+v", out)
	}
	mu.Lock()
	defer mu.Unlock()
	if cancelCalls != 1 || cancelInput.AuditID != "aud_idle" || cancelInput.Reason == "" {
		t.Fatalf("expected CancelAudit called once on idle_timeout, calls=%d arg=%+v", cancelCalls, cancelInput)
	}
}

func TestReviewAuditWorkflowActivityCanceledDoesNotCancelWorkflow(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	registerGraphPassThroughActivities(env)

	var (
		mu              sync.Mutex
		cancelCalls     int
		finalizedInputs []FinalizeAuditInput
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerCodex {
			return ReviewerTaskResult{}, temporal.NewCanceledError("activity-level cancellation")
		}
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: "agy-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env.RegisterActivityWithOptions(func(_ context.Context, in FinalizeAuditInput) (FinalizeAuditResult, error) {
		mu.Lock()
		finalizedInputs = append(finalizedInputs, in)
		mu.Unlock()
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})
	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		mu.Lock()
		cancelCalls++
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "approved"})
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_act_cancel",
		ReviewID:    "rev_act_cancel",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
		IdleTimeout: time.Hour,
	})

	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if out.Phase != WorkflowPhaseCompleted || out.NodeStatus[NodeKeyCodexFull] != ReviewerStatusFailed || out.NodeStatus[NodeKeyAgyGeneral] != ReviewerStatusCompleted {
		t.Fatalf("unexpected final state: %+v", out)
	}
	mu.Lock()
	defer mu.Unlock()
	if cancelCalls != 0 {
		t.Fatalf("expected CancelAudit NOT called for activity-only CanceledError, got %d", cancelCalls)
	}
	if len(finalizedInputs) != 1 || len(finalizedInputs[0].FailedReviewers) != 1 || finalizedInputs[0].FailedReviewers[0].Reviewer != ReviewerCodex {
		t.Fatalf("expected codex recorded in FinalizeAudit FailedReviewers, got %+v", finalizedInputs)
	}
}

func TestReviewAuditWorkflowCancelCallsCleanup(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	registerGraphPassThroughActivities(env)

	var (
		mu             sync.Mutex
		cancelCalled   bool
		cancelAuditArg CancelAuditInput
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: string(in.Reviewer) + "-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, in CancelAuditInput) error {
		mu.Lock()
		cancelCalled = true
		cancelAuditArg = in
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	env.RegisterDelayedCallback(func() {
		env.CancelWorkflow()
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_cancel",
		ReviewID:    "rev_cancel",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy},
		IdleTimeout: time.Hour,
	})

	err := env.GetWorkflowError()
	if err == nil {
		t.Fatal("expected cancellation error")
	}
	if _, ok := errors.AsType[*temporal.CanceledError](err); !ok {
		t.Fatalf("expected temporal.CanceledError, got %v", err)
	}

	mu.Lock()
	defer mu.Unlock()
	if !cancelCalled || cancelAuditArg.AuditID != "aud_cancel" {
		t.Fatalf("expected CancelAudit activity to run, called=%v arg=%+v", cancelCalled, cancelAuditArg)
	}
}

func TestClientWorkflowURL(t *testing.T) {
	t.Parallel()

	c := &Client{namespace: "default", uiURL: "https://temporal.lab.rustatian.me"}
	if got := c.WorkflowURL("wf-1", "run-2"); got != "https://temporal.lab.rustatian.me/namespaces/default/workflows/wf-1/run-2/history" {
		t.Fatalf("WorkflowURL(wf-1, run-2) = %q", got)
	}
	if got := c.WorkflowURL("wf-1", ""); got != "https://temporal.lab.rustatian.me/namespaces/default/workflows/wf-1" {
		t.Fatalf("WorkflowURL(wf-1, empty) = %q", got)
	}
}

type fakeUpdateHandle struct {
	getFn func(ctx context.Context, valuePtr any) error
}

func (f *fakeUpdateHandle) WorkflowID() string { return "wf-1" }
func (f *fakeUpdateHandle) RunID() string      { return "run-1" }
func (f *fakeUpdateHandle) UpdateID() string   { return "upd-1" }
func (f *fakeUpdateHandle) Get(ctx context.Context, valuePtr any) error {
	return f.getFn(ctx, valuePtr)
}

type fakeTemporalUpdateClient struct {
	client.Client
	handle client.WorkflowUpdateHandle
	err    error
}

func (f *fakeTemporalUpdateClient) UpdateWorkflow(_ context.Context, _ client.UpdateWorkflowOptions) (client.WorkflowUpdateHandle, error) {
	return f.handle, f.err
}

func TestClientUpdateMethodsDetectValidatorRejection(t *testing.T) {
	t.Parallel()

	rejErr := temporal.NewNonRetryableApplicationError("reviewer has not completed review yet", ErrTypeUpdateRejected, nil)
	handlerInvalidErr := temporal.NewNonRetryableApplicationError("finding not found during activity", ErrTypeInvalidInput, nil)
	unexpectedErr := errors.New("temporal frontend unavailable")

	cases := []struct {
		name      string
		handle    client.WorkflowUpdateHandle
		updateErr error
		wantErr   error
	}{
		{
			name: "validator_rejected_inside_completed_handle_returns_error",
			handle: &fakeUpdateHandle{getFn: func(_ context.Context, _ any) error {
				return rejErr
			}},
			wantErr: rejErr,
		},
		{
			name: "accepted_completed_handler_invalid_input_returns_nil",
			handle: &fakeUpdateHandle{getFn: func(_ context.Context, _ any) error {
				return handlerInvalidErr
			}},
		},
		{
			name: "accepted_completed_handler_generic_error_returns_nil",
			handle: &fakeUpdateHandle{getFn: func(_ context.Context, _ any) error {
				return unexpectedErr
			}},
		},
		{
			name: "accepted_in_flight_timeout_or_canceled_returns_nil",
			handle: &fakeUpdateHandle{getFn: func(ctx context.Context, _ any) error {
				if ctx.Err() == nil {
					return errors.New("expected probe context to be pre-canceled")
				}
				return client.NewWorkflowUpdateServiceTimeoutOrCanceledError(ctx.Err())
			}},
		},
		{
			name: "accepted_in_flight_context_canceled_returns_nil",
			handle: &fakeUpdateHandle{getFn: func(ctx context.Context, _ any) error {
				return ctx.Err()
			}},
		},
		{
			name: "completed_synchronously_nil_returns_nil",
			handle: &fakeUpdateHandle{getFn: func(_ context.Context, _ any) error {
				return nil
			}},
		},
		{
			name:      "direct_rpc_error_propagates",
			updateErr: unexpectedErr,
			wantErr:   unexpectedErr,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			c := &Client{tc: &fakeTemporalUpdateClient{handle: tc.handle, err: tc.updateErr}}

			got := c.RequestRetryNode(t.Context(), "wf-1", "run-1", NodeKeyCodexFull, ReviewerCodex)
			if tc.wantErr == nil {
				if got != nil {
					t.Fatalf("RequestRetryNode() unexpected error: %v", got)
				}
				return
			}
			if !errors.Is(got, tc.wantErr) {
				t.Fatalf("RequestRetryNode() err = %v, want %v", got, tc.wantErr)
			}
		})
	}
}

func TestReviewAuditWorkflowFinalizeReconcilesCompletedReviewer(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	registerGraphPassThroughActivities(env)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerCodex {
			return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("activity timeout after server commit", ErrTypeAuthExpired, nil)
		}
		return ReviewerTaskResult{Reviewer: ReviewerAgy, SessionID: "agy-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{
			CompletedNodeSessions: map[string]string{
				NodeKeyAgyGeneral: "agy-s1",
				NodeKeyCodexFull:  "codex-db-sess",
			},
		}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "approved"})
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_reconcile",
		ReviewID:    "rev_reconcile",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
		IdleTimeout: time.Hour,
	})

	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if out.NodeStatus[NodeKeyCodexFull] != ReviewerStatusCompleted || out.NodeSessions[NodeKeyCodexFull] != "codex-db-sess" {
		t.Fatalf("expected codex reconciled to completed with codex-db-sess, got status=%q session=%q", out.NodeStatus[NodeKeyCodexFull], out.NodeSessions[NodeKeyCodexFull])
	}
}

func TestReviewAuditWorkflowFinalizeOutcomeClosesImmediately(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name       string
		outcome    FinalizeOutcome
		sendSignal bool
		wantPhase  WorkflowPhase
		wantReason string
	}{
		{
			name:       "completed_after_initial_pass",
			outcome:    FinalizeOutcomeCompleted,
			wantPhase:  WorkflowPhaseCompleted,
			wantReason: "completed",
		},
		{
			name:       "cancelled_after_initial_pass",
			outcome:    FinalizeOutcomeCancelled,
			wantPhase:  WorkflowPhaseCancelled,
			wantReason: "cancelled",
		},
		{
			name:       "interactive_stays_open_until_signal",
			outcome:    FinalizeOutcomeInteractive,
			sendSignal: true,
			wantPhase:  WorkflowPhaseCompleted,
			wantReason: "approved",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			var suite testsuite.WorkflowTestSuite
			env := suite.NewTestWorkflowEnvironment()
			registerGraphPassThroughActivities(env)

			var (
				mu          sync.Mutex
				cancelCalls int
			)
			env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
				return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: string(in.Reviewer) + "-s1"}, nil
			}, activity.RegisterOptions{Name: ActivityRunReviewer})
			env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
				return FinalizeAuditResult{Outcome: tc.outcome}, nil
			}, activity.RegisterOptions{Name: ActivityFinalizeAudit})
			env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
				mu.Lock()
				cancelCalls++
				mu.Unlock()
				return nil
			}, activity.RegisterOptions{Name: ActivityCancelAudit})

			if tc.sendSignal {
				env.RegisterDelayedCallback(func() {
					raw, err := env.QueryWorkflow(QueryAuditState)
					if err != nil {
						t.Errorf("QueryWorkflow(get_state): %v", err)
						return
					}
					var st AuditWorkflowState
					if err := raw.Get(&st); err != nil {
						t.Errorf("decode AuditWorkflowState: %v", err)
						return
					}
					if st.Phase != WorkflowPhaseInteractive {
						t.Errorf("phase = %q, want %q", st.Phase, WorkflowPhaseInteractive)
					}
					env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "approved"})
				}, time.Second)
			}

			startTime := env.Now()
			env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
				AuditID:     "aud_outcome_" + tc.name,
				ReviewID:    "rev_outcome",
				Revision:    1,
				Mode:        AuditModeFull,
				Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
				IdleTimeout: time.Hour,
			})

			if !env.IsWorkflowCompleted() {
				t.Fatal("expected workflow to complete")
			}
			if err := env.GetWorkflowError(); err != nil {
				t.Fatalf("workflow error: %v", err)
			}
			var out AuditWorkflowState
			if err := env.GetWorkflowResult(&out); err != nil {
				t.Fatalf("GetWorkflowResult: %v", err)
			}
			if out.Phase != tc.wantPhase || out.CompletedReason != tc.wantReason {
				t.Fatalf("final state = %+v, want phase=%q reason=%q", out, tc.wantPhase, tc.wantReason)
			}
			if elapsed := env.Now().Sub(startTime); elapsed >= time.Minute {
				t.Fatalf("elapsed = %v, expected immediate completion without idle timer", elapsed)
			}
			mu.Lock()
			defer mu.Unlock()
			if cancelCalls != 0 {
				t.Fatalf("cancelCalls = %d, want 0", cancelCalls)
			}
		})
	}
}

func TestReviewAuditWorkflowRetryFinalizeCompletedClosesLoop(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	registerGraphPassThroughActivities(env)

	var (
		mu            sync.Mutex
		codexAttempts int
		finalizeCalls int
		cancelCalls   int
	)
	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerCodex {
			mu.Lock()
			codexAttempts++
			attempt := codexAttempts
			mu.Unlock()
			if attempt == 1 {
				return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("login expired", ErrTypeAuthExpired, nil)
			}
		}
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: string(in.Reviewer) + "-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		mu.Lock()
		finalizeCalls++
		call := finalizeCalls
		mu.Unlock()
		if call == 1 {
			return FinalizeAuditResult{Outcome: FinalizeOutcomeInteractive}, nil
		}
		return FinalizeAuditResult{Outcome: FinalizeOutcomeCompleted}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})
	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		mu.Lock()
		cancelCalls++
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	retryCB := &testUpdateCallbacks{}
	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateRetryReviewer, "retry-codex-complete", retryCB, RetryReviewerRequest{Reviewer: ReviewerCodex})
	}, time.Second)

	startTime := env.Now()
	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_retry_close",
		ReviewID:    "rev_retry_close",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
		IdleTimeout: time.Hour,
	})

	if !env.IsWorkflowCompleted() {
		t.Fatal("expected workflow to complete")
	}
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if out.Phase != WorkflowPhaseCompleted || out.CompletedReason != "completed" {
		t.Fatalf("final state = %+v, want phase=completed reason=completed", out)
	}
	if elapsed := env.Now().Sub(startTime); elapsed >= time.Minute {
		t.Fatalf("elapsed = %v, expected immediate close after retry finalization", elapsed)
	}
	if acc, rejErr, comp, compErr := retryCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("retry update callback = (acc=%v rej=%v comp=%v compErr=%v), want accepted and completed nil", acc, rejErr, comp, compErr)
	}
	mu.Lock()
	defer mu.Unlock()
	if cancelCalls != 0 {
		t.Fatalf("cancelCalls = %d, want 0", cancelCalls)
	}
}

type fakeTemporalCloseClient struct {
	client.Client
	signalErr error
	cancelErr error
}

func (f *fakeTemporalCloseClient) SignalWorkflow(_ context.Context, _, _, _ string, _ any) error {
	return f.signalErr
}

func (f *fakeTemporalCloseClient) CancelWorkflowWithOptions(_ context.Context, _ client.CancelWorkflowOptions) error {
	return f.cancelErr
}

func TestClientCloseMethodsIgnoreAlreadyClosedErrors(t *testing.T) {
	t.Parallel()

	unavailableErr := serviceerror.NewUnavailable("frontend down")
	cases := []struct {
		name      string
		call      func(c *Client) error
		signalErr error
		cancelErr error
		wantErr   error
	}{
		{
			name:      "signal_not_found_returns_nil",
			call:      func(c *Client) error { return c.SignalComplete(t.Context(), "wf-1", "run-1", "done") },
			signalErr: serviceerror.NewNotFound("workflow execution already completed"),
		},
		{
			name:      "signal_unavailable_propagates",
			call:      func(c *Client) error { return c.SignalComplete(t.Context(), "wf-1", "run-1", "done") },
			signalErr: unavailableErr,
			wantErr:   unavailableErr,
		},
		{
			name:      "cancel_not_found_returns_nil",
			call:      func(c *Client) error { return c.CancelAudit(t.Context(), "wf-1", "run-1") },
			cancelErr: serviceerror.NewNotFound("workflow execution already completed"),
		},
		{
			name:      "cancel_already_requested_returns_nil",
			call:      func(c *Client) error { return c.CancelAudit(t.Context(), "wf-1", "run-1") },
			cancelErr: serviceerror.NewCancellationAlreadyRequested("already requested"),
		},
		{
			name:      "cancel_unavailable_propagates",
			call:      func(c *Client) error { return c.CancelAudit(t.Context(), "wf-1", "run-1") },
			cancelErr: unavailableErr,
			wantErr:   unavailableErr,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			c := &Client{tc: &fakeTemporalCloseClient{signalErr: tc.signalErr, cancelErr: tc.cancelErr}}
			got := tc.call(c)
			if tc.wantErr == nil {
				if got != nil {
					t.Fatalf("unexpected error: %v", got)
				}
				return
			}
			if !errors.Is(got, tc.wantErr) {
				t.Fatalf("err = %v, want %v", got, tc.wantErr)
			}
		})
	}
}
