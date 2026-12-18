package grpcserver

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"math"
	"net"
	"os"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/encoding/gzip"
	healthpb "google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"
	"google.golang.org/grpc/test/bufconn"
	"google.golang.org/protobuf/types/known/timestamppb"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/inference"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const testGRPCToken = "test-grpc-token"

type grpcTestEnv struct {
	srv     *server.Server
	grpcSrv *Server
	conn    *grpc.ClientConn
	ops     pb.OpsServiceClient
	kb      pb.KnowledgeServiceClient
	reviews pb.ReviewServiceClient
	tuts    pb.TutorialServiceClient
	health  healthpb.HealthClient
}

type stubInference struct {
	healthErr error
	vec       []float32
}

func (s *stubInference) Health(context.Context) error { return s.healthErr }

func (s *stubInference) EmbedQuery(_ context.Context, _ string) ([]float32, error) {
	return s.defaultVec(), nil
}

func (s *stubInference) EmbedDocument(_ context.Context, _ string) ([]float32, error) {
	return s.defaultVec(), nil
}

func (s *stubInference) EmbedDocuments(_ context.Context, texts []string) ([][]float32, error) {
	out := make([][]float32, len(texts))
	for i := range texts {
		out[i] = s.defaultVec()
	}
	return out, nil
}

func (s *stubInference) ChatJSON(context.Context, string, string, int) (string, error) {
	return `{}`, nil
}

func (s *stubInference) Rerank(_ context.Context, _ string, docs []string) ([]inference.RerankResult, error) {
	out := make([]inference.RerankResult, 0, len(docs))
	for i := range docs {
		out = append(out, inference.RerankResult{Index: i, Score: float64(len(docs) - i)})
	}
	return out, nil
}

func (s *stubInference) defaultVec() []float32 {
	if len(s.vec) > 0 {
		return s.vec
	}
	vec := make([]float32, 1024)
	vec[0] = 1
	return vec
}

func newGRPCTestEnv(t *testing.T, cfg server.Config, token string) *grpcTestEnv {
	t.Helper()

	lis := bufconn.Listen(1 << 20)
	if cfg.Version == "" {
		cfg.Version = "test-v1"
	}
	srv := server.New(cfg)
	grpcSrv := New(Config{
		Server: srv,
		Token:  token,
	})

	serveDone := make(chan error, 1)
	go func() {
		serveDone <- grpcSrv.Serve(lis)
	}()

	conn, err := grpc.NewClient(
		"passthrough:///bufnet",
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return lis.DialContext(ctx)
		}),
		grpc.WithTransportCredentials(insecure.NewCredentials()),
	)
	if err != nil {
		grpcSrv.Shutdown(context.WithoutCancel(t.Context()))
		srv.Close()
		t.Fatalf("grpc.NewClient: %v", err)
	}

	t.Cleanup(func() {
		_ = conn.Close()
		shutCtx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 5*time.Second)
		defer cancel()
		grpcSrv.Shutdown(shutCtx)
		srv.Close()
		if serveErr := <-serveDone; serveErr != nil && !errors.Is(serveErr, grpc.ErrServerStopped) {
			t.Errorf("grpc Serve error: %v", serveErr)
		}
	})

	return &grpcTestEnv{
		srv:     srv,
		grpcSrv: grpcSrv,
		conn:    conn,
		ops:     pb.NewOpsServiceClient(conn),
		kb:      pb.NewKnowledgeServiceClient(conn),
		reviews: pb.NewReviewServiceClient(conn),
		tuts:    pb.NewTutorialServiceClient(conn),
		health:  healthpb.NewHealthClient(conn),
	}
}

func authedCtx(ctx context.Context, token string) context.Context {
	return metadata.NewOutgoingContext(ctx, metadata.Pairs("authorization", "Bearer "+token))
}

