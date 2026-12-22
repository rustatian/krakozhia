package githubsync

import (
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	json "encoding/json/v2"
	"encoding/pem"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

func generateTestRSAKey(t *testing.T) (*rsa.PrivateKey, string, string) {
	t.Helper()
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatalf("rsa.GenerateKey: %v", err)
	}
	pkcs1Bytes := pem.EncodeToMemory(&pem.Block{
		Type:  "RSA PRIVATE KEY",
		Bytes: x509.MarshalPKCS1PrivateKey(key),
	})
	pkcs8DER, err := x509.MarshalPKCS8PrivateKey(key)
	if err != nil {
		t.Fatalf("x509.MarshalPKCS8PrivateKey: %v", err)
	}
	pkcs8Bytes := pem.EncodeToMemory(&pem.Block{
		Type:  "PRIVATE KEY",
		Bytes: pkcs8DER,
	})
	return key, string(pkcs1Bytes), string(pkcs8Bytes)
}

func verifyTestRS256JWT(t *testing.T, authHeader string, pub *rsa.PublicKey, wantAppID string, now time.Time) {
	t.Helper()
	token, ok := strings.CutPrefix(authHeader, "Bearer ")
	if !ok {
		t.Fatalf("Authorization header missing Bearer prefix: %q", authHeader)
	}
	parts := strings.Split(token, ".")
	if len(parts) != 3 {
		t.Fatalf("JWT parts count = %d, want 3", len(parts))
	}
	sig, err := base64.RawURLEncoding.DecodeString(parts[2])
	if err != nil {
		t.Fatalf("decode JWT signature: %v", err)
	}
	digest := sha256.Sum256([]byte(parts[0] + "." + parts[1]))
	if err := rsa.VerifyPKCS1v15(pub, crypto.SHA256, digest[:], sig); err != nil {
		t.Fatalf("RS256 signature verification failed: %v", err)
	}

	headerBytes, err := base64.RawURLEncoding.DecodeString(parts[0])
	if err != nil {
		t.Fatalf("decode JWT header: %v", err)
	}
	var header struct {
		Alg string `json:"alg"`
		Typ string `json:"typ"`
	}
	if err := json.Unmarshal(headerBytes, &header); err != nil {
		t.Fatalf("unmarshal JWT header: %v", err)
	}
	if header.Alg != "RS256" || header.Typ != "JWT" {
		t.Errorf("JWT header = %+v, want alg=RS256 typ=JWT", header)
	}

	claimsBytes, err := base64.RawURLEncoding.DecodeString(parts[1])
	if err != nil {
		t.Fatalf("decode JWT claims: %v", err)
	}
	var claims struct {
		ISS string `json:"iss"`
		IAT int64  `json:"iat"`
		EXP int64  `json:"exp"`
	}
	if err := json.Unmarshal(claimsBytes, &claims); err != nil {
		t.Fatalf("unmarshal JWT claims: %v", err)
	}
	wantIAT := now.UTC().Unix() - 60
	wantEXP := now.UTC().Unix() + 540
	if claims.ISS != wantAppID {
		t.Errorf("claims.iss = %q, want %q", claims.ISS, wantAppID)
	}
	if claims.IAT != wantIAT {
		t.Errorf("claims.iat = %d, want %d", claims.IAT, wantIAT)
	}
	if claims.EXP != wantEXP {
		t.Errorf("claims.exp = %d, want %d", claims.EXP, wantEXP)
	}
}

