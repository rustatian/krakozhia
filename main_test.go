package main

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/json"
	"encoding/pem"
	"math/big"
	"net"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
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
	setOptionalReviewDeps(&cfg, nil, auditWF)
	if cfg.ReviewBranchSyncer != nil {
		t.Fatalf("expected nil ReviewBranchSyncer, got %+v", cfg.ReviewBranchSyncer)
	}
	if cfg.AuditWorkflow != nil {
		t.Fatalf("expected nil AuditWorkflow interface, got %+v", cfg.AuditWorkflow)
	}

	srv := server.New(cfg)
	defer srv.Close()

	if srv.Reviews().HasAuditWorkflow() {
		t.Fatal("expected HasAuditWorkflow to be false when KRAKOZHIA_TEMPORAL_ADDRESS is empty")
	}

	var enabledCfg server.Config
	setOptionalReviewDeps(&enabledCfg, new(githubsync.BranchClient), new(reviewwf.Client))
	if enabledCfg.ReviewBranchSyncer == nil {
		t.Fatal("expected non-nil ReviewBranchSyncer when concrete client is non-nil")
	}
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
		NotAfter:              now.Add(time.Hour),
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
