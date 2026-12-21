// Package apiclient provides an authenticated gRPC client for the krakozhia API.
package apiclient

import (
	"cmp"
	"context"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"fmt"
	"net"
	"net/url"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/keepalive"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/secrets"
)

const (
	defaultMaxMsgBytes    = 64 << 20
	defaultUnaryTimeout   = 120 * time.Second
	defaultKeepaliveTime  = 30 * time.Second
	defaultKeepaliveWait  = 10 * time.Second
	maxWatchBackoffMillis = 10_000
)

var watchBackoffs = []time.Duration{
	time.Second,
	2 * time.Second,
	5 * time.Second,
	maxWatchBackoffMillis * time.Millisecond,
}

type clientOptions struct {
	baseURL  string
	rootCAs  *x509.CertPool
	dialOpts []grpc.DialOption
}

// Option configures an apiclient Client.
type Option func(*clientOptions)

// WithBaseURL sets the web base URL used to expand relative review and tutorial links.
func WithBaseURL(raw string) Option {
	return func(o *clientOptions) {
		o.baseURL = raw
	}
}

// WithDialOptions appends raw grpc.DialOption values (for example a custom test dialer).
func WithDialOptions(opts ...grpc.DialOption) Option {
	return func(o *clientOptions) {
		o.dialOpts = append(o.dialOpts, opts...)
	}
}

// Client calls the krakozhia gRPC API with bearer metadata authentication.
type Client struct {
	conn      *grpc.ClientConn
	baseURL   string
	timeoutNS atomic.Int64

	kb      pb.KnowledgeServiceClient
	reviews pb.ReviewServiceClient
	tuts    pb.TutorialServiceClient
}

// ValidateGRPCURL validates a CLI or worker gRPC target URL.
func ValidateGRPCURL(raw string) error {
	_, _, _, err := parseGRPCTarget(raw)
	return err
}

func parsePort(raw string) (string, error) {
	n, err := strconv.Atoi(raw)
	if err != nil || n < 1 || n > 65535 {
		return "", fmt.Errorf("invalid tcp port %q", raw)
	}
	return strconv.Itoa(n), nil
}

func parseGRPCTarget(raw string) (target string, useTLS bool, serverName string, err error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", false, "", errors.New("grpc url is required")
	}
	if rest, ok := strings.CutPrefix(trimmed, "passthrough:///"); ok {
		if strings.TrimSpace(rest) == "" {
			return "", false, "", errors.New("invalid passthrough grpc target")
		}
		return trimmed, false, "", nil
	}
	if rest, ok := strings.CutPrefix(trimmed, "unix:"); ok {
		if strings.TrimSpace(strings.TrimPrefix(rest, "//")) == "" {
			return "", false, "", errors.New("invalid unix grpc target")
		}
		return trimmed, false, "", nil
	}
	if !strings.Contains(trimmed, "://") {
		host, rawPort, splitErr := net.SplitHostPort(trimmed)
		if splitErr != nil || strings.TrimSpace(host) == "" {
			return "", false, "", fmt.Errorf("invalid grpc target %q: expected host:port or url", raw)
		}
		port, portErr := parsePort(rawPort)
		if portErr != nil {
			return "", false, "", fmt.Errorf("invalid grpc target %q: %w", raw, portErr)
		}
		return net.JoinHostPort(host, port), port == "443", host, nil
	}

	u, parseErr := url.Parse(trimmed)
	if parseErr != nil {
		return "", false, "", fmt.Errorf("invalid grpc url %q: %w", raw, parseErr)
	}
	if u.User != nil || u.RawQuery != "" || u.Fragment != "" || (u.Path != "" && u.Path != "/") {
		return "", false, "", fmt.Errorf("invalid grpc url %q: userinfo, path, query, and fragment are not supported", raw)
	}
	host := strings.TrimSpace(u.Hostname())
	if host == "" {
		return "", false, "", fmt.Errorf("invalid grpc url %q: host is required", raw)
	}

	var defaultPort string
	switch strings.ToLower(u.Scheme) {
	case "grpcs", "https":
		defaultPort = "443"
		useTLS = true
	case "grpc", "h2c":
		defaultPort = "9090"
	case "http":
		defaultPort = "80"
	default:
		return "", false, "", fmt.Errorf("unsupported grpc url scheme %q", u.Scheme)
	}
	port, portErr := parsePort(cmp.Or(u.Port(), defaultPort))
	if portErr != nil {
		return "", false, "", fmt.Errorf("invalid grpc url %q: %w", raw, portErr)
	}
	return net.JoinHostPort(host, port), useTLS, host, nil
}

