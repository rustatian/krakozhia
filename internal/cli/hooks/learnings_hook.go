package hooks

import (
	"bufio"
	"bytes"
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/hex"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	sessionHookDeadline         = 3 * time.Second
	sessionHookLearningsLimit   = 500
	sessionHookResourcesLimit   = 30
	maxSessionHookAlwaysOnBytes = 32 << 10
	maxLangWalkDepth            = 3
	maxLangWalkEntries          = 1000
	learningsCacheSubdir        = "learnings-cache"
	compactionCursorSubdir      = "compaction-cursors"
	learningsInjectMarker       = "Active krakozhia learnings loaded"
	trackChatsEnvVar            = "KRAKOZHIA_TRACK_CHATS"
)

type sessionHookInput struct {
	HookEventName      string   `json:"hookEventName"`
	ConversationID     string   `json:"conversationId"`
	RootConversationID string   `json:"rootConversationId"`
	Cwd                string   `json:"cwd"`
	WorkspacePaths     []string `json:"workspacePaths"`
	SessionID          string   `json:"session_id"`
	TranscriptPath     string   `json:"transcript_path"`
	AgyTranscriptPath  string   `json:"transcriptPath"`
}

func (in *sessionHookInput) transcriptPath() string {
	return cmp.Or(strings.TrimSpace(in.AgyTranscriptPath), strings.TrimSpace(in.TranscriptPath))
}

func (in *sessionHookInput) conversationKey() string {
	return cmp.Or(strings.TrimSpace(in.ConversationID), strings.TrimSpace(in.SessionID), in.transcriptPath())
}

type compactionCursor struct {
	Offset int64 `json:"offset"`
}

type agyStepProbe struct {
	Type    string `json:"type"`
	Content string `json:"content"`
}

type antigravityHookOutput struct {
	InjectSteps []antigravityInjectStep `json:"injectSteps,omitempty"`
}

type antigravityInjectStep struct {
	SystemMessage *antigravitySystemMessage `json:"systemMessage,omitempty"`
}

type antigravitySystemMessage struct {
	SystemMessage string `json:"systemMessage"`
}

var skipLangDirs = map[string]struct{}{
	"node_modules": {},
	"vendor":       {},
	"target":       {},
	"third-party":  {},
	"third_party":  {},
	"dist":         {},
	"build":        {},
	"out":          {},
	"venv":         {},
	"__pycache__":  {},
	"pods":         {},
	"deriveddata":  {},
}

var manifestLanguages = map[string]string{
	"go.mod":           "go",
	"go.work":          "go",
	"cargo.toml":       "rust",
	"composer.json":    "php",
	"package.swift":    "swift",
	"tsconfig.json":    "typescript",
	"pyproject.toml":   "python",
	"requirements.txt": "python",
	"dockerfile":       "docker",
	"gemfile":          "ruby",
	"makefile":         "shell",
	"gnumakefile":      "shell",
	"cmakelists.txt":   "c",
}

var extLanguages = map[string]string{
	".go":         "go",
	".rs":         "rust",
	".php":        "php",
	".c":          "c",
	".h":          "c",
	".cpp":        "cpp",
	".cc":         "cpp",
	".cxx":        "cpp",
	".hpp":        "cpp",
	".hh":         "cpp",
	".swift":      "swift",
	".ts":         "typescript",
	".tsx":        "typescript",
	".mts":        "typescript",
	".cts":        "typescript",
	".js":         "javascript",
	".jsx":        "javascript",
	".mjs":        "javascript",
	".cjs":        "javascript",
	".py":         "python",
	".tf":         "terraform",
	".tfvars":     "terraform",
	".sql":        "sql",
	".sh":         "shell",
	".bash":       "shell",
	".zsh":        "shell",
	".fish":       "shell",
	".dockerfile": "docker",
	".rb":         "ruby",
	".kt":         "kotlin",
	".kts":        "kotlin",
	".java":       "java",
	".cs":         "csharp",
	".zig":        "zig",
}

