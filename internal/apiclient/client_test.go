package apiclient

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"io"
	"math/big"
	"net"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/encoding/gzip"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/stats"
	"google.golang.org/grpc/status"
	"google.golang.org/grpc/test/bufconn"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

const testBufSize = 1 << 20

func newBufconnDialer(lis *bufconn.Listener) grpc.DialOption {
	return grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
		return lis.DialContext(ctx)
	})
}

func startFakeGRPCServer(t *testing.T, register func(*grpc.Server), serverOpts ...grpc.ServerOption) *bufconn.Listener {
	t.Helper()
	lis := bufconn.Listen(testBufSize)
	srv := grpc.NewServer(serverOpts...)
	register(srv)
	go func() {
		_ = srv.Serve(lis)
	}()
	t.Cleanup(func() {
		srv.Stop()
		_ = lis.Close()
	})
	return lis
}

type fakeKBServer struct {
	pb.UnimplementedKnowledgeServiceServer
	onGetNote       func(context.Context, *pb.GetNoteRequest) (*pb.GetNoteResponse, error)
	onListLearnings func(context.Context, *pb.ListLearningsRequest) (*pb.ListLearningsResponse, error)
	onListResources func(context.Context, *pb.ListResourcesRequest) (*pb.ListResourcesResponse, error)
	onNoteHashes    func(context.Context, *pb.ListNoteHashesRequest) (*pb.ListNoteHashesResponse, error)
	onChatHashes    func(context.Context, *pb.ListChatHashesRequest) (*pb.ListChatHashesResponse, error)
}

func (f *fakeKBServer) GetNote(ctx context.Context, req *pb.GetNoteRequest) (*pb.GetNoteResponse, error) {
	return f.onGetNote(ctx, req)
}

func (f *fakeKBServer) ListLearnings(ctx context.Context, req *pb.ListLearningsRequest) (*pb.ListLearningsResponse, error) {
	return f.onListLearnings(ctx, req)
}

func (f *fakeKBServer) ListResources(ctx context.Context, req *pb.ListResourcesRequest) (*pb.ListResourcesResponse, error) {
	return f.onListResources(ctx, req)
}

func (f *fakeKBServer) ListNoteHashes(ctx context.Context, req *pb.ListNoteHashesRequest) (*pb.ListNoteHashesResponse, error) {
	if f.onNoteHashes == nil {
		return &pb.ListNoteHashesResponse{}, nil
	}
	return f.onNoteHashes(ctx, req)
}

func (f *fakeKBServer) ListChatHashes(ctx context.Context, req *pb.ListChatHashesRequest) (*pb.ListChatHashesResponse, error) {
	if f.onChatHashes == nil {
		return &pb.ListChatHashesResponse{}, nil
	}
	return f.onChatHashes(ctx, req)
}