func TestAppTokenProviderJWTSigningAndRefresh(t *testing.T) {
	key, pkcs1PEM, pkcs8PEM := generateTestRSAKey(t)
	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)

	tests := []struct {
		name string
		pem  string
	}{
		{name: "PKCS1 PEM", pem: pkcs1PEM},
		{name: "PKCS8 PEM", pem: pkcs8PEM},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			var gotAuth string
			var gotAccept string
			var gotAPIVersion string
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method != http.MethodPost || r.URL.Path != "/app/installations/42/access_tokens" {
					http.Error(w, "unexpected request", http.StatusNotFound)
					return
				}
				gotAuth = r.Header.Get("Authorization")
				gotAccept = r.Header.Get("Accept")
				gotAPIVersion = r.Header.Get("X-Github-Api-Version")
				w.Header().Set("Content-Type", "application/json")
				fmt.Fprintf(w, `{"token":"install-tok-42","expires_at":%q}`, now.Add(time.Hour).Format(time.RFC3339))
			}))
			defer srv.Close()

			provider, err := NewAppTokenProvider(AppAuthConfig{
				AppID:         987654,
				PrivateKeyPEM: tc.pem,
				BaseURL:       srv.URL,
				HTTPClient:    srv.Client(),
				Now:           func() time.Time { return now },
			})
			if err != nil {
				t.Fatalf("NewAppTokenProvider: %v", err)
			}

			tok, err := provider.TokenForInstallation(t.Context(), 42)
			if err != nil {
				t.Fatalf("TokenForInstallation: %v", err)
			}
			if tok != "install-tok-42" {
				t.Errorf("token = %q, want %q", tok, "install-tok-42")
			}
			verifyTestRS256JWT(t, gotAuth, &key.PublicKey, "987654", now)
			if gotAccept != "application/vnd.github+json" {
				t.Errorf("Accept = %q, want application/vnd.github+json", gotAccept)
			}
			if gotAPIVersion != "2022-11-28" {
				t.Errorf("X-GitHub-Api-Version = %q, want 2022-11-28", gotAPIVersion)
			}
		})
	}
}

func TestAppTokenProviderCachesAndRefreshesBeforeExpiry(t *testing.T) {
	_, pkcs1PEM, _ := generateTestRSAKey(t)
	current := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	expiresAt := current.Add(time.Hour)
	var calls atomic.Int64

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/app/installations/7/access_tokens" {
			http.Error(w, "unexpected request", http.StatusNotFound)
			return
		}
		n := calls.Add(1)
		w.Header().Set("Content-Type", "application/json")
		fmt.Fprintf(w, `{"token":"tok-%d","expires_at":%q}`, n, expiresAt.Format(time.RFC3339))
	}))
	defer srv.Close()

	provider, err := NewAppTokenProvider(AppAuthConfig{
		AppID:         123,
		PrivateKeyPEM: pkcs1PEM,
		BaseURL:       srv.URL,
		HTTPClient:    srv.Client(),
		Now:           func() time.Time { return current },
	})
	if err != nil {
		t.Fatalf("NewAppTokenProvider: %v", err)
	}

	tok1, err := provider.TokenForInstallation(t.Context(), 7)
	if err != nil {
		t.Fatalf("first TokenForInstallation: %v", err)
	}
	tok2, err := provider.TokenForInstallation(t.Context(), 7)
	if err != nil {
		t.Fatalf("second TokenForInstallation: %v", err)
	}
	if tok1 != "tok-1" || tok2 != "tok-1" {
		t.Errorf("cached tokens = (%q, %q), want (tok-1, tok-1)", tok1, tok2)
	}
	if calls.Load() != 1 {
		t.Fatalf("POST count = %d, want 1", calls.Load())
	}

	// Exactly 5 minutes remaining stays cached.
	current = expiresAt.Add(-5 * time.Minute)
	tokAtBoundary, err := provider.TokenForInstallation(t.Context(), 7)
	if err != nil {
		t.Fatalf("boundary TokenForInstallation: %v", err)
	}
	if tokAtBoundary != "tok-1" || calls.Load() != 1 {
		t.Fatalf("at expires_at-5m got token=%q calls=%d, want tok-1 and 1", tokAtBoundary, calls.Load())
	}

	// Fewer than 5 minutes remaining triggers refresh.
	current = expiresAt.Add(-4 * time.Minute)
	expiresAt = current.Add(time.Hour)
	tok3, err := provider.TokenForInstallation(t.Context(), 7)
	if err != nil {
		t.Fatalf("refresh TokenForInstallation: %v", err)
	}
	if tok3 != "tok-2" {
		t.Errorf("refreshed token = %q, want tok-2", tok3)
	}
	if calls.Load() != 2 {
		t.Errorf("POST count after refresh = %d, want 2", calls.Load())
	}
}

