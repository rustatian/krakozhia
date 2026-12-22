package server_test

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"
	"go.temporal.io/sdk/temporal"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/reviewsvc"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/tutorialsvc"
)

type startedAuditCall struct {
	workflowID string
	runID      string
	input      reviewwf.ReviewAuditInput
}

type fakeAuditWorkflowClient struct {
	mu           sync.Mutex
	started      []startedAuditCall
	followups    []reviewwf.FollowupRequest
	retries      []string
	completes    []string
	cancelled    []string
	followupErr  error
	retryErr     error
	startNotify  chan startedAuditCall
	startBlock   <-chan struct{}
	cancelNotify chan string
	uiURL        string
}

func newFakeAuditWorkflowClient() *fakeAuditWorkflowClient {
	return &fakeAuditWorkflowClient{
		startNotify:  make(chan startedAuditCall, 8),
		cancelNotify: make(chan string, 8),
		uiURL:        "https://temporal.example.com",
	}
}

func (f *fakeAuditWorkflowClient) StartAudit(_ context.Context, workflowID string, in reviewwf.ReviewAuditInput) (string, string, error) {
	f.mu.Lock()
	runID := fmt.Sprintf("run-%d", len(f.started)+1)
	call := startedAuditCall{workflowID: workflowID, runID: runID, input: in}
	f.started = append(f.started, call)
	f.mu.Unlock()
	select {
	case f.startNotify <- call:
	default:
	}
	if f.startBlock != nil {
		<-f.startBlock
	}
	return workflowID, runID, nil
}

func (f *fakeAuditWorkflowClient) RequestFollowup(_ context.Context, _, _ string, req reviewwf.FollowupRequest) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.followupErr != nil {
		return f.followupErr
	}
	f.followups = append(f.followups, req)
	return nil
}

func (f *fakeAuditWorkflowClient) RequestRetryNode(_ context.Context, _, _, nodeKey string, reviewer reviewwf.Reviewer) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.retryErr != nil {
		return f.retryErr
	}
	if nodeKey != "" {
		f.retries = append(f.retries, nodeKey)
	} else {
		f.retries = append(f.retries, string(reviewer))
	}
	return nil
}

func (f *fakeAuditWorkflowClient) SignalComplete(_ context.Context, _, _, reason string) error {
	f.mu.Lock()
	f.completes = append(f.completes, reason)
	f.mu.Unlock()
	return nil
}

func (f *fakeAuditWorkflowClient) CancelAudit(_ context.Context, workflowID, _ string) error {
	f.mu.Lock()
	f.cancelled = append(f.cancelled, workflowID)
	f.mu.Unlock()
	select {
	case f.cancelNotify <- workflowID:
	default:
	}
	return nil
}

func (f *fakeAuditWorkflowClient) WorkflowURL(workflowID, runID string) string {
	if f.uiURL == "" || workflowID == "" {
		return ""
	}
	return fmt.Sprintf("%s/namespaces/default/workflows/%s/%s/history", f.uiURL, workflowID, runID)
}

type auditTestHarness struct {
	t       *testing.T
	store   *store.Store
	srv     *server.Server
	wf      *fakeAuditWorkflowClient
	ts      *httptest.Server
	session *mcp.ClientSession
}

func newAuditTestHarness(t *testing.T) *auditTestHarness {
	t.Helper()
	s := openServerTestStore(t)
	fakeWF := newFakeAuditWorkflowClient()
	srv := server.New(server.Config{
		Store:         s,
		Inference:     &fakeInference{},
		AuditWorkflow: fakeWF,
		Token:         "secret-token-123",
		PublicURL:     "https://kb.example.com",
		Version:       "test",
	})
	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(func() {
		srv.Close()
		ts.Close()
	})

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-main-agent", Version: "1.0"}, nil)
	session, err := mcpClient.Connect(t.Context(), &mcp.StreamableClientTransport{
		Endpoint: ts.URL + "/mcp",
		HTTPClient: &http.Client{
			Transport: bearerTransport{token: "secret-token-123"},
		},
	}, nil)
	if err != nil {
		t.Fatalf("connect MCP: %v", err)
	}
	t.Cleanup(func() { _ = session.Close() })

	return &auditTestHarness{t: t, store: s, srv: srv, wf: fakeWF, ts: ts, session: session}
}

func (h *auditTestHarness) callMCP(name string, args any) *mcp.CallToolResult {
	h.t.Helper()
	res, err := h.session.CallTool(h.t.Context(), &mcp.CallToolParams{Name: name, Arguments: args})
	if err != nil {
		h.t.Fatalf("MCP %s error: %v", name, err)
	}
	return res
}

func (h *auditTestHarness) createSampleReview() api.CreateReviewResponse {
	h.t.Helper()
	created, err := h.srv.Reviews().Create(h.t.Context(), &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "feat: durable agent audit",
		Branch:  "feat/audit",
		BaseRef: "main",
		BaseSHA: "111",
		HeadSHA: "222",
		Files: []store.ReviewFileInput{
			{
				Path:         "worker.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   4,
				AfterContent: "package worker\n\nfunc Run(n int) int {\n\treturn n + 1\n}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/worker.go\n@@ -0,0 +1,5 @@\n+package worker\n+\n+func Run(n int) int {\n+\treturn n + 1\n+}\n",
			},
		},
	})
	if err != nil {
		h.t.Fatalf("create review: %v", err)
	}
	return created
}

