// Package note discovers and parses Claude Code Markdown memory notes.
package note

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode/utf8"
)

// Note represents a parsed Markdown memory note on local disk.
type Note struct {
	ID          string
	Project     string
	NoteType    string
	Name        string
	Description string
	Content     string
	ContentHash string
	UpdatedAt   time.Time
}

// ScanResult reports discovered, parsed, and skipped notes from a projects tree scan.
type ScanResult struct {
	Notes         []Note
	DiscoveredIDs map[string]bool
	Warnings      []string
	Incomplete    bool
}

// ScanDir scans <projectsDir>/*/memory/*.md, parses frontmatter, and returns discovered and parsed note state.
func ScanDir(projectsDir string) ScanResult {
	res := ScanResult{
		DiscoveredIDs: map[string]bool{},
	}
	rootInfo, err := os.Stat(projectsDir)
	if err != nil {
		res.Incomplete = true
		res.Warnings = append(res.Warnings, fmt.Sprintf("scan root %q: %v", projectsDir, err))
		return res
	}
	if !rootInfo.IsDir() {
		res.Incomplete = true
		res.Warnings = append(res.Warnings, fmt.Sprintf("scan root %q is not a directory", projectsDir))
		return res
	}

	projEntries, err := os.ReadDir(projectsDir)
	if err != nil {
		res.Incomplete = true
		res.Warnings = append(res.Warnings, fmt.Sprintf("read root %q: %v", projectsDir, err))
		return res
	}

	for _, projEntry := range projEntries {
		slug := projEntry.Name()
		projPath := filepath.Join(projectsDir, slug)
		isDir := projEntry.IsDir()
		if projEntry.Type()&os.ModeSymlink != 0 {
			info, err := os.Stat(projPath)
			if err != nil {
				res.Incomplete = true
				res.Warnings = append(res.Warnings, fmt.Sprintf("stat project dir %q: %v", slug, err))
				continue
			}
			isDir = info.IsDir()
		}
		if !isDir {
			continue
		}

		memDir := filepath.Join(projPath, "memory")
		memEntries, err := os.ReadDir(memDir)
		if err != nil {
			if errors.Is(err, os.ErrNotExist) {
				if linfo, lerr := os.Lstat(memDir); lerr == nil && linfo.Mode()&os.ModeSymlink != 0 {
					res.Incomplete = true
					res.Warnings = append(res.Warnings, fmt.Sprintf("stat memory symlink %q: %v", slug, err))
				}
				continue
			}
			if errors.Is(err, syscall.ENOTDIR) {
				continue
			}
			res.Incomplete = true
			res.Warnings = append(res.Warnings, fmt.Sprintf("read memory dir %q: %v", slug, err))
			continue
		}

		for _, memEntry := range memEntries {
			name := memEntry.Name()
			stem, ok := strings.CutSuffix(name, ".md")
			if !ok || name == "MEMORY.md" {
				continue
			}
			filePath := filepath.Join(memDir, name)
			if memEntry.IsDir() {
				continue
			}
			if memEntry.Type()&os.ModeSymlink != 0 {
				info, err := os.Stat(filePath)
				if err == nil && info.IsDir() {
					continue
				}
			}

			id := slug + "/" + stem
			res.DiscoveredIDs[id] = true

			raw, err := os.ReadFile(filePath)
			if err != nil {
				res.Incomplete = true
				res.Warnings = append(res.Warnings, fmt.Sprintf("%s: read: %v", id, err))
				continue
			}
			if !utf8.Valid(raw) {
				res.Warnings = append(res.Warnings, fmt.Sprintf("%s: invalid utf-8", id))
				continue
			}
			info, err := os.Stat(filePath)
			if err != nil {
				res.Incomplete = true
				res.Warnings = append(res.Warnings, fmt.Sprintf("%s: stat: %v", id, err))
				continue
			}
			content := string(raw)
			fm, ok := parseFrontmatter(content, info.ModTime().UTC())
			if !ok {
				res.Warnings = append(res.Warnings, fmt.Sprintf("%s: missing or invalid frontmatter", id))
				continue
			}
			sum := sha256.Sum256(raw)
			res.Notes = append(res.Notes, Note{
				ID:          id,
				Project:     slug,
				NoteType:    fm.noteType,
				Name:        fm.name,
				Description: fm.desc,
				Content:     content,
				ContentHash: hex.EncodeToString(sum[:]),
				UpdatedAt:   fm.updated,
			})
		}
	}
	slices.SortFunc(res.Notes, func(a, b Note) int {
		return strings.Compare(a.ID, b.ID)
	})
	return res
}

