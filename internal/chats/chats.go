// Package chats extracts and redacts top-level conversation transcripts from AI coding clients.
package chats

import (
	"crypto/sha256"
	"encoding/hex"
	"maps"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/secrets"
)

const (
	defaultMaxExcerptRunes = 20000
	maxTurnRunes           = 4000
	minSessionRunes        = 80
)

// Turn represents one visible user or assistant message in a conversation.
type Turn struct {
	Role string
	Text string
}

// Session holds a redacted, compact conversation excerpt ready for server ingestion.
type Session struct {
	ID             string
	SourceAgent    string
	ExternalID     string
	Project        string
	WorkspacePath  string
	RepoFullName   string
	Title          string
	StartedAt      time.Time
	UpdatedAt      time.Time
	TranscriptHash string
	RawExcerpt     string
}

// ScanOptions filters which local client sessions are returned.
type ScanOptions struct {
	Since   time.Time
	MinIdle time.Duration
	Now     time.Time
	IDs     map[string]struct{}
}

func (o ScanOptions) now() time.Time {
	if !o.Now.IsZero() {
		return o.Now
	}
	return time.Now().UTC()
}

func (o ScanOptions) inWindow(updated time.Time) bool {
	if !o.Since.IsZero() && updated.Before(o.Since) {
		return false
	}
	if o.MinIdle > 0 && updated.After(o.now().Add(-o.MinIdle)) {
		return false
	}
	return true
}

func (o ScanOptions) matchID(agent, externalID string) bool {
	if len(o.IDs) == 0 {
		return true
	}
	if _, ok := o.IDs[externalID]; ok {
		return true
	}
	_, ok := o.IDs[agent+":"+externalID]
	return ok
}

func (o ScanOptions) agentExternalIDs(agent string) ([]string, bool) {
	if len(o.IDs) == 0 {
		return nil, false
	}
	seen := make(map[string]struct{}, len(o.IDs))
	for raw := range o.IDs {
		if raw == "" {
			continue
		}
		if prefix, ext, hasColon := strings.Cut(raw, ":"); hasColon {
			if prefix == agent && ext != "" {
				seen[ext] = struct{}{}
			}
			continue
		}
		seen[raw] = struct{}{}
	}
	if len(seen) == 0 {
		return nil, true
	}
	return slices.Sorted(maps.Keys(seen)), true
}

func sqlInClause(column string, ids []string) (string, []any) {
	if len(ids) == 0 {
		return "", nil
	}
	args := make([]any, len(ids))
	for i, id := range ids {
		args[i] = id
	}
	return " AND " + column + " IN (" + strings.Repeat("?,", len(ids)-1) + "?)", args
}

func cleanWorkspacePath(workspacePath string) string {
	ws := strings.TrimSpace(workspacePath)
	if after, ok := strings.CutPrefix(ws, "file://"); ok {
		if u, err := url.PathUnescape(after); err == nil {
			ws = u
		} else {
			ws = after
		}
		if len(ws) >= 3 && ws[0] == '/' && isASCIILetter(ws[1]) && ws[2] == ':' {
			ws = ws[1:]
		}
	}
	return ws
}

