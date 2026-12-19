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
	"strings"
	"sync"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	healthpb "google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/stats"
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
	grpcSrv   *Server
	ops       pb.OpsServiceClient
	workspace pb.WorkspaceServiceClient
	kb        pb.KnowledgeServiceClient
	reviews   pb.ReviewServiceClient
	tuts      pb.TutorialServiceClient
	health    healthpb.HealthClient
}

type stubInference struct {
	healthErr    error
	vec          []float32
	chatJSONResp string
	embedFn      func(string) []float32
}

func (s *stubInference) Health(context.Context) error { return s.healthErr }

func (s *stubInference) EmbedQuery(_ context.Context, text string) ([]float32, error) {
	if s.embedFn != nil {
		return s.embedFn(text), nil
	}
	return s.defaultVec(), nil
}

func (s *stubInference) EmbedDocument(_ context.Context, text string) ([]float32, error) {
	if s.embedFn != nil {
		return s.embedFn(text), nil
	}
	return s.defaultVec(), nil
}

func (s *stubInference) EmbedDocuments(_ context.Context, texts []string) ([][]float32, error) {
	out := make([][]float32, len(texts))
	for i, text := range texts {
		if s.embedFn != nil {
			out[i] = s.embedFn(text)
		} else {
			out[i] = s.defaultVec()
		}
	}
	return out, nil
}