func TestServerReviewAuditPass1TriageAndWatchReplay(t *testing.T) {
	h := newAuditTestHarness(t)
	ctx := t.Context()
	created := h.createSampleReview()

	// Promote Rev 1 without why_notes -> auto-starts Rev 1 full audit once.
	notesRes := h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
		ReviewID:     created.ReviewID,
		SummaryMD:    "Adds worker entry point.",
		Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
		ReadingOrder: []string{"worker.go"},
	})
	if notesRes.IsError {
		t.Fatalf("save_review_notes without why_notes failed: %+v", notesRes.Content)
	}

	var autoAudit startedAuditCall
	select {
	case autoAudit = <-h.wf.startNotify:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for Rev 1 auto-audit start")
	}
	if autoAudit.input.Revision != 1 || autoAudit.input.Mode != reviewwf.AuditModeFull {
		t.Fatalf("unexpected auto-audit input: %+v", autoAudit.input)
	}

	// Re-saving Rev 1 notes must not launch a duplicate audit.
	h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
		ReviewID:     created.ReviewID,
		SummaryMD:    "Updated summary.",
		Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
		ReadingOrder: []string{"worker.go"},
	})
	select {
	case dup := <-h.wf.startNotify:
		t.Fatalf("unexpected duplicate Rev 1 auto-audit: %+v", dup)
	case <-time.After(150 * time.Millisecond):
	}

	watchCtx, cancelWatch := context.WithCancel(ctx)
	t.Cleanup(cancelWatch)
	agentCh, _ := openReviewWatch(t, watchCtx, h.srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID: created.ReviewID,
		IsAgent:  true,
	})

	auditID := autoAudit.input.AuditID
	if _, err := h.srv.Reviews().PlanAuditGate(ctx, reviewwf.PlanAuditGateInput{
		ReviewID: created.ReviewID,
		AuditID:  auditID,
		Revision: 1,
		Mode:     reviewwf.AuditModeFull,
	}); err != nil {
		t.Fatalf("PlanAuditGate: %v", err)
	}
	if _, err := h.srv.Reviews().UpdateAuditRunStatus(ctx, &store.UpdateReviewAuditRunInput{
		ReviewID:     created.ReviewID,
		AuditID:      auditID,
		Reviewer:     store.ReviewerAgy,
		NodeKey:      reviewwf.NodeKeyAgyGeneral,
		Status:       store.AuditRunStatusRunning,
		StageMessage: "Analyzing worker.go",
		SessionID:    "agy-sess-1",
	}); err != nil {
		t.Fatalf("UpdateAuditRunStatus(agy): %v", err)
	}

	afterComplete, err := h.srv.Reviews().CompleteAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  created.ReviewID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerAgy,
		NodeKey:   reviewwf.NodeKeyAgyGeneral,
		SessionID: "agy-sess-1",
		SummaryMD: "Found integer overflow.",
		Findings: []store.ReviewFindingInput{
			{
				Severity:       store.FindingSeverityHigh,
				Likelihood:     store.FindingLikelihoodHigh,
				Category:       store.FindingCategoryBug,
				FilePath:       "worker.go",
				Side:           store.SideAfter,
				StartLine:      3,
				EndLine:        5,
				Title:          "Unchecked overflow",
				BodyMD:         "n + 1 wraps at MaxInt.",
				TriggerMD:      "Call Run(math.MaxInt).",
				SuggestedFixMD: "Check n == math.MaxInt.",
			},
		},
	})
	if err != nil || len(afterComplete.Findings) != 1 {
		t.Fatalf("CompleteAuditRun(agy) err=%v findings=%d", err, len(afterComplete.Findings))
	}
	findingID := afterComplete.Findings[0].ID

	if _, err := h.srv.Reviews().CompleteAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  created.ReviewID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerCodex,
		NodeKey:   reviewwf.NodeKeyCodexFull,
		SessionID: "codex-sess-1",
		SummaryMD: "No additional findings.",
		Findings:  []store.ReviewFindingInput{},
	}); err != nil {
		t.Fatalf("CompleteAuditRun(codex): %v", err)
	}

	if _, err := h.srv.Reviews().FinalizeAudit(ctx, &store.FinalizeReviewAuditInput{
		ReviewID: created.ReviewID,
		AuditID:  auditID,
	}); err != nil {
		t.Fatalf("FinalizeAudit: %v", err)
	}

	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "agent_review.ready_for_triage" && ev.AuditID == auditID
	}, "live agent watcher wakes on agent_review.ready_for_triage")

	reconnCtx, cancelReconn := context.WithCancel(ctx)
	reconnCh, _ := openReviewWatch(t, reconnCtx, h.srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID: created.ReviewID,
		IsAgent:  true,
	})
	waitReviewEvent(t, reconnCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "agent_review.ready_for_triage" && ev.AuditID == auditID
	}, "reconnecting agent watcher replays agent_review.ready_for_triage")
	cancelReconn()

	detailPayload, err := h.srv.Reviews().GetDetail(ctx, created.ReviewID, 0, 0)
	if err != nil || detailPayload.Detail.LatestAudit == nil || !strings.Contains(detailPayload.Detail.AuditWorkflowURL, "https://temporal.example.com/") {
		t.Fatalf("unexpected review detail audit fields: err=%v wfURL=%q latest=%+v", err, detailPayload.Detail.AuditWorkflowURL, detailPayload.Detail.LatestAudit)
	}

	if res := h.callMCP("get_review_findings", struct {
		ReviewID string `json:"review_id"`
	}{ReviewID: created.ReviewID}); res.IsError {
		t.Fatalf("get_review_findings failed: %+v", res.Content)
	}

	type challengeArgs struct {
		ReviewID  string `json:"review_id"`
		FindingID int64  `json:"finding_id"`
		BodyMD    string `json:"body_md"`
	}
	if res := h.callMCP("challenge_review_finding", challengeArgs{
		ReviewID:  created.ReviewID,
		FindingID: findingID,
		BodyMD:    "Callers bound n < 1000; please confirm.",
	}); res.IsError {
		t.Fatalf("first challenge_review_finding failed: %+v", res.Content)
	}
	if res := h.callMCP("challenge_review_finding", challengeArgs{
		ReviewID:  created.ReviewID,
		FindingID: findingID,
		BodyMD:    "Second rebuttal must fail.",
	}); !res.IsError {
		t.Fatalf("expected second main-agent challenge to fail due to 1-round cap")
	}

	if _, err := h.srv.Reviews().ReplyFinding(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:  created.ReviewID,
		AuditID:   auditID,
		FindingID: findingID,
		Reviewer:  store.ReviewerAgy,
		Stance:    store.FindingStanceMaintained,
		BodyMD:    "Run is exported, so external callers can still pass math.MaxInt.",
	}); err != nil {
		t.Fatalf("ReplyFinding: %v", err)
	}

	if res := h.callMCP("triage_review_findings", struct {
		ReviewID  string                              `json:"review_id"`
		AuditID   string                              `json:"audit_id"`
		SummaryMD string                              `json:"summary_md"`
		Decisions []store.ReviewFindingTriageDecision `json:"decisions"`
	}{
		ReviewID:  created.ReviewID,
		AuditID:   auditID,
		SummaryMD: "Confirmed 1 real exported overflow risk.",
		Decisions: []store.ReviewFindingTriageDecision{
			{
				FindingID:     findingID,
				TriageStatus:  store.FindingTriageConfirmed,
				Likelihood:    store.FindingLikelihoodMedium,
				MainAgentNote: "Valid because Run is exported.",
			},
		},
	}); res.IsError {
		t.Fatalf("triage_review_findings failed: %+v", res.Content)
	}

	// Ask validates auditID match and works even after main-agent rebuttal cap.
	if _, err := h.srv.Reviews().AskFinding(ctx, created.ReviewID, "aud_wrong", findingID, "Wrong audit ID"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("AskFinding with mismatched auditID err = %v, want %v", err, store.ErrNotFound)
	}
	// Human ask rolls back its message cleanly when Temporal rejects the Update.
	h.wf.mu.Lock()
	h.wf.followupErr = temporal.NewNonRetryableApplicationError("reviewer has not completed review yet", reviewwf.ErrTypeUpdateRejected, nil)
	h.wf.mu.Unlock()
	if _, err := h.srv.Reviews().AskFinding(ctx, created.ReviewID, auditID, findingID, "Rejected question."); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("AskFinding on Temporal validation rejection err = %v, want %v", err, store.ErrConflict)
	}
	h.wf.mu.Lock()
	h.wf.followupErr = temporal.NewNonRetryableApplicationError("unexpected activity invalid input", reviewwf.ErrTypeInvalidInput, nil)
	h.wf.mu.Unlock()
	if _, err := h.srv.Reviews().AskFinding(ctx, created.ReviewID, auditID, findingID, "InvalidInput non-rejection question."); err == nil || errors.Is(err, store.ErrConflict) {
		t.Fatalf("AskFinding on non-rejection InvalidInput err = %v, want non-conflict ApplicationError", err)
	} else if appErr, ok := errors.AsType[*temporal.ApplicationError](err); !ok || appErr.Type() != reviewwf.ErrTypeInvalidInput {
		t.Fatalf("AskFinding on non-rejection InvalidInput err = %v, want ApplicationError(%s)", err, reviewwf.ErrTypeInvalidInput)
	}
	errTemporalUnavailable := errors.New("temporal unavailable")
	h.wf.mu.Lock()
	h.wf.followupErr = errTemporalUnavailable
	h.wf.mu.Unlock()
	if _, err := h.srv.Reviews().AskFinding(ctx, created.ReviewID, auditID, findingID, "Transient failed question."); !errors.Is(err, errTemporalUnavailable) || errors.Is(err, store.ErrConflict) {
		t.Fatalf("AskFinding on update error err = %v, want %v", err, errTemporalUnavailable)
	}
	h.wf.mu.Lock()
	h.wf.followupErr = nil
	h.wf.mu.Unlock()
	afterFailedAsk, err := h.srv.Reviews().GetAudit(ctx, created.ReviewID, auditID)
	if err != nil {
		t.Fatalf("GetAudit after failed ask: %v", err)
	}
	for _, m := range afterFailedAsk.Findings[0].Messages {
		if m.BodyMD == "Transient failed question." || m.BodyMD == "Rejected question." || m.BodyMD == "InvalidInput non-rejection question." {
			t.Fatalf("expected failed human question to roll back, found %+v", m)
		}
	}

	if _, err := h.srv.Reviews().AskFinding(ctx, created.ReviewID, auditID, findingID, "Should we return an error or saturate?"); err != nil {
		t.Fatalf("AskFinding: %v", err)
	}

	// Fix plan wakes live & reconnecting watchers, and Rev 2 push preserves fixes_approved for mark_findings_fixed.
	if _, err := h.srv.Reviews().SubmitFixPlan(ctx, created.ReviewID, auditID, []int64{findingID}, false); err != nil {
		t.Fatalf("SubmitFixPlan: %v", err)
	}

	waitReviewEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "findings.fix_approved" && ev.AuditID == auditID
	}, "live agent watcher wakes on findings.fix_approved")

	reconn2Ctx, cancelReconn2 := context.WithCancel(ctx)
	reconn2Ch, _ := openReviewWatch(t, reconn2Ctx, h.srv.Reviews(), reviewsvc.WatchOptions{
		ReviewID: created.ReviewID,
		IsAgent:  true,
	})
	waitReviewEvent(t, reconn2Ch, func(ev api.ReviewEvent) bool {
		return ev.Event == "findings.fix_approved" && ev.AuditID == auditID
	}, "reconnecting agent watcher replays findings.fix_approved")
	cancelReconn2()

	rev2, err := h.srv.Reviews().AddRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ReviewID,
		HeadSHA:  "333",
		Files: []store.ReviewFileInput{
			{
				Path:         "worker.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   7,
				AfterContent: "package worker\n\nimport \"math\"\n\nfunc Run(n int) int {\n\tif n == math.MaxInt {\n\t\treturn n\n\t}\n\treturn n + 1\n}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/worker.go\n@@ -0,0 +1,10 @@\n+package worker\n+\n+import \"math\"\n+\n+func Run(n int) int {\n+\tif n == math.MaxInt {\n+\t\treturn n\n+\t}\n+\treturn n + 1\n+}\n",
			},
		},
	})
	if err != nil || rev2.Revision != 2 {
		t.Fatalf("AddRevision(2) err=%v rev=%d", err, rev2.Revision)
	}

	if res := h.callMCP("mark_findings_fixed", struct {
		ReviewID        string  `json:"review_id"`
		FindingIDs      []int64 `json:"finding_ids"`
		FixedInRevision int     `json:"fixed_in_revision"`
	}{
		ReviewID:        created.ReviewID,
		FindingIDs:      []int64{findingID},
		FixedInRevision: 2,
	}); res.IsError {
		t.Fatalf("mark_findings_fixed failed: %+v", res.Content)
	}

	h.wf.mu.Lock()
	completesCount := len(h.wf.completes)
	followupsCount := len(h.wf.followups)
	h.wf.mu.Unlock()
	if completesCount != 1 || followupsCount != 2 {
		t.Fatalf("expected 1 workflow complete and 2 followups, got completes=%d followups=%d", completesCount, followupsCount)
	}
	cancelWatch()
}

