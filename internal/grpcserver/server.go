// Package grpcserver implements the plaintext localhost krakozhia.v1 gRPC services with HTTP/2 keepalive.
package grpcserver

import (
	"context"
	"net"
	"sync"
	"time"

	"google.golang.org/grpc"
	_ "google.golang.org/grpc/encoding/gzip" // Register gRPC gzip compressor for incoming and outgoing RPCs.
	"google.golang.org/grpc/health"
	healthpb "google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/grpc/keepalive"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
)

const (
	maxMessageBytes  = 64 << 20
	keepaliveTime    = 30 * time.Second
	keepaliveTimeout = 10 * time.Second
	keepaliveMinTime = 10 * time.Second
)

var trackedHealthServices = []string{
	"",
	pb.OpsService_ServiceDesc.ServiceName,
	pb.WorkspaceService_ServiceDesc.ServiceName,
	pb.ReviewService_ServiceDesc.ServiceName,
}

// Config configures a Krakozhia gRPC Server.
type Config struct {
	Server *server.Server
}

// Server serves krakozhia.v1 gRPC services alongside grpc.health.v1 health checks.
type Server struct {
	grpc      *grpc.Server
	health    *health.Server
	done      chan struct{}
	closeOnce sync.Once
}

// New constructs a configured plaintext gRPC Server backed by cfg.Server.
func New(cfg Config) *Server {
	s := &Server{
		health: health.NewServer(),
		done:   make(chan struct{}),
	}

	s.grpc = grpc.NewServer(
		grpc.MaxRecvMsgSize(maxMessageBytes),
		grpc.MaxSendMsgSize(maxMessageBytes),
		grpc.KeepaliveParams(keepalive.ServerParameters{
			Time:    keepaliveTime,
			Timeout: keepaliveTimeout,
		}),
		grpc.KeepaliveEnforcementPolicy(keepalive.EnforcementPolicy{
			MinTime:             keepaliveMinTime,
			PermitWithoutStream: true,
		}),
	)

	for _, name := range trackedHealthServices {
		s.health.SetServingStatus(name, healthpb.HealthCheckResponse_SERVING)
	}
	healthpb.RegisterHealthServer(s.grpc, s.health)

	if cfg.Server != nil {
		pb.RegisterOpsServiceServer(s.grpc, &opsServer{srv: cfg.Server})
		pb.RegisterWorkspaceServiceServer(s.grpc, &workspaceServer{srv: cfg.Server, done: s.done})
		pb.RegisterReviewServiceServer(s.grpc, &reviewServer{srv: cfg.Server})
	}

	return s
}

// Serve accepts incoming connections on lis and blocks until the server stops.
func (s *Server) Serve(lis net.Listener) error {
	return s.grpc.Serve(lis)
}

// Shutdown marks health status NOT_SERVING and gracefully drains active RPCs until ctx expires.
func (s *Server) Shutdown(ctx context.Context) {
	if s == nil || s.grpc == nil {
		return
	}
	if s.health != nil {
		for _, name := range trackedHealthServices {
			s.health.SetServingStatus(name, healthpb.HealthCheckResponse_NOT_SERVING)
		}
	}
	s.closeOnce.Do(func() {
		if s.done != nil {
			close(s.done)
		}
	})
	done := make(chan struct{})
	go func() {
		s.grpc.GracefulStop()
		close(done)
	}()
	select {
	case <-done:
	case <-ctx.Done():
		s.grpc.Stop()
		<-done
	}
}
