package webui

import (
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestRenderMarkdownHTMLSanitizesXSS(t *testing.T) {
	cases := []struct {
		name      string
		input     string
		wantSub   string
		forbidSub string
	}{
		{
			name:      "strips script tag",
			input:     "Hello <script>alert(1)</script> world",
			wantSub:   "Hello",
			forbidSub: "<script",
		},
		{
			name:      "strips javascript link",
			input:     "[click](javascript:alert(1))",
			wantSub:   "click",
			forbidSub: "javascript:",
		},
		{
			name:      "renders gfm table",
			input:     "| a | b |\n| - | - |\n| 1 | 2 |",
			wantSub:   "<table>",
			forbidSub: "<script",
		},
		{
			name:      "strips img onerror handler",
			input:     `<img src=x onerror="alert(1)"> safe`,
			wantSub:   "safe",
			forbidSub: "onerror",
		},
		{
			name:      "preserves fenced code block",
			input:     "```go\nfmt.Println(1)\n```",
			wantSub:   "<pre>",
			forbidSub: "<script",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got := RenderMarkdownHTML(tc.input)
			if !strings.Contains(got, tc.wantSub) {
				t.Fatalf("got %q, want substring %q", got, tc.wantSub)
			}
			if strings.Contains(strings.ToLower(got), tc.forbidSub) {
				t.Fatalf("got %q, must not contain %q", got, tc.forbidSub)
			}
		})
	}
}

func TestIsSafeHTTPURL(t *testing.T) {
	cases := []struct {
		raw  string
		want bool
	}{
		{raw: "https://example.com/docs", want: true},
		{raw: "http://localhost:8080/a", want: true},
		{raw: "javascript:alert(1)", want: false},
		{raw: "data:text/html,<script>", want: false},
		{raw: "https://", want: false},
		{raw: "", want: false},
	}
	for _, tc := range cases {
		if got := IsSafeHTTPURL(tc.raw); got != tc.want {
			t.Errorf("IsSafeHTTPURL(%q) = %v, want %v", tc.raw, got, tc.want)
		}
	}
}

func TestSlugifyLearningID(t *testing.T) {
	cases := []struct {
		title string
		want  string
	}{
		{title: "Prefer Typed Structs Over Maps", want: "prefer-typed-structs-over-maps"},
		{title: "  Go 1.27 / HTTP_2 rules!! ", want: "go-1-27-http-2-rules"},
		{title: "Привет мир", want: ""},
		{title: "---", want: ""},
	}
	for _, tc := range cases {
		if got := SlugifyLearningID(tc.title); got != tc.want {
			t.Errorf("SlugifyLearningID(%q) = %q, want %q", tc.title, got, tc.want)
		}
	}
}

func TestCanInteractWithFixQueue(t *testing.T) {
	cases := []struct {
		name            string
		reviewStatus    string
		auditState      string
		actionableCount int
		agentOnline     bool
		want            bool
	}{
		{name: "awaiting human with findings", reviewStatus: store.ReviewStatusOpen, auditState: store.AuditStatusAwaitingHuman, actionableCount: 2, agentOnline: true, want: true},
		{name: "awaiting triage offline allows human override", reviewStatus: store.ReviewStatusOpen, auditState: store.AuditStatusAwaitingTriage, actionableCount: 2, agentOnline: false, want: true},
		{name: "awaiting triage online blocks mutations", reviewStatus: store.ReviewStatusOpen, auditState: store.AuditStatusAwaitingTriage, actionableCount: 2, agentOnline: true, want: false},
		{name: "fixes approved is read-only", reviewStatus: store.ReviewStatusOpen, auditState: store.AuditStatusFixesApproved, actionableCount: 2, agentOnline: false, want: false},
		{name: "approved review blocks fix queue", reviewStatus: store.ReviewStatusApproved, auditState: store.AuditStatusAwaitingHuman, actionableCount: 2, want: false},
		{name: "archived review blocks fix queue", reviewStatus: store.ReviewStatusArchived, auditState: store.AuditStatusAwaitingHuman, actionableCount: 2, want: false},
		{name: "reviewing audit blocks fix queue", reviewStatus: store.ReviewStatusOpen, auditState: store.AuditStatusReviewing, actionableCount: 2, want: false},
		{name: "zero actionable findings hides bar", reviewStatus: store.ReviewStatusOpen, auditState: store.AuditStatusAwaitingHuman, actionableCount: 0, want: false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if got := CanInteractWithFixQueue(tc.reviewStatus, tc.auditState, tc.actionableCount, tc.agentOnline); got != tc.want {
				t.Fatalf("got %v, want %v", got, tc.want)
			}
		})
	}
}

func TestCanEditInstructions(t *testing.T) {
	cases := []struct {
		name       string
		loadErr    bool
		viewingRev int
		latestRev  int
		want       bool
	}{
		{name: "latest editable", loadErr: false, viewingRev: 3, latestRev: 3, want: true},
		{name: "historical read-only", loadErr: false, viewingRev: 2, latestRev: 3, want: false},
		{name: "load error read-only", loadErr: true, viewingRev: 3, latestRev: 3, want: false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if got := CanEditInstructions(tc.loadErr, tc.viewingRev, tc.latestRev); got != tc.want {
				t.Fatalf("got %v, want %v", got, tc.want)
			}
		})
	}
}

func TestParseCSVTokensAndRelativeTime(t *testing.T) {
	got := ParseCSVTokens("Go, rust, go,  TypeScript , ")
	want := []string{"Go", "rust", "TypeScript"}
	if !slices.Equal(got, want) {
		t.Fatalf("ParseCSVTokens = %v, want %v", got, want)
	}
	now := time.Date(2026, 12, 17, 12, 0, 0, 0, time.UTC)
	if age := FormatRelativeTime(now.Add(-45*time.Minute), now); age != "45m ago" {
		t.Fatalf("FormatRelativeTime = %q, want 45m ago", age)
	}
}
