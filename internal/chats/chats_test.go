package chats_test

import (
	"database/sql"
	"encoding/json"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	_ "modernc.org/sqlite"

	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/secrets"
)

func TestResolveProject(t *testing.T) {
	t.Parallel()

	home := t.TempDir()
	repo := filepath.Join(home, "projects", "krakozhia")
	sub := filepath.Join(repo, "internal", "store")
	if err := os.MkdirAll(filepath.Join(repo, ".git", "worktrees", "rr965-work"), 0o755); err != nil {
		t.Fatalf("mkdir .git: %v", err)
	}
	if err := os.MkdirAll(sub, 0o755); err != nil {
		t.Fatalf("mkdir sub: %v", err)
	}
	wt := filepath.Join(t.TempDir(), "rr965-work")
	if err := os.MkdirAll(wt, 0o755); err != nil {
		t.Fatalf("mkdir wt: %v", err)
	}
	if err := os.WriteFile(filepath.Join(wt, ".git"), []byte("gitdir: "+filepath.Join(repo, ".git", "worktrees", "rr965-work")+"\n"), 0o600); err != nil {
		t.Fatalf("write worktree .git: %v", err)
	}

	cases := []struct {
		name string
		ws   string
		want string
	}{
		{name: "git repo root", ws: repo, want: "krakozhia"},
		{name: "nested subdir resolves to git root", ws: sub, want: "krakozhia"},
		{name: "git worktree resolves to main repo root", ws: wt, want: "krakozhia"},
		{name: "file uri resolves to git root", ws: "file://" + repo, want: "krakozhia"},
		{name: "home dir maps to home", ws: home, want: "home"},
		{name: "missing path falls back to basename", ws: "/nonexistent/path/rapira-core", want: "rapira-core"},
		{name: "deleted claude worktree strips to repo", ws: "/home/other/projects/vse-composable/.claude/worktrees/pr125-review-d8826c", want: "vse-composable"},
		{name: "deleted claude worktree nested subdir strips to repo", ws: "/home/other/projects/vse-composable/.claude/worktrees/pr125-review-d8826c/internal/api", want: "vse-composable"},
		{name: "deleted delta worktree strips to repo", ws: "/Users/valery/projects/opensource/github/rapira/core/.delta/worktrees/6c0m1dzc58gs/rapira", want: "core"},
		{name: "deleted dot-worktrees strips to repo", ws: "/nonexistent/repos/krakozhia/.worktrees/feature-a/cmd", want: "krakozhia"},
		{name: "file uri deleted worktree strips to repo", ws: "file:///Users/valery/projects/vse-composable/.claude/worktrees/fix-1", want: "vse-composable"},
		{name: "empty maps to general", ws: "", want: "general"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := chats.ResolveProject(tc.ws, home); got != tc.want {
				t.Fatalf("ResolveProject(%q) = %q, want %q", tc.ws, got, tc.want)
			}
		})
	}
}

func TestParseGitHubRemoteURL(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name string
		url  string
		want string
	}{
		{name: "ssh scp syntax", url: "git@github.com:rapira-rs/rapira.git", want: "rapira-rs/rapira"},
		{name: "https with .git", url: "https://github.com/rustatian/krakozhia.git", want: "rustatian/krakozhia"},
		{name: "https without .git", url: "https://github.com/roadrunner-server/roadrunner", want: "roadrunner-server/roadrunner"},
		{name: "ssh scheme syntax", url: "ssh://git@github.com/roadrunner-server/redis.git", want: "roadrunner-server/redis"},
		{name: "https with embedded credentials stripped", url: "https://user:secret@github.com/rapira-rs/contract.git", want: "rapira-rs/contract"},
		{name: "dot github repo", url: "git@github.com:rapira-rs/.github.git", want: "rapira-rs/.github"},
		{name: "non-github host ignored", url: "git@gitlab.com:group/project.git", want: ""},
		{name: "empty url ignored", url: "", want: ""},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := chats.ParseGitHubRemoteURL(tc.url); got != tc.want {
				t.Fatalf("ParseGitHubRemoteURL(%q) = %q, want %q", tc.url, got, tc.want)
			}
		})
	}
}

func TestResolveGitRemote(t *testing.T) {
	t.Parallel()

	home := t.TempDir()
	repo := filepath.Join(home, "projects", "core")
	sub := filepath.Join(repo, "src", "runtime")
	if err := os.MkdirAll(filepath.Join(repo, ".git", "worktrees", "wt-core"), 0o755); err != nil {
		t.Fatalf("mkdir .git: %v", err)
	}
	if err := os.MkdirAll(sub, 0o755); err != nil {
		t.Fatalf("mkdir sub: %v", err)
	}
	gitCfg := "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = git@github.com:rapira-rs/rapira.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
	if err := os.WriteFile(filepath.Join(repo, ".git", "config"), []byte(gitCfg), 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	wt := filepath.Join(t.TempDir(), "wt-core")
	if err := os.MkdirAll(wt, 0o755); err != nil {
		t.Fatalf("mkdir wt: %v", err)
	}
	if err := os.WriteFile(filepath.Join(wt, ".git"), []byte("gitdir: "+filepath.Join(repo, ".git", "worktrees", "wt-core")+"\n"), 0o600); err != nil {
		t.Fatalf("write wt .git: %v", err)
	}

	cases := []struct {
		name string
		ws   string
		want string
	}{
		{name: "repo root reads origin remote", ws: repo, want: "rapira-rs/rapira"},
		{name: "nested subdir resolves repo origin", ws: sub, want: "rapira-rs/rapira"},
		{name: "worktree follows main repo config", ws: wt, want: "rapira-rs/rapira"},
		{name: "deleted claude worktree reads parent repo origin", ws: filepath.Join(repo, ".claude", "worktrees", "gone-wt"), want: "rapira-rs/rapira"},
		{name: "deleted delta worktree reads parent repo origin", ws: filepath.Join(repo, ".delta", "worktrees", "abc123", "rapira"), want: "rapira-rs/rapira"},
		{name: "file uri handled", ws: "file://" + repo, want: "rapira-rs/rapira"},
		{name: "home dir returns empty", ws: home, want: ""},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if _, got := chats.ResolveWorkspace(tc.ws, home); got != tc.want {
				t.Fatalf("ResolveWorkspace(%q) repo = %q, want %q", tc.ws, got, tc.want)
			}
		})
	}
}

