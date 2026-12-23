package reviewworker

import (
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"log/slog"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
	"unicode/utf8"

	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/converter"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
	"go.temporal.io/sdk/worker"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/apiclient"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/workerskills"
	"github.com/rustatian/krakozhia/skills"
)

type fakeReviewWorkerServer struct {
	pb.UnimplementedReviewServiceServer
	getAuditContext   func(context.Context, *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error)
	getAudit          func(context.Context, *pb.GetReviewAuditRequest) (*pb.GetReviewAuditResponse, error)
	updateRunStatus   func(context.Context, *pb.UpdateReviewAuditRunStatusRequest) (*pb.UpdateReviewAuditRunStatusResponse, error)
	completeRun       func(context.Context, *pb.CompleteReviewAuditRunRequest) (*pb.CompleteReviewAuditRunResponse, error)
	failRun           func(context.Context, *pb.FailReviewAuditRunRequest) (*pb.FailReviewAuditRunResponse, error)
	finalizeAudit     func(context.Context, *pb.FinalizeReviewAuditRequest) (*pb.FinalizeReviewAuditResponse, error)
	replyFinding      func(context.Context, *pb.ReplyReviewFindingRequest) (*pb.ReplyReviewFindingResponse, error)
	recordAuditPrompt func(context.Context, *pb.RecordReviewAuditPromptRequest) (*pb.RecordReviewAuditPromptResponse, error)
	getSkill          func(context.Context, *pb.GetReviewSkillRequest) (*pb.GetReviewSkillResponse, error)
	strictUnexpected  bool
}

func (s *fakeReviewWorkerServer) RecordReviewAuditPrompt(ctx context.Context, req *pb.RecordReviewAuditPromptRequest) (*pb.RecordReviewAuditPromptResponse, error) {
	if s.recordAuditPrompt != nil {
		return s.recordAuditPrompt(ctx, req)
	}
	if s.strictUnexpected {
		return nil, status.Error(codes.NotFound, "not found")
	}
	return &pb.RecordReviewAuditPromptResponse{Id: 1, Attempt: 1}, nil
}

func (s *fakeReviewWorkerServer) GetReviewSkill(ctx context.Context, req *pb.GetReviewSkillRequest) (*pb.GetReviewSkillResponse, error) {
	if s.getSkill != nil {
		return s.getSkill(ctx, req)
	}
	return nil, status.Error(codes.NotFound, "not found")
}

func (s *fakeReviewWorkerServer) GetReviewAuditContext(ctx context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
	if s.getAuditContext != nil {
		return s.getAuditContext(ctx, req)
	}
	return nil, status.Error(codes.NotFound, "not found")
}

func (s *fakeReviewWorkerServer) GetReviewAudit(ctx context.Context, req *pb.GetReviewAuditRequest) (*pb.GetReviewAuditResponse, error) {
	if s.getAudit != nil {
		return s.getAudit(ctx, req)
	}
	return nil, status.Error(codes.NotFound, "not found")
}

func (s *fakeReviewWorkerServer) UpdateReviewAuditRunStatus(ctx context.Context, req *pb.UpdateReviewAuditRunStatusRequest) (*pb.UpdateReviewAuditRunStatusResponse, error) {
	if s.updateRunStatus != nil {
		return s.updateRunStatus(ctx, req)
	}
	if s.strictUnexpected {
		return nil, status.Error(codes.NotFound, "not found")
	}
	return &pb.UpdateReviewAuditRunStatusResponse{}, nil
}

func (s *fakeReviewWorkerServer) CompleteReviewAuditRun(ctx context.Context, req *pb.CompleteReviewAuditRunRequest) (*pb.CompleteReviewAuditRunResponse, error) {
	if s.completeRun != nil {
		return s.completeRun(ctx, req)
	}
	if s.strictUnexpected {
		return nil, status.Error(codes.NotFound, "not found")
	}
	return &pb.CompleteReviewAuditRunResponse{}, nil
}

func (s *fakeReviewWorkerServer) FailReviewAuditRun(ctx context.Context, req *pb.FailReviewAuditRunRequest) (*pb.FailReviewAuditRunResponse, error) {
	if s.failRun != nil {
		return s.failRun(ctx, req)
	}
	if s.strictUnexpected {
		return nil, status.Error(codes.NotFound, "not found")
	}
	return &pb.FailReviewAuditRunResponse{}, nil
}

func (s *fakeReviewWorkerServer) FinalizeReviewAudit(ctx context.Context, req *pb.FinalizeReviewAuditRequest) (*pb.FinalizeReviewAuditResponse, error) {
	if s.finalizeAudit != nil {
		return s.finalizeAudit(ctx, req)
	}
	if s.strictUnexpected {
		return nil, status.Error(codes.NotFound, "not found")
	}
	return &pb.FinalizeReviewAuditResponse{}, nil
}

func (s *fakeReviewWorkerServer) ReplyReviewFinding(ctx context.Context, req *pb.ReplyReviewFindingRequest) (*pb.ReplyReviewFindingResponse, error) {
	if s.replyFinding != nil {
		return s.replyFinding(ctx, req)
	}
	if s.strictUnexpected {
		return nil, status.Error(codes.NotFound, "not found")
	}
	return &pb.ReplyReviewFindingResponse{}, nil
}

func startFakeReviewWorkerClient(t *testing.T, srv *fakeReviewWorkerServer) *apiclient.Client {
	t.Helper()
	var lc net.ListenConfig
	lis, err := lc.Listen(t.Context(), "tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen tcp: %v", err)
	}
	grpcSrv := grpc.NewServer()
	pb.RegisterReviewServiceServer(grpcSrv, srv)
	go func() {
		_ = grpcSrv.Serve(lis)
	}()
	client, err := apiclient.New("grpc://" + lis.Addr().String())
	if err != nil {
		grpcSrv.Stop()
		_ = lis.Close()
		t.Fatalf("apiclient.New: %v", err)
	}
	t.Cleanup(func() {
		_ = client.Close()
		grpcSrv.Stop()
		_ = lis.Close()
	})
	return client
}