// LocalPath returns the workstation file path for a note ID, or "" if the ID is unsafe.
func LocalPath(projectsDir, project, noteID string) string {
	if projectsDir == "" {
		return ""
	}
	slug, stem, ok := strings.Cut(noteID, "/")
	if !ok {
		if !isSafeSegment(project) {
			return ""
		}
		slug = project
		stem = noteID
	}
	if !isSafeSegment(slug) || !isSafeSegment(stem) {
		return ""
	}
	return filepath.Join(projectsDir, slug, "memory", stem+".md")
}

func isSafeSegment(s string) bool {
	if s == "" || s == "." || s == ".." {
		return false
	}
	return !strings.ContainsAny(s, "/\\")
}

type frontmatter struct {
	name     string
	desc     string
	noteType string
	updated  time.Time
}

func parseFrontmatter(content string, fallbackTime time.Time) (frontmatter, bool) {
	var (
		fm          frontmatter
		modifiedRaw string
		inMetadata  bool
		sawOpen     bool
		sawClose    bool
	)
	for raw := range strings.SplitSeq(content, "\n") {
		rawLine := strings.TrimRight(raw, "\r")
		trimmed := strings.TrimSpace(rawLine)
		if !sawOpen {
			if trimmed != "---" {
				return frontmatter{}, false
			}
			sawOpen = true
			continue
		}
		if trimmed == "---" {
			sawClose = true
			break
		}
		if trimmed == "" {
			continue
		}
		indented := strings.HasPrefix(rawLine, " ") || strings.HasPrefix(rawLine, "\t")
		if !indented {
			inMetadata = false
			if trimmed == "metadata:" {
				inMetadata = true
				continue
			}
		} else if !inMetadata {
			continue
		}

		k, v, hasColon := strings.Cut(trimmed, ":")
		if !hasColon {
			continue
		}
		key := strings.TrimSpace(k)
		val := unquoteYAML(strings.TrimSpace(v))
		switch key {
		case "name":
			if !indented {
				fm.name = val
			}
		case "description":
			if !indented {
				fm.desc = val
			}
		case "type":
			fm.noteType = val
		case "modified":
			modifiedRaw = val
		}
	}

	if !sawClose || fm.name == "" || !slices.Contains([]string{"user", "feedback", "project", "reference"}, fm.noteType) {
		return frontmatter{}, false
	}
	fm.updated = parseTimestamp(modifiedRaw, fallbackTime)
	return fm, true
}

func unquoteYAML(v string) string {
	if len(v) >= 2 && v[0] == '"' && v[len(v)-1] == '"' {
		if u, err := strconv.Unquote(v); err == nil {
			return u
		}
		return v[1 : len(v)-1]
	}
	if len(v) >= 2 && v[0] == '\'' && v[len(v)-1] == '\'' {
		return strings.ReplaceAll(v[1:len(v)-1], "''", "'")
	}
	return v
}

func parseTimestamp(raw string, fallback time.Time) time.Time {
	if raw == "" {
		return fallback
	}
	for _, layout := range []string{time.RFC3339Nano, time.RFC3339, time.DateOnly} {
		if t, err := time.Parse(layout, raw); err == nil {
			return t.UTC()
		}
	}
	return fallback
}
