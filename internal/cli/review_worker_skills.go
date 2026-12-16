package cli

import (
	"cmp"
	"context"
	"fmt"
	"io"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"

	"github.com/rustatian/krakozhia/skills"
)

const (
	maxSkillFrontmatterBytes = 4 << 10
	maxSkillDescriptionChars = 240
)

type hostSkillRoot struct {
	Dir            string
	FromUserAgents bool
}

type hostSkillEntry struct {
	Name           string
	Description    string
	SkillFile      string
	SkillDir       string
	DirName        string
	FromUserAgents bool
}

func defaultHostSkillRoots(extraDirs []string) []hostSkillRoot {
	roots := make([]hostSkillRoot, 0, len(extraDirs)+3)
	for _, raw := range extraDirs {
		if trimmed := strings.TrimSpace(raw); trimmed != "" {
			roots = append(roots, hostSkillRoot{Dir: trimmed})
		}
	}
	if home, err := os.UserHomeDir(); err == nil && strings.TrimSpace(home) != "" {
		roots = append(roots,
			hostSkillRoot{Dir: filepath.Join(home, ".agents", "skills"), FromUserAgents: true},
			hostSkillRoot{Dir: filepath.Join(home, ".gemini", "config", "skills")},
			hostSkillRoot{Dir: filepath.Join(home, ".codex", "skills")},
		)
	}
	return roots
}

// discoverHostSkills scans skill roots for subdirectories containing SKILL.md.
// Returns unique readable root directories and a sorted, deduplicated skill list (excluding krakozhia, which is bundled).
func discoverHostSkills(roots []hostSkillRoot) ([]string, []hostSkillEntry) {
	seenDirs := make(map[string]struct{}, len(roots))
	skillDirs := make([]string, 0, len(roots))
	byName := make(map[string]hostSkillEntry)

	for _, root := range roots {
		absDir, err := filepath.Abs(strings.TrimSpace(root.Dir))
		if err != nil {
			continue
		}
		info, err := os.Stat(absDir)
		if err != nil || !info.IsDir() {
			continue
		}
		canonicalDir := absDir
		if resolved, err := filepath.EvalSymlinks(absDir); err == nil {
			canonicalDir = resolved
		}
		if _, dup := seenDirs[canonicalDir]; !dup {
			seenDirs[canonicalDir] = struct{}{}
			skillDirs = append(skillDirs, absDir)
		}

		dirEntries, err := os.ReadDir(absDir)
		if err != nil {
			continue
		}
		for _, de := range dirEntries {
			entryName := de.Name()
			if strings.HasPrefix(entryName, ".") {
				continue
			}
			entryDir := filepath.Join(absDir, entryName)
			entryInfo, statErr := os.Stat(entryDir)
			if statErr != nil || !entryInfo.IsDir() {
				continue
			}
			skillFile := filepath.Join(entryDir, "SKILL.md")
			fileInfo, fileErr := os.Stat(skillFile)
			if fileErr != nil || fileInfo.IsDir() {
				continue
			}

			name, desc := readSkillFrontmatter(skillFile, entryName)
			key := strings.ToLower(strings.TrimSpace(name))
			if key == "" || key == "krakozhia" {
				continue
			}
			if existing, exists := byName[key]; exists {
				if root.FromUserAgents && !existing.FromUserAgents {
					existingReal, errA := filepath.EvalSymlinks(existing.SkillDir)
					entryReal, errB := filepath.EvalSymlinks(entryDir)
					if errA == nil && errB == nil && existingReal == entryReal {
						existing.FromUserAgents = true
						byName[key] = existing
					}
				}
				continue
			}
			byName[key] = hostSkillEntry{
				Name:           name,
				Description:    desc,
				SkillFile:      skillFile,
				SkillDir:       entryDir,
				DirName:        entryName,
				FromUserAgents: root.FromUserAgents,
			}
			// If a skill symlink points outside the scanned root dirs, expose only the resolved skill directory itself
			// (never its parent directory) so sandboxed CLIs can read references/ without widening access to $HOME.
			if resolvedEntry, resErr := filepath.EvalSymlinks(entryDir); resErr == nil {
				if _, parentSeen := seenDirs[filepath.Dir(resolvedEntry)]; !parentSeen {
					if _, seen := seenDirs[resolvedEntry]; !seen {
						seenDirs[resolvedEntry] = struct{}{}
						skillDirs = append(skillDirs, resolvedEntry)
					}
				}
			}
		}
	}

	entries := slices.Collect(maps.Values(byName))
	slices.SortFunc(entries, func(a, b hostSkillEntry) int {
		return cmp.Compare(strings.ToLower(a.Name), strings.ToLower(b.Name))
	})
	return skillDirs, entries
}

