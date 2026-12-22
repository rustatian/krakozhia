package githubsync

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"strings"
	"sync"
	"testing"
	"time"

	"golang.org/x/time/rate"

	"github.com/rustatian/krakozhia/internal/store"
)

const testWebhookSecret = "test-webhook-secret-value"

type metricCall struct {
	event  string
	result string
}

type fakeWebhookDeliveryStore struct {
	mu          sync.Mutex
	insertCalls []store.GitHubWebhookDelivery
	finishCalls []struct {
		deliveryID string
		errText    string
	}
	inserted  bool
	insertErr error
	finishErr error
}

func newFakeDeliveryStore() *fakeWebhookDeliveryStore {
	return &fakeWebhookDeliveryStore{inserted: true}
}

func (f *fakeWebhookDeliveryStore) InsertWebhookDelivery(_ context.Context, d store.GitHubWebhookDelivery) (bool, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.insertCalls = append(f.insertCalls, d)
	if f.insertErr != nil {
		return false, f.insertErr
	}
	return f.inserted, nil
}

func (f *fakeWebhookDeliveryStore) FinishWebhookDelivery(_ context.Context, deliveryID, errText string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.finishCalls = append(f.finishCalls, struct {
		deliveryID string
		errText    string
	}{deliveryID: deliveryID, errText: errText})
	return f.finishErr
}

func (f *fakeWebhookDeliveryStore) insertCount() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return len(f.insertCalls)
}

func (f *fakeWebhookDeliveryStore) lastFinish() (deliveryID, errText string, ok bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.finishCalls) == 0 {
		return "", "", false
	}
	last := f.finishCalls[len(f.finishCalls)-1]
	return last.deliveryID, last.errText, true
}

type fakeWebhookProcessor struct {
	mu        sync.Mutex
	calls     int
	lastEvent string
	lastID    string
	result    string
	repo      string
	err       error
	fn        func(ctx context.Context, event, deliveryID string, payload []byte) (string, string, error)
}

func (p *fakeWebhookProcessor) Process(ctx context.Context, event, deliveryID string, payload []byte) (string, string, error) {
	p.mu.Lock()
	p.calls++
	p.lastEvent = event
	p.lastID = deliveryID
	fn := p.fn
	res := p.result
	repo := p.repo
	err := p.err
	p.mu.Unlock()
	if fn != nil {
		return fn(ctx, event, deliveryID, payload)
	}
	if res == "" {
		res = "ok"
	}
	return res, repo, err
}

func (p *fakeWebhookProcessor) callCount() int {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.calls
}

func signWebhookBody(secret string, body []byte) string {
	mac := hmac.New(sha256.New, []byte(secret))
	mac.Write(body)
	return "sha256=" + hex.EncodeToString(mac.Sum(nil))
}