func openGRPCTestStore(t *testing.T) *store.Store {
	t.Helper()

	dsn := os.Getenv("KRAKOZHIA_TEST_DSN")
	if dsn == "" {
		t.Skip("KRAKOZHIA_TEST_DSN is not set")
	}

	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()

	var raw [6]byte
	if _, err := rand.Read(raw[:]); err != nil {
		t.Fatalf("rand: %v", err)
	}
	schema := "krakozhia_grpc_" + hex.EncodeToString(raw[:])

	adminStore, err := store.Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		adminStore.Close()
		t.Fatalf("create schema: %v", err)
	}
	t.Cleanup(func() {
		cleanCtx, cleanCancel := context.WithTimeout(context.WithoutCancel(t.Context()), 15*time.Second)
		defer cleanCancel()
		_ = adminStore.Exec(cleanCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
	})

	st, err := store.OpenWithSearchPath(ctx, dsn, schema+",public")
	if err != nil {
		t.Fatalf("OpenWithSearchPath: %v", err)
	}
	t.Cleanup(st.Close)

	if err := st.Migrate(ctx); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	return st
}

func TestAuthUnaryAndStream(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name        string
		serverToken string
		authHeader  string
		sendHeader  bool
		wantCode    codes.Code
	}{
		{
			name:        "missing metadata returns Unauthenticated",
			serverToken: testGRPCToken,
			wantCode:    codes.Unauthenticated,
		},
		{
			name:        "wrong auth scheme returns Unauthenticated",
			serverToken: testGRPCToken,
			authHeader:  "Basic dXNlcjpwYXNz",
			sendHeader:  true,
			wantCode:    codes.Unauthenticated,
		},
		{
			name:        "empty bearer token returns Unauthenticated",
			serverToken: testGRPCToken,
			authHeader:  "Bearer   ",
			sendHeader:  true,
			wantCode:    codes.Unauthenticated,
		},
		{
			name:        "wrong bearer token returns Unauthenticated",
			serverToken: testGRPCToken,
			authHeader:  "Bearer wrong-secret",
			sendHeader:  true,
			wantCode:    codes.Unauthenticated,
		},
		{
			name:        "empty server token rejects valid header",
			serverToken: "",
			authHeader:  "Bearer " + testGRPCToken,
			sendHeader:  true,
			wantCode:    codes.Unauthenticated,
		},
		{
			name:        "valid Bearer token passes",
			serverToken: testGRPCToken,
			authHeader:  "Bearer " + testGRPCToken,
			sendHeader:  true,
			wantCode:    codes.OK,
		},
		{
			name:        "case-insensitive bearer scheme passes",
			serverToken: testGRPCToken,
			authHeader:  "bearer " + testGRPCToken,
			sendHeader:  true,
			wantCode:    codes.OK,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			env := newGRPCTestEnv(t, server.Config{}, tc.serverToken)
			ctx := t.Context()
			if tc.sendHeader {
				ctx = metadata.NewOutgoingContext(ctx, metadata.Pairs("authorization", tc.authHeader))
			}

			_, unaryErr := env.ops.GetMeta(ctx, &pb.GetMetaRequest{})
			if gotCode := status.Code(unaryErr); gotCode != tc.wantCode {
				t.Fatalf("unary GetMeta code = %s (%v), want %s", gotCode, unaryErr, tc.wantCode)
			}

			// WatchReviewEvents passes auth cleanly and then rejects missing role with InvalidArgument before touching the store.
			stream, streamErr := env.reviews.WatchReviewEvents(ctx, &pb.WatchReviewEventsRequest{ReviewId: "rev_1"})
			if streamErr != nil {
				t.Fatalf("WatchReviewEvents open stream: %v", streamErr)
			}
			_, recvErr := stream.Recv()
			wantStreamCode := tc.wantCode
			if tc.wantCode == codes.OK {
				wantStreamCode = codes.InvalidArgument
			}
			if gotCode := status.Code(recvErr); gotCode != wantStreamCode {
				t.Fatalf("stream WatchReviewEvents code = %s (%v), want %s", gotCode, recvErr, wantStreamCode)
			}
		})
	}
}