type fakeReviewServer struct {
	pb.UnimplementedReviewServiceServer
	onCreateReview    func(context.Context, *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error)
	onAddRevision     func(context.Context, *pb.AddReviewRevisionRequest) (*pb.AddReviewRevisionResponse, error)
	onGetReview       func(context.Context, *pb.GetReviewRequest) (*pb.GetReviewResponse, error)
	onWatchReviewEvts func(*pb.WatchReviewEventsRequest, grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error
}

func (f *fakeReviewServer) CreateReview(ctx context.Context, req *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error) {
	return f.onCreateReview(ctx, req)
}

func (f *fakeReviewServer) AddReviewRevision(ctx context.Context, req *pb.AddReviewRevisionRequest) (*pb.AddReviewRevisionResponse, error) {
	return f.onAddRevision(ctx, req)
}

func (f *fakeReviewServer) GetReview(ctx context.Context, req *pb.GetReviewRequest) (*pb.GetReviewResponse, error) {
	return f.onGetReview(ctx, req)
}

func (f *fakeReviewServer) WatchReviewEvents(req *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
	return f.onWatchReviewEvts(req, stream)
}

type fakeTutorialServer struct {
	pb.UnimplementedTutorialServiceServer
	onPushSteps   func(context.Context, *pb.PushTutorialStepsRequest) (*pb.PushTutorialStepsResponse, error)
	onWatchEvents func(*pb.WatchTutorialEventsRequest, grpc.ServerStreamingServer[pb.WatchTutorialEventsResponse]) error
	onWatchGlobal func(*pb.WatchGlobalTutorialEventsRequest, grpc.ServerStreamingServer[pb.WatchGlobalTutorialEventsResponse]) error
}

func (f *fakeTutorialServer) PushTutorialSteps(ctx context.Context, req *pb.PushTutorialStepsRequest) (*pb.PushTutorialStepsResponse, error) {
	return f.onPushSteps(ctx, req)
}

func (f *fakeTutorialServer) WatchTutorialEvents(req *pb.WatchTutorialEventsRequest, stream grpc.ServerStreamingServer[pb.WatchTutorialEventsResponse]) error {
	return f.onWatchEvents(req, stream)
}

func (f *fakeTutorialServer) WatchGlobalTutorialEvents(req *pb.WatchGlobalTutorialEventsRequest, stream grpc.ServerStreamingServer[pb.WatchGlobalTutorialEventsResponse]) error {
	return f.onWatchGlobal(req, stream)
}

type compressionStatsHandler struct {
	mu           sync.Mutex
	compressions []string
	payloads     []payloadStats
}

type payloadStats struct {
	length           int
	compressedLength int
}

func (h *compressionStatsHandler) TagRPC(ctx context.Context, _ *stats.RPCTagInfo) context.Context {
	return ctx
}

func (h *compressionStatsHandler) HandleRPC(_ context.Context, rs stats.RPCStats) {
	switch ev := rs.(type) {
	case *stats.InHeader:
		h.mu.Lock()
		h.compressions = append(h.compressions, ev.Compression)
		h.mu.Unlock()
	case *stats.InPayload:
		h.mu.Lock()
		h.payloads = append(h.payloads, payloadStats{
			length:           ev.Length,
			compressedLength: ev.CompressedLength,
		})
		h.mu.Unlock()
	}
}

func (h *compressionStatsHandler) TagConn(ctx context.Context, _ *stats.ConnTagInfo) context.Context {
	return ctx
}

func (h *compressionStatsHandler) HandleConn(context.Context, stats.ConnStats) {}

func (h *compressionStatsHandler) snapshot() ([]string, []payloadStats) {
	h.mu.Lock()
	defer h.mu.Unlock()
	return slices.Clone(h.compressions), slices.Clone(h.payloads)
}

func TestParseGRPCTarget(t *testing.T) {
	cases := []struct {
		name       string
		raw        string
		wantTarget string
		wantTLS    bool
		wantSNI    string
		wantErr    bool
	}{
		{name: "https_default_port", raw: "https://kb.example.com", wantTarget: "kb.example.com:443", wantTLS: true, wantSNI: "kb.example.com"},
		{name: "grpcs_explicit_port", raw: "grpcs://grpc.example.com:9443/", wantTarget: "grpc.example.com:9443", wantTLS: true, wantSNI: "grpc.example.com"},
		{name: "grpc_default_port", raw: "grpc://localhost", wantTarget: "localhost:9090", wantTLS: false, wantSNI: "localhost"},
		{name: "h2c_explicit_port", raw: "h2c://127.0.0.1:9191", wantTarget: "127.0.0.1:9191", wantTLS: false, wantSNI: "127.0.0.1"},
		{name: "http_default_port", raw: "http://kb.internal", wantTarget: "kb.internal:80", wantTLS: false, wantSNI: "kb.internal"},
		{name: "bare_443_tls", raw: "kb.example.com:443", wantTarget: "kb.example.com:443", wantTLS: true, wantSNI: "kb.example.com"},
		{name: "bare_plain_9090", raw: "127.0.0.1:9090", wantTarget: "127.0.0.1:9090", wantTLS: false, wantSNI: "127.0.0.1"},
		{name: "passthrough", raw: "passthrough:///bufnet", wantTarget: "passthrough:///bufnet"},
		{name: "unix_socket", raw: "unix:///tmp/krakozhia.sock", wantTarget: "unix:///tmp/krakozhia.sock"},
		{name: "empty_invalid", raw: "   ", wantErr: true},
		{name: "bare_host_no_port", raw: "kb.example.com", wantErr: true},
		{name: "port_zero_invalid", raw: "grpc://localhost:0", wantErr: true},
		{name: "port_overflow_invalid", raw: "127.0.0.1:70000", wantErr: true},
		{name: "unsupported_scheme", raw: "ftp://example.com:9090", wantErr: true},
		{name: "path_rejected", raw: "https://example.com/api", wantErr: true},
		{name: "query_rejected", raw: "grpc://example.com:9090?foo=1", wantErr: true},
		{name: "userinfo_rejected", raw: "https://user@example.com", wantErr: true},
		{name: "empty_passthrough_rejected", raw: "passthrough:///", wantErr: true},
		{name: "empty_unix_rejected", raw: "unix://", wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			target, useTLS, sni, err := parseGRPCTarget(tc.raw)
			if (err != nil) != tc.wantErr {
				t.Fatalf("parseGRPCTarget(%q) err = %v, wantErr=%v", tc.raw, err, tc.wantErr)
			}
			if tc.wantErr {
				return
			}
			if target != tc.wantTarget || useTLS != tc.wantTLS || sni != tc.wantSNI {
				t.Fatalf("parseGRPCTarget(%q) = (%q, %v, %q), want (%q, %v, %q)",
					tc.raw, target, useTLS, sni, tc.wantTarget, tc.wantTLS, tc.wantSNI)
			}
		})
	}
}