func TestWebhookHandlerSecurityAndStatusCodes(t *testing.T) {
	allow, err := ParseAllowlist("rustatian, rapira-rs", "rustatian/krakozhia", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}

	oversized := bytes.Repeat([]byte("a"), (5<<20)+1)
	validPing := []byte(`{"zen":"keep it simple"}`)
	allowedPR := []byte(`{"action":"opened","repository":{"full_name":"rustatian/krakozhia"},"installation":{"account":{"login":"rustatian"}}}`)
	disallowedInstall := []byte(`{"action":"created","installation":{"account":{"login":"attacker"}}}`)
	disallowedRepo := []byte(`{"action":"opened","repository":{"full_name":"rustatian/private-secret"},"installation":{"account":{"login":"rustatian"}}}`)
	crossTenantRepo := []byte(`{"action":"opened","repository":{"full_name":"attacker/krakozhia"},"installation":{"account":{"login":"attacker"}}}`)

	tests := []struct {
		name           string
		method         string
		path           string
		event          string
		deliveryID     string
		sigMode        string
		body           []byte
		inserted       bool
		insertErr      error
		procErr        error
		procResult     string
		wantStatus     int
		wantMetric     string
		wantInserts    int
		wantProcCalls  int
		wantFinishCall bool
		wantErrInStore bool
	}{
		{
			name:       "wrong path returns 404",
			method:     http.MethodPost,
			path:       "/webhooks/other",
			event:      "ping",
			deliveryID: "d-1",
			sigMode:    "valid",
			body:       validPing,
			wantStatus: http.StatusNotFound,
		},
		{
			name:       "non-POST returns 405",
			method:     http.MethodGet,
			path:       "/webhooks/github",
			event:      "ping",
			deliveryID: "d-2",
			sigMode:    "valid",
			body:       validPing,
			wantStatus: http.StatusMethodNotAllowed,
		},
		{
			name:       "missing event header returns 400",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "",
			deliveryID: "d-3",
			sigMode:    "valid",
			body:       validPing,
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "missing delivery header returns 400",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "ping",
			deliveryID: "",
			sigMode:    "valid",
			body:       validPing,
			wantStatus: http.StatusBadRequest,
		},
		{
			name:       "missing signature returns 401",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "ping",
			deliveryID: "d-4",
			sigMode:    "missing",
			body:       validPing,
			wantStatus: http.StatusUnauthorized,
			wantMetric: "invalid_sig",
		},
		{
			name:       "non-sha256 signature returns 401",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "ping",
			deliveryID: "d-5",
			sigMode:    "sha1",
			body:       validPing,
			wantStatus: http.StatusUnauthorized,
			wantMetric: "invalid_sig",
		},
		{
			name:       "bad hmac signature returns 401",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "ping",
			deliveryID: "d-6",
			sigMode:    "bad",
			body:       validPing,
			wantStatus: http.StatusUnauthorized,
			wantMetric: "invalid_sig",
		},
		{
			name:       "payload exceeding 5 MiB returns 413",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "pull_request",
			deliveryID: "d-7",
			sigMode:    "valid",
			body:       oversized,
			wantStatus: http.StatusRequestEntityTooLarge,
		},
		{
			name:       "valid ping returns 200 ok without db writes",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "ping",
			deliveryID: "d-8",
			sigMode:    "valid",
			body:       validPing,
			wantStatus: http.StatusOK,
			wantMetric: "ok",
		},
		{
			name:       "non-allowlisted installation owner returns 200 ignored without insert",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "installation",
			deliveryID: "d-9",
			sigMode:    "valid",
			body:       disallowedInstall,
			inserted:   true,
			wantStatus: http.StatusOK,
			wantMetric: "ignored",
		},
		{
			name:       "non-allowlisted repo under allowed owner returns 200 ignored without insert",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "pull_request",
			deliveryID: "d-10",
			sigMode:    "valid",
			body:       disallowedRepo,
			inserted:   true,
			wantStatus: http.StatusOK,
			wantMetric: "ignored",
		},
		{
			name:       "non-allowlisted repo owner returns 200 ignored without insert",
			method:     http.MethodPost,
			path:       "/webhooks/github",
			event:      "pull_request",
			deliveryID: "d-11",
			sigMode:    "valid",
			body:       crossTenantRepo,
			inserted:   true,
			wantStatus: http.StatusOK,
			wantMetric: "ignored",
		},
		{
			name:          "duplicate delivery returns 200 duplicate without processor call",
			method:        http.MethodPost,
			path:          "/webhooks/github",
			event:         "pull_request",
			deliveryID:    "d-12",
			sigMode:       "valid",
			body:          allowedPR,
			inserted:      false,
			wantStatus:    http.StatusOK,
			wantMetric:    "duplicate",
			wantInserts:   1,
			wantProcCalls: 0,
		},
		{
			name:          "transient db insert error returns 500 error",
			method:        http.MethodPost,
			path:          "/webhooks/github",
			event:         "pull_request",
			deliveryID:    "d-13",
			sigMode:       "valid",
			body:          allowedPR,
			inserted:      false,
			insertErr:     errors.New("postgres timeout"),
			wantStatus:    http.StatusInternalServerError,
			wantMetric:    "error",
			wantInserts:   1,
			wantProcCalls: 0,
		},
		{
			name:           "processor error returns 500 error and records finish error",
			method:         http.MethodPost,
			path:           "/webhooks/github",
			event:          "pull_request",
			deliveryID:     "d-14",
			sigMode:        "valid",
			body:           allowedPR,
			inserted:       true,
			procErr:        errors.New("temporary downstream failure"),
			wantStatus:     http.StatusInternalServerError,
			wantMetric:     "error",
			wantInserts:    1,
			wantProcCalls:  1,
			wantFinishCall: true,
			wantErrInStore: true,
		},
		{
			name:           "allowed event succeeds and finishes delivery",
			method:         http.MethodPost,
			path:           "/webhooks/github",
			event:          "pull_request",
			deliveryID:     "d-15",
			sigMode:        "valid",
			body:           allowedPR,
			inserted:       true,
			procResult:     "ok",
			wantStatus:     http.StatusOK,
			wantMetric:     "ok",
			wantInserts:    1,
			wantProcCalls:  1,
			wantFinishCall: true,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			deliveries := newFakeDeliveryStore()
			deliveries.inserted = tc.inserted
			deliveries.insertErr = tc.insertErr
			proc := &fakeWebhookProcessor{
				result: tc.procResult,
				err:    tc.procErr,
			}

			var mu sync.Mutex
			var metrics []metricCall
			h, err := NewWebhookHandler(WebhookConfig{
				Secret:        testWebhookSecret,
				Allowlist:     allow,
				DeliveryStore: deliveries,
				Processor:     proc,
				OnMetric: func(event, result string) {
					mu.Lock()
					metrics = append(metrics, metricCall{event: event, result: result})
					mu.Unlock()
				},
			})
			if err != nil {
				t.Fatalf("NewWebhookHandler: %v", err)
			}

			req := httptest.NewRequestWithContext(t.Context(), tc.method, tc.path, bytes.NewReader(tc.body))
			req.RemoteAddr = "140.82.115.10:43210"
			if tc.event != "" {
				req.Header.Set("X-Github-Event", tc.event)
			}
			if tc.deliveryID != "" {
				req.Header.Set("X-Github-Delivery", tc.deliveryID)
			}
			switch tc.sigMode {
			case "valid":
				req.Header.Set("X-Hub-Signature-256", signWebhookBody(testWebhookSecret, tc.body))
			case "sha1":
				req.Header.Set("X-Hub-Signature-256", "sha1=deadbeef")
			case "bad":
				req.Header.Set("X-Hub-Signature-256", signWebhookBody("wrong-secret", tc.body))
			}

			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)

			if rec.Code != tc.wantStatus {
				t.Fatalf("status = %d, want %d (body=%s)", rec.Code, tc.wantStatus, rec.Body.String())
			}
			if deliveries.insertCount() != tc.wantInserts {
				t.Errorf("InsertWebhookDelivery calls = %d, want %d", deliveries.insertCount(), tc.wantInserts)
			}
			if proc.callCount() != tc.wantProcCalls {
				t.Errorf("Processor.Process calls = %d, want %d", proc.callCount(), tc.wantProcCalls)
			}
			finID, finErr, finished := deliveries.lastFinish()
			if finished != tc.wantFinishCall {
				t.Errorf("FinishWebhookDelivery called = %v, want %v", finished, tc.wantFinishCall)
			}
			if finished {
				if finID != tc.deliveryID {
					t.Errorf("FinishWebhookDelivery deliveryID = %q, want %q", finID, tc.deliveryID)
				}
				if tc.wantErrInStore && finErr == "" {
					t.Errorf("FinishWebhookDelivery errText = empty, want non-empty")
				}
				if !tc.wantErrInStore && finErr != "" {
					t.Errorf("FinishWebhookDelivery errText = %q, want empty", finErr)
				}
			}
			mu.Lock()
			gotMetrics := append([]metricCall(nil), metrics...)
			mu.Unlock()
			if tc.wantMetric == "" {
				if len(gotMetrics) != 0 {
					t.Errorf("metrics = %v, want none", gotMetrics)
				}
				return
			}
			if len(gotMetrics) != 1 || gotMetrics[0].result != tc.wantMetric {
				t.Errorf("metrics = %v, want single result %q", gotMetrics, tc.wantMetric)
			}
		})
	}
}

