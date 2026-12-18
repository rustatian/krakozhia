package grpcserver

import (
	"bytes"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"errors"
	"log/slog"
	"math/big"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/peer"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
)

type syncBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *syncBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(p)
}

func (b *syncBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

func generateTestCertPEM(t *testing.T, serial int64) (certPEM, keyPEM []byte, cert *x509.Certificate) {
	t.Helper()

	priv, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatalf("generate key: %v", err)
	}
	now := time.Now().Add(-time.Hour)
	tmpl := &x509.Certificate{
		SerialNumber:          big.NewInt(serial),
		Subject:               pkix.Name{CommonName: "localhost"},
		NotBefore:             now,
		NotAfter:              now.Add(24 * time.Hour),
		KeyUsage:              x509.KeyUsageDigitalSignature | x509.KeyUsageKeyEncipherment | x509.KeyUsageCertSign,
		ExtKeyUsage:           []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
		DNSNames:              []string{"localhost"},
		IPAddresses:           []net.IP{net.ParseIP("127.0.0.1")},
		IsCA:                  true,
		BasicConstraintsValid: true,
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &priv.PublicKey, priv)
	if err != nil {
		t.Fatalf("create certificate: %v", err)
	}
	parsed, err := x509.ParseCertificate(der)
	if err != nil {
		t.Fatalf("parse certificate: %v", err)
	}
	keyDER, err := x509.MarshalECPrivateKey(priv)
	if err != nil {
		t.Fatalf("marshal private key: %v", err)
	}

	certOut := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
	keyOut := pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: keyDER})
	return certOut, keyOut, parsed
}

func TestNewTLSCredentialsValidation(t *testing.T) {
	tmp := t.TempDir()
	certA, keyA, _ := generateTestCertPEM(t, 1)
	_, keyB, _ := generateTestCertPEM(t, 2)

	certAPath := filepath.Join(tmp, "certA.crt")
	keyAPath := filepath.Join(tmp, "keyA.key")
	keyBPath := filepath.Join(tmp, "keyB.key")
	badPEMPath := filepath.Join(tmp, "bad.pem")

	for _, f := range []struct {
		path string
		data []byte
	}{
		{path: certAPath, data: certA},
		{path: keyAPath, data: keyA},
		{path: keyBPath, data: keyB},
		{path: badPEMPath, data: []byte("not-a-valid-pem")},
	} {
		if err := os.WriteFile(f.path, f.data, 0o600); err != nil {
			t.Fatalf("write %s: %v", f.path, err)
		}
	}

	cases := []struct {
		name     string
		certFile string
		keyFile  string
		wantErr  bool
	}{
		{name: "valid_pair", certFile: certAPath, keyFile: keyAPath, wantErr: false},
		{name: "both_empty", certFile: "", keyFile: "", wantErr: true},
		{name: "whitespace_cert", certFile: "   ", keyFile: keyAPath, wantErr: true},
		{name: "whitespace_key", certFile: certAPath, keyFile: "\t", wantErr: true},
		{name: "missing_cert_file", certFile: filepath.Join(tmp, "missing.crt"), keyFile: keyAPath, wantErr: true},
		{name: "missing_key_file", certFile: certAPath, keyFile: filepath.Join(tmp, "missing.key"), wantErr: true},
		{name: "invalid_pem", certFile: badPEMPath, keyFile: keyAPath, wantErr: true},
		{name: "mismatched_key_pair", certFile: certAPath, keyFile: keyBPath, wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			creds, err := NewTLSCredentials(tc.certFile, tc.keyFile, nil)
			if (err != nil) != tc.wantErr {
				t.Fatalf("NewTLSCredentials(%q, %q) err = %v, wantErr %v", tc.certFile, tc.keyFile, err, tc.wantErr)
			}
			if !tc.wantErr && creds == nil {
				t.Fatal("expected non-nil TransportCredentials")
			}
		})
	}
}