func TestClientBaseURLDefaults(t *testing.T) {
	cases := []struct {
		name      string
		target    string
		opts      []Option
		wantBase  string
		resolveIn string
		wantOut   string
	}{
		{name: "https_sets_default_base", target: "https://kb.example.com/", wantBase: "https://kb.example.com", resolveIn: "/reviews/rev_1", wantOut: "https://kb.example.com/reviews/rev_1"},
		{name: "http_sets_default_base", target: "HTTP://127.0.0.1:8080/", wantBase: "HTTP://127.0.0.1:8080", resolveIn: "https://other/x", wantOut: "https://other/x"},
		{name: "grpc_keeps_empty_base", target: "grpc://127.0.0.1:9090", wantBase: "", resolveIn: "/reviews/rev_1", wantOut: "/reviews/rev_1"},
		{name: "host_port_keeps_empty_base", target: "127.0.0.1:9090", wantBase: "", resolveIn: "/reviews/rev_1", wantOut: "/reviews/rev_1"},
		{name: "ignores_non_http_with_base_url_grpc", target: "grpc://127.0.0.1:9090", opts: []Option{WithBaseURL("grpc://127.0.0.1:9090")}, wantBase: "", resolveIn: "/reviews/rev_1", wantOut: "/reviews/rev_1"},
		{name: "ignores_non_http_with_base_url_hostport", target: "grpc://127.0.0.1:9090", opts: []Option{WithBaseURL("127.0.0.1:9090")}, wantBase: "", resolveIn: "/reviews/rev_1", wantOut: "/reviews/rev_1"},
		{name: "with_base_url_overrides", target: "grpc://127.0.0.1:9090", opts: []Option{WithBaseURL("https://web.example.com/")}, wantBase: "https://web.example.com", resolveIn: "/tutorials/tut_1", wantOut: "https://web.example.com/tutorials/tut_1"},
		{name: "with_krakozhia_scheme_base_url", target: "grpc://127.0.0.1:9090", opts: []Option{WithBaseURL("krakozhia://")}, wantBase: "krakozhia://", resolveIn: "/reviews/rev_1", wantOut: "krakozhia://reviews/rev_1"},
		{name: "ignores_malformed_base_url", target: "grpc://127.0.0.1:9090", opts: []Option{WithBaseURL("https://")}, wantBase: "", resolveIn: "/reviews/rev_1", wantOut: "/reviews/rev_1"},
		{name: "ignores_userinfo_in_base_url", target: "grpc://127.0.0.1:9090", opts: []Option{WithBaseURL("https://user:secret@kb.example")}, wantBase: "", resolveIn: "/reviews/rev_1", wantOut: "/reviews/rev_1"},
		{name: "ignores_query_in_base_url", target: "grpc://127.0.0.1:9090", opts: []Option{WithBaseURL("https://kb.example?q=1")}, wantBase: "", resolveIn: "/reviews/rev_1", wantOut: "/reviews/rev_1"},
		{name: "ignores_fragment_in_base_url", target: "grpc://127.0.0.1:9090", opts: []Option{WithBaseURL("https://kb.example#frag")}, wantBase: "", resolveIn: "/reviews/rev_1", wantOut: "/reviews/rev_1"},
		{name: "ignores_invalid_port_in_base_url", target: "grpc://127.0.0.1:9090", opts: []Option{WithBaseURL("http://127.0.0.1:99999")}, wantBase: "", resolveIn: "/reviews/rev_1", wantOut: "/reviews/rev_1"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			c, err := New(tc.target, "tok", tc.opts...)
			if err != nil {
				t.Fatalf("New(%q): %v", tc.target, err)
			}
			defer func() { _ = c.Close() }()
			if c.BaseURL() != tc.wantBase {
				t.Fatalf("BaseURL() = %q, want %q", c.BaseURL(), tc.wantBase)
			}
			if got := c.resolveURL(tc.resolveIn); got != tc.wantOut {
				t.Fatalf("resolveURL(%q) = %q, want %q", tc.resolveIn, got, tc.wantOut)
			}
		})
	}

	validateCases := []struct {
		raw     string
		wantErr bool
	}{
		{raw: "https://kb.example.com/", wantErr: false},
		{raw: "http://127.0.0.1:8080", wantErr: false},
		{raw: "krakozhia://", wantErr: false},
		{raw: "krakozhia:///", wantErr: true},
		{raw: "", wantErr: true},
		{raw: "https://", wantErr: true},
		{raw: "htps://kb.example", wantErr: true},
		{raw: "https://user:secret@kb.example", wantErr: true},
		{raw: "https://kb.example?q=1", wantErr: true},
		{raw: "https://kb.example#frag", wantErr: true},
		{raw: "http://127.0.0.1:99999", wantErr: true},
		{raw: "http://127.0.0.1:0", wantErr: true},
	}
	for _, tc := range validateCases {
		err := ValidateBaseURL(tc.raw)
		if (err != nil) != tc.wantErr {
			t.Fatalf("ValidateBaseURL(%q) = %v, wantErr %v", tc.raw, err, tc.wantErr)
		}
	}
}

func TestClientAuthAndErrorMapping(t *testing.T) {
	var sawUnaryAuth, sawStreamAuth atomic.Bool

	lis := startFakeGRPCServer(t, func(s *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(s, &fakeKBServer{
			onGetNote: func(ctx context.Context, req *pb.GetNoteRequest) (*pb.GetNoteResponse, error) {
				md, _ := metadata.FromIncomingContext(ctx)
				if vals := md.Get("authorization"); len(vals) == 1 && vals[0] == "Bearer test-secret" {
					sawUnaryAuth.Store(true)
				}
				switch req.GetId() {
				case "secret-finding":
					st := status.New(codes.InvalidArgument, "blocked by secret scanner")
					st, err := st.WithDetails(&pb.SecretFindingsDetail{
						Findings: []*pb.SecretFinding{{Line: 12, Rule: "aws-access-key"}},
					})
					if err != nil {
						return nil, err
					}
					return nil, st.Err()
				case "server-deadline":
					return nil, status.Error(codes.DeadlineExceeded, "upstream embed timed out")
				case "sleep":
					<-ctx.Done()
					return nil, status.FromContextError(ctx.Err()).Err()
				default:
					return &pb.GetNoteResponse{Note: &pb.Note{Id: req.GetId()}}, nil
				}
			},
		})
		pb.RegisterReviewServiceServer(s, &fakeReviewServer{
			onWatchReviewEvts: func(_ *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
				md, _ := metadata.FromIncomingContext(stream.Context())
				if vals := md.Get("authorization"); len(vals) == 1 && vals[0] == "Bearer test-secret" {
					sawStreamAuth.Store(true)
				}
				return status.Error(codes.Unauthenticated, "invalid token")
			},
		})
	})

	client, err := New("passthrough:///bufnet", "test-secret", WithDialOptions(newBufconnDialer(lis)))
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	defer func() { _ = client.Close() }()

	if _, err := client.GetNote(t.Context(), "note-1"); err != nil {
		t.Fatalf("GetNote(note-1): %v", err)
	}
	if !sawUnaryAuth.Load() {
		t.Fatal("expected Bearer token on unary metadata")
	}

	_, err = client.GetNote(t.Context(), "secret-finding")
	apiErr, ok := errors.AsType[*APIError](err)
	if !ok {
		t.Fatalf("expected *APIError for secret finding, got %T (%v)", err, err)
	}
	if apiErr.Code != codes.InvalidArgument || len(apiErr.Findings) != 1 || apiErr.Findings[0].Rule != "aws-access-key" || !strings.Contains(apiErr.Error(), "line 12 (aws-access-key)") {
		t.Fatalf("unexpected secret APIError: %#v (%q)", apiErr, apiErr.Error())
	}

	_, err = client.GetNote(t.Context(), "server-deadline")
	srvDeadline, ok := errors.AsType[*APIError](err)
	if !ok || srvDeadline.Code != codes.DeadlineExceeded {
		t.Fatalf("expected *APIError DeadlineExceeded for server timeout, got %v", err)
	}

	cancelCtx, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err := client.GetNote(cancelCtx, "sleep"); !errors.Is(err, context.Canceled) {
		t.Fatalf("expected context.Canceled preservation, got %v", err)
	}

	timeoutCtx, timeoutCancel := context.WithTimeout(t.Context(), 20*time.Millisecond)
	defer timeoutCancel()
	if _, err := client.GetNote(timeoutCtx, "sleep"); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected context.DeadlineExceeded preservation, got %v", err)
	}

	_, watchErr := client.WatchReview(t.Context(), "rev_1", 0, false)
	watchAPI, ok := errors.AsType[*APIError](watchErr)
	if !ok || watchAPI.Code != codes.Unauthenticated {
		t.Fatalf("expected Unauthenticated *APIError from WatchReview, got %v", watchErr)
	}
	if !sawStreamAuth.Load() {
		t.Fatal("expected Bearer token on stream metadata")
	}
}