func TestWebhookHandlerProcessTimeout(t *testing.T) {
	allow, err := ParseAllowlist("rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	deliveries := newFakeDeliveryStore()
	proc := &fakeWebhookProcessor{
		fn: func(ctx context.Context, _, _ string, _ []byte) (string, string, error) {
			<-ctx.Done()
			return "", "", ctx.Err()
		},
	}
	h, err := NewWebhookHandler(WebhookConfig{
		Secret:         testWebhookSecret,
		Allowlist:      allow,
		DeliveryStore:  deliveries,
		Processor:      proc,
		ProcessTimeout: 40 * time.Millisecond,
	})
	if err != nil {
		t.Fatalf("NewWebhookHandler: %v", err)
	}

	body := []byte(`{"action":"opened","repository":{"full_name":"rustatian/krakozhia"}}`)
	req := httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/webhooks/github", bytes.NewReader(body))
	req.RemoteAddr = "140.82.115.10:1234"
	req.Header.Set("X-Github-Event", "pull_request")
	req.Header.Set("X-Github-Delivery", "d-timeout")
	req.Header.Set("X-Hub-Signature-256", signWebhookBody(testWebhookSecret, body))

	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)

	if rec.Code != http.StatusInternalServerError {
		t.Fatalf("status = %d, want 500", rec.Code)
	}
	_, finErr, ok := deliveries.lastFinish()
	if !ok || !strings.Contains(finErr, context.DeadlineExceeded.Error()) {
		t.Fatalf("FinishWebhookDelivery = (%q, %v), want deadline exceeded", finErr, ok)
	}
}