func TestServerReviewAuditDeltaRetryCancelAndTimeoutReconcile(t *testing.T) {
	h := newAuditTestHarness(t)
	ctx := t.Context()
	created := h.createSampleReview()

	h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
		ReviewID:     created.ReviewID,
		SummaryMD:    "Initial rev.",
		Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
		ReadingOrder: []string{"worker.go"},
	})
	select {
	case <-h.wf.startNotify:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for Rev 1 auto-audit")
	}

	// Push Rev 2 and promote ready.
	if _, err := h.srv.Reviews().AddRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ReviewID,
		HeadSHA:  "333",
		Files: []store.ReviewFileInput{
			{
				Path:         "worker.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   4,
				AfterContent: "package worker\n\nfunc Run(n int) int {\n\treturn n\n}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/worker.go\n@@ -0,0 +1,5 @@\n+package worker\n+\n+func Run(n int) int {\n+\treturn n\n+}\n",
			},
		},
	}); err != nil {
		t.Fatalf("AddRevision(2): %v", err)
	}
	h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
		ReviewID:      created.ReviewID,
		Revision:      2,
		SummaryMD:     "Simplified Run.",
		StepSummaryMD: "Return n directly.",
		Tests:         []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
		ReadingOrder:  []string{"worker.go"},
	})

	// Start manual delta audit on Rev 2, complete agy with 0 findings, and reconcile timed-out codex via FinalizeReviewAuditInput.
	deltaResp, err := h.srv.Reviews().StartAudit(ctx, created.ReviewID, &api.StartReviewAuditRequest{
		Revision: 2,
		Mode:     store.AuditModeDelta,
	})
	if err != nil || deltaResp.Audit.Mode != store.AuditModeDelta || deltaResp.Audit.BaseRevision != 1 {
		t.Fatalf("StartAudit(delta) err=%v audit=%+v", err, deltaResp.Audit)
	}

	if _, err := h.srv.Reviews().PlanAuditGate(ctx, reviewwf.PlanAuditGateInput{
		ReviewID:     created.ReviewID,
		AuditID:      deltaResp.Audit.ID,
		Revision:     2,
		Mode:         reviewwf.AuditModeDelta,
		BaseRevision: 1,
	}); err != nil {
		t.Fatalf("PlanAuditGate(delta): %v", err)
	}

	if _, err := h.srv.Reviews().CompleteAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  created.ReviewID,
		AuditID:   deltaResp.Audit.ID,
		Reviewer:  store.ReviewerAgy,
		NodeKey:   reviewwf.NodeKeyAgyGeneral,
		SessionID: "agy-delta-1",
		SummaryMD: "Clean delta.",
		Findings:  []store.ReviewFindingInput{},
	}); err != nil {
		t.Fatalf("CompleteAuditRun(agy): %v", err)
	}

	finResp, err := h.srv.Reviews().FinalizeAudit(ctx, &store.FinalizeReviewAuditInput{
		ReviewID:        created.ReviewID,
		AuditID:         deltaResp.Audit.ID,
		FailedReviewers: []store.FailedReviewerRun{{Reviewer: store.ReviewerCodex, NodeKey: reviewwf.NodeKeyCodexFull, Error: "heartbeat timeout"}},
	})
	if err != nil || finResp.Audit.Status != store.AuditStatusAwaitingHuman {
		t.Fatalf("FinalizeAudit with timed-out codex err=%v audit=%+v", err, finResp.Audit)
	}

	// Failed retry Update rolls back both review_audit_runs and review_audits.status.
	errWorkflowClosed := errors.New("workflow closed")
	h.wf.mu.Lock()
	h.wf.retryErr = errWorkflowClosed
	h.wf.mu.Unlock()
	if _, err := h.srv.Reviews().RetryAuditNode(ctx, created.ReviewID, deltaResp.Audit.ID, reviewwf.NodeKeyCodexFull, store.ReviewerCodex); !errors.Is(err, errWorkflowClosed) {
		t.Fatalf("RetryAuditNode(codex:full) on update error err = %v, want %v", err, errWorkflowClosed)
	}
	h.wf.mu.Lock()
	h.wf.retryErr = nil
	h.wf.mu.Unlock()
	revertedAudit, err := h.srv.Reviews().GetAudit(ctx, created.ReviewID, deltaResp.Audit.ID)
	if err != nil || revertedAudit.Audit.Status != store.AuditStatusAwaitingHuman {
		t.Fatalf("expected audit status rolled back to awaiting_human, got %q err=%v", revertedAudit.Audit.Status, err)
	}

	// Retry failed codex run, then push Rev 3 to cancel the active delta audit.
	if _, err := h.srv.Reviews().RetryAuditNode(ctx, created.ReviewID, deltaResp.Audit.ID, reviewwf.NodeKeyCodexFull, store.ReviewerCodex); err != nil {
		t.Fatalf("RetryAuditNode(codex:full): %v", err)
	}

	if _, err := h.srv.Reviews().AddRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ReviewID,
		HeadSHA:  "444",
		Files: []store.ReviewFileInput{
			{
				Path:         "worker.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   1,
				AfterContent: "package worker\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/worker.go\n@@ -0,0 +1,1 @@\n+package worker\n",
			},
		},
	}); err != nil {
		t.Fatalf("AddRevision(3): %v", err)
	}

	waitCancelled := func(workflowID string) {
		t.Helper()
		deadline := time.After(3 * time.Second)
		for {
			h.wf.mu.Lock()
			cancelled := slices.Clone(h.wf.cancelled)
			h.wf.mu.Unlock()
			if slices.Contains(cancelled, workflowID) {
				return
			}
			select {
			case <-h.wf.cancelNotify:
			case <-deadline:
				t.Fatalf("timed out waiting for workflow %s cancel, got %v", workflowID, cancelled)
			}
		}
	}

	// CancelAudit dispatches asynchronously in the server background pool.
	waitCancelled(deltaResp.Audit.WorkflowID)

	auditsResp, err := h.srv.Reviews().ListAudits(ctx, created.ReviewID)
	if err != nil || len(auditsResp.Audits) != 2 {
		t.Fatalf("ListAudits err=%v count=%d", err, len(auditsResp.Audits))
	}
	deltaListed := false
	for i := range auditsResp.Audits {
		if auditsResp.Audits[i].ID == deltaResp.Audit.ID {
			deltaListed = true
			if auditsResp.Audits[i].Status != store.AuditStatusCancelled {
				t.Fatalf("expected delta audit cancelled in ListAudits, got %q", auditsResp.Audits[i].Status)
			}
		}
	}
	if !deltaListed {
		t.Fatalf("delta audit %s missing from ListAudits: %+v", deltaResp.Audit.ID, auditsResp.Audits)
	}

	h.wf.mu.Lock()
	retries := slices.Clone(h.wf.retries)
	h.wf.mu.Unlock()
	if len(retries) != 1 || retries[0] != reviewwf.NodeKeyCodexFull {
		t.Fatalf("expected codex:full retry signal, got %v", retries)
	}
}