func TestHealthUnauthenticatedAndShutdown(t *testing.T) {
	t.Parallel()

	env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)
	ctx := t.Context()

	serviceCases := []struct {
		name    string
		service string
	}{
		{name: "overall server health", service: ""},
		{name: "OpsService", service: pb.OpsService_ServiceDesc.ServiceName},
		{name: "KnowledgeService", service: pb.KnowledgeService_ServiceDesc.ServiceName},
		{name: "ReviewService", service: pb.ReviewService_ServiceDesc.ServiceName},
		{name: "TutorialService", service: pb.TutorialService_ServiceDesc.ServiceName},
	}

	for _, tc := range serviceCases {
		resp, err := env.health.Check(ctx, &healthpb.HealthCheckRequest{Service: tc.service})
		if err != nil {
			t.Fatalf("Check(%q): %v", tc.name, err)
		}
		if resp.GetStatus() != healthpb.HealthCheckResponse_SERVING {
			t.Fatalf("Check(%q) = %s, want SERVING", tc.name, resp.GetStatus())
		}
	}

	watchCtx, cancelWatch := context.WithCancel(ctx)
	defer cancelWatch()

	watch, err := env.health.Watch(watchCtx, &healthpb.HealthCheckRequest{Service: ""})
	if err != nil {
		t.Fatalf("Health.Watch: %v", err)
	}
	first, err := watch.Recv()
	if err != nil {
		t.Fatalf("Health.Watch initial Recv: %v", err)
	}
	if first.GetStatus() != healthpb.HealthCheckResponse_SERVING {
		t.Fatalf("initial watch status = %s, want SERVING", first.GetStatus())
	}

	shutDone := make(chan struct{})
	go func() {
		defer close(shutDone)
		shutCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer cancel()
		env.grpcSrv.Shutdown(shutCtx)
	}()

	second, err := watch.Recv()
	if err != nil {
		t.Fatalf("Health.Watch shutdown Recv: %v", err)
	}
	if second.GetStatus() != healthpb.HealthCheckResponse_NOT_SERVING {
		t.Fatalf("shutdown watch status = %s, want NOT_SERVING", second.GetStatus())
	}
	cancelWatch()

	select {
	case <-shutDone:
	case <-time.After(3 * time.Second):
		t.Fatal("Shutdown did not finish promptly after watch canceled")
	}
}

func TestGzipCompressionRoundTrip(t *testing.T) {
	t.Parallel()

	env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	resp, err := env.ops.GetPrompts(ctx, &pb.GetPromptsRequest{}, grpc.UseCompressor(gzip.Name))
	if err != nil {
		t.Fatalf("GetPrompts with gzip: %v", err)
	}
	if len(resp.GetTemplates()) == 0 {
		t.Fatal("expected non-empty prompt templates")
	}
}