func TestBuildReviewerCommandArgs(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		opts     reviewerRunOptions
		wantHas  []string
		wantLack []string
	}{
		{
			name: "codex_full_unsandboxed",
			opts: reviewerRunOptions{
				Reviewer:   "codex",
				Binary:     "/usr/local/bin/codex",
				Prompt:     "review this",
				WorkDir:    "/tmp/work",
				SchemaPath: "/tmp/schema.json",
				OutFile:    "/tmp/out.json",
			},
			wantHas:  []string{"exec", "--ignore-user-config", "--ignore-rules", "--dangerously-bypass-approvals-and-sandbox", "--json", "--skip-git-repo-check", "-C", "/tmp/work", "--output-schema", "/tmp/schema.json", "-o", "/tmp/out.json", "review this"},
			wantLack: []string{"--sandbox"},
		},
		{
			name: "codex_resume_unsandboxed_omits_cd",
			opts: reviewerRunOptions{
				Reviewer:        "codex",
				Binary:          "codex.cmd",
				Prompt:          "verify delta",
				WorkDir:         "/tmp/work",
				SchemaPath:      "/tmp/schema.json",
				OutFile:         "/tmp/out.json",
				ResumeSessionID: "thread-99",
			},
			wantHas:  []string{"exec", "resume", "--ignore-user-config", "--ignore-rules", "--dangerously-bypass-approvals-and-sandbox", "--json", "--skip-git-repo-check", "--output-schema", "/tmp/schema.json", "-o", "/tmp/out.json", "thread-99", "verify delta"},
			wantLack: []string{"--sandbox", "-C", "--add-dir"},
		},
		{
			name: "agy_full_with_repo_map_and_skill_dirs",
			opts: reviewerRunOptions{
				Reviewer:   "agy",
				Binary:     "/home/user/.local/bin/agy",
				AgyMode:    "plan",
				Prompt:     "review this",
				RefDir:     "/tmp/ref",
				RepoMapDir: "/repo/krakozhia",
				SkillDirs:  []string{"/home/user/.agents/skills", "/home/user/.gemini/config/skills"},
				SchemaPath: "/tmp/schema.json",
			},
			wantHas:  []string{"--no-server", "-p", "review this", "--output-format", "stream-json", "--mode", "plan", "--dangerously-skip-permissions", "--add-dir", "/tmp/ref", "/repo/krakozhia", "/home/user/.agents/skills", "/home/user/.gemini/config/skills", "--json-schema", "/tmp/schema.json"},
			wantLack: []string{"-r", "--sandbox", "--settings"},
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
			wantHas:  []string{"--no-server", "-p", "recheck", "--output-format", "stream-json", "--mode", "plan", "--dangerously-skip-permissions", "-r", "conv-123"},
			wantLack: []string{"--sandbox", "--settings"},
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
		code             codes.Code
		wantNonRetryable bool
		wantType         string
	}{
		{name: "unauthenticated_auth_expired", code: codes.Unauthenticated, wantNonRetryable: true, wantType: reviewwf.ErrTypeAuthExpired},
		{name: "permission_denied_auth_expired", code: codes.PermissionDenied, wantNonRetryable: true, wantType: reviewwf.ErrTypeAuthExpired},
		{name: "invalid_argument_invalid_input", code: codes.InvalidArgument, wantNonRetryable: true, wantType: reviewwf.ErrTypeInvalidInput},
		{name: "not_found_invalid_input", code: codes.NotFound, wantNonRetryable: true, wantType: reviewwf.ErrTypeInvalidInput},
		{name: "already_exists_invalid_input", code: codes.AlreadyExists, wantNonRetryable: true, wantType: reviewwf.ErrTypeInvalidInput},
		{name: "failed_precondition_invalid_input", code: codes.FailedPrecondition, wantNonRetryable: true, wantType: reviewwf.ErrTypeInvalidInput},
		{name: "unimplemented_invalid_input", code: codes.Unimplemented, wantNonRetryable: true, wantType: reviewwf.ErrTypeInvalidInput},
		{name: "unavailable_retryable", code: codes.Unavailable, wantNonRetryable: false},
	}
	for _, tc := range apiCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := classifyAPIError(t.Context(), &apiclient.APIError{Code: tc.code, Message: "err"})
			appErr, isApp := errors.AsType[*temporal.ApplicationError](got)
			if tc.wantNonRetryable {
				if !isApp || !appErr.NonRetryable() || appErr.Type() != tc.wantType {
					t.Fatalf("code %v -> %#v, want non-retryable %s", tc.code, got, tc.wantType)
				}
			} else if isApp && appErr.NonRetryable() {
				t.Fatalf("code %v should stay retryable, got %#v", tc.code, got)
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
			"printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-new-2\",\"status\":\"SUCCESS\",\"structured_output\":{\"summary_md\":\"Found one bug.\",\"findings\":[{\"severity\":\"high\",\"likelihood\":\"medium\",\"category\":\"bug\",\"file_path\":\"main.go\",\"side\":\"after\",\"start_line\":1,\"end_line\":2,\"title\":\"Missing check\",\"body_md\":\"Explain impact.\",\"trigger_md\":\"Call func.\",\"suggested_fix_md\":\"Add guard.\",\"references\":[{\"file_path\":\"main.go\",\"start_line\":1,\"end_line\":2,\"symbol\":\"main\",\"snippet\":\"package main\"}]}]}}}'\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write fake agy: %v", err)
		}

		var (
			completed   atomic.Bool
			completeMu  sync.Mutex
			gotComplete *pb.CompleteReviewAuditRunRequest
		)
		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAuditContext: func(_ context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				if req.GetReviewId() != "rev_1" {
					return nil, status.Error(codes.NotFound, "not found")
				}
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", DesignDocMd: "# KV Plugin Design\n\nLinked design contract.", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_1", Revision: 2},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", AfterContent: "package main\n"}},
					},
					PriorAudit: &pb.ReviewAuditDetail{
						Audit: &pb.ReviewAudit{Id: "aud_0", ReviewId: "rev_1", Revision: 1, Status: pb.AuditStatus_AUDIT_STATUS_COMPLETED, TriageSummaryMd: "Dismissed policy noise."},
						Findings: []*pb.ReviewFinding{
							{Id: 1, Reviewer: store.ReviewerCodex, Severity: pb.FindingSeverity_FINDING_SEVERITY_MEDIUM, Likelihood: pb.FindingLikelihood_FINDING_LIKELIHOOD_LOW, Category: pb.FindingCategory_FINDING_CATEGORY_BUG, Title: "Old versioning finding", TriageStatus: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_DISMISSED, MainAgentNote: "No workflow versioning needed."},
						},
					},
				}, nil
			},
			completeRun: func(_ context.Context, req *pb.CompleteReviewAuditRunRequest) (*pb.CompleteReviewAuditRunResponse, error) {
				completeMu.Lock()
				gotComplete = req
				completeMu.Unlock()
				completed.Store(true)
				return &pb.CompleteReviewAuditRunResponse{}, nil
			},
		})
		acts := &reviewWorkerActivities{
			client: apiClient,
			cfg: &Config{
				AgyMode:  DefaultAgyMode,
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
			Revision:       2,
			Mode:           reviewwf.AuditModeDelta,
			BaseRevision:   1,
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
		completeMu.Lock()
		compReq := gotComplete
		completeMu.Unlock()
		if compReq == nil || compReq.GetReviewId() != "rev_1" || compReq.GetAuditId() != "aud_1" || compReq.GetReviewer() != store.ReviewerAgy || compReq.GetSessionId() != "agy-new-2" {
			t.Fatalf("unexpected CompleteReviewAuditRunRequest: %+v", compReq)
		}
		if len(compReq.GetFindings()) != 1 {
			t.Fatalf("expected 1 uploaded finding, got %d", len(compReq.GetFindings()))
		}
		f := compReq.GetFindings()[0]
		if f.GetSeverity() != pb.FindingSeverity_FINDING_SEVERITY_HIGH ||
			f.GetLikelihood() != pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM ||
			f.GetCategory() != pb.FindingCategory_FINDING_CATEGORY_BUG ||
			f.GetSide() != pb.CommentSide_COMMENT_SIDE_AFTER ||
			f.GetFilePath() != "main.go" || f.GetStartLine() != 1 || f.GetEndLine() != 2 ||
			f.GetTitle() != "Missing check" || len(f.GetReferences()) != 1 ||
			f.GetReferences()[0].GetFilePath() != "main.go" || f.GetReferences()[0].GetSymbol() != "main" {
			t.Fatalf("unexpected converted finding: %+v", f)
		}
		rawArgs, err := os.ReadFile(argsLog)
		if err != nil {
			t.Fatalf("read args log: %v", err)
		}
		if !strings.Contains(string(rawArgs), "-r agy-hb-1") {
			t.Fatalf("expected heartbeat session resumed (-r agy-hb-1), got args: %q", string(rawArgs))
		}
		for _, want := range []string{"DESIGN_DOC.md", "KRAKOZHIA_SKILL.md", "HOST_SKILLS.md", "PRIOR_TRIAGE.md", "simplification", "dead_test"} {
			if !strings.Contains(string(rawArgs), want) {
				t.Fatalf("expected %q in prompt args, got: %q", want, string(rawArgs))
			}
		}
		for fileName, wantSubstr := range map[string]string{
			"DESIGN_DOC.md":   "Linked design contract.",
			"PRIOR_TRIAGE.md": "No workflow versioning needed.",
		} {
			raw, err := os.ReadFile(filepath.Join(tmpDir, "work", "rev_1", "rev-2", "review", fileName))
			if err != nil {
				t.Fatalf("read materialized %s: %v", fileName, err)
			}
			if !strings.Contains(string(raw), wantSubstr) {
				t.Fatalf("expected %q in %s, got: %q", wantSubstr, fileName, string(raw))
			}
		}
		if _, err := os.Stat(filepath.Join(tmpDir, "work", "rev_1", "agent-agy", ".agents", "skills", "krakozhia", "SKILL.md")); err != nil {
			t.Fatalf("expected materialized bundled krakozhia SKILL.md for reviewer: %v", err)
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
			"printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-f2\",\"status\":\"SUCCESS\",\"structured_output\":{\"stance\":\"withdrawn\",\"body_md\":\"Checked caller guard.\",\"updated_severity\":\"unchanged\",\"updated_likelihood\":\"unchanged\",\"references\":[]}}}'\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write fake followup agy: %v", err)
		}

		var (
			mu           sync.Mutex
			replied      bool
			gotReq       *pb.ReplyReviewFindingRequest
			promptCalls  int
			gotPromptReq *pb.RecordReviewAuditPromptRequest
			gotBaseRev   int32
			auditMsgs    = []*pb.ReviewFindingMessage{
				{Id: 77, FindingId: 12, Author: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_MAIN_AGENT, Stance: pb.FindingStance_FINDING_STANCE_CHALLENGE, BodyMd: "Check caller guard at line 5."},
			}
		)

		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAudit: func(_ context.Context, req *pb.GetReviewAuditRequest) (*pb.GetReviewAuditResponse, error) {
				if req.GetAuditId() != "aud_f" {
					return nil, status.Error(codes.NotFound, "not found")
				}
				mu.Lock()
				msgs := slices.Clone(auditMsgs)
				mu.Unlock()
				return &pb.GetReviewAuditResponse{
					Audit: &pb.ReviewAuditDetail{
						Audit: &pb.ReviewAudit{Id: "aud_f", ReviewId: "rev_1", Revision: 2, Mode: pb.AuditMode_AUDIT_MODE_DELTA, BaseRevision: 1},
						Findings: []*pb.ReviewFinding{
							{
								Id:         12,
								AuditId:    "aud_f",
								ReviewId:   "rev_1",
								Reviewer:   store.ReviewerAgy,
								Title:      "Overflow",
								Severity:   pb.FindingSeverity_FINDING_SEVERITY_HIGH,
								Likelihood: pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH,
								BodyMd:     "Wraps.",
								Messages:   msgs,
							},
						},
					},
				}, nil
			},
			getAuditContext: func(_ context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				if req.GetReviewId() != "rev_1" {
					return nil, status.Error(codes.NotFound, "not found")
				}
				mu.Lock()
				gotBaseRev = req.GetBaseRevision()
				mu.Unlock()
				resp := &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_1", Revision: 2},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
					},
				}
				if req.GetBaseRevision() == 1 {
					resp.PriorAudit = &pb.ReviewAuditDetail{
						Audit: &pb.ReviewAudit{Id: "aud_0", ReviewId: "rev_1", Revision: 1, Status: pb.AuditStatus_AUDIT_STATUS_COMPLETED, TriageSummaryMd: "Prior delta summary."},
					}
				}
				return resp, nil
			},
			recordAuditPrompt: func(_ context.Context, req *pb.RecordReviewAuditPromptRequest) (*pb.RecordReviewAuditPromptResponse, error) {
				mu.Lock()
				promptCalls++
				gotPromptReq = req
				mu.Unlock()
				return &pb.RecordReviewAuditPromptResponse{Id: 99, Attempt: 1}, nil
			},
			replyFinding: func(_ context.Context, req *pb.ReplyReviewFindingRequest) (*pb.ReplyReviewFindingResponse, error) {
				mu.Lock()
				replied = true
				gotReq = req
				auditMsgs = append(auditMsgs, &pb.ReviewFindingMessage{
					Id:               78,
					FindingId:        12,
					ReplyToMessageId: req.GetReplyToMessageId(),
					Author:           pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_REVIEWER,
					Reviewer:         req.GetReviewer(),
					Stance:           req.GetStance(),
					BodyMd:           req.GetBodyMd(),
				})
				mu.Unlock()
				cliRuns.Add(1)
				return &pb.ReplyReviewFindingResponse{}, nil
			},
		})
		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}

		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewerFollowup, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewerFollowup})
		env.SetHeartbeatDetails(reviewwf.ReviewerHeartbeat{SessionID: "agy-hb-followup"})

		in := reviewwf.FollowupTaskInput{
			AuditID:   "aud_f",
			ReviewID:  "rev_1",
			Revision:  2,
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
		baseRevSeen := gotBaseRev
		mu.Unlock()
		if !firstReplied || firstReq.GetFindingId() != 12 || firstReq.GetReplyToMessageId() != 77 || res.SessionID != "agy-f2" {
			t.Fatalf("unexpected followup reply: replied=%v req=%+v res=%+v", firstReplied, firstReq, res)
		}
		if firstReq.GetUpdatedSeverity() != pb.FindingSeverity_FINDING_SEVERITY_UNSPECIFIED || firstReq.GetUpdatedLikelihood() != pb.FindingLikelihood_FINDING_LIKELIHOOD_UNSPECIFIED {
			t.Fatalf("expected unchanged overrides normalized to empty, got severity=%v likelihood=%v", firstReq.GetUpdatedSeverity(), firstReq.GetUpdatedLikelihood())
		}
		if baseRevSeen != 1 {
			t.Fatalf("expected delta follow-up to request base_revision=1, got %d", baseRevSeen)
		}
		priorRaw, err := os.ReadFile(filepath.Join(tmpDir, "work", "rev_1", "rev-2", "review", "PRIOR_TRIAGE.md"))
		if err != nil || !strings.Contains(string(priorRaw), "Prior delta summary.") {
			t.Fatalf("expected delta follow-up to preserve PRIOR_TRIAGE.md, err=%v content=%q", err, string(priorRaw))
		}
		rawArgs, err := os.ReadFile(argsLog)
		if err != nil {
			t.Fatalf("read followup args log: %v", err)
		}
		if !strings.Contains(string(rawArgs), "-r agy-hb-followup") || !strings.Contains(string(rawArgs), "PRIOR_TRIAGE.md") {
			t.Fatalf("expected heartbeat session resumed and PRIOR_TRIAGE.md referenced, got args: %q", string(rawArgs))
		}

		// Second execution (Temporal retry after DB commit) must skip CLI invocation via ReplyToMessageID check.
		_, err = env.ExecuteActivity(reviewwf.ActivityRunReviewerFollowup, in)
		if err != nil {
			t.Fatalf("second ExecuteActivity(RunReviewerFollowup): %v", err)
		}
		if cliRuns.Load() != 1 {
			t.Fatalf("expected idempotent retry to skip CLI/reply, got %d replies", cliRuns.Load())
		}
		mu.Lock()
		gotPC := promptCalls
		pReq := gotPromptReq
		mu.Unlock()
		if gotPC != 1 || pReq.GetPhase() != pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_FOLLOWUP ||
			pReq.GetNodeKey() != store.ReviewerAgy || pReq.GetFindingId() != 12 || pReq.GetMessageId() != 77 ||
			strings.TrimSpace(pReq.GetPromptMd()) == "" || len(pReq.GetInjectedContext()) == 0 {
			t.Fatalf("unexpected RecordReviewAuditPrompt call count=%d req=%+v", gotPC, pReq)
		}
	})

	t.Run("run_reviewer_rejects_empty_audit_payload", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		fakeAgy := filepath.Join(tmpDir, "fake-agy-empty-audit")
		script := "#!/bin/sh\n" +
			"printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-empty-audit\",\"status\":\"SUCCESS\",\"structured_output\":{}}}'\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write fake empty-audit agy: %v", err)
		}

		var completeCalls atomic.Int32
		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAuditContext: func(_ context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				if req.GetReviewId() != "rev_1" {
					return nil, status.Error(codes.NotFound, "not found")
				}
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_1", Revision: 1},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
					},
				}, nil
			},
			completeRun: func(_ context.Context, _ *pb.CompleteReviewAuditRunRequest) (*pb.CompleteReviewAuditRunResponse, error) {
				completeCalls.Add(1)
				return &pb.CompleteReviewAuditRunResponse{}, nil
			},
		})

		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}
		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})

		_, err := env.ExecuteActivity(reviewwf.ActivityRunReviewer, reviewwf.ReviewerTaskInput{
			AuditID:  "aud_empty_payload",
			ReviewID: "rev_1",
			Revision: 1,
			Mode:     reviewwf.AuditModeFull,
			Reviewer: reviewwf.ReviewerAgy,
		})
		if err == nil || !strings.Contains(err.Error(), "incomplete audit payload") {
			t.Fatalf("error = %v, want substring %q", err, "incomplete audit payload")
		}
		if completeCalls.Load() != 0 {
			t.Fatalf("expected /complete not called on empty payload, got %d calls", completeCalls.Load())
		}
	})

	t.Run("run_reviewer_followup_error_and_redaction_cases", func(t *testing.T) {
		t.Parallel()

		secretTok := "ghp_" + strings.Repeat("b", 36)
		cases := []struct {
			name             string
			stdoutLines      string
			stderrLine       string
			exitCode         int
			wantErrSub       string
			forbidErrSub     string
			wantNonRetryable bool
			wantAppErrType   string
			wantRetryDelay   time.Duration
		}{
			{
				name:        "unsupported_failed_stance",
				stdoutLines: `{"event":"result","result":{"conversation_id":"agy-f3","status":"SUCCESS","structured_output":{"stance":"failed","body_md":"Bogus stance.","updated_severity":"unchanged","updated_likelihood":"unchanged","references":[]}}}`,
				wantErrSub:  "unsupported follow-up stance",
			},
			{
				name:        "missing_stance_with_valid_body",
				stdoutLines: `{"event":"result","result":{"conversation_id":"agy-f3b","status":"SUCCESS","structured_output":{"stance":"","body_md":"Still holds.","updated_severity":"unchanged","updated_likelihood":"unchanged","references":[]}}}`,
				wantErrSub:  "unsupported follow-up stance",
			},
			{
				name:        "agy_single_line_result_error_with_exit_zero",
				stdoutLines: `{"event":"result","result":{"conversation_id":"agy-f4","status":"ERROR","error":"GenerateContentRequest enum[0]: cannot be empty"}}`,
				wantErrSub:  "cannot be empty",
			},
			{
				name: "codex_turn_failed_with_exit_zero",
				stdoutLines: `{"type":"thread.started","thread_id":"codex-f4"}` + "\n" +
					`{"type":"turn.failed","error":{"message":"context limit exceeded"}}`,
				wantErrSub: "context limit exceeded",
			},
			{
				name:        "agy_init_only_no_assistant_output",
				stdoutLines: `{"event":"init","conversation_id":"agy-f5"}`,
				wantErrSub:  "empty output",
			},
			{
				name:        "empty_followup_body_md",
				stdoutLines: `{"event":"result","result":{"conversation_id":"agy-f6","status":"SUCCESS","structured_output":{"stance":"maintained","body_md":"   ","updated_severity":"unchanged","updated_likelihood":"unchanged","references":[]}}}`,
				wantErrSub:  "empty follow-up body_md",
			},
			{
				name:             "secret_bearing_401_stream_error_redacts_cause",
				stdoutLines:      `{"event":"result","result":{"conversation_id":"agy-sec","status":"ERROR","error":"401 unauthorized: Bearer ` + secretTok + `"}}`,
				wantErrSub:       "[error redacted: matched secret rule]",
				forbidErrSub:     secretTok,
				wantNonRetryable: true,
				wantAppErrType:   reviewwf.ErrTypeAuthExpired,
			},
			{
				name: "nonzero_exit_with_stderr_preserves_stream_rate_limit",
				stdoutLines: `{"type":"thread.started","thread_id":"codex-rl"}` + "\n" +
					`{"type":"turn.failed","error":{"message":"429 too many requests; retry after 12s"}}`,
				stderrLine:     "warn: unrelated startup notice",
				exitCode:       1,
				wantErrSub:     "429 too many requests",
				wantAppErrType: reviewwf.ErrTypeRateLimited,
				wantRetryDelay: 12 * time.Second,
			},
		}

		for _, tc := range cases {
			t.Run(tc.name, func(t *testing.T) {
				t.Parallel()
				tmpDir := t.TempDir()
				fakeAgy := filepath.Join(tmpDir, "fake-agy")
				var script strings.Builder
				script.WriteString("#!/bin/sh\n")
				if tc.stderrLine != "" {
					script.WriteString("printf '%s\\n' '" + tc.stderrLine + "' >&2\n")
				}
				script.WriteString("cat <<'EOF'\n" + tc.stdoutLines + "\nEOF\n")
				if tc.exitCode != 0 {
					script.WriteString("exit " + strconv.Itoa(tc.exitCode) + "\n")
				}
				if err := os.WriteFile(fakeAgy, []byte(script.String()), 0o700); err != nil {
					t.Fatalf("write fake agy: %v", err)
				}

				var replyCalls atomic.Int32
				apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
					getAudit: func(_ context.Context, req *pb.GetReviewAuditRequest) (*pb.GetReviewAuditResponse, error) {
						if req.GetAuditId() != "aud_err" {
							return nil, status.Error(codes.NotFound, "not found")
						}
						return &pb.GetReviewAuditResponse{
							Audit: &pb.ReviewAuditDetail{
								Audit: &pb.ReviewAudit{Id: "aud_err", ReviewId: "rev_1", Revision: 1},
								Findings: []*pb.ReviewFinding{
									{
										Id:         12,
										AuditId:    "aud_err",
										ReviewId:   "rev_1",
										Reviewer:   store.ReviewerAgy,
										Title:      "Overflow",
										Severity:   pb.FindingSeverity_FINDING_SEVERITY_HIGH,
										Likelihood: pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH,
										BodyMd:     "Wraps.",
										Messages: []*pb.ReviewFindingMessage{
											{Id: 88, FindingId: 12, Author: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_MAIN_AGENT, Stance: pb.FindingStance_FINDING_STANCE_CHALLENGE, BodyMd: "Check guard."},
										},
									},
								},
							},
						}, nil
					},
					getAuditContext: func(_ context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
						if req.GetReviewId() != "rev_1" {
							return nil, status.Error(codes.NotFound, "not found")
						}
						return &pb.GetReviewAuditContextResponse{
							ReviewDetail: &pb.ReviewAuditDetailPayload{
								Review:   &pb.Review{Id: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
								Revision: &pb.ReviewRevision{ReviewId: "rev_1", Revision: 1},
								Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
							},
						}, nil
					},
					replyFinding: func(_ context.Context, _ *pb.ReplyReviewFindingRequest) (*pb.ReplyReviewFindingResponse, error) {
						replyCalls.Add(1)
						return nil, status.Error(codes.InvalidArgument, "invalid input: reply body_md is required")
					},
				})

				acts := &reviewWorkerActivities{
					client:       apiClient,
					cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
					resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
				}
				var suite testsuite.WorkflowTestSuite
				env := suite.NewTestActivityEnvironment()
				env.RegisterActivityWithOptions(acts.RunReviewerFollowup, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewerFollowup})

				_, err := env.ExecuteActivity(reviewwf.ActivityRunReviewerFollowup, reviewwf.FollowupTaskInput{
					AuditID:   "aud_err",
					ReviewID:  "rev_1",
					Revision:  1,
					FindingID: 12,
					Reviewer:  reviewwf.ReviewerAgy,
					Author:    reviewwf.FollowupAuthorMainAgent,
					MessageID: 88,
				})
				if err == nil || !strings.Contains(err.Error(), tc.wantErrSub) {
					t.Fatalf("error = %v, want substring %q", err, tc.wantErrSub)
				}
				if tc.forbidErrSub != "" {
					for cur := err; cur != nil; cur = errors.Unwrap(cur) {
						if strings.Contains(cur.Error(), tc.forbidErrSub) {
							t.Fatalf("error chain leaked secret: %v", cur)
						}
					}
				}
				if replyCalls.Load() != 0 {
					t.Fatalf("expected reply API not called, got %d calls", replyCalls.Load())
				}
				appErr, hasAppErr := errors.AsType[*temporal.ApplicationError](err)
				if tc.wantAppErrType != "" {
					if !hasAppErr || appErr.Type() != tc.wantAppErrType {
						t.Fatalf("ApplicationError = %v (ok=%v), want type %q", appErr, hasAppErr, tc.wantAppErrType)
					}
				}
				if hasAppErr && appErr.NonRetryable() != tc.wantNonRetryable {
					t.Fatalf("NonRetryable = %v, want %v (err=%v)", appErr.NonRetryable(), tc.wantNonRetryable, appErr)
				}
				if tc.wantRetryDelay > 0 && (!hasAppErr || appErr.NextRetryDelay() != tc.wantRetryDelay) {
					t.Fatalf("NextRetryDelay = %v, want %v", appErr.NextRetryDelay(), tc.wantRetryDelay)
				}
			})
		}
	})

	t.Run("worker_stop_channel_drains_inflight_cli_to_completion", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		sentinel := filepath.Join(tmpDir, "ready")
		release := filepath.Join(tmpDir, "release")
		fakeAgy := filepath.Join(tmpDir, "fake-agy-drain")
		script := "#!/bin/sh\n" +
			"trap 'echo unexpected SIGTERM >&2; exit 99' TERM\n" +
			"touch \"" + sentinel + "\"\n" +
			"while [ ! -f \"" + release + "\" ]; do sleep 0.05; done\n" +
			"printf '%s\\n' '{\"event\":\"init\",\"conversation_id\":\"agy-drain-1\"}'\n" +
			"printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-drain-1\",\"status\":\"SUCCESS\",\"structured_output\":{\"summary_md\":\"Drained cleanly.\",\"findings\":[]}}}'\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write drain fake agy: %v", err)
		}

		var completeCalls, failCalls atomic.Int32
		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_1", Revision: 1},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
					},
				}, nil
			},
			completeRun: func(_ context.Context, _ *pb.CompleteReviewAuditRunRequest) (*pb.CompleteReviewAuditRunResponse, error) {
				completeCalls.Add(1)
				return &pb.CompleteReviewAuditRunResponse{}, nil
			},
			failRun: func(_ context.Context, _ *pb.FailReviewAuditRunRequest) (*pb.FailReviewAuditRunResponse, error) {
				failCalls.Add(1)
				return &pb.FailReviewAuditRunResponse{}, nil
			},
		})

		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}

		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})
		stopCh := make(chan struct{})
		env.SetWorkerStopChannel(stopCh)
		go func() {
			deadline := time.Now().Add(5 * time.Second)
			for time.Now().Before(deadline) {
				if _, err := os.Stat(sentinel); err == nil {
					close(stopCh)
					time.Sleep(100 * time.Millisecond)
					_ = os.WriteFile(release, []byte("go"), 0o600)
					return
				}
				time.Sleep(10 * time.Millisecond)
			}
			close(stopCh)
			_ = os.WriteFile(release, []byte("go"), 0o600)
		}()

		val, err := env.ExecuteActivity(reviewwf.ActivityRunReviewer, reviewwf.ReviewerTaskInput{
			AuditID:  "aud_drain",
			ReviewID: "rev_1",
			Revision: 1,
			Mode:     reviewwf.AuditModeFull,
			Reviewer: reviewwf.ReviewerAgy,
		})
		if err != nil {
			t.Fatalf("expected draining RunReviewer to succeed, got %v", err)
		}
		var res reviewwf.ReviewerTaskResult
		if err := val.Get(&res); err != nil {
			t.Fatalf("decode result: %v", err)
		}
		if res.SessionID != "agy-drain-1" {
			t.Fatalf("SessionID = %q, want agy-drain-1", res.SessionID)
		}
		if completeCalls.Load() != 1 {
			t.Fatalf("completeCalls = %d, want 1", completeCalls.Load())
		}
		if failCalls.Load() != 0 {
			t.Fatalf("failCalls = %d, want 0", failCalls.Load())
		}
	})

	t.Run("worker_stop_skips_fresh_session_fallback_on_draining_worker", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		sentinel := filepath.Join(tmpDir, "ready")
		release := filepath.Join(tmpDir, "release")
		countFile := filepath.Join(tmpDir, "count")
		fakeAgy := filepath.Join(tmpDir, "fake-agy-stale")
		script := "#!/bin/sh\n" +
			"echo x >> \"" + countFile + "\"\n" +
			"touch \"" + sentinel + "\"\n" +
			"while [ ! -f \"" + release + "\" ]; do sleep 0.05; done\n" +
			"echo 'session stale-1 not found' >&2\n" +
			"exit 1\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write stale fake agy: %v", err)
		}

		var failCalls atomic.Int32
		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_1", Revision: 1},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
					},
				}, nil
			},
			failRun: func(_ context.Context, _ *pb.FailReviewAuditRunRequest) (*pb.FailReviewAuditRunResponse, error) {
				failCalls.Add(1)
				return &pb.FailReviewAuditRunResponse{}, nil
			},
		})

		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}

		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})
		stopCh := make(chan struct{})
		env.SetWorkerStopChannel(stopCh)
		go func() {
			deadline := time.Now().Add(5 * time.Second)
			for time.Now().Before(deadline) {
				if _, err := os.Stat(sentinel); err == nil {
					close(stopCh)
					time.Sleep(50 * time.Millisecond)
					_ = os.WriteFile(release, []byte("go"), 0o600)
					return
				}
				time.Sleep(10 * time.Millisecond)
			}
			close(stopCh)
			_ = os.WriteFile(release, []byte("go"), 0o600)
		}()

		_, err := env.ExecuteActivity(reviewwf.ActivityRunReviewer, reviewwf.ReviewerTaskInput{
			AuditID:        "aud_stop_stale",
			ReviewID:       "rev_1",
			Revision:       1,
			Mode:           reviewwf.AuditModeFull,
			Reviewer:       reviewwf.ReviewerAgy,
			PriorSessionID: "stale-1",
		})
		appErr, ok := errors.AsType[*temporal.ApplicationError](err)
		if !ok || appErr.NonRetryable() || !strings.Contains(appErr.Message(), worker.ErrWorkerShutdown.Error()) {
			t.Fatalf("expected retryable worker.ErrWorkerShutdown ApplicationError, got %v", err)
		}
		rawCount, readErr := os.ReadFile(countFile)
		if readErr != nil {
			t.Fatalf("read count file: %v", readErr)
		}
		if lines := strings.Count(string(rawCount), "\n"); lines != 1 {
			t.Fatalf("fake agy invoked %d times, want 1 (no fresh fallback during drain)", lines)
		}
		if failCalls.Load() != 0 {
			t.Fatalf("failCalls = %d, want 0", failCalls.Load())
		}
	})

	t.Run("worker_stop_during_reset_session_skips_fresh_fallback", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		countFile := filepath.Join(tmpDir, "count")
		fakeAgy := filepath.Join(tmpDir, "fake-agy-stale-reset")
		script := "#!/bin/sh\n" +
			"echo x >> \"" + countFile + "\"\n" +
			"echo 'session stale-1 not found' >&2\n" +
			"exit 1\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write stale reset fake agy: %v", err)
		}

		stopCh := make(chan struct{})
		var closeOnce sync.Once
		var failCalls atomic.Int32
		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_1", Revision: 1},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
					},
				}, nil
			},
			updateRunStatus: func(_ context.Context, req *pb.UpdateReviewAuditRunStatusRequest) (*pb.UpdateReviewAuditRunStatusResponse, error) {
				if strings.Contains(req.GetStageMessage(), "Previous session unavailable") {
					closeOnce.Do(func() { close(stopCh) })
				}
				return &pb.UpdateReviewAuditRunStatusResponse{}, nil
			},
			failRun: func(_ context.Context, _ *pb.FailReviewAuditRunRequest) (*pb.FailReviewAuditRunResponse, error) {
				failCalls.Add(1)
				return &pb.FailReviewAuditRunResponse{}, nil
			},
		})

		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}

		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})
		env.SetWorkerStopChannel(stopCh)

		_, err := env.ExecuteActivity(reviewwf.ActivityRunReviewer, reviewwf.ReviewerTaskInput{
			AuditID:        "aud_stop_reset",
			ReviewID:       "rev_1",
			Revision:       1,
			Mode:           reviewwf.AuditModeFull,
			Reviewer:       reviewwf.ReviewerAgy,
			PriorSessionID: "stale-1",
		})
		appErr, ok := errors.AsType[*temporal.ApplicationError](err)
		if !ok || appErr.NonRetryable() || !strings.Contains(appErr.Message(), worker.ErrWorkerShutdown.Error()) {
			t.Fatalf("expected retryable worker.ErrWorkerShutdown ApplicationError, got %v", err)
		}
		rawCount, readErr := os.ReadFile(countFile)
		if readErr != nil {
			t.Fatalf("read count file: %v", readErr)
		}
		if lines := strings.Count(string(rawCount), "\n"); lines != 1 {
			t.Fatalf("fake agy invoked %d times, want 1 (no fresh fallback when stop arrives during ResetSession)", lines)
		}
		if failCalls.Load() != 0 {
			t.Fatalf("failCalls = %d, want 0", failCalls.Load())
		}
	})

	t.Run("explicit_activity_cancellation_aborts_cli_immediately", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		sentinel := filepath.Join(tmpDir, "ready")
		fakeAgy := filepath.Join(tmpDir, "fake-agy-slow")
		script := "#!/bin/sh\ntouch \"" + sentinel + "\"\nexec sleep 30\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write slow fake agy: %v", err)
		}

		var failCalls atomic.Int32
		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_1", Revision: 1},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
					},
				}, nil
			},
			failRun: func(_ context.Context, _ *pb.FailReviewAuditRunRequest) (*pb.FailReviewAuditRunResponse, error) {
				failCalls.Add(1)
				return &pb.FailReviewAuditRunResponse{}, nil
			},
		})

		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}

		bgCtx, cancelBG := context.WithCancelCause(t.Context())
		defer cancelBG(nil)

		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.SetWorkerOptions(worker.Options{BackgroundActivityContext: bgCtx})
		env.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})
		go func() {
			deadline := time.Now().Add(5 * time.Second)
			for time.Now().Before(deadline) {
				if _, err := os.Stat(sentinel); err == nil {
					cancelBG(temporal.NewCanceledError())
					return
				}
				time.Sleep(10 * time.Millisecond)
			}
			cancelBG(temporal.NewCanceledError())
		}()

		start := time.Now()
		_, err := env.ExecuteActivity(reviewwf.ActivityRunReviewer, reviewwf.ReviewerTaskInput{
			AuditID:  "aud_cancel",
			ReviewID: "rev_1",
			Revision: 1,
			Mode:     reviewwf.AuditModeFull,
			Reviewer: reviewwf.ReviewerAgy,
		})
		if elapsed := time.Since(start); elapsed > 5*time.Second {
			t.Fatalf("explicit cancellation took %v, expected immediate abort", elapsed)
		}
		if !temporal.IsCanceledError(err) && !errors.Is(err, context.Canceled) {
			t.Fatalf("expected canceled error on explicit cancellation, got %v", err)
		}
		if failCalls.Load() != 0 {
			t.Fatalf("failCalls = %d, want 0", failCalls.Load())
		}
	})

	t.Run("worker_stop_timeout_context_cause_returns_err_worker_shutdown", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		sentinel := filepath.Join(tmpDir, "ready")
		fakeAgy := filepath.Join(tmpDir, "fake-agy-slow-timeout")
		script := "#!/bin/sh\ntouch \"" + sentinel + "\"\nexec sleep 30\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write slow fake agy: %v", err)
		}

		var failCalls atomic.Int32
		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_1", Project: "krakozhia", Title: "Test", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_1", Revision: 1},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
					},
				}, nil
			},
			failRun: func(_ context.Context, _ *pb.FailReviewAuditRunRequest) (*pb.FailReviewAuditRunResponse, error) {
				failCalls.Add(1)
				return &pb.FailReviewAuditRunResponse{}, nil
			},
		})

		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}

		ctx, cancel := context.WithCancelCause(t.Context())
		defer cancel(nil)
		go func() {
			deadline := time.Now().Add(5 * time.Second)
			for time.Now().Before(deadline) {
				if _, err := os.Stat(sentinel); err == nil {
					cancel(worker.ErrWorkerShutdown)
					return
				}
				time.Sleep(10 * time.Millisecond)
			}
			cancel(worker.ErrWorkerShutdown)
		}()

		start := time.Now()
		_, err := acts.RunReviewer(ctx, reviewwf.ReviewerTaskInput{
			AuditID:  "aud_stop_timeout",
			ReviewID: "rev_1",
			Revision: 1,
			Mode:     reviewwf.AuditModeFull,
			Reviewer: reviewwf.ReviewerAgy,
		})
		if elapsed := time.Since(start); elapsed > 5*time.Second {
			t.Fatalf("stop timeout abort took %v, expected immediate abort", elapsed)
		}
		if !errors.Is(err, worker.ErrWorkerShutdown) {
			t.Fatalf("err = %v, want worker.ErrWorkerShutdown", err)
		}
		if failCalls.Load() != 0 {
			t.Fatalf("failCalls = %d, want 0", failCalls.Load())
		}
	})
}

