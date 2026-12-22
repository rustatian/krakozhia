package main

import (
	"bytes"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/hmac"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"io"
	"math/big"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/credentials/insecure"
	healthpb "google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestHooksManifest(t *testing.T) {
	t.Parallel()

	rawHooks, err := os.ReadFile("hooks/hooks.json")
	if err != nil {
		t.Fatalf("read hooks.json: %v", err)
	}
	var hooks struct {
		Hooks map[string][]struct {
			Hooks []struct {
				Type    string   `json:"type"`
				Command string   `json:"command"`
				Args    []string `json:"args"`
				Timeout int      `json:"timeout"`
				Async   bool     `json:"async"`
			} `json:"hooks"`
		} `json:"hooks"`
	}
	if err := json.Unmarshal(rawHooks, &hooks); err != nil {
		t.Fatalf("unmarshal hooks.json: %v", err)
	}
	if len(hooks.Hooks["SessionStart"]) == 0 || len(hooks.Hooks["UserPromptSubmit"]) == 0 || len(hooks.Hooks["Stop"]) == 0 {
		t.Fatalf("expected SessionStart, UserPromptSubmit, and Stop hooks: %+v", hooks.Hooks)
	}
}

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

func writeMainTestCertPair(t *testing.T, dir string) (certPath, keyPath string) {
	t.Helper()

	priv, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatalf("generate key: %v", err)
	}
	now := time.Now().Add(-time.Hour)
	tmpl := &x509.Certificate{
		SerialNumber:          big.NewInt(1),
		Subject:               pkix.Name{CommonName: "localhost"},
		NotBefore:             now,
		NotAfter:              now.Add(2 * time.Hour),
		KeyUsage:              x509.KeyUsageDigitalSignature,
		ExtKeyUsage:           []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
		DNSNames:              []string{"localhost"},
		IPAddresses:           []net.IP{net.ParseIP("127.0.0.1")},
		BasicConstraintsValid: true,
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &priv.PublicKey, priv)
	if err != nil {
		t.Fatalf("create cert: %v", err)
	}
	keyDER, err := x509.MarshalECPrivateKey(priv)
	if err != nil {
		t.Fatalf("marshal key: %v", err)
	}
	certPath = filepath.Join(dir, "tls.crt")
	keyPath = filepath.Join(dir, "tls.key")
	if err := os.WriteFile(certPath, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}), 0o600); err != nil {
		t.Fatalf("write cert: %v", err)
	}
	if err := os.WriteFile(keyPath, pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: keyDER}), 0o600); err != nil {
		t.Fatalf("write key: %v", err)
	}
	return certPath, keyPath
}

func TestLoadGRPCTLSCredentials(t *testing.T) {
	dir := t.TempDir()
	certPath, keyPath := writeMainTestCertPair(t, dir)

	cases := []struct {
		name     string
		certFile string
		keyFile  string
		wantNil  bool
		wantErr  bool
	}{
		{name: "both_empty_returns_nil", certFile: "", keyFile: "", wantNil: true, wantErr: false},
		{name: "whitespace_both_returns_nil", certFile: "  ", keyFile: "\t", wantNil: true, wantErr: false},
		{name: "cert_only_returns_error", certFile: certPath, keyFile: "", wantErr: true},
		{name: "key_only_returns_error", certFile: "", keyFile: keyPath, wantErr: true},
		{name: "missing_file_returns_error", certFile: filepath.Join(dir, "missing.crt"), keyFile: keyPath, wantErr: true},
		{name: "valid_pair_returns_credentials", certFile: certPath, keyFile: keyPath, wantNil: false, wantErr: false},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			creds, err := loadGRPCTLSCredentials(tc.certFile, tc.keyFile, nil)
			if (err != nil) != tc.wantErr {
				t.Fatalf("loadGRPCTLSCredentials(%q, %q) err = %v, wantErr %v", tc.certFile, tc.keyFile, err, tc.wantErr)
			}
			if tc.wantErr {
				return
			}
			if (creds == nil) != tc.wantNil {
				t.Fatalf("creds == nil is %v, want %v", creds == nil, tc.wantNil)
			}
		})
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
		{name: "empty", raw: "", want: ""},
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
		grpcListen     string
		internalListen string
		temporalAddr   string
		workflowWorker bool
		wantErr        bool
	}{
		{name: "matching_ports_rejected", grpcListen: ":9090", internalListen: ":9090", wantErr: true},
		{name: "distinct_ports_allowed", grpcListen: ":9090", internalListen: ":9091"},
		{name: "workflow_worker_without_temporal_rejected", grpcListen: ":9090", workflowWorker: true, wantErr: true},
		{name: "workflow_worker_with_temporal_allowed", grpcListen: ":9090", temporalAddr: "127.0.0.1:7233", workflowWorker: true},
		{name: "disabled_workflow_worker_without_temporal_allowed", grpcListen: ":9090", workflowWorker: false},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := validateServeOptions(tc.grpcListen, tc.internalListen, tc.temporalAddr, tc.workflowWorker)
			if (err != nil) != tc.wantErr {
				t.Fatalf("validateServeOptions err = %v, wantErr %v", err, tc.wantErr)
			}
		})
	}
}

