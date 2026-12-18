package server_test

import (
	"bufio"
	"bytes"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"
	"go.temporal.io/sdk/temporal"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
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

func (f *fakeAuditWorkflowClient) RequestRetryReviewer(_ context.Context, _, _ string, reviewer reviewwf.Reviewer) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.retryErr != nil {
		return f.retryErr
	}
	f.retries = append(f.retries, string(reviewer))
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

func (h *auditTestHarness) doJSON(method, path, token string, payload, dst any) int {
	h.t.Helper()
	var body []byte
	if payload != nil {
		var err error
		body, err = json.Marshal(payload)
		if err != nil {
			h.t.Fatalf("marshal %s %s: %v", method, path, err)
		}
	}
	req, err := http.NewRequestWithContext(h.t.Context(), method, h.ts.URL+path, bytes.NewReader(body))
	if err != nil {
		h.t.Fatalf("new request %s %s: %v", method, path, err)
	}
	if payload != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	} else {
		req.Header.Set("Origin", h.ts.URL)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		h.t.Fatalf("do %s %s: %v", method, path, err)
	}
	defer func() { _ = resp.Body.Close() }()
	if dst != nil && resp.StatusCode < 300 {
		if err := json.UnmarshalRead(resp.Body, dst); err != nil {
			h.t.Fatalf("decode %s %s: %v", method, path, err)
		}
	}
	return resp.StatusCode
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
	var created api.CreateReviewResponse
	status := h.doJSON(http.MethodPost, "/api/v1/reviews", "secret-token-123", api.CreateReviewRequest{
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
	}, &created)
	if status != http.StatusOK {
		h.t.Fatalf("create review status = %d", status)
	}
	return created
}