func isASCIILetter(b byte) bool {
	return (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z')
}

var ephemeralTempPrefixes = []string{
	"/tmp",
	"/var/tmp",
	"/private/tmp",
	"/private/var/tmp",
	"/var/folders",
	"/private/var/folders",
}

func cleanPathForPrefix(p string) string {
	clean := filepath.ToSlash(filepath.Clean(p))
	if runtime.GOOS == "windows" {
		clean = strings.ToLower(clean)
	}
	return strings.TrimRight(clean, "/")
}

func hasSlashPathPrefix(path, prefix string) bool {
	if prefix == "" {
		return false
	}
	return path == prefix || strings.HasPrefix(path, prefix+"/")
}

func matchTempPrefix(clean, rawPrefix string) int {
	prefix := cleanPathForPrefix(rawPrefix)
	if prefix == "" || (len(prefix) == 2 && prefix[1] == ':') {
		return 0
	}
	if hasSlashPathPrefix(clean, prefix) {
		return len(prefix)
	}
	return 0
}

func isEphemeralTempWorkspace(workspacePath, homeDir string) bool {
	ws := cleanWorkspacePath(workspacePath)
	if ws == "" {
		return false
	}
	clean := cleanPathForPrefix(ws)
	homeMatchLen := 0
	if homeDir != "" {
		cleanHome := cleanPathForPrefix(homeDir)
		if hasSlashPathPrefix(clean, cleanHome) {
			homeMatchLen = len(cleanHome)
		}
	}
	bestTempLen := 0
	for _, prefix := range ephemeralTempPrefixes {
		if hasSlashPathPrefix(clean, prefix) {
			bestTempLen = max(bestTempLen, len(prefix))
		}
	}
	if rawTemp := os.TempDir(); rawTemp != "" {
		bestTempLen = max(bestTempLen, matchTempPrefix(clean, rawTemp))
		if resolved, err := filepath.EvalSymlinks(rawTemp); err == nil && resolved != rawTemp {
			bestTempLen = max(bestTempLen, matchTempPrefix(clean, resolved))
		}
	}
	return bestTempLen > homeMatchLen
}

// ResolveWorkspace maps a workspace path or file:// URI to a canonical short project name and optional GitHub "owner/repo".
func ResolveWorkspace(workspacePath, homeDir string) (project, repoFullName string) {
	ws := cleanWorkspacePath(workspacePath)
	if ws == "" {
		return "general", ""
	}
	clean := stripWorktreePath(filepath.Clean(ws))
	if clean == "." || clean == "/" || filepath.Dir(clean) == clean {
		return "general", ""
	}
	cleanHome := ""
	if homeDir != "" {
		cleanHome = filepath.Clean(homeDir)
		if clean == cleanHome {
			return "home", ""
		}
	}

	// Walk up once to find a git repository root, stopping before homeDir and filesystem root.
	cur := clean
	for cur != "/" && cur != "." && (cleanHome == "" || cur != cleanHome) {
		gitPath := filepath.Join(cur, ".git")
		if info, err := os.Stat(gitPath); err == nil {
			if !info.IsDir() {
				if mainRoot := resolveGitWorktreeRoot(cur, gitPath); mainRoot != "" {
					configPath := filepath.Join(mainRoot, ".git", "config")
					return sanitizeProjectName(filepath.Base(mainRoot)), ParseGitHubRemoteURL(readOriginURL(configPath))
				}
				return sanitizeProjectName(filepath.Base(cur)), ""
			}
			configPath := filepath.Join(gitPath, "config")
			return sanitizeProjectName(filepath.Base(cur)), ParseGitHubRemoteURL(readOriginURL(configPath))
		}
		parent := filepath.Dir(cur)
		if parent == cur {
			break
		}
		cur = parent
	}
	return sanitizeProjectName(filepath.Base(clean)), ""
}

// stripWorktreePath trims known agent worktree suffixes so deleted or remote-host paths keep the parent repository root.
func stripWorktreePath(clean string) string {
	slashed := filepath.ToSlash(clean)
	best := len(slashed)
	for _, marker := range []string{
		"/.claude/worktrees/",
		"/.delta/worktrees/",
		"/.worktrees/",
		"/.git/worktrees/",
	} {
		if idx := strings.Index(slashed, marker); idx > 0 && idx < best {
			best = idx
		}
	}
	if best < len(slashed) {
		return filepath.Clean(filepath.FromSlash(slashed[:best]))
	}
	return clean
}

// ResolveProject maps a workspace path or file:// URI to a canonical short project name.
func ResolveProject(workspacePath, homeDir string) string {
	project, _ := ResolveWorkspace(workspacePath, homeDir)
	return project
}

func resolveGitWorktreeRoot(worktreeDir, gitFile string) string {
	raw, err := os.ReadFile(gitFile)
	if err != nil {
		return ""
	}
	line, _, _ := strings.Cut(strings.TrimSpace(string(raw)), "\n")
	gitDir, ok := strings.CutPrefix(strings.TrimSpace(line), "gitdir:")
	if !ok {
		return ""
	}
	gitDir = strings.TrimSpace(gitDir)
	if gitDir == "" {
		return ""
	}
	if !filepath.IsAbs(gitDir) {
		gitDir = filepath.Join(worktreeDir, gitDir)
	}
	slashed := filepath.ToSlash(filepath.Clean(gitDir))
	if before, _, found := strings.Cut(slashed, "/.git/worktrees/"); found && before != "" {
		return filepath.FromSlash(before)
	}
	return ""
}

func readOriginURL(configPath string) string {
	raw, err := os.ReadFile(configPath)
	if err != nil {
		return ""
	}
	inOrigin := false
	for line := range strings.SplitSeq(string(raw), "\n") {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" || strings.HasPrefix(trimmed, "#") || strings.HasPrefix(trimmed, ";") {
			continue
		}
		if strings.HasPrefix(trimmed, "[") && strings.HasSuffix(trimmed, "]") {
			inOrigin = trimmed == `[remote "origin"]`
			continue
		}
		if !inOrigin {
			continue
		}
		key, val, ok := strings.Cut(trimmed, "=")
		if ok && strings.EqualFold(strings.TrimSpace(key), "url") {
			return strings.TrimSpace(val)
		}
	}
	return ""
}

