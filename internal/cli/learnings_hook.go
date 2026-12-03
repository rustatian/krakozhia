package cli

import (
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"flag"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	sessionHookDeadline = 3 * time.Second
	maxLangWalkDepth    = 3
	maxLangWalkEntries  = 1000
)

type sessionHookInput struct {
	HookEventName  string   `json:"hookEventName"`
	Cwd            string   `json:"cwd"`
	WorkspacePaths []string `json:"workspacePaths"`
	SessionID      string   `json:"session_id"`
	TranscriptPath string   `json:"transcript_path"`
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
	visited := 0

	for _, rawRoot := range roots {
		cleanRoot := resolveRealPath(rawRoot)
		if cleanRoot == "" || cleanRoot == "/" || (cleanHome != "" && cleanRoot == cleanHome) {
			continue
		}
		if info, err := os.Stat(cleanRoot); err != nil || !info.IsDir() {
			continue
		}

		_ = filepath.WalkDir(cleanRoot, func(path string, d fs.DirEntry, err error) error {
			if err != nil {
				return nil
			}
			visited++
			if visited > maxLangWalkEntries {
				return filepath.SkipAll
			}
			rel, relErr := filepath.Rel(cleanRoot, path)
			if relErr != nil {
				return nil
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

func runLearningsHook(args []string, stdin io.Reader, stdout io.Writer) error {
	fs := flag.NewFlagSet("learnings hook", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	formatFlag := fs.String("format", "auto", "output format: auto, antigravity, claude, or text")
	dirFlag := fs.String("dir", "", "workspace directory override")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return errors.New("usage: krakozhia learnings hook [--format auto|antigravity|claude|text] [--dir PATH]")
	}

	format := strings.ToLower(strings.TrimSpace(*formatFlag))
	switch format {
	case "auto", "antigravity", "claude", "text":
	default:
		return fmt.Errorf("invalid --format %q (want auto, antigravity, claude, or text)", *formatFlag)
	}

	var in sessionHookInput
	if stdin != nil && (strings.TrimSpace(*dirFlag) == "" || format == "auto") {
		if raw, err := io.ReadAll(io.LimitReader(stdin, 1<<20)); err == nil && len(strings.TrimSpace(string(raw))) > 0 {
			_ = json.Unmarshal(raw, &in)
		}
	}

	if format == "auto" {
		if in.HookEventName != "" || len(in.WorkspacePaths) > 0 {
			format = "antigravity"
		} else {
			format = "claude"
		}
	}

	cfg, err := LoadConfig()
	if err != nil {
		return writeHookEmptyOrError(stdout, format, err)
	}

	homeDir, _ := os.UserHomeDir()
	roots, primaryDir := resolveHookRoots(*dirFlag, &in)
	project := resolveHookProject(primaryDir, in.TranscriptPath, homeDir)
	languages := DetectWorkspaceLanguages(roots, homeDir)

	opts := ListLearningsOptions{
		Status: "active",
		Limit:  100,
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

	client := NewClient(cfg.URL, cfg.Token)
	rows, err := client.ListLearnings(ctx, opts)
	if err != nil {
		return writeHookEmptyOrError(stdout, format, err)
	}

	body := formatSessionLearnings(project, languages, rows)
	return writeHookOutput(stdout, format, body)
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
	if len(roots) == 0 && in.TranscriptPath == "" {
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
	if projectsDir, err := ProjectsDir(); err == nil {
		folder := filepath.Base(filepath.Dir(transcriptPath))
		return chats.ResolveClaudeFolderProject(projectsDir, folder, homeDir)
	}
	return ""
}

func formatSessionLearnings(project string, languages []string, rows []store.Learning) string {
	if len(rows) == 0 {
		return ""
	}
	var langRows, projRows, genRows []store.Learning
	for _, l := range rows {
		switch {
		case len(l.Languages) > 0:
			langRows = append(langRows, l)
		case l.Project != "":
			projRows = append(projRows, l)
		default:
			genRows = append(genRows, l)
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
		for _, l := range items {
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

	writeSection("Language Engineering Learnings", langRows)
	writeSection("Project Learnings", projRows)
	writeSection("General Learnings", genRows)
	return b.String()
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