func TestAppTokenProviderSupportsEscapedNewlinesPEM(t *testing.T) {
	key, pkcs1PEM, pkcs8PEM := generateTestRSAKey(t)
	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)

	tests := []struct {
		name string
		pem  string
	}{
		{name: "escaped PKCS1", pem: strings.ReplaceAll(pkcs1PEM, "\n", `\n`)},
		{name: "escaped PKCS8", pem: strings.ReplaceAll(pkcs8PEM, "\n", `\n`)},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			var gotAuth string
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				gotAuth = r.Header.Get("Authorization")
				w.Header().Set("Content-Type", "application/json")
				fmt.Fprintf(w, `{"token":"escaped-tok","expires_at":%q}`, now.Add(time.Hour).Format(time.RFC3339))
			}))
			defer srv.Close()

			provider, err := NewAppTokenProvider(AppAuthConfig{
				AppID:         55,
				PrivateKeyPEM: tc.pem,
				BaseURL:       srv.URL,
				HTTPClient:    srv.Client(),
				Now:           func() time.Time { return now },
			})
			if err != nil {
				t.Fatalf("NewAppTokenProvider: %v", err)
			}

			tok, err := provider.TokenForInstallation(t.Context(), 11)
			if err != nil {
				t.Fatalf("TokenForInstallation: %v", err)
			}
			if tok != "escaped-tok" {
				t.Errorf("token = %q, want escaped-tok", tok)
			}
			verifyTestRS256JWT(t, gotAuth, &key.PublicKey, "55", now)
		})
	}
}

func TestAppTokenProviderPaginationAndTokenForOwner(t *testing.T) {
	key, pkcs1PEM, _ := generateTestRSAKey(t)
	now := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	suspendedAt := time.Date(2026, 12, 20, 8, 0, 0, 0, time.UTC)

	var (
		authMu  sync.Mutex
		appAuth []string
	)
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/app/installations":
			authMu.Lock()
			appAuth = append(appAuth, r.Header.Get("Authorization"))
			authMu.Unlock()
			switch r.URL.Query().Get("page") {
			case "", "1":
				w.Header().Set("Link", fmt.Sprintf(`<%s/app/installations?per_page=100&page=2>; rel="next", <%s/app/installations?per_page=100&page=2>; rel="last"`, srv.URL, srv.URL))
				fmt.Fprint(w, `[{"id":101,"account":{"login":"Rustatian","type":"User"},"suspended_at":null}]`)
			case "2":
				fmt.Fprintf(w, `[{"id":202,"account":{"login":"suspended-org","type":"Organization"},"suspended_at":%q}]`, suspendedAt.Format(time.RFC3339))
			default:
				http.Error(w, "unexpected page", http.StatusBadRequest)
			}
		case r.Method == http.MethodPost && r.URL.Path == "/app/installations/101/access_tokens":
			authMu.Lock()
			appAuth = append(appAuth, r.Header.Get("Authorization"))
			authMu.Unlock()
			fmt.Fprintf(w, `{"token":"owner-tok-101","expires_at":%q}`, now.Add(time.Hour).Format(time.RFC3339))
		case r.Method == http.MethodGet && r.URL.Path == "/installation/repositories":
			if got := r.Header.Get("Authorization"); got != "Bearer owner-tok-101" {
				http.Error(w, "bad token", http.StatusUnauthorized)
				return
			}
			switch r.URL.Query().Get("page") {
			case "", "1":
				w.Header().Set("Link", fmt.Sprintf(`<%s/installation/repositories?per_page=100&page=2>; rel="next"`, srv.URL))
				fmt.Fprint(w, `{"total_count":2,"repositories":[{"full_name":"rustatian/krakozhia","name":"krakozhia","owner":{"login":"rustatian","type":"User"},"private":false,"archived":false,"default_branch":"main","html_url":"https://github.com/rustatian/krakozhia","description":"kb"}]}`)
			case "2":
				fmt.Fprint(w, `{"total_count":2,"repositories":[{"full_name":"rapira-rs/rapira","name":"","owner":{"login":"","type":"Organization"},"private":false,"archived":true,"default_branch":"main","html_url":"https://github.com/rapira-rs/rapira","description":"orm"}]}`)
			default:
				http.Error(w, "unexpected page", http.StatusBadRequest)
			}
		default:
			http.Error(w, "not found", http.StatusNotFound)
		}
	}))
	defer srv.Close()

	provider, err := NewAppTokenProvider(AppAuthConfig{
		AppID:         77,
		PrivateKeyPEM: pkcs1PEM,
		BaseURL:       srv.URL,
		HTTPClient:    srv.Client(),
		Now:           func() time.Time { return now },
	})
	if err != nil {
		t.Fatalf("NewAppTokenProvider: %v", err)
	}

	installs, err := provider.ListInstallations(t.Context())
	if err != nil {
		t.Fatalf("ListInstallations: %v", err)
	}
	if len(installs) != 2 {
		t.Fatalf("len(installs) = %d, want 2", len(installs))
	}
	if installs[0].ID != 101 || installs[0].AccountLogin != "Rustatian" || installs[0].AccountType != "User" || installs[0].SuspendedAt != nil {
		t.Errorf("installs[0] = %+v, unexpected", installs[0])
	}
	if installs[1].ID != 202 || installs[1].SuspendedAt == nil || !installs[1].SuspendedAt.Equal(suspendedAt) {
		t.Errorf("installs[1] = %+v, unexpected", installs[1])
	}

	repos, err := provider.ListInstallationRepos(t.Context(), 101)
	if err != nil {
		t.Fatalf("ListInstallationRepos: %v", err)
	}
	if len(repos) != 2 {
		t.Fatalf("len(repos) = %d, want 2", len(repos))
	}
	if repos[0].FullName != "rustatian/krakozhia" || repos[0].Owner != "rustatian" || repos[0].Name != "krakozhia" || repos[0].DefaultBranch != "main" {
		t.Errorf("repos[0] = %+v, unexpected", repos[0])
	}
	if repos[1].FullName != "rapira-rs/rapira" || repos[1].Owner != "rapira-rs" || repos[1].Name != "rapira" || !repos[1].Archived {
		t.Errorf("repos[1] = %+v, unexpected", repos[1])
	}

	tok, installID, err := provider.TokenForOwner(t.Context(), "rustatian")
	if err != nil {
		t.Fatalf("TokenForOwner(rustatian): %v", err)
	}
	if tok != "owner-tok-101" || installID != 101 {
		t.Errorf("TokenForOwner = (%q, %d), want (owner-tok-101, 101)", tok, installID)
	}

	if _, _, err := provider.TokenForOwner(t.Context(), "suspended-org"); err == nil {
		t.Errorf("TokenForOwner(suspended-org) succeeded, want error")
	}
	if _, _, err := provider.TokenForOwner(t.Context(), "missing-owner"); err == nil {
		t.Errorf("TokenForOwner(missing-owner) succeeded, want error")
	}

	authMu.Lock()
	captured := append([]string(nil), appAuth...)
	authMu.Unlock()
	if len(captured) == 0 {
		t.Fatal("expected captured App JWT Authorization headers")
	}
	for _, header := range captured {
		verifyTestRS256JWT(t, header, &key.PublicKey, "77", now)
	}
}