func startTLSServerForTest(t *testing.T, certFile, keyFile string, logger *slog.Logger) string {
	t.Helper()

	creds, err := NewTLSCredentials(certFile, keyFile, logger)
	if err != nil {
		t.Fatalf("NewTLSCredentials: %v", err)
	}
	srv := server.New(server.Config{Token: testGRPCToken, Version: "test-tls"})
	grpcSrv := New(Config{
		Server:         srv,
		Token:          testGRPCToken,
		TLSCredentials: creds,
	})
	var lc net.ListenConfig
	lis, err := lc.Listen(t.Context(), "tcp", "127.0.0.1:0")
	if err != nil {
		srv.Close()
		t.Fatalf("listen tcp: %v", err)
	}
	serveDone := make(chan error, 1)
	go func() {
		serveDone <- grpcSrv.Serve(lis)
	}()

	t.Cleanup(func() {
		shutCtx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 5*time.Second)
		defer cancel()
		grpcSrv.Shutdown(shutCtx)
		srv.Close()
		_ = lis.Close()
		if serveErr := <-serveDone; serveErr != nil && !errors.Is(serveErr, grpc.ErrServerStopped) {
			t.Errorf("grpc Serve error: %v", serveErr)
		}
	})

	return lis.Addr().String()
}

func dialAndCheckPeerSerial(t *testing.T, target string, trustedCert *x509.Certificate, wantSerial int64) {
	t.Helper()

	pool := x509.NewCertPool()
	pool.AddCert(trustedCert)

	conn, err := grpc.NewClient(
		target,
		grpc.WithTransportCredentials(credentials.NewTLS(&tls.Config{
			RootCAs:    pool,
			ServerName: "localhost",
			MinVersion: tls.VersionTLS12,
		})),
	)
	if err != nil {
		t.Fatalf("grpc.NewClient: %v", err)
	}
	defer func() { _ = conn.Close() }()

	callCtx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()

	var p peer.Peer
	resp, err := pb.NewOpsServiceClient(conn).GetMeta(
		authedCtx(callCtx, testGRPCToken),
		&pb.GetMetaRequest{},
		grpc.Peer(&p),
	)
	if err != nil {
		t.Fatalf("GetMeta: %v", err)
	}
	if resp.GetVersion() != "test-tls" {
		t.Fatalf("GetMeta.Version = %q, want %q", resp.GetVersion(), "test-tls")
	}
	tlsInfo, ok := p.AuthInfo.(credentials.TLSInfo)
	if !ok {
		t.Fatalf("peer AuthInfo = %T, want credentials.TLSInfo", p.AuthInfo)
	}
	if tlsInfo.State.NegotiatedProtocol != "h2" {
		t.Fatalf("NegotiatedProtocol = %q, want h2", tlsInfo.State.NegotiatedProtocol)
	}
	if len(tlsInfo.State.PeerCertificates) == 0 {
		t.Fatal("expected peer certificate")
	}
	if got := tlsInfo.State.PeerCertificates[0].SerialNumber.Int64(); got != wantSerial {
		t.Fatalf("presented certificate serial = %d, want %d", got, wantSerial)
	}
}

