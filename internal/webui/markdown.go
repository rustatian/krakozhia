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
	"github.com/yuin/goldmark/ast"
	"github.com/yuin/goldmark/extension"
	"github.com/yuin/goldmark/parser"
	"github.com/yuin/goldmark/renderer/html"
	"github.com/yuin/goldmark/text"

	"github.com/rustatian/krakozhia/internal/store"
)

// MarkdownHeading represents one heading entry extracted for an auto-generated Table of Contents.
type MarkdownHeading struct {
	Level int
	Text  string
	ID    string
}

var (
	mdEngine = goldmark.New(
		goldmark.WithExtensions(extension.GFM),
		goldmark.WithParserOptions(parser.WithAutoHeadingID()),
		goldmark.WithRendererOptions(html.WithHardWraps()),
	)
	mdEngineNoIDs = goldmark.New(
		goldmark.WithExtensions(extension.GFM),
		goldmark.WithRendererOptions(html.WithHardWraps()),
	)
	htmlSanitizer     = newSanitizer()
	slugStripRe       = regexp.MustCompile(`[^a-z0-9-]+`)
	slugMultiDash     = regexp.MustCompile(`-+`)
	mermaidCodeBlockR = regexp.MustCompile(`(?s)<pre><code class="language-mermaid">(.*?)</code></pre>`)
	langCodeBlockR    = regexp.MustCompile(`(?s)<pre><code class="language-([a-zA-Z0-9_+-]+)">(.*?)</code></pre>`)
)

func newSanitizer() *bluemonday.Policy {
	p := bluemonday.UGCPolicy()
	p.AllowAttrs("class").Matching(regexp.MustCompile(`^[a-zA-Z0-9 _+-]+$`)).OnElements("code", "pre", "span")
	p.AllowAttrs("id").Matching(regexp.MustCompile(`^[a-zA-Z0-9_-]+$`)).OnElements("h1", "h2", "h3", "h4", "h5", "h6")
	p.AllowElements("details", "summary")
	return p
}

// ExtractMarkdownTOC parses Markdown headings (levels 1-3) with their auto-generated goldmark anchor IDs.
func ExtractMarkdownTOC(src string) []MarkdownHeading {
	if strings.TrimSpace(src) == "" {
		return nil
	}
	raw := []byte(src)
	doc := mdEngine.Parser().Parse(text.NewReader(raw))
	var out []MarkdownHeading
	_ = ast.Walk(doc, func(n ast.Node, entering bool) (ast.WalkStatus, error) {
		if !entering {
			return ast.WalkContinue, nil
		}
		h, ok := n.(*ast.Heading)
		if !ok || h.Level < 1 || h.Level > 3 {
			return ast.WalkContinue, nil
		}
		idVal, hasID := h.AttributeString("id")
		if !hasID {
			return ast.WalkContinue, nil
		}
		idStr := ""
		switch v := idVal.(type) {
		case []byte:
			idStr = string(v)
		case string:
			idStr = v
		}
		if idStr == "" {
			return ast.WalkContinue, nil
		}
		var txt strings.Builder
		_ = ast.Walk(h, func(child ast.Node, childEnter bool) (ast.WalkStatus, error) {
			if !childEnter {
				return ast.WalkContinue, nil
			}
			switch t := child.(type) {
			case *ast.Text:
				txt.Write(t.Segment.Value(raw))
			case *ast.CodeSpan:
				for c := t.FirstChild(); c != nil; c = c.NextSibling() {
					if ct, ok := c.(*ast.Text); ok {
						txt.Write(ct.Segment.Value(raw))
					}
				}
				return ast.WalkSkipChildren, nil
			}
			return ast.WalkContinue, nil
		})
		label := strings.TrimSpace(txt.String())
		if label != "" {
			out = append(out, MarkdownHeading{Level: h.Level, Text: label, ID: idStr})
		}
		return ast.WalkSkipChildren, nil
	})
	return out
}

// RenderMarkdownHTML converts Markdown into XSS-sanitized HTML, upgrading fenced mermaid blocks
// into lazy preview containers and language-tagged code blocks with copy headers.
func RenderMarkdownHTML(src string) string {
	return renderMarkdownHTMLWithEngine(mdEngine, src)
}

func renderMarkdownHTMLWithEngine(engine goldmark.Markdown, src string) string {
	if strings.TrimSpace(src) == "" {
		return ""
	}
	var buf bytes.Buffer
	if err := engine.Convert([]byte(src), &buf); err != nil {
		return htmlSanitizer.Sanitize(src)
	}
	sanitized := htmlSanitizer.Sanitize(buf.String())
	if strings.Contains(sanitized, `class="language-mermaid"`) {
		sanitized = mermaidCodeBlockR.ReplaceAllString(sanitized, `<div class="mermaid-block" data-mermaid-block><div class="mermaid-block__head"><div class="btn-group" role="tablist" aria-label="Diagram view mode"><button type="button" class="seg-btn is-active" data-diagram-toggle="preview" aria-selected="true">Preview</button><button type="button" class="seg-btn" data-diagram-toggle="code" aria-selected="false">Code</button></div><span class="subtle mono" style="font-size:11px">mermaid</span></div><div class="mermaid-block__preview" data-diagram-preview><span class="muted" style="font-size:12px">Rendering diagram...</span></div><pre class="mermaid-block__code" data-diagram-code hidden><code class="language-mermaid">$1</code></pre></div>`)
	}
	if strings.Contains(sanitized, `<pre><code class="language-`) {
		sanitized = langCodeBlockR.ReplaceAllString(sanitized, `<div class="code-block"><div class="code-block__head"><span class="mono subtle" style="font-size:11px">$1</span><button type="button" class="btn btn--ghost btn--xs" data-copy-code>Copy</button></div><pre><code class="language-$1">$2</code></pre></div>`)
	}
	return sanitized
}

// MarkdownComponent renders sanitized Markdown HTML as a templ component.
func MarkdownComponent(src string) templ.Component {
	return templ.Raw(RenderMarkdownHTML(src))
}

// MarkdownPlainComponent renders sanitized Markdown HTML without auto-generated heading IDs,
// keeping secondary summary panels from colliding with primary document TOC anchors.
func MarkdownPlainComponent(src string) templ.Component {
	return templ.Raw(renderMarkdownHTMLWithEngine(mdEngineNoIDs, src))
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