type fixedDeadlineContext struct {
	context.Context
	deadline time.Time
}

func (c fixedDeadlineContext) Deadline() (time.Time, bool) {
	return c.deadline, true
}

func (c fixedDeadlineContext) Err() error {
	return nil
}

func TestWrapGRPCErrorExpiredDeadlineRace(t *testing.T) {
	now := time.Now()
	cases := []struct {
		name         string
		deadline     time.Time
		rpcErr       error
		wantDeadline bool
		wantCode     codes.Code
	}{
		{
			name:         "past_deadline_returns_deadline_exceeded",
			deadline:     now.Add(-time.Second),
			rpcErr:       status.Error(codes.DeadlineExceeded, "stream terminated by RST_STREAM with error code: CANCEL"),
			wantDeadline: true,
		},
		{
			name:         "future_deadline_preserves_server_api_error",
			deadline:     now.Add(time.Minute),
			rpcErr:       status.Error(codes.DeadlineExceeded, "server timeout"),
			wantDeadline: false,
			wantCode:     codes.DeadlineExceeded,
		},
		{
			name:         "past_deadline_canceled_without_ctx_err_preserves_api_error",
			deadline:     now.Add(-time.Second),
			rpcErr:       status.Error(codes.Canceled, "server canceled"),
			wantDeadline: false,
			wantCode:     codes.Canceled,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ctx := fixedDeadlineContext{Context: t.Context(), deadline: tc.deadline}
			got := wrapGRPCError(ctx, tc.rpcErr)
			if tc.wantDeadline {
				if !errors.Is(got, context.DeadlineExceeded) {
					t.Fatalf("wrapGRPCError = %v, want context.DeadlineExceeded", got)
				}
				return
			}
			if errors.Is(got, context.DeadlineExceeded) {
				t.Fatalf("wrapGRPCError unexpectedly matched context.DeadlineExceeded: %v", got)
			}
			apiErr, ok := errors.AsType[*APIError](got)
			if !ok || apiErr.Code != tc.wantCode {
				t.Fatalf("wrapGRPCError = %#v, want *APIError with code %s", got, tc.wantCode)
			}
		})
	}
}

func TestClientCompressionAndLargeMessages(t *testing.T) {
	statsH := &compressionStatsHandler{}

	bigContent := strings.Repeat("compressible-review-diff-line\n", 1200)
	hugeResponseContent := strings.Repeat("x", 9<<20)

	lis := startFakeGRPCServer(
		t,
		func(s *grpc.Server) {
			pb.RegisterReviewServiceServer(s, &fakeReviewServer{
				onCreateReview: func(_ context.Context, req *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error) {
					return &pb.CreateReviewResponse{
						ReviewId: "rev_1",
						Project:  req.GetProject(),
						Revision: 1,
						Status:   pb.ReviewStatus_REVIEW_STATUS_DRAFT,
						Url:      "/reviews/rev_1",
					}, nil
				},
				onAddRevision: func(_ context.Context, req *pb.AddReviewRevisionRequest) (*pb.AddReviewRevisionResponse, error) {
					return &pb.AddReviewRevisionResponse{
						ReviewId: req.GetReviewId(),
						Revision: 2,
						Status:   pb.ReviewStatus_REVIEW_STATUS_DRAFT,
						Url:      "/reviews/rev_1",
					}, nil
				},
				onGetReview: func(_ context.Context, req *pb.GetReviewRequest) (*pb.GetReviewResponse, error) {
					if req.GetFilesMode() != pb.FilesMode_FILES_MODE_FULL {
						return nil, status.Errorf(codes.InvalidArgument, "unexpected files_mode %v", req.GetFilesMode())
					}
					return &pb.GetReviewResponse{
						Url: "/reviews/" + req.GetReviewId(),
						Review: &pb.Review{
							Id:      req.GetReviewId(),
							Project: "krakozhia",
							Status:  pb.ReviewStatus_REVIEW_STATUS_OPEN,
						},
						Files: []*pb.ReviewFile{{
							Id:           1,
							Path:         "huge.txt",
							AfterContent: hugeResponseContent,
						}},
					}, nil
				},
			})
			pb.RegisterTutorialServiceServer(s, &fakeTutorialServer{
				onPushSteps: func(_ context.Context, req *pb.PushTutorialStepsRequest) (*pb.PushTutorialStepsResponse, error) {
					return &pb.PushTutorialStepsResponse{
						TutorialId: req.GetTutorialId(),
						Url:        "/tutorials/" + req.GetTutorialId(),
					}, nil
				},
			})
		},
		grpc.StatsHandler(statsH),
		grpc.MaxRecvMsgSize(defaultMaxMsgBytes),
		grpc.MaxSendMsgSize(defaultMaxMsgBytes),
	)

	client, err := New("passthrough:///bufnet", "tok", WithBaseURL("https://kb.example.com"), WithDialOptions(newBufconnDialer(lis)))
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	defer func() { _ = client.Close() }()

	if _, err := client.CreateReview(t.Context(), &api.CreateReviewRequest{
		Project: "krakozhia",
		Files:   []store.ReviewFileInput{{Path: "a.go", AfterContent: bigContent}},
	}); err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := client.AddReviewRevision(t.Context(), "rev_1", &api.AddReviewRevisionRequest{
		Files: []store.ReviewFileInput{{Path: "a.go", AfterContent: bigContent}},
	}); err != nil {
		t.Fatalf("AddReviewRevision: %v", err)
	}
	if _, err := client.AddReviewRevision(t.Context(), "   ", nil); err == nil || !strings.Contains(err.Error(), "review id is required") {
		t.Fatalf("AddReviewRevision blank id err = %v, want review id is required", err)
	}
	if _, err := client.PushTutorialSteps(t.Context(), "tut_1", "claim", []store.TutorialStepUploadInput{{
		StepIndex: 1,
		Title:     "Step 1",
		Files:     []store.TutorialStepFileInput{{Path: "main.go", AfterContent: bigContent}},
	}}); err != nil {
		t.Fatalf("PushTutorialSteps: %v", err)
	}

	compressions, payloads := statsH.snapshot()
	if len(compressions) != 3 || len(payloads) < 3 {
		t.Fatalf("expected >= 3 recorded stats, got compressions=%d payloads=%d", len(compressions), len(payloads))
	}
	for i := range 3 {
		if compressions[i] != gzip.Name {
			t.Fatalf("call %d header compression = %q, want %q", i, compressions[i], gzip.Name)
		}
		if payloads[i].compressedLength >= payloads[i].length {
			t.Fatalf("call %d expected gzip reduction (compressed=%d, uncompressed=%d)", i, payloads[i].compressedLength, payloads[i].length)
		}
	}

	detail, err := client.GetReviewDetail(t.Context(), "rev_1", 1)
	if err != nil {
		t.Fatalf("GetReviewDetail large payload: %v", err)
	}
	if len(detail.Files) != 1 || len(detail.Files[0].AfterContent) != len(hugeResponseContent) {
		t.Fatalf("unexpected large GetReviewDetail result: files=%d", len(detail.Files))
	}

	smallClient, err := New(
		"passthrough:///bufnet",
		"tok",
		WithDialOptions(
			newBufconnDialer(lis),
			grpc.WithDefaultCallOptions(grpc.MaxCallRecvMsgSize(1024), grpc.MaxCallSendMsgSize(1024)),
		),
	)
	if err != nil {
		t.Fatalf("New smallClient: %v", err)
	}
	defer func() { _ = smallClient.Close() }()

	_, smallErr := smallClient.GetReviewDetail(t.Context(), "rev_1", 1)
	smallAPI, ok := errors.AsType[*APIError](smallErr)
	if !ok || smallAPI.Code != codes.ResourceExhausted {
		t.Fatalf("expected ResourceExhausted *APIError with small limit, got %v", smallErr)
	}
}

