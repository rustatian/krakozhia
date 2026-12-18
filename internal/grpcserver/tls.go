package grpcserver

import (
	"cmp"
	"crypto/tls"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"strings"
	"sync"

	"google.golang.org/grpc/credentials"
)

type certReloader struct {
	certFile string
	keyFile  string
	logger   *slog.Logger

	mu       sync.RWMutex
	cert     *tls.Certificate
	certInfo os.FileInfo
	keyInfo  os.FileInfo
}

// NewTLSCredentials constructs HTTP/2 TLS transport credentials backed by certFile and keyFile
// and reloads the key pair automatically on TLS handshakes when the underlying files change.
func NewTLSCredentials(certFile, keyFile string, logger *slog.Logger) (credentials.TransportCredentials, error) {
	cleanCert := strings.TrimSpace(certFile)
	cleanKey := strings.TrimSpace(keyFile)
	if cleanCert == "" || cleanKey == "" {
		return nil, errors.New("tls cert and key paths are required")
	}

	r := &certReloader{
		certFile: cleanCert,
		keyFile:  cleanKey,
		logger:   cmp.Or(logger, slog.Default()),
	}
	cert, certInfo, keyInfo, err := r.loadPair()
	if err != nil {
		return nil, err
	}
	r.cert = cert
	r.certInfo = certInfo
	r.keyInfo = keyInfo

	return credentials.NewTLS(&tls.Config{
		MinVersion:     tls.VersionTLS12,
		NextProtos:     []string{"h2"},
		GetCertificate: r.getCertificate,
	}), nil
}

func (r *certReloader) loadPair() (*tls.Certificate, os.FileInfo, os.FileInfo, error) {
	// Stat before reading so a concurrent atomic swap cannot latch old key material under new metadata.
	certInfo, err := os.Stat(r.certFile)
	if err != nil {
		return nil, nil, nil, fmt.Errorf("stat grpc tls cert %q: %w", r.certFile, err)
	}
	keyInfo, err := os.Stat(r.keyFile)
	if err != nil {
		return nil, nil, nil, fmt.Errorf("stat grpc tls key %q: %w", r.keyFile, err)
	}
	cert, err := tls.LoadX509KeyPair(r.certFile, r.keyFile)
	if err != nil {
		return nil, nil, nil, fmt.Errorf("load grpc tls key pair: %w", err)
	}
	return &cert, certInfo, keyInfo, nil
}

func (r *certReloader) getCertificate(_ *tls.ClientHelloInfo) (*tls.Certificate, error) {
	certInfo, err := os.Stat(r.certFile)
	if err != nil {
		return r.cachedCert("grpc tls certificate stat failed; serving cached certificate", err), nil
	}
	keyInfo, err := os.Stat(r.keyFile)
	if err != nil {
		return r.cachedCert("grpc tls certificate stat failed; serving cached certificate", err), nil
	}

	r.mu.RLock()
	unchanged := sameFileSnapshot(r.certInfo, certInfo) && sameFileSnapshot(r.keyInfo, keyInfo)
	cached := r.cert
	r.mu.RUnlock()
	if unchanged {
		return cached, nil
	}

	r.mu.Lock()
	defer r.mu.Unlock()
	if sameFileSnapshot(r.certInfo, certInfo) && sameFileSnapshot(r.keyInfo, keyInfo) {
		return r.cert, nil
	}
	nextCert, nextCertInfo, nextKeyInfo, err := r.loadPair()
	if err != nil {
		r.logger.Warn("grpc tls certificate reload failed; serving cached certificate", "error", err)
		return r.cert, nil
	}
	r.cert = nextCert
	r.certInfo = nextCertInfo
	r.keyInfo = nextKeyInfo
	return r.cert, nil
}

func (r *certReloader) cachedCert(msg string, err error) *tls.Certificate {
	r.logger.Warn(msg, "error", err)
	r.mu.RLock()
	defer r.mu.RUnlock()
	return r.cert
}

func sameFileSnapshot(prev, cur os.FileInfo) bool {
	return prev != nil && cur != nil &&
		os.SameFile(prev, cur) &&
		prev.Size() == cur.Size() &&
		prev.ModTime().Equal(cur.ModTime())
}