// DetectWorkspaceLanguages scans roots up to maxLangWalkDepth and returns sorted canonical languages found.
// It skips homeDir itself, "/", hidden directories, and common build/vendor directories.
func DetectWorkspaceLanguages(roots []string, homeDir string) []string {
	cleanHome := resolveRealPath(homeDir)
	seen := make(map[string]struct{})

	for _, rawRoot := range roots {
		visited := 0
		cleanRoot := resolveRealPath(rawRoot)
		if cleanRoot == "" || cleanRoot == "/" || (cleanHome != "" && cleanRoot == cleanHome) {
			continue
		}
		if info, err := os.Stat(cleanRoot); err != nil || !info.IsDir() {
			continue
		}

		_ = filepath.WalkDir(cleanRoot, func(path string, d fs.DirEntry, err error) error {
			if err != nil {
				return nil //nolint:nilerr // skip unreadable paths during best-effort language detection.
			}
			visited++
			if visited > maxLangWalkEntries {
				return filepath.SkipAll
			}
			rel, relErr := filepath.Rel(cleanRoot, path)
			if relErr != nil {
				return nil //nolint:nilerr // skip entries whose relative path cannot be computed.
			}
			if rel == "." {
				return nil
			}

			lowerName := strings.ToLower(d.Name())
			if d.IsDir() {
				if strings.HasSuffix(lowerName, ".xcodeproj") || strings.HasSuffix(lowerName, ".xcworkspace") {
					seen["swift"] = struct{}{}
					return filepath.SkipDir
				}
				if strings.HasPrefix(lowerName, ".") {
					return filepath.SkipDir
				}
				if _, skip := skipLangDirs[lowerName]; skip {
					return filepath.SkipDir
				}
				dirDepth := strings.Count(rel, string(os.PathSeparator)) + 1
				if dirDepth > maxLangWalkDepth {
					return filepath.SkipDir
				}
				return nil
			}

			if lang, ok := manifestLanguages[lowerName]; ok {
				seen[lang] = struct{}{}
				return nil
			}
			if strings.HasPrefix(lowerName, "dockerfile.") {
				seen["docker"] = struct{}{}
				return nil
			}
			if strings.HasSuffix(lowerName, ".min.js") || strings.HasSuffix(lowerName, ".min.mjs") {
				return nil
			}
			if lang, ok := extLanguages[filepath.Ext(lowerName)]; ok {
				seen[lang] = struct{}{}
			}
			return nil
		})
	}

	if len(seen) == 0 {
		return []string{}
	}
	return slices.Sorted(maps.Keys(seen))
}

func resolveRealPath(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return ""
	}
	clean := filepath.Clean(trimmed)
	if resolved, err := filepath.EvalSymlinks(clean); err == nil && resolved != "" {
		return filepath.Clean(resolved)
	}
	return clean
}

// NewLearningsHookCmd builds the "learnings hook" CLI subcommand.
func NewLearningsHookCmd(env *clibase.Env) *cobra.Command {
	var (
		formatFlag string
		dirFlag    string
	)
	cmd := &cobra.Command{
		Use:   "hook",
		Short: "Inject active learnings and curated resources for agent session hooks",
		Long: `Emit active learnings and curated reading resources scoped to the current workspace project and detected programming languages.
Designed for SessionStart and PreInvocation hooks in Antigravity and Claude Code.
Reads optional hook event JSON from stdin when piped. Falls back to the local cache under KRAKOZHIA_STATE_DIR when the server is unreachable (except in text format).
When KRAKOZHIA_TRACK_CHATS is set, appends active chat or session IDs to that file.`,
		Example: `  krakozhia learnings hook --format antigravity
  krakozhia learnings hook --format claude
  krakozhia learnings hook --format text --dir /path/to/repo`,
		Args: clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			return runLearningsHook(formatFlag, dirFlag, env.Stdin, env.Stdout, env.Stderr)
		},
	}
	cmd.Flags().StringVar(&formatFlag, "format", "auto", "Output format: auto, antigravity, claude, or text")
	cmd.Flags().StringVar(&dirFlag, "dir", "", "Workspace directory override (defaults to hook stdin paths or current working directory)")
	return cmd
}