func (s *stubInference) ChatJSON(context.Context, string, string, int) (string, error) {
	if s.chatJSONResp != "" {
		return s.chatJSONResp, nil
	}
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
		grpcSrv:   grpcSrv,
		ops:       pb.NewOpsServiceClient(conn),
		workspace: pb.NewWorkspaceServiceClient(conn),
		kb:        pb.NewKnowledgeServiceClient(conn),
		reviews:   pb.NewReviewServiceClient(conn),
		tuts:      pb.NewTutorialServiceClient(conn),
		health:    healthpb.NewHealthClient(conn),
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

type gzipStatsRecorder struct {
	mu          sync.Mutex
	inHeaders   []*stats.InHeader
	outHeaders  []*stats.OutHeader
	inPayloads  []*stats.InPayload
	outPayloads []*stats.OutPayload
}

func (r *gzipStatsRecorder) TagRPC(ctx context.Context, _ *stats.RPCTagInfo) context.Context {
	return ctx
}

func (r *gzipStatsRecorder) HandleRPC(_ context.Context, s stats.RPCStats) {
	r.mu.Lock()
	defer r.mu.Unlock()
	switch v := s.(type) {
	case *stats.InHeader:
		r.inHeaders = append(r.inHeaders, v)
	case *stats.OutHeader:
		r.outHeaders = append(r.outHeaders, v)
	case *stats.InPayload:
		r.inPayloads = append(r.inPayloads, v)
	case *stats.OutPayload:
		r.outPayloads = append(r.outPayloads, v)
	}
}

func (r *gzipStatsRecorder) TagConn(ctx context.Context, _ *stats.ConnTagInfo) context.Context {
	return ctx
}

func (r *gzipStatsRecorder) HandleConn(context.Context, stats.ConnStats) {}

func TestGzipCompressionRoundTrip(t *testing.T) {
	t.Parallel()

	lis := bufconn.Listen(1 << 20)
	srv := server.New(server.Config{Version: "test-v1"})
	grpcSrv := New(Config{Server: srv, Token: testGRPCToken})
	serveDone := make(chan error, 1)
	go func() { serveDone <- grpcSrv.Serve(lis) }()

	recorder := &gzipStatsRecorder{}
	conn, err := grpc.NewClient(
		"passthrough:///bufnet",
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return lis.DialContext(ctx)
		}),
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithStatsHandler(recorder),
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

	ops := pb.NewOpsServiceClient(conn)
	ctx := authedCtx(t.Context(), testGRPCToken)

	resp, err := ops.GetPrompts(ctx, &pb.GetPromptsRequest{}, grpc.UseCompressor("gzip"))
	if err != nil {
		t.Fatalf("GetPrompts with gzip: %v", err)
	}
	if len(resp.GetTemplates()) == 0 {
		t.Fatal("expected non-empty prompt templates")
	}

	// Send a large repetitive request payload so request compression shrinks wire bytes and reaches handler.
	_, listErr := ops.ListJobs(ctx, &pb.ListJobsRequest{
		Project: strings.Repeat("krakozhia-", 40),
	}, grpc.UseCompressor("gzip"))
	if status.Code(listErr) != codes.Unavailable {
		t.Fatalf("ListJobs gzip code = %s (%v), want Unavailable", status.Code(listErr), listErr)
	}

	recorder.mu.Lock()
	defer recorder.mu.Unlock()
	if len(recorder.outHeaders) < 2 || recorder.outHeaders[0].Compression != "gzip" || recorder.outHeaders[1].Compression != "gzip" {
		t.Fatalf("expected gzip OutHeaders, got %+v", recorder.outHeaders)
	}
	if len(recorder.inHeaders) == 0 || recorder.inHeaders[0].Compression != "gzip" {
		t.Fatalf("expected gzip InHeader, got %+v", recorder.inHeaders)
	}
	if len(recorder.inPayloads) == 0 || recorder.inPayloads[0].CompressedLength <= 0 || recorder.inPayloads[0].CompressedLength >= recorder.inPayloads[0].Length {
		t.Fatalf("expected compressed response payload, got %+v", recorder.inPayloads)
	}
	if len(recorder.outPayloads) < 2 || recorder.outPayloads[1].CompressedLength <= 0 || recorder.outPayloads[1].CompressedLength >= recorder.outPayloads[1].Length {
		t.Fatalf("expected compressed ListJobs request payload, got %+v", recorder.outPayloads)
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
		cases := []struct {
			name    string
			in      pb.SearchForm
			want    string
			wantErr bool
		}{
			{name: "unspecified", in: pb.SearchForm_SEARCH_FORM_UNSPECIFIED, want: store.FormHybrid},
			{name: "hybrid", in: pb.SearchForm_SEARCH_FORM_HYBRID, want: store.FormHybrid},
			{name: "vector", in: pb.SearchForm_SEARCH_FORM_VECTOR, want: store.FormVector},
			{name: "text", in: pb.SearchForm_SEARCH_FORM_TEXT, want: store.FormText},
			{name: "invalid", in: pb.SearchForm(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := searchFormFromProto(tc.in)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.want {
				t.Fatalf("%s got (%q, %v), want %q", tc.name, got, err, tc.want)
			}
		}
	})

	t.Run("record kind", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name    string
			in      pb.RecordKind
			want    string
			wantErr bool
		}{
			{name: "unspecified", in: pb.RecordKind_RECORD_KIND_UNSPECIFIED, want: ""},
			{name: "doc", in: pb.RecordKind_RECORD_KIND_DOC, want: "doc"},
			{name: "note", in: pb.RecordKind_RECORD_KIND_NOTE, want: "note"},
			{name: "github", in: pb.RecordKind_RECORD_KIND_GITHUB, want: "github"},
			{name: "learning", in: pb.RecordKind_RECORD_KIND_LEARNING, want: "learning"},
			{name: "resource", in: pb.RecordKind_RECORD_KIND_RESOURCE, want: "resource"},
			{name: "invalid", in: pb.RecordKind(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := recordKindFromProto(tc.in)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.want {
				t.Fatalf("%s got (%q, %v), want %q", tc.name, got, err, tc.want)
			}
		}
	})

	t.Run("job status", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.JobStatus
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.JobStatus_JOB_STATUS_UNSPECIFIED, domainVal: ""},
			{name: "pending", protoVal: pb.JobStatus_JOB_STATUS_PENDING, domainVal: "pending"},
			{name: "running", protoVal: pb.JobStatus_JOB_STATUS_RUNNING, domainVal: "running"},
			{name: "done", protoVal: pb.JobStatus_JOB_STATUS_DONE, domainVal: "done"},
			{name: "failed", protoVal: pb.JobStatus_JOB_STATUS_FAILED, domainVal: "failed"},
			{name: "invalid", protoVal: pb.JobStatus(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := jobStatusFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s from err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := jobStatusToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("comment author", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name string
			raw  string
			want pb.CommentAuthor
		}{
			{name: "unknown", raw: "other", want: pb.CommentAuthor_COMMENT_AUTHOR_UNSPECIFIED},
			{name: "human", raw: store.CommentAuthorHuman, want: pb.CommentAuthor_COMMENT_AUTHOR_HUMAN},
			{name: "agent", raw: store.CommentAuthorAgent, want: pb.CommentAuthor_COMMENT_AUTHOR_AGENT},
		}
		for _, tc := range cases {
			if got := commentAuthorToProto(tc.raw); got != tc.want {
				t.Fatalf("%s got %v, want %v", tc.name, got, tc.want)
			}
		}
	})

	t.Run("comment status", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.CommentStatus
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.CommentStatus_COMMENT_STATUS_UNSPECIFIED, domainVal: ""},
			{name: "open", protoVal: pb.CommentStatus_COMMENT_STATUS_OPEN, domainVal: store.CommentStatusOpen},
			{name: "addressed", protoVal: pb.CommentStatus_COMMENT_STATUS_ADDRESSED, domainVal: store.CommentStatusAddressed},
			{name: "resolved", protoVal: pb.CommentStatus_COMMENT_STATUS_RESOLVED, domainVal: store.CommentStatusResolved},
			{name: "invalid", protoVal: pb.CommentStatus(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := commentStatusFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := commentStatusToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("comment side", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.CommentSide
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.CommentSide_COMMENT_SIDE_UNSPECIFIED, domainVal: ""},
			{name: "after", protoVal: pb.CommentSide_COMMENT_SIDE_AFTER, domainVal: store.SideAfter},
			{name: "before", protoVal: pb.CommentSide_COMMENT_SIDE_BEFORE, domainVal: store.SideBefore},
			{name: "general", protoVal: pb.CommentSide_COMMENT_SIDE_GENERAL, domainVal: store.SideGeneral},
			{name: "file", protoVal: pb.CommentSide_COMMENT_SIDE_FILE, domainVal: store.SideFile},
			{name: "invalid", protoVal: pb.CommentSide(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := commentSideFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := commentSideToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("file change type", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.FileChangeType
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.FileChangeType_FILE_CHANGE_TYPE_UNSPECIFIED, domainVal: ""},
			{name: "added", protoVal: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, domainVal: store.FileChangeAdded},
			{name: "modified", protoVal: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, domainVal: store.FileChangeModified},
			{name: "deleted", protoVal: pb.FileChangeType_FILE_CHANGE_TYPE_DELETED, domainVal: store.FileChangeDeleted},
			{name: "renamed", protoVal: pb.FileChangeType_FILE_CHANGE_TYPE_RENAMED, domainVal: store.FileChangeRenamed},
			{name: "context", protoVal: pb.FileChangeType_FILE_CHANGE_TYPE_CONTEXT, domainVal: store.FileChangeContext},
			{name: "invalid", protoVal: pb.FileChangeType(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := fileChangeTypeFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := fileChangeTypeToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("benchmark status", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.BenchmarkStatus
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.BenchmarkStatus_BENCHMARK_STATUS_UNSPECIFIED, domainVal: ""},
			{name: "baseline", protoVal: pb.BenchmarkStatus_BENCHMARK_STATUS_BASELINE, domainVal: "baseline"},
			{name: "kept", protoVal: pb.BenchmarkStatus_BENCHMARK_STATUS_KEPT, domainVal: "kept"},
			{name: "reverted", protoVal: pb.BenchmarkStatus_BENCHMARK_STATUS_REVERTED, domainVal: "reverted"},
			{name: "info", protoVal: pb.BenchmarkStatus_BENCHMARK_STATUS_INFO, domainVal: "info"},
			{name: "invalid", protoVal: pb.BenchmarkStatus(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := benchmarkStatusFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := benchmarkStatusToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("learning category", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.LearningCategory
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.LearningCategory_LEARNING_CATEGORY_UNSPECIFIED, domainVal: ""},
			{name: "style", protoVal: pb.LearningCategory_LEARNING_CATEGORY_STYLE, domainVal: "style"},
			{name: "discussion", protoVal: pb.LearningCategory_LEARNING_CATEGORY_DISCUSSION, domainVal: "discussion"},
			{name: "workflow", protoVal: pb.LearningCategory_LEARNING_CATEGORY_WORKFLOW, domainVal: "workflow"},
			{name: "engineering", protoVal: pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING, domainVal: "engineering"},
			{name: "communication", protoVal: pb.LearningCategory_LEARNING_CATEGORY_COMMUNICATION, domainVal: "communication"},
			{name: "invalid", protoVal: pb.LearningCategory(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := learningCategoryFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := learningCategoryToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("learning status", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.LearningStatus
			domainVal store.LearningStatus
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.LearningStatus_LEARNING_STATUS_UNSPECIFIED, domainVal: ""},
			{name: "active", protoVal: pb.LearningStatus_LEARNING_STATUS_ACTIVE, domainVal: store.LearningStatusActive},
			{name: "candidate", protoVal: pb.LearningStatus_LEARNING_STATUS_CANDIDATE, domainVal: store.LearningStatusCandidate},
			{name: "promoted", protoVal: pb.LearningStatus_LEARNING_STATUS_PROMOTED, domainVal: store.LearningStatusPromoted},
			{name: "archived", protoVal: pb.LearningStatus_LEARNING_STATUS_ARCHIVED, domainVal: store.LearningStatusArchived},
			{name: "rejected", protoVal: pb.LearningStatus_LEARNING_STATUS_REJECTED, domainVal: store.LearningStatusRejected},
			{name: "invalid", protoVal: pb.LearningStatus(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := learningStatusFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := learningStatusToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("reembed target", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.ReembedTarget
			domainVal api.ReembedTarget
			toProto   pb.ReembedTarget
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.ReembedTarget_REEMBED_TARGET_UNSPECIFIED, domainVal: "", toProto: pb.ReembedTarget_REEMBED_TARGET_UNSPECIFIED},
			{name: "all", protoVal: pb.ReembedTarget_REEMBED_TARGET_ALL, domainVal: "", toProto: pb.ReembedTarget_REEMBED_TARGET_UNSPECIFIED},
			{name: "chunks", protoVal: pb.ReembedTarget_REEMBED_TARGET_CHUNKS, domainVal: api.ReembedTargetChunks, toProto: pb.ReembedTarget_REEMBED_TARGET_CHUNKS},
			{name: "notes", protoVal: pb.ReembedTarget_REEMBED_TARGET_NOTES, domainVal: api.ReembedTargetNotes, toProto: pb.ReembedTarget_REEMBED_TARGET_NOTES},
			{name: "github", protoVal: pb.ReembedTarget_REEMBED_TARGET_GITHUB, domainVal: api.ReembedTargetGitHub, toProto: pb.ReembedTarget_REEMBED_TARGET_GITHUB},
			{name: "learnings", protoVal: pb.ReembedTarget_REEMBED_TARGET_LEARNINGS, domainVal: api.ReembedTargetLearnings, toProto: pb.ReembedTarget_REEMBED_TARGET_LEARNINGS},
			{name: "resources", protoVal: pb.ReembedTarget_REEMBED_TARGET_RESOURCES, domainVal: api.ReembedTargetResources, toProto: pb.ReembedTarget_REEMBED_TARGET_RESOURCES},
			{name: "invalid", protoVal: pb.ReembedTarget(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := reembedTargetFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := reembedTargetToProto(tc.domainVal); gotProto != tc.toProto {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.toProto)
			}
		}
	})

	t.Run("review status", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.ReviewStatus
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.ReviewStatus_REVIEW_STATUS_UNSPECIFIED, domainVal: ""},
			{name: "draft", protoVal: pb.ReviewStatus_REVIEW_STATUS_DRAFT, domainVal: store.ReviewStatusDraft},
			{name: "open", protoVal: pb.ReviewStatus_REVIEW_STATUS_OPEN, domainVal: store.ReviewStatusOpen},
			{name: "changes_requested", protoVal: pb.ReviewStatus_REVIEW_STATUS_CHANGES_REQUESTED, domainVal: store.ReviewStatusChangesRequested},
			{name: "approved", protoVal: pb.ReviewStatus_REVIEW_STATUS_APPROVED, domainVal: store.ReviewStatusApproved},
			{name: "archived", protoVal: pb.ReviewStatus_REVIEW_STATUS_ARCHIVED, domainVal: store.ReviewStatusArchived},
			{name: "invalid", protoVal: pb.ReviewStatus(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := reviewStatusFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := reviewStatusToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("revision status", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name string
			raw  string
			want pb.RevisionStatus
		}{
			{name: "unknown", raw: "other", want: pb.RevisionStatus_REVISION_STATUS_UNSPECIFIED},
			{name: "draft", raw: store.RevisionStatusDraft, want: pb.RevisionStatus_REVISION_STATUS_DRAFT},
			{name: "ready", raw: store.RevisionStatusReady, want: pb.RevisionStatus_REVISION_STATUS_READY},
		}
		for _, tc := range cases {
			if got := revisionStatusToProto(tc.raw); got != tc.want {
				t.Fatalf("%s got %v, want %v", tc.name, got, tc.want)
			}
		}
	})

	t.Run("snapshot origin", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.SnapshotOrigin
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_UNSPECIFIED, domainVal: ""},
			{name: "commit", protoVal: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT, domainVal: store.SnapshotOriginCommit},
			{name: "working_tree", protoVal: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE, domainVal: store.SnapshotOriginWorkingTree},
			{name: "invalid", protoVal: pb.SnapshotOrigin(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := snapshotOriginFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := snapshotOriginToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("audit mode", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.AuditMode
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.AuditMode_AUDIT_MODE_UNSPECIFIED, domainVal: ""},
			{name: "full", protoVal: pb.AuditMode_AUDIT_MODE_FULL, domainVal: store.AuditModeFull},
			{name: "delta", protoVal: pb.AuditMode_AUDIT_MODE_DELTA, domainVal: store.AuditModeDelta},
			{name: "invalid", protoVal: pb.AuditMode(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := auditModeFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := auditModeToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("audit status", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name string
			raw  string
			want pb.AuditStatus
		}{
			{name: "unknown", raw: "other", want: pb.AuditStatus_AUDIT_STATUS_UNSPECIFIED},
			{name: "queued", raw: store.AuditStatusQueued, want: pb.AuditStatus_AUDIT_STATUS_QUEUED},
			{name: "reviewing", raw: store.AuditStatusReviewing, want: pb.AuditStatus_AUDIT_STATUS_REVIEWING},
			{name: "awaiting_triage", raw: store.AuditStatusAwaitingTriage, want: pb.AuditStatus_AUDIT_STATUS_AWAITING_TRIAGE},
			{name: "rebuttal_running", raw: store.AuditStatusRebuttalRunning, want: pb.AuditStatus_AUDIT_STATUS_REBUTTAL_RUNNING},
			{name: "awaiting_human", raw: store.AuditStatusAwaitingHuman, want: pb.AuditStatus_AUDIT_STATUS_AWAITING_HUMAN},
			{name: "fixes_approved", raw: store.AuditStatusFixesApproved, want: pb.AuditStatus_AUDIT_STATUS_FIXES_APPROVED},
			{name: "completed", raw: store.AuditStatusCompleted, want: pb.AuditStatus_AUDIT_STATUS_COMPLETED},
			{name: "failed", raw: store.AuditStatusFailed, want: pb.AuditStatus_AUDIT_STATUS_FAILED},
			{name: "cancelled", raw: store.AuditStatusCancelled, want: pb.AuditStatus_AUDIT_STATUS_CANCELLED},
		}
		for _, tc := range cases {
			if got := auditStatusToProto(tc.raw); got != tc.want {
				t.Fatalf("%s got %v, want %v", tc.name, got, tc.want)
			}
		}
	})

	t.Run("audit run status", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.AuditRunStatus
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.AuditRunStatus_AUDIT_RUN_STATUS_UNSPECIFIED, domainVal: ""},
			{name: "queued", protoVal: pb.AuditRunStatus_AUDIT_RUN_STATUS_QUEUED, domainVal: store.AuditRunStatusQueued},
			{name: "running", protoVal: pb.AuditRunStatus_AUDIT_RUN_STATUS_RUNNING, domainVal: store.AuditRunStatusRunning},
			{name: "completed", protoVal: pb.AuditRunStatus_AUDIT_RUN_STATUS_COMPLETED, domainVal: store.AuditRunStatusCompleted},
			{name: "failed", protoVal: pb.AuditRunStatus_AUDIT_RUN_STATUS_FAILED, domainVal: store.AuditRunStatusFailed},
			{name: "cancelled", protoVal: pb.AuditRunStatus_AUDIT_RUN_STATUS_CANCELLED, domainVal: store.AuditRunStatusCancelled},
			{name: "invalid", protoVal: pb.AuditRunStatus(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := auditRunStatusFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := auditRunStatusToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("finding severity", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.FindingSeverity
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.FindingSeverity_FINDING_SEVERITY_UNSPECIFIED, domainVal: ""},
			{name: "critical", protoVal: pb.FindingSeverity_FINDING_SEVERITY_CRITICAL, domainVal: store.FindingSeverityCritical},
			{name: "high", protoVal: pb.FindingSeverity_FINDING_SEVERITY_HIGH, domainVal: store.FindingSeverityHigh},
			{name: "medium", protoVal: pb.FindingSeverity_FINDING_SEVERITY_MEDIUM, domainVal: store.FindingSeverityMedium},
			{name: "low", protoVal: pb.FindingSeverity_FINDING_SEVERITY_LOW, domainVal: store.FindingSeverityLow},
			{name: "invalid", protoVal: pb.FindingSeverity(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := findingSeverityFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := findingSeverityToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("finding likelihood", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.FindingLikelihood
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.FindingLikelihood_FINDING_LIKELIHOOD_UNSPECIFIED, domainVal: ""},
			{name: "high", protoVal: pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH, domainVal: store.FindingLikelihoodHigh},
			{name: "medium", protoVal: pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM, domainVal: store.FindingLikelihoodMedium},
			{name: "low", protoVal: pb.FindingLikelihood_FINDING_LIKELIHOOD_LOW, domainVal: store.FindingLikelihoodLow},
			{name: "invalid", protoVal: pb.FindingLikelihood(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := findingLikelihoodFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := findingLikelihoodToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("finding category", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.FindingCategory
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.FindingCategory_FINDING_CATEGORY_UNSPECIFIED, domainVal: ""},
			{name: "bug", protoVal: pb.FindingCategory_FINDING_CATEGORY_BUG, domainVal: store.FindingCategoryBug},
			{name: "security", protoVal: pb.FindingCategory_FINDING_CATEGORY_SECURITY, domainVal: store.FindingCategorySecurity},
			{name: "concurrency", protoVal: pb.FindingCategory_FINDING_CATEGORY_CONCURRENCY, domainVal: store.FindingCategoryConcurrency},
			{name: "data_loss", protoVal: pb.FindingCategory_FINDING_CATEGORY_DATA_LOSS, domainVal: store.FindingCategoryDataLoss},
			{name: "standards", protoVal: pb.FindingCategory_FINDING_CATEGORY_STANDARDS, domainVal: store.FindingCategoryStandards},
			{name: "spec", protoVal: pb.FindingCategory_FINDING_CATEGORY_SPEC, domainVal: store.FindingCategorySpec},
			{name: "test", protoVal: pb.FindingCategory_FINDING_CATEGORY_TEST, domainVal: store.FindingCategoryTest},
			{name: "performance", protoVal: pb.FindingCategory_FINDING_CATEGORY_PERFORMANCE, domainVal: store.FindingCategoryPerformance},
			{name: "simplification", protoVal: pb.FindingCategory_FINDING_CATEGORY_SIMPLIFICATION, domainVal: store.FindingCategorySimplification},
			{name: "dead_test", protoVal: pb.FindingCategory_FINDING_CATEGORY_DEAD_TEST, domainVal: store.FindingCategoryDeadTest},
			{name: "other", protoVal: pb.FindingCategory_FINDING_CATEGORY_OTHER, domainVal: store.FindingCategoryOther},
			{name: "invalid", protoVal: pb.FindingCategory(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := findingCategoryFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := findingCategoryToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("finding triage status", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name string
			raw  string
			want pb.FindingTriageStatus
		}{
			{name: "unknown", raw: "other", want: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_UNSPECIFIED},
			{name: "pending", raw: store.FindingTriagePending, want: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_PENDING},
			{name: "confirmed", raw: store.FindingTriageConfirmed, want: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_CONFIRMED},
			{name: "disputed", raw: store.FindingTriageDisputed, want: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_DISPUTED},
			{name: "dismissed", raw: store.FindingTriageDismissed, want: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_DISMISSED},
		}
		for _, tc := range cases {
			if got := findingTriageStatusToProto(tc.raw); got != tc.want {
				t.Fatalf("%s got %v, want %v", tc.name, got, tc.want)
			}
		}
	})

	t.Run("finding fix decision", func(t *testing.T) {
		t.Parallel()
		cases := []struct {
			name      string
			protoVal  pb.FindingFixDecision
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.FindingFixDecision_FINDING_FIX_DECISION_UNSPECIFIED, domainVal: ""},
			{name: "pending", protoVal: pb.FindingFixDecision_FINDING_FIX_DECISION_PENDING, domainVal: store.FindingHumanPending},
			{name: "approved", protoVal: pb.FindingFixDecision_FINDING_FIX_DECISION_APPROVED, domainVal: store.FindingHumanApproved},
			{name: "rejected", protoVal: pb.FindingFixDecision_FINDING_FIX_DECISION_REJECTED, domainVal: store.FindingHumanRejected},
			{name: "invalid", protoVal: pb.FindingFixDecision(99), wantErr: true},
		}
		for _, tc := range cases {
			got, err := findingFixDecisionFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := findingFixDecisionToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("finding message author and stance", func(t *testing.T) {
		t.Parallel()
		authorCases := []struct {
			name string
			raw  string
			want pb.FindingMessageAuthor
		}{
			{name: "unknown", raw: "other", want: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_UNSPECIFIED},
			{name: "main_agent", raw: store.FindingMessageAuthorMainAgent, want: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_MAIN_AGENT},
			{name: "human", raw: store.FindingMessageAuthorHuman, want: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_HUMAN},
			{name: "reviewer", raw: store.FindingMessageAuthorReviewer, want: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_REVIEWER},
		}
		for _, tc := range authorCases {
			if got := findingMessageAuthorToProto(tc.raw); got != tc.want {
				t.Fatalf("%s author got %v, want %v", tc.name, got, tc.want)
			}
		}

		stanceCases := []struct {
			name      string
			protoVal  pb.FindingStance
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.FindingStance_FINDING_STANCE_UNSPECIFIED, domainVal: ""},
			{name: "challenge", protoVal: pb.FindingStance_FINDING_STANCE_CHALLENGE, domainVal: store.FindingStanceChallenge},
			{name: "question", protoVal: pb.FindingStance_FINDING_STANCE_QUESTION, domainVal: store.FindingStanceQuestion},
			{name: "maintained", protoVal: pb.FindingStance_FINDING_STANCE_MAINTAINED, domainVal: store.FindingStanceMaintained},
			{name: "revised", protoVal: pb.FindingStance_FINDING_STANCE_REVISED, domainVal: store.FindingStanceRevised},
			{name: "withdrawn", protoVal: pb.FindingStance_FINDING_STANCE_WITHDRAWN, domainVal: store.FindingStanceWithdrawn},
			{name: "failed", protoVal: pb.FindingStance_FINDING_STANCE_FAILED, domainVal: store.FindingStanceFailed},
			{name: "invalid", protoVal: pb.FindingStance(99), wantErr: true},
		}
		for _, tc := range stanceCases {
			got, err := findingStanceFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s stance err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s stance from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := findingStanceToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s stance to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}
	})

	t.Run("presence, tutorial, and callout enums", func(t *testing.T) {
		t.Parallel()
		tutCases := []struct {
			name      string
			protoVal  pb.TutorialStatus
			domainVal string
			wantErr   bool
		}{
			{name: "unspecified", protoVal: pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED, domainVal: ""},
			{name: "requested", protoVal: pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED, domainVal: store.TutorialStatusRequested},
			{name: "generating", protoVal: pb.TutorialStatus_TUTORIAL_STATUS_GENERATING, domainVal: store.TutorialStatusGenerating},
			{name: "ready", protoVal: pb.TutorialStatus_TUTORIAL_STATUS_READY, domainVal: store.TutorialStatusReady},
			{name: "failed", protoVal: pb.TutorialStatus_TUTORIAL_STATUS_FAILED, domainVal: store.TutorialStatusFailed},
			{name: "cancelled", protoVal: pb.TutorialStatus_TUTORIAL_STATUS_CANCELLED, domainVal: store.TutorialStatusCancelled},
			{name: "invalid", protoVal: pb.TutorialStatus(99), wantErr: true},
		}
		for _, tc := range tutCases {
			got, err := tutorialStatusFromProto(tc.protoVal)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("%s err = %v, want ErrInvalidInput", tc.name, err)
				}
				continue
			}
			if err != nil || got != tc.domainVal {
				t.Fatalf("%s from = (%q, %v), want %q", tc.name, got, err, tc.domainVal)
			}
			if gotProto := tutorialStatusToProto(tc.domainVal); gotProto != tc.protoVal {
				t.Fatalf("%s to = %v, want %v", tc.name, gotProto, tc.protoVal)
			}
		}

		agentPresenceCases := []struct {
			name string
			in   string
			want pb.AgentPresenceStatus
		}{
			{name: "listening", in: api.AgentStatusListening, want: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_LISTENING},
			{name: "replying", in: api.AgentStatusReplying, want: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_REPLYING},
			{name: "offline", in: api.AgentStatusOffline, want: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_OFFLINE},
			{name: "unknown", in: "other", want: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_UNSPECIFIED},
		}
		for _, tc := range agentPresenceCases {
			if got := agentPresenceToProto(tc.in); got != tc.want {
				t.Fatalf("agentPresenceToProto(%q) = %v, want %v", tc.in, got, tc.want)
			}
		}

		workerPresenceCases := []struct {
			name string
			in   string
			want pb.WorkerPresenceStatus
		}{
			{name: "online", in: api.WorkerStatusOnline, want: pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_ONLINE},
			{name: "replying", in: api.WorkerStatusReplying, want: pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_REPLYING},
			{name: "offline", in: api.WorkerStatusOffline, want: pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_OFFLINE},
			{name: "unknown", in: "other", want: pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_UNSPECIFIED},
		}
		for _, tc := range workerPresenceCases {
			if got := workerPresenceToProto(tc.in); got != tc.want {
				t.Fatalf("workerPresenceToProto(%q) = %v, want %v", tc.in, got, tc.want)
			}
		}

		noteCategoryCases := []struct {
			name string
			in   string
			want pb.TutorialNoteCategory
		}{
			{name: "why", in: store.TutorialNoteCategoryWhy, want: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_WHY},
			{name: "invariant", in: store.TutorialNoteCategoryInvariant, want: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_INVARIANT},
			{name: "gotcha", in: store.TutorialNoteCategoryGotcha, want: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_GOTCHA},
			{name: "skip_risk", in: store.TutorialNoteCategorySkipRisk, want: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_SKIP_RISK},
			{name: "unknown", in: "other", want: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_UNSPECIFIED},
		}
		for _, tc := range noteCategoryCases {
			if got := tutorialNoteCategoryToProto(tc.in); got != tc.want {
				t.Fatalf("tutorialNoteCategoryToProto(%q) = %v, want %v", tc.in, got, tc.want)
			}
		}

		visualKindCases := []struct {
			name string
			in   string
			want pb.TutorialVisualKind
		}{
			{name: "diagram", in: store.TutorialVisualKindDiagram, want: pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_DIAGRAM},
			{name: "comparison", in: store.TutorialVisualKindComparison, want: pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_COMPARISON},
			{name: "explorer", in: store.TutorialVisualKindExplorer, want: pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_EXPLORER},
			{name: "unknown", in: "other", want: pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_UNSPECIFIED},
		}
		for _, tc := range visualKindCases {
			if got := tutorialVisualKindToProto(tc.in); got != tc.want {
				t.Fatalf("tutorialVisualKindToProto(%q) = %v, want %v", tc.in, got, tc.want)
			}
		}

		explorerModeCases := []struct {
			name string
			in   string
			want pb.TutorialExplorerMode
		}{
			{name: "layout", in: store.TutorialExplorerModeLayout, want: pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_LAYOUT},
			{name: "matrix", in: store.TutorialExplorerModeMatrix, want: pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_MATRIX},
			{name: "presets", in: store.TutorialExplorerModePresets, want: pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_PRESETS},
			{name: "unknown", in: "other", want: pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_UNSPECIFIED},
		}
		for _, tc := range explorerModeCases {
			if got := tutorialExplorerModeToProto(tc.in); got != tc.want {
				t.Fatalf("tutorialExplorerModeToProto(%q) = %v, want %v", tc.in, got, tc.want)
			}
		}

		calloutKindCases := []struct {
			name string
			in   string
			want pb.TutorialCalloutKind
		}{
			{name: "breaks_if_skipped", in: store.TutorialCalloutKindBreaksIfSkipped, want: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_BREAKS_IF_SKIPPED},
			{name: "invariant", in: store.TutorialCalloutKindInvariant, want: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_INVARIANT},
			{name: "gotcha", in: store.TutorialCalloutKindGotcha, want: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_GOTCHA},
			{name: "tip", in: store.TutorialCalloutKindTip, want: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_TIP},
			{name: "unknown", in: "other", want: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_UNSPECIFIED},
		}
		for _, tc := range calloutKindCases {
			if got := tutorialCalloutKindToProto(tc.in); got != tc.want {
				t.Fatalf("tutorialCalloutKindToProto(%q) = %v, want %v", tc.in, got, tc.want)
			}
		}
	})
}

func TestTutorialEventToProto(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name              string
		ev                api.TutorialEvent
		wantTutStatus     pb.TutorialStatus
		wantCommentStatus pb.CommentStatus
	}{
		{
			name: "tutorial.status maps to TutorialEvent.Status",
			ev: api.TutorialEvent{
				Event:      "tutorial.status",
				TutorialID: "tut_1",
				Status:     store.TutorialStatusReady,
			},
			wantTutStatus:     pb.TutorialStatus_TUTORIAL_STATUS_READY,
			wantCommentStatus: pb.CommentStatus_COMMENT_STATUS_UNSPECIFIED,
		},
		{
			name: "tutorial.steps leaves statuses unspecified",
			ev: api.TutorialEvent{
				Event:      "tutorial.steps",
				TutorialID: "tut_1",
			},
			wantTutStatus:     pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED,
			wantCommentStatus: pb.CommentStatus_COMMENT_STATUS_UNSPECIFIED,
		},
		{
			name: "comment.status maps to CommentStatus",
			ev: api.TutorialEvent{
				Event:      "comment.status",
				TutorialID: "tut_1",
				Status:     store.CommentStatusResolved,
			},
			wantTutStatus:     pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED,
			wantCommentStatus: pb.CommentStatus_COMMENT_STATUS_RESOLVED,
		},
		{
			name: "comment.replied maps human reopen to CommentStatus",
			ev: api.TutorialEvent{
				Event:      "comment.replied",
				TutorialID: "tut_1",
				Status:     store.CommentStatusOpen,
			},
			wantTutStatus:     pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED,
			wantCommentStatus: pb.CommentStatus_COMMENT_STATUS_OPEN,
		},
		{
			name: "comment.replied maps agent addressed to CommentStatus",
			ev: api.TutorialEvent{
				Event:      "comment.replied",
				TutorialID: "tut_1",
				Status:     store.CommentStatusAddressed,
			},
			wantTutStatus:     pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED,
			wantCommentStatus: pb.CommentStatus_COMMENT_STATUS_ADDRESSED,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := tutorialEventToProto(t.Context(), nil, &tc.ev)
			if got.GetStatus() != tc.wantTutStatus {
				t.Fatalf("Status = %v, want %v", got.GetStatus(), tc.wantTutStatus)
			}
			if got.GetCommentStatus() != tc.wantCommentStatus {
				t.Fatalf("CommentStatus = %v, want %v", got.GetCommentStatus(), tc.wantCommentStatus)
			}
		})
	}
}