func TestDualGRPCListenersTLSAndInternalPlaintext(t *testing.T) {
	t.Parallel()

	const token = "dual-listener-token"
	dir := t.TempDir()
	certPath, keyPath := writeMainTestCertPair(t, dir)
	tlsCreds, err := loadGRPCTLSCredentials(certPath, keyPath, nil)
	if err != nil {
		t.Fatalf("loadGRPCTLSCredentials: %v", err)
	}
	certPEM, err := os.ReadFile(certPath)
	if err != nil {
		t.Fatalf("read cert: %v", err)
	}
	pool := x509.NewCertPool()
	if !pool.AppendCertsFromPEM(certPEM) {
		t.Fatal("failed to append test certificate")
	}

	t.Run("enabled_tls_and_plaintext", func(t *testing.T) {
		t.Parallel()
		srv := server.New(server.Config{Token: token, Version: "test-v1"})
		pair, err := newGRPCListenerPair(t.Context(), srv, token, "127.0.0.1:0", "127.0.0.1:0", tlsCreds)
		if err != nil {
			srv.Close()
			t.Fatalf("newGRPCListenerPair: %v", err)
		}

		var wg sync.WaitGroup
		errCh := make(chan error, 2)
		pair.serve(&wg, errCh, io.Discard)
		t.Cleanup(func() {
			shutCtx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 5*time.Second)
			defer cancel()
			pair.shutdown(shutCtx)
			wg.Wait()
			srv.Close()
			close(errCh)
			for sErr := range errCh {
				t.Errorf("grpc Serve error: %v", sErr)
			}
		})

		plainConn, err := grpc.NewClient(pair.internalLis.Addr().String(), grpc.WithTransportCredentials(insecure.NewCredentials()))
		if err != nil {
			t.Fatalf("dial plain: %v", err)
		}
		defer func() { _ = plainConn.Close() }()

		healthResp, err := healthpb.NewHealthClient(plainConn).Check(t.Context(), &healthpb.HealthCheckRequest{})
		if err != nil || healthResp.GetStatus() != healthpb.HealthCheckResponse_SERVING {
			t.Fatalf("plain health check = %v, %v; want SERVING", healthResp, err)
		}

		plainOps := pb.NewOpsServiceClient(plainConn)
		if _, err := plainOps.GetMeta(t.Context(), &pb.GetMetaRequest{}); status.Code(err) != codes.Unauthenticated {
			t.Fatalf("plain unauthenticated GetMeta code = %s (%v), want Unauthenticated", status.Code(err), err)
		}
		authedCtx := metadata.NewOutgoingContext(t.Context(), metadata.Pairs("authorization", "Bearer "+token))
		if _, err := plainOps.GetMeta(authedCtx, &pb.GetMetaRequest{}); err != nil {
			t.Fatalf("plain authenticated GetMeta: %v", err)
		}

		tlsConn, err := grpc.NewClient(pair.externalLis.Addr().String(), grpc.WithTransportCredentials(credentials.NewClientTLSFromCert(pool, "localhost")))
		if err != nil {
			t.Fatalf("dial tls: %v", err)
		}
		defer func() { _ = tlsConn.Close() }()
		if _, err := pb.NewOpsServiceClient(tlsConn).GetMeta(authedCtx, &pb.GetMetaRequest{}); err != nil {
			t.Fatalf("tls authenticated GetMeta: %v", err)
		}

		badPlainConn, err := grpc.NewClient(pair.externalLis.Addr().String(), grpc.WithTransportCredentials(insecure.NewCredentials()))
		if err != nil {
			t.Fatalf("dial tls with plaintext: %v", err)
		}
		defer func() { _ = badPlainConn.Close() }()
		callCtx, cancel := context.WithTimeout(authedCtx, 2*time.Second)
		defer cancel()
		if _, err := pb.NewOpsServiceClient(badPlainConn).GetMeta(callCtx, &pb.GetMetaRequest{}); err == nil {
			t.Fatal("expected plaintext call to TLS listener to fail")
		}
	})

	t.Run("disabled_internal_listener", func(t *testing.T) {
		t.Parallel()
		srv := server.New(server.Config{Token: token, Version: "test-v1"})
		pair, err := newGRPCListenerPair(t.Context(), srv, token, "127.0.0.1:0", "", tlsCreds)
		if err != nil {
			srv.Close()
			t.Fatalf("newGRPCListenerPair: %v", err)
		}
		if pair.internalSrv != nil || pair.internalLis != nil {
			pair.shutdown(t.Context())
			srv.Close()
			t.Fatalf("expected nil internal server and listener when disabled, got %+v", pair)
		}
		var wg sync.WaitGroup
		errCh := make(chan error, 1)
		pair.serve(&wg, errCh, io.Discard)
		tlsConn, err := grpc.NewClient(pair.externalLis.Addr().String(), grpc.WithTransportCredentials(credentials.NewClientTLSFromCert(pool, "localhost")))
		if err != nil {
			pair.shutdown(t.Context())
			wg.Wait()
			srv.Close()
			t.Fatalf("dial tls: %v", err)
		}
		healthResp, err := healthpb.NewHealthClient(tlsConn).Check(t.Context(), &healthpb.HealthCheckRequest{})
		_ = tlsConn.Close()
		if err != nil || healthResp.GetStatus() != healthpb.HealthCheckResponse_SERVING {
			pair.shutdown(t.Context())
			wg.Wait()
			srv.Close()
			t.Fatalf("external tls health check = %v, %v; want SERVING", healthResp, err)
		}
		shutCtx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 5*time.Second)
		defer cancel()
		pair.shutdown(shutCtx)
		wg.Wait()
		srv.Close()
		close(errCh)
		for sErr := range errCh {
			t.Errorf("grpc Serve error: %v", sErr)
		}
	})
}