func TestServerReviewAuditContextDecisionAndUIBackendAPIs(t *testing.T) {
	h := newAuditTestHarness(t)
	ctx := t.Context()

	// Seed global instructions and scoped active/candidate learnings.
	if _, err := h.store.SaveGlobalInstructions(ctx, store.SaveGlobalInstructionsInput{
		ContentMD:   "## Core rules\nKeep code simple.",
		SourceAgent: "webui",
	}); err != nil {
		t.Fatalf("SaveGlobalInstructions: %v", err)
	}
	for _, in := range []store.SaveLearningInput{
		{ID: "go-rule", Project: "", Languages: []string{"go"}, Category: "engineering", Title: "Go rule", Content: "Use errors.AsType.", Status: store.LearningStatusActive},
		{ID: "rust-rule", Project: "", Languages: []string{"rust"}, Category: "engineering", Title: "Rust rule", Content: "Avoid unwrap.", Status: store.LearningStatusActive},
		{ID: "krak-rule", Project: "krakozhia", Category: "workflow", Title: "Krakozhia rule", Content: "No Temporal versioning.", Status: store.LearningStatusActive},
		{ID: "cand-rule", Project: "krakozhia", Category: "workflow", Title: "Candidate rule", Content: "Not active yet.", Status: store.LearningStatusCandidate},
	} {
		if _, err := h.store.SaveLearning(ctx, in); err != nil {
			t.Fatalf("SaveLearning(%s): %v", in.ID, err)
		}
	}

	created := h.createSampleReview()
	h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
		ReviewID:     created.ReviewID,
		SummaryMD:    "Rev 1 worker entry.",
		Tests:        []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
		ReadingOrder: []string{"worker.go"},
	})
	var rev1Audit startedAuditCall
	select {
	case rev1Audit = <-h.wf.startNotify:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for Rev 1 auto-audit")
	}
	auditID := rev1Audit.input.AuditID
	if _, err := h.srv.Reviews().PlanAuditGate(ctx, reviewwf.PlanAuditGateInput{
		ReviewID: created.ReviewID,
		AuditID:  auditID,
		Revision: 1,
		Mode:     reviewwf.AuditModeFull,
	}); err != nil {
		t.Fatalf("PlanAuditGate: %v", err)
	}

	afterAgy, err := h.srv.Reviews().CompleteAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  created.ReviewID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerAgy,
		NodeKey:   reviewwf.NodeKeyAgyGeneral,
		SessionID: "agy-1",
		SummaryMD: "Found simplification.",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityLow, Category: store.FindingCategorySimplification, FilePath: "worker.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, Title: "Simplify Run", BodyMD: "Inline helper."},
			{Severity: store.FindingSeverityLow, Category: store.FindingCategoryDeadTest, FilePath: "worker.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, Title: "Dead test", BodyMD: "Remove tautology."},
		},
	})
	if err != nil || len(afterAgy.Findings) != 2 {
		t.Fatalf("CompleteAuditRun(agy) err=%v findings=%d", err, len(afterAgy.Findings))
	}
	if _, err := h.srv.Reviews().CompleteAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  created.ReviewID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerCodex,
		NodeKey:   reviewwf.NodeKeyCodexFull,
		SessionID: "codex-1",
		SummaryMD: "Clean.",
		Findings:  []store.ReviewFindingInput{},
	}); err != nil {
		t.Fatalf("CompleteAuditRun(codex): %v", err)
	}
	if _, err := h.srv.Reviews().FinalizeAudit(ctx, &store.FinalizeReviewAuditInput{
		ReviewID: created.ReviewID,
		AuditID:  auditID,
	}); err != nil {
		t.Fatalf("FinalizeAudit: %v", err)
	}
	if res := h.callMCP("triage_review_findings", struct {
		ReviewID  string                              `json:"review_id"`
		AuditID   string                              `json:"audit_id"`
		SummaryMD string                              `json:"summary_md"`
		Decisions []store.ReviewFindingTriageDecision `json:"decisions"`
	}{
		ReviewID:  created.ReviewID,
		AuditID:   auditID,
		SummaryMD: "Confirmed simplification, dismissed dead test.",
		Decisions: []store.ReviewFindingTriageDecision{
			{FindingID: afterAgy.Findings[0].ID, TriageStatus: store.FindingTriageConfirmed, MainAgentNote: "Real dead helper."},
			{FindingID: afterAgy.Findings[1].ID, TriageStatus: store.FindingTriageDismissed, MainAgentNote: "Not a test file."},
		},
	}); res.IsError {
		t.Fatalf("triage_review_findings failed: %+v", res.Content)
	}

	// Callers can inspect individual audit detail and persist per-finding Fix Queue decisions.
	gotAudit, err := h.srv.Reviews().GetAudit(ctx, created.ReviewID, auditID)
	if err != nil || gotAudit.Audit.ID != auditID {
		t.Fatalf("GetAudit err=%v audit=%+v", err, gotAudit.Audit)
	}
	decided, err := h.srv.Reviews().SetFindingDecision(ctx, created.ReviewID, auditID, afterAgy.Findings[0].ID, store.FindingHumanApproved)
	if err != nil || decided.Findings[0].HumanDecision != store.FindingHumanApproved {
		t.Fatalf("SetFindingDecision err=%v findings=%+v", err, decided.Findings)
	}
	if _, err := h.store.CompleteActiveReviewAudits(ctx, created.ReviewID); err != nil {
		t.Fatalf("CompleteActiveReviewAudits: %v", err)
	}
	if _, err := h.srv.Reviews().SubmitFixPlan(ctx, created.ReviewID, auditID, []int64{afterAgy.Findings[0].ID}, false); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("SubmitFixPlan on completed audit err = %v, want %v", err, store.ErrConflict)
	}
	if gotCompleted, err := h.srv.Reviews().GetAudit(ctx, created.ReviewID, auditID); err != nil || gotCompleted.Audit.Status != store.AuditStatusCompleted {
		t.Fatalf("expected audit to remain completed after rejected fix-plan, got=%+v err=%v", gotCompleted.Audit, err)
	}

	// Push Rev 2 and fetch unified audit-context bundle for Rev 2 with base_revision=1.
	if _, err := h.srv.Reviews().AddRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ReviewID,
		HeadSHA:  "333",
		Files: []store.ReviewFileInput{
			{Path: "worker.go", ChangeType: store.FileChangeAdded, Language: "go", AddedLines: 3, AfterContent: "package worker\n\nfunc Run(n int) int { return n }\n", UnifiedDiff: "--- /dev/null\n+++ b/worker.go\n@@ -0,0 +1,3 @@\n+package worker\n+\n+func Run(n int) int { return n }\n"},
		},
	}); err != nil {
		t.Fatalf("AddRevision(2): %v", err)
	}

	// Verify granular page data (no file bodies), single-file lookup, and compare-file lookup.
	pageData, err := h.store.GetReviewPageData(ctx, created.ReviewID, 2)
	if err != nil {
		t.Fatalf("GetReviewPageData: %v", err)
	}
	if len(pageData.Files) != 1 || pageData.Files[0].Path != "worker.go" {
		t.Fatalf("unexpected pageData.Files: %+v", pageData.Files)
	}
	fetchedFile, err := h.srv.Reviews().GetFile(ctx, created.ReviewID, pageData.Files[0].ID)
	if err != nil || !strings.Contains(fetchedFile.AfterContent, "func Run") {
		t.Fatalf("GetFile err=%v file=%+v", err, fetchedFile)
	}
	comparedFile, err := h.srv.Reviews().CompareFile(ctx, created.ReviewID, 1, 2, "worker.go")
	if err != nil || comparedFile.ChangeType != store.FileChangeModified || comparedFile.Unchanged {
		t.Fatalf("CompareFile err=%v resp=%+v", err, comparedFile)
	}

	bundle, err := h.srv.Reviews().GetAuditContext(ctx, created.ReviewID, 2, 1, "", false)
	if err != nil {
		t.Fatalf("GetAuditContext: %v", err)
	}
	if bundle.ReviewDetail.Revision.Revision != 2 || bundle.BaseDetail == nil || bundle.BaseDetail.Revision.Revision != 1 {
		t.Fatalf("unexpected bundle revisions: target=%d base=%+v", bundle.ReviewDetail.Revision.Revision, bundle.BaseDetail)
	}
	if bundle.GlobalInstructions == nil || !strings.Contains(bundle.GlobalInstructions.ContentMD, "Keep code simple") {
		t.Fatalf("expected GlobalInstructions in bundle, got %+v", bundle.GlobalInstructions)
	}
	if bundle.PriorAudit == nil || bundle.PriorAudit.Audit.ID != auditID || len(bundle.PriorAudit.Findings) != 2 {
		t.Fatalf("expected PriorAudit with 2 triaged findings, got %+v", bundle.PriorAudit)
	}
	gotLearningIDs := make([]string, 0, len(bundle.Learnings))
	for _, l := range bundle.Learnings {
		gotLearningIDs = append(gotLearningIDs, l.ID)
	}
	if !strings.Contains(strings.Join(gotLearningIDs, ","), "go-rule") || !strings.Contains(strings.Join(gotLearningIDs, ","), "krak-rule") {
		t.Fatalf("expected go-rule and krak-rule in bundle learnings, got %v", gotLearningIDs)
	}
	if strings.Contains(strings.Join(gotLearningIDs, ","), "rust-rule") || strings.Contains(strings.Join(gotLearningIDs, ","), "cand-rule") {
		t.Fatalf("did not expect rust-rule or cand-rule in Go review bundle, got %v", gotLearningIDs)
	}

	// KB service methods: search, save global instructions, create + delete learning, delete review.
	searchOut, err := h.srv.SearchKnowledge(ctx, api.SearchRequest{Query: "Krakozhia", Kind: "learning", Limit: 5})
	if err != nil {
		t.Fatalf("SearchKnowledge: %v", err)
	}
	foundSeeded := false
	for _, hit := range searchOut.Hits {
		if hit.ID == "krak-rule" || strings.Contains(hit.Title, "Krakozhia") {
			foundSeeded = true
			break
		}
	}
	if !foundSeeded {
		t.Fatalf("expected seeded Krakozhia record in SearchKnowledge hits, got %+v", searchOut.Hits)
	}
	savedInst, err := h.srv.SaveGlobalInstructions(ctx, api.SaveGlobalInstructionsRequest{ContentMD: "## Core rules\nUpdated from UI.", SourceAgent: "webui"})
	if err != nil || savedInst.Revision != 2 {
		t.Fatalf("SaveGlobalInstructions err=%v inst=%+v", err, savedInst)
	}
	savedLearning, err := h.srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:          "ui-created-rule",
		Project:     "krakozhia",
		Category:    "style",
		Title:       "UI created rule",
		Content:     "Keep buttons crisp.",
		SourceAgent: "webui",
		CreateOnly:  true,
	}, false)
	if err != nil || savedLearning.ID != "ui-created-rule" || savedLearning.SourceAgent != "webui" {
		t.Fatalf("SaveLearning err=%v resp=%+v", err, savedLearning)
	}
	if _, err := h.srv.SaveLearning(ctx, store.SaveLearningInput{
		ID:         "ui-created-rule",
		Project:    "krakozhia",
		Category:   "style",
		Title:      "Conflicting overwrite",
		Content:    "Should not replace original.",
		CreateOnly: true,
	}, false); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("duplicate create_only SaveLearning err = %v, want %v", err, store.ErrConflict)
	}
	if got, err := h.store.GetLearning(ctx, "ui-created-rule"); err != nil || got.Title != "UI created rule" {
		t.Fatalf("expected original learning preserved after create_only collision, got=%+v err=%v", got, err)
	}
	if err := h.srv.DeleteLearning(ctx, "ui-created-rule"); err != nil {
		t.Fatalf("DeleteLearning: %v", err)
	}
	if err := h.srv.Reviews().Delete(ctx, created.ReviewID); err != nil {
		t.Fatalf("Reviews().Delete(%s): %v", created.ReviewID, err)
	}
}

