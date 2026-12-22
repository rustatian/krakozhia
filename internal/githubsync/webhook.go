package githubsync

import (
	"cmp"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"maps"
	"net"
	"net/http"
	"net/netip"
	"slices"
	"strings"
	"sync"
	"time"

	"golang.org/x/time/rate"

	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	webhookPath                  = "/webhooks/github"
	defaultMaxWebhookBodyBytes   = int64(5 << 20)
	defaultWebhookPerIPRate      = rate.Limit(20)
	defaultWebhookPerIPBurst     = 60
	defaultWebhookGlobalRate     = rate.Limit(50)
	defaultWebhookGlobalBurst    = 200
	defaultWebhookProcessTimeout = 3 * time.Second
	defaultLimiterEntryTTL       = 10 * time.Minute
	defaultLimiterPruneInterval  = 2 * time.Minute
	capacityPruneCooldown        = time.Second
	maxLimiterEntries            = 16384
)

// WebhookDeliveryStore persists webhook delivery deduplication records and processing outcomes.
type WebhookDeliveryStore interface {
	InsertWebhookDelivery(ctx context.Context, d store.GitHubWebhookDelivery) (bool, error)
	FinishWebhookDelivery(ctx context.Context, deliveryID, errText string) error
}

// WebhookProcessor handles one verified, allowlisted, deduplicated GitHub webhook payload.
type WebhookProcessor interface {
	Process(ctx context.Context, event, deliveryID string, payload []byte) (result, repoFullName string, err error)
}

// WebhookConfig configures WebhookHandler.
type WebhookConfig struct {
	Secret            string
	Allowlist         Allowlist
	TrustedProxyCIDRs []netip.Prefix
	DeliveryStore     WebhookDeliveryStore
	Processor         WebhookProcessor
	OnMetric          func(event, result string)
	Logger            *slog.Logger
	MaxBodyBytes      int64
	PerIPRate         rate.Limit
	PerIPBurst        int
	GlobalRate        rate.Limit
	GlobalBurst       int
	ProcessTimeout    time.Duration
}

type ipLimiterEntry struct {
	limiter  *rate.Limiter
	lastSeen time.Time
}

type webhookResponse struct {
	Status string `json:"status"`
}

type webhookEnvelope struct {
	Action     string `json:"action"`
	Repository *struct {
		FullName string `json:"full_name"`
		Owner    *struct {
			Login string `json:"login"`
		} `json:"owner"`
	} `json:"repository"`
	Installation *struct {
		Account *struct {
			Login string `json:"login"`
		} `json:"account"`
	} `json:"installation"`
	Organization *struct {
		Login string `json:"login"`
	} `json:"organization"`
}

// WebhookHandler verifies, rate-limits, filters, deduplicates, and dispatches GitHub webhook deliveries.
type WebhookHandler struct {
	secret         []byte
	allowlist      Allowlist
	trustedProxies []netip.Prefix
	deliveries     WebhookDeliveryStore
	processor      WebhookProcessor
	onMetric       func(event, result string)
	log            *slog.Logger
	maxBodyBytes   int64
	perIPRate      rate.Limit
	perIPBurst     int
	processTimeout time.Duration
	now            func() time.Time
	ipTTL          time.Duration
	pruneInterval  time.Duration

	mu            sync.Mutex
	globalLimiter *rate.Limiter
	ipLimiters    map[netip.Addr]*ipLimiterEntry
	lastPrune     time.Time
}

// ParseTrustedProxyCIDRs parses a comma-separated list of IPv4 or IPv6 CIDR prefixes.
func ParseTrustedProxyCIDRs(csv string) ([]netip.Prefix, error) {
	var out []netip.Prefix
	for part := range strings.SplitSeq(csv, ",") {
		trimmed := strings.TrimSpace(part)
		if trimmed == "" {
			continue
		}
		prefix, err := netip.ParsePrefix(trimmed)
		if err != nil {
			return nil, fmt.Errorf("invalid trusted proxy CIDR %q: %w", trimmed, err)
		}
		out = append(out, prefix.Masked())
	}
	return out, nil
}