func TestGRPCErrorMapping(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name         string
		err          error
		conflictCode codes.Code
		wantCode     codes.Code
		wantFindings int
	}{
		{
			name:     "nil error returns nil",
			err:      nil,
			wantCode: codes.OK,
		},
		{
			name:     "existing grpc status passes through",
			err:      status.Error(codes.PermissionDenied, "denied"),
			wantCode: codes.PermissionDenied,
		},
		{
			name:         "secret findings map to InvalidArgument with detail",
			err:          &secrets.FindingsError{Findings: []secrets.Finding{{Line: 12, Rule: "aws-access-key"}}},
			wantCode:     codes.InvalidArgument,
			wantFindings: 1,
		},
		{
			name:     "learning conflict maps to AlreadyExists",
			err:      &store.LearningConflictError{Reason: "protected_status", Existing: store.Learning{ID: "rule-1", Status: store.LearningStatusRejected}},
			wantCode: codes.AlreadyExists,
		},
		{
			name:     "branch sync 400 maps to InvalidArgument",
			err:      &githubsync.BranchSyncError{StatusCode: 400, Message: "bad ref"},
			wantCode: codes.InvalidArgument,
		},
		{
			name:     "branch sync 422 maps to InvalidArgument",
			err:      &githubsync.BranchSyncError{StatusCode: 422, Message: "unprocess"},
			wantCode: codes.InvalidArgument,
		},
		{
			name:     "branch sync 401 maps to Unauthenticated",
			err:      &githubsync.BranchSyncError{StatusCode: 401, Message: "unauth"},
			wantCode: codes.Unauthenticated,
		},
		{
			name:     "branch sync 403 maps to PermissionDenied",
			err:      &githubsync.BranchSyncError{StatusCode: 403, Message: "forbidden"},
			wantCode: codes.PermissionDenied,
		},
		{
			name:     "branch sync 404 maps to NotFound",
			err:      &githubsync.BranchSyncError{StatusCode: 404, Message: "missing"},
			wantCode: codes.NotFound,
		},
		{
			name:     "branch sync 409 maps to FailedPrecondition",
			err:      &githubsync.BranchSyncError{StatusCode: 409, Message: "conflict"},
			wantCode: codes.FailedPrecondition,
		},
		{
			name:     "branch sync 413 maps to ResourceExhausted",
			err:      &githubsync.BranchSyncError{StatusCode: 413, Message: "too big"},
			wantCode: codes.ResourceExhausted,
		},
		{
			name:     "branch sync 502 maps to Unavailable",
			err:      &githubsync.BranchSyncError{StatusCode: 502, Message: "bad gateway"},
			wantCode: codes.Unavailable,
		},
		{
			name:     "branch sync 503 maps to Unavailable",
			err:      &githubsync.BranchSyncError{StatusCode: 503, Message: "down"},
			wantCode: codes.Unavailable,
		},
		{
			name:     "branch sync 500 falls back to Internal",
			err:      &githubsync.BranchSyncError{StatusCode: 500, Message: "boom"},
			wantCode: codes.Internal,
		},
		{
			name:     "httpx BadRequestError maps to InvalidArgument",
			err:      httpx.BadRequestError{Msg: "bad input"},
			wantCode: codes.InvalidArgument,
		},
		{
			name:     "httpx PayloadTooLargeError maps to ResourceExhausted",
			err:      httpx.PayloadTooLargeError{Msg: "too large"},
			wantCode: codes.ResourceExhausted,
		},
		{
			name:     "httpx ServiceUnavailableError maps to Unavailable",
			err:      httpx.ServiceUnavailableError{Msg: "offline"},
			wantCode: codes.Unavailable,
		},
		{
			name:     "context Canceled maps to Canceled",
			err:      context.Canceled,
			wantCode: codes.Canceled,
		},
		{
			name:     "context DeadlineExceeded maps to DeadlineExceeded",
			err:      context.DeadlineExceeded,
			wantCode: codes.DeadlineExceeded,
		},
		{
			name:     "store ErrInvalidInput maps to InvalidArgument",
			err:      fmt.Errorf("wrap: %w", store.ErrInvalidInput),
			wantCode: codes.InvalidArgument,
		},
		{
			name:     "store ErrNotFound maps to NotFound",
			err:      fmt.Errorf("wrap: %w", store.ErrNotFound),
			wantCode: codes.NotFound,
		},
		{
			name:     "store ErrConflict defaults to FailedPrecondition",
			err:      fmt.Errorf("wrap: %w", store.ErrConflict),
			wantCode: codes.FailedPrecondition,
		},
		{
			name:         "store ErrConflict supports AlreadyExists override",
			err:          fmt.Errorf("wrap: %w", store.ErrConflict),
			conflictCode: codes.AlreadyExists,
			wantCode:     codes.AlreadyExists,
		},
		{
			name:     "unknown error maps to Internal",
			err:      errors.New("unexpected failure"),
			wantCode: codes.Internal,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			mapped := toGRPCError(tc.err)
			if tc.conflictCode != 0 {
				mapped = toGRPCErrorWithConflict(tc.err, tc.conflictCode)
			}
			if tc.wantCode == codes.OK {
				if mapped != nil {
					t.Fatalf("got %v, want nil", mapped)
				}
				return
			}
			st, ok := status.FromError(mapped)
			if !ok {
				t.Fatalf("expected gRPC status error, got %v", mapped)
			}
			if st.Code() != tc.wantCode {
				t.Fatalf("code = %s (%v), want %s", st.Code(), mapped, tc.wantCode)
			}
			if tc.wantFindings > 0 {
				details := st.Details()
				if len(details) != 1 {
					t.Fatalf("len(details) = %d, want 1", len(details))
				}
				fd, ok := details[0].(*pb.SecretFindingsDetail)
				if !ok || len(fd.GetFindings()) != tc.wantFindings {
					t.Fatalf("unexpected details payload: %#v", details[0])
				}
				if fd.GetFindings()[0].GetLine() != 12 || fd.GetFindings()[0].GetRule() != "aws-access-key" {
					t.Fatalf("unexpected finding: %+v", fd.GetFindings()[0])
				}
			}
		})
	}
}

