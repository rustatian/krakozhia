package githubsync

import (
	"cmp"
	"context"
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	json "encoding/json/v2"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	defaultGitHubAPIURL = "https://api.github.com"
	githubAPIVersion    = "2022-11-28"
	githubAcceptHeader  = "application/vnd.github+json"
	githubUserAgent     = "krakozhia-github-app"
	jwtIssuedAtSkew     = 60 * time.Second
	jwtExpiryWindow     = 9 * time.Minute
	tokenRefreshSkew    = 5 * time.Minute
	maxAuthPages        = 50
	maxErrorBodyBytes   = 4096
)

// AppInstallation describes one GitHub App installation returned by GET /app/installations.
type AppInstallation struct {
	ID           int64
	AccountLogin string
	AccountType  string
	SuspendedAt  *time.Time
}

// AppRepo describes one repository accessible to a GitHub App installation.
type AppRepo struct {
	FullName      string
	Owner         string
	Name          string
	Private       bool
	Archived      bool
	DefaultBranch string
	HTMLURL       string
	Description   string
}

// TokenProvider lists GitHub App installations and repositories and mints short-lived installation tokens.
type TokenProvider interface {
	ListInstallations(ctx context.Context) ([]AppInstallation, error)
	ListInstallationRepos(ctx context.Context, installationID int64) ([]AppRepo, error)
	TokenForInstallation(ctx context.Context, installationID int64) (string, error)
	TokenForOwner(ctx context.Context, owner string) (string, int64, error)
}

// AppAuthConfig configures an AppTokenProvider.
type AppAuthConfig struct {
	AppID         int64
	PrivateKeyPEM string
	BaseURL       string
	HTTPClient    *http.Client
	Now           func() time.Time
}

// AppTokenProvider signs RS256 GitHub App JWTs and caches short-lived installation access tokens.
type AppTokenProvider struct {
	appID      int64
	privateKey *rsa.PrivateKey
	baseURL    string
	parsedBase *url.URL
	httpClient *http.Client
	now        func() time.Time

	mu     sync.Mutex
	tokens map[int64]cachedToken
}

type cachedToken struct {
	token     string
	expiresAt time.Time
}

type jwtHeader struct {
	Alg string `json:"alg"`
	Typ string `json:"typ"`
}

type jwtClaims struct {
	IAT int64  `json:"iat"`
	EXP int64  `json:"exp"`
	ISS string `json:"iss"`
}

type githubAccountJSON struct {
	Login string `json:"login"`
	Type  string `json:"type"`
}

type githubInstallationJSON struct {
	ID          int64             `json:"id"`
	Account     githubAccountJSON `json:"account"`
	SuspendedAt *time.Time        `json:"suspended_at"`
}

type githubRepoJSON struct {
	FullName      string            `json:"full_name"`
	Name          string            `json:"name"`
	Owner         githubAccountJSON `json:"owner"`
	Private       bool              `json:"private"`
	Archived      bool              `json:"archived"`
	DefaultBranch string            `json:"default_branch"`
	HTMLURL       string            `json:"html_url"`
	Description   string            `json:"description"`
}

type githubInstallationReposResponse struct {
	TotalCount   int              `json:"total_count"`
	Repositories []githubRepoJSON `json:"repositories"`
}

type githubAccessTokenResponse struct {
	Token     string    `json:"token"`
	ExpiresAt time.Time `json:"expires_at"`
}

type githubAPIError struct {
	Message string `json:"message"`
}

var _ TokenProvider = (*AppTokenProvider)(nil)