func TestClientWatchStreams(t *testing.T) {
	t.Run("WatchReview_initial_state_reconnect_and_wake", func(t *testing.T) {
		var attempts atomic.Int32
		var seenReqs []*pb.WatchReviewEventsRequest
		var mu sync.Mutex

		lis := startFakeGRPCServer(t, func(s *grpc.Server) {
			pb.RegisterReviewServiceServer(s, &fakeReviewServer{
				onWatchReviewEvts: func(req *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
					mu.Lock()
					seenReqs = append(seenReqs, &pb.WatchReviewEventsRequest{
						ReviewId:               req.GetReviewId(),
						Role:                   req.GetRole(),
						AfterComment:           req.GetAfterComment(),
						IgnoreApproved:         req.GetIgnoreApproved(),
						IgnoreApprovedRevision: req.GetIgnoreApprovedRevision(),
					})
					mu.Unlock()

					switch attempts.Add(1) {
					case 1:
						_ = stream.Send(&pb.WatchReviewEventsResponse{
							Payload: &pb.WatchReviewEventsResponse_InitialState{
								InitialState: &pb.ReviewInitialState{
									ReviewId:        req.GetReviewId(),
									ReviewStatus:    pb.ReviewStatus_REVIEW_STATUS_APPROVED,
									CurrentRevision: 2,
								},
							},
						})
						// Suppressed because InitialState locked ignoreApproved to rev 2.
						_ = stream.Send(&pb.WatchReviewEventsResponse{
							Payload: &pb.WatchReviewEventsResponse_Event{
								Event: &pb.ReviewEvent{
									Event:    "review.status",
									ReviewId: req.GetReviewId(),
									Revision: 2,
									Status:   store.ReviewStatusApproved,
								},
							},
						})
						return status.Error(codes.Unavailable, "transient drop")
					default:
						// New revision resets ignore_approved, then subsequent approved status wakes the watcher.
						_ = stream.Send(&pb.WatchReviewEventsResponse{
							Payload: &pb.WatchReviewEventsResponse_Event{
								Event: &pb.ReviewEvent{
									Event:    "revision.ready",
									ReviewId: req.GetReviewId(),
									Revision: 3,
								},
							},
						})
						return stream.Send(&pb.WatchReviewEventsResponse{
							Payload: &pb.WatchReviewEventsResponse_Event{
								Event: &pb.ReviewEvent{
									Event:            "review.status",
									ReviewId:         req.GetReviewId(),
									Revision:         3,
									Status:           store.ReviewStatusApproved,
									NextAfterComment: 4, // smaller than requested 10; should clamp to 10.
								},
							},
						})
					}
				},
			})
		})

		client, err := New("passthrough:///bufnet", "tok", WithDialOptions(newBufconnDialer(lis)))
		if err != nil {
			t.Fatalf("New: %v", err)
		}
		defer func() { _ = client.Close() }()

		ev, err := client.WatchReview(t.Context(), "rev_1", 10, true)
		if err != nil {
			t.Fatalf("WatchReview: %v", err)
		}
		if ev.Event != "review.status" || ev.Revision != 3 || ev.AfterComment != 10 {
			t.Fatalf("unexpected WatchReview event: %+v", ev)
		}
		if len(seenReqs) != 2 || seenReqs[1].GetIgnoreApprovedRevision() != 2 || seenReqs[1].GetRole() != pb.StreamRole_STREAM_ROLE_AGENT {
			t.Fatalf("unexpected WatchReview reconnect params: %+v", seenReqs)
		}
	})

	t.Run("WatchTutorial_and_StreamTutorialEvents", func(t *testing.T) {
		var tutAttempts atomic.Int32
		var seenWatchCursors []int64
		var seenGlobalReq *pb.WatchGlobalTutorialEventsRequest

		lis := startFakeGRPCServer(t, func(s *grpc.Server) {
			pb.RegisterTutorialServiceServer(s, &fakeTutorialServer{
				onWatchEvents: func(req *pb.WatchTutorialEventsRequest, stream grpc.ServerStreamingServer[pb.WatchTutorialEventsResponse]) error {
					seenWatchCursors = append(seenWatchCursors, req.GetAfterComment())
					switch tutAttempts.Add(1) {
					case 1:
						_ = stream.Send(&pb.WatchTutorialEventsResponse{
							Payload: &pb.WatchTutorialEventsResponse_InitialState{
								InitialState: &pb.TutorialInitialState{
									TutorialId: req.GetTutorialId(),
									Status:     pb.TutorialStatus_TUTORIAL_STATUS_READY,
								},
							},
						})
						_ = stream.Send(&pb.WatchTutorialEventsResponse{
							Payload: &pb.WatchTutorialEventsResponse_Event{
								Event: &pb.TutorialEvent{
									Event:            "tutorial.step.updated",
									TutorialId:       req.GetTutorialId(),
									NextAfterComment: 15,
								},
							},
						})
						return io.EOF
					default:
						return stream.Send(&pb.WatchTutorialEventsResponse{
							Payload: &pb.WatchTutorialEventsResponse_Event{
								Event: &pb.TutorialEvent{
									Event:      "tutorial.comment.created",
									TutorialId: req.GetTutorialId(),
									Comment: &pb.TutorialComment{
										Id:     22,
										Author: pb.CommentAuthor_COMMENT_AUTHOR_HUMAN,
										Body:   "Why here?",
									},
									NextAfterComment: 22,
								},
							},
						})
					}
				},
				onWatchGlobal: func(req *pb.WatchGlobalTutorialEventsRequest, stream grpc.ServerStreamingServer[pb.WatchGlobalTutorialEventsResponse]) error {
					seenGlobalReq = &pb.WatchGlobalTutorialEventsRequest{
						AfterComment:      req.GetAfterComment(),
						StaleAfterSeconds: req.GetStaleAfterSeconds(),
					}
					return stream.Send(&pb.WatchGlobalTutorialEventsResponse{
						Event: &pb.TutorialEvent{
							Event:         "comment.status",
							TutorialId:    "tut_1",
							CommentStatus: pb.CommentStatus_COMMENT_STATUS_RESOLVED,
						},
					})
				},
			})
		})

		client, err := New("passthrough:///bufnet", "tok", WithDialOptions(newBufconnDialer(lis)))
		if err != nil {
			t.Fatalf("New: %v", err)
		}
		defer func() { _ = client.Close() }()

		ev, err := client.WatchTutorial(t.Context(), "tut_1", 5)
		if err != nil {
			t.Fatalf("WatchTutorial: %v", err)
		}
		if ev.Event != "tutorial.comment.created" || ev.AfterComment != 22 || len(seenWatchCursors) != 2 || seenWatchCursors[1] != 15 {
			t.Fatalf("unexpected WatchTutorial result=%+v cursors=%v", ev, seenWatchCursors)
		}

		stopErr := errors.New("stop callback")
		var gotGlobal api.TutorialEvent
		err = client.StreamTutorialEvents(t.Context(), 8, 90*time.Second, func(e *api.TutorialEvent) error {
			gotGlobal = *e
			return stopErr
		})
		if !errors.Is(err, stopErr) {
			t.Fatalf("StreamTutorialEvents err = %v, want %v", err, stopErr)
		}
		if seenGlobalReq.GetAfterComment() != 8 || seenGlobalReq.GetStaleAfterSeconds() != 90 {
			t.Fatalf("unexpected WatchGlobal request: %+v", seenGlobalReq)
		}
		if gotGlobal.Event != "comment.status" || gotGlobal.Status != store.CommentStatusResolved {
			t.Fatalf("unexpected global comment.status event: %+v", gotGlobal)
		}
	})
}