// ParseGitHubRemoteURL normalizes a GitHub SSH or HTTPS remote URL into "owner/repo", or "".
func ParseGitHubRemoteURL(rawURL string) string {
	raw := strings.TrimSpace(rawURL)
	if raw == "" {
		return ""
	}
	var path string
	if after, ok := strings.CutPrefix(raw, "git@github.com:"); ok {
		path = after
	} else if strings.Contains(raw, "://") {
		u, err := url.Parse(raw)
		if err != nil || !strings.EqualFold(u.Hostname(), "github.com") {
			return ""
		}
		path = u.Path
	} else {
		return ""
	}
	path = strings.TrimPrefix(path, "/")
	path = strings.TrimSuffix(path, "/")
	path = strings.TrimSuffix(path, ".git")
	owner, repo, ok := strings.Cut(path, "/")
	if !ok || owner == "" || repo == "" || strings.Contains(repo, "/") {
		return ""
	}
	return owner + "/" + repo
}

func sanitizeProjectName(name string) string {
	name = strings.TrimSpace(name)
	name = strings.ReplaceAll(name, "/", "-")
	name = strings.ReplaceAll(name, " ", "-")
	if name == "" || name == "." || name == ".." {
		return "general"
	}
	return name
}

var (
	blockTagPatterns = []*regexp.Regexp{
		regexp.MustCompile(`(?s)<system-reminder>.*?</system-reminder>`),
		regexp.MustCompile(`(?s)<SYSTEM_MESSAGE>.*?</SYSTEM_MESSAGE>`),
		regexp.MustCompile(`(?s)<CONTEXT_SUMMARY>.*?</CONTEXT_SUMMARY>`),
		regexp.MustCompile(`(?s)<ADDITIONAL_METADATA>.*?</ADDITIONAL_METADATA>`),
		regexp.MustCompile(`(?s)<local-command-caveat>.*?</local-command-caveat>`),
		regexp.MustCompile(`(?s)<command-name>.*?</command-name>`),
		regexp.MustCompile(`(?s)<command-message>.*?</command-message>`),
		regexp.MustCompile(`(?s)<command-args>.*?</command-args>`),
		regexp.MustCompile(`(?s)<local-command-stdout>.*?</local-command-stdout>`),
		regexp.MustCompile(`(?s)<task-notification>.*?</task-notification>`),
		regexp.MustCompile(`(?s)<environment_context>.*?</environment_context>`),
		regexp.MustCompile(`(?s)# AGENTS\.md instructions[^\n]*\n*<INSTRUCTIONS>.*?</INSTRUCTIONS>`),
		regexp.MustCompile(`(?s)<INSTRUCTIONS>.*?</INSTRUCTIONS>`),
		regexp.MustCompile(`(?s)<skill>.*?</skill>`),
		regexp.MustCompile(`(?s)<USER_SETTINGS_CHANGE>.*?</USER_SETTINGS_CHANGE>`),
	}
	unwrapTagPatterns = []*regexp.Regexp{
		regexp.MustCompile(`<USER_REQUEST>\s*`),
		regexp.MustCompile(`\s*</USER_REQUEST>`),
		regexp.MustCompile(`<pasted_content[^>]*>\s*`),
		regexp.MustCompile(`\s*</pasted_content[^>]*>`),
	}
	multiBlank = regexp.MustCompile(`\n{3,}`)
)

