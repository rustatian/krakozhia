package cli

import (
	json "encoding/json/v2"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/converter"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
	"go.temporal.io/sdk/worker"

	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestBuildReviewerCommandArgs(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		opts     reviewerRunOptions
		wantHas  []string
		wantLack []string
	}{
		{
			name: "codex_full_read_only",
			opts: reviewerRunOptions{
				Reviewer:   "codex",
				Binary:     "/usr/local/bin/codex",
				Prompt:     "review this",
				WorkDir:    "/tmp/work",
				SchemaPath: "/tmp/schema.json",
				OutFile:    "/tmp/out.json",
			},
			wantHas: []string{"exec", "--sandbox", "read-only", "--json", "--skip-git-repo-check", "-C", "/tmp/work", "--output-schema", "/tmp/schema.json", "-o", "/tmp/out.json", "review this"},
		},
		{
			name: "codex_resume_omits_sandbox_and_cd",
			opts: reviewerRunOptions{
				Reviewer:        "codex",
				Binary:          "codex.cmd",
				Prompt:          "verify delta",
				WorkDir:         "/tmp/work",
				SchemaPath:      "/tmp/schema.json",
				OutFile:         "/tmp/out.json",
				ResumeSessionID: "thread-99",
			},
			wantHas:  []string{"exec", "resume", "--json", "--skip-git-repo-check", "--output-schema", "/tmp/schema.json", "-o", "/tmp/out.json", "thread-99", "verify delta"},
			wantLack: []string{"--sandbox", "-C", "--add-dir"},
		},
		{
			name: "agy_full_with_repo_map",
			opts: reviewerRunOptions{
				Reviewer:   "agy",
				Binary:     "/home/user/.local/bin/agy",
				AgyMode:    "plan",
				Prompt:     "review this",
				RefDir:     "/tmp/ref",
				RepoMapDir: "/repo/krakozhia",
				SchemaPath: "/tmp/schema.json",
			},
			wantHas:  []string{"-p", "review this", "--output-format", "stream-json", "--sandbox", "--mode", "plan", "--add-dir", "/tmp/ref", "/repo/krakozhia", "--json-schema", "/tmp/schema.json"},
			wantLack: []string{"-r"},
		},
		{
			name: "agy_resume_includes_r_flag",
			opts: reviewerRunOptions{
				Reviewer:        "agy",
				Binary:          "agy",
				Prompt:          "recheck",
				RefDir:          "/tmp/ref",
				ResumeSessionID: "conv-123",
			},
			wantHas: []string{"-p", "recheck", "--output-format", "stream-json", "--sandbox", "--mode", "plan", "-r", "conv-123"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := buildReviewerCommandArgs(&tc.opts)
			for _, w := range tc.wantHas {
				if !slices.Contains(got, w) {
					t.Errorf("args %v missing expected token %q", got, w)
				}
			}
			for _, bad := range tc.wantLack {
				if slices.Contains(got, bad) {
					t.Errorf("args %v contains forbidden token %q", got, bad)
				}
			}
		})
	}
}