func TestClampInt32AndTimestamps(t *testing.T) {
	t.Parallel()

	clampCases := []struct {
		name string
		in   int
		want int32
	}{
		{name: "zero", in: 0, want: 0},
		{name: "max int32 exact", in: math.MaxInt32, want: math.MaxInt32},
		{name: "min int32 exact", in: math.MinInt32, want: math.MinInt32},
		{name: "overflow clamps to max int32", in: math.MaxInt32 + 123, want: math.MaxInt32},
		{name: "underflow clamps to min int32", in: math.MinInt32 - 123, want: math.MinInt32},
	}

	for _, tc := range clampCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := clampInt32(tc.in); got != tc.want {
				t.Fatalf("clampInt32(%d) = %d, want %d", tc.in, got, tc.want)
			}
		})
	}

	if got := toTimestamp(time.Time{}); got != nil {
		t.Fatalf("zero time -> %v, want nil", got)
	}
	if got := toTimestampPtr(nil); got != nil {
		t.Fatalf("nil time ptr -> %v, want nil", got)
	}
	if got := fromTimestampPtr(nil); got != nil {
		t.Fatalf("nil timestamp -> %v, want nil", got)
	}
	ts := timestamppb.New(time.Date(2026, 12, 18, 12, 0, 0, 0, time.UTC))
	roundTrip := fromTimestampPtr(ts)
	if roundTrip == nil || !roundTrip.Equal(ts.AsTime()) {
		t.Fatalf("fromTimestampPtr = %v, want %v", roundTrip, ts.AsTime())
	}
}