func TestWebhookHandlerRejectsMissingConfig(t *testing.T) {
	allow, err := ParseAllowlist("rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	tests := []struct {
		name string
		cfg  WebhookConfig
	}{
		{
			name: "missing secret",
			cfg: WebhookConfig{
				Allowlist:     allow,
				DeliveryStore: newFakeDeliveryStore(),
				Processor:     &fakeWebhookProcessor{},
			},
		},
		{
			name: "missing delivery store",
			cfg: WebhookConfig{
				Secret:    testWebhookSecret,
				Allowlist: allow,
				Processor: &fakeWebhookProcessor{},
			},
		},
		{
			name: "missing processor",
			cfg: WebhookConfig{
				Secret:        testWebhookSecret,
				Allowlist:     allow,
				DeliveryStore: newFakeDeliveryStore(),
			},
		},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			if _, err := NewWebhookHandler(tc.cfg); err == nil {
				t.Fatalf("NewWebhookHandler(%s) succeeded, want error", tc.name)
			}
		})
	}
}

func TestWebhookClientIPExtractionRightmostXFF(t *testing.T) {
	trusted, err := ParseTrustedProxyCIDRs("10.244.0.0/16, fd00:10:244::/48, 10.1.0.0/24, fd00:10:0:1::/64")
	if err != nil {
		t.Fatalf("ParseTrustedProxyCIDRs: %v", err)
	}

	if _, err := ParseTrustedProxyCIDRs("not-a-cidr"); err == nil {
		t.Fatalf("ParseTrustedProxyCIDRs accepted invalid CIDR")
	}

	tests := []struct {
		name       string
		remoteAddr string
		xff        string
		want       string
	}{
		{
			name:       "spoofed leftmost XFF through trusted Envoy pod IP",
			remoteAddr: "10.244.1.5:54321",
			xff:        "1.2.3.4, 140.82.115.10",
			want:       "140.82.115.10",
		},
		{
			name:       "multi-hop trusted proxy chain returns rightmost non-trusted IP",
			remoteAddr: "10.244.1.5:443",
			xff:        "1.2.3.4, 140.82.115.10, 10.1.0.20, 10.244.2.9",
			want:       "140.82.115.10",
		},
		{
			name:       "untrusted RemoteAddr ignores XFF",
			remoteAddr: "203.0.113.5:33333",
			xff:        "1.2.3.4",
			want:       "203.0.113.5",
		},
		{
			name:       "IPv6 trusted CIDR extracts rightmost non-trusted IPv6",
			remoteAddr: "[fd00:10:244::5]:443",
			xff:        "1.2.3.4, 2001:db8::1, fd00:10:0:1::2",
			want:       "2001:db8::1",
		},
		{
			name:       "IPv4-mapped IPv6 trusted RemoteAddr unmaps before CIDR check",
			remoteAddr: "[::ffff:10.244.1.5]:443",
			xff:        "1.2.3.4, 140.82.115.11",
			want:       "140.82.115.11",
		},
		{
			name:       "all-trusted XFF falls back to RemoteAddr",
			remoteAddr: "10.244.1.5:443",
			xff:        "10.1.0.10, 10.244.2.2",
			want:       "10.244.1.5",
		},
		{
			name:       "invalid rightmost XFF fails closed to RemoteAddr",
			remoteAddr: "10.244.1.5:443",
			xff:        "140.82.115.10, not-an-ip",
			want:       "10.244.1.5",
		},
		{
			name:       "empty XFF returns RemoteAddr",
			remoteAddr: "10.244.1.5:443",
			xff:        "",
			want:       "10.244.1.5",
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			got := ExtractClientIP(tc.remoteAddr, tc.xff, trusted)
			want := netip.MustParseAddr(tc.want)
			if got != want {
				t.Errorf("ExtractClientIP(%q, %q) = %v, want %v", tc.remoteAddr, tc.xff, got, want)
			}
		})
	}
}