func TestServerCloseClosesTutorialStreamsBeforeWaitingReviewTasks(t *testing.T) {
	h := newAuditTestHarness(t)
	releaseAudit := make(chan struct{})
	h.wf.startBlock = releaseAudit
	t.Cleanup(func() {
		select {
		case <-releaseAudit:
		default:
			close(releaseAudit)
		}
	})

	watchCtx, cancelWatch := context.WithCancel(t.Context())
	t.Cleanup(cancelWatch)
	watchClosed := make(chan error, 1)
	go func() {
		watchClosed <- h.srv.Tutorials().WatchGlobal(watchCtx, tutorialsvc.WatchGlobalOptions{}, func(api.TutorialEvent) error {
			return nil
		})
	}()

	// Wait until the global tutorial worker stream has registered.
	deadline := time.NewTimer(2 * time.Second)
	defer deadline.Stop()
	ticker := time.NewTicker(10 * time.Millisecond)
	defer ticker.Stop()
	for h.srv.Tutorials().OnlineWorkerCount() != 1 {
		select {
		case err := <-watchClosed:
			t.Fatalf("tutorial watch stream exited early: %v", err)
		case <-deadline.C:
			t.Fatalf("timed out waiting for global tutorial worker to register, got count=%d", h.srv.Tutorials().OnlineWorkerCount())
		case <-ticker.C:
		}
	}

	// Create and promote Rev 1 via MCP so triggerAutoAudit blocks inside wf.StartAudit.
	created := h.createSampleReview()
	notesRes := h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
		ReviewID:     created.ReviewID,
		Revision:     1,
		SummaryMD:    "Promote rev 1",
		ReadingOrder: []string{"worker.go"},
	})
	if notesRes.IsError {
		t.Fatalf("save_review_notes failed: %+v", notesRes)
	}

	select {
	case <-h.wf.startNotify:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for rev 1 auto-audit task to start")
	}

	// Start srv.Close while the review background task is still blocked.
	closeDone := make(chan struct{})
	go func() {
		h.srv.Close()
		close(closeDone)
	}()

	// Tutorial watch stream must close immediately without waiting for releaseAudit.
	select {
	case err := <-watchClosed:
		if err != nil {
			t.Fatalf("tutorial watch stream closed with error: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("tutorial watch stream remained open while review background task blocked Close")
	}

	close(releaseAudit)
	select {
	case <-closeDone:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for Server.Close to finish after releasing review task")
	}
}

func TestServerAutoAuditDeltaTriggersAndSkipOptOut(t *testing.T) {
	pushRev := func(t *testing.T, h *auditTestHarness, reviewID, headSHA string) {
		t.Helper()
		if _, err := h.srv.Reviews().AddRevision(t.Context(), &store.AddReviewRevisionInput{
			ReviewID: reviewID,
			HeadSHA:  headSHA,
			Files: []store.ReviewFileInput{
				{
					Path:         "worker.go",
					ChangeType:   store.FileChangeAdded,
					Language:     "go",
					AddedLines:   4,
					AfterContent: "package worker\n\nfunc Run(n int) int {\n\treturn n\n}\n",
					UnifiedDiff:  "--- /dev/null\n+++ b/worker.go\n@@ -0,0 +1,5 @@\n+package worker\n+\n+func Run(n int) int {\n+\treturn n\n+}\n",
				},
			},
		}); err != nil {
			t.Fatalf("AddRevision(%s): %v", headSHA, err)
		}
	}
	assertNoAudit := func(t *testing.T, h *auditTestHarness, msg string) {
		t.Helper()
		select {
		case got := <-h.wf.startNotify:
			t.Fatalf("%s: unexpected audit start %+v", msg, got)
		case <-time.After(150 * time.Millisecond):
		}
	}
	promoteAndCompleteRev1 := func(t *testing.T, h *auditTestHarness, reviewID string) {
		t.Helper()
		res := h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
			ReviewID:     reviewID,
			Revision:     1,
			SummaryMD:    "Promote rev 1.",
			ReadingOrder: []string{"worker.go"},
		})
		if res.IsError {
			t.Fatalf("save_review_notes rev 1 failed: %+v", res.Content)
		}
		var rev1Audit startedAuditCall
		select {
		case rev1Audit = <-h.wf.startNotify:
			if rev1Audit.input.Revision != 1 || rev1Audit.input.Mode != reviewwf.AuditModeFull {
				t.Fatalf("unexpected rev 1 audit: %+v", rev1Audit.input)
			}
		case <-time.After(3 * time.Second):
			t.Fatal("timed out waiting for rev 1 full auto-audit")
		}
		if _, err := h.srv.Reviews().PlanAuditGate(t.Context(), reviewwf.PlanAuditGateInput{
			ReviewID: reviewID,
			AuditID:  rev1Audit.input.AuditID,
			Revision: 1,
			Mode:     reviewwf.AuditModeFull,
		}); err != nil {
			t.Fatalf("PlanAuditGate(rev1): %v", err)
		}
		if _, err := h.srv.Reviews().CompleteAuditRun(t.Context(), &store.CompleteReviewAuditRunInput{
			ReviewID:  reviewID,
			AuditID:   rev1Audit.input.AuditID,
			Reviewer:  store.ReviewerAgy,
			NodeKey:   reviewwf.NodeKeyAgyGeneral,
			SessionID: "agy-rev1",
			SummaryMD: "Done.",
			Findings:  []store.ReviewFindingInput{},
		}); err != nil {
			t.Fatalf("CompleteAuditRun(rev1 agy): %v", err)
		}
	}

	t.Run("skip_audit on rev 1 and unaudited rev 1 suppresses rev 2 auto-delta", func(t *testing.T) {
		h := newAuditTestHarness(t)
		created := h.createSampleReview()

		res := h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
			ReviewID:     created.ReviewID,
			Revision:     1,
			SummaryMD:    "Promote rev 1 without audit.",
			ReadingOrder: []string{"worker.go"},
			SkipAudit:    true,
		})
		if res.IsError {
			t.Fatalf("save_review_notes rev 1 failed: %+v", res.Content)
		}
		assertNoAudit(t, h, "rev 1 skip_audit=true")

		pushRev(t, h, created.ReviewID, "333")
		res = h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
			ReviewID:      created.ReviewID,
			Revision:      2,
			SummaryMD:     "Promote rev 2.",
			StepSummaryMD: "Simplify Run.",
			ReadingOrder:  []string{"worker.go"},
		})
		if res.IsError {
			t.Fatalf("save_review_notes rev 2 failed: %+v", res.Content)
		}
		assertNoAudit(t, h, "rev 2 with unaudited rev 1")
	})

	t.Run("cancelled queued rev 1 audit suppresses rev 2 auto-delta", func(t *testing.T) {
		h := newAuditTestHarness(t)
		created := h.createSampleReview()

		res := h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
			ReviewID:     created.ReviewID,
			Revision:     1,
			SummaryMD:    "Promote rev 1.",
			ReadingOrder: []string{"worker.go"},
		})
		if res.IsError {
			t.Fatalf("save_review_notes rev 1 failed: %+v", res.Content)
		}
		select {
		case <-h.wf.startNotify:
		case <-time.After(3 * time.Second):
			t.Fatal("timed out waiting for rev 1 full auto-audit")
		}

		// Pushing Rev 2 cancels the still-queued Rev 1 audit with zero completed runs.
		pushRev(t, h, created.ReviewID, "333")
		res = h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
			ReviewID:      created.ReviewID,
			Revision:      2,
			SummaryMD:     "Promote rev 2.",
			StepSummaryMD: "Simplify Run.",
			ReadingOrder:  []string{"worker.go"},
		})
		if res.IsError {
			t.Fatalf("save_review_notes rev 2 failed: %+v", res.Content)
		}
		assertNoAudit(t, h, "rev 2 after cancelled zero-run rev 1")
	})

	t.Run("rev 2 auto-starts delta audit once when rev 1 completed a run", func(t *testing.T) {
		h := newAuditTestHarness(t)
		created := h.createSampleReview()
		promoteAndCompleteRev1(t, h, created.ReviewID)

		pushRev(t, h, created.ReviewID, "333")
		res := h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
			ReviewID:      created.ReviewID,
			Revision:      2,
			SummaryMD:     "Promote rev 2.",
			StepSummaryMD: "Simplify Run.",
			ReadingOrder:  []string{"worker.go"},
		})
		if res.IsError {
			t.Fatalf("save_review_notes rev 2 failed: %+v", res.Content)
		}
		select {
		case got := <-h.wf.startNotify:
			if got.input.Revision != 2 || got.input.Mode != reviewwf.AuditModeDelta || got.input.BaseRevision != 1 {
				t.Fatalf("unexpected rev 2 delta auto-audit: %+v", got.input)
			}
		case <-time.After(3 * time.Second):
			t.Fatal("timed out waiting for rev 2 delta auto-audit")
		}

		// Re-saving Rev 2 notes must not start a duplicate audit.
		res = h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
			ReviewID:      created.ReviewID,
			Revision:      2,
			SummaryMD:     "Updated rev 2 summary.",
			StepSummaryMD: "Simplify Run.",
			ReadingOrder:  []string{"worker.go"},
		})
		if res.IsError {
			t.Fatalf("save_review_notes rev 2 repeat failed: %+v", res.Content)
		}
		assertNoAudit(t, h, "rev 2 idempotency")
	})

	t.Run("skip_audit on rev 2 suppresses rev 2 but rev 3 still deltas against rev 1", func(t *testing.T) {
		h := newAuditTestHarness(t)
		created := h.createSampleReview()
		promoteAndCompleteRev1(t, h, created.ReviewID)

		pushRev(t, h, created.ReviewID, "333")
		res := h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
			ReviewID:      created.ReviewID,
			Revision:      2,
			SummaryMD:     "Promote rev 2 without audit.",
			StepSummaryMD: "Format only.",
			ReadingOrder:  []string{"worker.go"},
			SkipAudit:     true,
		})
		if res.IsError {
			t.Fatalf("save_review_notes rev 2 skip_audit failed: %+v", res.Content)
		}
		assertNoAudit(t, h, "rev 2 skip_audit=true")

		pushRev(t, h, created.ReviewID, "444")
		res = h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
			ReviewID:      created.ReviewID,
			Revision:      3,
			SummaryMD:     "Promote rev 3.",
			StepSummaryMD: "Real fix.",
			ReadingOrder:  []string{"worker.go"},
		})
		if res.IsError {
			t.Fatalf("save_review_notes rev 3 failed: %+v", res.Content)
		}
		select {
		case got := <-h.wf.startNotify:
			if got.input.Revision != 3 || got.input.Mode != reviewwf.AuditModeDelta || got.input.BaseRevision != 1 {
				t.Fatalf("unexpected rev 3 delta auto-audit: %+v", got.input)
			}
		case <-time.After(3 * time.Second):
			t.Fatal("timed out waiting for rev 3 delta auto-audit against rev 1")
		}
	})
}