func runLearningsHook(formatFlag, dirFlag string, stdin io.Reader, stdout, stderr io.Writer) error {
	format := strings.ToLower(strings.TrimSpace(formatFlag))
	switch format {
	case "auto", "antigravity", "claude", "text":
	default:
		return fmt.Errorf("invalid --format %q (want auto, antigravity, claude, or text)", formatFlag)
	}

	var in sessionHookInput
	if shouldReadHookStdin(stdin) {
		if raw, err := io.ReadAll(io.LimitReader(stdin, 1<<20)); err == nil && strings.TrimSpace(string(raw)) != "" {
			_ = json.Unmarshal(raw, &in)
		}
	}
	recordTrackedChat(&in)

	if format == "auto" {
		if in.HookEventName != "" || len(in.WorkspacePaths) > 0 {
			format = "antigravity"
		} else {
			format = "claude"
		}
	}

	stateDir, stateErr := clibase.StateDir()
	eventName := strings.TrimSpace(in.HookEventName)
	if strings.EqualFold(eventName, "PreInvocation") {
		if stateErr != nil {
			return writeHookOutput(stdout, format, "")
		}
		needInject, nextOffset, err := checkCompactionNeeded(stateDir, &in)
		if err != nil {
			return writeHookOutput(stdout, format, "")
		}
		if !needInject {
			if nextOffset >= 0 {
				saveCompactionCursor(stateDir, in.conversationKey(), nextOffset)
			}
			return writeHookOutput(stdout, format, "")
		}
		// Advance cursor even if injection fails offline so subsequent turns do not re-trigger timeout waits.
		defer saveCompactionCursor(stateDir, in.conversationKey(), nextOffset)
	} else if stateErr == nil && strings.EqualFold(eventName, "SessionStart") {
		clibase.PruneOldSessions(filepath.Join(stateDir, compactionCursorSubdir), clibase.SessionRetention)
	}

	cfg, err := clibase.LoadConfig()
	if err != nil {
		return writeHookEmptyOrError(stdout, format, err)
	}

	homeDir, _ := os.UserHomeDir()
	roots, primaryDir := resolveHookRoots(dirFlag, &in)
	project := resolveHookProject(primaryDir, in.TranscriptPath, homeDir)
	languages := DetectWorkspaceLanguages(roots, homeDir)

	opts := apiclient.ListLearningsOptions{
		Status: "active",
		Limit:  sessionHookLearningsLimit,
	}
	if project != "" && !strings.EqualFold(project, "general") && !strings.EqualFold(project, "home") {
		opts.Project = project
		opts.IncludeGeneral = true
	} else {
		opts.Project = "general"
	}
	if len(languages) > 0 {
		opts.Languages = strings.Join(languages, ",")
		opts.IncludeAgnostic = true
	} else {
		opts.Languages = "none"
	}

	ctx, cancel := context.WithTimeout(context.Background(), sessionHookDeadline)
	defer cancel()

	resOpts := apiclient.ListResourcesOptions{
		Project:         opts.Project,
		IncludeGeneral:  opts.IncludeGeneral,
		Languages:       opts.Languages,
		IncludeAgnostic: opts.IncludeAgnostic,
		Limit:           sessionHookResourcesLimit,
	}

	client, err := clibase.NewClient(cfg)
	if err != nil {
		return writeHookEmptyOrError(stdout, format, err)
	}
	defer func() { _ = client.Close() }()
	var (
		rows      []store.Learning
		resources []store.Resource
		wg        sync.WaitGroup
	)
	wg.Go(func() {
		rows, err = client.ListLearnings(ctx, opts)
	})
	wg.Go(func() {
		// Curated resource injection is best-effort so older servers without ListResources still serve learnings.
		if resRows, resErr := client.ListResources(ctx, &resOpts); resErr == nil {
			resources = resRows
		}
	})
	wg.Wait()
	if err != nil {
		if format == "text" {
			return err
		}
		if stateErr == nil {
			if cached := loadCachedLearnings(stateDir, project, languages); cached != "" {
				warnAlwaysOnBudget(stderr, cached)
				return writeHookOutput(stdout, format, cached)
			}
		}
		return writeHookOutput(stdout, format, "")
	}

	body := formatSessionLearnings(project, languages, rows, resources)
	if stateErr == nil {
		saveCachedLearnings(stateDir, project, languages, body)
	}
	warnAlwaysOnBudget(stderr, body)
	return writeHookOutput(stdout, format, body)
}