func TestClientKBFilterNormalization(t *testing.T) {
	var lastLearningsReq *pb.ListLearningsRequest
	var lastResourcesReq *pb.ListResourcesRequest

	lis := startFakeGRPCServer(t, func(s *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(s, &fakeKBServer{
			onListLearnings: func(_ context.Context, req *pb.ListLearningsRequest) (*pb.ListLearningsResponse, error) {
				lastLearningsReq = req
				return &pb.ListLearningsResponse{}, nil
			},
			onListResources: func(_ context.Context, req *pb.ListResourcesRequest) (*pb.ListResourcesResponse, error) {
				lastResourcesReq = req
				return &pb.ListResourcesResponse{}, nil
			},
		})
	})

	client, err := New("passthrough:///bufnet", "tok", WithDialOptions(newBufconnDialer(lis)))
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	defer func() { _ = client.Close() }()

	if _, err := client.ListLearnings(t.Context(), ListLearningsOptions{
		Status:    "all",
		Languages: "none",
	}); err != nil {
		t.Fatalf("ListLearnings(none): %v", err)
	}
	if !lastLearningsReq.GetAllStatuses() || !lastLearningsReq.GetLanguagesNone() || len(lastLearningsReq.GetLanguages()) != 0 {
		t.Fatalf("ListLearnings(all/none) proto mismatch: %+v", lastLearningsReq)
	}

	if _, err := client.ListLearnings(t.Context(), ListLearningsOptions{
		Category:  "engineering",
		Status:    "active",
		Languages: "Go, rust",
	}); err != nil {
		t.Fatalf("ListLearnings(go,rust): %v", err)
	}
	if lastLearningsReq.GetAllStatuses() || lastLearningsReq.GetStatus() != pb.LearningStatus_LEARNING_STATUS_ACTIVE || strings.Join(lastLearningsReq.GetLanguages(), ",") != "go,rust" {
		t.Fatalf("ListLearnings(go,rust) proto mismatch: %+v", lastLearningsReq)
	}

	invalidFilterCases := []struct {
		name string
		run  func() error
	}{
		{
			name: "learnings_mixed_none",
			run: func() error {
				_, err := client.ListLearnings(t.Context(), ListLearningsOptions{Languages: "go,none"})
				return err
			},
		},
		{
			name: "learnings_mixed_all",
			run: func() error {
				_, err := client.ListLearnings(t.Context(), ListLearningsOptions{Languages: "go, all, rust"})
				return err
			},
		},
		{
			name: "resources_mixed_none",
			run: func() error {
				_, err := client.ListResources(t.Context(), &ListResourcesOptions{Languages: "go,none"})
				return err
			},
		},
		{
			name: "resources_mixed_all_topics",
			run: func() error {
				_, err := client.ListResources(t.Context(), &ListResourcesOptions{Topics: "perf,all"})
				return err
			},
		},
	}
	for _, tc := range invalidFilterCases {
		err := tc.run()
		apiErr, ok := errors.AsType[*APIError](err)
		if !ok || apiErr.Code != codes.InvalidArgument {
			t.Fatalf("%s err = %v, want InvalidArgument *APIError", tc.name, err)
		}
	}

	if _, err := client.ListResources(t.Context(), &ListResourcesOptions{
		Languages: "all",
		Topics:    "all",
	}); err != nil {
		t.Fatalf("ListResources(all): %v", err)
	}
	if lastResourcesReq.GetLanguagesNone() || len(lastResourcesReq.GetLanguages()) != 0 || len(lastResourcesReq.GetTopics()) != 0 {
		t.Fatalf("ListResources(all) proto mismatch: %+v", lastResourcesReq)
	}

	noteHashes, err := client.ListNoteHashes(t.Context())
	if err != nil || noteHashes == nil || len(noteHashes) != 0 {
		t.Fatalf("ListNoteHashes empty = %v, %#v", err, noteHashes)
	}
	chatHashes, err := client.ListChatHashes(t.Context())
	if err != nil || chatHashes == nil || len(chatHashes) != 0 {
		t.Fatalf("ListChatHashes empty = %v, %#v", err, chatHashes)
	}
}