// ExtractClientIP resolves the client IP from remoteAddr and xffHeader.
// It inspects X-Forwarded-For right-to-left only when remoteAddr belongs to trusted.
func ExtractClientIP(remoteAddr, xffHeader string, trusted []netip.Prefix) netip.Addr {
	remote := parseAddr(remoteAddr)
	if !remote.IsValid() {
		return netip.Addr{}
	}
	if !isTrustedProxy(remote, trusted) || strings.TrimSpace(xffHeader) == "" {
		return remote
	}
	parts := strings.Split(xffHeader, ",")
	for _, part := range slices.Backward(parts) {
		trimmed := strings.TrimSpace(part)
		if trimmed == "" {
			continue
		}
		addr, err := netip.ParseAddr(trimmed)
		if err != nil {
			// Stop at invalid entries rather than trusting spoofed entries further left.
			return remote
		}
		addr = addr.Unmap()
		if !isTrustedProxy(addr, trusted) {
			return addr
		}
	}
	return remote
}

func parseAddr(raw string) netip.Addr {
	s := strings.TrimSpace(raw)
	if s == "" {
		return netip.Addr{}
	}
	if host, _, err := net.SplitHostPort(s); err == nil {
		s = host
	}
	addr, err := netip.ParseAddr(s)
	if err != nil {
		return netip.Addr{}
	}
	return addr.Unmap()
}

func isTrustedProxy(addr netip.Addr, trusted []netip.Prefix) bool {
	for _, prefix := range trusted {
		if prefix.Contains(addr) {
			return true
		}
	}
	return false
}

// NewWebhookHandler validates cfg and returns an http.Handler serving POST /webhooks/github.
func NewWebhookHandler(cfg WebhookConfig) (*WebhookHandler, error) {
	secret := strings.TrimSpace(cfg.Secret)
	if secret == "" {
		return nil, errors.New("webhook secret is required")
	}
	if cfg.DeliveryStore == nil {
		return nil, errors.New("webhook delivery store is required")
	}
	if cfg.Processor == nil {
		return nil, errors.New("webhook processor is required")
	}

	maxBody := cfg.MaxBodyBytes
	if maxBody <= 0 {
		maxBody = defaultMaxWebhookBodyBytes
	}
	perIPRate := cfg.PerIPRate
	if perIPRate <= 0 {
		perIPRate = defaultWebhookPerIPRate
	}
	perIPBurst := cfg.PerIPBurst
	if perIPBurst <= 0 {
		perIPBurst = defaultWebhookPerIPBurst
	}
	globalRate := cfg.GlobalRate
	if globalRate <= 0 {
		globalRate = defaultWebhookGlobalRate
	}
	globalBurst := cfg.GlobalBurst
	if globalBurst <= 0 {
		globalBurst = defaultWebhookGlobalBurst
	}
	procTimeout := cfg.ProcessTimeout
	if procTimeout <= 0 {
		procTimeout = defaultWebhookProcessTimeout
	}
	logger := cfg.Logger
	if logger == nil {
		logger = slog.Default()
	}

	trusted := make([]netip.Prefix, len(cfg.TrustedProxyCIDRs))
	for i, p := range cfg.TrustedProxyCIDRs {
		trusted[i] = p.Masked()
	}

	nowFn := time.Now
	return &WebhookHandler{
		secret:         []byte(secret),
		allowlist:      cfg.Allowlist,
		trustedProxies: trusted,
		deliveries:     cfg.DeliveryStore,
		processor:      cfg.Processor,
		onMetric:       cfg.OnMetric,
		log:            logger,
		maxBodyBytes:   maxBody,
		perIPRate:      perIPRate,
		perIPBurst:     perIPBurst,
		processTimeout: procTimeout,
		now:            nowFn,
		ipTTL:          defaultLimiterEntryTTL,
		pruneInterval:  defaultLimiterPruneInterval,
		globalLimiter:  rate.NewLimiter(globalRate, globalBurst),
		ipLimiters:     make(map[netip.Addr]*ipLimiterEntry),
		lastPrune:      nowFn(),
	}, nil
}

