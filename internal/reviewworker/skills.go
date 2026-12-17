package reviewworker

import (
	"cmp"
	"fmt"
	"io"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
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

func removeReadOnlyFile(path string) {
	_ = os.Chmod(path, 0o600)
	_ = os.Remove(path)
}

func renderActiveLearningsMD(project string, learnings []store.Learning) string {
	if len(learnings) == 0 {
		return ""
	}
	var proj, lang, general []store.Learning
	for i := range learnings {
		l := learnings[i]
		switch {
		case l.Project != "":
			proj = append(proj, l)
		case len(l.Languages) > 0:
			lang = append(lang, l)
		default:
			general = append(general, l)
		}
	}
	var b strings.Builder
	fmt.Fprintf(&b, "# Active Krakozhia Learnings (%s)\n\n", cmp.Or(strings.TrimSpace(project), "general"))
	b.WriteString("Treat every active learning below as a binding review standard alongside repository files and global instructions.\n")
	writeGroup := func(heading string, items []store.Learning) {
		if len(items) == 0 {
			return
		}
		fmt.Fprintf(&b, "\n## %s\n\n", heading)
		for i := range items {
			l := &items[i]
			meta := l.Category
			if len(l.Languages) > 0 {
				meta += ", langs=" + strings.Join(l.Languages, ",")
			}
			fmt.Fprintf(&b, "- [%s] `%s`: %s - %s\n", meta, l.ID, l.Title, l.Content)
		}
	}
	writeGroup("Project Learnings", proj)
	writeGroup("Language Engineering Learnings", lang)
	writeGroup("General Learnings", general)
	return b.String()
}

func renderPriorTriageMD(prior *store.ReviewAuditDetail) string {
	if prior == nil {
		return ""
	}
	var b strings.Builder
	fmt.Fprintf(&b, "# Prior Revision %d Audit Triage (%s)\n\n", prior.Audit.Revision, prior.Audit.ID)
	fmt.Fprintf(&b, "- Audit status: `%s`\n", prior.Audit.Status)
	if summary := strings.TrimSpace(prior.Audit.TriageSummaryMD); summary != "" {
		fmt.Fprintf(&b, "- Triage summary: %s\n", summary)
	}

	var confirmed, dismissed, other []store.ReviewFinding
	for i := range prior.Findings {
		f := prior.Findings[i]
		switch f.TriageStatus {
		case store.FindingTriageConfirmed:
			confirmed = append(confirmed, f)
		case store.FindingTriageDismissed:
			dismissed = append(dismissed, f)
		default:
			other = append(other, f)
		}
	}

	writeFindings := func(heading, guidance string, items []store.ReviewFinding) {
		if len(items) == 0 {
			return
		}
		fmt.Fprintf(&b, "\n## %s\n\n%s\n\n", heading, guidance)
		for i := range items {
			f := &items[i]
			loc := "general"
			if f.FilePath != "" {
				loc = fmt.Sprintf("%s:%d-%d", f.FilePath, f.StartLine, f.EndLine)
			}
			extra := ""
			if f.FixedInRevision > 0 {
				extra += fmt.Sprintf(" [fixed in rev %d]", f.FixedInRevision)
			}
			if f.DuplicateOfID != nil {
				extra += fmt.Sprintf(" [duplicate of #%d]", *f.DuplicateOfID)
			}
			fmt.Fprintf(&b, "- #%d [%s/%s/%s, %s] `%s` %s%s",
				f.ID, f.Severity, f.Likelihood, f.Category, f.Reviewer, loc, f.Title, extra)
			if note := strings.TrimSpace(f.MainAgentNote); note != "" {
				fmt.Fprintf(&b, " - Triage note: %s", note)
			}
			b.WriteByte('\n')
		}
	}
	writeFindings(
		"Confirmed Prior Findings",
		"Verify whether these findings were fixed completely in the new revision without regressions.",
		confirmed,
	)
	writeFindings(
		"Dismissed Prior Findings",
		"Do not re-raise these dismissed verdicts or policy decisions unless new code in this delta directly contradicts the dismissal.",
		dismissed,
	)
	writeFindings(
		"Other Prior Findings",
		"Context from prior revision findings that were pending or disputed.",
		other,
	)
	return b.String()
}

func materializeAuditKBContext(
	reviewSnapshotDir string,
	project string,
	designDocMD string,
	bundlesMD string,
	learnings []store.Learning,
	priorAudit *store.ReviewAuditDetail,
) error {
	writeOrRemove := func(name, content string) error {
		trimmed := strings.TrimSpace(content)
		if trimmed == "" {
			removeReadOnlyFile(filepath.Join(reviewSnapshotDir, name))
			return nil
		}
		return safefs.WriteUnderRoot(reviewSnapshotDir, name, []byte(trimmed+"\n"), 0o400)
	}
	if err := writeOrRemove("DESIGN_DOC.md", designDocMD); err != nil {
		return err
	}
	if err := writeOrRemove("BUNDLES.md", bundlesMD); err != nil {
		return err
	}
	if err := writeOrRemove("LEARNINGS.md", renderActiveLearningsMD(project, learnings)); err != nil {
		return err
	}
	return writeOrRemove("PRIOR_TRIAGE.md", renderPriorTriageMD(priorAudit))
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
		if err := safefs.WriteUnderRoot(stableReviewDir, "AGENTS.md", content, 0o400); err != nil {
			return err
		}
		if err := safefs.WriteUnderRoot(reviewSnapshotDir, "GLOBAL_AGENTS.md", content, 0o400); err != nil {
			return err
		}
	} else {
		removeReadOnlyFile(filepath.Join(stableReviewDir, "AGENTS.md"))
		removeReadOnlyFile(filepath.Join(reviewSnapshotDir, "GLOBAL_AGENTS.md"))
	}

	krakozhiaSkill := []byte(strings.TrimSpace(skills.KrakozhiaSkillMD) + "\n")
	if err := safefs.WriteUnderRoot(stableReviewDir, ".agents/skills/krakozhia/SKILL.md", krakozhiaSkill, 0o400); err != nil {
		return err
	}
	if err := safefs.WriteUnderRoot(reviewSnapshotDir, "KRAKOZHIA_SKILL.md", krakozhiaSkill, 0o400); err != nil {
		return err
	}

	catalog := renderHostSkillsCatalog(filepath.Join(reviewSnapshotDir, "KRAKOZHIA_SKILL.md"), skillDirs, entries)
	if err := safefs.WriteUnderRoot(reviewSnapshotDir, "HOST_SKILLS.md", []byte(catalog), 0o400); err != nil {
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

func truncateRunes(s string, limit int) string {
	if limit <= 0 {
		return ""
	}
	if utf8.RuneCountInString(s) <= limit {
		return s
	}
	var b strings.Builder
	count := 0
	for _, r := range s {
		if count == limit {
			break
		}
		b.WriteRune(r)
		count++
	}
	return b.String()
}

func formatAgentError(runErr error, output string) string {
	msg := runErr.Error()
	cleanOut := strings.TrimSpace(output)
	if cleanOut != "" {
		if len(secrets.Scan(cleanOut)) > 0 {
			cleanOut = "[output redacted: matched secret rule]"
		}
		msg = msg + ": " + cleanOut
	}
	return truncateRunes(msg, maxWorkerErrorExcerpt)
}