func TestFormatTurnsRedactsAndTrims(t *testing.T) {
	t.Parallel()

	secretTok := "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890"
	turns := []chats.Turn{
		{Role: "user", Text: "<local-command-caveat>Caveat: local command output</local-command-caveat>"},
		{Role: "user", Text: "<task-notification><status>completed</status></task-notification>"},
		{Role: "user", Text: "# AGENTS.md instructions for /repo\n\n<INSTRUCTIONS>follow these rules</INSTRUCTIONS>"},
		{Role: "user", Text: "<environment_context><cwd>/repo</cwd></environment_context>"},
		{Role: "user", Text: "<USER_REQUEST><pasted_content id=\"a296\">Please help debug</pasted_content id=\"a296\"> <system-reminder>ignore me</system-reminder> token " + secretTok + " on wodka-3</USER_REQUEST>"},
		{Role: "assistant", Text: "Checked wodka-3 and fixed the configuration cleanly with verified GPU resets."},
	}
	out, ok := chats.FormatTurns(turns, 20000)
	if !ok {
		t.Fatalf("FormatTurns returned ok=false")
	}
	for _, banned := range []string{"ignore me", "<USER_REQUEST>", "local-command-caveat", "task-notification", "follow these rules", "environment_context", "pasted_content"} {
		if strings.Contains(out, banned) {
			t.Fatalf("wrapper/system content %q not stripped: %q", banned, out)
		}
	}
	if !strings.Contains(out, "Please help debug") {
		t.Fatalf("unwrapped pasted content missing: %q", out)
	}
	if findings := secrets.Scan(out); len(findings) != 0 {
		t.Fatalf("FormatTurns leaked secrets: %+v in %q", findings, out)
	}
	if !strings.Contains(out, "[REDACTED:github-token]") {
		t.Fatalf("expected redaction marker in %q", out)
	}

	// Short/empty sessions are rejected.
	if _, ok := chats.FormatTurns([]chats.Turn{{Role: "user", Text: "hi"}}, 20000); ok {
		t.Fatalf("expected short single-word chat to be skipped")
	}

	// Secret straddling middle-truncation boundary must be redacted before slicing,
	// and the output including omission marker must stay within maxRunes.
	pad := strings.Repeat("word ", 12)
	straddleTurns := []chats.Turn{
		{Role: "user", Text: pad + "token=" + secretTok + " " + pad},
		{Role: "assistant", Text: "Confirmed " + pad + "end"},
	}
	truncated, ok := chats.FormatTurns(straddleTurns, 140)
	if !ok {
		t.Fatalf("FormatTurns truncated returned ok=false")
	}
	if len([]rune(truncated)) > 140 {
		t.Fatalf("truncated rune length = %d, want <= 140", len([]rune(truncated)))
	}
	if !strings.Contains(truncated, "User: ") {
		t.Fatalf("truncated excerpt dropped the User turn: %q", truncated)
	}
	if strings.Contains(truncated, "ghp_") || strings.Contains(truncated, "ABCDEFG") || len(secrets.Scan(truncated)) != 0 {
		t.Fatalf("secret leaked across truncation boundary: %q", truncated)
	}
}

func TestFormatTurnsTurnAwareBudgetPreservesMiddleUserTurns(t *testing.T) {
	t.Parallel()

	longReply := strings.Repeat("verbose assistant explanation line with tool output summary. ", 65) // ~3965 runes (>21k total across 5 replies)
	turns := []chats.Turn{
		{Role: "user", Text: "Opening request: configure PostgreSQL 18 on wodka."},
		{Role: "assistant", Text: "Opening reply: " + longReply},
		{Role: "user", Text: "Middle rule one: always use switch case over if-else in Go."},
		{Role: "assistant", Text: "Middle reply 1: " + longReply},
		{Role: "user", Text: "Middle rule two: never hard-wrap prose in documentation."},
		{Role: "assistant", Text: "Middle reply 2: " + longReply},
		{Role: "user", Text: "Middle rule three: keep disposable files in /tmp."},
		{Role: "assistant", Text: "Middle reply 3: " + longReply},
		{Role: "user", Text: "Middle rule four: verify every doc claim in isolation."},
		{Role: "assistant", Text: "Middle reply 4: " + longReply},
		{Role: "user", Text: "Final request: push the branch and summarize."},
		{Role: "assistant", Text: "Final reply: pushed branch and verified all tests cleanly."},
	}

	out, ok := chats.FormatTurns(turns, 20000)
	if !ok {
		t.Fatalf("FormatTurns returned ok=false")
	}
	if n := len([]rune(out)); n > 20000 {
		t.Fatalf("excerpt rune length = %d, want <= 20000", n)
	}
	for _, wantUser := range []string{
		"Opening request: configure PostgreSQL 18 on wodka.",
		"Middle rule one: always use switch case over if-else in Go.",
		"Middle rule two: never hard-wrap prose in documentation.",
		"Middle rule three: keep disposable files in /tmp.",
		"Middle rule four: verify every doc claim in isolation.",
		"Final request: push the branch and summarize.",
		"Final reply: pushed branch and verified all tests cleanly.",
	} {
		if !strings.Contains(out, wantUser) {
			t.Fatalf("turn-aware excerpt dropped %q (len=%d)", wantUser, len([]rune(out)))
		}
	}
	// Every block must start cleanly with a role prefix or omission marker (never an orphaned mid-turn slice).
	for block := range strings.SplitSeq(out, "\n\n") {
		if !strings.HasPrefix(block, "User: ") && !strings.HasPrefix(block, "Assistant: ") && block != "[... middle turns omitted ...]" {
			t.Fatalf("orphaned prefix-less block after truncation: %q", block[:min(len(block), 80)])
		}
	}

	// Extreme user-heavy session exceeding budget drops middle turns on clean turn boundaries.
	var manyUsers []chats.Turn
	for i := range 30 {
		manyUsers = append(manyUsers,
			chats.Turn{Role: "user", Text: strings.Repeat("user decision paragraph ", 20) + "turn-" + string(rune('a'+(i%26)))},
			chats.Turn{Role: "assistant", Text: strings.Repeat("assistant acknowledgement ", 15)},
		)
	}
	tight, ok := chats.FormatTurns(manyUsers, 3000)
	if !ok {
		t.Fatalf("FormatTurns tight returned ok=false")
	}
	if n := len([]rune(tight)); n > 3000 {
		t.Fatalf("tight excerpt rune length = %d, want <= 3000", n)
	}
	if !strings.Contains(tight, "[... middle turns omitted ...]") {
		t.Fatalf("expected omission marker in tight excerpt")
	}
	for block := range strings.SplitSeq(tight, "\n\n") {
		if !strings.HasPrefix(block, "User: ") && !strings.HasPrefix(block, "Assistant: ") && block != "[... middle turns omitted ...]" {
			t.Fatalf("orphaned block in tight excerpt: %q", block[:min(len(block), 80)])
		}
	}

	// Opening user turn exceeding headBudget with a short trailing assistant turn must still retain a User turn.
	hugeOpening := []chats.Turn{
		{Role: "user", Text: "Opening requirement: " + strings.Repeat("detailed specification sentence. ", 120)},
		{Role: "assistant", Text: "Short closing confirmation."},
	}
	bounded, ok := chats.FormatTurns(hugeOpening, 1200)
	if !ok {
		t.Fatalf("FormatTurns bounded returned ok=false")
	}
	if n := len([]rune(bounded)); n > 1200 {
		t.Fatalf("bounded rune length = %d, want <= 1200", n)
	}
	if !strings.Contains(bounded, "User: Opening requirement:") {
		t.Fatalf("bounded excerpt dropped opening User turn: %q", bounded)
	}
}

