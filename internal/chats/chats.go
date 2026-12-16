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
	defaultMaxExcerptRunes      = 20000
	maxTurnRunes                = 4000
	minSessionRunes             = 80
	compactMiddleAssistantRunes = 400

	// OmissionMarker separates kept turns when middle turns are omitted to fit a rune budget.
	OmissionMarker = "[... middle turns omitted ...]"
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
// When a conversation exceeds maxRunes, it compacts middle assistant turns first and trims on turn boundaries
// so user instructions and role prefixes stay intact.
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

	if rendered := renderFormattedTurns(cleaned); utf8.RuneCountInString(rendered) <= maxRunes {
		return rendered, true
	}

	// Stage 1: preserve all User turns plus opening and closing Assistant turns; compact middle Assistant turns.
	budgeted := compactAssistantTurns(cleaned, compactMiddleAssistantRunes, true)
	if rendered := renderFormattedTurns(budgeted); utf8.RuneCountInString(rendered) <= maxRunes {
		return rendered, true
	}

	// Stage 2: compact all Assistant turns from the original cleaned list while keeping all User turns intact.
	for _, asstCap := range []int{240, 120} {
		budgeted = compactAssistantTurns(cleaned, asstCap, false)
		if rendered := renderFormattedTurns(budgeted); utf8.RuneCountInString(rendered) <= maxRunes {
			return rendered, true
		}
	}

	// Stage 3: drop middle Assistant turns (keeping User turns and final Assistant turn) on turn boundaries.
	if userOnly := dropMiddleAssistantTurns(budgeted); len(userOnly) > 0 {
		if rendered := renderFormattedTurns(userOnly); utf8.RuneCountInString(rendered) <= maxRunes {
			return rendered, true
		}
		budgeted = userOnly
	}

	// Stage 4: keep head and tail turns on clean turn boundaries around the omission marker.
	return strings.TrimSpace(fitTurnsHeadTail(budgeted, maxRunes, false)), true
}

// FormatUserFocusedTurns budgets pre-cleaned turns on turn boundaries, compacting and dropping
// Assistant turns before trimming User turns around OmissionMarker.
func FormatUserFocusedTurns(turns []Turn, maxRunes int, assistantCaps ...int) string {
	if len(turns) == 0 {
		return ""
	}
	if len(assistantCaps) == 0 {
		assistantCaps = []int{300, 140}
	}
	var budgeted []Turn
	for _, asstCap := range assistantCaps {
		budgeted = compactAssistantTurns(turns, asstCap, false)
		if rendered := renderFormattedTurns(budgeted); utf8.RuneCountInString(rendered) <= maxRunes {
			return rendered
		}
	}
	if userOnly := dropMiddleAssistantTurns(budgeted); len(userOnly) > 0 {
		if rendered := renderFormattedTurns(userOnly); utf8.RuneCountInString(rendered) <= maxRunes {
			return rendered
		}
		budgeted = userOnly
	}
	return strings.TrimSpace(fitTurnsHeadTail(budgeted, maxRunes, true))
}

func renderFormattedTurns(turns []Turn) string {
	var b strings.Builder
	for i, t := range turns {
		if i > 0 {
			b.WriteString("\n\n")
		}
		if t.Role == "" {
			b.WriteString(t.Text)
			continue
		}
		b.WriteString(t.Role)
		b.WriteString(": ")
		b.WriteString(t.Text)
	}
	return strings.TrimSpace(b.String())
}

func turnRuneLen(t Turn) int {
	n := utf8.RuneCountInString(t.Text)
	if t.Role != "" {
		n += len(t.Role) + 2 // "<Role>: "
	}
	return n
}

func compactAssistantTurns(turns []Turn, maxAsstRunes int, protectEdges bool) []Turn {
	protected := map[int]bool{}
	if protectEdges {
		var asstIdxs []int
		for i, t := range turns {
			if t.Role == "Assistant" {
				asstIdxs = append(asstIdxs, i)
			}
		}
		if len(asstIdxs) > 0 {
			protected[asstIdxs[0]] = true
		}
		for i := max(0, len(asstIdxs)-2); i < len(asstIdxs); i++ {
			protected[asstIdxs[i]] = true
		}
	}

	out := make([]Turn, len(turns))
	for i, t := range turns {
		if t.Role == "Assistant" && !protected[i] {
			t.Text = compactMiddleText(t.Text, maxAsstRunes)
		}
		out[i] = t
	}
	return out
}

