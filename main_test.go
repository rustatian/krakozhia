package main

import (
	"context"
	"io"
	"sync"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/credentials/insecure"
	healthpb "google.golang.org/grpc/health/grpc_health_v1"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
)

func TestBuildReviewAuditClientDisabled(t *testing.T) {
	t.Setenv("KRAKOZHIA_TEMPORAL_ADDRESS", "")

	auditWF, err := buildReviewAuditClient()
	if err != nil {
		t.Fatalf("buildReviewAuditClient: %v", err)
	}
	if auditWF != nil {
		t.Fatalf("expected nil auditWF when KRAKOZHIA_TEMPORAL_ADDRESS is empty, got %+v", auditWF)
	}

	var cfg server.Config
	setOptionalReviewDeps(&cfg, auditWF)
	if cfg.AuditWorkflow != nil {
		t.Fatalf("expected nil AuditWorkflow interface, got %+v", cfg.AuditWorkflow)
	}

	srv := server.New(cfg)
	defer srv.Close()

	if srv.Reviews().HasAuditWorkflow() {
		t.Fatal("expected HasAuditWorkflow to be false when KRAKOZHIA_TEMPORAL_ADDRESS is empty")
	}

	var enabledCfg server.Config
	setOptionalReviewDeps(&enabledCfg, new(reviewwf.Client))
	if enabledCfg.AuditWorkflow == nil {
		t.Fatal("expected non-nil AuditWorkflow when concrete client is non-nil")
	}
	enabledSrv := server.New(enabledCfg)
	defer enabledSrv.Close()
	if !enabledSrv.Reviews().HasAuditWorkflow() {
		t.Fatal("expected HasAuditWorkflow to be true when concrete AuditWorkflow is non-nil")
	}
}

func TestNormalizePublicAndHTTPURL(t *testing.T) {
	t.Parallel()

	publicCases := []struct {
		name    string
		raw     string
		want    string
		wantErr bool
	}{
		{name: "empty_defaults_to_localhost_http", raw: "", want: httpx.DefaultPublicURL},
		{name: "localhost_http_trailing_slash_trimmed", raw: "http://127.0.0.1:8080/", want: "http://127.0.0.1:8080"},
		{name: "krakozhia_scheme", raw: "krakozhia://", want: "krakozhia://"},
		{name: "krakozhia_scheme_uppercase", raw: "  KRAKOZHIA://  ", want: "krakozhia://"},
		{name: "krakozhia_triple_slash_rejected", raw: "krakozhia:///", wantErr: true},
		{name: "https_normalized", raw: "HTTPS://kb.lab.rustatian.me/", want: "https://kb.lab.rustatian.me"},
		{name: "missing_host_rejected", raw: "https://", wantErr: true},
	}
	for _, tc := range publicCases {
		t.Run("public_"+tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := normalizePublicURL(tc.raw)
			if (err != nil) != tc.wantErr {
				t.Fatalf("normalizePublicURL(%q) err = %v, wantErr %v", tc.raw, err, tc.wantErr)
			}
			if !tc.wantErr && got != tc.want {
				t.Fatalf("normalizePublicURL(%q) = %q, want %q", tc.raw, got, tc.want)
			}
		})
	}

	httpCases := []struct {
		name    string
		raw     string
		want    string
		wantErr bool
	}{
		{name: "empty", raw: "", want: ""},
		{name: "https_valid", raw: "https://temporal.lab.rustatian.me/", want: "https://temporal.lab.rustatian.me"},
		{name: "krakozhia_rejected_for_temporal_ui", raw: "krakozhia://", wantErr: true},
	}
	for _, tc := range httpCases {
		t.Run("http_"+tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := normalizeHTTPURL("KRAKOZHIA_TEMPORAL_UI_URL", tc.raw)
			if (err != nil) != tc.wantErr {
				t.Fatalf("normalizeHTTPURL(%q) err = %v, wantErr %v", tc.raw, err, tc.wantErr)
			}
			if !tc.wantErr && got != tc.want {
				t.Fatalf("normalizeHTTPURL(%q) = %q, want %q", tc.raw, got, tc.want)
			}
		})
	}
}

func TestParseOptionalBoolEnv(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		raw     string
		want    bool
		wantErr bool
	}{
		{name: "empty", raw: "", want: false},
		{name: "whitespace", raw: " \t ", want: false},
		{name: "true", raw: "true", want: true},
		{name: "false", raw: "false", want: false},
		{name: "one", raw: "1", want: true},
		{name: "zero", raw: "0", want: false},
		{name: "invalid", raw: "maybe", wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := parseOptionalBoolEnv("KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER", tc.raw)
			if (err != nil) != tc.wantErr {
				t.Fatalf("parseOptionalBoolEnv(%q) err = %v, wantErr %v", tc.raw, err, tc.wantErr)
			}
			if !tc.wantErr && got != tc.want {
				t.Fatalf("parseOptionalBoolEnv(%q) = %v, want %v", tc.raw, got, tc.want)
			}
		})
	}
}

func TestValidateServeOptions(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name           string
		temporalAddr   string
		workflowWorker bool
		wantErr        bool
	}{
		{name: "workflow_worker_without_temporal_rejected", workflowWorker: true, wantErr: true},
		{name: "workflow_worker_with_temporal_allowed", temporalAddr: "127.0.0.1:7233", workflowWorker: true},
		{name: "disabled_workflow_worker_without_temporal_allowed", workflowWorker: false},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := validateServeOptions(tc.temporalAddr, tc.workflowWorker)
			if (err != nil) != tc.wantErr {
				t.Fatalf("validateServeOptions err = %v, wantErr %v", err, tc.wantErr)
			}
		})
	}
}

func TestSinglePlaintextGRPCListener(t *testing.T) {
	t.Parallel()

	srv := server.New(server.Config{Version: "test-v1"})
	lis, grpcSrv, err := newGRPCListener(t.Context(), srv, "127.0.0.1:0")
	if err != nil {
		srv.Close()
		t.Fatalf("newGRPCListener: %v", err)
	}

	var wg sync.WaitGroup
	errCh := make(chan error, 1)
	serveGRPC(&wg, errCh, io.Discard, grpcSrv, lis, lis.Addr().String())
	t.Cleanup(func() {
		shutCtx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 5*time.Second)
		defer cancel()
		grpcSrv.Shutdown(shutCtx)
		wg.Wait()
		srv.Close()
		close(errCh)
		for sErr := range errCh {
			t.Errorf("grpc Serve error: %v", sErr)
		}
	})

	conn, err := grpc.NewClient(lis.Addr().String(), grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		t.Fatalf("dial plaintext: %v", err)
	}
	defer func() { _ = conn.Close() }()

	healthResp, err := healthpb.NewHealthClient(conn).Check(t.Context(), &healthpb.HealthCheckRequest{})
	if err != nil || healthResp.GetStatus() != healthpb.HealthCheckResponse_SERVING {
		t.Fatalf("health check = %v, %v; want SERVING", healthResp, err)
	}
	if _, err := pb.NewOpsServiceClient(conn).GetMeta(t.Context(), &pb.GetMetaRequest{}); err != nil {
		t.Fatalf("plaintext unauthenticated GetMeta: %v", err)
	}
}