func TestScanClaude(t *testing.T) {
	t.Parallel()

	home := t.TempDir()
	repo := filepath.Join(home, "projects", "krakozhia")
	_ = os.MkdirAll(filepath.Join(repo, ".git"), 0o755)
	claudeProj := filepath.Join(home, ".claude", "projects", "-home-projects-krakozhia")
	_ = os.MkdirAll(filepath.Join(claudeProj, "subagents"), 0o755)

	lines := []string{
		`{"type":"ai-title","sessionId":"sess-1","title":"PGVector Setup"}`,
		`{"type":"user","isMeta":true,"isSidechain":false,"sessionId":"sess-1","cwd":` + mustJSON(t, repo) + `,"timestamp":"2026-11-27T09:59:59Z","message":{"role":"user","content":"<local-command-caveat>injected meta caveat</local-command-caveat>"}}`,
		`{"type":"user","isSidechain":false,"sessionId":"sess-1","cwd":` + mustJSON(t, repo) + `,"timestamp":"2026-11-27T10:00:00Z","message":{"role":"user","content":[{"type":"text","text":"How do we deploy PostgreSQL with pgvector on the wodka cluster?"}]}}`,
		`{"type":"assistant","isSidechain":false,"sessionId":"sess-1","cwd":` + mustJSON(t, repo) + `,"timestamp":"2026-11-27T10:01:00Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"internal"},{"type":"text","text":"Enable the vector 0.8.7 extension on the krakozhia CNPG Database resource."}]}}`,
		`{"type":"user","isSidechain":true,"sessionId":"sess-1","timestamp":"2026-11-27T10:02:00Z","message":{"role":"user","content":"sidechain should be skipped"}}`,
	}
	mainFile := filepath.Join(claudeProj, "sess-1.jsonl")
	_ = os.WriteFile(mainFile, []byte(strings.Join(lines, "\n")+"\n"), 0o600)
	// Subagent file must be ignored.
	_ = os.WriteFile(filepath.Join(claudeProj, "subagents", "sub-1.jsonl"), []byte(strings.Join(lines, "\n")+"\n"), 0o600)
	// Active file modified just now must be skipped when MinIdle=2m.
	activeFile := filepath.Join(claudeProj, "sess-active.jsonl")
	_ = os.WriteFile(activeFile, []byte(strings.Join(lines, "\n")+"\n"), 0o600)

	oldTime := time.Now().Add(-10 * time.Minute)
	_ = os.Chtimes(mainFile, oldTime, oldTime)

	sessions, err := chats.ScanClaude(filepath.Join(home, ".claude", "projects"), home, chats.ScanOptions{
		MinIdle: 2 * time.Minute,
	})
	if err != nil {
		t.Fatalf("ScanClaude: %v", err)
	}
	if len(sessions) != 1 {
		t.Fatalf("len(sessions) = %d, want 1 (%+v)", len(sessions), sessions)
	}
	s := sessions[0]
	if s.ID != "claude:sess-1" || s.Project != "krakozhia" || s.Title != "PGVector Setup" {
		t.Fatalf("unexpected session: %+v", s)
	}
	if strings.Contains(s.RawExcerpt, "sidechain") || strings.Contains(s.RawExcerpt, "internal") || strings.Contains(s.RawExcerpt, "injected meta caveat") {
		t.Fatalf("sidechain, meta, or thinking leaked: %s", s.RawExcerpt)
	}
	if got := chats.ResolveClaudeFolderProject(filepath.Join(home, ".claude", "projects"), "-home-projects-krakozhia", home); got != "krakozhia" {
		t.Fatalf("ResolveClaudeFolderProject() = %q, want krakozhia", got)
	}
}

func TestScanAntigravity(t *testing.T) {
	t.Parallel()

	home := t.TempDir()
	repo := filepath.Join(home, "projects", "my infra")
	_ = os.MkdirAll(filepath.Join(repo, ".git"), 0o755)
	agyDir := filepath.Join(home, ".gemini", "antigravity-cli")
	_ = os.MkdirAll(filepath.Join(agyDir, "cache"), 0o755)

	dbPath := filepath.Join(agyDir, "conversation_summaries.db")
	db, err := sql.Open("sqlite", dbPath)
	if err != nil {
		t.Fatalf("open sqlite: %v", err)
	}
	_, err = db.Exec(`CREATE TABLE conversation_summaries (
		conversation_id TEXT, title TEXT, workspace_uris TEXT,
		last_modified_time TEXT, parent_conversation_id TEXT, nesting_depth INTEGER,
		agent_name TEXT NOT NULL DEFAULT ''
	)`)
	if err != nil {
		t.Fatalf("create table: %v", err)
	}
	ts := time.Now().UTC().Add(-15 * time.Minute).Format("2006-01-02 15:04:05+00:00")
	wsJSON := mustJSON(t, []string{"file://" + strings.ReplaceAll(repo, " ", "%20")})
	_, _ = db.Exec(`INSERT INTO conversation_summaries VALUES ('conv-top', 'RX 9070 XT Passthrough', ?, ?, '', 0, '')`, wsJSON, ts)
	_, _ = db.Exec(`INSERT INTO conversation_summaries VALUES ('conv-internal', 'Internal', ?, ?, '', 0, '')`, wsJSON, ts)
	_, _ = db.Exec(`INSERT INTO conversation_summaries VALUES ('conv-sub', 'Subagent', ?, ?, 'conv-top', 1, 'self')`, wsJSON, ts)
	_, _ = db.Exec(`INSERT INTO conversation_summaries VALUES ('conv-workflow-self', '', ?, ?, '', 0, 'self')`, wsJSON, ts)
	_, _ = db.Exec(`INSERT INTO conversation_summaries VALUES ('conv-workflow-role', '', ?, ?, '', 0, 'editorial-role')`, wsJSON, ts)
	_ = db.Close()

	// Workflow workers are omitted from conversation_metadata.json to reproduce the cache flush lag.
	meta := `{"conversations":{"conv-top":{"is_internal":false},"conv-internal":{"is_internal":true}}}`
	_ = os.WriteFile(filepath.Join(agyDir, "cache", "conversation_metadata.json"), []byte(meta), 0o600)

	transcript := `{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-11-27T20:00:00Z","content":"<USER_REQUEST>Let us pass through the RX 9070 XT to wodka-3 via VFIO.</USER_REQUEST>"}` + "\n" +
		`{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-11-27T20:01:00Z","thinking":"hidden","content":"Attached PCI 0000:03:00 with vfio-rx9070xt.sh and verified 3 clean VM resets."}` + "\n"
	for _, convID := range []string{"conv-top", "conv-workflow-self", "conv-workflow-role"} {
		logDir := filepath.Join(agyDir, "brain", convID, ".system_generated", "logs")
		_ = os.MkdirAll(logDir, 0o755)
		_ = os.WriteFile(filepath.Join(logDir, "transcript.jsonl"), []byte(transcript), 0o600)
	}

	sessions, err := chats.ScanAntigravity(agyDir, home, chats.ScanOptions{MinIdle: 2 * time.Minute})
	if err != nil {
		t.Fatalf("ScanAntigravity: %v", err)
	}
	if len(sessions) != 1 {
		t.Fatalf("len(sessions) = %d, want 1 (%+v)", len(sessions), sessions)
	}
	s := sessions[0]
	if s.ID != "antigravity:conv-top" || s.Project != "my-infra" || s.WorkspacePath != repo || s.Title != "RX 9070 XT Passthrough" {
		t.Fatalf("unexpected session: %+v", s)
	}
	if !strings.Contains(s.RawExcerpt, "vfio-rx9070xt.sh") || strings.Contains(s.RawExcerpt, "hidden") {
		t.Fatalf("unexpected excerpt: %s", s.RawExcerpt)
	}
}