func TestWebhookRateLimitingPerIPAndGlobal(t *testing.T) {
	allow, err := ParseAllowlist("rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	trusted, err := ParseTrustedProxyCIDRs("10.244.0.0/16")
	if err != nil {
		t.Fatalf("ParseTrustedProxyCIDRs: %v", err)
	}
	pingBody := []byte(`{"zen":"rate limit test"}`)
	pingSig := signWebhookBody(testWebhookSecret, pingBody)

	t.Run("per-IP burst of 61 triggers 429 rate_limited", func(t *testing.T) {
		var mu sync.Mutex
		var rateLimited int
		h, err := NewWebhookHandler(WebhookConfig{
			Secret:            testWebhookSecret,
			Allowlist:         allow,
			TrustedProxyCIDRs: trusted,
			DeliveryStore:     newFakeDeliveryStore(),
			Processor:         &fakeWebhookProcessor{},
			PerIPRate:         rate.Limit(0.001),
			PerIPBurst:        60,
			GlobalRate:        rate.Limit(50),
			GlobalBurst:       200,
			OnMetric: func(_, result string) {
				if result == "rate_limited" {
					mu.Lock()
					rateLimited++
					mu.Unlock()
				}
			},
		})
		if err != nil {
			t.Fatalf("NewWebhookHandler: %v", err)
		}

		for i := range 60 {
			req := httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/webhooks/github", bytes.NewReader(pingBody))
			req.RemoteAddr = "10.244.1.5:443"
			req.Header.Set("X-Forwarded-For", fmt.Sprintf("1.2.3.%d, 140.82.115.10", i))
			req.Header.Set("X-Github-Event", "ping")
			req.Header.Set("X-Github-Delivery", fmt.Sprintf("per-ip-%d", i))
			req.Header.Set("X-Hub-Signature-256", pingSig)
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != http.StatusOK {
				t.Fatalf("request %d status = %d, want 200", i+1, rec.Code)
			}
		}

		req := httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/webhooks/github", bytes.NewReader(pingBody))
		req.RemoteAddr = "10.244.1.5:443"
		req.Header.Set("X-Forwarded-For", "9.9.9.9, 140.82.115.10")
		req.Header.Set("X-Github-Event", "ping")
		req.Header.Set("X-Github-Delivery", "per-ip-61")
		req.Header.Set("X-Hub-Signature-256", pingSig)
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, req)
		if rec.Code != http.StatusTooManyRequests {
			t.Fatalf("request 61 status = %d, want 429", rec.Code)
		}
		if rateLimited != 1 {
			t.Fatalf("rate_limited metric count = %d, want 1", rateLimited)
		}

		// A distinct client IP must remain unaffected after the abusive IP hits its per-IP burst.
		other := httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/webhooks/github", bytes.NewReader(pingBody))
		other.RemoteAddr = "10.244.1.5:443"
		other.Header.Set("X-Forwarded-For", "140.82.115.99")
		other.Header.Set("X-Github-Event", "ping")
		other.Header.Set("X-Github-Delivery", "per-ip-other")
		other.Header.Set("X-Hub-Signature-256", pingSig)
		otherRec := httptest.NewRecorder()
		h.ServeHTTP(otherRec, other)
		if otherRec.Code != http.StatusOK {
			t.Fatalf("distinct IP status = %d, want 200", otherRec.Code)
		}
	})

	t.Run("global burst across distinct IPs triggers 429 rate_limited", func(t *testing.T) {
		var mu sync.Mutex
		var rateLimited int
		h, err := NewWebhookHandler(WebhookConfig{
			Secret:            testWebhookSecret,
			Allowlist:         allow,
			TrustedProxyCIDRs: trusted,
			DeliveryStore:     newFakeDeliveryStore(),
			Processor:         &fakeWebhookProcessor{},
			PerIPRate:         rate.Limit(20),
			PerIPBurst:        60,
			GlobalRate:        rate.Limit(0.001),
			GlobalBurst:       200,
			OnMetric: func(_, result string) {
				if result == "rate_limited" {
					mu.Lock()
					rateLimited++
					mu.Unlock()
				}
			},
		})
		if err != nil {
			t.Fatalf("NewWebhookHandler: %v", err)
		}

		for i := range 200 {
			req := httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/webhooks/github", bytes.NewReader(pingBody))
			req.RemoteAddr = "10.244.1.5:443"
			req.Header.Set("X-Forwarded-For", fmt.Sprintf("198.51.100.%d", i%250+1))
			req.Header.Set("X-Github-Event", "ping")
			req.Header.Set("X-Github-Delivery", fmt.Sprintf("global-%d", i))
			req.Header.Set("X-Hub-Signature-256", pingSig)
			rec := httptest.NewRecorder()
			h.ServeHTTP(rec, req)
			if rec.Code != http.StatusOK {
				t.Fatalf("request %d status = %d, want 200", i+1, rec.Code)
			}
		}

		req := httptest.NewRequestWithContext(t.Context(), http.MethodPost, "/webhooks/github", bytes.NewReader(pingBody))
		req.RemoteAddr = "10.244.1.5:443"
		req.Header.Set("X-Forwarded-For", "203.0.113.201")
		req.Header.Set("X-Github-Event", "ping")
		req.Header.Set("X-Github-Delivery", "global-201")
		req.Header.Set("X-Hub-Signature-256", pingSig)
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, req)
		if rec.Code != http.StatusTooManyRequests {
			t.Fatalf("request 201 status = %d, want 429", rec.Code)
		}
		if rateLimited != 1 {
			t.Fatalf("rate_limited metric count = %d, want 1", rateLimited)
		}
	})
}