func shouldReadHookStdin(stdin io.Reader) bool {
	if stdin == nil {
		return false
	}
	if f, ok := stdin.(*os.File); ok {
		if info, err := f.Stat(); err == nil && info.Mode()&os.ModeCharDevice != 0 {
			return false
		}
	}
	return true
}

func resolveHookRoots(dirFlag string, in *sessionHookInput) ([]string, string) {
	if d := strings.TrimSpace(dirFlag); d != "" {
		return []string{d}, d
	}
	seen := make(map[string]struct{})
	var roots []string
	add := func(p string) {
		trimmed := strings.TrimSpace(p)
		if trimmed == "" {
			return
		}
		clean := filepath.Clean(trimmed)
		if _, ok := seen[clean]; ok {
			return
		}
		seen[clean] = struct{}{}
		roots = append(roots, clean)
	}
	add(in.Cwd)
	for _, p := range in.WorkspacePaths {
		add(p)
	}
	if len(roots) == 0 && in.TranscriptPath != "" {
		add(chats.FirstClaudeCwd(in.TranscriptPath))
	}
	if len(roots) == 0 && in.transcriptPath() == "" {
		if cwd, err := os.Getwd(); err == nil && cwd != "" {
			add(cwd)
		}
	}
	primary := ""
	if len(roots) > 0 {
		primary = roots[0]
	}
	return roots, primary
}

func resolveHookProject(primaryDir, transcriptPath, homeDir string) string {
	if primaryDir != "" {
		return chats.ResolveProject(primaryDir, homeDir)
	}
	if transcriptPath == "" {
		return ""
	}
	if cwd := chats.FirstClaudeCwd(transcriptPath); cwd != "" {
		return chats.ResolveProject(cwd, homeDir)
	}
	if projectsDir, err := clibase.ProjectsDir(); err == nil {
		folder := filepath.Base(filepath.Dir(transcriptPath))
		return chats.ResolveClaudeFolderProject(projectsDir, folder, homeDir)
	}
	return ""
}

func formatSessionLearnings(project string, languages []string, rows []store.Learning, resources []store.Resource) string {
	if len(rows) == 0 && len(resources) == 0 {
		return ""
	}
	var langRows, projRows, genRows []store.Learning
	for i := range rows {
		l := &rows[i]
		switch {
		case len(l.Languages) > 0:
			langRows = append(langRows, *l)
		case l.Project != "":
			projRows = append(projRows, *l)
		default:
			genRows = append(genRows, *l)
		}
	}

	scopeLabel := cmp.Or(project, "general")
	var b strings.Builder
	if len(languages) > 0 {
		fmt.Fprintf(&b, "Active krakozhia learnings loaded for project `%s` (languages: `%s`). Do not call `get_learnings` again unless you switch project or work in another language.\n",
			scopeLabel, strings.Join(languages, ", "))
	} else {
		fmt.Fprintf(&b, "Active krakozhia learnings loaded for project `%s`. Do not call `get_learnings` again unless you switch project or work in a programming language not yet loaded.\n",
			scopeLabel)
	}

	writeSection := func(heading string, items []store.Learning) {
		if len(items) == 0 {
			return
		}
		fmt.Fprintf(&b, "\n### %s\n", heading)
		for i := range items {
			l := &items[i]
			meta := l.Category
			if len(l.Languages) > 0 {
				meta += ", langs=" + strings.Join(l.Languages, ",")
			}
			if l.Project != "" && len(l.Languages) > 0 {
				meta += ", project=" + l.Project
			}
			fmt.Fprintf(&b, "- [%s] `%s`: %s - %s\n", meta, l.ID, strings.TrimSpace(l.Title), strings.TrimSpace(l.Content))
		}
	}

	sortByID := func(items []store.Learning) {
		slices.SortFunc(items, func(a, b store.Learning) int {
			return strings.Compare(a.ID, b.ID)
		})
	}
	sortByID(langRows)
	sortByID(projRows)
	sortByID(genRows)

	sortedResources := slices.Clone(resources)
	slices.SortFunc(sortedResources, func(a, b store.Resource) int {
		return strings.Compare(a.ID, b.ID)
	})

	writeSection("Language Engineering Learnings", langRows)
	writeSection("Project Learnings", projRows)
	writeSection("General Learnings", genRows)
	writeSessionResources(&b, sortedResources)
	return b.String()
}