type noopDeliveryStore struct{}

func (noopDeliveryStore) InsertWebhookDelivery(context.Context, store.GitHubWebhookDelivery) (bool, error) {
	return true, nil
}

func (noopDeliveryStore) FinishWebhookDelivery(context.Context, string, string) error {
	return nil
}

type noopWebhookProcessor struct{}

func (noopWebhookProcessor) Process(context.Context, string, string, []byte) (string, string, error) {
	return "ok", "", nil
}

func generateMainTestRSAKeyPEM(t *testing.T) string {
	t.Helper()
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatalf("generate rsa key: %v", err)
	}
	return string(pem.EncodeToMemory(&pem.Block{
		Type:  "RSA PRIVATE KEY",
		Bytes: x509.MarshalPKCS1PrivateKey(key),
	}))
}

func TestMainWebhookServerStartupFailClosedAndShutdown(t *testing.T) {
	keyPEM := generateMainTestRSAKeyPEM(t)

	t.Run("buildGitHubSyncer_validation", func(t *testing.T) {
		cases := []struct {
			name        string
			appID       string
			appKey      string
			owners      string
			repos       string
			interval    string
			wantErr     bool
			wantNilSync bool
		}{
			{
				name:    "app_creds_without_allowed_owners_fails_closed",
				appID:   "12345",
				appKey:  keyPEM,
				owners:  "",
				wantErr: true,
			},
			{
				name:    "app_id_without_private_key_fails",
				appID:   "12345",
				appKey:  "",
				owners:  "rustatian",
				wantErr: true,
			},
			{
				name:    "private_key_without_app_id_fails",
				appID:   "",
				appKey:  keyPEM,
				owners:  "rustatian",
				wantErr: true,
			},
			{
				name:    "invalid_app_id_fails",
				appID:   "abc",
				appKey:  keyPEM,
				owners:  "rustatian",
				wantErr: true,
			},
			{
				name:     "invalid_reconcile_interval_fails",
				appID:    "12345",
				appKey:   keyPEM,
				owners:   "rustatian",
				interval: "0s",
				wantErr:  true,
			},
			{
				name:     "valid_app_config_succeeds",
				appID:    "12345",
				appKey:   keyPEM,
				owners:   "rustatian",
				repos:    "rustatian/krakozhia",
				interval: "15m",
			},
		}

		for _, tc := range cases {
			t.Run(tc.name, func(t *testing.T) {
				t.Setenv("KRAKOZHIA_GITHUB_APP_ID", tc.appID)
				t.Setenv("KRAKOZHIA_GITHUB_APP_PRIVATE_KEY", tc.appKey)
				t.Setenv("KRAKOZHIA_GITHUB_ALLOWED_OWNERS", tc.owners)
				t.Setenv("KRAKOZHIA_GITHUB_ALLOWED_REPOS", tc.repos)
				t.Setenv("KRAKOZHIA_GITHUB_RECONCILE_INTERVAL", tc.interval)
				t.Setenv("KRAKOZHIA_GITHUB_OWNERS", "")
				t.Setenv("KRAKOZHIA_GITHUB_REPOS", "")
				t.Setenv("KRAKOZHIA_GITHUB_TOKEN", "")
				t.Setenv("KRAKOZHIA_GITHUB_TOKENS", "")

				syncer, err := buildGitHubSyncer(nil, nil, nil)
				if (err != nil) != tc.wantErr {
					t.Fatalf("buildGitHubSyncer() err = %v, wantErr %v", err, tc.wantErr)
				}
				if tc.wantErr {
					return
				}
				if (syncer == nil) != tc.wantNilSync {
					t.Fatalf("syncer == nil is %v, want %v", syncer == nil, tc.wantNilSync)
				}
			})
		}
	})

	t.Run("webhook_http_server_isolation_and_shutdown", func(t *testing.T) {
		const secret = "test-webhook-secret"
		allowlist, err := githubsync.ParseAllowlist("rustatian", "", true)
		if err != nil {
			t.Fatalf("ParseAllowlist: %v", err)
		}
		wh, err := githubsync.NewWebhookHandler(githubsync.WebhookConfig{
			Secret:        secret,
			Allowlist:     allowlist,
			DeliveryStore: noopDeliveryStore{},
			Processor:     noopWebhookProcessor{},
		})
		if err != nil {
			t.Fatalf("NewWebhookHandler: %v", err)
		}

		srv := newWebhookHTTPServer("127.0.0.1:0", wh)
		if srv.ReadHeaderTimeout != 5*time.Second {
			t.Fatalf("ReadHeaderTimeout = %v, want 5s", srv.ReadHeaderTimeout)
		}
		if srv.ReadTimeout != 10*time.Second {
			t.Fatalf("ReadTimeout = %v, want 10s", srv.ReadTimeout)
		}
		if srv.WriteTimeout != 10*time.Second {
			t.Fatalf("WriteTimeout = %v, want 10s", srv.WriteTimeout)
		}
		if srv.MaxHeaderBytes != 1<<16 {
			t.Fatalf("MaxHeaderBytes = %d, want %d", srv.MaxHeaderBytes, 1<<16)
		}

		lis, err := (&net.ListenConfig{}).Listen(t.Context(), "tcp", srv.Addr)
		if err != nil {
			t.Fatalf("listen: %v", err)
		}
		var wg sync.WaitGroup
		wg.Go(func() {
			_ = srv.Serve(lis)
		})
		baseURL := "http://" + lis.Addr().String()
		client := &http.Client{Timeout: 5 * time.Second}

		payload := []byte(`{"zen":"Keep it logically awesome."}`)
		mac := hmac.New(sha256.New, []byte(secret))
		mac.Write(payload)
		sig := "sha256=" + hex.EncodeToString(mac.Sum(nil))

		req, err := http.NewRequestWithContext(t.Context(), http.MethodPost, baseURL+"/webhooks/github", bytes.NewReader(payload))
		if err != nil {
			t.Fatalf("new request: %v", err)
		}
		req.Header.Set("X-Github-Event", "ping")
		req.Header.Set("X-Github-Delivery", "deliv-1")
		req.Header.Set("X-Hub-Signature-256", sig)
		req.Header.Set("Accept-Encoding", "gzip")
		resp, err := client.Do(req)
		if err != nil {
			t.Fatalf("POST /webhooks/github: %v", err)
		}
		_, _ = io.Copy(io.Discard, resp.Body)
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusOK {
			t.Fatalf("POST /webhooks/github status = %d, want 200", resp.StatusCode)
		}
		if resp.Header.Get("Content-Encoding") == "gzip" {
			t.Fatal("webhook server must not apply gzip middleware")
		}

		for _, path := range []string{"/mcp", "/healthz", "/metrics"} {
			getReq, err := http.NewRequestWithContext(t.Context(), http.MethodGet, baseURL+path, http.NoBody)
			if err != nil {
				t.Fatalf("new GET %s: %v", path, err)
			}
			getResp, err := client.Do(getReq)
			if err != nil {
				t.Fatalf("GET %s: %v", path, err)
			}
			_, _ = io.Copy(io.Discard, getResp.Body)
			_ = getResp.Body.Close()
			if getResp.StatusCode != http.StatusNotFound {
				t.Fatalf("GET %s status = %d, want 404", path, getResp.StatusCode)
			}
		}
		client.CloseIdleConnections()

		shutCtx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 5*time.Second)
		defer cancel()
		if err := srv.Shutdown(shutCtx); err != nil {
			t.Fatalf("Shutdown: %v", err)
		}
		wg.Wait()
	})
}