func parseBaseURL(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", errors.New("base url is required")
	}
	if strings.EqualFold(trimmed, httpx.DefaultPublicURL) {
		return httpx.DefaultPublicURL, nil
	}
	u, err := url.Parse(trimmed)
	if err != nil {
		return "", fmt.Errorf("invalid base url %q: %w", raw, err)
	}
	if u.User != nil || u.RawQuery != "" || u.Fragment != "" {
		return "", fmt.Errorf("invalid base url %q: userinfo, query, and fragment are not supported", raw)
	}
	if strings.TrimSpace(u.Hostname()) == "" {
		return "", fmt.Errorf("invalid base url %q: host is required", raw)
	}
	if rawPort := u.Port(); rawPort != "" {
		if _, portErr := parsePort(rawPort); portErr != nil {
			return "", fmt.Errorf("invalid base url %q: %w", raw, portErr)
		}
	}
	switch strings.ToLower(u.Scheme) {
	case "http", "https":
		return strings.TrimRight(trimmed, "/"), nil
	default:
		return "", fmt.Errorf("unsupported base url scheme %q", u.Scheme)
	}
}

// ValidateBaseURL validates a non-empty HTTP, HTTPS, or krakozhia:// base URL.
func ValidateBaseURL(raw string) error {
	_, err := parseBaseURL(raw)
	return err
}

func normalizeBaseURL(raw string) string {
	normalized, err := parseBaseURL(raw)
	if err != nil {
		return ""
	}
	return normalized
}

// New constructs a lazy gRPC API client for target and bearer token.
func New(target, token string, opts ...Option) (*Client, error) {
	var o clientOptions
	for _, opt := range opts {
		if opt != nil {
			opt(&o)
		}
	}

	dialTarget, useTLS, serverName, err := parseGRPCTarget(target)
	if err != nil {
		return nil, err
	}

	creds := insecure.NewCredentials()
	if useTLS {
		tlsCfg := &tls.Config{
			MinVersion: tls.VersionTLS12,
			RootCAs:    o.rootCAs,
		}
		if serverName != "" && net.ParseIP(serverName) == nil {
			tlsCfg.ServerName = serverName
		}
		creds = credentials.NewTLS(tlsCfg)
	}

	cleanToken := strings.TrimSpace(token)
	baseURL := cmp.Or(normalizeBaseURL(o.baseURL), normalizeBaseURL(target))
	dialOpts := make([]grpc.DialOption, 0, 5+len(o.dialOpts))
	dialOpts = append(dialOpts,
		grpc.WithTransportCredentials(creds),
		grpc.WithKeepaliveParams(keepalive.ClientParameters{
			Time:                defaultKeepaliveTime,
			Timeout:             defaultKeepaliveWait,
			PermitWithoutStream: true,
		}),
		grpc.WithDefaultCallOptions(
			grpc.MaxCallRecvMsgSize(defaultMaxMsgBytes),
			grpc.MaxCallSendMsgSize(defaultMaxMsgBytes),
		),
		grpc.WithChainUnaryInterceptor(authUnaryInterceptor(cleanToken)),
		grpc.WithChainStreamInterceptor(authStreamInterceptor(cleanToken)),
	)
	dialOpts = append(dialOpts, o.dialOpts...)

	conn, err := grpc.NewClient(dialTarget, dialOpts...)
	if err != nil {
		return nil, fmt.Errorf("dial grpc %q: %w", dialTarget, err)
	}

	c := &Client{
		conn:    conn,
		baseURL: baseURL,
		kb:      pb.NewKnowledgeServiceClient(conn),
		reviews: pb.NewReviewServiceClient(conn),
		tuts:    pb.NewTutorialServiceClient(conn),
	}
	c.timeoutNS.Store(int64(defaultUnaryTimeout))
	return c, nil
}

// Close closes the underlying gRPC client connection.
func (c *Client) Close() error {
	if c == nil || c.conn == nil {
		return nil
	}
	return c.conn.Close()
}

// SetTimeout updates the unary RPC timeout used when the caller context has no shorter deadline.
func (c *Client) SetTimeout(d time.Duration) {
	c.timeoutNS.Store(int64(d))
}