func writeSessionResources(b *strings.Builder, resources []store.Resource) {
	if len(resources) == 0 {
		return
	}
	b.WriteString("\n### Curated Reading Resources\n")
	b.WriteString("Open and read a resource when working on its topic (or call `get_resources` / `search_knowledge` with `kind=\"resource\"` for full notes):\n")
	for i := range resources {
		r := &resources[i]
		var meta []string
		if len(r.Languages) > 0 {
			meta = append(meta, "langs="+strings.Join(r.Languages, ","))
		}
		if len(r.Topics) > 0 {
			meta = append(meta, "topics="+strings.Join(r.Topics, ","))
		}
		if r.Project != "" {
			meta = append(meta, "project="+r.Project)
		}
		if len(meta) == 0 {
			meta = append(meta, "general")
		}
		fmt.Fprintf(b, "- [%s] `%s`: %s (%s) - %s\n",
			strings.Join(meta, "; "), r.ID, strings.TrimSpace(r.Title), strings.TrimSpace(r.URL), strings.TrimSpace(r.WhenToRead))
	}
}

func warnAlwaysOnBudget(stderr io.Writer, body string) {
	if stderr == nil || len(body) <= maxSessionHookAlwaysOnBytes {
		return
	}
	_, _ = fmt.Fprintf(stderr, "krakozhia warning: session learnings payload is %d bytes (exceeds %d-byte always-on budget)\n",
		len(body), maxSessionHookAlwaysOnBytes)
}

func writeHookEmptyOrError(stdout io.Writer, format string, err error) error {
	if format == "text" {
		return err
	}
	return writeHookOutput(stdout, format, "")
}

func writeHookOutput(stdout io.Writer, format, body string) error {
	if format != "antigravity" {
		if body == "" {
			return nil
		}
		_, err := io.WriteString(stdout, body)
		return err
	}

	var out antigravityHookOutput
	if body != "" {
		out.InjectSteps = []antigravityInjectStep{
			{SystemMessage: &antigravitySystemMessage{SystemMessage: body}},
		}
	}
	raw, err := json.Marshal(out)
	if err != nil {
		return err
	}
	_, err = fmt.Fprintf(stdout, "%s\n", raw)
	return err
}

func shortHash(raw string) string {
	sum := sha256.Sum256([]byte(raw))
	return hex.EncodeToString(sum[:16])
}

func learningsCachePath(stateDir, project string, languages []string) string {
	key := project + "\x00" + strings.Join(languages, ",")
	return filepath.Join(stateDir, learningsCacheSubdir, shortHash(key)+".txt")
}

func loadCachedLearnings(stateDir, project string, languages []string) string {
	raw, err := os.ReadFile(learningsCachePath(stateDir, project, languages))
	if err != nil {
		return ""
	}
	return string(raw)
}

func saveCachedLearnings(stateDir, project string, languages []string, body string) {
	path := learningsCachePath(stateDir, project, languages)
	if body == "" {
		_ = os.Remove(path)
		return
	}
	_ = writeStateFileAtomic(path, []byte(body), 0o600)
}