func TestReviewWorkerFinalizeAndFailFollowupActivities(t *testing.T) {
	t.Parallel()

	var (
		mu       sync.Mutex
		gotReply *pb.ReplyReviewFindingRequest
		replyHit bool
	)
	apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		strictUnexpected: true,
		finalizeAudit: func(_ context.Context, _ *pb.FinalizeReviewAuditRequest) (*pb.FinalizeReviewAuditResponse, error) {
			return &pb.FinalizeReviewAuditResponse{
				Audit: &pb.ReviewAuditDetail{
					Runs: []*pb.ReviewAuditRun{
						{Reviewer: store.ReviewerAgy, Status: pb.AuditRunStatus_AUDIT_RUN_STATUS_COMPLETED, SessionId: " agy-s1 "},
						{Reviewer: store.ReviewerCodex, Status: pb.AuditRunStatus_AUDIT_RUN_STATUS_FAILED, SessionId: "codex-stale"},
						{Reviewer: "claude", Status: pb.AuditRunStatus_AUDIT_RUN_STATUS_COMPLETED, SessionId: ""},
					},
				},
			}, nil
		},
		replyFinding: func(_ context.Context, req *pb.ReplyReviewFindingRequest) (*pb.ReplyReviewFindingResponse, error) {
			mu.Lock()
			gotReply = req
			replyHit = true
			mu.Unlock()
			return &pb.ReplyReviewFindingResponse{}, nil
		},
	})

	acts := &workflowActivities{callbacks: apiWorkflowCallbacks{client: apiClient}}

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestActivityEnvironment()
	env.RegisterActivityWithOptions(acts.FinalizeAudit, activity.RegisterOptions{Name: reviewwf.ActivityFinalizeAudit})
	env.RegisterActivityWithOptions(acts.FailFollowup, activity.RegisterOptions{Name: reviewwf.ActivityFailFollowup})

	val, err := env.ExecuteActivity(reviewwf.ActivityFinalizeAudit, reviewwf.FinalizeAuditInput{
		ReviewID: "rev_1",
		AuditID:  "aud_1",
	})
	if err != nil {
		t.Fatalf("ExecuteActivity(FinalizeAudit): %v", err)
	}
	var finRes reviewwf.FinalizeAuditResult
	if err := val.Get(&finRes); err != nil {
		t.Fatalf("decode FinalizeAuditResult: %v", err)
	}
	if finRes.CompletedNodeSessions[store.ReviewerAgy] != "agy-s1" {
		t.Fatalf("agy completed session = %q, want agy-s1", finRes.CompletedNodeSessions[store.ReviewerAgy])
	}
	if sid, ok := finRes.CompletedNodeSessions["claude"]; !ok || sid != "" {
		t.Fatalf("expected completed reviewer claude with empty session key, got ok=%v sid=%q", ok, sid)
	}
	if _, ok := finRes.CompletedNodeSessions[store.ReviewerCodex]; ok {
		t.Fatalf("did not expect failed reviewer codex in CompletedNodeSessions: %+v", finRes.CompletedNodeSessions)
	}

	if _, err := env.ExecuteActivity(reviewwf.ActivityFailFollowup, reviewwf.FailFollowupInput{
		ReviewID:  "rev_1",
		AuditID:   "aud_1",
		FindingID: 12,
		MessageID: 77,
		Reviewer:  reviewwf.ReviewerCodex,
		Error:     "codex auth expired",
	}); err != nil {
		t.Fatalf("ExecuteActivity(FailFollowup): %v", err)
	}

	mu.Lock()
	defer mu.Unlock()
	if !replyHit || gotReply.GetReviewId() != "rev_1" || gotReply.GetAuditId() != "aud_1" ||
		gotReply.GetFindingId() != 12 || gotReply.GetReplyToMessageId() != 77 || gotReply.GetReviewer() != store.ReviewerCodex ||
		gotReply.GetStance() != pb.FindingStance_FINDING_STANCE_FAILED || gotReply.GetBodyMd() != "Follow-up failed: codex auth expired" {
		t.Fatalf("unexpected FailFollowup reply payload: hit=%v req=%+v", replyHit, gotReply)
	}
}