func compactMiddleText(s string, maxRunes int) string {
	rs := []rune(s)
	if len(rs) <= maxRunes {
		return s
	}
	const sep = " ... "
	if maxRunes <= len(sep)+2 {
		return string(rs[:maxRunes])
	}
	keep := (maxRunes - len(sep)) / 2
	return strings.TrimSpace(string(rs[:keep])) + sep + strings.TrimSpace(string(rs[len(rs)-keep:]))
}

func dropMiddleAssistantTurns(turns []Turn) []Turn {
	lastAsst := -1
	for i := range slices.Backward(turns) {
		if turns[i].Role == "Assistant" {
			lastAsst = i
			break
		}
	}
	var out []Turn
	omitted := false
	for i, t := range turns {
		if t.Role == "User" || i == lastAsst {
			if omitted {
				out = append(out, Turn{Text: OmissionMarker})
				omitted = false
			}
			out = append(out, t)
			continue
		}
		omitted = true
	}
	return out
}

func fitTurnsHeadTail(turns []Turn, maxRunes int, preferLastUser bool) string {
	// Drop any synthetic omission markers before choosing a fresh head/tail split.
	actual := make([]Turn, 0, len(turns))
	firstUserIdx := -1
	lastUserIdx := -1
	for _, t := range turns {
		if t.Role == "" {
			continue
		}
		if t.Role == "User" {
			if firstUserIdx < 0 {
				firstUserIdx = len(actual)
			}
			lastUserIdx = len(actual)
		}
		actual = append(actual, t)
	}
	if len(actual) == 0 {
		return ""
	}
	fallbackTurn := actual[0]
	if preferLastUser && lastUserIdx >= 0 {
		fallbackTurn = actual[lastUserIdx]
	} else if firstUserIdx >= 0 {
		fallbackTurn = actual[firstUserIdx]
	}

	markerRunes := utf8.RuneCountInString(OmissionMarker)
	if maxRunes <= markerRunes+16 || len(actual) == 1 {
		return truncateTurnPreservingRole(fallbackTurn, maxRunes)
	}

	budget := maxRunes - markerRunes - 4 // "\n\n" before and after omission marker
	headBudget := budget * 2 / 5
	tailBudget := budget - headBudget

	var head []Turn
	headUsed := 0
	for _, t := range actual {
		cost := turnRuneLen(t)
		sep := 0
		if len(head) > 0 {
			sep = 2
		}
		if headUsed+sep+cost > headBudget {
			break
		}
		head = append(head, t)
		headUsed += sep + cost
	}

	tailMinIdx := len(head)
	// Always keep at least one User turn so an oversized opening user prompt never leaves an assistant-only excerpt.
	hasHeadUser := slices.ContainsFunc(head, func(t Turn) bool { return t.Role == "User" })
	if len(head) == 0 && !preferLastUser && firstUserIdx >= 0 {
		if bodyBudget := headBudget - (len("User: ")); bodyBudget >= 8 {
			head = append(head, Turn{Role: "User", Text: truncateRunes(actual[firstUserIdx].Text, bodyBudget)})
			headUsed = turnRuneLen(head[0])
			tailMinIdx = firstUserIdx + 1
			hasHeadUser = true
		}
	}

	// Give unused head budget to tail so recent turns stay complete.
	tailBudget += headBudget - headUsed
	var tailRev []Turn
	tailUsed := 0
	for i := len(actual) - 1; i >= tailMinIdx; i-- {
		cost := turnRuneLen(actual[i])
		sep := 0
		if len(tailRev) > 0 {
			sep = 2
		}
		if tailUsed+sep+cost > tailBudget {
			break
		}
		tailRev = append(tailRev, actual[i])
		tailUsed += sep + cost
	}
	slices.Reverse(tailRev)

	hasAnyUser := hasHeadUser || slices.ContainsFunc(tailRev, func(t Turn) bool { return t.Role == "User" })
	if !hasAnyUser {
		return truncateTurnPreservingRole(fallbackTurn, maxRunes)
	}

	var assembled []Turn
	assembled = append(assembled, head...)
	if len(head)+len(tailRev) < len(actual) {
		assembled = append(assembled, Turn{Text: OmissionMarker})
	}
	assembled = append(assembled, tailRev...)
	rendered := renderFormattedTurns(assembled)
	if utf8.RuneCountInString(rendered) <= maxRunes {
		return rendered
	}
	return truncateTurnPreservingRole(fallbackTurn, maxRunes)
}

func truncateTurnPreservingRole(t Turn, maxRunes int) string {
	prefix := t.Role + ": "
	prefixRunes := utf8.RuneCountInString(prefix)
	if maxRunes <= prefixRunes {
		return truncateRunes(prefix+t.Text, maxRunes)
	}
	return prefix + truncateRunes(t.Text, maxRunes-prefixRunes)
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