func TestServerTLSHandshakeAndHotReload(t *testing.T) {
	certA, keyA, parsedA := generateTestCertPEM(t, 1)
	certB, keyB, parsedB := generateTestCertPEM(t, 2)

	t.Run("direct_file_rotation_and_fallback_cache", func(t *testing.T) {
		tmp := t.TempDir()
		certPath := filepath.Join(tmp, "tls.crt")
		keyPath := filepath.Join(tmp, "tls.key")
		if err := os.WriteFile(certPath, certA, 0o600); err != nil {
			t.Fatalf("write certA: %v", err)
		}
		if err := os.WriteFile(keyPath, keyA, 0o600); err != nil {
			t.Fatalf("write keyA: %v", err)
		}

		var logs syncBuffer
		logger := slog.New(slog.NewTextHandler(&logs, nil))
		addr := startTLSServerForTest(t, certPath, keyPath, logger)

		// Verify initial TLS handshake presents cert A (serial 1).
		dialAndCheckPeerSerial(t, addr, parsedA, 1)

		// Verify plaintext connections are rejected on the TLS listener.
		plainConn, err := grpc.NewClient(addr, grpc.WithTransportCredentials(insecure.NewCredentials()))
		if err != nil {
			t.Fatalf("grpc.NewClient plaintext: %v", err)
		}
		plainCtx, cancelPlain := context.WithTimeout(t.Context(), 2*time.Second)
		_, plainErr := pb.NewOpsServiceClient(plainConn).GetMeta(authedCtx(plainCtx, testGRPCToken), &pb.GetMetaRequest{})
		cancelPlain()
		_ = plainConn.Close()
		if plainErr == nil {
			t.Fatal("expected plaintext RPC against TLS server to fail")
		}

		// Rotate cert+key on disk and advance timestamps deterministically.
		baseTime := time.Now().Add(2 * time.Second)
		if err := os.WriteFile(certPath, certB, 0o600); err != nil {
			t.Fatalf("write certB: %v", err)
		}
		if err := os.WriteFile(keyPath, keyB, 0o600); err != nil {
			t.Fatalf("write keyB: %v", err)
		}
		if err := os.Chtimes(certPath, baseTime, baseTime); err != nil {
			t.Fatalf("chtimes certB: %v", err)
		}
		if err := os.Chtimes(keyPath, baseTime, baseTime); err != nil {
			t.Fatalf("chtimes keyB: %v", err)
		}

		dialAndCheckPeerSerial(t, addr, parsedB, 2)

		// Corrupt the key file on disk and confirm the cached cert B remains in service.
		corruptTime := baseTime.Add(2 * time.Second)
		if err := os.WriteFile(keyPath, []byte("corrupt-key-pem"), 0o600); err != nil {
			t.Fatalf("write corrupt key: %v", err)
		}
		if err := os.Chtimes(keyPath, corruptTime, corruptTime); err != nil {
			t.Fatalf("chtimes corrupt key: %v", err)
		}

		dialAndCheckPeerSerial(t, addr, parsedB, 2)
		if !strings.Contains(logs.String(), "grpc tls certificate reload failed") {
			t.Fatalf("expected reload failure warning in logs, got %q", logs.String())
		}
	})

	if runtime.GOOS != "windows" {
		t.Run("kubelet_symlink_swap", func(t *testing.T) {
			tmp := t.TempDir()
			dirV1 := filepath.Join(tmp, "..v1")
			dirV2 := filepath.Join(tmp, "..v2")
			for _, d := range []string{dirV1, dirV2} {
				if err := os.MkdirAll(d, 0o755); err != nil {
					t.Fatalf("mkdir %s: %v", d, err)
				}
			}
			if err := os.WriteFile(filepath.Join(dirV1, "tls.crt"), certA, 0o600); err != nil {
				t.Fatalf("write v1 cert: %v", err)
			}
			if err := os.WriteFile(filepath.Join(dirV1, "tls.key"), keyA, 0o600); err != nil {
				t.Fatalf("write v1 key: %v", err)
			}
			if err := os.WriteFile(filepath.Join(dirV2, "tls.crt"), certB, 0o600); err != nil {
				t.Fatalf("write v2 cert: %v", err)
			}
			if err := os.WriteFile(filepath.Join(dirV2, "tls.key"), keyB, 0o600); err != nil {
				t.Fatalf("write v2 key: %v", err)
			}

			dataLink := filepath.Join(tmp, "..data")
			if err := os.Symlink("..v1", dataLink); err != nil {
				t.Fatalf("symlink ..data -> ..v1: %v", err)
			}
			certLink := filepath.Join(tmp, "tls.crt")
			keyLink := filepath.Join(tmp, "tls.key")
			if err := os.Symlink(filepath.Join("..data", "tls.crt"), certLink); err != nil {
				t.Fatalf("symlink tls.crt: %v", err)
			}
			if err := os.Symlink(filepath.Join("..data", "tls.key"), keyLink); err != nil {
				t.Fatalf("symlink tls.key: %v", err)
			}

			addr := startTLSServerForTest(t, certLink, keyLink, nil)
			dialAndCheckPeerSerial(t, addr, parsedA, 1)

			// Atomic ..data_tmp -> ..data swap matches kubelet projected Secret updates.
			nextLink := filepath.Join(tmp, "..data_tmp")
			if err := os.Symlink("..v2", nextLink); err != nil {
				t.Fatalf("symlink ..data_tmp -> ..v2: %v", err)
			}
			if err := os.Rename(nextLink, dataLink); err != nil {
				t.Fatalf("atomic rename ..data_tmp -> ..data: %v", err)
			}

			dialAndCheckPeerSerial(t, addr, parsedB, 2)
		})
	}
}