// ServeHTTP handles incoming GitHub webhook deliveries on POST /webhooks/github.
func (h *WebhookHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.URL.Path != webhookPath {
		http.NotFound(w, r)
		return
	}
	if r.Method != http.MethodPost {
		w.Header().Set("Allow", http.MethodPost)
		httpx.WriteJSON(w, http.StatusMethodNotAllowed, webhookResponse{Status: "method_not_allowed"})
		return
	}

	rawEvent := strings.TrimSpace(r.Header.Get("X-Github-Event"))
	metricEvent := safeMetricEvent(rawEvent)

	// Merge repeated X-Forwarded-For lines in arrival order so proxy-appended values remain rightmost.
	xff := strings.Join(r.Header.Values("X-Forwarded-For"), ", ")
	clientIP := ExtractClientIP(r.RemoteAddr, xff, h.trustedProxies)
	if !h.allowRequest(clientIP) {
		h.recordMetric(metricEvent, "rate_limited")
		w.Header().Set("Retry-After", "1")
		httpx.WriteJSON(w, http.StatusTooManyRequests, webhookResponse{Status: "rate_limited"})
		return
	}

	deliveryID := strings.TrimSpace(r.Header.Get("X-Github-Delivery"))
	if rawEvent == "" || deliveryID == "" {
		httpx.WriteJSON(w, http.StatusBadRequest, webhookResponse{Status: "missing_headers"})
		return
	}

	sigHeader := strings.TrimSpace(r.Header.Get("X-Hub-Signature-256"))
	sigHex, ok := strings.CutPrefix(sigHeader, "sha256=")
	if !ok || sigHex == "" {
		h.recordMetric(metricEvent, "invalid_sig")
		httpx.WriteJSON(w, http.StatusUnauthorized, webhookResponse{Status: "invalid_signature"})
		return
	}
	gotMAC, err := hex.DecodeString(sigHex)
	if err != nil || len(gotMAC) != sha256.Size {
		h.recordMetric(metricEvent, "invalid_sig")
		httpx.WriteJSON(w, http.StatusUnauthorized, webhookResponse{Status: "invalid_signature"})
		return
	}

	r.Body = http.MaxBytesReader(w, r.Body, h.maxBodyBytes)
	body, err := io.ReadAll(r.Body)
	if err != nil {
		if _, tooLarge := errors.AsType[*http.MaxBytesError](err); tooLarge {
			httpx.WriteJSON(w, http.StatusRequestEntityTooLarge, webhookResponse{Status: "payload_too_large"})
			return
		}
		httpx.WriteJSON(w, http.StatusBadRequest, webhookResponse{Status: "read_error"})
		return
	}

	if !verifyWebhookHMAC(h.secret, body, gotMAC) {
		h.recordMetric(metricEvent, "invalid_sig")
		httpx.WriteJSON(w, http.StatusUnauthorized, webhookResponse{Status: "invalid_signature"})
		return
	}

	if rawEvent == "ping" {
		h.recordMetric("ping", "ok")
		httpx.WriteJSON(w, http.StatusOK, webhookResponse{Status: "ok"})
		return
	}

	var env webhookEnvelope
	if err := json.Unmarshal(body, &env); err != nil {
		httpx.WriteJSON(w, http.StatusBadRequest, webhookResponse{Status: "invalid_json"})
		return
	}

	repoFullName, allowed := h.checkEnvelopeAllowlist(&env)
	if !allowed {
		h.recordMetric(metricEvent, "ignored")
		httpx.WriteJSON(w, http.StatusOK, webhookResponse{Status: "ignored"})
		return
	}

	inserted, err := h.deliveries.InsertWebhookDelivery(r.Context(), store.GitHubWebhookDelivery{
		DeliveryID:   deliveryID,
		Event:        rawEvent,
		Action:       strings.TrimSpace(env.Action),
		RepoFullName: repoFullName,
	})
	if err != nil {
		h.log.Warn("webhook delivery insert failed", "event", metricEvent, "delivery_id", deliveryID, "err", err)
		h.recordMetric(metricEvent, "error")
		httpx.WriteJSON(w, http.StatusInternalServerError, webhookResponse{Status: "error"})
		return
	}
	if !inserted {
		h.recordMetric(metricEvent, "duplicate")
		httpx.WriteJSON(w, http.StatusOK, webhookResponse{Status: "duplicate"})
		return
	}

	procCtx, cancel := context.WithTimeout(r.Context(), h.processTimeout)
	result, processedRepo, procErr := h.processor.Process(procCtx, rawEvent, deliveryID, body)
	cancel()

	errText := ""
	if procErr != nil {
		errText, _ = secrets.Redact(procErr.Error())
	}
	finishCtx, finishCancel := context.WithTimeout(context.WithoutCancel(r.Context()), h.processTimeout)
	finishErr := h.deliveries.FinishWebhookDelivery(finishCtx, deliveryID, errText)
	finishCancel()
	if finishErr != nil {
		h.log.Warn("webhook delivery finish failed", "event", metricEvent, "delivery_id", deliveryID, "err", finishErr)
	}

	if procErr != nil {
		h.log.Warn("webhook processing failed", "event", metricEvent, "delivery_id", deliveryID, "repo", cmp.Or(processedRepo, repoFullName), "err", errText)
		h.recordMetric(metricEvent, "error")
		httpx.WriteJSON(w, http.StatusInternalServerError, webhookResponse{Status: "error"})
		return
	}
	if finishErr != nil {
		h.recordMetric(metricEvent, "error")
		httpx.WriteJSON(w, http.StatusInternalServerError, webhookResponse{Status: "error"})
		return
	}

	finalResult := normalizeProcessResult(result)
	h.recordMetric(metricEvent, finalResult)
	httpx.WriteJSON(w, http.StatusOK, webhookResponse{Status: finalResult})
}