func (c *Client) unaryCtx(ctx context.Context) (context.Context, context.CancelFunc) {
	if d := time.Duration(c.timeoutNS.Load()); d > 0 {
		return context.WithTimeout(ctx, d)
	}
	return ctx, func() {}
}

func (c *Client) resolveURL(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if strings.HasPrefix(trimmed, "/") && c.baseURL != "" {
		if strings.HasSuffix(c.baseURL, "://") {
			return c.baseURL + strings.TrimPrefix(trimmed, "/")
		}
		return c.baseURL + trimmed
	}
	return trimmed
}

func withBearerMetadata(ctx context.Context, token string) context.Context {
	if token == "" {
		return ctx
	}
	return metadata.AppendToOutgoingContext(ctx, "authorization", "Bearer "+token)
}

func authUnaryInterceptor(token string) grpc.UnaryClientInterceptor {
	return func(
		ctx context.Context,
		method string,
		req, reply any,
		cc *grpc.ClientConn,
		invoker grpc.UnaryInvoker,
		opts ...grpc.CallOption,
	) error {
		return invoker(withBearerMetadata(ctx, token), method, req, reply, cc, opts...)
	}
}

func authStreamInterceptor(token string) grpc.StreamClientInterceptor {
	return func(
		ctx context.Context,
		desc *grpc.StreamDesc,
		cc *grpc.ClientConn,
		method string,
		streamer grpc.Streamer,
		opts ...grpc.CallOption,
	) (grpc.ClientStream, error) {
		return streamer(withBearerMetadata(ctx, token), desc, cc, method, opts...)
	}
}

// APIError represents a non-OK gRPC status returned by the krakozhia API.
type APIError struct {
	Code     codes.Code
	Message  string
	Findings []secrets.Finding
}

func (e *APIError) Error() string {
	if len(e.Findings) > 0 {
		parts := make([]string, 0, len(e.Findings))
		for _, f := range e.Findings {
			parts = append(parts, fmt.Sprintf("line %d (%s)", f.Line, f.Rule))
		}
		base := cmp.Or(e.Message, "secret pattern detected")
		return fmt.Sprintf("grpc %s: %s [%s]", e.Code, base, strings.Join(parts, ", "))
	}
	if e.Message != "" {
		return fmt.Sprintf("grpc %s: %s", e.Code, e.Message)
	}
	return "grpc " + e.Code.String()
}

// IsNotFound reports whether err represents a gRPC NotFound APIError.
func IsNotFound(err error) bool {
	apiErr, ok := errors.AsType[*APIError](err)
	return ok && apiErr.Code == codes.NotFound
}

func wrapGRPCError(ctx context.Context, err error) error {
	if err == nil {
		return nil
	}
	st, ok := status.FromError(err)
	if !ok {
		return err
	}
	if ctx != nil && (st.Code() == codes.Canceled || st.Code() == codes.DeadlineExceeded) {
		if ctxErr := ctx.Err(); ctxErr != nil {
			return ctxErr
		}
		if st.Code() == codes.DeadlineExceeded {
			if deadline, ok := ctx.Deadline(); ok && !time.Now().Before(deadline) {
				return context.DeadlineExceeded
			}
		}
	}
	var findings []secrets.Finding
	for _, d := range st.Details() {
		if sd, ok := d.(*pb.SecretFindingsDetail); ok {
			for _, f := range sd.GetFindings() {
				if f == nil {
					continue
				}
				findings = append(findings, secrets.Finding{
					Line: int(f.GetLine()),
					Rule: f.GetRule(),
				})
			}
		}
	}
	return &APIError{
		Code:     st.Code(),
		Message:  st.Message(),
		Findings: findings,
	}
}

func isPermanentGRPCError(err error) bool {
	var code codes.Code
	if apiErr, ok := errors.AsType[*APIError](err); ok {
		code = apiErr.Code
	} else if st, ok := status.FromError(err); ok {
		code = st.Code()
	} else {
		return false
	}
	switch code {
	case codes.InvalidArgument,
		codes.Unauthenticated,
		codes.PermissionDenied,
		codes.NotFound,
		codes.AlreadyExists,
		codes.FailedPrecondition,
		codes.Unimplemented:
		return true
	default:
		return false
	}
}

var watchSleep = sleepWithContext

func sleepWithContext(ctx context.Context, d time.Duration) error {
	t := time.NewTimer(d)
	defer t.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-t.C:
		return nil
	}
}
