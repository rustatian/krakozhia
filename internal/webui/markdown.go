package webui

import (
	"bytes"
	"fmt"
	"net/url"
	"regexp"
	"strings"
	"time"
	"unicode"

	"github.com/a-h/templ"
	"github.com/microcosm-cc/bluemonday"
	"github.com/yuin/goldmark"
	"github.com/yuin/goldmark/extension"
	"github.com/yuin/goldmark/renderer/html"

	"github.com/rustatian/krakozhia/internal/store"
)

var (
	mdEngine = goldmark.New(
		goldmark.WithExtensions(extension.GFM),
		goldmark.WithRendererOptions(html.WithHardWraps()),
	)
	htmlSanitizer = newSanitizer()
	slugStripRe   = regexp.MustCompile(`[^a-z0-9-]+`)
	slugMultiDash = regexp.MustCompile(`-+`)
)

func newSanitizer() *bluemonday.Policy {
	p := bluemonday.UGCPolicy()
	p.AllowAttrs("class").Matching(regexp.MustCompile(`^[a-zA-Z0-9 _-]+$`)).OnElements("code", "pre", "span")
	p.AllowElements("details", "summary")
	return p
}

// RenderMarkdownHTML converts Markdown into XSS-sanitized HTML.
func RenderMarkdownHTML(src string) string {
	if strings.TrimSpace(src) == "" {
		return ""
	}
	var buf bytes.Buffer
	if err := mdEngine.Convert([]byte(src), &buf); err != nil {
		return htmlSanitizer.Sanitize(src)
	}
	return htmlSanitizer.Sanitize(buf.String())
}

// MarkdownComponent renders sanitized Markdown HTML as a templ component.
func MarkdownComponent(src string) templ.Component {
	return templ.Raw(RenderMarkdownHTML(src))
}

// IsSafeHTTPURL reports whether raw is an http or https URL suitable for external links.
func IsSafeHTTPURL(raw string) bool {
	u, err := url.Parse(strings.TrimSpace(raw))
	if err != nil {
		return false
	}
	scheme := strings.ToLower(u.Scheme)
	return (scheme == "http" || scheme == "https") && u.Host != ""
}

// SlugifyLearningID converts a learning title into a lowercase ASCII hyphenated slug.
// Returns an empty string when the input contains no ASCII alphanumeric characters.
func SlugifyLearningID(title string) string {
	var b strings.Builder
	for _, r := range strings.ToLower(strings.TrimSpace(title)) {
		switch {
		case r >= 'a' && r <= 'z', r >= '0' && r <= '9':
			b.WriteRune(r)
		case unicode.IsSpace(r), r == '-', r == '_', r == '/', r == '.':
			b.WriteByte('-')
		}
	}
	s := slugStripRe.ReplaceAllString(b.String(), "")
	s = slugMultiDash.ReplaceAllString(s, "-")
	s = strings.Trim(s, "-")
	if len(s) > 72 {
		s = strings.TrimRight(s[:72], "-")
	}
	return s
}

// CanInteractWithFixQueue reports whether human fix-queue decisions are allowed for the review state.
func CanInteractWithFixQueue(reviewStatus, auditState string, actionableCount int, agentOnline bool) bool {
	if actionableCount <= 0 {
		return false
	}
	if reviewStatus == store.ReviewStatusApproved || reviewStatus == store.ReviewStatusArchived {
		return false
	}
	switch auditState {
	case store.AuditStatusAwaitingHuman:
		return true
	case store.AuditStatusAwaitingTriage:
		return !agentOnline
	default:
		return false
	}
}

// CanEditInstructions reports whether the global instructions editor is allowed to save.
func CanEditInstructions(loadErr bool, viewingRev, latestRev int) bool {
	if loadErr {
		return false
	}
	if viewingRev > 0 && latestRev > 0 && viewingRev != latestRev {
		return false
	}
	return true
}

// ShortSHA returns the first 7 hex characters of a Git commit SHA.
func ShortSHA(sha string) string {
	s := strings.TrimSpace(sha)
	if len(s) > 7 {
		return s[:7]
	}
	return s
}

// FormatTimeShort formats a timestamp into a compact UTC string.
func FormatTimeShort(t time.Time) string {
	if t.IsZero() {
		return ""
	}
	return t.UTC().Format("2006-01-02 15:04")
}

// FormatRelativeTime returns a compact human-readable relative age from now.
func FormatRelativeTime(t, now time.Time) string {
	if t.IsZero() {
		return ""
	}
	d := max(now.Sub(t), 0)
	switch {
	case d < time.Minute:
		return "just now"
	case d < time.Hour:
		return fmt.Sprintf("%dm ago", int(d.Minutes()))
	case d < 24*time.Hour:
		return fmt.Sprintf("%dh ago", int(d.Hours()))
	case d < 30*24*time.Hour:
		return fmt.Sprintf("%dd ago", int(d.Hours()/24))
	default:
		return t.UTC().Format("2006-01-02")
	}
}

// ParseCSVTokens splits a comma-separated input into trimmed, deduplicated lowercase tokens.
func ParseCSVTokens(raw string) []string {
	if strings.TrimSpace(raw) == "" {
		return nil
	}
	seen := make(map[string]struct{})
	var out []string
	for part := range strings.SplitSeq(raw, ",") {
		v := strings.TrimSpace(part)
		if v == "" {
			continue
		}
		key := strings.ToLower(v)
		if _, ok := seen[key]; ok {
			continue
		}
		seen[key] = struct{}{}
		out = append(out, v)
	}
	return out
}