func TestWatchBackoffWithoutLiveEvents(t *testing.T) {
	prevSleep := watchSleep
	t.Cleanup(func() {
		watchSleep = prevSleep
	})

	cases := []struct {
		name      string
		afterLive bool
		run       func(context.Context, *Client) error
	}{
		{
			name: "WatchReview_without_live_events",
			run: func(ctx context.Context, c *Client) error {
				ev, err := c.WatchReview(ctx, "rev_1", 0, false)
				if err == nil && ev.Event != "review.deleted" {
					return errors.New("unexpected event: " + ev.Event)
				}
				return err
			},
		},
		{
			name:      "WatchReview_escalates_after_live_event",
			afterLive: true,
			run: func(ctx context.Context, c *Client) error {
				ev, err := c.WatchReview(ctx, "rev_1", 0, false)
				if err == nil && ev.Event != "review.deleted" {
					return errors.New("unexpected event: " + ev.Event)
				}
				return err
			},
		},
		{
			name: "WatchTutorial_without_live_events",
			run: func(ctx context.Context, c *Client) error {
				ev, err := c.WatchTutorial(ctx, "tut_1", 0)
				if err == nil && ev.Event != "tutorial.deleted" {
					return errors.New("unexpected event: " + ev.Event)
				}
				return err
			},
		},
		{
			name:      "WatchTutorial_escalates_after_live_event",
			afterLive: true,
			run: func(ctx context.Context, c *Client) error {
				ev, err := c.WatchTutorial(ctx, "tut_1", 0)
				if err == nil && ev.Event != "tutorial.deleted" {
					return errors.New("unexpected event: " + ev.Event)
				}
				return err
			},
		},
	}

	wantDelays := []time.Duration{
		time.Second,
		2 * time.Second,
		5 * time.Second,
		10 * time.Second,
		10 * time.Second,
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var delays []time.Duration
			watchSleep = func(_ context.Context, d time.Duration) error {
				delays = append(delays, d)
				return nil
			}

			var revAttempts, tutAttempts atomic.Int32
			lis := startFakeGRPCServer(t, func(s *grpc.Server) {
				pb.RegisterReviewServiceServer(s, &fakeReviewServer{
					onWatchReviewEvts: func(req *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
						n := revAttempts.Add(1)
						if err := stream.Send(&pb.WatchReviewEventsResponse{
							Payload: &pb.WatchReviewEventsResponse_InitialState{
								InitialState: &pb.ReviewInitialState{
									ReviewId:        req.GetReviewId(),
									ReviewStatus:    pb.ReviewStatus_REVIEW_STATUS_OPEN,
									CurrentRevision: 1,
								},
							},
						}); err != nil {
							return err
						}
						if tc.afterLive && n == 1 {
							if err := stream.Send(&pb.WatchReviewEventsResponse{
								Payload: &pb.WatchReviewEventsResponse_Event{
									Event: &pb.ReviewEvent{
										Event:       "presence",
										ReviewId:    req.GetReviewId(),
										AgentStatus: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_LISTENING,
									},
								},
							}); err != nil {
								return err
							}
						}
						if n <= int32(len(wantDelays)) {
							return nil
						}
						return stream.Send(&pb.WatchReviewEventsResponse{
							Payload: &pb.WatchReviewEventsResponse_Event{
								Event: &pb.ReviewEvent{
									Event:    "review.deleted",
									ReviewId: req.GetReviewId(),
								},
							},
						})
					},
				})
				pb.RegisterTutorialServiceServer(s, &fakeTutorialServer{
					onWatchEvents: func(req *pb.WatchTutorialEventsRequest, stream grpc.ServerStreamingServer[pb.WatchTutorialEventsResponse]) error {
						n := tutAttempts.Add(1)
						if err := stream.Send(&pb.WatchTutorialEventsResponse{
							Payload: &pb.WatchTutorialEventsResponse_InitialState{
								InitialState: &pb.TutorialInitialState{
									TutorialId: req.GetTutorialId(),
									Status:     pb.TutorialStatus_TUTORIAL_STATUS_READY,
								},
							},
						}); err != nil {
							return err
						}
						if tc.afterLive && n == 1 {
							if err := stream.Send(&pb.WatchTutorialEventsResponse{
								Payload: &pb.WatchTutorialEventsResponse_Event{
									Event: &pb.TutorialEvent{
										Event:      "tutorial.step.updated",
										TutorialId: req.GetTutorialId(),
									},
								},
							}); err != nil {
								return err
							}
						}
						if n <= int32(len(wantDelays)) {
							return nil
						}
						return stream.Send(&pb.WatchTutorialEventsResponse{
							Payload: &pb.WatchTutorialEventsResponse_Event{
								Event: &pb.TutorialEvent{
									Event:      "tutorial.deleted",
									TutorialId: req.GetTutorialId(),
								},
							},
						})
					},
				})
			})

			client, err := New("passthrough:///bufnet", "tok", WithDialOptions(newBufconnDialer(lis)))
			if err != nil {
				t.Fatalf("New: %v", err)
			}
			defer func() { _ = client.Close() }()

			if err := tc.run(t.Context(), client); err != nil {
				t.Fatalf("%s error = %v", tc.name, err)
			}
			if !slices.Equal(delays, wantDelays) {
				t.Fatalf("backoff delays = %v, want %v", delays, wantDelays)
			}
		})
	}
}

