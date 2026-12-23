package cli_test

import (
	"context"
	"net"
	"sync"
	"sync/atomic"
	"testing"

	"google.golang.org/grpc"
	"google.golang.org/grpc/stats"
)

func startCLITestGRPC(t *testing.T, register func(*grpc.Server), extraOpts ...grpc.ServerOption) string {
	t.Helper()
	t.Setenv("KRAKOZHIA_GRPC_URL", "")

	var lc net.ListenConfig
	lis, err := lc.Listen(t.Context(), "tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen tcp: %v", err)
	}

	srv := grpc.NewServer(extraOpts...)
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
