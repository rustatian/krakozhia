package reviewwf

import (
	"context"
	"errors"
	"slices"
	"sync"
	"testing"
	"time"

	commonpb "go.temporal.io/api/common/v1"
	enumspb "go.temporal.io/api/enums/v1"
	historypb "go.temporal.io/api/history/v1"
	taskqueuepb "go.temporal.io/api/taskqueue/v1"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/client"
	"go.temporal.io/sdk/converter"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
	"go.temporal.io/sdk/worker"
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

func TestReviewAuditWorkflowFanoutFollowupAndComplete(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu             sync.Mutex
		ranReviewers   []Reviewer
		followupInputs []FollowupTaskInput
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

	env.RegisterActivityWithOptions(func(_ context.Context, in FollowupTaskInput) (FollowupTaskResult, error) {
		mu.Lock()
		followupInputs = append(followupInputs, in)
		mu.Unlock()
		return FollowupTaskResult{
			Reviewer:  in.Reviewer,
			SessionID: in.SessionID,
		}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		mu.Lock()
		finalizedCalls++
		mu.Unlock()
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	invalidCB := &testUpdateCallbacks{}
	validCB := &testUpdateCallbacks{}

	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateFollowupRequest, "upd-invalid", invalidCB, FollowupRequest{
			FindingID: 0,
			Reviewer:  "",
			MessageID: 0,
		})
		env.UpdateWorkflow(UpdateFollowupRequest, "upd-valid", validCB, FollowupRequest{
			FindingID: 42,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorMainAgent,
			MessageID: 7,
		})
	}, time.Second)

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
		if st.Sessions[ReviewerCodex] != "codex-sess-1" || st.Sessions[ReviewerAgy] != "agy-sess-1" {
			t.Errorf("unexpected sessions in query: %+v", st.Sessions)
		}
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "approved"})
	}, 2*time.Second)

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

	if acc, rejErr, _, _ := invalidCB.snapshot(); acc || rejErr == nil {
		t.Fatalf("expected invalid followup Update to be rejected, accepted=%v err=%v", acc, rejErr)
	}
	if acc, rejErr, comp, compErr := validCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("expected valid followup Update to complete, accepted=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}

	mu.Lock()
	defer mu.Unlock()
	if len(ranReviewers) != 2 || finalizedCalls != 1 {
		t.Fatalf("ranReviewers=%v finalizedCalls=%d, want 2 and 1", ranReviewers, finalizedCalls)
	}
	if len(followupInputs) != 1 || followupInputs[0].SessionID != "codex-sess-1" || followupInputs[0].FindingID != 42 || followupInputs[0].MessageID != 7 {
		t.Fatalf("unexpected followup inputs: %+v", followupInputs)
	}
}