func readSkillFrontmatter(skillPath, fallbackName string) (name, description string) {
	f, err := os.Open(skillPath)
	if err != nil {
		return fallbackName, ""
	}
	defer func() { _ = f.Close() }()

	raw, err := io.ReadAll(io.LimitReader(f, maxSkillFrontmatterBytes))
	if err != nil {
		return fallbackName, ""
	}
	name, description = parseSkillFrontmatter(string(raw))
	return cmp.Or(name, fallbackName), description
}

func parseSkillFrontmatter(raw string) (name, description string) {
	trimmed := strings.TrimPrefix(raw, "\ufeff")
	lines := strings.Split(strings.ReplaceAll(trimmed, "\r\n", "\n"), "\n")
	if len(lines) < 3 || strings.TrimSpace(lines[0]) != "---" {
		return "", ""
	}
	inDescBlock := false
	var descParts []string
	for _, line := range lines[1:] {
		if strings.TrimSpace(line) == "---" {
			break
		}
		if inDescBlock {
			if strings.HasPrefix(line, " ") || strings.HasPrefix(line, "\t") {
				if seg := strings.TrimSpace(line); seg != "" {
					descParts = append(descParts, seg)
				}
				continue
			}
			inDescBlock = false
		}
		key, val, ok := strings.Cut(line, ":")
		if !ok {
			continue
		}
		val = trimYAMLQuotes(strings.TrimSpace(val))
		switch strings.ToLower(strings.TrimSpace(key)) {
		case "name":
			name = val
		case "description":
			if val == ">" || val == "|" || val == ">-" || val == "|-" || val == "" {
				inDescBlock = true
			} else {
				descParts = []string{val}
			}
		}
	}
	description = strings.Join(descParts, " ")
	if trimmed := truncateRunes(description, maxSkillDescriptionChars); len(trimmed) < len(description) {
		description = strings.TrimSpace(trimmed) + "..."
	}
	return name, description
}

func trimYAMLQuotes(s string) string {
	if len(s) >= 2 && ((s[0] == '"' && s[len(s)-1] == '"') || (s[0] == '\'' && s[len(s)-1] == '\'')) {
		return strings.TrimSpace(s[1 : len(s)-1])
	}
	return s
}

func renderHostSkillsCatalog(krakozhiaSkillPath string, skillDirs []string, entries []hostSkillEntry) string {
	var b strings.Builder
	b.WriteString("# Available Host Skills\n\n")
	b.WriteString("Consult any skill below whose domain, language, or framework matches the reviewed diff. Read its `SKILL.md` and relevant files under its `references/` directory before reporting findings in that domain.\n\n")
	if len(skillDirs) > 0 {
		b.WriteString("Host skill roots: ")
		for i, dir := range skillDirs {
			if i > 0 {
				b.WriteString(", ")
			}
			fmt.Fprintf(&b, "`%s`", dir)
		}
		b.WriteString("\n\n")
	}
	fmt.Fprintf(&b, "- `krakozhia` (`%s`): Query and update the krakozhia knowledge base, reviews, learnings, and specs via MCP tools or CLI.\n", krakozhiaSkillPath)
	for _, entry := range entries {
		if entry.Description != "" {
			fmt.Fprintf(&b, "- `%s` (`%s`): %s\n", entry.Name, entry.SkillFile, entry.Description)
		} else {
			fmt.Fprintf(&b, "- `%s` (`%s`)\n", entry.Name, entry.SkillFile)
		}
	}
	return b.String()
}

