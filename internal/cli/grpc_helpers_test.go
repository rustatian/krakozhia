package cli_test

import (
	"context"
	"net"
	"slices"
	"sync"
	"sync/atomic"
	"testing"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/stats"
	"google.golang.org/grpc/status"
)

func hasBearerToken(ctx context.Context, wantToken string) bool {
	if wantToken == "" {
		return true
	}
	md, ok := metadata.FromIncomingContext(ctx)
	if !ok {
		return false
	}
	return slices.Contains(md.Get("authorization"), "Bearer "+wantToken)
}

func startCLITestGRPC(t *testing.T, token string, register func(*grpc.Server), extraOpts ...grpc.ServerOption) string {
	t.Helper()
	t.Setenv("KRAKOZHIA_GRPC_URL", "")

	var lc net.ListenConfig
	lis, err := lc.Listen(t.Context(), "tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen tcp: %v", err)
	}

	opts := []grpc.ServerOption{
		grpc.ChainUnaryInterceptor(func(ctx context.Context, req any, _ *grpc.UnaryServerInfo, handler grpc.UnaryHandler) (any, error) {
			if !hasBearerToken(ctx, token) {
				return nil, status.Error(codes.Unauthenticated, "unauthorized")
			}
			return handler(ctx, req)
		}),
		grpc.ChainStreamInterceptor(func(srv any, ss grpc.ServerStream, _ *grpc.StreamServerInfo, handler grpc.StreamHandler) error {
			if !hasBearerToken(ss.Context(), token) {
				return status.Error(codes.Unauthenticated, "unauthorized")
			}
			return handler(srv, ss)
		}),
	}
	opts = append(opts, extraOpts...)

	srv := grpc.NewServer(opts...)
	if register != nil {
		register(srv)
	}
	go func() {
		_ = srv.Serve(lis)
	}()
	t.Cleanup(func() {
		srv.Stop()
		_ = lis.Close()
	})
	return "grpc://" + lis.Addr().String()
}

type methodTagKey struct{}

type gzipStatsRecorder struct {
	mu          sync.Mutex
	compression map[string]string
	totalCalls  atomic.Int32
}

func newGzipStatsRecorder() *gzipStatsRecorder {
	return &gzipStatsRecorder{compression: make(map[string]string)}
}

func (g *gzipStatsRecorder) TagRPC(ctx context.Context, info *stats.RPCTagInfo) context.Context {
	return context.WithValue(ctx, methodTagKey{}, info.FullMethodName)
}

func (g *gzipStatsRecorder) HandleRPC(ctx context.Context, st stats.RPCStats) {
	hdr, ok := st.(*stats.InHeader)
	if !ok {
		return
	}
	g.totalCalls.Add(1)
	method, _ := ctx.Value(methodTagKey{}).(string)
	g.mu.Lock()
	g.compression[method] = hdr.Compression
	g.mu.Unlock()
}

func (g *gzipStatsRecorder) TotalCalls() int32 {
	return g.totalCalls.Load()
}

func (g *gzipStatsRecorder) TagConn(ctx context.Context, _ *stats.ConnTagInfo) context.Context {
	return ctx
}

func (g *gzipStatsRecorder) HandleConn(context.Context, stats.ConnStats) {}

func (g *gzipStatsRecorder) CompressionFor(fullMethod string) string {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.compression[fullMethod]
}