func TestHydrationSyncFunc(t *testing.T) {
	t.Parallel()

	sentinel := errors.New("sync failed")
	cases := []struct {
		name    string
		syncFn  func(context.Context, string) (githubsync.SyncSummary, error)
		wantErr string
		wantIs  error
	}{
		{
			name:   "nil_sync_fn_is_noop",
			syncFn: nil,
		},
		{
			name: "returns_direct_error",
			syncFn: func(context.Context, string) (githubsync.SyncSummary, error) {
				return githubsync.SyncSummary{Errors: []string{"ignored"}}, sentinel
			},
			wantIs: sentinel,
		},
		{
			name: "returns_joined_summary_errors_when_err_is_nil",
			syncFn: func(context.Context, string) (githubsync.SyncSummary, error) {
				return githubsync.SyncSummary{Errors: []string{"owner: token missing", "repo: 502"}}, nil
			},
			wantErr: "owner: token missing; repo: 502",
		},
		{
			name: "returns_nil_when_sync_succeeds_cleanly",
			syncFn: func(context.Context, string) (githubsync.SyncSummary, error) {
				return githubsync.SyncSummary{ReposScanned: 1}, nil
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			fn := hydrationSyncFunc(tc.syncFn)
			err := fn(t.Context(), "rustatian/krakozhia")
			switch {
			case tc.wantIs != nil:
				if !errors.Is(err, tc.wantIs) {
					t.Fatalf("err = %v, want errors.Is(%v)", err, tc.wantIs)
				}
			case tc.wantErr != "":
				if err == nil || err.Error() != tc.wantErr {
					t.Fatalf("err = %v, want %q", err, tc.wantErr)
				}
			default:
				if err != nil {
					t.Fatalf("unexpected err = %v", err)
				}
			}
		})
	}
}