func fetchGlobalInstructionsBestEffort(ctx context.Context, client *Client) string {
	if client == nil {
		return ""
	}
	inst, err := client.GetGlobalInstructions(ctx, 0)
	if err != nil {
		return ""
	}
	return strings.TrimSpace(inst.ContentMD)
}

func removeReadOnlyFile(path string) {
	_ = os.Chmod(path, 0o600)
	_ = os.Remove(path)
}

func materializeInstructionsAndSkills(
	stableReviewDir string,
	reviewSnapshotDir string,
	globalInstructions string,
	skillDirs []string,
	entries []hostSkillEntry,
) error {
	if globalInstructions != "" {
		content := []byte(globalInstructions + "\n")
		if err := safeWriteUnderRoot(stableReviewDir, "AGENTS.md", content, 0o400); err != nil {
			return err
		}
		if err := safeWriteUnderRoot(reviewSnapshotDir, "GLOBAL_AGENTS.md", content, 0o400); err != nil {
			return err
		}
	} else {
		removeReadOnlyFile(filepath.Join(stableReviewDir, "AGENTS.md"))
		removeReadOnlyFile(filepath.Join(reviewSnapshotDir, "GLOBAL_AGENTS.md"))
	}

	krakozhiaSkill := []byte(strings.TrimSpace(skills.KrakozhiaSkillMD) + "\n")
	if err := safeWriteUnderRoot(stableReviewDir, ".agents/skills/krakozhia/SKILL.md", krakozhiaSkill, 0o400); err != nil {
		return err
	}
	if err := safeWriteUnderRoot(reviewSnapshotDir, "KRAKOZHIA_SKILL.md", krakozhiaSkill, 0o400); err != nil {
		return err
	}

	catalog := renderHostSkillsCatalog(filepath.Join(reviewSnapshotDir, "KRAKOZHIA_SKILL.md"), skillDirs, entries)
	if err := safeWriteUnderRoot(reviewSnapshotDir, "HOST_SKILLS.md", []byte(catalog), 0o400); err != nil {
		return err
	}

	syncCodexExtraHostSkills(stableReviewDir, entries)
	return nil
}

// syncCodexExtraHostSkills symlinks host skills located outside ~/.agents/skills into <WorkDir>/.agents/skills/
// so Codex discovers every installed host skill natively alongside ~/.agents/skills.
func syncCodexExtraHostSkills(stableReviewDir string, entries []hostSkillEntry) {
	skillsBase := filepath.Join(stableReviewDir, ".agents", "skills")
	if err := os.MkdirAll(skillsBase, 0o700); err != nil {
		return
	}
	for _, entry := range entries {
		if entry.FromUserAgents || entry.DirName == "" || entry.DirName == "krakozhia" {
			continue
		}
		if _, err := storeValidateSkillDirName(entry.DirName); err != nil {
			continue
		}
		target := entry.SkillDir
		if resolved, err := filepath.EvalSymlinks(entry.SkillDir); err == nil {
			target = resolved
		}
		linkPath := filepath.Join(skillsBase, entry.DirName)
		if existing, err := os.Readlink(linkPath); err == nil && existing == target {
			continue
		}
		_ = os.Remove(linkPath)
		_ = os.Symlink(target, linkPath)
	}
}

func storeValidateSkillDirName(name string) (string, error) {
	if name == "" || name == "." || name == ".." || strings.ContainsAny(name, `/\`) {
		return "", fmt.Errorf("invalid skill directory name %q", name)
	}
	return name, nil
}