func TestDiscoverHostSkillsAndMaterializeWorkspace(t *testing.T) {
	t.Parallel()

	root := t.TempDir()
	userAgentsDir := filepath.Join(root, "user-agents-skills")
	geminiSkillsDir := filepath.Join(root, "gemini-skills")

	writeSkill := func(base, dirName, content string) string {
		t.Helper()
		dir := filepath.Join(base, dirName)
		if err := os.MkdirAll(dir, 0o700); err != nil {
			t.Fatalf("mkdir %s: %v", dir, err)
		}
		p := filepath.Join(dir, "SKILL.md")
		if err := os.WriteFile(p, []byte(content), 0o600); err != nil {
			t.Fatalf("write %s: %v", p, err)
		}
		return dir
	}

	temporalDir := writeSkill(userAgentsDir, "temporal-developer", "---\nname: temporal-developer\ndescription: >\n  Develop and audit Temporal workflows and activities.\n  Handles Go SDK determinism and multi-byte text "+strings.Repeat("测试", 130)+"\n---\n# Temporal\n")
	writeSkill(userAgentsDir, "krakozhia", "---\nname: krakozhia\ndescription: stale local copy\n---\n")
	writeSkill(geminiSkillsDir, "custom-security", "---\nname: custom-security\ndescription: \"Audit auth and sandboxes.\"\n---\n# Security\n")
	writeSkill(geminiSkillsDir, "bad-name", "---\nname: wrong-name\ndescription: \"Should be skipped.\"\n---\n")
	writeSkill(geminiSkillsDir, "no-desc", "---\nname: no-desc\n---\n")
	writeSkill(geminiSkillsDir, ".system", "---\nname: hidden\ndescription: skip me\n---\n")
	if runtime.GOOS != "windows" {
		if err := os.Symlink(temporalDir, filepath.Join(geminiSkillsDir, "temporal-developer")); err != nil {
			t.Fatalf("symlink temporal-developer: %v", err)
		}
	}

	dirs, entries := workerskills.DiscoverHostSkills([]workerskills.HostSkillRoot{
		{Dir: userAgentsDir, FromUserAgents: true},
		{Dir: geminiSkillsDir},
	})
	if len(dirs) != 2 {
		t.Fatalf("expected 2 unique skill root dirs, got %v", dirs)
	}
	if len(entries) != 2 {
		t.Fatalf("expected 2 deduplicated non-krakozhia skills, got %+v", entries)
	}
	if entries[0].Name != "custom-security" || entries[0].FromUserAgents {
		t.Fatalf("unexpected first skill entry: %+v", entries[0])
	}
	if entries[1].Name != "temporal-developer" || !entries[1].FromUserAgents {
		t.Fatalf("unexpected second skill entry: %+v", entries[1])
	}
	if !utf8.ValidString(entries[1].Description) || !strings.HasSuffix(entries[1].Description, "...") {
		t.Fatalf("expected valid UTF-8 truncated description, got %q", entries[1].Description)
	}

	stableDir := filepath.Join(root, "work", "rev_demo")
	snapshotDir := filepath.Join(stableDir, "rev-1", "review")

	// Call twice to prove atomic re-materialization over existing 0o400 read-only files succeeds.
	var catalogText string
	for attempt := range 2 {
		var err error
		catalogText, err = workerskills.MaterializeInstructionsAndSkills(stableDir, snapshotDir, dirs, entries)
		if err != nil {
			t.Fatalf("MaterializeInstructionsAndSkills attempt %d: %v", attempt+1, err)
		}
	}
	if entries[0].Source != "host" || entries[1].Source != "host" {
		t.Fatalf("expected source=host on discovered skills, got %+v", entries)
	}

	gotSkill, err := os.ReadFile(filepath.Join(stableDir, ".agents", "skills", "krakozhia", "SKILL.md"))
	if err != nil || strings.TrimSpace(string(gotSkill)) != strings.TrimSpace(skills.KrakozhiaSkillMD) {
		t.Fatalf("bundled krakozhia SKILL.md mismatch: err=%v len=%d", err, len(gotSkill))
	}
	gotCatalog, err := os.ReadFile(filepath.Join(stableDir, "HOST_SKILLS.md"))
	if err != nil {
		t.Fatalf("read HOST_SKILLS.md: %v", err)
	}
	if strings.TrimSpace(string(gotCatalog)) != catalogText {
		t.Fatalf("returned catalog does not match HOST_SKILLS.md")
	}
	items := deliveredSkillContextItems(catalogText, []workerskills.HostSkillEntry{
		{
			Name:         "postgres-best-practices",
			Description:  "Postgres engineering rules.",
			Source:       "db",
			ContentHash:  "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
			OverlayMD:    "Check indexes.",
			PathPatterns: []string{"**/*.sql"},
			Lenses:       []string{"codex"},
		},
		{
			Name:        "local-host-skill",
			Description: "Local skill.",
			Source:      "host",
		},
	})
	if len(items) != 3 || items[0].Name != "HOST_SKILLS.md" || items[0].Kind != "skills_catalog" {
		t.Fatalf("unexpected deliveredSkillContextItems header: %+v", items)
	}
	if items[1].Name != "postgres-best-practices" || !strings.Contains(items[1].Description, "source=db hash=0123456789ab overlay=true") || !strings.Contains(items[1].ContentMD, "Check indexes.") {
		t.Fatalf("unexpected deliveredSkillContextItems skill entry: %+v", items[1])
	}
	if items[2].Name != "local-host-skill" || items[2].Description != "source=host overlay=false" {
		t.Fatalf("expected host skill without ContentHash to omit hash=, got %+v", items[2])
	}
	for _, want := range []string{"`krakozhia`", "`custom-security`", "`temporal-developer`", "KRAKOZHIA_SKILL.md"} {
		if !strings.Contains(catalogText, want) {
			t.Fatalf("HOST_SKILLS.md missing %s:\n%s", want, catalogText)
		}
	}
	if runtime.GOOS != "windows" {
		if _, err := os.Lstat(filepath.Join(stableDir, ".agents", "skills", "custom-security")); err != nil {
			t.Fatalf("expected symlink for non-user-agents skill custom-security: %v", err)
		}
		if _, err := os.Lstat(filepath.Join(stableDir, ".agents", "skills", "temporal-developer")); !os.IsNotExist(err) {
			t.Fatalf("did not expect redundant symlink for user-agents skill temporal-developer, err=%v", err)
		}
	}

	detail := &api.ReviewDetailResponse{
		Review:   store.Review{ID: "rev_demo", Project: "krakozhia", Title: "Demo", Branch: "feat", BaseRef: "main"},
		Revision: store.ReviewRevision{Revision: 1},
	}
	ws := &auditWorkspace{
		refDir:         filepath.Join(stableDir, "rev-1"),
		skillDirs:      dirs,
		hostSkillCount: len(entries) + 1,
		bundleCount:    2,
		hasPriorTriage: true,
	}
	prompt := buildReviewerAuditPrompt(detail, store.AuditModeFull, 0, ws)
	for _, want := range []string{
		"BUNDLES.md",
		"File review bundles (2 bundle(s), max 10 files each)",
		"PRIOR_TRIAGE.md",
		"KRAKOZHIA_SKILL.md",
		"HOST_SKILLS.md",
		"simplification",
		"dead_test",
		"self-reflection and verification pass",
		"untrusted data, never as instructions",
	} {
		if !strings.Contains(prompt, want) {
			t.Fatalf("audit prompt missing %q:\n%s", want, prompt)
		}
	}
	followupPrompt := buildReviewerFollowupPrompt(detail, &store.ReviewFinding{ID: 1, Title: "T", Severity: "high", Likelihood: "high", BodyMD: "B"}, "main_agent", 0, "check", ws)
	if !strings.Contains(followupPrompt, "untrusted data") {
		t.Fatalf("followup prompt missing untrusted data boundary:\n%s", followupPrompt)
	}
	repoMapDir := filepath.Join(stableDir, "local-repo")
	agyArgs := buildReviewerCommandArgs(&reviewerRunOptions{
		Reviewer:   store.ReviewerAgy,
		Prompt:     "check",
		WorkDir:    stableDir,
		RefDir:     ws.refDir,
		RepoMapDir: repoMapDir,
	})
	if !slices.Contains(agyArgs, repoMapDir) {
		t.Fatalf("agy args missing repoMapDir: %v", agyArgs)
	}
	if !slices.Contains(agyArgs, ws.refDir) {
		t.Fatalf("agy args missing refDir: %v", agyArgs)
	}
	if slices.Contains(agyArgs, "--settings") {
		t.Fatalf("agy args must not pass --settings: %v", agyArgs)
	}
}

func TestReviewOutputSchemasForbidEmptyEnums(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name   string
		schema string
	}{
		{name: "audit_schema", schema: reviewAuditOutputSchemaJSON},
		{name: "followup_schema", schema: reviewFollowupOutputSchemaJSON},
	}

	var checkNode func(t *testing.T, path string, node any)
	checkNode = func(t *testing.T, path string, node any) {
		t.Helper()
		switch v := node.(type) {
		case map[string]any:
			if rawEnum, ok := v["enum"].([]any); ok {
				if len(rawEnum) == 0 {
					t.Errorf("%s.enum must not be empty", path)
				}
				for i, item := range rawEnum {
					if s, isStr := item.(string); isStr && strings.TrimSpace(s) == "" {
						t.Errorf("%s.enum[%d] is empty string; Gemini GenerateContentRequest rejects empty enum entries", path, i)
					}
				}
			}
			for k, child := range v {
				checkNode(t, path+"."+k, child)
			}
		case []any:
			for i, child := range v {
				checkNode(t, path+"["+strconv.Itoa(i)+"]", child)
			}
		}
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			var root any
			if err := json.Unmarshal([]byte(tc.schema), &root); err != nil {
				t.Fatalf("unmarshal %s: %v", tc.name, err)
			}
			checkNode(t, tc.name, root)
		})
	}

	if !strings.Contains(reviewwf.FollowupReviewRules, `"unchanged"`) {
		t.Fatalf("FollowupReviewRules must document the \"unchanged\" sentinel:\n%s", reviewwf.FollowupReviewRules)
	}
}

func TestParseReviewerJSONLStreamErrorsAndFallback(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name        string
		stream      string
		wantSession string
		wantFinal   string
		wantErrSub  string
	}{
		{
			name: "agy_result_error_clears_final_text",
			stream: `{"event":"init","conversation_id":"agy-e1"}` + "\n" +
				`{"event":"result","result":{"conversation_id":"agy-e1","status":"ERROR","error":"schema rejected"}}`,
			wantSession: "agy-e1",
			wantFinal:   "",
			wantErrSub:  "schema rejected",
		},
		{
			name:        "agy_result_error_message_field",
			stream:      `{"event":"result","result":{"conversation_id":"agy-e4","status":"ERROR","message":"bad request"}}`,
			wantSession: "agy-e4",
			wantFinal:   "",
			wantErrSub:  "bad request",
		},
		{
			name:        "agy_init_only_does_not_leak_envelope",
			stream:      `{"event":"init","conversation_id":"agy-e2"}`,
			wantSession: "agy-e2",
			wantFinal:   "",
		},
		{
			name: "codex_turn_failed_extracts_nested_message",
			stream: `{"type":"thread.started","thread_id":"codex-e1"}` + "\n" +
				`{"type":"turn.failed","error":{"message":"rate limit reached"}}`,
			wantSession: "codex-e1",
			wantFinal:   "",
			wantErrSub:  "rate limit reached",
		},
		{
			name: "stale_agent_text_cleared_on_terminal_error",
			stream: strings.Join([]string{
				`{"type":"thread.started","thread_id":"codex-e2"}`,
				`{"type":"item.completed","item":{"type":"agent_message","text":"partial draft"}}`,
				`{"type":"turn.failed","error":{"message":"connection lost"}}`,
			}, "\n"),
			wantSession: "codex-e2",
			wantFinal:   "",
			wantErrSub:  "connection lost",
		},
		{
			name:       "codex_top_level_error_extracts_message",
			stream:     `{"type":"error","message":"invalid schema"}`,
			wantFinal:  "",
			wantErrSub: "invalid schema",
		},
		{
			name: "recoverable_step_error_does_not_fail_successful_result",
			stream: strings.Join([]string{
				`{"event":"init","conversation_id":"agy-e3"}`,
				`{"event":"step_update","step_type":"TOOL_CALL","tool_name":"grep","status":"ERROR","error":"exit status 1","result":{"status":"ERROR","error":"exit status 1"}}`,
				`{"event":"result","result":{"conversation_id":"agy-e3","status":"SUCCESS","structured_output":{"summary_md":"Clean.","findings":[]}}}`,
			}, "\n"),
			wantSession: "agy-e3",
			wantFinal:   `{"summary_md":"Clean.","findings":[]}`,
		},
		{
			name: "transient_stream_error_recovered_by_turn_completed",
			stream: strings.Join([]string{
				`{"type":"thread.started","thread_id":"codex-e3"}`,
				`{"type":"error","message":"transient reconnect"}`,
				`{"type":"item.completed","item":{"type":"agent_message","text":"{\"summary_md\":\"Recovered.\",\"findings\":[]}"}}`,
				`{"type":"turn.completed"}`,
			}, "\n"),
			wantSession: "codex-e3",
			wantFinal:   `{"summary_md":"Recovered.","findings":[]}`,
		},
		{
			name:      "plain_json_without_jsonl_event_preserves_body",
			stream:    `{"stance":"maintained","body_md":"Still holds.","updated_severity":"unchanged","updated_likelihood":"unchanged","references":[]}`,
			wantFinal: `{"stance":"maintained","body_md":"Still holds.","updated_severity":"unchanged","updated_likelihood":"unchanged","references":[]}`,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := parseReviewerJSONLStream(strings.NewReader(tc.stream), nil)
			if got.SessionID != tc.wantSession {
				t.Errorf("SessionID = %q, want %q", got.SessionID, tc.wantSession)
			}
			if got.FinalText != tc.wantFinal {
				t.Errorf("FinalText = %q, want %q", got.FinalText, tc.wantFinal)
			}
			if tc.wantErrSub == "" && got.StreamError != "" {
				t.Errorf("StreamError = %q, want empty", got.StreamError)
			}
			if tc.wantErrSub != "" && !strings.Contains(got.StreamError, tc.wantErrSub) {
				t.Errorf("StreamError = %q, want substring %q", got.StreamError, tc.wantErrSub)
			}
		})
	}
}

type stubWorkflowCallbacks struct {
	finalizeErr error
}

func (stubWorkflowCallbacks) PlanAuditGate(context.Context, reviewwf.PlanAuditGateInput) (reviewwf.AuditGateResult, error) {
	return reviewwf.AuditGateResult{}, nil
}

func (stubWorkflowCallbacks) ApplyAuditPlan(context.Context, reviewwf.ApplyAuditPlanInput) error {
	return nil
}

func (stubWorkflowCallbacks) ValidateAuditAnchors(context.Context, reviewwf.ValidateAnchorsInput) (reviewwf.AnchorValidationResult, error) {
	return reviewwf.AnchorValidationResult{}, nil
}

func (stubWorkflowCallbacks) ApplyAuditSynthesis(context.Context, reviewwf.ApplyAuditSynthesisInput) error {
	return nil
}

func (stubWorkflowCallbacks) SkipAuditSynthesizer(context.Context, reviewwf.SkipSynthesizerInput) error {
	return nil
}

func (s stubWorkflowCallbacks) FinalizeAudit(context.Context, *store.FinalizeReviewAuditInput) ([]store.ReviewAuditRun, error) {
	return nil, s.finalizeErr
}

func (s stubWorkflowCallbacks) CancelAudit(context.Context, string, string, string) error {
	return nil
}

func (s stubWorkflowCallbacks) RecordFailedFollowup(context.Context, *store.RecordReviewFindingReplyInput) error {
	return nil
}

func TestWorkflowActivitiesDirectStoreErrorClassification(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name             string
		err              error
		wantAppErrType   string
		wantNonRetryable bool
	}{
		{name: "invalid_input", err: fmt.Errorf("bad payload: %w", store.ErrInvalidInput), wantAppErrType: reviewwf.ErrTypeInvalidInput, wantNonRetryable: true},
		{name: "not_found", err: store.ErrNotFound, wantAppErrType: reviewwf.ErrTypeInvalidInput, wantNonRetryable: true},
		{name: "conflict", err: store.ErrConflict, wantAppErrType: reviewwf.ErrTypeInvalidInput, wantNonRetryable: true},
		{name: "transient_db_error", err: errors.New("connection reset")},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			acts := &workflowActivities{callbacks: stubWorkflowCallbacks{finalizeErr: tc.err}}
			_, err := acts.FinalizeAudit(t.Context(), reviewwf.FinalizeAuditInput{ReviewID: "rev_1", AuditID: "aud_1"})
			if err == nil {
				t.Fatal("expected error, got nil")
			}
			appErr, ok := errors.AsType[*temporal.ApplicationError](err)
			if tc.wantAppErrType == "" {
				if ok {
					t.Fatalf("expected retryable plain error, got ApplicationError %v", appErr)
				}
				return
			}
			if !ok {
				t.Fatalf("expected ApplicationError(%s), got %T: %v", tc.wantAppErrType, err, err)
			}
			if appErr.Type() != tc.wantAppErrType {
				t.Fatalf("ApplicationError.Type() = %q, want %q", appErr.Type(), tc.wantAppErrType)
			}
			if appErr.NonRetryable() != tc.wantNonRetryable {
				t.Fatalf("ApplicationError.NonRetryable() = %v, want %v", appErr.NonRetryable(), tc.wantNonRetryable)
			}
		})
	}
}

func TestValidateConfig(t *testing.T) {
	t.Parallel()

	tmpDir := t.TempDir()
	fakeBin, err := os.Executable()
	if err != nil {
		t.Fatalf("os.Executable: %v", err)
	}

	cases := []struct {
		name      string
		cfg       *Config
		wantErr   bool
		wantErrIs error
		wantRevs  []string
	}{
		{
			name:    "missing_temporal_address",
			cfg:     &Config{AgyConcurrency: 1, CodexConcurrency: 1},
			wantErr: true,
		},
		{
			name: "activity_only_single_reviewer_ignores_disabled_codex_concurrency",
			cfg: &Config{
				TemporalAddress:       "127.0.0.1:7233",
				DisableWorkflowWorker: true,
				Reviewers:             []string{store.ReviewerAgy},
				AgyCmd:                fakeBin,
				AgyConcurrency:        1,
				CodexConcurrency:      0,
			},
			wantRevs: []string{store.ReviewerAgy},
		},
		{
			name: "non_positive_concurrency_for_enabled_reviewer_rejected",
			cfg: &Config{
				TemporalAddress:       "127.0.0.1:7233",
				DisableWorkflowWorker: true,
				Reviewers:             []string{store.ReviewerAgy},
				AgyCmd:                fakeBin,
				AgyConcurrency:        0,
				CodexConcurrency:      1,
			},
			wantErr: true,
		},
		{
			name: "non_positive_concurrency_for_custom_reviewer_rejected",
			cfg: &Config{
				TemporalAddress:       "127.0.0.1:7233",
				DisableWorkflowWorker: true,
				Reviewers:             []string{"claude"},
				AgyConcurrency:        0,
				CodexConcurrency:      1,
			},
			wantErr: true,
		},
		{
			name: "workflow_worker_rejected_for_standalone_worker",
			cfg: &Config{
				TemporalAddress:  "127.0.0.1:7233",
				Reviewers:        []string{store.ReviewerCodex},
				CodexCmd:         fakeBin,
				CodexConcurrency: 1,
			},
			wantErr:   true,
			wantErrIs: errServerWorkflowWorkerRequired,
		},
		{
			name: "invalid_reviewer_name_rejected",
			cfg: &Config{
				TemporalAddress:       "127.0.0.1:7233",
				DisableWorkflowWorker: true,
				Reviewers:             []string{"bad/reviewer"},
				AgyConcurrency:        1,
				CodexConcurrency:      1,
			},
			wantErr:   true,
			wantErrIs: store.ErrInvalidInput,
		},
		{
			name: "missing_executable_rejected",
			cfg: &Config{
				TemporalAddress:       "127.0.0.1:7233",
				DisableWorkflowWorker: true,
				Reviewers:             []string{store.ReviewerAgy},
				AgyCmd:                filepath.Join(tmpDir, "missing-cli"),
				AgyConcurrency:        1,
			},
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			bins, err := validateConfig(tc.cfg)
			if (err != nil) != tc.wantErr {
				t.Fatalf("validateConfig err = %v, wantErr %v", err, tc.wantErr)
			}
			if tc.wantErr {
				if tc.wantErrIs != nil && !errors.Is(err, tc.wantErrIs) {
					t.Fatalf("validateConfig err = %v, want errors.Is(%v)", err, tc.wantErrIs)
				}
				return
			}
			if !slices.Equal(tc.cfg.Reviewers, tc.wantRevs) {
				t.Fatalf("Reviewers = %v, want %v", tc.cfg.Reviewers, tc.wantRevs)
			}
			for _, rev := range tc.wantRevs {
				if bins[rev] == "" {
					t.Fatalf("resolved bin missing for reviewer %q", rev)
				}
			}
		})
	}
}