// NewAppTokenProvider validates cfg, parses the PKCS#1 or PKCS#8 RSA private key, and returns an AppTokenProvider.
func NewAppTokenProvider(cfg AppAuthConfig) (*AppTokenProvider, error) {
	if cfg.AppID <= 0 {
		return nil, errors.New("github app ID must be positive")
	}
	privateKey, err := parseRSAPrivateKey(cfg.PrivateKeyPEM)
	if err != nil {
		return nil, err
	}

	baseURL := strings.TrimRight(strings.TrimSpace(cfg.BaseURL), "/")
	if baseURL == "" {
		baseURL = defaultGitHubAPIURL
	}
	parsedBase, err := url.Parse(baseURL)
	if err != nil || parsedBase.Scheme == "" || parsedBase.Host == "" {
		return nil, errors.New("invalid github app base URL")
	}

	httpClient := cfg.HTTPClient
	if httpClient == nil {
		httpClient = &http.Client{Timeout: 30 * time.Second}
	}
	nowFn := cfg.Now
	if nowFn == nil {
		nowFn = func() time.Time { return time.Now().UTC() }
	}

	return &AppTokenProvider{
		appID:      cfg.AppID,
		privateKey: privateKey,
		baseURL:    baseURL,
		parsedBase: parsedBase,
		httpClient: httpClient,
		now:        nowFn,
		tokens:     make(map[int64]cachedToken),
	}, nil
}

// ListInstallations returns all installations of this GitHub App across paginated Link responses.
func (p *AppTokenProvider) ListInstallations(ctx context.Context) ([]AppInstallation, error) {
	jwt, err := p.signJWT(p.now())
	if err != nil {
		return nil, err
	}

	nextURL := p.baseURL + "/app/installations?per_page=100"
	var out []AppInstallation
	for range maxAuthPages {
		var page []githubInstallationJSON
		linkNext, err := p.doJSON(ctx, http.MethodGet, nextURL, jwt, &page)
		if err != nil {
			return nil, fmt.Errorf("list github app installations: %w", err)
		}
		for _, item := range page {
			out = append(out, AppInstallation{
				ID:           item.ID,
				AccountLogin: item.Account.Login,
				AccountType:  item.Account.Type,
				SuspendedAt:  item.SuspendedAt,
			})
		}
		if linkNext == "" {
			return out, nil
		}
		nextURL = linkNext
	}
	return nil, fmt.Errorf("list github app installations exceeded %d pages", maxAuthPages)
}

// ListInstallationRepos returns all repositories accessible to installationID across paginated Link responses.
func (p *AppTokenProvider) ListInstallationRepos(ctx context.Context, installationID int64) ([]AppRepo, error) {
	token, err := p.TokenForInstallation(ctx, installationID)
	if err != nil {
		return nil, err
	}

	nextURL := p.baseURL + "/installation/repositories?per_page=100"
	var out []AppRepo
	for range maxAuthPages {
		var page githubInstallationReposResponse
		linkNext, err := p.doJSON(ctx, http.MethodGet, nextURL, token, &page)
		if err != nil {
			return nil, fmt.Errorf("list installation %d repositories: %w", installationID, err)
		}
		for _, repo := range page.Repositories {
			owner := repo.Owner.Login
			name := repo.Name
			if owner == "" || name == "" {
				if parsedOwner, parsedName, ok := store.ParseGitHubRepo(repo.FullName); ok {
					owner = cmp.Or(owner, parsedOwner)
					name = cmp.Or(name, parsedName)
				}
			}
			out = append(out, AppRepo{
				FullName:      repo.FullName,
				Owner:         owner,
				Name:          name,
				Private:       repo.Private,
				Archived:      repo.Archived,
				DefaultBranch: repo.DefaultBranch,
				HTMLURL:       repo.HTMLURL,
				Description:   repo.Description,
			})
		}
		if linkNext == "" {
			return out, nil
		}
		nextURL = linkNext
	}
	return nil, fmt.Errorf("list installation %d repositories exceeded %d pages", installationID, maxAuthPages)
}