func TestHydrationReconcileFuncSurfacesSummaryErrors(t *testing.T) {
	t.Parallel()

	sentinel := errors.New("api unreachable")
	cases := []struct {
		name      string
		syncAllFn func(context.Context) (githubsync.SyncSummary, error)
		wantIs    error
		wantErr   string
	}{
		{
			name: "returns_direct_error",
			syncAllFn: func(context.Context) (githubsync.SyncSummary, error) {
				return githubsync.SyncSummary{Errors: []string{"ignored"}}, sentinel
			},
			wantIs: sentinel,
		},
		{
			name: "returns_joined_summary_errors_when_err_is_nil",
			syncAllFn: func(context.Context) (githubsync.SyncSummary, error) {
				return githubsync.SyncSummary{Errors: []string{"org: rate limited", "repo: 500"}}, nil
			},
			wantErr: "org: rate limited; repo: 500",
		},
		{
			name: "returns_nil_when_reconcile_succeeds",
			syncAllFn: func(context.Context) (githubsync.SyncSummary, error) {
				return githubsync.SyncSummary{ReposScanned: 3}, nil
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			fn := hydrationReconcileFunc(tc.syncAllFn)
			err := fn(t.Context())
			switch {
			case tc.wantIs != nil:
				if !errors.Is(err, tc.wantIs) {
					t.Fatalf("err = %v, want errors.Is(%v)", err, tc.wantIs)
				}
			case tc.wantErr != "":
				if err == nil || err.Error() != tc.wantErr {
					t.Fatalf("err = %v, want %q", err, tc.wantErr)
				}
			default:
				if err != nil {
					t.Fatalf("unexpected err = %v", err)
				}
			}
		})
	}
}