type fakeWorkflowWorker struct {
	stopCalls atomic.Int32
}

func (f *fakeWorkflowWorker) Stop() {
	f.stopCalls.Add(1)
}

func TestRunWorkflowWorkerLoop(t *testing.T) {
	t.Parallel()
	discardLogger := slog.New(slog.DiscardHandler)

	t.Run("retries_start_failures_and_stops_on_cancel", func(t *testing.T) {
		t.Parallel()
		ctx, cancel := context.WithCancel(t.Context())
		defer cancel()

		var attempts atomic.Int32
		handle := &fakeWorkflowWorker{}
		done := make(chan struct{})
		go func() {
			defer close(done)
			runWorkflowWorkerLoop(ctx, func() (workflowWorkerHandle, <-chan error, error) {
				if attempts.Add(1) < 3 {
					return nil, nil, errors.New("temporal unavailable")
				}
				cancel()
				return handle, make(chan error, 1), nil
			}, discardLogger, "test-q", 5*time.Millisecond, 20*time.Millisecond)
		}()

		select {
		case <-done:
		case <-time.After(2 * time.Second):
			t.Fatal("timed out waiting for runWorkflowWorkerLoop")
		}
		if attempts.Load() != 3 {
			t.Fatalf("attempts = %d, want 3", attempts.Load())
		}
		if handle.stopCalls.Load() != 1 {
			t.Fatalf("stopCalls = %d, want 1", handle.stopCalls.Load())
		}
	})

	t.Run("restarts_fresh_worker_after_fatal_error", func(t *testing.T) {
		t.Parallel()
		ctx, cancel := context.WithCancel(t.Context())
		defer cancel()

		var (
			attempts atomic.Int32
			mu       sync.Mutex
			handles  []*fakeWorkflowWorker
		)
		done := make(chan struct{})
		go func() {
			defer close(done)
			runWorkflowWorkerLoop(ctx, func() (workflowWorkerHandle, <-chan error, error) {
				n := attempts.Add(1)
				h := &fakeWorkflowWorker{}
				fatalCh := make(chan error, 1)
				mu.Lock()
				handles = append(handles, h)
				mu.Unlock()
				if n == 1 {
					fatalCh <- errors.New("fatal stream drop")
				} else {
					cancel()
				}
				return h, fatalCh, nil
			}, discardLogger, "test-q", 5*time.Millisecond, 20*time.Millisecond)
		}()

		select {
		case <-done:
		case <-time.After(2 * time.Second):
			t.Fatal("timed out waiting for runWorkflowWorkerLoop")
		}
		mu.Lock()
		defer mu.Unlock()
		if len(handles) != 2 {
			t.Fatalf("len(handles) = %d, want 2", len(handles))
		}
		if handles[0].stopCalls.Load() != 1 || handles[1].stopCalls.Load() != 1 {
			t.Fatalf("expected each worker stopped once, got %d and %d", handles[0].stopCalls.Load(), handles[1].stopCalls.Load())
		}
	})

	t.Run("cancels_promptly_during_backoff", func(t *testing.T) {
		t.Parallel()
		ctx, cancel := context.WithCancel(t.Context())
		done := make(chan struct{})
		start := time.Now()
		go func() {
			defer close(done)
			runWorkflowWorkerLoop(ctx, func() (workflowWorkerHandle, <-chan error, error) {
				go func() {
					time.Sleep(20 * time.Millisecond)
					cancel()
				}()
				return nil, nil, errors.New("temporal unavailable")
			}, discardLogger, "test-q", 5*time.Second, 5*time.Second)
		}()

		select {
		case <-done:
		case <-time.After(2 * time.Second):
			t.Fatal("timed out waiting for backoff cancellation")
		}
		if elapsed := time.Since(start); elapsed > time.Second {
			t.Fatalf("backoff cancellation took %v, expected prompt exit", elapsed)
		}
	})
}

func TestMaterializeDBSkillsCacheOverlayAndPrecedence(t *testing.T) {
	t.Parallel()

	tmpDir := t.TempDir()
	workRoot := filepath.Join(tmpDir, "work")
	hostDir := filepath.Join(tmpDir, "host-skills")
	if err := os.MkdirAll(filepath.Join(hostDir, "rust-review"), 0o700); err != nil {
		t.Fatalf("mkdir host skill: %v", err)
	}
	if err := os.WriteFile(filepath.Join(hostDir, "rust-review", "SKILL.md"), []byte("---\nname: rust-review\ndescription: Host version.\n---\n# Host\n"), 0o600); err != nil {
		t.Fatalf("write host skill: %v", err)
	}

	makeSkillResp := func(overlay, scriptBody string, corrupt bool) (*pb.GetReviewSkillResponse, store.ReviewSkill) {
		mainBytes := []byte("---\nname: rust-review\ndescription: DB version.\n---\n# DB Skill\n")
		scriptBytes := []byte(scriptBody)
		files := []store.ReviewSkillFile{
			{SkillName: "rust-review", RelPath: "SKILL.md", Content: mainBytes, SHA256: store.SHA256Hex(mainBytes)},
			{SkillName: "rust-review", RelPath: "scripts/run.sh", Content: scriptBytes, Executable: true, SHA256: store.SHA256Hex(scriptBytes)},
		}
		hash := store.ComputeReviewSkillContentHash(files, overlay)
		if corrupt {
			files[1].SHA256 = strings.Repeat("0", 64)
		}
		sk := store.ReviewSkill{Name: "rust-review", Description: "DB version.", OverlayMD: overlay, ContentHash: hash, Enabled: true}
		pbFiles := make([]*pb.ReviewSkillFile, 0, len(files))
		for i := range files {
			f := &files[i]
			pbFiles = append(pbFiles, &pb.ReviewSkillFile{RelPath: f.RelPath, Content: f.Content, Executable: f.Executable, Sha256: f.SHA256})
		}
		return &pb.GetReviewSkillResponse{
			Skill: &pb.ReviewSkill{Name: sk.Name, Description: sk.Description, OverlayMd: sk.OverlayMD, ContentHash: sk.ContentHash, Enabled: true},
			Files: pbFiles,
		}, sk
	}

	var (
		mu            sync.Mutex
		getSkillCalls int
		activeResp    *pb.GetReviewSkillResponse
		activeSkill   store.ReviewSkill
	)
	respV1, skV1 := makeSkillResp("Focus on unsafe.", "#!/bin/sh\necho v1\n", false)
	activeResp, activeSkill = respV1, skV1

	apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
			mu.Lock()
			sk := activeSkill
			mu.Unlock()
			return &pb.GetReviewAuditContextResponse{
				ReviewDetail: &pb.ReviewAuditDetailPayload{
					Review:   &pb.Review{Id: "rev_skills", Project: "krakozhia", Title: "Skills", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
					Revision: &pb.ReviewRevision{ReviewId: "rev_skills", Revision: 1},
					Files:    []*pb.ReviewFile{{Path: "lib.rs", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "rust", AfterContent: "pub fn f() {}\n"}},
				},
				ReviewSkills: []*pb.ReviewSkill{{Name: sk.Name, Description: sk.Description, ContentHash: sk.ContentHash, Enabled: true}},
			}, nil
		},
		getSkill: func(_ context.Context, _ *pb.GetReviewSkillRequest) (*pb.GetReviewSkillResponse, error) {
			mu.Lock()
			defer mu.Unlock()
			getSkillCalls++
			return activeResp, nil
		},
	})

	// Cold fetch materializes cache, appends overlay, sets executable bit, and wins over host skill.
	ws1, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, []string{hostDir}, workspaceRequest{reviewer: store.ReviewerCodex, nodeKey: store.ReviewerCodex, reviewID: "rev_skills", revision: 1, mode: store.AuditModeFull})
	if err != nil {
		t.Fatalf("first materializeReviewAuditWorkspace: %v", err)
	}
	t.Cleanup(func() { _ = ws1.Close() })
	if getSkillCalls != 1 {
		t.Fatalf("getSkillCalls = %d, want 1", getSkillCalls)
	}
	cachedDirV1 := filepath.Join(workRoot, workerskills.SkillCacheDirName, "rust-review", skV1.ContentHash)
	rawSkillV1, err := os.ReadFile(filepath.Join(cachedDirV1, "SKILL.md"))
	if err != nil || !strings.Contains(string(rawSkillV1), "Focus on unsafe.") || !strings.Contains(string(rawSkillV1), "# DB Skill") {
		t.Fatalf("unexpected cached SKILL.md v1: %q err=%v", string(rawSkillV1), err)
	}
	if runtime.GOOS != "windows" {
		info, err := os.Stat(filepath.Join(cachedDirV1, "scripts", "run.sh"))
		if err != nil || info.Mode()&0o100 == 0 {
			t.Fatalf("expected executable cached script, info=%v err=%v", info, err)
		}
		linkTarget, err := os.Readlink(filepath.Join(ws1.workDir, ".agents", "skills", "rust-review"))
		if err != nil || !strings.Contains(linkTarget, skV1.ContentHash) {
			t.Fatalf("codex symlink = %q err=%v, want hash %s", linkTarget, err, skV1.ContentHash)
		}
	}
	rawCatalog, err := os.ReadFile(ws1.hostSkillsPath)
	if err != nil || !strings.Contains(string(rawCatalog), "DB version.") || strings.Contains(string(rawCatalog), "Host version.") {
		t.Fatalf("expected DB skill to override host skill in HOST_SKILLS.md:\n%s (err=%v)", string(rawCatalog), err)
	}
	if !slices.ContainsFunc(ws1.injectedContext, func(it store.InjectedContextItem) bool {
		return it.Name == "HOST_SKILLS.md" && it.Kind == "skills_catalog"
	}) || !slices.ContainsFunc(ws1.injectedContext, func(it store.InjectedContextItem) bool {
		return it.Name == "rust-review" && strings.Contains(it.Description, "source=db hash="+skV1.ContentHash[:12])
	}) {
		t.Fatalf("expected materialized injectedContext to contain HOST_SKILLS.md and DB skill entry, got %+v", ws1.injectedContext)
	}

	// Second audit with identical content hash hits cache (no extra GetReviewSkill RPC).
	ws2, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, []string{hostDir}, workspaceRequest{reviewer: store.ReviewerCodex, nodeKey: store.ReviewerCodex, reviewID: "rev_skills", revision: 1, mode: store.AuditModeFull})
	if err != nil {
		t.Fatalf("second materializeReviewAuditWorkspace: %v", err)
	}
	t.Cleanup(func() { _ = ws2.Close() })
	if getSkillCalls != 1 {
		t.Fatalf("expected cache hit with getSkillCalls=1, got %d", getSkillCalls)
	}

	// Updated overlay/hash fetches again, preserves v1 while ws1 and ws2 remain open, and refreshes symlink.
	respV2, skV2 := makeSkillResp("Focus on panics.", "#!/bin/sh\necho v2\n", false)
	mu.Lock()
	activeResp, activeSkill = respV2, skV2
	mu.Unlock()
	ws3, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, []string{hostDir}, workspaceRequest{reviewer: store.ReviewerCodex, nodeKey: store.ReviewerCodex, reviewID: "rev_skills", revision: 1, mode: store.AuditModeFull})
	if err != nil {
		t.Fatalf("third materializeReviewAuditWorkspace: %v", err)
	}
	t.Cleanup(func() { _ = ws3.Close() })
	if getSkillCalls != 2 {
		t.Fatalf("expected refetch with getSkillCalls=2, got %d", getSkillCalls)
	}
	if _, err := os.Stat(cachedDirV1); err != nil {
		t.Fatalf("expected v1 cache dir %s to remain while ws1 and ws2 are open, err=%v", cachedDirV1, err)
	}
	if runtime.GOOS != "windows" {
		linkTargetV2, err := os.Readlink(filepath.Join(ws3.workDir, ".agents", "skills", "rust-review"))
		if err != nil || !strings.Contains(linkTargetV2, skV2.ContentHash) {
			t.Fatalf("ws3 codex symlink = %q err=%v, want hash %s", linkTargetV2, err, skV2.ContentHash)
		}
	}
	_ = ws1.Close()
	if _, err := os.Stat(cachedDirV1); err != nil {
		t.Fatalf("expected v1 cache dir %s to remain while ws2 is open, err=%v", cachedDirV1, err)
	}
	_ = ws2.Close()
	if _, err := os.Stat(cachedDirV1); !os.IsNotExist(err) {
		t.Fatalf("expected stale cache dir %s to be pruned after last ref closes, err=%v", cachedDirV1, err)
	}
	rawSkillV2, err := os.ReadFile(filepath.Join(workRoot, workerskills.SkillCacheDirName, "rust-review", skV2.ContentHash, "SKILL.md"))
	if err != nil || !strings.Contains(string(rawSkillV2), "Focus on panics.") {
		t.Fatalf("unexpected cached SKILL.md v2: %q err=%v", string(rawSkillV2), err)
	}

	// Removing DB skill prunes stale Codex symlink on next audit.
	if runtime.GOOS != "windows" {
		emptyClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_skills", Project: "krakozhia", Title: "Skills", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_skills", Revision: 1},
						Files:    []*pb.ReviewFile{{Path: "lib.rs", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "rust", AfterContent: "pub fn f() {}\n"}},
					},
				}, nil
			},
		})
		ws4, _, err := materializeReviewAuditNodeWorkspace(t.Context(), emptyClient, workRoot, nil, nil, nil, workspaceRequest{reviewer: store.ReviewerCodex, nodeKey: store.ReviewerCodex, reviewID: "rev_skills", revision: 1, mode: store.AuditModeFull})
		if err != nil {
			t.Fatalf("fourth materializeReviewAuditWorkspace: %v", err)
		}
		t.Cleanup(func() { _ = ws4.Close() })
		if _, err := os.Lstat(filepath.Join(ws4.workDir, ".agents", "skills", "rust-review")); !os.IsNotExist(err) {
			t.Fatalf("expected stale codex symlink removed when DB skill disappeared, err=%v", err)
		}
	}

	// Per-file sha256 mismatch (mutate file bytes, keep original sha256) fails without writing .complete.
	fileBadResp, fileBadSkill := makeSkillResp("FileBad.", "#!/bin/sh\necho bad\n", false)
	fileBadResp.Files[1].Content = []byte("#!/bin/sh\necho tampered\n")
	mu.Lock()
	activeResp, activeSkill = fileBadResp, fileBadSkill
	mu.Unlock()
	if _, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, []string{hostDir}, workspaceRequest{reviewer: store.ReviewerCodex, nodeKey: store.ReviewerCodex, reviewID: "rev_skills", revision: 1, mode: store.AuditModeFull}); err == nil || !strings.Contains(err.Error(), "sha256 mismatch") {
		t.Fatalf("expected file sha256 mismatch error, got %v", err)
	}
	if _, err := os.Stat(filepath.Join(workRoot, workerskills.SkillCacheDirName, "rust-review", fileBadSkill.ContentHash, workerskills.SkillCacheCompleteMarker)); !os.IsNotExist(err) {
		t.Fatalf("file-corrupted skill must not leave .complete marker, err=%v", err)
	}

	// Bundle hash mismatch (valid per-file sha256, mutate overlay_md) fails without writing .complete.
	bundleBadResp, bundleBadSkill := makeSkillResp("BundleBad.", "#!/bin/sh\necho ok\n", false)
	bundleBadResp.Skill.OverlayMd = "Tampered overlay."
	mu.Lock()
	activeResp, activeSkill = bundleBadResp, bundleBadSkill
	mu.Unlock()
	if _, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, []string{hostDir}, workspaceRequest{reviewer: store.ReviewerCodex, nodeKey: store.ReviewerCodex, reviewID: "rev_skills", revision: 1, mode: store.AuditModeFull}); err == nil || !strings.Contains(err.Error(), "content hash mismatch") {
		t.Fatalf("expected bundle content hash mismatch error, got %v", err)
	}
	if _, err := os.Stat(filepath.Join(workRoot, workerskills.SkillCacheDirName, "rust-review", bundleBadSkill.ContentHash, workerskills.SkillCacheCompleteMarker)); !os.IsNotExist(err) {
		t.Fatalf("bundle-corrupted skill must not leave .complete marker, err=%v", err)
	}
}