func TestScanCodex(t *testing.T) {
	t.Parallel()

	home := t.TempDir()
	repo := filepath.Join(home, "projects", "rapira-core")
	_ = os.MkdirAll(filepath.Join(repo, ".git"), 0o755)
	sessDir := filepath.Join(home, ".codex", "sessions", "2026", "11", "27")
	_ = os.MkdirAll(sessDir, 0o755)

	userRollout := strings.Join([]string{
		`{"timestamp":"2026-11-27T12:00:00Z","type":"session_meta","payload":{"id":"codex-1","cwd":` + mustJSON(t, repo) + `,"source":"vscode","thread_source":"user"}}`,
		`{"timestamp":"2026-11-27T12:00:01Z","type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"system developer prompt"}]}}`,
		`{"timestamp":"2026-11-27T12:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /repo\n\n<INSTRUCTIONS>boilerplate rules</INSTRUCTIONS>"}]}}`,
		`{"timestamp":"2026-11-27T12:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context><cwd>/repo</cwd></environment_context>"}]}}`,
		`{"timestamp":"2026-11-27T12:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Optimize gRPC frame allocation in rapira-core worker pool."}]}}`,
		`{"timestamp":"2026-11-27T12:00:10Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Reused per-worker frame buffers and cut allocations per request by 40 percent."}]}}`,
	}, "\n") + "\n"
	subRollout := `{"timestamp":"2026-11-27T12:00:00Z","type":"session_meta","payload":{"id":"codex-sub","cwd":` + mustJSON(t, repo) + `,"source":{"subagent":"x"},"thread_source":"subagent"}}` + "\n"

	f1 := filepath.Join(sessDir, "rollout-2026-11-27-codex-1.jsonl")
	f2 := filepath.Join(sessDir, "rollout-2026-11-27-codex-sub.jsonl")
	_ = os.WriteFile(f1, []byte(userRollout), 0o600)
	_ = os.WriteFile(f2, []byte(subRollout), 0o600)
	oldTime := time.Now().Add(-10 * time.Minute)
	_ = os.Chtimes(f1, oldTime, oldTime)
	_ = os.Chtimes(f2, oldTime, oldTime)

	sessions, err := chats.ScanCodex(filepath.Join(home, ".codex"), home, chats.ScanOptions{MinIdle: 2 * time.Minute})
	if err != nil {
		t.Fatalf("ScanCodex: %v", err)
	}
	if len(sessions) != 1 || sessions[0].ID != "codex:codex-1" || sessions[0].Project != "rapira-core" {
		t.Fatalf("unexpected codex sessions: %+v", sessions)
	}
	if sessions[0].Title != "Optimize gRPC frame allocation in rapira-core worker pool." {
		t.Fatalf("unexpected codex title: %q", sessions[0].Title)
	}
	if strings.Contains(sessions[0].RawExcerpt, "system developer prompt") || strings.Contains(sessions[0].RawExcerpt, "boilerplate rules") {
		t.Fatalf("developer or AGENTS.md boilerplate leaked: %s", sessions[0].RawExcerpt)
	}
}

func TestScanOpenCode(t *testing.T) {
	t.Parallel()

	home := t.TempDir()
	repo := filepath.Join(home, "projects", "krakozhia")
	_ = os.MkdirAll(filepath.Join(repo, ".git"), 0o755)
	ocDir := filepath.Join(home, ".local", "share", "opencode")
	_ = os.MkdirAll(ocDir, 0o755)

	db, err := sql.Open("sqlite", filepath.Join(ocDir, "opencode.db"))
	if err != nil {
		t.Fatalf("open sqlite: %v", err)
	}
	_, err = db.Exec(`
		CREATE TABLE session_v2 (id TEXT, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
		CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER, data TEXT);
		CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, data TEXT);
	`)
	if err != nil {
		t.Fatalf("create tables: %v", err)
	}
	createdMs := time.Now().Add(-20 * time.Minute).UnixMilli()
	updatedMs := time.Now().Add(-10 * time.Minute).UnixMilli()
	_, _ = db.Exec(`INSERT INTO session_v2 VALUES ('oc-1', '', ?, 'OpenCode Review', ?, ?)`, repo, createdMs, updatedMs)
	_, _ = db.Exec(`INSERT INTO session_v2 VALUES ('oc-child', 'oc-1', ?, 'Subtask', ?, ?)`, repo, createdMs, updatedMs)
	_, _ = db.Exec(`INSERT INTO session_message VALUES ('m1', 'oc-1', 'user', 1, '{"text":"Review the OR lexeme query in internal/store/search.go for stopword issues."}')`)
	// Modern OpenCode: empty data.content, visible text in session_part.
	_, _ = db.Exec(`INSERT INTO session_message VALUES ('m2', 'oc-1', 'assistant', 2, '{"content":[]}')`)
	_, _ = db.Exec(`INSERT INTO session_part VALUES ('m2', 'oc-1', 0, 'text', '{"type":"text","text":"Filtered English stopwords before building the simple OR tsquery."}')`)
	_ = db.Close()

	sessions, err := chats.ScanOpenCode(ocDir, home, chats.ScanOptions{MinIdle: 2 * time.Minute})
	if err != nil {
		t.Fatalf("ScanOpenCode: %v", err)
	}
	if len(sessions) != 1 || sessions[0].ID != "opencode:oc-1" || sessions[0].Project != "krakozhia" {
		t.Fatalf("unexpected opencode sessions: %+v", sessions)
	}
	if !strings.Contains(sessions[0].RawExcerpt, "Filtered English stopwords") {
		t.Fatalf("missing session_part assistant text: %s", sessions[0].RawExcerpt)
	}
}

func mustJSON(t *testing.T, v any) string {
	t.Helper()
	b, err := json.Marshal(v)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	return string(b)
}

