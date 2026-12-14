package store

import (
	"bytes"
	"path"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"
)

const (
	// MaxReviewFileBytes caps stored before/after snapshot file contents per file.
	MaxReviewFileBytes = 256 << 10
	maxSnippetLines    = 30
	maxSnippetBytes    = 4096
)

var reviewLockfiles = map[string]struct{}{
	"Cargo.lock":        {},
	"go.sum":            {},
	"package-lock.json": {},
	"pnpm-lock.yaml":    {},
	"yarn.lock":         {},
	"bun.lock":          {},
	"bun.lockb":         {},
	"composer.lock":     {},
	"poetry.lock":       {},
	"uv.lock":           {},
	"Package.resolved":  {},
}

// IsReviewLockfile reports whether repoPath is a generated dependency lockfile omitted from diffs.
func IsReviewLockfile(repoPath string) bool {
	_, ok := reviewLockfiles[path.Base(repoPath)]
	return ok
}

// IsBinaryReviewData reports whether data contains NUL bytes or invalid UTF-8.
func IsBinaryReviewData(data []byte) bool {
	if len(data) == 0 {
		return false
	}
	return bytes.IndexByte(data, 0) >= 0 || !utf8.Valid(data)
}

// InferReviewLanguage returns the syntax highlight language ID inferred from repoPath.
func InferReviewLanguage(repoPath string) string {
	base := strings.ToLower(path.Base(repoPath))
	if base == "dockerfile" || strings.HasPrefix(base, "dockerfile.") {
		return "docker"
	}
	switch strings.ToLower(path.Ext(base)) {
	case ".go":
		return "go"
	case ".rs":
		return "rust"
	case ".c", ".h":
		return "c"
	case ".cc", ".cpp", ".cxx", ".hpp":
		return "cpp"
	case ".php":
		return "php"
	case ".ts", ".tsx":
		return "typescript"
	case ".js", ".jsx", ".mjs", ".cjs":
		return "javascript"
	case ".sql":
		return "sql"
	case ".yaml", ".yml":
		return "yaml"
	case ".json":
		return "json"
	case ".md":
		return "markdown"
	case ".sh", ".bash", ".zsh", ".fish":
		return "shell"
	case ".toml":
		return "toml"
	case ".html", ".htm":
		return "html"
	case ".css":
		return "css"
	case ".swift":
		return "swift"
	case ".py":
		return "python"
	default:
		return ""
	}
}

// NormalizeRepoFullName validates and cleans an "owner/repo" slug. Returns "" when invalid.
func NormalizeRepoFullName(raw string) string {
	clean := strings.TrimSpace(raw)
	clean = strings.TrimSuffix(clean, ".git")
	owner, repo, ok := strings.Cut(clean, "/")
	if !ok || !isSafeRepoSegment(owner) || !isSafeRepoSegment(repo) {
		return ""
	}
	return owner + "/" + repo
}

