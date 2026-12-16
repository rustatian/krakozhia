package reviewwf

import (
	"context"
	"errors"
	"sync"
	"testing"
	"time"

	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
)

func TestReviewAuditWorkflowFanoutFollowupAndComplete(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu             sync.Mutex
		ranReviewers   []string
		followupInputs []FollowupTaskInput
		finalizedCalls int
	)

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		mu.Lock()
		ranReviewers = append(ranReviewers, in.Reviewer)
		mu.Unlock()
		return ReviewerTaskResult{
			Reviewer:     in.Reviewer,
			SessionID:    in.Reviewer + "-sess-1",
			SummaryMD:    "checked by " + in.Reviewer,
			FindingCount: 1,
		}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, in FollowupTaskInput) (FollowupTaskResult, error) {
		mu.Lock()
		followupInputs = append(followupInputs, in)
		mu.Unlock()
		return FollowupTaskResult{
			Reviewer:  in.Reviewer,
			SessionID: in.SessionID,
			Stance:    "withdrawn",
			BodyMD:    "Verified against callers; withdrawing.",
		}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) error {
		mu.Lock()
		finalizedCalls++
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalFollowupRequest, FollowupSignal{
			FindingID: 42,
			Reviewer:  "codex",
			Author:    "main_agent",
			MessageID: 7,
			Prompt:    "Please verify guard at line 12.",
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
		if st.Sessions["codex"] != "codex-sess-1" || st.Sessions["agy"] != "agy-sess-1" {
			t.Errorf("unexpected sessions in query: %+v", st.Sessions)
		}
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "approved"})
	}, 2*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_test1",
		ReviewID:    "rev_test1",
		Revision:    1,
		Mode:        "full",
		Reviewers:   []string{"agy", "codex"},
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
	if out.Phase != "completed" || out.CompletedReason != "approved" {
		t.Fatalf("unexpected final state: %+v", out)
	}

	mu.Lock()
	defer mu.Unlock()
	if len(ranReviewers) != 2 || finalizedCalls != 1 {
		t.Fatalf("ranReviewers=%v finalizedCalls=%d, want 2 and 1", ranReviewers, finalizedCalls)
	}
	if len(followupInputs) != 1 || followupInputs[0].SessionID != "codex-sess-1" || followupInputs[0].FindingID != 42 {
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
		if in.Reviewer == "codex" {
			mu.Lock()
			codexAttempts++
			attempt := codexAttempts
			mu.Unlock()
			if attempt == 1 {
				return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("login expired", ErrTypeAuthExpired, nil)
			}
		}
		return ReviewerTaskResult{
			Reviewer:     in.Reviewer,
			SessionID:    in.Reviewer + "-sess-ok",
			FindingCount: 1,
		}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FollowupTaskInput) (FollowupTaskResult, error) {
		return FollowupTaskResult{}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, in FinalizeAuditInput) error {
		mu.Lock()
		finalizedInputs = append(finalizedInputs, in)
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalRetryReviewer, RetryReviewerSignal{Reviewer: "codex"})
	}, time.Second)

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, 2*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_partial",
		ReviewID:    "rev_partial",
		Revision:    1,
		Mode:        "full",
		Reviewers:   []string{"agy", "codex"},
		IdleTimeout: time.Hour,
	})

	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if out.ReviewerStatus["agy"] != "completed" || out.ReviewerStatus["codex"] != "completed" {
		t.Fatalf("expected both completed after retry, got %+v", out.ReviewerStatus)
	}

	mu.Lock()
	defer mu.Unlock()
	if codexAttempts != 2 || len(finalizedInputs) != 2 {
		t.Fatalf("codexAttempts=%d finalizedInputs=%d, want 2 and 2", codexAttempts, len(finalizedInputs))
	}
	if len(finalizedInputs[0].FailedReviewers) != 1 || finalizedInputs[0].FailedReviewers[0].Reviewer != "codex" {
		t.Fatalf("expected pass 1 finalize to report codex failure, got %+v", finalizedInputs[0].FailedReviewers)
	}
	if len(finalizedInputs[1].FailedReviewers) != 0 {
		t.Fatalf("expected retry finalize to clear failed reviewers, got %+v", finalizedInputs[1].FailedReviewers)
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
		return ReviewerTaskResult{Reviewer: in.Reviewer, SessionID: in.Reviewer + "-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FollowupTaskInput) (FollowupTaskResult, error) {
		return FollowupTaskResult{}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) error {
		return nil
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
		Mode:        "full",
		Reviewers:   []string{"agy"},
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