func TestScanByID(t *testing.T) {
	t.Parallel()

	home := t.TempDir()
	repo := filepath.Join(home, "projects", "krakozhia")
	if err := os.MkdirAll(filepath.Join(repo, ".git"), 0o755); err != nil {
		t.Fatalf("mkdir repo: %v", err)
	}

	agyDir := filepath.Join(home, ".gemini", "antigravity-cli")
	if err := os.MkdirAll(filepath.Join(agyDir, "cache"), 0o755); err != nil {
		t.Fatalf("mkdir agy cache: %v", err)
	}
	agyDB, err := sql.Open("sqlite", filepath.Join(agyDir, "conversation_summaries.db"))
	if err != nil {
		t.Fatalf("open agy sqlite: %v", err)
	}
	if _, err := agyDB.Exec(`CREATE TABLE conversation_summaries (
		conversation_id TEXT, title TEXT, workspace_uris TEXT,
		last_modified_time TEXT, parent_conversation_id TEXT, nesting_depth INTEGER,
		agent_name TEXT NOT NULL DEFAULT ''
	)`); err != nil {
		t.Fatalf("create agy table: %v", err)
	}
	freshTS := time.Now().UTC().Format("2006-01-02 15:04:05+00:00")
	wsJSON := mustJSON(t, []string{"file://" + repo})
	_, _ = agyDB.Exec(`INSERT INTO conversation_summaries VALUES ('agy-1', 'First Agy', ?, ?, '', 0, '')`, wsJSON, freshTS)
	_, _ = agyDB.Exec(`INSERT INTO conversation_summaries VALUES ('agy-2', 'Second Agy', ?, ?, '', 0, '')`, wsJSON, freshTS)
	_ = agyDB.Close()
	_ = os.WriteFile(filepath.Join(agyDir, "cache", "conversation_metadata.json"), []byte(`{}`), 0o600)
	agyTranscript := `{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Check single-session antigravity scan filtering by conversation ID."}` + "\n" +
		`{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Verified ScanAntigravity query filter returns only targeted IDs."}` + "\n"
	for _, id := range []string{"agy-1", "agy-2"} {
		dir := filepath.Join(agyDir, "brain", id, ".system_generated", "logs")
		_ = os.MkdirAll(dir, 0o755)
		_ = os.WriteFile(filepath.Join(dir, "transcript.jsonl"), []byte(agyTranscript), 0o600)
	}

	claudeDir := filepath.Join(home, ".claude", "projects")
	claudeProj := filepath.Join(claudeDir, "-home-projects-krakozhia")
	if err := os.MkdirAll(claudeProj, 0o755); err != nil {
		t.Fatalf("mkdir claude proj: %v", err)
	}
	writeClaude := func(fileName, sessionID, text string) {
		var rows []string
		if sessionID != "" {
			rows = append(rows, `{"type":"user","isSidechain":false,"sessionId":"`+sessionID+`","cwd":`+mustJSON(t, repo)+`,"timestamp":"2026-11-27T10:00:00Z","message":{"role":"user","content":"`+text+`"}}`)
		} else {
			rows = append(rows, `{"type":"user","isSidechain":false,"cwd":`+mustJSON(t, repo)+`,"timestamp":"2026-11-27T10:00:00Z","message":{"role":"user","content":"`+text+`"}}`)
		}
		rows = append(rows, `{"type":"assistant","isSidechain":false,"cwd":`+mustJSON(t, repo)+`,"timestamp":"2026-11-27T10:01:00Z","message":{"role":"assistant","content":"Implemented exact single session matching across all local scanners cleanly."}}`)
		_ = os.WriteFile(filepath.Join(claudeProj, fileName), []byte(strings.Join(rows, "\n")+"\n"), 0o600)
	}
	writeClaude("cl-a.jsonl", "cl-1", "Targeted Claude session with explicit sessionId matching single chat sync.")
	writeClaude("cl-b.jsonl", "cl-2", "Sibling Claude session that should be filtered out by targeted scan.")
	writeClaude("cl-stem.jsonl", "", "Fallback Claude session using filename stem when sessionId field is absent.")

	codexDir := filepath.Join(home, ".codex")
	codexSessDir := filepath.Join(codexDir, "sessions", "2026", "11", "27")
	if err := os.MkdirAll(codexSessDir, 0o755); err != nil {
		t.Fatalf("mkdir codex dir: %v", err)
	}
	writeCodex := func(fileName, id string) {
		lines := []string{
			`{"timestamp":"2026-11-27T12:00:00Z","type":"session_meta","payload":{"id":"` + id + `","cwd":` + mustJSON(t, repo) + `,"source":"cli","thread_source":"user"}}`,
			`{"timestamp":"2026-11-27T12:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Filter Codex rollout transcripts accurately when --id is specified."}]}}`,
			`{"timestamp":"2026-11-27T12:00:02Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Short-circuited parseCodexFile right after reading session_meta payload ID."}]}}`,
		}
		_ = os.WriteFile(filepath.Join(codexSessDir, fileName), []byte(strings.Join(lines, "\n")+"\n"), 0o600)
	}
	writeCodex("rollout-1.jsonl", "cx-1")
	writeCodex("rollout-2.jsonl", "cx-2")

	ocDir := filepath.Join(home, ".local", "share", "opencode")
	if err := os.MkdirAll(ocDir, 0o755); err != nil {
		t.Fatalf("mkdir opencode dir: %v", err)
	}
	ocDB, err := sql.Open("sqlite", filepath.Join(ocDir, "opencode.db"))
	if err != nil {
		t.Fatalf("open opencode sqlite: %v", err)
	}
	_, _ = ocDB.Exec(`
		CREATE TABLE session_v2 (id TEXT, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
		CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER, data TEXT);
		CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, data TEXT);
	`)
	ocMs := time.Now().UnixMilli()
	_, _ = ocDB.Exec(`INSERT INTO session_v2 VALUES ('oc-1', '', ?, 'OC 1', ?, ?)`, repo, ocMs, ocMs)
	_, _ = ocDB.Exec(`INSERT INTO session_v2 VALUES ('oc-2', '', ?, 'OC 2', ?, ?)`, repo, ocMs, ocMs)
	_, _ = ocDB.Exec(`INSERT INTO session_message VALUES ('m1', 'oc-1', 'user', 1, '{"text":"Filter OpenCode SQLite rows directly by session_v2.id on sync."}')`)
	_, _ = ocDB.Exec(`INSERT INTO session_message VALUES ('m2', 'oc-1', 'assistant', 2, '{"content":[{"type":"text","text":"Added IN clause filtering in loadOpenCodeCandidates when target IDs exist."}]}')`)
	_, _ = ocDB.Exec(`INSERT INTO session_message VALUES ('m3', 'oc-2', 'user', 1, '{"text":"Second OpenCode session that should not match single-ID lookup."}')`)
	_, _ = ocDB.Exec(`INSERT INTO session_message VALUES ('m4', 'oc-2', 'assistant', 2, '{"content":[{"type":"text","text":"This session belongs to another open window or historical run."}]}')`)
	_ = ocDB.Close()

	tests := []struct {
		name    string
		agent   string
		ids     map[string]struct{}
		wantIDs []string
	}{
		{
			name:    "antigravity_raw_external_id_fresh_with_zero_min_idle",
			agent:   "antigravity",
			ids:     map[string]struct{}{"agy-1": {}},
			wantIDs: []string{"antigravity:agy-1"},
		},
		{
			name:    "antigravity_prefixed_id",
			agent:   "antigravity",
			ids:     map[string]struct{}{"antigravity:agy-2": {}},
			wantIDs: []string{"antigravity:agy-2"},
		},
		{
			name:    "antigravity_cross_agent_prefix_returns_empty",
			agent:   "antigravity",
			ids:     map[string]struct{}{"claude:agy-1": {}},
			wantIDs: nil,
		},
		{
			name:    "claude_session_id_match",
			agent:   "claude",
			ids:     map[string]struct{}{"cl-1": {}},
			wantIDs: []string{"claude:cl-1"},
		},
		{
			name:    "claude_prefixed_id_match",
			agent:   "claude",
			ids:     map[string]struct{}{"claude:cl-2": {}},
			wantIDs: []string{"claude:cl-2"},
		},
		{
			name:    "claude_filename_stem_fallback",
			agent:   "claude",
			ids:     map[string]struct{}{"cl-stem": {}},
			wantIDs: []string{"claude:cl-stem"},
		},
		{
			name:    "claude_cross_agent_prefix_skips",
			agent:   "claude",
			ids:     map[string]struct{}{"antigravity:cl-1": {}},
			wantIDs: nil,
		},
		{
			name:    "codex_session_meta_id_match",
			agent:   "codex",
			ids:     map[string]struct{}{"cx-2": {}},
			wantIDs: []string{"codex:cx-2"},
		},
		{
			name:    "codex_cross_agent_prefix_skips",
			agent:   "codex",
			ids:     map[string]struct{}{"claude:cx-1": {}},
			wantIDs: nil,
		},
		{
			name:    "opencode_session_id_match",
			agent:   "opencode",
			ids:     map[string]struct{}{"oc-1": {}},
			wantIDs: []string{"opencode:oc-1"},
		},
		{
			name:    "opencode_cross_agent_prefix_skips",
			agent:   "opencode",
			ids:     map[string]struct{}{"codex:oc-1": {}},
			wantIDs: nil,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			opts := chats.ScanOptions{IDs: tc.ids}
			var (
				got []chats.Session
				err error
			)
			switch tc.agent {
			case "antigravity":
				got, err = chats.ScanAntigravity(agyDir, home, opts)
			case "claude":
				got, err = chats.ScanClaude(claudeDir, home, opts)
			case "codex":
				got, err = chats.ScanCodex(codexDir, home, opts)
			case "opencode":
				got, err = chats.ScanOpenCode(ocDir, home, opts)
			default:
				t.Fatalf("unexpected agent %q", tc.agent)
			}
			if err != nil {
				t.Fatalf("scan %s: %v", tc.agent, err)
			}
			var gotIDs []string
			for _, s := range got {
				gotIDs = append(gotIDs, s.ID)
			}
			slices.Sort(gotIDs)
			if !slices.Equal(gotIDs, tc.wantIDs) {
				t.Fatalf("got IDs %v, want %v", gotIDs, tc.wantIDs)
			}
		})
	}
}