func TestParseReviewerJSONLStreamAndDecode(t *testing.T) {
	t.Parallel()

	stream := strings.Join([]string{
		`{"type":"thread.started","thread_id":"codex-th-42"}`,
		`{"type":"turn.started"}`,
		`{"type":"item.started","item":{"type":"mcp_tool_call","tool":"get_learnings"}}`,
		`{"type":"item.completed","item":{"type":"agent_message","text":"{\"summary_md\":\"Checked all files.\",\"findings\":[]}"}}`,
		`{"type":"turn.completed"}`,
	}, "\n")

	var stages []string
	parsed := parseReviewerJSONLStream(strings.NewReader(stream), func(_, stage string) {
		stages = append(stages, stage)
	})
	if parsed.SessionID != "codex-th-42" {
		t.Fatalf("SessionID = %q, want codex-th-42", parsed.SessionID)
	}
	if len(stages) < 3 {
		t.Fatalf("expected multiple progress stages, got %v", stages)
	}
	payload, err := decodeStructuredJSON[reviewerAuditPayload](parsed.FinalText)
	if err != nil {
		t.Fatalf("decodeStructuredJSON: %v", err)
	}
	if payload.SummaryMD != "Checked all files." || len(payload.Findings) != 0 {
		t.Fatalf("unexpected decoded payload: %+v", payload)
	}

	// Verify agy 1.5.32 stream-json format (event, conversation_id, step_update, nested result.structured_output).
	agyStream := strings.Join([]string{
		`{"event":"init","conversation_id":"agy-conv-99","message":{"role":"system"}}`,
		`{"event":"step_update","step_type":"TOOL_CALL","tool_name":"read_file"}`,
		`{"event":"result","result":{"conversation_id":"agy-conv-99","status":"SUCCESS","response":"{\"summary_md\":\"fallback\",\"findings\":[]}","structured_output":{"summary_md":"Verified all paths.","findings":[]}}}`,
	}, "\n")
	var agyStages []string
	agyParsed := parseReviewerJSONLStream(strings.NewReader(agyStream), func(_, stage string) {
		agyStages = append(agyStages, stage)
	})
	if agyParsed.SessionID != "agy-conv-99" {
		t.Fatalf("agy SessionID = %q, want agy-conv-99", agyParsed.SessionID)
	}
	if !slices.Contains(agyStages, "Calling tool: read_file") {
		t.Fatalf("expected tool stage in %v", agyStages)
	}
	agyPayload, err := decodeStructuredJSON[reviewerAuditPayload](agyParsed.FinalText)
	if err != nil {
		t.Fatalf("decodeStructuredJSON(agy): %v (raw=%q)", err, agyParsed.FinalText)
	}
	if agyPayload.SummaryMD != "Verified all paths." || len(agyPayload.Findings) != 0 {
		t.Fatalf("unexpected agy payload: %+v", agyPayload)
	}

	// Verify fenced JSON decoding fallback for follow-up replies.
	fenced := "```json\n{\"stance\":\"withdrawn\",\"body_md\":\"Not reachable.\",\"updated_severity\":\"\",\"updated_likelihood\":\"\",\"references\":[]}\n```"
	follow, err := decodeStructuredJSON[reviewerFollowupPayload](fenced)
	if err != nil {
		t.Fatalf("decodeStructuredJSON(fenced): %v", err)
	}
	if follow.Stance != "withdrawn" || follow.BodyMD != "Not reachable." {
		t.Fatalf("unexpected followup payload: %+v", follow)
	}
}

func TestIsAuthExpiredOutput(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name   string
		stderr string
		want   bool
	}{
		{name: "401_unauthorized", stderr: "HTTP 401 Unauthorized: token rejected", want: true},
		{name: "codex_login_prompt", stderr: "Please run codex login to continue", want: true},
		{name: "transient_timeout", stderr: "context deadline exceeded", want: false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := isAuthExpiredOutput(nil, tc.stderr, ""); got != tc.want {
				t.Fatalf("isAuthExpiredOutput(%q) = %v, want %v", tc.stderr, got, tc.want)
			}
		})
	}
}

func TestClassifyCLIAndAPIErrors(t *testing.T) {
	t.Parallel()

	t.Run("rate_limit_retry_after", func(t *testing.T) {
		t.Parallel()
		delay, ok := parseRateLimitRetryDelay(nil, "HTTP 429 Too Many Requests; Retry-After: 45", "")
		if !ok || delay != 45*time.Second {
			t.Fatalf("parseRateLimitRetryDelay = (%v, %v), want (45s, true)", delay, ok)
		}
		err := wrapCLIFailureError("rate limited", errors.New("429"), reviewerErrorHints{rateLimitDelay: delay})
		appErr, ok := errors.AsType[*temporal.ApplicationError](err)
		if !ok || appErr.Type() != reviewwf.ErrTypeRateLimited || appErr.NextRetryDelay() != 45*time.Second || appErr.NonRetryable() {
			t.Fatalf("unexpected rate limit ApplicationError: %#v", err)
		}
	})

	t.Run("deterministic_cli_error", func(t *testing.T) {
		t.Parallel()
		if !isDeterministicCLIError(nil, "error: unknown flag --bad-opt", "") {
			t.Fatal("expected unknown flag error to be classified deterministic")
		}
		if isDeterministicCLIError(nil, "connection reset by peer", "") {
			t.Fatal("expected transient network error to stay retryable")
		}
	})

	apiCases := []struct {
		name             string
		status           int
		wantNonRetryable bool
		wantType         string
	}{
		{name: "401_auth_expired", status: http.StatusUnauthorized, wantNonRetryable: true, wantType: reviewwf.ErrTypeAuthExpired},
		{name: "403_auth_expired", status: http.StatusForbidden, wantNonRetryable: true, wantType: reviewwf.ErrTypeAuthExpired},
		{name: "404_invalid_input", status: http.StatusNotFound, wantNonRetryable: true, wantType: reviewwf.ErrTypeInvalidInput},
		{name: "409_invalid_input", status: http.StatusConflict, wantNonRetryable: true, wantType: reviewwf.ErrTypeInvalidInput},
		{name: "503_retryable", status: http.StatusServiceUnavailable, wantNonRetryable: false},
	}
	for _, tc := range apiCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := classifyAPIError(t.Context(), &apiHTTPError{StatusCode: tc.status, Message: "err"})
			appErr, isApp := errors.AsType[*temporal.ApplicationError](got)
			if tc.wantNonRetryable {
				if !isApp || !appErr.NonRetryable() || appErr.Type() != tc.wantType {
					t.Fatalf("status %d -> %#v, want non-retryable %s", tc.status, got, tc.wantType)
				}
			} else if isApp && appErr.NonRetryable() {
				t.Fatalf("status %d should stay retryable, got %#v", tc.status, got)
			}
		})
	}
}

