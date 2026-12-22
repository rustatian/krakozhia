// Package grpcserver implements the krakozhia.v1 gRPC services with Bearer token auth and HTTP/2 keepalive.
package grpcserver

import (
	"context"
	"crypto/subtle"
	"net"
	"strings"
	"sync"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	_ "google.golang.org/grpc/encoding/gzip" // Register gRPC gzip compressor for incoming and outgoing RPCs.
	"google.golang.org/grpc/health"
	healthpb "google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/grpc/keepalive"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
)

const (
	maxMessageBytes  = 64 << 20
	keepaliveTime    = 30 * time.Second
	keepaliveTimeout = 10 * time.Second
	keepaliveMinTime = 10 * time.Second
	healthMethodBase = "/grpc.health.v1.Health/"
)

var trackedHealthServices = []string{
	"",
	pb.OpsService_ServiceDesc.ServiceName,
	pb.WorkspaceService_ServiceDesc.ServiceName,
	pb.KnowledgeService_ServiceDesc.ServiceName,
	pb.ReviewService_ServiceDesc.ServiceName,
	pb.TutorialService_ServiceDesc.ServiceName,
	pb.GitHubService_ServiceDesc.ServiceName,
}

// Config configures a Krakozhia gRPC Server.
type Config struct {
	Server         *server.Server
	Token          string
	TLSCredentials credentials.TransportCredentials
}

// Server serves krakozhia.v1 gRPC services alongside grpc.health.v1 health checks.
type Server struct {
	grpc      *grpc.Server
	health    *health.Server
	token     string
	done      chan struct{}
	closeOnce sync.Once
}

// New constructs a configured gRPC Server backed by cfg.Server and Bearer token authentication.
func New(cfg Config) *Server {
	s := &Server{
		health: health.NewServer(),
		token:  cfg.Token,
		done:   make(chan struct{}),
	}

	opts := []grpc.ServerOption{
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
		grpc.ChainUnaryInterceptor(s.unaryAuthInterceptor),
		grpc.ChainStreamInterceptor(s.streamAuthInterceptor),
	}
	if cfg.TLSCredentials != nil {
		opts = append(opts, grpc.Creds(cfg.TLSCredentials))
	}
	s.grpc = grpc.NewServer(opts...)

	for _, name := range trackedHealthServices {
		s.health.SetServingStatus(name, healthpb.HealthCheckResponse_SERVING)
	}
	healthpb.RegisterHealthServer(s.grpc, s.health)

	if cfg.Server != nil {
		pb.RegisterOpsServiceServer(s.grpc, &opsServer{srv: cfg.Server, done: s.done})
		pb.RegisterWorkspaceServiceServer(s.grpc, &workspaceServer{srv: cfg.Server, done: s.done})
		pb.RegisterKnowledgeServiceServer(s.grpc, &kbServer{srv: cfg.Server})
		pb.RegisterReviewServiceServer(s.grpc, &reviewServer{srv: cfg.Server})
		pb.RegisterTutorialServiceServer(s.grpc, &tutorialServer{srv: cfg.Server})
		pb.RegisterGitHubServiceServer(s.grpc, &githubServer{srv: cfg.Server, done: s.done})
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

func (s *Server) unaryAuthInterceptor(
	ctx context.Context,
	req any,
	info *grpc.UnaryServerInfo,
	handler grpc.UnaryHandler,
) (any, error) {
	if err := s.authorizeMethod(ctx, info.FullMethod); err != nil {
		return nil, err
	}
	return handler(ctx, req)
}

func (s *Server) streamAuthInterceptor(
	srv any,
	ss grpc.ServerStream,
	info *grpc.StreamServerInfo,
	handler grpc.StreamHandler,
) error {
	if err := s.authorizeMethod(ss.Context(), info.FullMethod); err != nil {
		return err
	}
	return handler(srv, ss)
}

func (s *Server) authorizeMethod(ctx context.Context, fullMethod string) error {
	if strings.HasPrefix(fullMethod, healthMethodBase) {
		return nil
	}
	if s.token == "" {
		return status.Error(codes.Unauthenticated, "unauthorized")
	}
	md, ok := metadata.FromIncomingContext(ctx)
	if !ok {
		return status.Error(codes.Unauthenticated, "unauthorized")
	}
	values := md.Get("authorization")
	for _, raw := range values {
		tok, hasBearer := bearerToken(raw)
		if hasBearer && subtle.ConstantTimeCompare([]byte(tok), []byte(s.token)) == 1 {
			return nil
		}
	}
	return status.Error(codes.Unauthenticated, "unauthorized")
}

func bearerToken(raw string) (string, bool) {
	scheme, rest, ok := strings.Cut(strings.TrimSpace(raw), " ")
	if !ok || !strings.EqualFold(scheme, "Bearer") {
		return "", false
	}
	tok := strings.TrimSpace(rest)
	return tok, tok != ""
}