func TestAppTokenProviderRejectsInvalidConfigAndCrossHostNextLink(t *testing.T) {
	_, pkcs1PEM, _ := generateTestRSAKey(t)

	configTests := []struct {
		name string
		cfg  AppAuthConfig
	}{
		{name: "zero app id", cfg: AppAuthConfig{AppID: 0, PrivateKeyPEM: pkcs1PEM}},
		{name: "empty pem", cfg: AppAuthConfig{AppID: 1, PrivateKeyPEM: ""}},
		{name: "invalid pem", cfg: AppAuthConfig{AppID: 1, PrivateKeyPEM: "not-a-pem"}},
		{name: "invalid base url", cfg: AppAuthConfig{AppID: 1, PrivateKeyPEM: pkcs1PEM, BaseURL: "://bad"}},
	}
	for _, tc := range configTests {
		t.Run(tc.name, func(t *testing.T) {
			if _, err := NewAppTokenProvider(tc.cfg); err == nil {
				t.Fatalf("NewAppTokenProvider(%s) succeeded, want error", tc.name)
			}
		})
	}

	t.Run("cross-host next link rejected", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set("Link", `<https://attacker.example/app/installations?page=2>; rel="next"`)
			fmt.Fprint(w, `[]`)
		}))
		defer srv.Close()

		provider, err := NewAppTokenProvider(AppAuthConfig{
			AppID:         10,
			PrivateKeyPEM: pkcs1PEM,
			BaseURL:       srv.URL,
			HTTPClient:    srv.Client(),
		})
		if err != nil {
			t.Fatalf("NewAppTokenProvider: %v", err)
		}
		if _, err := provider.ListInstallations(t.Context()); err == nil {
			t.Fatalf("ListInstallations accepted cross-host next link, want error")
		}
	})
}