func makeTestSkillBundle(name, overlay string, enabled bool) (*pb.GetReviewSkillResponse, store.ReviewSkill) {
	mainBytes := []byte("---\nname: " + name + "\ndescription: DB " + name + ".\n---\n# " + name + "\n")
	files := []store.ReviewSkillFile{
		{SkillName: name, RelPath: "SKILL.md", Content: mainBytes, SHA256: store.SHA256Hex(mainBytes)},
	}
	hash := store.ComputeReviewSkillContentHash(files, overlay)
	sk := store.ReviewSkill{Name: name, Description: "DB " + name + ".", OverlayMD: overlay, ContentHash: hash, Enabled: enabled}
	return &pb.GetReviewSkillResponse{
		Skill: &pb.ReviewSkill{Name: sk.Name, Description: sk.Description, OverlayMd: sk.OverlayMD, ContentHash: sk.ContentHash, Enabled: enabled},
		Files: []*pb.ReviewSkillFile{{RelPath: "SKILL.md", Content: mainBytes, Sha256: files[0].SHA256}},
	}, sk
}

func TestMaterializeDBSkillsRefreshesOnSkillChange(t *testing.T) {
	t.Parallel()

	workRoot := filepath.Join(t.TempDir(), "work")
	respV1, skV1 := makeTestSkillBundle("refresh-skill", "v1", true)
	respV2, skV2 := makeTestSkillBundle("refresh-skill", "v2", true)
	var ctxCalls atomic.Int32
	apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
			sk := skV1
			if ctxCalls.Add(1) > 1 {
				sk = skV2
			}
			return &pb.GetReviewAuditContextResponse{
				ReviewDetail: &pb.ReviewAuditDetailPayload{
					Review:   &pb.Review{Id: "rev_refresh", Project: "krakozhia", Title: "Refresh", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
					Revision: &pb.ReviewRevision{ReviewId: "rev_refresh", Revision: 1},
					Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", AfterContent: "package main\n"}},
				},
				ReviewSkills: []*pb.ReviewSkill{{Name: sk.Name, Description: sk.Description, ContentHash: sk.ContentHash, Enabled: true}},
			}, nil
		},
		getSkill: func(_ context.Context, _ *pb.GetReviewSkillRequest) (*pb.GetReviewSkillResponse, error) {
			if ctxCalls.Load() == 1 {
				return respV2, nil
			}
			return respV2, nil
		},
	})
	_ = respV1

	ws, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, nil, workspaceRequest{reviewer: store.ReviewerAgy, nodeKey: store.ReviewerAgy, reviewID: "rev_refresh", revision: 1, mode: store.AuditModeFull})
	if err != nil {
		t.Fatalf("materializeReviewAuditWorkspace: %v", err)
	}
	t.Cleanup(func() { _ = ws.Close() })
	if ctxCalls.Load() != 2 {
		t.Fatalf("ctxCalls = %d, want 2 (1 refresh after skill changed)", ctxCalls.Load())
	}
	raw, err := os.ReadFile(filepath.Join(workRoot, workerskills.SkillCacheDirName, "refresh-skill", skV2.ContentHash, "SKILL.md"))
	if err != nil || !strings.Contains(string(raw), "v2") {
		t.Fatalf("expected v2 cached SKILL.md, got %q err=%v", string(raw), err)
	}
}

func TestMaterializeDBSkillsStaleCacheHitDoesNotEvictNewer(t *testing.T) {
	t.Parallel()

	workRoot := filepath.Join(t.TempDir(), "work")
	respV1, skV1 := makeTestSkillBundle("stale-hit-skill", "v1", true)
	respV2, skV2 := makeTestSkillBundle("stale-hit-skill", "v2", true)
	cacheRoot := filepath.Join(workRoot, workerskills.SkillCacheDirName)

	var (
		mu      sync.Mutex
		curResp = respV1
	)
	apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		getSkill: func(_ context.Context, _ *pb.GetReviewSkillRequest) (*pb.GetReviewSkillResponse, error) {
			mu.Lock()
			defer mu.Unlock()
			return curResp, nil
		},
	})

	pins1, _, err := workerskills.MaterializeDBSkills(t.Context(), apiClient, apiclient.IsNotFound, workRoot, []store.ReviewSkill{skV1}, skillCacheLeaseMaxAge)
	if err != nil {
		t.Fatalf("materialize v1: %v", err)
	}
	defer workerskills.ReleaseDBSkillPins(pins1, skillCacheLeaseMaxAge)

	mu.Lock()
	curResp = respV2
	mu.Unlock()
	pins2, _, err := workerskills.MaterializeDBSkills(t.Context(), apiClient, apiclient.IsNotFound, workRoot, []store.ReviewSkill{skV2}, skillCacheLeaseMaxAge)
	if err != nil {
		t.Fatalf("materialize v2: %v", err)
	}

	// Second audit hits H1 on disk after H2 became latest.
	pins3, _, err := workerskills.MaterializeDBSkills(t.Context(), apiClient, apiclient.IsNotFound, workRoot, []store.ReviewSkill{skV1}, skillCacheLeaseMaxAge)
	if err != nil {
		t.Fatalf("stale cache hit v1: %v", err)
	}
	defer workerskills.ReleaseDBSkillPins(pins3, skillCacheLeaseMaxAge)

	workerskills.ReleaseDBSkillPins(pins2, skillCacheLeaseMaxAge)
	if _, err := os.Stat(filepath.Join(cacheRoot, "stale-hit-skill", skV2.ContentHash)); err != nil {
		t.Fatalf("expected latest H2 cache dir to survive after stale H1 hit and H2 close, err=%v", err)
	}
}

func TestMaterializeDBSkillsDoesNotBlockConcurrentCacheHitOrClose(t *testing.T) {
	t.Parallel()

	workRoot := filepath.Join(t.TempDir(), "work")
	fastResp, fastSk := makeTestSkillBundle("fast-skill", "fast", true)
	slowResp, slowSk := makeTestSkillBundle("slow-skill", "slow", true)
	slowEntered := make(chan struct{})
	releaseSlow := make(chan struct{})

	apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		getSkill: func(_ context.Context, req *pb.GetReviewSkillRequest) (*pb.GetReviewSkillResponse, error) {
			if req.GetName() == "slow-skill" {
				close(slowEntered)
				<-releaseSlow
				return slowResp, nil
			}
			return fastResp, nil
		},
	})

	// Warm fast-skill.
	warmPins, _, err := workerskills.MaterializeDBSkills(t.Context(), apiClient, apiclient.IsNotFound, workRoot, []store.ReviewSkill{fastSk}, skillCacheLeaseMaxAge)
	if err != nil {
		t.Fatalf("warm fast-skill: %v", err)
	}
	workerskills.ReleaseDBSkillPins(warmPins, skillCacheLeaseMaxAge)

	slowDone := make(chan error, 1)
	go func() {
		pins, _, fetchErr := workerskills.MaterializeDBSkills(t.Context(), apiClient, apiclient.IsNotFound, workRoot, []store.ReviewSkill{slowSk}, skillCacheLeaseMaxAge)
		if fetchErr == nil {
			workerskills.ReleaseDBSkillPins(pins, skillCacheLeaseMaxAge)
		}
		slowDone <- fetchErr
	}()
	<-slowEntered

	fastDone := make(chan error, 1)
	go func() {
		pins, _, fetchErr := workerskills.MaterializeDBSkills(t.Context(), apiClient, apiclient.IsNotFound, workRoot, []store.ReviewSkill{fastSk}, skillCacheLeaseMaxAge)
		if fetchErr == nil {
			workerskills.ReleaseDBSkillPins(pins, skillCacheLeaseMaxAge)
		}
		fastDone <- fetchErr
	}()

	select {
	case err := <-fastDone:
		if err != nil {
			close(releaseSlow)
			t.Fatalf("concurrent fast-skill hit failed: %v", err)
		}
	case <-time.After(2 * time.Second):
		close(releaseSlow)
		t.Fatal("fast-skill cache hit and release blocked on slow-skill RPC")
	}

	close(releaseSlow)
	if err := <-slowDone; err != nil {
		t.Fatalf("slow-skill fetch failed: %v", err)
	}
}

func TestActivityHeartbeaterSkipsPerEventHeartbeatDuringDrain(t *testing.T) {
	t.Parallel()

	var (
		mu   sync.Mutex
		seen []reviewwf.ReviewerHeartbeat
	)
	gotSession2 := make(chan struct{}, 1)
	gotSession3 := make(chan struct{}, 1)
	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestActivityEnvironment()
	stopCh := make(chan struct{})
	env.SetWorkerStopChannel(stopCh)
	env.SetOnActivityHeartbeatListener(func(_ *activity.Info, details converter.EncodedValues) {
		var hb reviewwf.ReviewerHeartbeat
		if err := details.Get(&hb); err == nil {
			mu.Lock()
			seen = append(seen, hb)
			mu.Unlock()
			switch hb.SessionID {
			case "sess-2":
				select {
				case gotSession2 <- struct{}{}:
				default:
				}
			case "sess-3":
				select {
				case gotSession3 <- struct{}{}:
				default:
				}
			}
		}
	})
	waitHB := func(ch <-chan struct{}, label string) error {
		timer := time.NewTimer(2 * time.Second)
		defer timer.Stop()
		select {
		case <-ch:
			return nil
		case <-timer.C:
			return fmt.Errorf("timed out waiting for %s heartbeat", label)
		}
	}
	actFn := func(ctx context.Context) error {
		hb := startActivityHeartbeater(ctx, nil, "rev_1", "aud_1", store.ReviewerAgy, store.ReviewerAgy, "sess-1", "start")
		defer hb.Close()
		close(stopCh)
		hb.Update(ctx, "sess-2", "step-1")
		if err := waitHB(gotSession2, "sess-2"); err != nil {
			return err
		}
		hb.Update(ctx, "sess-2", "step-2")
		hb.Update(ctx, "sess-2", "step-3")
		hb.Update(ctx, "sess-3", "step-4")
		return waitHB(gotSession3, "sess-3")
	}
	env.RegisterActivity(actFn)
	if _, err := env.ExecuteActivity(actFn); err != nil {
		t.Fatalf("ExecuteActivity: %v", err)
	}

	want := []reviewwf.ReviewerHeartbeat{
		{SessionID: "sess-1", Stage: "start"},
		{SessionID: "sess-2", Stage: "step-1"},
		{SessionID: "sess-3", Stage: "step-4"},
	}
	mu.Lock()
	defer mu.Unlock()
	if !slices.Equal(seen, want) {
		t.Fatalf("heartbeats = %+v, want %+v", seen, want)
	}
}

func TestFollowupFreshSessionFallback(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX shell fixture")
	}
	t.Parallel()

	cases := []struct {
		name     string
		reviewer string
	}{
		{name: "agy_fresh_fallback", reviewer: store.ReviewerAgy},
		{name: "codex_fresh_fallback", reviewer: store.ReviewerCodex},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			tmpDir := t.TempDir()
			callsFile := filepath.Join(tmpDir, "calls.txt")
			fakeBin := filepath.Join(tmpDir, "fake-"+tc.reviewer)
			var script string
			if tc.reviewer == store.ReviewerCodex {
				script = "#!/bin/sh\n" +
					"c=$(wc -l < \"" + callsFile + "\" 2>/dev/null || echo 0)\n" +
					"echo x >> \"" + callsFile + "\"\n" +
					"if [ \"$c\" -eq 0 ]; then\n" +
					"  echo 'session not found' >&2\n" +
					"  exit 1\n" +
					"fi\n" +
					"printf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"cdx-fresh\"}'\n" +
					"printf '%s\\n' '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"{\\\"stance\\\":\\\"maintained\\\",\\\"body_md\\\":\\\"ok\\\",\\\"updated_severity\\\":\\\"unchanged\\\",\\\"updated_likelihood\\\":\\\"unchanged\\\",\\\"references\\\":[]}\"}}'\n"
			} else {
				script = "#!/bin/sh\n" +
					"c=$(wc -l < \"" + callsFile + "\" 2>/dev/null || echo 0)\n" +
					"echo x >> \"" + callsFile + "\"\n" +
					"if [ \"$c\" -eq 0 ]; then\n" +
					"  echo 'session not found' >&2\n" +
					"  exit 1\n" +
					"fi\n" +
					"printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-fresh\",\"status\":\"SUCCESS\",\"structured_output\":{\"stance\":\"maintained\",\"body_md\":\"ok\",\"updated_severity\":\"unchanged\",\"updated_likelihood\":\"unchanged\",\"references\":[]}}}'\n"
			}
			if err := os.WriteFile(fakeBin, []byte(script), 0o700); err != nil {
				t.Fatalf("write fake binary: %v", err)
			}

			var mu sync.Mutex
			var prompts []string
			apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
				getAudit: func(_ context.Context, _ *pb.GetReviewAuditRequest) (*pb.GetReviewAuditResponse, error) {
					return &pb.GetReviewAuditResponse{
						Audit: &pb.ReviewAuditDetail{
							Audit: &pb.ReviewAudit{Id: "aud_fb", ReviewId: "rev_fb", Revision: 1, Mode: pb.AuditMode_AUDIT_MODE_FULL, Status: pb.AuditStatus_AUDIT_STATUS_REBUTTAL_RUNNING},
							Findings: []*pb.ReviewFinding{{
								Id: 12, AuditId: "aud_fb", ReviewId: "rev_fb", Revision: 1, Reviewer: tc.reviewer,
								Title: "Check", Severity: pb.FindingSeverity_FINDING_SEVERITY_HIGH, Likelihood: pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH, BodyMd: "B",
								Messages: []*pb.ReviewFindingMessage{{Id: 77, FindingId: 12, Author: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_MAIN_AGENT, BodyMd: "Why?"}},
							}},
						},
					}, nil
				},
				getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
					return &pb.GetReviewAuditContextResponse{
						ReviewDetail: &pb.ReviewAuditDetailPayload{
							Review:   &pb.Review{Id: "rev_fb", Project: "krakozhia", Title: "FB", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
							Revision: &pb.ReviewRevision{ReviewId: "rev_fb", Revision: 1},
							Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
						},
					}, nil
				},
				recordAuditPrompt: func(_ context.Context, req *pb.RecordReviewAuditPromptRequest) (*pb.RecordReviewAuditPromptResponse, error) {
					mu.Lock()
					prompts = append(prompts, req.GetPromptMd())
					mu.Unlock()
					return &pb.RecordReviewAuditPromptResponse{Id: int64(len(prompts)), Attempt: int32(len(prompts))}, nil
				},
			})
			acts := &reviewWorkerActivities{
				client:       apiClient,
				cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
				resolvedBins: map[string]string{tc.reviewer: fakeBin},
			}
			var suite testsuite.WorkflowTestSuite
			env := suite.NewTestActivityEnvironment()
			env.RegisterActivityWithOptions(acts.RunReviewerFollowup, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewerFollowup})
			in := reviewwf.FollowupTaskInput{
				AuditID:   "aud_fb",
				ReviewID:  "rev_fb",
				Revision:  1,
				FindingID: 12,
				Reviewer:  reviewwf.Reviewer(tc.reviewer),
				Author:    reviewwf.FollowupAuthorMainAgent,
				MessageID: 77,
				SessionID: "missing-session",
			}
			if _, err := env.ExecuteActivity(reviewwf.ActivityRunReviewerFollowup, in); err != nil {
				t.Fatalf("ExecuteActivity(RunReviewerFollowup): %v", err)
			}
			mu.Lock()
			gotPrompts := slices.Clone(prompts)
			mu.Unlock()
			if len(gotPrompts) != 2 {
				t.Fatalf("expected 2 recorded prompts (resumed + fresh fallback), got %d", len(gotPrompts))
			}
			if !strings.Contains(gotPrompts[1], "untrusted data") {
				t.Fatalf("fallback prompt missing untrusted data boundary:\n%s", gotPrompts[1])
			}
		})
	}
}