func TestReviewAuditWorkflowPartialFailureAndSingleReviewerRetry(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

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

	env.RegisterActivityWithOptions(func(_ context.Context, _ FollowupTaskInput) (FollowupTaskResult, error) {
		return FollowupTaskResult{}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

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
	if out.ReviewerStatus[ReviewerAgy] != ReviewerStatusCompleted || out.ReviewerStatus[ReviewerCodex] != ReviewerStatusCompleted {
		t.Fatalf("expected both completed after retry, got %+v", out.ReviewerStatus)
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

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerCodex {
			return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("codex auth expired", ErrTypeAuthExpired, nil)
		}
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: "agy-sess-1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, in FollowupTaskInput) (FollowupTaskResult, error) {
		return FollowupTaskResult{Reviewer: in.Reviewer, SessionID: "agy-sess-2"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	followCB := &testUpdateCallbacks{}
	env.RegisterDelayedCallback(func() {
		env.SetContinueAsNewSuggested(true)
		env.UpdateWorkflow(UpdateFollowupRequest, "upd-can", followCB, FollowupRequest{
			FindingID: 9,
			Reviewer:  ReviewerAgy,
			Author:    FollowupAuthorHuman,
			MessageID: 15,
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
	if acc, rejErr, comp, compErr := followCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("expected followup Update finished before ContinueAsNew, accepted=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}

	var nextIn ReviewAuditInput
	if err := converter.GetDefaultDataConverter().FromPayloads(canErr.Input, &nextIn); err != nil {
		t.Fatalf("decode ContinueAsNew input: %v", err)
	}
	if !nextIn.Continued || nextIn.PriorSessions[ReviewerAgy] != "agy-sess-2" || nextIn.ReviewerStatus[ReviewerCodex] != ReviewerStatusFailed || nextIn.FailedErrors[ReviewerCodex] == "" {
		t.Fatalf("unexpected ContinueAsNew handoff input: %+v", nextIn)
	}

	// Execute the continued run and verify Pass 1 is skipped and interactive Updates work immediately.
	env2 := suite.NewTestWorkflowEnvironment()
	pass1Called := false
	env2.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		pass1Called = true
		return ReviewerTaskResult{Reviewer: in.Reviewer}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env2.RegisterActivityWithOptions(func(_ context.Context, _ FollowupTaskInput) (FollowupTaskResult, error) {
		return FollowupTaskResult{Reviewer: ReviewerAgy, SessionID: "agy-sess-3"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})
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
	if out2.Phase != WorkflowPhaseCompleted || out2.CompletedReason != "done_after_can" || out2.Sessions[ReviewerAgy] != "agy-sess-2" {
		t.Fatalf("unexpected continued final state: %+v", out2)
	}
}

func TestReviewAuditWorkflowIdleTimeoutCancelsAudit(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu          sync.Mutex
		cancelInput CancelAuditInput
		cancelCalls int
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: "agy-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ FollowupTaskInput) (FollowupTaskResult, error) {
		return FollowupTaskResult{}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})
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
	env.RegisterActivityWithOptions(func(_ context.Context, _ FollowupTaskInput) (FollowupTaskResult, error) {
		return FollowupTaskResult{}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})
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
	if out.Phase != WorkflowPhaseCompleted || out.ReviewerStatus[ReviewerCodex] != ReviewerStatusFailed || out.ReviewerStatus[ReviewerAgy] != ReviewerStatusCompleted {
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

	var (
		mu             sync.Mutex
		cancelCalled   bool
		cancelAuditArg CancelAuditInput
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: string(in.Reviewer) + "-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FollowupTaskInput) (FollowupTaskResult, error) {
		return FollowupTaskResult{}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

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

func TestReviewAuditWorkflowReplayCompatibility(t *testing.T) {
	t.Parallel()

	dc := converter.GetDefaultDataConverter()
	mustPayloads := func(vals ...any) *commonpb.Payloads {
		p, err := dc.ToPayloads(vals...)
		if err != nil {
			t.Fatalf("ToPayloads: %v", err)
		}
		return p
	}

	in := ReviewAuditInput{
		AuditID:     "aud_replay",
		ReviewID:    "rev_replay",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy},
		IdleTimeout: time.Hour,
	}
	wfQueue := &taskqueuepb.TaskQueue{Name: DefaultWorkflowTaskQueue, Kind: enumspb.TASK_QUEUE_KIND_NORMAL}
	agyQueue := &taskqueuepb.TaskQueue{Name: ReviewerTaskQueue(ReviewerTaskQueuePrefix, ReviewerAgy), Kind: enumspb.TASK_QUEUE_KIND_NORMAL}

	hist := &historypb.History{
		Events: []*historypb.HistoryEvent{
			{
				EventId:   1,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_EXECUTION_STARTED,
				Attributes: &historypb.HistoryEvent_WorkflowExecutionStartedEventAttributes{
					WorkflowExecutionStartedEventAttributes: &historypb.WorkflowExecutionStartedEventAttributes{
						WorkflowType: &commonpb.WorkflowType{Name: "ReviewAuditWorkflow"},
						TaskQueue:    wfQueue,
						Input:        mustPayloads(in),
					},
				},
			},
			{
				EventId:   2,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskScheduledEventAttributes{
					WorkflowTaskScheduledEventAttributes: &historypb.WorkflowTaskScheduledEventAttributes{TaskQueue: wfQueue},
				},
			},
			{
				EventId:   3,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskStartedEventAttributes{
					WorkflowTaskStartedEventAttributes: &historypb.WorkflowTaskStartedEventAttributes{ScheduledEventId: 2},
				},
			},
			{
				EventId:   4,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskCompletedEventAttributes{
					WorkflowTaskCompletedEventAttributes: &historypb.WorkflowTaskCompletedEventAttributes{ScheduledEventId: 2, StartedEventId: 3},
				},
			},
			{
				EventId:   5,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_ActivityTaskScheduledEventAttributes{
					ActivityTaskScheduledEventAttributes: &historypb.ActivityTaskScheduledEventAttributes{
						ActivityId:                   "5",
						ActivityType:                 &commonpb.ActivityType{Name: ActivityRunReviewer},
						TaskQueue:                    agyQueue,
						WorkflowTaskCompletedEventId: 4,
					},
				},
			},
			{
				EventId:   6,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_ActivityTaskStartedEventAttributes{
					ActivityTaskStartedEventAttributes: &historypb.ActivityTaskStartedEventAttributes{ScheduledEventId: 5},
				},
			},
			{
				EventId:   7,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_ActivityTaskCompletedEventAttributes{
					ActivityTaskCompletedEventAttributes: &historypb.ActivityTaskCompletedEventAttributes{
						ScheduledEventId: 5,
						StartedEventId:   6,
						Result:           mustPayloads(ReviewerTaskResult{Reviewer: ReviewerAgy, SessionID: "agy-s1"}),
					},
				},
			},
			{
				EventId:   8,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskScheduledEventAttributes{
					WorkflowTaskScheduledEventAttributes: &historypb.WorkflowTaskScheduledEventAttributes{TaskQueue: wfQueue},
				},
			},
			{
				EventId:   9,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskStartedEventAttributes{
					WorkflowTaskStartedEventAttributes: &historypb.WorkflowTaskStartedEventAttributes{ScheduledEventId: 8},
				},
			},
			{
				EventId:   10,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskCompletedEventAttributes{
					WorkflowTaskCompletedEventAttributes: &historypb.WorkflowTaskCompletedEventAttributes{ScheduledEventId: 8, StartedEventId: 9},
				},
			},
			{
				EventId:   11,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_ActivityTaskScheduledEventAttributes{
					ActivityTaskScheduledEventAttributes: &historypb.ActivityTaskScheduledEventAttributes{
						ActivityId:                   "11",
						ActivityType:                 &commonpb.ActivityType{Name: ActivityFinalizeAudit},
						TaskQueue:                    wfQueue,
						WorkflowTaskCompletedEventId: 10,
					},
				},
			},
			{
				EventId:   12,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_ActivityTaskStartedEventAttributes{
					ActivityTaskStartedEventAttributes: &historypb.ActivityTaskStartedEventAttributes{ScheduledEventId: 11},
				},
			},
			{
				EventId:   13,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_ActivityTaskCompletedEventAttributes{
					ActivityTaskCompletedEventAttributes: &historypb.ActivityTaskCompletedEventAttributes{
						ScheduledEventId: 11,
						StartedEventId:   12,
					},
				},
			},
			{
				EventId:   14,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskScheduledEventAttributes{
					WorkflowTaskScheduledEventAttributes: &historypb.WorkflowTaskScheduledEventAttributes{TaskQueue: wfQueue},
				},
			},
			{
				EventId:   15,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskStartedEventAttributes{
					WorkflowTaskStartedEventAttributes: &historypb.WorkflowTaskStartedEventAttributes{ScheduledEventId: 14},
				},
			},
			{
				EventId:   16,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskCompletedEventAttributes{
					WorkflowTaskCompletedEventAttributes: &historypb.WorkflowTaskCompletedEventAttributes{ScheduledEventId: 14, StartedEventId: 15},
				},
			},
			{
				EventId:   17,
				EventType: enumspb.EVENT_TYPE_TIMER_STARTED,
				Attributes: &historypb.HistoryEvent_TimerStartedEventAttributes{
					TimerStartedEventAttributes: &historypb.TimerStartedEventAttributes{
						TimerId:                      "17",
						WorkflowTaskCompletedEventId: 16,
					},
				},
			},
			{
				EventId:   18,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_EXECUTION_SIGNALED,
				Attributes: &historypb.HistoryEvent_WorkflowExecutionSignaledEventAttributes{
					WorkflowExecutionSignaledEventAttributes: &historypb.WorkflowExecutionSignaledEventAttributes{
						SignalName: SignalCompleteAudit,
						Input:      mustPayloads(CompleteAuditSignal{Reason: "approved"}),
					},
				},
			},
			{
				EventId:   19,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskScheduledEventAttributes{
					WorkflowTaskScheduledEventAttributes: &historypb.WorkflowTaskScheduledEventAttributes{TaskQueue: wfQueue},
				},
			},
			{
				EventId:   20,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskStartedEventAttributes{
					WorkflowTaskStartedEventAttributes: &historypb.WorkflowTaskStartedEventAttributes{ScheduledEventId: 19},
				},
			},
			{
				EventId:   21,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskCompletedEventAttributes{
					WorkflowTaskCompletedEventAttributes: &historypb.WorkflowTaskCompletedEventAttributes{ScheduledEventId: 19, StartedEventId: 20},
				},
			},
			{
				EventId:   22,
				EventType: enumspb.EVENT_TYPE_TIMER_CANCELED,
				Attributes: &historypb.HistoryEvent_TimerCanceledEventAttributes{
					TimerCanceledEventAttributes: &historypb.TimerCanceledEventAttributes{
						TimerId:                      "17",
						StartedEventId:               17,
						WorkflowTaskCompletedEventId: 21,
					},
				},
			},
			{
				EventId:   23,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_EXECUTION_COMPLETED,
				Attributes: &historypb.HistoryEvent_WorkflowExecutionCompletedEventAttributes{
					WorkflowExecutionCompletedEventAttributes: &historypb.WorkflowExecutionCompletedEventAttributes{
						WorkflowTaskCompletedEventId: 21,
						Result: mustPayloads(AuditWorkflowState{
							AuditID:         "aud_replay",
							ReviewID:        "rev_replay",
							Revision:        1,
							Phase:           WorkflowPhaseCompleted,
							Sessions:        map[Reviewer]string{ReviewerAgy: "agy-s1"},
							ReviewerStatus:  map[Reviewer]ReviewerStatus{ReviewerAgy: ReviewerStatusCompleted},
							CompletedReason: "approved",
						}),
					},
				},
			},
		},
	}

	replayer, err := worker.NewWorkflowReplayerWithOptions(worker.WorkflowReplayerOptions{})
	if err != nil {
		t.Fatalf("NewWorkflowReplayerWithOptions: %v", err)
	}
	replayer.RegisterWorkflow(ReviewAuditWorkflow)
	if err := replayer.ReplayWorkflowHistory(nil, hist); err != nil {
		t.Fatalf("ReplayWorkflowHistory: %v", err)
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

			gotFollow := c.RequestFollowup(t.Context(), "wf-1", "run-1", FollowupRequest{
				FindingID: 3,
				Reviewer:  ReviewerCodex,
				Author:    FollowupAuthorHuman,
				MessageID: 1,
			})
			gotRetry := c.RequestRetryReviewer(t.Context(), "wf-1", "run-1", ReviewerCodex)

			for label, got := range map[string]error{"RequestFollowup": gotFollow, "RequestRetryReviewer": gotRetry} {
				if tc.wantErr == nil {
					if got != nil {
						t.Fatalf("%s() unexpected error: %v", label, got)
					}
					continue
				}
				if !errors.Is(got, tc.wantErr) {
					t.Fatalf("%s() err = %v, want %v", label, got, tc.wantErr)
				}
			}
		})
	}
}

func TestReviewAuditWorkflowHumanFollowupWhileOtherReviewerRunning(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu             sync.Mutex
		agyTaskToken   []byte
		followupInputs []FollowupTaskInput
		finalizedCalls int
	)

	env.RegisterActivityWithOptions(func(ctx context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerAgy {
			mu.Lock()
			agyTaskToken = slices.Clone(activity.GetInfo(ctx).TaskToken)
			mu.Unlock()
			return ReviewerTaskResult{}, activity.ErrResultPending
		}
		return ReviewerTaskResult{
			Reviewer:  ReviewerCodex,
			SessionID: "codex-fast-1",
		}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, in FollowupTaskInput) (FollowupTaskResult, error) {
		mu.Lock()
		followupInputs = append(followupInputs, in)
		mu.Unlock()
		return FollowupTaskResult{
			Reviewer:  in.Reviewer,
			SessionID: in.SessionID,
		}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		mu.Lock()
		finalizedCalls++
		mu.Unlock()
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	humanCodexCB := &testUpdateCallbacks{}
	humanAgyCB := &testUpdateCallbacks{}
	mainRebutCodexCB := &testUpdateCallbacks{}

	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateFollowupRequest, "human-codex-early", humanCodexCB, FollowupRequest{
			FindingID: 3,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorHuman,
			MessageID: 1,
		})
		env.UpdateWorkflow(UpdateFollowupRequest, "human-agy-running", humanAgyCB, FollowupRequest{
			FindingID: 4,
			Reviewer:  ReviewerAgy,
			Author:    FollowupAuthorHuman,
			MessageID: 2,
		})
		env.UpdateWorkflow(UpdateFollowupRequest, "main-rebut-early", mainRebutCodexCB, FollowupRequest{
			FindingID: 3,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorMainAgent,
			MessageID: 3,
		})
	}, time.Second)

	env.RegisterDelayedCallback(func() {
		mu.Lock()
		tok := slices.Clone(agyTaskToken)
		mu.Unlock()
		if len(tok) == 0 {
			t.Error("expected agy task token captured before async completion")
			return
		}
		if err := env.CompleteActivity(tok, ReviewerTaskResult{
			Reviewer:  ReviewerAgy,
			SessionID: "agy-slow-1",
		}, nil); err != nil {
			t.Errorf("CompleteActivity(agy): %v", err)
		}
	}, 2*time.Second)

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "approved"})
	}, 3*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_early_ask",
		ReviewID:    "rev_early_ask",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
		IdleTimeout: time.Hour,
	})

	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}

	if acc, rejErr, comp, compErr := humanCodexCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("expected human question on completed codex accepted during Pass 1, accepted=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}
	if acc, rejErr, _, _ := humanAgyCB.snapshot(); acc || rejErr == nil {
		t.Fatalf("expected human question on still-running agy rejected, accepted=%v err=%v", acc, rejErr)
	} else if appErr, ok := errors.AsType[*temporal.ApplicationError](rejErr); !ok || appErr.Type() != ErrTypeUpdateRejected {
		t.Fatalf("expected ErrTypeUpdateRejected for running agy, got %v", rejErr)
	}
	if acc, rejErr, _, _ := mainRebutCodexCB.snapshot(); acc || rejErr == nil {
		t.Fatalf("expected main_agent rebuttal during Pass 1 rejected, accepted=%v err=%v", acc, rejErr)
	} else if appErr, ok := errors.AsType[*temporal.ApplicationError](rejErr); !ok || appErr.Type() != ErrTypeUpdateRejected {
		t.Fatalf("expected ErrTypeUpdateRejected for early main_agent rebuttal, got %v", rejErr)
	}

	mu.Lock()
	defer mu.Unlock()
	if finalizedCalls != 1 {
		t.Fatalf("finalizedCalls = %d, want 1", finalizedCalls)
	}
	if len(followupInputs) != 1 || followupInputs[0].Reviewer != ReviewerCodex || followupInputs[0].SessionID != "codex-fast-1" {
		t.Fatalf("unexpected followupInputs: %+v", followupInputs)
	}
}

func TestReviewAuditWorkflowDrainsEarlyHumanFollowupWhenFinalizeFails(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu                sync.Mutex
		agyTaskToken      []byte
		followupTaskToken []byte
	)

	env.RegisterActivityWithOptions(func(ctx context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerAgy {
			mu.Lock()
			agyTaskToken = slices.Clone(activity.GetInfo(ctx).TaskToken)
			mu.Unlock()
			return ReviewerTaskResult{}, activity.ErrResultPending
		}
		return ReviewerTaskResult{Reviewer: ReviewerCodex, SessionID: "codex-fast-1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(ctx context.Context, _ FollowupTaskInput) (FollowupTaskResult, error) {
		mu.Lock()
		followupTaskToken = slices.Clone(activity.GetInfo(ctx).TaskToken)
		mu.Unlock()
		return FollowupTaskResult{}, activity.ErrResultPending
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, temporal.NewNonRetryableApplicationError("finalize auth expired", ErrTypeAuthExpired, nil)
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	humanCB := &testUpdateCallbacks{}
	lateCB := &testUpdateCallbacks{}

	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateFollowupRequest, "human-early-drain", humanCB, FollowupRequest{
			FindingID: 5,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorHuman,
			MessageID: 11,
		})
	}, time.Second)

	env.RegisterDelayedCallback(func() {
		mu.Lock()
		tok := slices.Clone(agyTaskToken)
		mu.Unlock()
		if len(tok) == 0 {
			t.Error("expected agy task token captured")
			return
		}
		if err := env.CompleteActivity(tok, ReviewerTaskResult{Reviewer: ReviewerAgy, SessionID: "agy-1"}, nil); err != nil {
			t.Errorf("CompleteActivity(agy): %v", err)
		}
	}, 2*time.Second)

	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateFollowupRequest, "human-while-draining", lateCB, FollowupRequest{
			FindingID: 5,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorHuman,
			MessageID: 12,
		})
		mu.Lock()
		tok := slices.Clone(followupTaskToken)
		mu.Unlock()
		if len(tok) == 0 {
			t.Error("expected followup task token captured before drain")
			return
		}
		if err := env.CompleteActivity(tok, FollowupTaskResult{Reviewer: ReviewerCodex, SessionID: "codex-fast-2"}, nil); err != nil {
			t.Errorf("CompleteActivity(followup): %v", err)
		}
	}, 3*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_drain",
		ReviewID:    "rev_drain",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
		IdleTimeout: time.Hour,
	})

	if env.GetWorkflowError() == nil {
		t.Fatal("expected workflow to return finalize error after draining early followup")
	}
	if acc, rejErr, comp, compErr := humanCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("expected early human followup to drain before workflow exit, accepted=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}
	if acc, rejErr, _, _ := lateCB.snapshot(); acc || rejErr == nil {
		t.Fatalf("expected follow-up submitted during drain to be rejected, accepted=%v err=%v", acc, rejErr)
	}
}