func cleanTurnText(raw string) string {
	s := strings.ReplaceAll(raw, "\r\n", "\n")
	for _, pat := range blockTagPatterns {
		s = pat.ReplaceAllString(s, "")
	}
	for _, pat := range unwrapTagPatterns {
		s = pat.ReplaceAllString(s, "")
	}
	s = multiBlank.ReplaceAllString(s, "\n\n")
	return strings.TrimSpace(s)
}

// FormatTurns builds a redacted, length-bounded conversation excerpt and reports whether it is substantial.
func FormatTurns(turns []Turn, maxRunes int) (string, bool) {
	if maxRunes <= 0 {
		maxRunes = defaultMaxExcerptRunes
	}
	var cleaned []Turn
	hasUser := false
	totalRunes := 0
	for _, t := range turns {
		text := cleanTurnText(t.Text)
		if text == "" {
			continue
		}
		text, _ = secrets.Redact(text)
		text = truncateRunes(text, maxTurnRunes)
		role := "Assistant"
		if strings.EqualFold(t.Role, "user") {
			role = "User"
			hasUser = true
		}
		cleaned = append(cleaned, Turn{Role: role, Text: text})
		totalRunes += utf8.RuneCountInString(text)
	}
	if !hasUser || totalRunes < minSessionRunes {
		return "", false
	}

	var b strings.Builder
	for i, t := range cleaned {
		if i > 0 {
			b.WriteString("\n\n")
		}
		b.WriteString(t.Role)
		b.WriteString(": ")
		b.WriteString(t.Text)
	}
	const omissionMarker = "\n\n[... middle turns omitted ...]\n\n"
	excerpt := b.String()
	rs := []rune(excerpt)
	if len(rs) > maxRunes {
		markerLen := utf8.RuneCountInString(omissionMarker)
		if maxRunes <= markerLen {
			excerpt = string(rs[:maxRunes])
		} else {
			budget := maxRunes - markerLen
			headLim := budget * 2 / 5
			tailLim := budget - headLim
			excerpt = string(rs[:headLim]) + omissionMarker + string(rs[len(rs)-tailLim:])
		}
	}
	return strings.TrimSpace(excerpt), true
}

func hashExcerpt(s string) string {
	sum := sha256.Sum256([]byte(s))
	return hex.EncodeToString(sum[:])
}

func truncateRunes(s string, limit int) string {
	if utf8.RuneCountInString(s) <= limit {
		return s
	}
	return string([]rune(s)[:limit])
}

func deriveTitle(explicit string, turns []Turn) string {
	if t := strings.TrimSpace(explicit); t != "" {
		redacted, _ := secrets.Redact(strings.ReplaceAll(t, "\n", " "))
		return truncateRunes(redacted, 120)
	}
	for _, t := range turns {
		if strings.EqualFold(t.Role, "user") {
			if c := cleanTurnText(t.Text); c != "" {
				firstLine, _, _ := strings.Cut(c, "\n")
				redacted, _ := secrets.Redact(strings.TrimSpace(firstLine))
				return truncateRunes(redacted, 100)
			}
		}
	}
	return "Untitled Session"
}

func parseTimeFlex(raw string) (time.Time, bool) {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return time.Time{}, false
	}
	layouts := []string{
		time.RFC3339Nano,
		time.RFC3339,
		"2006-01-02 15:04:05.999999999Z07:00",
		"2006-01-02 15:04:05Z07:00",
		"2006-01-02 15:04:05.999999999-07:00",
		"2006-01-02 15:04:05-07:00",
		"2006-01-02 15:04:05",
	}
	for _, layout := range layouts {
		if t, err := time.Parse(layout, raw); err == nil {
			return t.UTC(), true
		}
	}
	return time.Time{}, false
}