// TokenForInstallation returns a cached or freshly minted installation access token for installationID.
// A cached token is refreshed when fewer than 5 minutes remain before its expiry timestamp.
func (p *AppTokenProvider) TokenForInstallation(ctx context.Context, installationID int64) (string, error) {
	if installationID <= 0 {
		return "", errors.New("github app installation ID must be positive")
	}

	p.mu.Lock()
	defer p.mu.Unlock()

	now := p.now().UTC()
	if cached, ok := p.tokens[installationID]; ok && cached.token != "" && cached.expiresAt.Sub(now) >= tokenRefreshSkew {
		return cached.token, nil
	}

	jwt, err := p.signJWT(now)
	if err != nil {
		return "", err
	}

	endpoint := fmt.Sprintf("%s/app/installations/%d/access_tokens", p.baseURL, installationID)
	var resp githubAccessTokenResponse
	if _, err := p.doJSON(ctx, http.MethodPost, endpoint, jwt, &resp); err != nil {
		return "", fmt.Errorf("mint installation %d access token: %w", installationID, err)
	}
	if resp.Token == "" || resp.ExpiresAt.IsZero() {
		return "", fmt.Errorf("mint installation %d access token: response missing token or expires_at", installationID)
	}

	p.tokens[installationID] = cachedToken{
		token:     resp.Token,
		expiresAt: resp.ExpiresAt.UTC(),
	}
	return resp.Token, nil
}

// TokenForOwner finds the active GitHub App installation for owner (case-insensitive) and returns its token and ID.
func (p *AppTokenProvider) TokenForOwner(ctx context.Context, owner string) (string, int64, error) {
	target := strings.TrimSpace(owner)
	if target == "" {
		return "", 0, errors.New("github owner must not be empty")
	}
	installations, err := p.ListInstallations(ctx)
	if err != nil {
		return "", 0, err
	}
	for _, inst := range installations {
		if !strings.EqualFold(inst.AccountLogin, target) {
			continue
		}
		if inst.SuspendedAt != nil {
			return "", 0, fmt.Errorf("github app installation %d for owner %q is suspended", inst.ID, target)
		}
		token, err := p.TokenForInstallation(ctx, inst.ID)
		if err != nil {
			return "", 0, err
		}
		return token, inst.ID, nil
	}
	return "", 0, fmt.Errorf("no github app installation found for owner %q", target)
}

func (p *AppTokenProvider) signJWT(now time.Time) (string, error) {
	unix := now.UTC().Unix()
	headerBytes, err := json.Marshal(jwtHeader{Alg: "RS256", Typ: "JWT"})
	if err != nil {
		return "", fmt.Errorf("marshal github app JWT header: %w", err)
	}
	claimsBytes, err := json.Marshal(jwtClaims{
		IAT: unix - int64(jwtIssuedAtSkew/time.Second),
		EXP: unix + int64(jwtExpiryWindow/time.Second),
		ISS: strconv.FormatInt(p.appID, 10),
	})
	if err != nil {
		return "", fmt.Errorf("marshal github app JWT claims: %w", err)
	}

	signingInput := base64.RawURLEncoding.EncodeToString(headerBytes) + "." + base64.RawURLEncoding.EncodeToString(claimsBytes)
	digest := sha256.Sum256([]byte(signingInput))
	sig, err := rsa.SignPKCS1v15(rand.Reader, p.privateKey, crypto.SHA256, digest[:])
	if err != nil {
		return "", fmt.Errorf("sign github app JWT: %w", err)
	}
	return signingInput + "." + base64.RawURLEncoding.EncodeToString(sig), nil
}