func compactionCursorPath(stateDir, convKey string) string {
	return filepath.Join(stateDir, compactionCursorSubdir, shortHash(convKey)+".json")
}

func loadCompactionCursor(stateDir, convKey string) compactionCursor {
	if convKey == "" {
		return compactionCursor{}
	}
	raw, err := os.ReadFile(compactionCursorPath(stateDir, convKey))
	if err != nil {
		return compactionCursor{}
	}
	var c compactionCursor
	if err := json.Unmarshal(raw, &c); err != nil || c.Offset < 0 {
		return compactionCursor{}
	}
	return c
}

func saveCompactionCursor(stateDir, convKey string, offset int64) {
	if convKey == "" || offset < 0 {
		return
	}
	raw, err := json.Marshal(compactionCursor{Offset: offset})
	if err != nil {
		return
	}
	_ = writeStateFileAtomic(compactionCursorPath(stateDir, convKey), raw, 0o600)
}

// checkCompactionNeeded scans newly appended complete lines of transcriptPath since the saved cursor.
// It returns needInject=true when a CHECKPOINT step appears without a later learnings SYSTEM_MESSAGE.
// nextOffset is the byte offset after the last complete newline-terminated line, or -1 if unchanged.
func checkCompactionNeeded(stateDir string, in *sessionHookInput) (bool, int64, error) {
	tPath := in.transcriptPath()
	if tPath == "" {
		return false, -1, nil
	}
	f, err := os.Open(tPath)
	if err != nil {
		return false, -1, err
	}
	defer func() { _ = f.Close() }()

	info, err := f.Stat()
	if err != nil {
		return false, -1, err
	}
	size := info.Size()
	if size == 0 {
		return false, -1, nil
	}

	cursor := loadCompactionCursor(stateDir, in.conversationKey())
	startOffset := cursor.Offset
	if size < startOffset {
		startOffset = 0
	}
	if size == startOffset {
		return false, -1, nil
	}
	if startOffset > 0 {
		if _, err := f.Seek(startOffset, io.SeekStart); err != nil {
			return false, -1, err
		}
	}

	r := bufio.NewReaderSize(f, 64*1024)
	nextOffset := startOffset
	needInject := false
	for {
		line, readErr := r.ReadBytes('\n')
		if len(line) > 0 {
			if !bytes.HasSuffix(line, []byte{'\n'}) {
				break
			}
			nextOffset += int64(len(line))
			if bytes.Contains(line, []byte("CHECKPOINT")) || bytes.Contains(line, []byte(learningsInjectMarker)) {
				var probe agyStepProbe
				if json.Unmarshal(line, &probe) == nil {
					switch {
					case probe.Type == "CHECKPOINT":
						needInject = true
					case probe.Type == "SYSTEM_MESSAGE" && strings.Contains(probe.Content, learningsInjectMarker):
						needInject = false
					}
				}
			}
		}
		if errors.Is(readErr, io.EOF) {
			break
		}
		if readErr != nil {
			return false, -1, readErr
		}
	}
	if nextOffset == cursor.Offset {
		return false, -1, nil
	}
	return needInject, nextOffset, nil
}

func writeStateFileAtomic(path string, data []byte, perm os.FileMode) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return err
	}
	return safefs.WriteFileAtomic(path, data, perm)
}

func recordTrackedChat(in *sessionHookInput) {
	trackPath := strings.TrimSpace(os.Getenv(trackChatsEnvVar))
	if trackPath == "" || in == nil {
		return
	}
	chatID := cmp.Or(strings.TrimSpace(in.RootConversationID), strings.TrimSpace(in.ConversationID), strings.TrimSpace(in.SessionID))
	if chatID == "" {
		return
	}
	f, err := os.OpenFile(trackPath, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o600) //nolint:gosec // trackPath is an operator-configured file path from KRAKOZHIA_TRACK_CHATS.
	if err != nil {
		return
	}
	defer func() { _ = f.Close() }()
	_, _ = f.WriteString(chatID + "\n")
}