func TestReviewAuditWorkflowFinalizeReconcilesCompletedReviewer(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu             sync.Mutex
		followupInputs []FollowupTaskInput
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerCodex {
			return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("activity timeout after server commit", ErrTypeAuthExpired, nil)
		}
		return ReviewerTaskResult{Reviewer: ReviewerAgy, SessionID: "agy-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, in FollowupTaskInput) (FollowupTaskResult, error) {
		mu.Lock()
		followupInputs = append(followupInputs, in)
		mu.Unlock()
		return FollowupTaskResult{Reviewer: in.Reviewer, SessionID: in.SessionID}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{
			CompletedSessions: map[Reviewer]string{
				ReviewerAgy:   "agy-s1",
				ReviewerCodex: "codex-db-sess",
			},
		}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	codexCB := &testUpdateCallbacks{}
	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateFollowupRequest, "codex-after-reconcile", codexCB, FollowupRequest{
			FindingID: 8,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorHuman,
			MessageID: 21,
		})
	}, time.Second)

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "approved"})
	}, 2*time.Second)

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
	if out.ReviewerStatus[ReviewerCodex] != ReviewerStatusCompleted || out.Sessions[ReviewerCodex] != "codex-db-sess" {
		t.Fatalf("expected codex reconciled to completed with codex-db-sess, got status=%q session=%q", out.ReviewerStatus[ReviewerCodex], out.Sessions[ReviewerCodex])
	}
	if acc, rejErr, comp, compErr := codexCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("expected codex followup accepted after reconcile, accepted=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}
	mu.Lock()
	defer mu.Unlock()
	if len(followupInputs) != 1 || followupInputs[0].SessionID != "codex-db-sess" {
		t.Fatalf("unexpected followupInputs: %+v", followupInputs)
	}
}