func TestReviewAuditsHTTPAuthAndOrigin(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{
		Inference: &fakeInference{},
		Token:     "secret-token-123",
		PublicURL: "https://kb.example.com/",
		Version:   "test",
	})
	h := srv.Handler()

	cases := []struct {
		name        string
		method      string
		path        string
		authHeader  string
		secFetch    string
		body        string
		wantStatus  int
		wantContain string
	}{
		{
			name:       "authed start audit requires bearer token",
			method:     http.MethodPost,
			path:       "/api/v1/reviews/rev_abc/audits",
			body:       `{}`,
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "authed finalize audit requires bearer token",
			method:     http.MethodPost,
			path:       "/api/v1/reviews/rev_abc/audits/aud_1/finalize",
			body:       `{}`,
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:        "authed start audit returns 503 when store is unconfigured",
			method:      http.MethodPost,
			path:        "/api/v1/reviews/rev_abc/audits",
			authHeader:  "Bearer secret-token-123",
			body:        `{}`,
			wantStatus:  http.StatusServiceUnavailable,
			wantContain: "store unavailable",
		},
		{
			name:       "cross-site browser start audit rejected with 403",
			method:     http.MethodPost,
			path:       "/reviews/rev_abc/htmx/audits/start",
			secFetch:   "cross-site",
			wantStatus: http.StatusForbidden,
		},
		{
			name:       "authed audit-context requires bearer token",
			method:     http.MethodGet,
			path:       "/api/v1/reviews/rev_abc/audit-context",
			wantStatus: http.StatusUnauthorized,
		},
		{
			name:       "cross-site browser fix-plan rejected with 403",
			method:     http.MethodPost,
			path:       "/reviews/rev_abc/htmx/audits/aud_1/fix-plan",
			secFetch:   "cross-site",
			wantStatus: http.StatusForbidden,
		},
		{
			name:       "cross-site browser finding decision rejected with 403",
			method:     http.MethodPost,
			path:       "/reviews/rev_abc/htmx/audits/aud_1/findings/1/decision",
			secFetch:   "cross-site",
			wantStatus: http.StatusForbidden,
		},
		{
			name:       "cross-site browser delete review rejected with 403",
			method:     http.MethodDelete,
			path:       "/reviews/rev_abc/htmx",
			secFetch:   "cross-site",
			wantStatus: http.StatusForbidden,
		},
		{
			name:        "authed retry returns 503 when temporal is unconfigured",
			method:      http.MethodPost,
			path:        "/api/v1/reviews/rev_abc/audits/aud_1/runs/codex/retry",
			authHeader:  "Bearer secret-token-123",
			wantStatus:  http.StatusServiceUnavailable,
			wantContain: "temporal audit workflow is not configured",
		},
		{
			name:        "authed ask returns 503 when temporal is unconfigured",
			method:      http.MethodPost,
			path:        "/api/v1/reviews/rev_abc/audits/aud_1/findings/1/ask",
			authHeader:  "Bearer secret-token-123",
			body:        `{"body_md":"check caller"}`,
			wantStatus:  http.StatusServiceUnavailable,
			wantContain: "temporal audit workflow is not configured",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			req := httptest.NewRequest(tc.method, tc.path, strings.NewReader(tc.body))
			if tc.authHeader != "" {
				req.Header.Set("Authorization", tc.authHeader)
			}
			if tc.secFetch != "" {
				req.Header.Set("Sec-Fetch-Site", tc.secFetch)
			}
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if tc.wantContain != "" && !strings.Contains(rec.Body.String(), tc.wantContain) {
				t.Fatalf("body = %q, want substring %q", rec.Body.String(), tc.wantContain)
			}
		})
	}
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
	agentCh := openSSEStream(t, watchCtx, h.ts.URL+"/api/v1/reviews/"+created.ReviewID+"/events", "secret-token-123")

	auditID := autoAudit.input.AuditID
	status := h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/agy/status", created.ReviewID, auditID), "secret-token-123", api.UpdateReviewAuditRunRequest{
		Status:       store.AuditRunStatusRunning,
		StageMessage: "Analyzing worker.go",
		SessionID:    "agy-sess-1",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("update run status = %d", status)
	}

	var afterComplete api.ReviewAuditDetailResponse
	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/agy/complete", created.ReviewID, auditID), "secret-token-123", api.CompleteReviewAuditRunRequest{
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
	}, &afterComplete)
	if status != http.StatusOK || len(afterComplete.Findings) != 1 {
		t.Fatalf("complete agy status=%d findings=%d", status, len(afterComplete.Findings))
	}
	findingID := afterComplete.Findings[0].ID

	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/codex/complete", created.ReviewID, auditID), "secret-token-123", api.CompleteReviewAuditRunRequest{
		SessionID: "codex-sess-1",
		SummaryMD: "No additional findings.",
		Findings:  []store.ReviewFindingInput{},
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("complete codex status = %d", status)
	}

	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/finalize", created.ReviewID, auditID), "secret-token-123", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("finalize status = %d", status)
	}

	waitSSEEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "agent_review.ready_for_triage" && ev.AuditID == auditID
	}, "live agent watcher wakes on agent_review.ready_for_triage")

	reconnCtx, cancelReconn := context.WithCancel(ctx)
	reconnCh := openSSEStream(t, reconnCtx, h.ts.URL+"/api/v1/reviews/"+created.ReviewID+"/events", "secret-token-123")
	waitSSEEvent(t, reconnCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "agent_review.ready_for_triage" && ev.AuditID == auditID
	}, "reconnecting agent watcher replays agent_review.ready_for_triage")
	cancelReconn()

	var detail api.ReviewDetailResponse
	status = h.doJSON(http.MethodGet, "/api/v1/reviews/"+created.ReviewID, "secret-token-123", nil, &detail)
	if status != http.StatusOK || detail.LatestAudit == nil || !strings.Contains(detail.AuditWorkflowURL, "https://temporal.example.com/") {
		t.Fatalf("unexpected review detail audit fields: status=%d wfURL=%q latest=%+v", status, detail.AuditWorkflowURL, detail.LatestAudit)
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

	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/findings/%d/reply", created.ReviewID, auditID, findingID), "secret-token-123", api.ReplyReviewFindingRequest{
		Reviewer: store.ReviewerAgy,
		Stance:   store.FindingStanceMaintained,
		BodyMD:   "Run is exported, so external callers can still pass math.MaxInt.",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("finding reply status = %d", status)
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
	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/aud_wrong/findings/%d/ask", created.ReviewID, findingID), "secret-token-123", api.AskReviewFindingRequest{
		BodyMD: "Wrong audit ID",
	}, nil)
	if status != http.StatusNotFound {
		t.Fatalf("ask with mismatched auditID status = %d, want 404", status)
	}
	// Human ask rolls back its message cleanly when Temporal rejects the Update.
	h.wf.mu.Lock()
	h.wf.followupErr = temporal.NewNonRetryableApplicationError("reviewer has not completed review yet", reviewwf.ErrTypeUpdateRejected, nil)
	h.wf.mu.Unlock()
	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/findings/%d/ask", created.ReviewID, auditID, findingID), "secret-token-123", api.AskReviewFindingRequest{
		BodyMD: "Rejected question.",
	}, nil)
	if status != http.StatusConflict {
		t.Fatalf("human ask on Temporal validation rejection status = %d, want 409", status)
	}
	h.wf.mu.Lock()
	h.wf.followupErr = temporal.NewNonRetryableApplicationError("unexpected activity invalid input", reviewwf.ErrTypeInvalidInput, nil)
	h.wf.mu.Unlock()
	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/findings/%d/ask", created.ReviewID, auditID, findingID), "secret-token-123", api.AskReviewFindingRequest{
		BodyMD: "InvalidInput non-rejection question.",
	}, nil)
	if status != http.StatusInternalServerError {
		t.Fatalf("human ask on non-rejection InvalidInput status = %d, want 500", status)
	}
	h.wf.mu.Lock()
	h.wf.followupErr = errors.New("temporal unavailable")
	h.wf.mu.Unlock()
	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/findings/%d/ask", created.ReviewID, auditID, findingID), "secret-token-123", api.AskReviewFindingRequest{
		BodyMD: "Transient failed question.",
	}, nil)
	if status != http.StatusInternalServerError {
		t.Fatalf("human ask on update error status = %d, want 500", status)
	}
	h.wf.mu.Lock()
	h.wf.followupErr = nil
	h.wf.mu.Unlock()
	afterFailedAsk, err := h.store.GetReviewAudit(ctx, created.ReviewID, auditID)
	if err != nil {
		t.Fatalf("GetReviewAudit after failed ask: %v", err)
	}
	for _, m := range afterFailedAsk.Findings[0].Messages {
		if m.BodyMD == "Transient failed question." || m.BodyMD == "Rejected question." || m.BodyMD == "InvalidInput non-rejection question." {
			t.Fatalf("expected failed human question to roll back, found %+v", m)
		}
	}

	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/findings/%d/ask", created.ReviewID, auditID, findingID), "secret-token-123", api.AskReviewFindingRequest{
		BodyMD: "Should we return an error or saturate?",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("human ask status = %d, want 200", status)
	}

	// Fix plan wakes live & reconnecting watchers, and Rev 2 push preserves fixes_approved for mark_findings_fixed.
	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/fix-plan", created.ReviewID, auditID), "secret-token-123", api.SubmitReviewFixPlanRequest{
		ApprovedFindingIDs: []int64{findingID},
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("fix-plan status = %d, want 200", status)
	}

	waitSSEEvent(t, agentCh, func(ev api.ReviewEvent) bool {
		return ev.Event == "findings.fix_approved" && ev.AuditID == auditID
	}, "live agent watcher wakes on findings.fix_approved")

	reconn2Ctx, cancelReconn2 := context.WithCancel(ctx)
	reconn2Ch := openSSEStream(t, reconn2Ctx, h.ts.URL+"/api/v1/reviews/"+created.ReviewID+"/events", "secret-token-123")
	waitSSEEvent(t, reconn2Ch, func(ev api.ReviewEvent) bool {
		return ev.Event == "findings.fix_approved" && ev.AuditID == auditID
	}, "reconnecting agent watcher replays findings.fix_approved")
	cancelReconn2()

	var rev2 api.CreateReviewResponse
	status = h.doJSON(http.MethodPost, "/api/v1/reviews/"+created.ReviewID+"/revisions", "secret-token-123", api.AddReviewRevisionRequest{
		HeadSHA: "333",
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
	}, &rev2)
	if status != http.StatusOK || rev2.Revision != 2 {
		t.Fatalf("push rev 2 status=%d rev=%d", status, rev2.Revision)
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
	status := h.doJSON(http.MethodPost, "/api/v1/reviews/"+created.ReviewID+"/revisions", "secret-token-123", api.AddReviewRevisionRequest{
		HeadSHA: "333",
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
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("push rev 2 status = %d", status)
	}
	h.callMCP("save_review_notes", api.SaveReviewNotesRequest{
		ReviewID:      created.ReviewID,
		Revision:      2,
		SummaryMD:     "Simplified Run.",
		StepSummaryMD: "Return n directly.",
		Tests:         []store.ReviewTestEntry{{Command: "go test ./...", Passed: true}},
		ReadingOrder:  []string{"worker.go"},
	})

	// Start manual delta audit on Rev 2, complete agy with 0 findings, and reconcile timed-out codex via FinalizeReviewAuditRequest.
	var deltaResp api.ReviewAuditDetailResponse
	status = h.doJSON(http.MethodPost, "/api/v1/reviews/"+created.ReviewID+"/audits", "secret-token-123", api.StartReviewAuditRequest{
		Revision: 2,
		Mode:     store.AuditModeDelta,
	}, &deltaResp)
	if status != http.StatusOK || deltaResp.Audit.Mode != store.AuditModeDelta || deltaResp.Audit.BaseRevision != 1 {
		t.Fatalf("start delta audit status=%d audit=%+v", status, deltaResp.Audit)
	}

	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/agy/complete", created.ReviewID, deltaResp.Audit.ID), "secret-token-123", api.CompleteReviewAuditRunRequest{
		SessionID: "agy-delta-1",
		SummaryMD: "Clean delta.",
		Findings:  []store.ReviewFindingInput{},
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("complete agy status = %d", status)
	}

	var finResp api.ReviewAuditDetailResponse
	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/finalize", created.ReviewID, deltaResp.Audit.ID), "secret-token-123", api.FinalizeReviewAuditRequest{
		FailedReviewers: []store.FailedReviewerRun{{Reviewer: store.ReviewerCodex, Error: "heartbeat timeout"}},
	}, &finResp)
	if status != http.StatusOK || finResp.Audit.Status != store.AuditStatusAwaitingHuman {
		t.Fatalf("finalize with timed-out codex status=%d audit=%+v", status, finResp.Audit)
	}

	// Failed retry Update rolls back both review_audit_runs and review_audits.status.
	h.wf.mu.Lock()
	h.wf.retryErr = errors.New("workflow closed")
	h.wf.mu.Unlock()
	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/codex/retry", created.ReviewID, deltaResp.Audit.ID), "secret-token-123", nil, nil)
	if status != http.StatusInternalServerError {
		t.Fatalf("retry codex on update error status = %d, want 500", status)
	}
	h.wf.mu.Lock()
	h.wf.retryErr = nil
	h.wf.mu.Unlock()
	revertedAudit, err := h.store.GetReviewAudit(t.Context(), created.ReviewID, deltaResp.Audit.ID)
	if err != nil || revertedAudit.Audit.Status != store.AuditStatusAwaitingHuman {
		t.Fatalf("expected audit status rolled back to awaiting_human, got %q err=%v", revertedAudit.Audit.Status, err)
	}

	// Retry failed codex run, then push Rev 3 to cancel the active delta audit.
	status = h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/codex/retry", created.ReviewID, deltaResp.Audit.ID), "secret-token-123", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("retry codex status = %d", status)
	}

	status = h.doJSON(http.MethodPost, "/api/v1/reviews/"+created.ReviewID+"/revisions", "secret-token-123", api.AddReviewRevisionRequest{
		HeadSHA: "444",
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
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("push rev 3 status = %d", status)
	}

	// CancelAudit dispatches asynchronously in the server background pool.
	deadline := time.After(3 * time.Second)
	for {
		h.wf.mu.Lock()
		cancelled := append([]string(nil), h.wf.cancelled...)
		h.wf.mu.Unlock()
		if len(cancelled) > 0 && cancelled[len(cancelled)-1] == deltaResp.Audit.WorkflowID {
			break
		}
		select {
		case <-h.wf.cancelNotify:
		case <-deadline:
			t.Fatalf("timed out waiting for stale delta workflow %s cancel, got %v", deltaResp.Audit.WorkflowID, cancelled)
		}
	}

	h.wf.mu.Lock()
	retries := append([]string(nil), h.wf.retries...)
	h.wf.mu.Unlock()
	if len(retries) != 1 || retries[0] != store.ReviewerCodex {
		t.Fatalf("expected codex retry signal, got %v", retries)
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

	var afterAgy api.ReviewAuditDetailResponse
	if status := h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/agy/complete", created.ReviewID, auditID), "secret-token-123", api.CompleteReviewAuditRunRequest{
		SessionID: "agy-1",
		SummaryMD: "Found simplification.",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityLow, Category: store.FindingCategorySimplification, FilePath: "worker.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, Title: "Simplify Run", BodyMD: "Inline helper."},
			{Severity: store.FindingSeverityLow, Category: store.FindingCategoryDeadTest, FilePath: "worker.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, Title: "Dead test", BodyMD: "Remove tautology."},
		},
	}, &afterAgy); status != http.StatusOK || len(afterAgy.Findings) != 2 {
		t.Fatalf("complete agy status=%d findings=%d", status, len(afterAgy.Findings))
	}
	if status := h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/codex/complete", created.ReviewID, auditID), "secret-token-123", api.CompleteReviewAuditRunRequest{
		SessionID: "codex-1",
		SummaryMD: "Clean.",
		Findings:  []store.ReviewFindingInput{},
	}, nil); status != http.StatusOK {
		t.Fatalf("complete codex status = %d", status)
	}
	if status := h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/finalize", created.ReviewID, auditID), "secret-token-123", nil, nil); status != http.StatusOK {
		t.Fatalf("finalize status = %d", status)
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

	// API callers can inspect individual audit detail and persist per-finding Fix Queue decisions.
	var gotAudit api.ReviewAuditDetailResponse
	if status := h.doJSON(http.MethodGet, fmt.Sprintf("/api/v1/reviews/%s/audits/%s", created.ReviewID, auditID), "secret-token-123", nil, &gotAudit); status != http.StatusOK || gotAudit.Audit.ID != auditID {
		t.Fatalf("GET audit detail status=%d audit=%+v", status, gotAudit.Audit)
	}
	var decided api.ReviewAuditDetailResponse
	if status := h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/findings/%d/decision", created.ReviewID, auditID, afterAgy.Findings[0].ID), "secret-token-123", api.SetReviewFindingDecisionRequest{
		Decision: store.FindingHumanApproved,
	}, &decided); status != http.StatusOK || decided.Findings[0].HumanDecision != store.FindingHumanApproved {
		t.Fatalf("POST finding decision status=%d finding=%+v", status, decided.Findings)
	}
	if _, err := h.store.CompleteActiveReviewAudits(ctx, created.ReviewID); err != nil {
		t.Fatalf("CompleteActiveReviewAudits: %v", err)
	}
	if status := h.doJSON(http.MethodPost, fmt.Sprintf("/api/v1/reviews/%s/audits/%s/fix-plan", created.ReviewID, auditID), "secret-token-123", api.SubmitReviewFixPlanRequest{
		ApprovedFindingIDs: []int64{afterAgy.Findings[0].ID},
	}, nil); status != http.StatusConflict {
		t.Fatalf("POST fix-plan on completed audit status = %d, want 409", status)
	}
	if gotCompleted, err := h.store.GetReviewAudit(ctx, created.ReviewID, auditID); err != nil || gotCompleted.Audit.Status != store.AuditStatusCompleted {
		t.Fatalf("expected audit to remain completed after rejected fix-plan, got=%+v err=%v", gotCompleted.Audit, err)
	}

	// Push Rev 2 and fetch unified audit-context bundle for Rev 2 with base_revision=1.
	if status := h.doJSON(http.MethodPost, "/api/v1/reviews/"+created.ReviewID+"/revisions", "secret-token-123", api.AddReviewRevisionRequest{
		HeadSHA: "333",
		Files: []store.ReviewFileInput{
			{Path: "worker.go", ChangeType: store.FileChangeAdded, Language: "go", AddedLines: 3, AfterContent: "package worker\n\nfunc Run(n int) int { return n }\n", UnifiedDiff: "--- /dev/null\n+++ b/worker.go\n@@ -0,0 +1,3 @@\n+package worker\n+\n+func Run(n int) int { return n }\n"},
		},
	}, nil); status != http.StatusOK {
		t.Fatalf("push rev 2 status = %d", status)
	}

	// Verify granular page data (no file bodies), single-file endpoint, and compare-file endpoint.
	pageData, err := h.store.GetReviewPageData(ctx, created.ReviewID, 2)
	if err != nil {
		t.Fatalf("GetReviewPageData: %v", err)
	}
	if len(pageData.Files) != 1 || pageData.Files[0].Path != "worker.go" {
		t.Fatalf("unexpected pageData.Files: %+v", pageData.Files)
	}
	var fetchedFile store.ReviewFile
	if status := h.doJSON(http.MethodGet, fmt.Sprintf("/reviews/api/reviews/%s/files/%d", created.ReviewID, pageData.Files[0].ID), "", nil, &fetchedFile); status != http.StatusOK || !strings.Contains(fetchedFile.AfterContent, "func Run") {
		t.Fatalf("GET single review file status=%d file=%+v", status, fetchedFile)
	}
	var comparedFile api.ReviewCompareFileResponse
	if status := h.doJSON(http.MethodGet, fmt.Sprintf("/reviews/api/reviews/%s/compare-file?base=1&head=2&path=worker.go", created.ReviewID), "", nil, &comparedFile); status != http.StatusOK || comparedFile.ChangeType != store.FileChangeModified || comparedFile.Unchanged {
		t.Fatalf("GET compare-file status=%d resp=%+v", status, comparedFile)
	}

	var bundle api.ReviewAuditContextResponse
	if status := h.doJSON(http.MethodGet, fmt.Sprintf("/api/v1/reviews/%s/audit-context?revision=2&base_revision=1", created.ReviewID), "secret-token-123", nil, &bundle); status != http.StatusOK {
		t.Fatalf("GET audit-context status = %d, want 200", status)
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

	// API v1 KB endpoints: search, save global instructions, create + delete learning, delete review.
	var searchOut api.SearchResponse
	if status := h.doJSON(http.MethodPost, "/api/v1/search", "secret-token-123", api.SearchRequest{Query: "Krakozhia", Kind: "learning", Limit: 5}, &searchOut); status != http.StatusOK {
		t.Fatalf("POST /api/v1/search status = %d, want 200", status)
	}
	foundSeeded := false
	for _, hit := range searchOut.Hits {
		if hit.ID == "krak-rule" || strings.Contains(hit.Title, "Krakozhia") {
			foundSeeded = true
			break
		}
	}
	if !foundSeeded {
		t.Fatalf("expected seeded Krakozhia record in POST /api/v1/search hits, got %+v", searchOut.Hits)
	}
	var savedInst store.GlobalInstructions
	if status := h.doJSON(http.MethodPost, "/api/v1/instructions", "secret-token-123", api.SaveGlobalInstructionsRequest{ContentMD: "## Core rules\nUpdated from UI.", SourceAgent: "webui"}, &savedInst); status != http.StatusOK || savedInst.Revision != 2 {
		t.Fatalf("POST /api/v1/instructions status=%d inst=%+v", status, savedInst)
	}
	var savedLearning api.SaveLearningResponse
	if status := h.doJSON(http.MethodPost, "/api/v1/learnings", "secret-token-123", api.SaveLearningRequest{
		ID:          "ui-created-rule",
		Project:     "krakozhia",
		Category:    "style",
		Title:       "UI created rule",
		Content:     "Keep buttons crisp.",
		SourceAgent: "webui",
		CreateOnly:  true,
	}, &savedLearning); status != http.StatusOK || savedLearning.ID != "ui-created-rule" || savedLearning.SourceAgent != "webui" {
		t.Fatalf("POST /api/v1/learnings status=%d resp=%+v", status, savedLearning)
	}
	if status := h.doJSON(http.MethodPost, "/api/v1/learnings", "secret-token-123", api.SaveLearningRequest{
		ID:         "ui-created-rule",
		Project:    "krakozhia",
		Category:   "style",
		Title:      "Conflicting overwrite",
		Content:    "Should not replace original.",
		CreateOnly: true,
	}, nil); status != http.StatusConflict {
		t.Fatalf("POST duplicate create_only learning status = %d, want 409", status)
	}
	if got, err := h.store.GetLearning(ctx, "ui-created-rule"); err != nil || got.Title != "UI created rule" {
		t.Fatalf("expected original learning preserved after create_only collision, got=%+v err=%v", got, err)
	}
	if status := h.doJSON(http.MethodDelete, "/api/v1/learnings?id=ui-created-rule", "secret-token-123", nil, nil); status != http.StatusOK {
		t.Fatalf("DELETE /api/v1/learnings status = %d, want 200", status)
	}
	if status := h.doJSON(http.MethodDelete, "/api/v1/reviews/"+created.ReviewID, "secret-token-123", nil, nil); status != http.StatusOK {
		t.Fatalf("DELETE /api/v1/reviews/%s status = %d, want 200", created.ReviewID, status)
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

	ctx := t.Context()
	// Open a live global tutorial SSE stream and confirm it is connected.
	sseReq, err := http.NewRequestWithContext(ctx, http.MethodGet, h.ts.URL+"/api/v1/tutorials/events", http.NoBody)
	if err != nil {
		t.Fatalf("new SSE request: %v", err)
	}
	sseReq.Header.Set("Authorization", "Bearer secret-token-123")
	sseResp, err := http.DefaultClient.Do(sseReq)
	if err != nil {
		t.Fatalf("connect tutorial SSE: %v", err)
	}
	defer func() { _ = sseResp.Body.Close() }()
	reader := bufio.NewReader(sseResp.Body)
	if _, err := reader.ReadString('\n'); err != nil {
		t.Fatalf("read initial SSE handshake: %v", err)
	}

	sseClosed := make(chan error, 1)
	go func() {
		_, copyErr := io.Copy(io.Discard, reader)
		sseClosed <- copyErr
	}()

	// Create and promote Rev 1 via MCP so triggerRev1AutoAudit blocks inside wf.StartAudit.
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

	// Tutorial SSE stream must close immediately without waiting for releaseAudit.
	select {
	case err := <-sseClosed:
		if err != nil {
			t.Fatalf("tutorial SSE closed with error: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("tutorial SSE stream remained open while review background task blocked Close")
	}

	close(releaseAudit)
	select {
	case <-closeDone:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for Server.Close to finish after releasing review task")
	}
}