func TestFormatTurnsStripsUserSettingsChange(t *testing.T) {
	t.Parallel()

	tests := []struct {
		name        string
		turns       []chats.Turn
		wantOK      bool
		wantContain string
		wantAbsent  string
	}{
		{
			name: "short_ping_with_user_settings_change_is_dropped",
			turns: []chats.Turn{
				{
					Role: "user",
					Text: "<USER_REQUEST>\nping\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 4 Neon.\n</USER_SETTINGS_CHANGE>",
				},
			},
			wantOK: false,
		},
		{
			name: "substantial_conversation_strips_user_settings_change",
			turns: []chats.Turn{
				{
					Role: "user",
					Text: "<USER_REQUEST>\nInspect why krakozhia sync-chats created a project for a temporary probe.\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>\nSwitched model selection for the session.\n</USER_SETTINGS_CHANGE>",
				},
				{
					Role: "assistant",
					Text: "Added settings change tag stripping and temporary workspace filtering in internal/chats.",
				},
			},
			wantOK:      true,
			wantContain: "Inspect why krakozhia sync-chats created a project",
			wantAbsent:  "<USER_SETTINGS_CHANGE>",
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, ok := chats.FormatTurns(tc.turns, 0)
			if ok != tc.wantOK {
				t.Fatalf("FormatTurns() ok = %v, want %v (excerpt=%q)", ok, tc.wantOK, got)
			}
			if !tc.wantOK {
				return
			}
			if !strings.Contains(got, tc.wantContain) {
				t.Fatalf("excerpt %q missing %q", got, tc.wantContain)
			}
			if strings.Contains(got, tc.wantAbsent) || strings.Contains(got, "Switched model selection") {
				t.Fatalf("settings change tag leaked into excerpt: %q", got)
			}
		})
	}
}