func TestWebhookLimiterCapacityPruneCooldown(t *testing.T) {
	allow, err := ParseAllowlist("rustatian", "", true)
	if err != nil {
		t.Fatalf("ParseAllowlist: %v", err)
	}
	h, err := NewWebhookHandler(WebhookConfig{
		Secret:        testWebhookSecret,
		Allowlist:     allow,
		DeliveryStore: newFakeDeliveryStore(),
		Processor:     &fakeWebhookProcessor{},
	})
	if err != nil {
		t.Fatalf("NewWebhookHandler: %v", err)
	}

	t0 := time.Date(2026, 12, 22, 12, 0, 0, 0, time.UTC)
	now := t0
	h.now = func() time.Time { return now }
	h.lastPrune = t0

	trackedIP := netip.MustParseAddr("198.51.100.1")
	staleIP := netip.MustParseAddr("198.51.100.2")
	newIP := netip.MustParseAddr("203.0.113.10")
	anotherNewIP := netip.MustParseAddr("203.0.113.11")

	h.ipLimiters[trackedIP] = &ipLimiterEntry{
		limiter:  rate.NewLimiter(h.perIPRate, h.perIPBurst),
		lastSeen: t0,
	}
	h.ipLimiters[staleIP] = &ipLimiterEntry{
		limiter:  rate.NewLimiter(h.perIPRate, h.perIPBurst),
		lastSeen: t0.Add(-h.ipTTL - time.Second),
	}
	for i := len(h.ipLimiters); i < maxLimiterEntries; i++ {
		addr := netip.AddrFrom4([4]byte{10, byte(i >> 8), byte(i), 1})
		h.ipLimiters[addr] = &ipLimiterEntry{
			limiter:  rate.NewLimiter(h.perIPRate, h.perIPBurst),
			lastSeen: t0,
		}
	}

	// Tracked IP at capacity must not trigger a full-map prune.
	now = t0.Add(2 * time.Second)
	if !h.allowRequest(trackedIP) {
		t.Fatal("tracked IP request = false, want true")
	}
	if !h.lastPrune.Equal(t0) {
		t.Fatalf("tracked IP triggered prune: lastPrune = %v, want %v", h.lastPrune, t0)
	}
	if _, exists := h.ipLimiters[staleIP]; !exists {
		t.Fatal("tracked IP evicted stale entry unexpectedly")
	}

	// Unseen IP within 1s cooldown must not trigger a full-map prune.
	now = t0.Add(500 * time.Millisecond)
	if h.allowRequest(newIP) {
		t.Fatal("unseen IP within cooldown = true, want false")
	}
	if !h.lastPrune.Equal(t0) {
		t.Fatalf("unseen IP within cooldown triggered prune: lastPrune = %v, want %v", h.lastPrune, t0)
	}
	if _, exists := h.ipLimiters[staleIP]; !exists {
		t.Fatal("unseen IP within cooldown evicted stale entry unexpectedly")
	}

	// Unseen IP after 1s cooldown prunes stale entry and succeeds.
	t1 := t0.Add(time.Second)
	now = t1
	if !h.allowRequest(newIP) {
		t.Fatal("unseen IP after cooldown = false, want true")
	}
	if !h.lastPrune.Equal(t1) {
		t.Fatalf("lastPrune after cooldown prune = %v, want %v", h.lastPrune, t1)
	}
	if _, exists := h.ipLimiters[staleIP]; exists {
		t.Fatal("stale entry remained after cooldown prune")
	}

	// Repeated unseen IP when full again within 1s cooldown does not re-prune.
	now = t1.Add(500 * time.Millisecond)
	if h.allowRequest(anotherNewIP) {
		t.Fatal("second unseen IP within cooldown = true, want false")
	}
	if !h.lastPrune.Equal(t1) {
		t.Fatalf("second unseen IP within cooldown triggered prune: lastPrune = %v, want %v", h.lastPrune, t1)
	}
}