func TestReviewAuditWorkflowHumanFollowupFailureRecordsFailFollowup(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu              sync.Mutex
		failInputs      []FailFollowupInput
		rebuttalFailArg string
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: "codex-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FollowupTaskInput) (FollowupTaskResult, error) {
		return FollowupTaskResult{}, temporal.NewNonRetryableApplicationError("codex token expired", ErrTypeAuthExpired, nil)
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, in FinalizeAuditInput) (FinalizeAuditResult, error) {
		if in.RebuttalFailure != "" {
			mu.Lock()
			rebuttalFailArg = in.RebuttalFailure
			mu.Unlock()
		}
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, in FailFollowupInput) error {
		mu.Lock()
		failInputs = append(failInputs, in)
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityFailFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	humanCB := &testUpdateCallbacks{}
	mainCB := &testUpdateCallbacks{}
	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateFollowupRequest, "human-fail", humanCB, FollowupRequest{
			FindingID: 9,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorHuman,
			MessageID: 44,
		})
		env.UpdateWorkflow(UpdateFollowupRequest, "main-fail", mainCB, FollowupRequest{
			FindingID: 9,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorMainAgent,
			MessageID: 45,
		})
	}, time.Second)

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, 2*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_fail_followup",
		ReviewID:    "rev_fail_followup",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerCodex},
		IdleTimeout: time.Hour,
	})

	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	if acc, rejErr, comp, compErr := humanCB.snapshot(); !acc || rejErr != nil || !comp || compErr == nil {
		t.Fatalf("expected failed human followup accepted and completed with error, accepted=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}
	if acc, rejErr, comp, compErr := mainCB.snapshot(); !acc || rejErr != nil || !comp || compErr == nil {
		t.Fatalf("expected failed main_agent rebuttal accepted and completed with error, accepted=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}

	mu.Lock()
	defer mu.Unlock()
	if len(failInputs) != 1 || failInputs[0].FindingID != 9 || failInputs[0].MessageID != 44 || failInputs[0].Reviewer != ReviewerCodex || failInputs[0].Error == "" {
		t.Fatalf("expected exactly 1 FailFollowup call for human message 44, got %+v", failInputs)
	}
	if rebuttalFailArg == "" {
		t.Fatal("expected main_agent rebuttal failure to report RebuttalFailure via FinalizeAudit")
	}
}

func TestReviewAuditWorkflowReplayPass1CompleteAndCancelInSameTask(t *testing.T) {
	t.Parallel()

	dc := converter.GetDefaultDataConverter()
	mustPayloads := func(vals ...any) *commonpb.Payloads {
		p, err := dc.ToPayloads(vals...)
		if err != nil {
			t.Fatalf("ToPayloads: %v", err)
		}
		return p
	}

	in := ReviewAuditInput{
		AuditID:     "aud_replay_cancel",
		ReviewID:    "rev_replay_cancel",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerAgy, ReviewerCodex},
		IdleTimeout: time.Hour,
	}
	wfQueue := &taskqueuepb.TaskQueue{Name: DefaultWorkflowTaskQueue, Kind: enumspb.TASK_QUEUE_KIND_NORMAL}
	agyQueue := &taskqueuepb.TaskQueue{Name: ReviewerTaskQueue(ReviewerTaskQueuePrefix, ReviewerAgy), Kind: enumspb.TASK_QUEUE_KIND_NORMAL}
	codexQueue := &taskqueuepb.TaskQueue{Name: ReviewerTaskQueue(ReviewerTaskQueuePrefix, ReviewerCodex), Kind: enumspb.TASK_QUEUE_KIND_NORMAL}

	// Historical replay where both reviewers complete and WorkflowExecutionCancelRequested arrives
	// in the same Workflow Task: replay must finish draining both completed futures before CancelAudit.
	hist := &historypb.History{
		Events: []*historypb.HistoryEvent{
			{
				EventId:   1,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_EXECUTION_STARTED,
				Attributes: &historypb.HistoryEvent_WorkflowExecutionStartedEventAttributes{
					WorkflowExecutionStartedEventAttributes: &historypb.WorkflowExecutionStartedEventAttributes{
						WorkflowType: &commonpb.WorkflowType{Name: "ReviewAuditWorkflow"},
						TaskQueue:    wfQueue,
						Input:        mustPayloads(in),
					},
				},
			},
			{
				EventId:   2,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskScheduledEventAttributes{
					WorkflowTaskScheduledEventAttributes: &historypb.WorkflowTaskScheduledEventAttributes{TaskQueue: wfQueue},
				},
			},
			{
				EventId:   3,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskStartedEventAttributes{
					WorkflowTaskStartedEventAttributes: &historypb.WorkflowTaskStartedEventAttributes{ScheduledEventId: 2},
				},
			},
			{
				EventId:   4,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskCompletedEventAttributes{
					WorkflowTaskCompletedEventAttributes: &historypb.WorkflowTaskCompletedEventAttributes{ScheduledEventId: 2, StartedEventId: 3},
				},
			},
			{
				EventId:   5,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_ActivityTaskScheduledEventAttributes{
					ActivityTaskScheduledEventAttributes: &historypb.ActivityTaskScheduledEventAttributes{
						ActivityId:                   "5",
						ActivityType:                 &commonpb.ActivityType{Name: ActivityRunReviewer},
						TaskQueue:                    agyQueue,
						WorkflowTaskCompletedEventId: 4,
					},
				},
			},
			{
				EventId:   6,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_ActivityTaskScheduledEventAttributes{
					ActivityTaskScheduledEventAttributes: &historypb.ActivityTaskScheduledEventAttributes{
						ActivityId:                   "6",
						ActivityType:                 &commonpb.ActivityType{Name: ActivityRunReviewer},
						TaskQueue:                    codexQueue,
						WorkflowTaskCompletedEventId: 4,
					},
				},
			},
			{
				EventId:   7,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_ActivityTaskStartedEventAttributes{
					ActivityTaskStartedEventAttributes: &historypb.ActivityTaskStartedEventAttributes{ScheduledEventId: 5},
				},
			},
			{
				EventId:   8,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_ActivityTaskCompletedEventAttributes{
					ActivityTaskCompletedEventAttributes: &historypb.ActivityTaskCompletedEventAttributes{
						ScheduledEventId: 5,
						StartedEventId:   7,
						Result:           mustPayloads(ReviewerTaskResult{Reviewer: ReviewerAgy, SessionID: "agy-s1"}),
					},
				},
			},
			{
				EventId:   9,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_ActivityTaskStartedEventAttributes{
					ActivityTaskStartedEventAttributes: &historypb.ActivityTaskStartedEventAttributes{ScheduledEventId: 6},
				},
			},
			{
				EventId:   10,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_ActivityTaskCompletedEventAttributes{
					ActivityTaskCompletedEventAttributes: &historypb.ActivityTaskCompletedEventAttributes{
						ScheduledEventId: 6,
						StartedEventId:   9,
						Result:           mustPayloads(ReviewerTaskResult{Reviewer: ReviewerCodex, SessionID: "codex-s1"}),
					},
				},
			},
			{
				EventId:   11,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_EXECUTION_CANCEL_REQUESTED,
				Attributes: &historypb.HistoryEvent_WorkflowExecutionCancelRequestedEventAttributes{
					WorkflowExecutionCancelRequestedEventAttributes: &historypb.WorkflowExecutionCancelRequestedEventAttributes{},
				},
			},
			{
				EventId:   12,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskScheduledEventAttributes{
					WorkflowTaskScheduledEventAttributes: &historypb.WorkflowTaskScheduledEventAttributes{TaskQueue: wfQueue},
				},
			},
			{
				EventId:   13,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskStartedEventAttributes{
					WorkflowTaskStartedEventAttributes: &historypb.WorkflowTaskStartedEventAttributes{ScheduledEventId: 12},
				},
			},
			{
				EventId:   14,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskCompletedEventAttributes{
					WorkflowTaskCompletedEventAttributes: &historypb.WorkflowTaskCompletedEventAttributes{ScheduledEventId: 12, StartedEventId: 13},
				},
			},
			{
				EventId:   15,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_ActivityTaskScheduledEventAttributes{
					ActivityTaskScheduledEventAttributes: &historypb.ActivityTaskScheduledEventAttributes{
						ActivityId:                   "15",
						ActivityType:                 &commonpb.ActivityType{Name: ActivityFinalizeAudit},
						TaskQueue:                    wfQueue,
						WorkflowTaskCompletedEventId: 14,
					},
				},
			},
			{
				EventId:   16,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_CANCEL_REQUESTED,
				Attributes: &historypb.HistoryEvent_ActivityTaskCancelRequestedEventAttributes{
					ActivityTaskCancelRequestedEventAttributes: &historypb.ActivityTaskCancelRequestedEventAttributes{
						ScheduledEventId:             15,
						WorkflowTaskCompletedEventId: 14,
					},
				},
			},
			{
				EventId:   17,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_ActivityTaskScheduledEventAttributes{
					ActivityTaskScheduledEventAttributes: &historypb.ActivityTaskScheduledEventAttributes{
						ActivityId:                   "17",
						ActivityType:                 &commonpb.ActivityType{Name: ActivityCancelAudit},
						TaskQueue:                    wfQueue,
						WorkflowTaskCompletedEventId: 14,
					},
				},
			},
			{
				EventId:   18,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_CANCELED,
				Attributes: &historypb.HistoryEvent_ActivityTaskCanceledEventAttributes{
					ActivityTaskCanceledEventAttributes: &historypb.ActivityTaskCanceledEventAttributes{
						ScheduledEventId:             15,
						LatestCancelRequestedEventId: 16,
					},
				},
			},
			{
				EventId:   19,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_ActivityTaskStartedEventAttributes{
					ActivityTaskStartedEventAttributes: &historypb.ActivityTaskStartedEventAttributes{ScheduledEventId: 17},
				},
			},
			{
				EventId:   20,
				EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_ActivityTaskCompletedEventAttributes{
					ActivityTaskCompletedEventAttributes: &historypb.ActivityTaskCompletedEventAttributes{
						ScheduledEventId: 17,
						StartedEventId:   19,
					},
				},
			},
			{
				EventId:   21,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_SCHEDULED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskScheduledEventAttributes{
					WorkflowTaskScheduledEventAttributes: &historypb.WorkflowTaskScheduledEventAttributes{TaskQueue: wfQueue},
				},
			},
			{
				EventId:   22,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_STARTED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskStartedEventAttributes{
					WorkflowTaskStartedEventAttributes: &historypb.WorkflowTaskStartedEventAttributes{ScheduledEventId: 21},
				},
			},
			{
				EventId:   23,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_COMPLETED,
				Attributes: &historypb.HistoryEvent_WorkflowTaskCompletedEventAttributes{
					WorkflowTaskCompletedEventAttributes: &historypb.WorkflowTaskCompletedEventAttributes{ScheduledEventId: 21, StartedEventId: 22},
				},
			},
			{
				EventId:   24,
				EventType: enumspb.EVENT_TYPE_WORKFLOW_EXECUTION_CANCELED,
				Attributes: &historypb.HistoryEvent_WorkflowExecutionCanceledEventAttributes{
					WorkflowExecutionCanceledEventAttributes: &historypb.WorkflowExecutionCanceledEventAttributes{
						WorkflowTaskCompletedEventId: 23,
					},
				},
			},
		},
	}

	replayer, err := worker.NewWorkflowReplayerWithOptions(worker.WorkflowReplayerOptions{})
	if err != nil {
		t.Fatalf("NewWorkflowReplayerWithOptions: %v", err)
	}
	replayer.RegisterWorkflow(ReviewAuditWorkflow)
	if err := replayer.ReplayWorkflowHistory(nil, hist); err != nil {
		t.Fatalf("ReplayWorkflowHistory: %v", err)
	}
}

func TestReviewAuditWorkflowDelayedFinalizeDoesNotOverwriteNewerFollowupSession(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu             sync.Mutex
		agyTaskToken   []byte
		finTaskToken   []byte
		followupInputs []FollowupTaskInput
	)

	env.RegisterActivityWithOptions(func(ctx context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.Reviewer == ReviewerAgy {
			mu.Lock()
			agyTaskToken = slices.Clone(activity.GetInfo(ctx).TaskToken)
			mu.Unlock()
			return ReviewerTaskResult{}, activity.ErrResultPending
		}
		return ReviewerTaskResult{Reviewer: ReviewerCodex, SessionID: "codex-sess-A"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, in FollowupTaskInput) (FollowupTaskResult, error) {
		mu.Lock()
		followupInputs = append(followupInputs, in)
		count := len(followupInputs)
		mu.Unlock()
		if count == 1 {
			return FollowupTaskResult{Reviewer: in.Reviewer, SessionID: "codex-sess-B"}, nil
		}
		return FollowupTaskResult{Reviewer: in.Reviewer, SessionID: in.SessionID}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(ctx context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		mu.Lock()
		finTaskToken = slices.Clone(activity.GetInfo(ctx).TaskToken)
		mu.Unlock()
		return FinalizeAuditResult{}, activity.ErrResultPending
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	follow1CB := &testUpdateCallbacks{}
	follow2CB := &testUpdateCallbacks{}

	env.RegisterDelayedCallback(func() {
		mu.Lock()
		tok := slices.Clone(agyTaskToken)
		mu.Unlock()
		if err := env.CompleteActivity(tok, ReviewerTaskResult{Reviewer: ReviewerAgy, SessionID: "agy-sess-1"}, nil); err != nil {
			t.Errorf("CompleteActivity(agy): %v", err)
		}
	}, time.Second)

	// While FinalizeAudit is still in flight with stale codex-sess-A, an early human follow-up rotates codex to codex-sess-B.
	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateFollowupRequest, "codex-rotate-session", follow1CB, FollowupRequest{
			FindingID: 3,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorHuman,
			MessageID: 10,
		})
	}, 2*time.Second)

	// Delayed FinalizeAudit returns stale codex-sess-A after follow1 already recorded codex-sess-B.
	env.RegisterDelayedCallback(func() {
		mu.Lock()
		tok := slices.Clone(finTaskToken)
		mu.Unlock()
		if err := env.CompleteActivity(tok, FinalizeAuditResult{
			CompletedSessions: map[Reviewer]string{
				ReviewerAgy:   "agy-sess-1",
				ReviewerCodex: "codex-sess-A",
			},
		}, nil); err != nil {
			t.Errorf("CompleteActivity(finalize): %v", err)
		}
	}, 3*time.Second)

	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateFollowupRequest, "codex-second-question", follow2CB, FollowupRequest{
			FindingID: 3,
			Reviewer:  ReviewerCodex,
			Author:    FollowupAuthorHuman,
			MessageID: 11,
		})
	}, 4*time.Second)

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, 5*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_stale_fin",
		ReviewID:    "rev_stale_fin",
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
	if out.Sessions[ReviewerCodex] != "codex-sess-B" {
		t.Fatalf("Sessions[codex] = %q, want codex-sess-B (stale finalize overwrote newer session)", out.Sessions[ReviewerCodex])
	}
	mu.Lock()
	defer mu.Unlock()
	if len(followupInputs) != 2 || followupInputs[1].SessionID != "codex-sess-B" {
		t.Fatalf("expected second follow-up to use codex-sess-B, got %+v", followupInputs)
	}
}

func TestFollowupActivityOptionsHaveFiniteScheduleTimeout(t *testing.T) {
	t.Parallel()

	r := &auditWorkflowRunner{queuePrefix: ReviewerTaskQueuePrefix}
	opts := r.followupActivityOptions(ReviewerCodex)
	if opts.TaskQueue != ReviewerTaskQueue(ReviewerTaskQueuePrefix, ReviewerCodex) {
		t.Fatalf("TaskQueue = %q, want codex queue", opts.TaskQueue)
	}
	if opts.StartToCloseTimeout != DefaultFollowupRunTimeout {
		t.Fatalf("StartToCloseTimeout = %v, want %v", opts.StartToCloseTimeout, DefaultFollowupRunTimeout)
	}
	if opts.ScheduleToCloseTimeout != DefaultFollowupScheduleTimeout {
		t.Fatalf("ScheduleToCloseTimeout = %v, want %v", opts.ScheduleToCloseTimeout, DefaultFollowupScheduleTimeout)
	}
}