func (h *WebhookHandler) allowRequest(ip netip.Addr) bool {
	now := h.now()
	h.mu.Lock()
	defer h.mu.Unlock()

	if h.globalLimiter.TokensAt(now) < 1 {
		return false
	}
	if now.Sub(h.lastPrune) >= h.pruneInterval {
		h.pruneLocked(now)
	}
	entry, ok := h.ipLimiters[ip]
	if !ok {
		if len(h.ipLimiters) >= maxLimiterEntries {
			if now.Sub(h.lastPrune) >= capacityPruneCooldown {
				h.pruneLocked(now)
			}
			if len(h.ipLimiters) >= maxLimiterEntries {
				return false
			}
		}
		entry = &ipLimiterEntry{
			limiter: rate.NewLimiter(h.perIPRate, h.perIPBurst),
		}
		h.ipLimiters[ip] = entry
	}
	entry.lastSeen = now
	if !entry.limiter.AllowN(now, 1) {
		return false
	}
	return h.globalLimiter.AllowN(now, 1)
}

func (h *WebhookHandler) pruneLocked(now time.Time) {
	maps.DeleteFunc(h.ipLimiters, func(_ netip.Addr, entry *ipLimiterEntry) bool {
		return now.Sub(entry.lastSeen) > h.ipTTL
	})
	h.lastPrune = now
}

func (h *WebhookHandler) checkEnvelopeAllowlist(env *webhookEnvelope) (repoFullName string, allowed bool) {
	hasOwnerScope := false
	if env.Installation != nil && env.Installation.Account != nil {
		if login := strings.TrimSpace(env.Installation.Account.Login); login != "" {
			if !h.allowlist.AllowsOwner(login) {
				return "", false
			}
			hasOwnerScope = true
		}
	}
	if env.Organization != nil {
		if login := strings.TrimSpace(env.Organization.Login); login != "" {
			if !h.allowlist.AllowsOwner(login) {
				return "", false
			}
			hasOwnerScope = true
		}
	}
	if env.Repository != nil {
		if full := strings.TrimSpace(env.Repository.FullName); full != "" {
			if !h.allowlist.AllowsRepo(full) {
				return full, false
			}
			return full, true
		}
		if env.Repository.Owner != nil {
			if login := strings.TrimSpace(env.Repository.Owner.Login); login != "" && !h.allowlist.AllowsOwner(login) {
				return "", false
			}
		}
	}
	return "", hasOwnerScope
}

func (h *WebhookHandler) recordMetric(event, result string) {
	if h.onMetric != nil {
		h.onMetric(event, result)
	}
}

func verifyWebhookHMAC(secret, body, gotMAC []byte) bool {
	mac := hmac.New(sha256.New, secret)
	mac.Write(body)
	return hmac.Equal(gotMAC, mac.Sum(nil))
}

func normalizeProcessResult(result string) string {
	switch strings.TrimSpace(result) {
	case "ignored":
		return "ignored"
	case "duplicate":
		return "duplicate"
	default:
		return "ok"
	}
}

// safeMetricEvent bounds Prometheus event label cardinality against arbitrary header values.
func safeMetricEvent(raw string) string {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return "unknown"
	case "ping",
		"installation",
		"installation_repositories",
		"repository",
		"release",
		"issues",
		"issue_comment",
		"pull_request",
		"pull_request_review",
		"pull_request_review_comment",
		"pull_request_review_thread",
		"discussion",
		"discussion_comment",
		"check_run",
		"check_suite",
		"status",
		"milestone",
		"push",
		"label",
		"star":
		return strings.ToLower(strings.TrimSpace(raw))
	default:
		return "other"
	}
}