func TestEnumConversionsAndInvalidRejections(t *testing.T) {
	t.Parallel()

	t.Run("search form", func(t *testing.T) {
		t.Parallel()
		if got, err := searchFormFromProto(pb.SearchForm_SEARCH_FORM_UNSPECIFIED); err != nil || got != store.FormHybrid {
			t.Fatalf("UNSPECIFIED -> (%q, %v), want %q", got, err, store.FormHybrid)
		}
		if got, err := searchFormFromProto(pb.SearchForm_SEARCH_FORM_VECTOR); err != nil || got != store.FormVector {
			t.Fatalf("VECTOR -> (%q, %v)", got, err)
		}
		if got, err := searchFormFromProto(pb.SearchForm_SEARCH_FORM_TEXT); err != nil || got != store.FormText {
			t.Fatalf("TEXT -> (%q, %v)", got, err)
		}
		if _, err := searchFormFromProto(pb.SearchForm(99)); !errors.Is(err, store.ErrInvalidInput) {
			t.Fatalf("invalid search form err = %v, want ErrInvalidInput", err)
		}
	})

	t.Run("job status", func(t *testing.T) {
		t.Parallel()
		for _, raw := range []string{"pending", "running", "done", "failed"} {
			got, err := jobStatusFromProto(jobStatusToProto(raw))
			if err != nil || got != raw {
				t.Fatalf("job status round-trip %q -> (%q, %v)", raw, got, err)
			}
		}
		if _, err := jobStatusFromProto(pb.JobStatus(99)); !errors.Is(err, store.ErrInvalidInput) {
			t.Fatalf("invalid job status err = %v", err)
		}
	})

	t.Run("learning enums", func(t *testing.T) {
		t.Parallel()
		for _, cat := range []string{"style", "discussion", "workflow", "engineering", "communication"} {
			got, err := learningCategoryFromProto(learningCategoryToProto(cat))
			if err != nil || got != cat {
				t.Fatalf("category round-trip %q -> (%q, %v)", cat, got, err)
			}
		}
		if _, err := learningCategoryFromProto(pb.LearningCategory(99)); !errors.Is(err, store.ErrInvalidInput) {
			t.Fatalf("invalid category err = %v", err)
		}
		for _, st := range []store.LearningStatus{
			store.LearningStatusActive,
			store.LearningStatusCandidate,
			store.LearningStatusPromoted,
			store.LearningStatusArchived,
			store.LearningStatusRejected,
		} {
			got, err := learningStatusFromProto(learningStatusToProto(st))
			if err != nil || got != st {
				t.Fatalf("status round-trip %q -> (%q, %v)", st, got, err)
			}
		}
		if _, err := learningStatusFromProto(pb.LearningStatus(99)); !errors.Is(err, store.ErrInvalidInput) {
			t.Fatalf("invalid status err = %v", err)
		}
	})

	t.Run("review and finding enums", func(t *testing.T) {
		t.Parallel()
		for _, st := range []string{
			store.ReviewStatusDraft,
			store.ReviewStatusOpen,
			store.ReviewStatusChangesRequested,
			store.ReviewStatusApproved,
			store.ReviewStatusArchived,
		} {
			got, err := reviewStatusFromProto(reviewStatusToProto(st))
			if err != nil || got != st {
				t.Fatalf("review status %q -> (%q, %v)", st, got, err)
			}
		}
		for _, cat := range []string{
			store.FindingCategoryBug,
			store.FindingCategorySecurity,
			store.FindingCategoryConcurrency,
			store.FindingCategoryDataLoss,
			store.FindingCategoryStandards,
			store.FindingCategorySpec,
			store.FindingCategoryTest,
			store.FindingCategoryPerformance,
			store.FindingCategorySimplification,
			store.FindingCategoryDeadTest,
			store.FindingCategoryOther,
		} {
			got, err := findingCategoryFromProto(findingCategoryToProto(cat))
			if err != nil || got != cat {
				t.Fatalf("finding category %q -> (%q, %v)", cat, got, err)
			}
		}
		for _, stance := range []string{
			store.FindingStanceChallenge,
			store.FindingStanceQuestion,
			store.FindingStanceMaintained,
			store.FindingStanceRevised,
			store.FindingStanceWithdrawn,
			store.FindingStanceFailed,
		} {
			got, err := findingStanceFromProto(findingStanceToProto(stance))
			if err != nil || got != stance {
				t.Fatalf("finding stance %q -> (%q, %v)", stance, got, err)
			}
		}
		for _, dec := range []string{store.FindingHumanPending, store.FindingHumanApproved, store.FindingHumanRejected} {
			got, err := findingFixDecisionFromProto(findingFixDecisionToProto(dec))
			if err != nil || got != dec {
				t.Fatalf("finding decision %q -> (%q, %v)", dec, got, err)
			}
		}
		if _, err := reviewStatusFromProto(pb.ReviewStatus(99)); !errors.Is(err, store.ErrInvalidInput) {
			t.Fatalf("invalid review status err = %v", err)
		}
		if _, err := findingCategoryFromProto(pb.FindingCategory(99)); !errors.Is(err, store.ErrInvalidInput) {
			t.Fatalf("invalid finding category err = %v", err)
		}
	})

	t.Run("tutorial and reembed enums", func(t *testing.T) {
		t.Parallel()
		for _, st := range []string{
			store.TutorialStatusRequested,
			store.TutorialStatusGenerating,
			store.TutorialStatusReady,
			store.TutorialStatusFailed,
			store.TutorialStatusCancelled,
		} {
			got, err := tutorialStatusFromProto(tutorialStatusToProto(st))
			if err != nil || got != st {
				t.Fatalf("tutorial status %q -> (%q, %v)", st, got, err)
			}
		}
		if _, err := tutorialStatusFromProto(pb.TutorialStatus(99)); !errors.Is(err, store.ErrInvalidInput) {
			t.Fatalf("invalid tutorial status err = %v", err)
		}
		for _, tgt := range []api.ReembedTarget{
			api.ReembedTargetChunks,
			api.ReembedTargetNotes,
			api.ReembedTargetGitHub,
			api.ReembedTargetLearnings,
			api.ReembedTargetResources,
		} {
			got, err := reembedTargetFromProto(reembedTargetToProto(tgt))
			if err != nil || got != tgt {
				t.Fatalf("reembed target %q -> (%q, %v)", tgt, got, err)
			}
		}
		if _, err := reembedTargetFromProto(pb.ReembedTarget(99)); !errors.Is(err, store.ErrInvalidInput) {
			t.Fatalf("invalid reembed target err = %v", err)
		}
	})
}