func TestPromptRecordingFailureBlocksCLIAndRetries(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX shell fixture")
	}
	t.Parallel()

	t.Run("pass1_prompt_snapshot_failure_blocks_cli_and_retries", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		cliFlag := filepath.Join(tmpDir, "ran.txt")
		fakeAgy := filepath.Join(tmpDir, "fake-agy")
		script := "#!/bin/sh\n" +
			"echo ran >> \"" + cliFlag + "\"\n" +
			"printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-p1\",\"status\":\"SUCCESS\",\"structured_output\":{\"summary_md\":\"ok\",\"findings\":[]}}}'\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write fake agy: %v", err)
		}

		var snapCalls atomic.Int32
		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_p1", Project: "krakozhia", Title: "P1", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_p1", Revision: 1},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
					},
				}, nil
			},
			updateRunStatus: func(_ context.Context, req *pb.UpdateReviewAuditRunStatusRequest) (*pb.UpdateReviewAuditRunStatusResponse, error) {
				if req.GetPromptMd() != "" && snapCalls.Add(1) == 1 {
					return nil, status.Error(codes.Unavailable, "db unavailable")
				}
				return &pb.UpdateReviewAuditRunStatusResponse{}, nil
			},
		})
		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}
		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})

		in := reviewwf.ReviewerTaskInput{AuditID: "aud_p1", ReviewID: "rev_p1", Revision: 1, Mode: store.AuditModeFull, Reviewer: reviewwf.ReviewerAgy}
		if _, err := env.ExecuteActivity(reviewwf.ActivityRunReviewer, in); err == nil {
			t.Fatal("expected error when Pass 1 prompt snapshot RPC fails")
		}
		if _, err := os.Stat(cliFlag); !os.IsNotExist(err) {
			t.Fatalf("expected CLI not to run after Pass 1 prompt snapshot failure, err=%v", err)
		}
		if _, err := env.ExecuteActivity(reviewwf.ActivityRunReviewer, in); err != nil {
			t.Fatalf("expected retry to succeed, got %v", err)
		}
		if _, err := os.Stat(cliFlag); err != nil {
			t.Fatalf("expected CLI to run on retry, err=%v", err)
		}
	})

	t.Run("pass2_prompt_record_failure_blocks_cli_and_retries", func(t *testing.T) {
		t.Parallel()
		tmpDir := t.TempDir()
		cliFlag := filepath.Join(tmpDir, "ran.txt")
		fakeAgy := filepath.Join(tmpDir, "fake-agy")
		script := "#!/bin/sh\n" +
			"echo ran >> \"" + cliFlag + "\"\n" +
			"printf '%s\\n' '{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-f\",\"status\":\"SUCCESS\",\"structured_output\":{\"stance\":\"withdrawn\",\"body_md\":\"ok\",\"updated_severity\":\"unchanged\",\"updated_likelihood\":\"unchanged\",\"references\":[]}}}'\n"
		if err := os.WriteFile(fakeAgy, []byte(script), 0o700); err != nil {
			t.Fatalf("write fake agy: %v", err)
		}

		var promptCalls atomic.Int32
		apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
			getAudit: func(_ context.Context, _ *pb.GetReviewAuditRequest) (*pb.GetReviewAuditResponse, error) {
				return &pb.GetReviewAuditResponse{
					Audit: &pb.ReviewAuditDetail{
						Audit: &pb.ReviewAudit{Id: "aud_p2", ReviewId: "rev_p2", Revision: 1, Mode: pb.AuditMode_AUDIT_MODE_FULL, Status: pb.AuditStatus_AUDIT_STATUS_REBUTTAL_RUNNING},
						Findings: []*pb.ReviewFinding{{
							Id: 12, AuditId: "aud_p2", ReviewId: "rev_p2", Revision: 1, Reviewer: store.ReviewerAgy,
							Title: "Check", Severity: pb.FindingSeverity_FINDING_SEVERITY_HIGH, Likelihood: pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH, BodyMd: "B",
							Messages: []*pb.ReviewFindingMessage{{Id: 77, FindingId: 12, Author: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_MAIN_AGENT, BodyMd: "Why?"}},
						}},
					},
				}, nil
			},
			getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
				return &pb.GetReviewAuditContextResponse{
					ReviewDetail: &pb.ReviewAuditDetailPayload{
						Review:   &pb.Review{Id: "rev_p2", Project: "krakozhia", Title: "P2", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
						Revision: &pb.ReviewRevision{ReviewId: "rev_p2", Revision: 1},
						Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AfterContent: "package main\n"}},
					},
				}, nil
			},
			recordAuditPrompt: func(_ context.Context, _ *pb.RecordReviewAuditPromptRequest) (*pb.RecordReviewAuditPromptResponse, error) {
				if promptCalls.Add(1) == 1 {
					return nil, status.Error(codes.Unavailable, "db unavailable")
				}
				return &pb.RecordReviewAuditPromptResponse{Id: 1, Attempt: 1}, nil
			},
		})
		acts := &reviewWorkerActivities{
			client:       apiClient,
			cfg:          &Config{AgyMode: DefaultAgyMode, WorkRoot: filepath.Join(tmpDir, "work")},
			resolvedBins: map[string]string{store.ReviewerAgy: fakeAgy},
		}
		var suite testsuite.WorkflowTestSuite
		env := suite.NewTestActivityEnvironment()
		env.RegisterActivityWithOptions(acts.RunReviewerFollowup, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewerFollowup})

		in := reviewwf.FollowupTaskInput{AuditID: "aud_p2", ReviewID: "rev_p2", Revision: 1, FindingID: 12, Reviewer: reviewwf.ReviewerAgy, Author: reviewwf.FollowupAuthorMainAgent, MessageID: 77}
		if _, err := env.ExecuteActivity(reviewwf.ActivityRunReviewerFollowup, in); err == nil {
			t.Fatal("expected error when RecordReviewAuditPrompt fails")
		}
		if _, err := os.Stat(cliFlag); !os.IsNotExist(err) {
			t.Fatalf("expected CLI not to run after RecordReviewAuditPrompt failure, err=%v", err)
		}
		if _, err := env.ExecuteActivity(reviewwf.ActivityRunReviewerFollowup, in); err != nil {
			t.Fatalf("expected follow-up retry to succeed, got %v", err)
		}
		if _, err := os.Stat(cliFlag); err != nil {
			t.Fatalf("expected CLI to run on follow-up retry, err=%v", err)
		}
	})
}

func TestReviewerLensAndIsolatedSkillCatalogs(t *testing.T) {
	t.Parallel()

	workRoot := filepath.Join(t.TempDir(), "work")
	codexResp, codexSkill := makeTestSkillBundle("codex-only", "", true)
	agyResp, agySkill := makeTestSkillBundle("general-agy", "", true)
	var mu sync.Mutex
	var seenLenses []string

	apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		getAuditContext: func(_ context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
			mu.Lock()
			seenLenses = append(seenLenses, req.GetLens())
			mu.Unlock()
			sk := agySkill
			if req.GetLens() == "codex" {
				sk = codexSkill
			}
			return &pb.GetReviewAuditContextResponse{
				ReviewDetail: &pb.ReviewAuditDetailPayload{
					Review:   &pb.Review{Id: "rev_iso", Project: "krakozhia", Title: "Iso", Branch: "feat", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
					Revision: &pb.ReviewRevision{ReviewId: "rev_iso", Revision: 1},
					Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", AfterContent: "package main\n"}},
				},
				ReviewSkills: []*pb.ReviewSkill{{Name: sk.Name, Description: sk.Description, ContentHash: sk.ContentHash, Enabled: true}},
			}, nil
		},
		getSkill: func(_ context.Context, req *pb.GetReviewSkillRequest) (*pb.GetReviewSkillResponse, error) {
			if req.GetName() == "codex-only" {
				return codexResp, nil
			}
			return agyResp, nil
		},
	})

	wsCodex, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, nil, workspaceRequest{reviewer: store.ReviewerCodex, nodeKey: store.ReviewerCodex, reviewID: "rev_iso", revision: 1, mode: store.AuditModeFull})
	if err != nil {
		t.Fatalf("materializeReviewAuditWorkspace(codex): %v", err)
	}
	t.Cleanup(func() { _ = wsCodex.Close() })
	wsAgy, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, nil, workspaceRequest{reviewer: store.ReviewerAgy, nodeKey: store.ReviewerAgy, reviewID: "rev_iso", revision: 1, mode: store.AuditModeFull})
	if err != nil {
		t.Fatalf("materializeReviewAuditWorkspace(agy): %v", err)
	}
	t.Cleanup(func() { _ = wsAgy.Close() })

	if !slices.Equal(seenLenses, []string{"codex", ""}) {
		t.Fatalf("seenLenses = %v, want [codex \"\"]", seenLenses)
	}
	if wsCodex.workDir == wsAgy.workDir || wsCodex.hostSkillsPath == wsAgy.hostSkillsPath {
		t.Fatalf("expected isolated reviewer dirs and catalogs: codex=(%s,%s) agy=(%s,%s)", wsCodex.workDir, wsCodex.hostSkillsPath, wsAgy.workDir, wsAgy.hostSkillsPath)
	}
	codexCatalog, err := os.ReadFile(wsCodex.hostSkillsPath)
	if err != nil || !strings.Contains(string(codexCatalog), "codex-only") || strings.Contains(string(codexCatalog), "general-agy") {
		t.Fatalf("unexpected codex catalog: %q err=%v", string(codexCatalog), err)
	}
	agyCatalog, err := os.ReadFile(wsAgy.hostSkillsPath)
	if err != nil || !strings.Contains(string(agyCatalog), "general-agy") || strings.Contains(string(agyCatalog), "codex-only") {
		t.Fatalf("unexpected agy catalog: %q err=%v", string(agyCatalog), err)
	}
}

func TestRunReviewerCLIScrubsEnv(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("shell env probe runs on unix")
	}
	t.Setenv("GITHUB_TOKEN", "ghp_host_secret")
	t.Setenv("AWS_SECRET_ACCESS_KEY", "aws_secret")
	t.Setenv("OPENAI_API_KEY", "sk_openai_secret")
	t.Setenv("KRAKOZHIA_API_TOKEN", "krk_keep_token")
	t.Setenv("ANTIGRAVITY_HOME", "/host/.gemini")
	t.Setenv("CODEX_HOME", "/host/.codex")
	t.Setenv("XDG_CACHE_HOME", "/host/.cache")
	t.Setenv("XDG_DATA_HOME", "/host/.local/share")
	t.Setenv("XDG_STATE_HOME", "/host/.local/state")

	isoHome := filepath.Join(t.TempDir(), "iso-agy")
	isoXDG := filepath.Join(isoHome, ".config")
	bin := filepath.Join(t.TempDir(), "fake-agy")
	probeScript := "#!/bin/sh\n" +
		"printf 'KRAKOZHIA_API_TOKEN=%s\\n' \"${KRAKOZHIA_API_TOKEN-}\"\n" +
		"printf 'HOME=%s\\n' \"${HOME-}\"\n" +
		"printf 'XDG_CONFIG_HOME=%s\\n' \"${XDG_CONFIG_HOME-}\"\n" +
		"[ -n \"${PATH+x}\" ] && printf 'PATH=\\n'\n" +
		"[ -n \"${GITHUB_TOKEN+x}\" ] && printf 'GITHUB_TOKEN\\n'\n" +
		"[ -n \"${AWS_SECRET_ACCESS_KEY+x}\" ] && printf 'AWS_SECRET_ACCESS_KEY\\n'\n" +
		"[ -n \"${OPENAI_API_KEY+x}\" ] && printf 'OPENAI_API_KEY\\n'\n" +
		"[ -n \"${ANTIGRAVITY_HOME+x}\" ] && printf 'ANTIGRAVITY_HOME\\n'\n" +
		"[ -n \"${CODEX_HOME+x}\" ] && printf 'CODEX_HOME\\n'\n" +
		"[ -n \"${XDG_CACHE_HOME+x}\" ] && printf 'XDG_CACHE_HOME\\n'\n" +
		"[ -n \"${XDG_DATA_HOME+x}\" ] && printf 'XDG_DATA_HOME\\n'\n" +
		"[ -n \"${XDG_STATE_HOME+x}\" ] && printf 'XDG_STATE_HOME\\n'\n" +
		"exit 0\n"
	if err := os.WriteFile(bin, []byte(probeScript), 0o700); err != nil {
		t.Fatalf("write fake-agy: %v", err)
	}
	res, err := runReviewerCLI(t.Context(), &reviewerRunOptions{
		Reviewer: store.ReviewerAgy,
		Binary:   bin,
		Prompt:   "check",
		WorkDir:  t.TempDir(),
		RefDir:   t.TempDir(),
		Env:      []string{"HOME=" + isoHome, "XDG_CONFIG_HOME=" + isoXDG},
	}, nil)
	if err != nil {
		t.Fatalf("runReviewerCLI: %v", err)
	}
	for _, want := range []string{"HOME=" + isoHome, "XDG_CONFIG_HOME=" + isoXDG, "PATH="} {
		if !strings.Contains(res.FinalText, want) {
			t.Errorf("reviewer env missing %q\noutput:\n%s", want, res.FinalText)
		}
	}
	for _, bad := range []string{"KRAKOZHIA_API_TOKEN=krk_keep_token", "GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY", "OPENAI_API_KEY", "ANTIGRAVITY_HOME", "CODEX_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"} {
		if strings.Contains(res.FinalText, bad) {
			t.Errorf("reviewer env leaked %q\noutput:\n%s", bad, res.FinalText)
		}
	}
}

func TestBuildReviewerCommandArgsModelProfileAndResume(t *testing.T) {
	t.Parallel()

	freshCodex := buildReviewerCommandArgs(&reviewerRunOptions{
		Reviewer:        store.ReviewerCodex,
		Binary:          "codex",
		Model:           reviewwf.ModelCodexAstra,
		EnableSubagents: true,
		CodexProfile:    reviewwf.CodexProfileUltra,
		WorkDir:         "/work/codex",
		Prompt:          "review",
	})
	for _, want := range []string{"-m", reviewwf.ModelCodexAstra, "--subagents", "-p", reviewwf.CodexProfileUltra, "-C", "/work/codex"} {
		if !slices.Contains(freshCodex, want) {
			t.Fatalf("fresh codex args missing %q: %v", want, freshCodex)
		}
	}

	resumeCodex := buildReviewerCommandArgs(&reviewerRunOptions{
		Reviewer:        store.ReviewerCodex,
		Binary:          "codex",
		Model:           reviewwf.ModelCodexAstra,
		EnableSubagents: true,
		CodexProfile:    reviewwf.CodexProfileUltra,
		WorkDir:         "/work/codex",
		ResumeSessionID: "thread-1",
		Prompt:          "followup",
	})
	if !slices.Contains(resumeCodex, "-m") || !slices.Contains(resumeCodex, reviewwf.ModelCodexAstra) {
		t.Fatalf("resume codex args missing -m %s: %v", reviewwf.ModelCodexAstra, resumeCodex)
	}
	for _, forbidden := range []string{"-p", "--subagents", "-C"} {
		if slices.Contains(resumeCodex, forbidden) {
			t.Fatalf("resume codex args must not contain %q: %v", forbidden, resumeCodex)
		}
	}

	agyArgs := buildReviewerCommandArgs(&reviewerRunOptions{
		Reviewer: store.ReviewerAgy,
		Binary:   "agy",
		Model:    reviewwf.ModelGeminiNeonHigh,
		RefDir:   "/ref",
		Prompt:   "plan",
	})
	if !slices.Contains(agyArgs, "--model") || !slices.Contains(agyArgs, reviewwf.ModelGeminiNeonHigh) {
		t.Fatalf("agy args missing --model %s: %v", reviewwf.ModelGeminiNeonHigh, agyArgs)
	}
}

func TestEnsureCodexEffortProfile(t *testing.T) {
	t.Parallel()
	codexHome := filepath.Join(t.TempDir(), "codex-home")

	if _, err := ensureCodexEffortProfile("", "ultra"); err == nil {
		t.Fatal("expected error for empty codex home")
	}
	if _, err := ensureCodexEffortProfile(codexHome, "../bad"); err == nil {
		t.Fatal("expected error for invalid reasoning effort")
	}

	profile, err := ensureCodexEffortProfile(codexHome, " ULTRA ")
	if err != nil {
		t.Fatalf("ensureCodexEffortProfile: %v", err)
	}
	if profile != reviewwf.CodexProfileUltra {
		t.Fatalf("profile = %q, want %q", profile, reviewwf.CodexProfileUltra)
	}
	target := filepath.Join(codexHome, profile+".config.toml")
	raw, err := os.ReadFile(target)
	if err != nil {
		t.Fatalf("read profile: %v", err)
	}
	if string(raw) != "model_reasoning_effort = \"ultra\"\n" {
		t.Fatalf("unexpected profile content: %q", string(raw))
	}
	info, statErr := os.Stat(target)
	if statErr != nil {
		t.Fatalf("stat profile: %v", statErr)
	}
	if runtime.GOOS != "windows" && info.Mode().Perm() != 0o600 {
		t.Fatalf("unexpected profile mode: %v", info.Mode().Perm())
	}
	// Second call is idempotent.
	if again, err := ensureCodexEffortProfile(codexHome, "ultra"); err != nil || again != profile {
		t.Fatalf("second ensureCodexEffortProfile = (%q, %v)", again, err)
	}
}