func TestScanSkipsEphemeralTempWorkspaces(t *testing.T) {
	t.Parallel()

	home := t.TempDir()
	tempWS := t.TempDir()
	repo := filepath.Join(home, "projects", "krakozhia")
	if err := os.MkdirAll(filepath.Join(repo, ".git"), 0o755); err != nil {
		t.Fatalf("mkdir repo: %v", err)
	}

	agyDir := filepath.Join(home, ".gemini", "antigravity-cli")
	_ = os.MkdirAll(filepath.Join(agyDir, "cache"), 0o755)
	agyDB, err := sql.Open("sqlite", filepath.Join(agyDir, "conversation_summaries.db"))
	if err != nil {
		t.Fatalf("open agy sqlite: %v", err)
	}
	_, _ = agyDB.Exec(`CREATE TABLE conversation_summaries (
		conversation_id TEXT, title TEXT, workspace_uris TEXT,
		last_modified_time TEXT, parent_conversation_id TEXT, nesting_depth INTEGER,
		agent_name TEXT NOT NULL DEFAULT ''
	)`)
	ts := time.Now().UTC().Add(-10 * time.Minute).Format("2006-01-02 15:04:05+00:00")
	_, _ = agyDB.Exec(`INSERT INTO conversation_summaries VALUES ('agy-temp', 'Temp Agy', ?, ?, '', 0, '')`, mustJSON(t, []string{"file://" + tempWS}), ts)
	_, _ = agyDB.Exec(`INSERT INTO conversation_summaries VALUES ('agy-home', 'Home Agy', ?, ?, '', 0, '')`, mustJSON(t, []string{"file://" + repo}), ts)
	_ = agyDB.Close()
	_ = os.WriteFile(filepath.Join(agyDir, "cache", "conversation_metadata.json"), []byte(`{}`), 0o600)
	agyTranscript := `{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Verify that temporary directories outside HOME are excluded by Antigravity chat scan."}` + "\n" +
		`{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Confirmed ephemeral temporary directory sessions are skipped while repo chats stay included."}` + "\n"
	for _, id := range []string{"agy-temp", "agy-home"} {
		dir := filepath.Join(agyDir, "brain", id, ".system_generated", "logs")
		_ = os.MkdirAll(dir, 0o755)
		_ = os.WriteFile(filepath.Join(dir, "transcript.jsonl"), []byte(agyTranscript), 0o600)
	}

	claudeDir := filepath.Join(home, ".claude", "projects")
	claudeProj := filepath.Join(claudeDir, "-home-projects-krakozhia")
	_ = os.MkdirAll(claudeProj, 0o755)
	writeClaude := func(id, ws string) {
		lines := []string{
			`{"type":"user","isSidechain":false,"sessionId":"` + id + `","cwd":` + mustJSON(t, ws) + `,"timestamp":"2026-11-27T10:00:00Z","message":{"role":"user","content":"Verify Claude scanner ignores temporary workspace folders outside HOME."}}`,
			`{"type":"assistant","isSidechain":false,"cwd":` + mustJSON(t, ws) + `,"timestamp":"2026-11-27T10:01:00Z","message":{"role":"assistant","content":"Added ephemeral temp workspace filtering cleanly for all scanners."}}`,
		}
		_ = os.WriteFile(filepath.Join(claudeProj, id+".jsonl"), []byte(strings.Join(lines, "\n")+"\n"), 0o600)
	}
	writeClaude("cl-temp", tempWS)
	writeClaude("cl-home", repo)

	codexDir := filepath.Join(home, ".codex")
	codexSessDir := filepath.Join(codexDir, "sessions", "2026", "11", "27")
	_ = os.MkdirAll(codexSessDir, 0o755)
	writeCodex := func(id, ws string) {
		lines := []string{
			`{"timestamp":"2026-11-27T12:00:00Z","type":"session_meta","payload":{"id":"` + id + `","cwd":` + mustJSON(t, ws) + `,"source":"cli","thread_source":"user"}}`,
			`{"timestamp":"2026-11-27T12:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Verify Codex scanner excludes temporary probe directories outside HOME."}]}}`,
			`{"timestamp":"2026-11-27T12:00:02Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Skipped Codex rollout files whose workspace cwd lives inside an OS temp dir."}]}}`,
		}
		_ = os.WriteFile(filepath.Join(codexSessDir, "rollout-"+id+".jsonl"), []byte(strings.Join(lines, "\n")+"\n"), 0o600)
	}
	writeCodex("cx-temp", tempWS)
	writeCodex("cx-home", repo)

	ocDir := filepath.Join(home, ".local", "share", "opencode")
	_ = os.MkdirAll(ocDir, 0o755)
	ocDB, err := sql.Open("sqlite", filepath.Join(ocDir, "opencode.db"))
	if err != nil {
		t.Fatalf("open opencode sqlite: %v", err)
	}
	_, _ = ocDB.Exec(`
		CREATE TABLE session_v2 (id TEXT, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
		CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER, data TEXT);
		CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, data TEXT);
	`)
	ocMs := time.Now().Add(-10 * time.Minute).UnixMilli()
	_, _ = ocDB.Exec(`INSERT INTO session_v2 VALUES ('oc-temp', '', ?, 'Temp OC', ?, ?)`, tempWS, ocMs, ocMs)
	_, _ = ocDB.Exec(`INSERT INTO session_v2 VALUES ('oc-home', '', ?, 'Home OC', ?, ?)`, repo, ocMs, ocMs)
	_, _ = ocDB.Exec(`INSERT INTO session_message VALUES ('m1', 'oc-temp', 'user', 1, '{"text":"Verify OpenCode scanner excludes temporary workspaces outside HOME."}')`)
	_, _ = ocDB.Exec(`INSERT INTO session_message VALUES ('m2', 'oc-temp', 'assistant', 2, '{"content":[{"type":"text","text":"Skipping temporary directory session in ScanOpenCode before loading turns."}]}')`)
	_, _ = ocDB.Exec(`INSERT INTO session_message VALUES ('m3', 'oc-home', 'user', 1, '{"text":"Verify OpenCode scanner keeps real repository workspaces inside HOME."}')`)
	_, _ = ocDB.Exec(`INSERT INTO session_message VALUES ('m4', 'oc-home', 'assistant', 2, '{"content":[{"type":"text","text":"Kept repository session inside HOME after filtering temporary workspaces."}]}')`)
	_ = ocDB.Close()

	tests := []struct {
		name    string
		agent   string
		wantIDs []string
	}{
		{name: "antigravity_skips_temp_workspace", agent: "antigravity", wantIDs: []string{"antigravity:agy-home"}},
		{name: "claude_skips_temp_workspace", agent: "claude", wantIDs: []string{"claude:cl-home"}},
		{name: "codex_skips_temp_workspace", agent: "codex", wantIDs: []string{"codex:cx-home"}},
		{name: "opencode_skips_temp_workspace", agent: "opencode", wantIDs: []string{"opencode:oc-home"}},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			var (
				got []chats.Session
				err error
			)
			switch tc.agent {
			case "antigravity":
				got, err = chats.ScanAntigravity(agyDir, home, chats.ScanOptions{})
			case "claude":
				got, err = chats.ScanClaude(claudeDir, home, chats.ScanOptions{})
			case "codex":
				got, err = chats.ScanCodex(codexDir, home, chats.ScanOptions{})
			case "opencode":
				got, err = chats.ScanOpenCode(ocDir, home, chats.ScanOptions{})
			default:
				t.Fatalf("unexpected agent %q", tc.agent)
			}
			if err != nil {
				t.Fatalf("scan %s: %v", tc.agent, err)
			}
			var gotIDs []string
			for _, s := range got {
				gotIDs = append(gotIDs, s.ID)
			}
			slices.Sort(gotIDs)
			if !slices.Equal(gotIDs, tc.wantIDs) {
				t.Fatalf("got IDs %v, want %v", gotIDs, tc.wantIDs)
			}
		})
	}
}

func TestScanTempWorkspaceBoundaries(t *testing.T) {
	t.Parallel()

	osTempRoot := os.TempDir() //nolint:usetesting // explicitly tests ephemeral workspace detection against the host os.TempDir() root.
	tempProbe := filepath.Join(osTempRoot, "krakozhia-probe")
	tempProbeURI := "file://" + filepath.ToSlash(tempProbe)
	if !strings.HasPrefix(filepath.ToSlash(tempProbe), "/") {
		tempProbeURI = "file:///" + filepath.ToSlash(tempProbe)
	}

	tests := []struct {
		name      string
		workspace string
		homeDir   string
		useHome   bool
		wantCount int
	}{
		{name: "skips_var_tmp", workspace: "/var/tmp/probe-1", wantCount: 0},
		{name: "skips_private_tmp", workspace: "/private/tmp/probe-2", wantCount: 0},
		{name: "skips_private_var_tmp", workspace: "/private/var/tmp/probe-3", wantCount: 0},
		{name: "skips_var_folders", workspace: "/var/folders/ab/cdef/T/probe-4", wantCount: 0},
		{name: "skips_private_var_folders", workspace: "/private/var/folders/ab/cdef/T/probe-5", wantCount: 0},
		{name: "skips_exact_tmp_root", workspace: "/tmp", wantCount: 0},
		{name: "skips_os_temp_inside_parent_home", workspace: tempProbe, homeDir: filepath.Dir(filepath.Clean(osTempRoot)), wantCount: 0},
		{name: "skips_os_temp_file_uri", workspace: tempProbeURI, homeDir: filepath.Dir(filepath.Clean(osTempRoot)), wantCount: 0},
		{name: "keeps_tmp_prefix_lookalike", workspace: "/tmp-repo/project", wantCount: 1},
		{name: "keeps_empty_workspace", workspace: "", wantCount: 1},
		{name: "keeps_exact_home_dir", useHome: true, wantCount: 1},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			home := tc.homeDir
			if home == "" {
				home = t.TempDir()
			}
			ws := tc.workspace
			if tc.useHome {
				ws = home
			}
			codexDir := filepath.Join(t.TempDir(), ".codex")
			sessDir := filepath.Join(codexDir, "sessions", "2026", "12", "10")
			if err := os.MkdirAll(sessDir, 0o755); err != nil {
				t.Fatalf("mkdir codex sess dir: %v", err)
			}
			lines := []string{
				`{"timestamp":"2026-12-10T22:00:00Z","type":"session_meta","payload":{"id":"cx-bound","cwd":` + mustJSON(t, ws) + `,"source":"cli","thread_source":"user"}}`,
				`{"timestamp":"2026-12-10T22:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Verify boundary handling across all temporary directory prefixes and home containment."}]}}`,
				`{"timestamp":"2026-12-10T22:00:02Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Checked prefix matching boundaries accurately without false positives on sibling names."}]}}`,
			}
			if err := os.WriteFile(filepath.Join(sessDir, "rollout-bound.jsonl"), []byte(strings.Join(lines, "\n")+"\n"), 0o600); err != nil {
				t.Fatalf("write rollout: %v", err)
			}
			got, err := chats.ScanCodex(codexDir, home, chats.ScanOptions{})
			if err != nil {
				t.Fatalf("ScanCodex: %v", err)
			}
			if len(got) != tc.wantCount {
				t.Fatalf("len(got) = %d, want %d (%+v)", len(got), tc.wantCount, got)
			}
		})
	}
}