func (p *AppTokenProvider) doJSON(ctx context.Context, method, rawURL, bearerToken string, out any) (string, error) {
	req, err := http.NewRequestWithContext(ctx, method, rawURL, http.NoBody)
	if err != nil {
		return "", err
	}
	req.Header.Set("Authorization", "Bearer "+bearerToken)
	req.Header.Set("Accept", githubAcceptHeader)
	req.Header.Set("X-Github-Api-Version", githubAPIVersion)
	req.Header.Set("User-Agent", githubUserAgent)

	resp, err := p.httpClient.Do(req)
	if err != nil {
		return "", err
	}
	defer func() { _ = resp.Body.Close() }()

	if resp.StatusCode < http.StatusOK || resp.StatusCode >= http.StatusMultipleChoices {
		return "", formatGitHubStatusError(resp)
	}

	body, err := io.ReadAll(io.LimitReader(resp.Body, maxRESTBodyBytes+1))
	if err != nil {
		return "", err
	}
	if len(body) > maxRESTBodyBytes {
		return "", fmt.Errorf("github response exceeded %d bytes", maxRESTBodyBytes)
	}
	if err := json.Unmarshal(body, out); err != nil {
		return "", fmt.Errorf("decode github response: %w", err)
	}

	return parseNextLink(resp.Header.Values("Link"), p.parsedBase)
}

func parseNextLink(values []string, allowedBase *url.URL) (string, error) {
	for _, header := range values {
		for entry := range strings.SplitSeq(header, ",") {
			linkPart, params, ok := strings.Cut(entry, ";")
			if !ok {
				continue
			}
			isNext := false
			for param := range strings.SplitSeq(params, ";") {
				key, val, hasEq := strings.Cut(strings.TrimSpace(param), "=")
				if !hasEq || !strings.EqualFold(strings.TrimSpace(key), "rel") {
					continue
				}
				if strings.EqualFold(strings.Trim(strings.TrimSpace(val), `"`), "next") {
					isNext = true
					break
				}
			}
			if !isNext {
				continue
			}
			raw := strings.TrimSuffix(strings.TrimPrefix(strings.TrimSpace(linkPart), "<"), ">")
			nextParsed, err := url.Parse(raw)
			if err != nil || nextParsed.Scheme == "" || nextParsed.Host == "" {
				return "", errors.New("github pagination next link is invalid")
			}
			if !strings.EqualFold(nextParsed.Scheme, allowedBase.Scheme) || !strings.EqualFold(nextParsed.Host, allowedBase.Host) {
				return "", errors.New("github pagination next link points outside configured base URL")
			}
			return raw, nil
		}
	}
	return "", nil
}

func parseRSAPrivateKey(raw string) (*rsa.PrivateKey, error) {
	normalized := strings.TrimSpace(raw)
	if normalized == "" {
		return nil, errors.New("github app private key must not be empty")
	}
	normalized = strings.ReplaceAll(normalized, `\n`, "\n")

	block, _ := pem.Decode([]byte(normalized))
	if block == nil {
		return nil, errors.New("invalid github app private key: no PEM block found")
	}

	switch block.Type {
	case "RSA PRIVATE KEY":
		key, err := x509.ParsePKCS1PrivateKey(block.Bytes)
		if err != nil {
			return nil, fmt.Errorf("parse PKCS#1 github app private key: %w", err)
		}
		return key, nil
	case "PRIVATE KEY":
		parsed, err := x509.ParsePKCS8PrivateKey(block.Bytes)
		if err != nil {
			return nil, fmt.Errorf("parse PKCS#8 github app private key: %w", err)
		}
		key, ok := parsed.(*rsa.PrivateKey)
		if !ok {
			return nil, errors.New("github app PKCS#8 private key is not RSA")
		}
		return key, nil
	default:
		return nil, fmt.Errorf("unsupported github app private key PEM type %q", block.Type)
	}
}

func formatGitHubStatusError(resp *http.Response) error {
	snippet, _ := io.ReadAll(io.LimitReader(resp.Body, maxErrorBodyBytes))
	var apiErr githubAPIError
	if err := json.Unmarshal(snippet, &apiErr); err == nil && strings.TrimSpace(apiErr.Message) != "" {
		msg, _ := secrets.Redact(strings.TrimSpace(apiErr.Message))
		return fmt.Errorf("github API status %d: %s", resp.StatusCode, msg)
	}
	return fmt.Errorf("github API status %d", resp.StatusCode)
}