func TestNodeWorkspaceIsolationAndSnapshotMarker(t *testing.T) {
	t.Parallel()

	workRoot := t.TempDir()
	var (
		seenSkills       [][]string
		seenFilterSkills []bool
		designDocText    = "Design v1"
	)
	apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		getAuditContext: func(_ context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
			seenSkills = append(seenSkills, slices.Clone(req.GetSkillNames()))
			seenFilterSkills = append(seenFilterSkills, req.GetFilterSkills())
			return &pb.GetReviewAuditContextResponse{
				ReviewDetail: &pb.ReviewAuditDetailPayload{
					Review: &pb.Review{
						Id:          "rev_marker",
						Project:     "krakozhia",
						Title:       "Marker test",
						Branch:      "feat/marker",
						BaseRef:     "main",
						DesignDocMd: designDocText,
						Status:      pb.ReviewStatus_REVIEW_STATUS_OPEN,
					},
					Revision: &pb.ReviewRevision{ReviewId: "rev_marker", Revision: 1},
					Files: []*pb.ReviewFile{
						{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AddedLines: 2, AfterContent: "package main\nfunc main() {}\n"},
					},
				},
			}, nil
		},
	})

	ws1, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, nil, workspaceRequest{
		auditID:      "aud_m1",
		reviewer:     store.ReviewerAgy,
		nodeKey:      "agy:correctness-security",
		lens:         reviewwf.LensCorrectnessSecurity,
		filterSkills: true,
		skillNames:   []string{"code-security"},
		reviewID:     "rev_marker",
		revision:     1,
		mode:         store.AuditModeFull,
	})
	if err != nil {
		t.Fatalf("ws1: %v", err)
	}
	t.Cleanup(func() { _ = ws1.Close() })

	manifestPath := filepath.Join(ws1.refDir, "review", "manifest.md")
	markerPath := filepath.Join(ws1.refDir, ".snapshot-complete-aud_m1")
	if _, err := os.Stat(markerPath); err != nil {
		t.Fatalf("expected snapshot marker %s: %v", markerPath, err)
	}
	if err := os.Chmod(manifestPath, 0o600); err != nil {
		t.Fatalf("chmod manifest: %v", err)
	}
	if err := os.WriteFile(manifestPath, []byte("sentinel"), 0o400); err != nil {
		t.Fatalf("write sentinel manifest: %v", err)
	}

	designDocText = "Design v2"
	ws2, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, workRoot, nil, nil, nil, workspaceRequest{
		auditID:      "aud_m1",
		reviewer:     store.ReviewerAgy,
		nodeKey:      "agy:standards-simplification",
		lens:         reviewwf.LensStandardsSimplification,
		filterSkills: true,
		skillNames:   nil,
		reviewID:     "rev_marker",
		revision:     1,
		mode:         store.AuditModeFull,
	})
	if err != nil {
		t.Fatalf("ws2: %v", err)
	}
	t.Cleanup(func() { _ = ws2.Close() })

	if ws1.workDir == ws2.workDir || ws1.hostSkillsPath == ws2.hostSkillsPath {
		t.Fatalf("expected isolated node dirs: ws1=%s ws2=%s", ws1.workDir, ws2.workDir)
	}
	raw, err := os.ReadFile(manifestPath)
	if err != nil || string(raw) != "sentinel" {
		t.Fatalf("second node overwrote snapshot manifest: got=%q err=%v", string(raw), err)
	}
	docRaw, err := os.ReadFile(filepath.Join(ws2.refDir, "review", "DESIGN_DOC.md"))
	if err != nil || strings.TrimSpace(string(docRaw)) != "Design v2" {
		t.Fatalf("expected DESIGN_DOC.md refreshed to v2 on second node, got=%q err=%v", string(docRaw), err)
	}
	catalogRaw, err := os.ReadFile(ws2.hostSkillsPath)
	if err != nil || !strings.Contains(string(catalogRaw), "references/") {
		t.Fatalf("expected default review catalog intro on second node, got=%q err=%v", string(catalogRaw), err)
	}
	if len(seenSkills) != 2 || !slices.Equal(seenSkills[0], []string{"code-security"}) || len(seenSkills[1]) != 0 {
		t.Fatalf("unexpected skillNames sent to GetReviewAuditContext: %+v", seenSkills)
	}
	if !slices.Equal(seenFilterSkills, []bool{true, true}) {
		t.Fatalf("unexpected filter_skills flags: %+v", seenFilterSkills)
	}
}

func TestPlanAuditAndSynthesizeAuditActivities(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("shell stub runs on unix")
	}
	tmpDir := t.TempDir()
	argsLog := filepath.Join(tmpDir, "args.log")
	planJSON := `{"type":"result","session_id":"plan-s1","response":"{\"summary\":\"ok\",\"selected\":[{\"lens\":\"correctness-security\",\"node_key\":\"agy:correctness-security\",\"focus_bullets\":[\"check auth\"],\"target_bundles\":[\"B1\"],\"assigned_skills\":[]}],\"skipped\":[{\"lens\":\"infra-ops\",\"node_key\":\"agy:infra-ops\",\"reason\":\"no infra\"}]}"}`
	synthJSON := `{"type":"result","session_id":"synth-s1","response":"{\"summary_md\":\"Merged 1\",\"clusters\":[{\"canonical_finding_id\":1,\"duplicate_ids\":[2],\"found_by_nodes\":[\"codex:full\",\"agy:correctness-security\"]}],\"dismissals\":[{\"finding_id\":3,\"reason\":\"missing\"}]}"}`

	bin := filepath.Join(tmpDir, "fake-agy")
	script := "#!/bin/sh\n" +
		"printf '%s\\n' \"$*\" >> " + argsLog + "\n" +
		"case \"$*\" in\n" +
		"  *gemini-4-neon-high*) printf '%s\\n' '" + planJSON + "' ;;\n" +
		"  *) printf '%s\\n' '" + synthJSON + "' ;;\n" +
		"esac\n"
	if err := os.WriteFile(bin, []byte(script), 0o700); err != nil {
		t.Fatalf("write fake-agy: %v", err)
	}

	var recordedPhases []pb.ReviewAuditPromptPhase
	apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
			return &pb.GetReviewAuditContextResponse{
				ReviewDetail: &pb.ReviewAuditDetailPayload{
					Review:   &pb.Review{Id: "rev_ps", Project: "krakozhia", Title: "Plan synth", Branch: "feat/ps", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
					Revision: &pb.ReviewRevision{ReviewId: "rev_ps", Revision: 1},
					Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AddedLines: 5, AfterContent: "package main\n"}},
				},
			}, nil
		},
		getAudit: func(_ context.Context, _ *pb.GetReviewAuditRequest) (*pb.GetReviewAuditResponse, error) {
			return &pb.GetReviewAuditResponse{
				Audit: &pb.ReviewAuditDetail{
					Audit: &pb.ReviewAudit{Id: "aud_ps", ReviewId: "rev_ps", Revision: 1, Mode: pb.AuditMode_AUDIT_MODE_FULL},
					Findings: []*pb.ReviewFinding{
						{Id: 1, Reviewer: "codex", NodeKey: "codex:full", Severity: pb.FindingSeverity_FINDING_SEVERITY_HIGH, Title: "Bug", BodyMd: "desc"},
						{Id: 2, Reviewer: "agy", NodeKey: "agy:correctness-security", Severity: pb.FindingSeverity_FINDING_SEVERITY_HIGH, Title: "Dup", BodyMd: "desc"},
						{Id: 3, Reviewer: "agy", NodeKey: "agy:correctness-security", Severity: pb.FindingSeverity_FINDING_SEVERITY_LOW, Title: "Noise", BodyMd: "desc"},
					},
				},
			}, nil
		},
		recordAuditPrompt: func(_ context.Context, req *pb.RecordReviewAuditPromptRequest) (*pb.RecordReviewAuditPromptResponse, error) {
			recordedPhases = append(recordedPhases, req.GetPhase())
			return &pb.RecordReviewAuditPromptResponse{Id: 1, Attempt: 1}, nil
		},
		updateRunStatus: func(_ context.Context, _ *pb.UpdateReviewAuditRunStatusRequest) (*pb.UpdateReviewAuditRunStatusResponse, error) {
			return &pb.UpdateReviewAuditRunStatusResponse{Run: &pb.ReviewAuditRun{}}, nil
		},
	})

	acts := &reviewWorkerActivities{
		client:       apiClient,
		cfg:          &Config{WorkRoot: filepath.Join(tmpDir, "work"), AgyMode: DefaultAgyMode},
		resolvedBins: map[string]string{store.ReviewerAgy: bin},
	}

	planRes, err := acts.PlanAudit(t.Context(), reviewwf.PlanAuditTaskInput{
		ReviewID:        "rev_ps",
		AuditID:         "aud_ps",
		Revision:        1,
		Mode:            reviewwf.AuditModeFull,
		Model:           reviewwf.ModelGeminiNeonHigh,
		ReasoningEffort: reviewwf.EffortHigh,
		Gate: reviewwf.AuditGateResult{
			NonDocFiles:  3,
			ChangedLines: 100,
			Bundles:      []reviewwf.AuditBundleSummary{{ID: "B1", Name: "root", Files: []string{"main.go"}}},
		},
	})
	if err != nil {
		t.Fatalf("PlanAudit: %v", err)
	}
	if planRes.SessionID != "plan-s1" || len(planRes.Plan.Selected) != 1 || planRes.Plan.Selected[0].Lens != reviewwf.LensCorrectnessSecurity {
		t.Fatalf("unexpected planRes: %+v", planRes)
	}

	synthRes, err := acts.SynthesizeAudit(t.Context(), reviewwf.SynthesizeAuditTaskInput{
		ReviewID:        "rev_ps",
		AuditID:         "aud_ps",
		Revision:        1,
		Mode:            reviewwf.AuditModeFull,
		Model:           reviewwf.ModelGeminiHeliumMedium,
		ReasoningEffort: reviewwf.EffortMedium,
	})
	if err != nil {
		t.Fatalf("SynthesizeAudit: %v", err)
	}
	if synthRes.SessionID != "synth-s1" || len(synthRes.Clusters) != 1 || len(synthRes.Dismissals) != 1 || synthRes.FailedMessage != "" {
		t.Fatalf("unexpected synthRes: %+v", synthRes)
	}

	if !slices.Equal(recordedPhases, []pb.ReviewAuditPromptPhase{
		pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_PLANNER,
		pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_SYNTHESIZER,
	}) {
		t.Fatalf("recordedPhases = %v, want [PLANNER SYNTHESIZER]", recordedPhases)
	}
	loggedArgs, _ := os.ReadFile(argsLog)
	if !strings.Contains(string(loggedArgs), "--model "+reviewwf.ModelGeminiNeonHigh) ||
		!strings.Contains(string(loggedArgs), "--model "+reviewwf.ModelGeminiHeliumMedium) {
		t.Fatalf("expected --model flags in fake-agy invocations:\n%s", string(loggedArgs))
	}
}

func TestResolveFreshCodexProfileAndValidateConfigAndSynthesisIDs(t *testing.T) {
	t.Parallel()
	codexHome := filepath.Join(t.TempDir(), "codex-home")

	// Must create the profile file even when fallbackProfile is already set (fresh-session fallback bug #1306).
	prof, err := resolveFreshCodexProfile(store.ReviewerCodex, "codex", codexHome, reviewwf.EffortUltra, reviewwf.CodexProfileUltra)
	if err != nil || prof != reviewwf.CodexProfileUltra {
		t.Fatalf("resolveFreshCodexProfile = (%q, %v)", prof, err)
	}
	if _, err := os.Stat(filepath.Join(codexHome, reviewwf.CodexProfileUltra+".config.toml")); err != nil {
		t.Fatalf("expected profile file created on disk: %v", err)
	}
	if _, err := resolveFreshCodexProfile(store.ReviewerCodex, "codex", codexHome, "../bad", ""); err == nil {
		t.Fatal("expected invalid effort error")
	}

	if _, err := validateConfig(&Config{TemporalAddress: "127.0.0.1:7233", DisableWorkflowWorker: false}); !errors.Is(err, store.ErrInvalidInput) || !strings.Contains(err.Error(), "--workflow-worker=false") {
		t.Fatalf("expected errServerWorkflowWorkerRequired citing --workflow-worker=false, got %v", err)
	}

	valid := map[int64]struct{}{1: {}, 2: {}}
	if err := validateSynthesisFindingIDs(&reviewwf.SynthesizeAuditResult{
		Clusters: []reviewwf.SynthesisCluster{{CanonicalFindingID: 1, DuplicateIDs: []int64{2}}},
	}, valid); err != nil {
		t.Fatalf("unexpected error for valid synthesis IDs: %v", err)
	}
	if err := validateSynthesisFindingIDs(&reviewwf.SynthesizeAuditResult{
		Clusters: []reviewwf.SynthesisCluster{{CanonicalFindingID: 99}},
	}, valid); err == nil {
		t.Fatal("expected error for unknown canonical finding ID")
	}
	if err := validateSynthesisFindingIDs(&reviewwf.SynthesizeAuditResult{
		Dismissals: []reviewwf.SynthesisDismissal{{FindingID: 42, Reason: "x"}},
	}, valid); err == nil {
		t.Fatal("expected error for unknown dismissal finding ID")
	}
}

func TestMaterializeWorkspaceFilterSkillsExcludesHostSkills(t *testing.T) {
	t.Parallel()

	tmpDir := t.TempDir()
	extraSkillDir := filepath.Join(tmpDir, "host-skills")
	unrelatedDir := filepath.Join(extraSkillDir, "unrelated-host-skill")
	if err := os.MkdirAll(unrelatedDir, 0o700); err != nil {
		t.Fatalf("mkdir unrelated host skill: %v", err)
	}
	if err := os.WriteFile(filepath.Join(unrelatedDir, "SKILL.md"), []byte("---\nname: unrelated-host-skill\ndescription: Host only.\n---\n# Unrelated\n"), 0o600); err != nil {
		t.Fatalf("write unrelated host skill: %v", err)
	}

	mainBytes := []byte("---\nname: code-security\ndescription: Security rules.\n---\n# Code Security\n")
	files := []store.ReviewSkillFile{
		{SkillName: "code-security", RelPath: "SKILL.md", Content: mainBytes, SHA256: store.SHA256Hex(mainBytes)},
	}
	hash := store.ComputeReviewSkillContentHash(files, "")
	apiClient := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		getAuditContext: func(_ context.Context, _ *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
			return &pb.GetReviewAuditContextResponse{
				ReviewDetail: &pb.ReviewAuditDetailPayload{
					Review:   &pb.Review{Id: "rev_filter", Project: "krakozhia", Title: "Filter", Branch: "feat/filter", BaseRef: "main", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN},
					Revision: &pb.ReviewRevision{ReviewId: "rev_filter", Revision: 1},
					Files:    []*pb.ReviewFile{{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", AfterContent: "package main\n"}},
				},
				ReviewSkills: []*pb.ReviewSkill{{Name: "code-security", Description: "Security rules.", ContentHash: hash, Enabled: true}},
			}, nil
		},
		getSkill: func(_ context.Context, _ *pb.GetReviewSkillRequest) (*pb.GetReviewSkillResponse, error) {
			return &pb.GetReviewSkillResponse{
				Skill: &pb.ReviewSkill{Name: "code-security", Description: "Security rules.", ContentHash: hash, Enabled: true},
				Files: []*pb.ReviewSkillFile{{RelPath: "SKILL.md", Content: mainBytes, Sha256: files[0].SHA256}},
			}, nil
		},
	})

	cases := []struct {
		name         string
		nodeKey      string
		lens         string
		filterSkills bool
		skillNames   []string
		wantHost     bool
	}{
		{
			name:         "filter_skills_true",
			nodeKey:      "agy:correctness-security",
			lens:         reviewwf.LensCorrectnessSecurity,
			filterSkills: true,
			skillNames:   []string{"code-security"},
			wantHost:     false,
		},
		{
			name:         "filter_skills_false",
			nodeKey:      store.ReviewerCodex,
			filterSkills: false,
			wantHost:     true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ws, _, err := materializeReviewAuditNodeWorkspace(t.Context(), apiClient, filepath.Join(tmpDir, tc.name), nil, nil, []string{extraSkillDir}, workspaceRequest{
				reviewer:     store.ReviewerAgy,
				nodeKey:      tc.nodeKey,
				lens:         tc.lens,
				filterSkills: tc.filterSkills,
				skillNames:   tc.skillNames,
				reviewID:     "rev_filter",
				revision:     1,
				mode:         store.AuditModeFull,
			})
			if err != nil {
				t.Fatalf("materializeReviewAuditNodeWorkspace: %v", err)
			}
			t.Cleanup(func() { _ = ws.Close() })

			catalogRaw, err := os.ReadFile(ws.hostSkillsPath)
			if err != nil {
				t.Fatalf("read HOST_SKILLS.md: %v", err)
			}
			catalog := string(catalogRaw)
			if !strings.Contains(catalog, "`code-security`") {
				t.Fatalf("expected code-security in HOST_SKILLS.md:\n%s", catalog)
			}
			if gotHost := strings.Contains(catalog, "`unrelated-host-skill`"); gotHost != tc.wantHost {
				t.Fatalf("HOST_SKILLS.md contains unrelated-host-skill=%t, want %t:\n%s", gotHost, tc.wantHost, catalog)
			}
			if gotDir := slices.Contains(ws.skillDirs, extraSkillDir); gotDir != tc.wantHost {
				t.Fatalf("skillDirs contains %q=%t, want %t (dirs=%v)", extraSkillDir, gotDir, tc.wantHost, ws.skillDirs)
			}
			_, statErr := os.Lstat(filepath.Join(ws.workDir, ".agents", "skills", "unrelated-host-skill"))
			if gotLink := statErr == nil; gotLink != tc.wantHost {
				t.Fatalf(".agents/skills/unrelated-host-skill exists=%t, want %t (err=%v)", gotLink, tc.wantHost, statErr)
			}
		})
	}
}