func TestScanOpenCodeSessionPartHandling(t *testing.T) {
	t.Parallel()

	nowMs := time.Now().Add(-10 * time.Minute).UnixMilli()
	longUserPrompt := "Please audit every SQLite query path in OpenCode so partial message reads never overwrite stored transcripts."

	cases := []struct {
		name            string
		setupSchema     string
		insertParts     string
		wantIDs         []string
		wantExcerptText string
	}{
		{
			name: "missing_session_part_table_keeps_legacy_session",
			setupSchema: `
				CREATE TABLE session_v2 (id TEXT, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
				CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER, data TEXT);
			`,
			wantIDs:         []string{"opencode:oc-legacy"},
			wantExcerptText: "Inline legacy assistant reply.",
		},
		{
			name: "part_iteration_error_after_valid_part_skips_corrupt_session",
			setupSchema: `
				CREATE TABLE session_v2 (id TEXT, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
				CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER, data TEXT);
				CREATE TABLE session_part_raw (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, raw_data TEXT);
				CREATE INDEX idx_session_part_raw_order ON session_part_raw (session_id, type, ordinal);
				CREATE VIEW session_part AS
					SELECT message_id, session_id, ordinal, type,
						CASE WHEN ordinal = 2 THEN CAST(zeroblob(2000000000) AS TEXT) ELSE raw_data END AS data
					FROM session_part_raw;
			`,
			insertParts: `
				INSERT INTO session_part_raw (message_id, session_id, ordinal, type, raw_data) VALUES
					('m-good-a', 'oc-good', 1, 'text', '{"text":"Healthy part assistant reply."}'),
					('m-bad-a', 'oc-bad', 1, 'text', '{"text":"First valid assistant part before failure."}'),
					('m-bad-a', 'oc-bad', 2, 'text', '{"text":"Unreachable due to view overflow."}');
			`,
			wantIDs:         []string{"opencode:oc-good"},
			wantExcerptText: "Healthy part assistant reply.",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			home := t.TempDir()
			repo := filepath.Join(home, "projects", "krakozhia")
			if err := os.MkdirAll(filepath.Join(repo, ".git"), 0o755); err != nil {
				t.Fatalf("mkdir repo: %v", err)
			}
			ocDir := filepath.Join(home, ".local", "share", "opencode")
			if err := os.MkdirAll(ocDir, 0o755); err != nil {
				t.Fatalf("mkdir opencode dir: %v", err)
			}
			db, err := sql.Open("sqlite", filepath.Join(ocDir, "opencode.db"))
			if err != nil {
				t.Fatalf("open sqlite: %v", err)
			}
			if _, err := db.Exec(tc.setupSchema); err != nil {
				t.Fatalf("create schema: %v", err)
			}
			if tc.insertParts == "" {
				if _, err := db.Exec(`INSERT INTO session_v2 VALUES ('oc-legacy', '', ?, 'Legacy Session', ?, ?)`, repo, nowMs, nowMs); err != nil {
					t.Fatalf("insert legacy session: %v", err)
				}
				if _, err := db.Exec(`INSERT INTO session_message VALUES ('m-leg-u', 'oc-legacy', 'user', 1, ?)`, mustJSON(t, map[string]string{"text": longUserPrompt})); err != nil {
					t.Fatalf("insert legacy user msg: %v", err)
				}
				if _, err := db.Exec(`INSERT INTO session_message VALUES ('m-leg-a', 'oc-legacy', 'assistant', 2, '{"content":[{"type":"text","text":"Inline legacy assistant reply."}]}')`); err != nil {
					t.Fatalf("insert legacy assistant msg: %v", err)
				}
			} else {
				for _, id := range []string{"oc-good", "oc-bad"} {
					if _, err := db.Exec(`INSERT INTO session_v2 VALUES (?, '', ?, ?, ?, ?)`, id, repo, id, nowMs, nowMs); err != nil {
						t.Fatalf("insert session %s: %v", id, err)
					}
					if _, err := db.Exec(`INSERT INTO session_message VALUES (?, ?, 'user', 1, ?)`, "m-"+id+"-u", id, mustJSON(t, map[string]string{"text": longUserPrompt})); err != nil {
						t.Fatalf("insert user msg %s: %v", id, err)
					}
					msgID := "m-good-a"
					if id == "oc-bad" {
						msgID = "m-bad-a"
					}
					if _, err := db.Exec(`INSERT INTO session_message VALUES (?, ?, 'assistant', 2, '{}')`, msgID, id); err != nil {
						t.Fatalf("insert assistant msg %s: %v", id, err)
					}
				}
				if _, err := db.Exec(tc.insertParts); err != nil {
					t.Fatalf("insert parts: %v", err)
				}
			}
			if err := db.Close(); err != nil {
				t.Fatalf("close sqlite: %v", err)
			}

			got, err := chats.ScanOpenCode(ocDir, home, chats.ScanOptions{})
			if err != nil {
				t.Fatalf("ScanOpenCode: %v", err)
			}
			var gotIDs []string
			for _, s := range got {
				gotIDs = append(gotIDs, s.ID)
			}
			if !slices.Equal(gotIDs, tc.wantIDs) {
				t.Fatalf("got session IDs %v, want %v", gotIDs, tc.wantIDs)
			}
			if len(got) == 1 && !strings.Contains(got[0].RawExcerpt, tc.wantExcerptText) {
				t.Fatalf("excerpt missing %q:\n%s", tc.wantExcerptText, got[0].RawExcerpt)
			}
		})
	}
}