func isSafeRepoSegment(seg string) bool {
	if seg == "" || seg == "." || seg == ".." {
		return false
	}
	for i := range len(seg) {
		ch := seg[i]
		if (ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') || (ch >= '0' && ch <= '9') ||
			ch == '-' || ch == '_' || ch == '.' {
			continue
		}
		return false
	}
	return true
}

// DiffHunk represents one contiguous changed range inside a unified diff hunk.
type DiffHunk struct {
	File      string `json:"file"`
	Side      string `json:"side"`
	OldStart  int    `json:"old_start"`
	OldLines  int    `json:"old_lines"`
	NewStart  int    `json:"new_start"`
	NewLines  int    `json:"new_lines"`
	StartLine int    `json:"start_line"`
	EndLine   int    `json:"end_line"`
}

// ReviewCoverage summarizes how many diff hunks are explained by WHY notes.
type ReviewCoverage struct {
	TotalHunks   int        `json:"total_hunks"`
	CoveredHunks int        `json:"covered_hunks"`
	Uncovered    []DiffHunk `json:"uncovered"`
}

// CountLines returns the number of lines in text, ignoring one trailing newline.
func CountLines(text string) int {
	return len(splitLines(text))
}

// ExtractLineSnippet returns the 1-based inclusive line range from text, bounded in lines and bytes.
func ExtractLineSnippet(text string, startLine, endLine int) string {
	lines := splitLines(text)
	if len(lines) == 0 || startLine < 1 || endLine < startLine || startLine > len(lines) {
		return ""
	}
	end := min(endLine, len(lines))
	if end-startLine+1 > maxSnippetLines {
		end = startLine + maxSnippetLines - 1
	}
	snippet := strings.Join(lines[startLine-1:end], "\n")
	return truncateUTF8Bytes(snippet, maxSnippetBytes)
}

func splitLines(text string) []string {
	if text == "" {
		return nil
	}
	return strings.Split(strings.TrimSuffix(text, "\n"), "\n")
}

func truncateUTF8Bytes(s string, maxBytes int) string {
	if maxBytes <= 0 || len(s) <= maxBytes {
		return s
	}
	cut := 0
	for i := range s {
		if i > maxBytes {
			break
		}
		cut = i
	}
	return s[:cut]
}

// ParseUnifiedDiffHunks extracts changed line spans from unifiedDiff for filePath.
// Added or modified hunks anchor on the "after" side; pure-deletion hunks anchor on "before".
func ParseUnifiedDiffHunks(filePath, unifiedDiff string) []DiffHunk {
	if strings.TrimSpace(unifiedDiff) == "" {
		return []DiffHunk{}
	}

	hunks := []DiffHunk{}
	lines := splitLines(strings.ReplaceAll(unifiedDiff, "\r\n", "\n"))
	i := 0
	for i < len(lines) {
		oldStart, oldLines, newStart, newLines, ok := parseHunkHeader(lines[i])
		if !ok {
			i++
			continue
		}
		i++

		oldLine, newLine := oldStart, newStart
		oldRem, newRem := oldLines, newLines
		firstAdded, lastAdded := 0, 0
		firstDeleted, lastDeleted := 0, 0

		for i < len(lines) && (oldRem > 0 || newRem > 0) {
			line := lines[i]
			if _, _, _, _, nextHeader := parseHunkHeader(line); nextHeader {
				break
			}
			switch {
			case strings.HasPrefix(line, "+"):
				if firstAdded == 0 {
					firstAdded = newLine
				}
				lastAdded = newLine
				newLine++
				newRem--
			case strings.HasPrefix(line, "-"):
				if firstDeleted == 0 {
					firstDeleted = oldLine
				}
				lastDeleted = oldLine
				oldLine++
				oldRem--
			case strings.HasPrefix(line, `\`):
				// Ignore "\ No newline at end of file" markers; they do not consume hunk counts.
			case strings.HasPrefix(line, " "), line == "":
				oldLine++
				newLine++
				oldRem--
				newRem--
			default:
				oldRem = 0
				newRem = 0
				continue
			}
			i++
		}

		// Consume a trailing no-newline marker after counts hit zero.
		if i < len(lines) && strings.HasPrefix(lines[i], `\`) {
			i++
		}

		switch {
		case firstAdded > 0:
			hunks = append(hunks, DiffHunk{
				File:      filePath,
				Side:      SideAfter,
				OldStart:  oldStart,
				OldLines:  oldLines,
				NewStart:  newStart,
				NewLines:  newLines,
				StartLine: firstAdded,
				EndLine:   lastAdded,
			})
		case firstDeleted > 0:
			hunks = append(hunks, DiffHunk{
				File:      filePath,
				Side:      SideBefore,
				OldStart:  oldStart,
				OldLines:  oldLines,
				NewStart:  newStart,
				NewLines:  newLines,
				StartLine: firstDeleted,
				EndLine:   lastDeleted,
			})
		}
	}
	return hunks
}

func parseHunkHeader(line string) (oldStart, oldLines, newStart, newLines int, ok bool) {
	rest, found := strings.CutPrefix(line, "@@ -")
	if !found {
		return 0, 0, 0, 0, false
	}
	ranges, _, found := strings.Cut(rest, " @@")
	if !found {
		return 0, 0, 0, 0, false
	}
	oldPart, newPart, found := strings.Cut(ranges, " ")
	if !found {
		return 0, 0, 0, 0, false
	}
	newPart, found = strings.CutPrefix(newPart, "+")
	if !found {
		return 0, 0, 0, 0, false
	}
	oldStart, oldLines, ok = parseHunkRange(oldPart)
	if !ok {
		return 0, 0, 0, 0, false
	}
	newStart, newLines, ok = parseHunkRange(newPart)
	if !ok {
		return 0, 0, 0, 0, false
	}
	return oldStart, oldLines, newStart, newLines, true
}

func parseHunkRange(part string) (start, count int, ok bool) {
	if rawStart, rawCount, hasComma := strings.Cut(part, ","); hasComma {
		s, err := strconv.Atoi(rawStart)
		if err != nil || s < 0 {
			return 0, 0, false
		}
		c, err := strconv.Atoi(rawCount)
		if err != nil || c < 0 {
			return 0, 0, false
		}
		return s, c, true
	}
	s, err := strconv.Atoi(part)
	if err != nil || s < 0 {
		return 0, 0, false
	}
	return s, 1, true
}

// ComputeReviewCoverage reports how many non-omitted diff hunks overlap at least one WHY note.
func ComputeReviewCoverage(files []ReviewFile, notes []ReviewWhyNote) ReviewCoverage {
	uncovered := []DiffHunk{}
	total := 0
	covered := 0

	for i := range files {
		f := &files[i]
		if f.ChangeType == FileChangeContext || f.OmittedReason != "" {
			continue
		}
		hunks := ParseUnifiedDiffHunks(f.Path, f.UnifiedDiff)
		for _, h := range hunks {
			total++
			if hunkCoveredByNotes(&h, notes) {
				covered++
				continue
			}
			uncovered = append(uncovered, h)
		}
	}

	return ReviewCoverage{
		TotalHunks:   total,
		CoveredHunks: covered,
		Uncovered:    uncovered,
	}
}

func hunkCoveredByNotes(h *DiffHunk, notes []ReviewWhyNote) bool {
	return slices.ContainsFunc(notes, func(n ReviewWhyNote) bool {
		if n.FilePath != h.File {
			return false
		}
		if n.Side == SideFile {
			return true
		}
		return n.Side == h.Side && n.StartLine <= h.EndLine && n.EndLine >= h.StartLine
	})
}