func TestServerReviewAuditGraphEndToEnd(t *testing.T) {
	ctx := t.Context()
	h := newAuditTestHarness(t)

	// Seed two Go skills to verify GetAuditContext skillNames filtering.
	goLangs := []string{"go"}
	goSkill := func(name string) {
		if _, err := h.srv.Reviews().UpsertSkill(ctx, &store.UpsertReviewSkillInput{
			Name:      name,
			Languages: &goLangs,
			Files: []store.ReviewSkillFileInput{
				{RelPath: "SKILL.md", Content: []byte("---\nname: " + name + "\ndescription: " + name + " desc\n---\nBody\n")},
			},
		}); err != nil {
			t.Fatalf("UpsertSkill(%s): %v", name, err)
		}
	}
	goSkill("skill-alpha")
	goSkill("skill-beta")

	created, err := h.srv.Reviews().Create(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "feat: multi-bundle graph audit",
		Branch:  "feat/graph-e2e",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{Path: "internal/store/a.go", ChangeType: store.FileChangeAdded, Language: "go", AddedLines: 30, AfterContent: "package store\nfunc A() int {\n\treturn 1\n}\n"},
			{Path: "internal/store/b.go", ChangeType: store.FileChangeAdded, Language: "go", AddedLines: 25, AfterContent: "package store\nfunc B() int {\n\treturn 2\n}\n"},
			{Path: "internal/server/c.go", ChangeType: store.FileChangeAdded, Language: "go", AddedLines: 20, AfterContent: "package server\nfunc C() int {\n\treturn 3\n}\n"},
		},
	})
	if err != nil {
		t.Fatalf("Create review: %v", err)
	}
	if res := h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
		ReviewID:     created.ReviewID,
		Revision:     1,
		SummaryMD:    "Graph e2e review.",
		ReadingOrder: []string{"internal/store/a.go"},
		SkipAudit:    true,
	}); res.IsError {
		t.Fatalf("save_review_notes failed: %+v", res.Content)
	}

	// Verify skillNames filtering on GetAuditContext.
	filteredCtx, err := h.srv.Reviews().GetAuditContext(ctx, created.ReviewID, 1, 0, "", true, "skill-beta")
	if err != nil {
		t.Fatalf("GetAuditContext(skillNames): %v", err)
	}
	if len(filteredCtx.ReviewSkills) != 1 || filteredCtx.ReviewSkills[0].Name != "skill-beta" {
		t.Fatalf("expected only skill-beta, got %+v", filteredCtx.ReviewSkills)
	}
	emptyCtx, err := h.srv.Reviews().GetAuditContext(ctx, created.ReviewID, 1, 0, "", true)
	if err != nil || len(emptyCtx.ReviewSkills) != 0 {
		t.Fatalf("expected 0 skills for explicit empty filter, got %+v err=%v", emptyCtx.ReviewSkills, err)
	}
	unknownCtx, err := h.srv.Reviews().GetAuditContext(ctx, created.ReviewID, 1, 0, "", true, "no-such-skill")
	if err != nil || len(unknownCtx.ReviewSkills) != 0 {
		t.Fatalf("expected 0 skills for unknown filter, got %+v err=%v", unknownCtx.ReviewSkills, err)
	}
	unfilteredCtx, err := h.srv.Reviews().GetAuditContext(ctx, created.ReviewID, 1, 0, "", false)
	if err != nil || len(unfilteredCtx.ReviewSkills) == 0 {
		t.Fatalf("expected matched skills when filterSkills=false, got %+v err=%v", unfilteredCtx.ReviewSkills, err)
	}

	started, err := h.srv.Reviews().StartAudit(ctx, created.ReviewID, &api.StartReviewAuditRequest{
		Revision: 1,
		Mode:     store.AuditModeFull,
	})
	if err != nil {
		t.Fatalf("StartAudit: %v", err)
	}
	auditID := started.Audit.ID

	// Standard path: 3 non-doc files, 75 changed lines.
	gate, err := h.srv.Reviews().PlanAuditGate(ctx, reviewwf.PlanAuditGateInput{
		ReviewID: created.ReviewID,
		AuditID:  auditID,
		Revision: 1,
		Mode:     reviewwf.AuditModeFull,
	})
	if err != nil {
		t.Fatalf("PlanAuditGate: %v", err)
	}
	if gate.TinyDiff || gate.DocsOnly || gate.NonDocFiles != 3 || gate.ChangedLines != 75 || len(gate.Bundles) != 2 {
		t.Fatalf("unexpected gate result: %+v", gate)
	}

	plan := reviewwf.AuditPlan{
		Summary: "Review store and server changes",
		Selected: []reviewwf.PlannedLens{
			{Lens: reviewwf.LensCorrectnessSecurity, NodeKey: "agy:correctness-security", Model: reviewwf.ModelGeminiHeliumXHigh, ReasoningEffort: reviewwf.EffortXHigh, TargetBundles: []string{"B1"}, AssignedSkills: []string{"skill-alpha"}},
		},
		Skipped: []reviewwf.SkippedLens{
			{Lens: reviewwf.LensInfraOps, NodeKey: "agy:infra-ops", Reason: "no infra files"},
		},
	}
	if err := h.srv.Reviews().ApplyAuditPlan(ctx, reviewwf.ApplyAuditPlanInput{
		ReviewID:         created.ReviewID,
		AuditID:          auditID,
		Gate:             gate,
		Plan:             plan,
		PlannerSessionID: "planner-sess-1",
	}); err != nil {
		t.Fatalf("ApplyAuditPlan: %v", err)
	}

	// Complete specialist and codex with overlapping findings plus one missing-file noise item.
	if _, err := h.srv.Reviews().CompleteAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  created.ReviewID,
		AuditID:   auditID,
		NodeKey:   "agy:correctness-security",
		Reviewer:  store.ReviewerAgy,
		SessionID: "sec-1",
		SummaryMD: "Security pass done.",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityHigh, FilePath: "internal/store/a.go", Side: store.SideAfter, StartLine: 2, EndLine: 4, Title: "Store issue", BodyMD: "Check A."},
			{Severity: store.FindingSeverityLow, FilePath: "does/not/exist.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, Title: "Bad anchor", BodyMD: "Ghost."},
		},
	}); err != nil {
		t.Fatalf("CompleteAuditRun(specialist): %v", err)
	}
	if _, err := h.srv.Reviews().CompleteAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  created.ReviewID,
		AuditID:   auditID,
		NodeKey:   reviewwf.NodeKeyCodexFull,
		Reviewer:  store.ReviewerCodex,
		SessionID: "codex-1",
		SummaryMD: "Codex pass done.",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityHigh, FilePath: "internal/store/a.go", Side: store.SideAfter, StartLine: 2, EndLine: 3, Title: "Same store issue", BodyMD: "Matches specialist."},
		},
	}); err != nil {
		t.Fatalf("CompleteAuditRun(codex:full): %v", err)
	}

	anchorRes, err := h.srv.Reviews().ValidateAuditAnchors(ctx, reviewwf.ValidateAnchorsInput{
		ReviewID: created.ReviewID,
		AuditID:  auditID,
		Revision: 1,
	})
	if err != nil {
		t.Fatalf("ValidateAuditAnchors: %v", err)
	}
	if anchorRes.TotalFindings != 3 || anchorRes.VerifiedCount != 2 || anchorRes.UnverifiedCount != 1 {
		t.Fatalf("unexpected anchor validation counts: %+v", anchorRes)
	}

	audAfterVal, err := h.srv.Reviews().GetAudit(ctx, created.ReviewID, auditID)
	if err != nil {
		t.Fatalf("GetAudit: %v", err)
	}
	secID := audAfterVal.Findings[0].ID
	noiseID := audAfterVal.Findings[1].ID
	codexID := audAfterVal.Findings[2].ID
	if err := h.srv.Reviews().ApplyAuditSynthesis(ctx, reviewwf.ApplyAuditSynthesisInput{
		ReviewID: created.ReviewID,
		AuditID:  auditID,
		Result: reviewwf.SynthesizeAuditResult{
			SessionID: "synth-1",
			SummaryMD: "Clustered duplicate and dismissed ghost anchor.",
			Clusters:  []reviewwf.SynthesisCluster{{CanonicalFindingID: codexID, DuplicateIDs: []int64{secID}}},
			Dismissals: []reviewwf.SynthesisDismissal{
				{FindingID: noiseID, Reason: "missing file"},
			},
		},
	}); err != nil {
		t.Fatalf("ApplyAuditSynthesis: %v", err)
	}

	finalAudit, err := h.srv.Reviews().GetAudit(ctx, created.ReviewID, auditID)
	if err != nil {
		t.Fatalf("GetAudit(final): %v", err)
	}
	for _, r := range finalAudit.Runs {
		if r.NodeKey == reviewwf.NodeKeyPlanner && r.Status != store.AuditRunStatusCompleted {
			t.Fatalf("expected planner completed, got %+v", r)
		}
		if r.NodeKey == reviewwf.NodeKeySynthesizer && r.Status != store.AuditRunStatusCompleted {
			t.Fatalf("expected synthesizer completed, got %+v", r)
		}
		if r.NodeKey == "agy:infra-ops" && r.Status != store.AuditRunStatusSkipped {
			t.Fatalf("expected infra-ops skipped, got %+v", r)
		}
	}

	// Push Rev 2 changing only 1 line in 1 file of a 3-file review -> delta gate hits TinyDiff=true.
	if _, err := h.srv.Reviews().AddRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: created.ReviewID,
		HeadSHA:  "rev2-head",
		Files: []store.ReviewFileInput{
			{Path: "internal/store/a.go", ChangeType: store.FileChangeAdded, Language: "go", AddedLines: 30, AfterContent: "package store\nfunc A() int {\n\treturn 42\n}\n"},
			{Path: "internal/store/b.go", ChangeType: store.FileChangeAdded, Language: "go", AddedLines: 25, AfterContent: "package store\nfunc B() int {\n\treturn 2\n}\n"},
			{Path: "internal/server/c.go", ChangeType: store.FileChangeAdded, Language: "go", AddedLines: 20, AfterContent: "package server\nfunc C() int {\n\treturn 3\n}\n"},
		},
	}); err != nil {
		t.Fatalf("AddRevision(2): %v", err)
	}
	if res := h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
		ReviewID:      created.ReviewID,
		Revision:      2,
		SummaryMD:     "Tiny 1-line fix.",
		StepSummaryMD: "Return 42 in A.",
		ReadingOrder:  []string{"internal/store/a.go"},
		SkipAudit:     true,
	}); res.IsError {
		t.Fatalf("save_review_notes rev 2 failed: %+v", res.Content)
	}
	deltaAud, err := h.srv.Reviews().StartAudit(ctx, created.ReviewID, &api.StartReviewAuditRequest{
		Revision:     2,
		Mode:         store.AuditModeDelta,
		BaseRevision: 1,
	})
	if err != nil {
		t.Fatalf("StartAudit(delta rev 2): %v", err)
	}
	deltaGate, err := h.srv.Reviews().PlanAuditGate(ctx, reviewwf.PlanAuditGateInput{
		ReviewID:     created.ReviewID,
		AuditID:      deltaAud.Audit.ID,
		Revision:     2,
		Mode:         reviewwf.AuditModeDelta,
		BaseRevision: 1,
	})
	if err != nil {
		t.Fatalf("PlanAuditGate(delta rev 2): %v", err)
	}
	if !deltaGate.TinyDiff || deltaGate.NonDocFiles != 1 || deltaGate.ChangedLines != 2 || len(deltaGate.Bundles) != 2 {
		t.Fatalf("expected delta tiny-diff (1 file, 2 lines, 2 bundles), got %+v", deltaGate)
	}
	if len(deltaGate.TouchedPaths) != 1 || deltaGate.TouchedPaths[0] != "internal/store/a.go" {
		t.Fatalf("expected delta TouchedPaths=[internal/store/a.go], got %+v", deltaGate.TouchedPaths)
	}
	assertAgyGeneralSpec := func(stage string) {
		t.Helper()
		aud, err := h.srv.Reviews().GetAudit(ctx, created.ReviewID, deltaAud.Audit.ID)
		if err != nil {
			t.Fatalf("GetAudit(%s): %v", stage, err)
		}
		for _, r := range aud.Runs {
			if r.NodeKey == reviewwf.NodeKeyAgyGeneral {
				if r.Model != reviewwf.ModelGeminiHeliumXHigh || r.ReasoningEffort != reviewwf.EffortXHigh {
					t.Fatalf("%s agy:general model=%q effort=%q, want %q/%q", stage, r.Model, r.ReasoningEffort, reviewwf.ModelGeminiHeliumXHigh, reviewwf.EffortXHigh)
				}
				return
			}
		}
		t.Fatalf("%s missing %s run in %+v", stage, reviewwf.NodeKeyAgyGeneral, aud.Runs)
	}
	assertAgyGeneralSpec("PlanAuditGate")
	if err := h.srv.Reviews().ApplyAuditPlan(ctx, reviewwf.ApplyAuditPlanInput{
		ReviewID: created.ReviewID,
		AuditID:  deltaAud.Audit.ID,
		Gate:     deltaGate,
		Plan:     reviewwf.BuildDeterministicFallbackPlan(&deltaGate, "tiny-diff fast path"),
	}); err != nil {
		t.Fatalf("ApplyAuditPlan(delta tiny): %v", err)
	}
	assertAgyGeneralSpec("ApplyAuditPlan")
	if err := h.srv.Reviews().SkipAuditSynthesizer(ctx, reviewwf.SkipSynthesizerInput{
		ReviewID: created.ReviewID,
		AuditID:  deltaAud.Audit.ID,
		Reason:   "no raw findings",
	}); err != nil {
		t.Fatalf("SkipAuditSynthesizer: %v", err)
	}

	// Verify ApplyAuditPlan returns nil without ErrConflict when the audit was cancelled mid-plan.
	if _, err := h.srv.Reviews().CancelAudit(ctx, created.ReviewID, deltaAud.Audit.ID, "superseded"); err != nil {
		t.Fatalf("CancelAudit: %v", err)
	}
	if err := h.srv.Reviews().ApplyAuditPlan(ctx, reviewwf.ApplyAuditPlanInput{
		ReviewID: created.ReviewID,
		AuditID:  deltaAud.Audit.ID,
		Gate:     gate,
		Plan:     plan,
	}); err != nil {
		t.Fatalf("ApplyAuditPlan on cancelled audit returned error: %v", err)
	}
}