func TestReviewWorkerActivitiesWithTestActivityEnvironment(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX shell fixture")
	}
	t.Parallel()

	t.Run("run_reviewer_resumes_heartbeat_and_uploads_findings", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		argsLog := filepath.Join(tmpDir, "args.txt")
		fakeAgy := filepath.Join(tmpDir, "fake-agy")
		script := "#!/bin/sh\n" +
			"printf '%s\\n' \"$*\" > \"" + argsLog + "\"\n" +
			"printf '%s\\n' '{\"event\":\"init\",\"conversation_id\":\"agy-new-2\"}'\n" +
			"printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-new-2\",\"status\":\"SUCCESS\",\"structured_output\":{\"summary_md\":\"All clear.\",\"findings\":[]}}}'\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write fake agy: %v", err)
		}

		var completed atomic.Bool
		ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			switch {
			case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/api/v1/reviews/rev_1"):
				_ = json.MarshalWrite(w, server.ReviewDetailResponse{
					Review:   store.Review{ID: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: store.ReviewStatusOpen},
					Revision: store.ReviewRevision{ReviewID: "rev_1", Revision: 1},
					Files:    []store.ReviewFile{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"}},
				})
			case r.Method == http.MethodPost && strings.HasSuffix(r.URL.Path, "/complete"):
				completed.Store(true)
				_ = json.MarshalWrite(w, server.ReviewAuditDetailResponse{})
			default:
				_ = json.MarshalWrite(w, server.ReviewAuditDetailResponse{})
			}
		}))
		t.Cleanup(ts.Close)

		apiClient := NewClient(ts.URL, "tok")
		acts := &reviewWorkerActivities{
			client: apiClient,
			cfg: &reviewWorkerConfig{
				AgyMode:  defaultAgyReviewMode,
				WorkRoot: filepath.Join(tmpDir, "work"),
			},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}

		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})
		env.SetHeartbeatDetails(reviewwf.ReviewerHeartbeat{SessionID: "agy-hb-1", Stage: "Running agy"})

		var heartbeats []reviewwf.ReviewerHeartbeat
		var hbMu sync.Mutex
		env.SetOnActivityHeartbeatListener(func(_ *activity.Info, details converter.EncodedValues) {
			var hb reviewwf.ReviewerHeartbeat
			if err := details.Get(&hb); err == nil {
				hbMu.Lock()
				heartbeats = append(heartbeats, hb)
				hbMu.Unlock()
			}
		})

		val, err := env.ExecuteActivity(reviewwf.ActivityRunReviewer, reviewwf.ReviewerTaskInput{
			AuditID:        "aud_1",
			ReviewID:       "rev_1",
			Revision:       1,
			Mode:           reviewwf.AuditModeFull,
			Reviewer:       reviewwf.ReviewerAgy,
			PriorSessionID: "agy-old-0",
		})
		if err != nil {
			t.Fatalf("ExecuteActivity(RunReviewer): %v", err)
		}
		var res reviewwf.ReviewerTaskResult
		if err := val.Get(&res); err != nil {
			t.Fatalf("decode ReviewerTaskResult: %v", err)
		}
		if res.SessionID != "agy-new-2" || !completed.Load() {
			t.Fatalf("unexpected RunReviewer result=%+v completed=%v", res, completed.Load())
		}
		rawArgs, err := os.ReadFile(argsLog)
		if err != nil {
			t.Fatalf("read args log: %v", err)
		}
		if !strings.Contains(string(rawArgs), "-r agy-hb-1") {
			t.Fatalf("expected heartbeat session resumed (-r agy-hb-1), got args: %q", string(rawArgs))
		}
		hbMu.Lock()
		hbCount := len(heartbeats)
		hbMu.Unlock()
		if hbCount == 0 {
			t.Fatal("expected activity heartbeats recorded during RunReviewer")
		}
	})

	t.Run("run_reviewer_followup_idempotent_and_heartbeat_resume", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		var cliRuns atomic.Int32
		argsLog := filepath.Join(tmpDir, "followup-args.txt")
		fakeAgy := filepath.Join(tmpDir, "fake-agy-followup")
		script := "#!/bin/sh\n" +
			"printf '%s\\n' \"$*\" >> \"" + argsLog + "\"\n" +
			"printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-f2\",\"status\":\"SUCCESS\",\"structured_output\":{\"stance\":\"withdrawn\",\"body_md\":\"Checked caller guard.\",\"updated_severity\":\"\",\"updated_likelihood\":\"\",\"references\":[]}}}'\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write fake followup agy: %v", err)
		}

		var (
			mu        sync.Mutex
			replied   bool
			gotReq    server.ReplyReviewFindingRequest
			auditMsgs = []store.ReviewFindingMessage{
				{ID: 77, FindingID: 12, Author: store.FindingMessageAuthorMainAgent, Stance: store.FindingStanceChallenge, BodyMD: "Check caller guard at line 5."},
			}
		)

		ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			switch {
			case r.Method == http.MethodGet && strings.Contains(r.URL.Path, "/audits/aud_f"):
				mu.Lock()
				msgs := slices.Clone(auditMsgs)
				mu.Unlock()
				_ = json.MarshalWrite(w, server.ReviewAuditDetailResponse{
					ReviewAuditDetail: store.ReviewAuditDetail{
						Audit: store.ReviewAudit{ID: "aud_f", ReviewID: "rev_1", Revision: 1},
						Findings: []store.ReviewFinding{
							{ID: 12, AuditID: "aud_f", ReviewID: "rev_1", Reviewer: store.ReviewerAgy, Title: "Overflow", Severity: "high", Likelihood: "high", BodyMD: "Wraps.", Messages: msgs},
						},
					},
				})
			case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/api/v1/reviews/rev_1"):
				_ = json.MarshalWrite(w, server.ReviewDetailResponse{
					Review:   store.Review{ID: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: store.ReviewStatusOpen},
					Revision: store.ReviewRevision{ReviewID: "rev_1", Revision: 1},
					Files:    []store.ReviewFile{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"}},
				})
			case r.Method == http.MethodPost && strings.HasSuffix(r.URL.Path, "/reply"):
				var req server.ReplyReviewFindingRequest
				_ = json.UnmarshalRead(r.Body, &req)
				mu.Lock()
				replied = true
				gotReq = req
				auditMsgs = append(auditMsgs, store.ReviewFindingMessage{
					ID:               78,
					FindingID:        12,
					ReplyToMessageID: req.ReplyToMessageID,
					Author:           store.FindingMessageAuthorReviewer,
					Reviewer:         req.Reviewer,
					Stance:           req.Stance,
					BodyMD:           req.BodyMD,
				})
				mu.Unlock()
				cliRuns.Add(1)
				_ = json.MarshalWrite(w, server.ReviewAuditDetailResponse{})
			default:
				_ = json.MarshalWrite(w, server.ReviewAuditDetailResponse{})
			}
		}))
		t.Cleanup(ts.Close)

		apiClient := NewClient(ts.URL, "tok")
		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &reviewWorkerConfig{AgyMode: defaultAgyReviewMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}

		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewerFollowup, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewerFollowup})
		env.SetHeartbeatDetails(reviewwf.ReviewerHeartbeat{SessionID: "agy-hb-followup"})

		in := reviewwf.FollowupTaskInput{
			AuditID:   "aud_f",
			ReviewID:  "rev_1",
			Revision:  1,
			FindingID: 12,
			Reviewer:  reviewwf.ReviewerAgy,
			Author:    reviewwf.FollowupAuthorMainAgent,
			MessageID: 77,
			SessionID: "agy-old",
		}
		val, err := env.ExecuteActivity(reviewwf.ActivityRunReviewerFollowup, in)
		if err != nil {
			t.Fatalf("first ExecuteActivity(RunReviewerFollowup): %v", err)
		}
		var res reviewwf.FollowupTaskResult
		if err := val.Get(&res); err != nil {
			t.Fatalf("decode FollowupTaskResult: %v", err)
		}
		mu.Lock()
		firstReplied := replied
		firstReq := gotReq
		mu.Unlock()
		if !firstReplied || firstReq.ReplyToMessageID != 77 || res.SessionID != "agy-f2" {
			t.Fatalf("unexpected followup reply: replied=%v req=%+v res=%+v", firstReplied, firstReq, res)
		}
		rawArgs, err := os.ReadFile(argsLog)
		if err != nil {
			t.Fatalf("read followup args log: %v", err)
		}
		if !strings.Contains(string(rawArgs), "-r agy-hb-followup") {
			t.Fatalf("expected heartbeat session resumed (-r agy-hb-followup), got args: %q", string(rawArgs))
		}

		// Second execution (Temporal retry after DB commit) must skip CLI invocation via ReplyToMessageID check.
		_, err = env.ExecuteActivity(reviewwf.ActivityRunReviewerFollowup, in)
		if err != nil {
			t.Fatalf("second ExecuteActivity(RunReviewerFollowup): %v", err)
		}
		if cliRuns.Load() != 1 {
			t.Fatalf("expected idempotent retry to skip CLI/reply, got %d replies", cliRuns.Load())
		}
	})

	t.Run("worker_stop_channel_aborts_cli_with_err_worker_shutdown", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		fakeAgy := filepath.Join(tmpDir, "fake-agy-slow")
		script := "#!/bin/sh\nsleep 30\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write slow fake agy: %v", err)
		}

		var failCalls atomic.Int32
		ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			switch {
			case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/api/v1/reviews/rev_1"):
				_ = json.MarshalWrite(w, server.ReviewDetailResponse{
					Review:   store.Review{ID: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: store.ReviewStatusOpen},
					Revision: store.ReviewRevision{ReviewID: "rev_1", Revision: 1},
					Files:    []store.ReviewFile{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"}},
				})
			case r.Method == http.MethodPost && strings.HasSuffix(r.URL.Path, "/fail"):
				failCalls.Add(1)
				_ = json.MarshalWrite(w, server.ReviewAuditDetailResponse{})
			default:
				_ = json.MarshalWrite(w, server.ReviewAuditDetailResponse{})
			}
		}))
		t.Cleanup(ts.Close)

		acts := &reviewWorkerActivities{
			client:       NewClient(ts.URL, "tok"),
			cfg:          &reviewWorkerConfig{AgyMode: defaultAgyReviewMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}

		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})
		stopCh := make(chan struct{})
		env.SetWorkerStopChannel(stopCh)
		time.AfterFunc(150*time.Millisecond, func() { close(stopCh) })

		_, err := env.ExecuteActivity(reviewwf.ActivityRunReviewer, reviewwf.ReviewerTaskInput{
			AuditID:  "aud_stop",
			ReviewID: "rev_1",
			Revision: 1,
			Mode:     reviewwf.AuditModeFull,
			Reviewer: reviewwf.ReviewerAgy,
		})
		appErr, ok := errors.AsType[*temporal.ApplicationError](err)
		if !ok || appErr.NonRetryable() || !strings.Contains(appErr.Message(), worker.ErrWorkerShutdown.Error()) {
			t.Fatalf("expected retryable worker.ErrWorkerShutdown ApplicationError on worker stop, got %v", err)
		}
		if failCalls.Load() != 0 {
			t.Fatalf("expected worker shutdown NOT to mark run failed, got %d fail calls", failCalls.Load())
		}
	})
}