func TestNewTLSDialAndRPC(t *testing.T) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatalf("GenerateKey: %v", err)
	}
	serial, err := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 62))
	if err != nil {
		t.Fatalf("rand.Int: %v", err)
	}
	tmpl := x509.Certificate{
		SerialNumber: serial,
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature | x509.KeyUsageKeyEncipherment,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
		DNSNames:     []string{"localhost"},
		IPAddresses:  []net.IP{net.IPv4(127, 0, 0, 1)},
	}
	derBytes, err := x509.CreateCertificate(rand.Reader, &tmpl, &tmpl, &key.PublicKey, key)
	if err != nil {
		t.Fatalf("CreateCertificate: %v", err)
	}
	cert, err := x509.ParseCertificate(derBytes)
	if err != nil {
		t.Fatalf("ParseCertificate: %v", err)
	}
	srvCert := tls.Certificate{
		Certificate: [][]byte{derBytes},
		PrivateKey:  key,
	}

	var lc net.ListenConfig
	lis, err := lc.Listen(t.Context(), "tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("Listen: %v", err)
	}
	var sawAuth atomic.Bool
	srv := grpc.NewServer(grpc.Creds(credentials.NewTLS(&tls.Config{
		Certificates: []tls.Certificate{srvCert},
		MinVersion:   tls.VersionTLS12,
	})))
	pb.RegisterKnowledgeServiceServer(srv, &fakeKBServer{
		onNoteHashes: func(ctx context.Context, _ *pb.ListNoteHashesRequest) (*pb.ListNoteHashesResponse, error) {
			md, _ := metadata.FromIncomingContext(ctx)
			if vals := md.Get("authorization"); len(vals) == 1 && vals[0] == "Bearer tls-tok" {
				sawAuth.Store(true)
			}
			return &pb.ListNoteHashesResponse{Hashes: map[string]string{"n1": "h1"}}, nil
		},
	})
	serveDone := make(chan error, 1)
	go func() {
		serveDone <- srv.Serve(lis)
	}()
	t.Cleanup(func() {
		srv.Stop()
		_ = lis.Close()
		if serveErr := <-serveDone; serveErr != nil && !errors.Is(serveErr, grpc.ErrServerStopped) && !errors.Is(serveErr, net.ErrClosed) {
			t.Errorf("tls Serve error: %v", serveErr)
		}
	})

	untrustedClient, err := New("grpcs://"+lis.Addr().String(), "tls-tok")
	if err != nil {
		t.Fatalf("New untrusted: %v", err)
	}
	defer func() { _ = untrustedClient.Close() }()

	failCtx, failCancel := context.WithTimeout(t.Context(), 3*time.Second)
	defer failCancel()
	if _, rpcErr := untrustedClient.ListNoteHashes(failCtx); rpcErr == nil {
		t.Fatal("expected TLS verification failure for untrusted self-signed cert")
	} else if apiErr, ok := errors.AsType[*APIError](rpcErr); !ok || apiErr.Code != codes.Unavailable || !strings.Contains(apiErr.Error(), "certificate") {
		t.Fatalf("expected Unavailable TLS certificate error, got %v", rpcErr)
	}

	_, port, err := net.SplitHostPort(lis.Addr().String())
	if err != nil {
		t.Fatalf("SplitHostPort: %v", err)
	}
	pool := x509.NewCertPool()
	pool.AddCert(cert)
	trustedClient, err := New(
		"grpcs://localhost:"+port,
		"tls-tok",
		func(o *clientOptions) {
			o.rootCAs = pool
		},
	)
	if err != nil {
		t.Fatalf("New trusted: %v", err)
	}
	defer func() { _ = trustedClient.Close() }()

	hashes, err := trustedClient.ListNoteHashes(t.Context())
	if err != nil {
		t.Fatalf("trusted ListNoteHashes: %v", err)
	}
	if !sawAuth.Load() || hashes["n1"] != "h1" {
		t.Fatalf("unexpected TLS RPC result: sawAuth=%v hashes=%v", sawAuth.Load(), hashes)
	}
}
