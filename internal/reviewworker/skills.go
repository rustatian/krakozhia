package reviewworker

import (
	"cmp"
	"context"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/skills"
)

const (
	maxSkillDescriptionChars  = 240
	skillCacheCompleteMarker  = ".complete"
	skillCacheDirName         = "_skills_cache"
	reviewSkillOverlayHeading = "\n\n## Krakozhia Review Overlay\n\n"
)

var (
	skillCacheMu         sync.Mutex
	skillCacheActiveRefs = map[string]int{}
	skillCacheLatestDir  = map[string]string{}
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

	raw, err := io.ReadAll(io.LimitReader(f, store.MaxSkillFrontmatterBytes+64))
	if err != nil {
		return fallbackName, ""
	}
	fm, err := store.ParseSkillFrontmatter(raw)
	if err != nil {
		return fallbackName, ""
	}
	return cmp.Or(fm.Name, fallbackName), truncateDescription(fm.Description)
}

func truncateDescription(desc string) string {
	clean := strings.TrimSpace(desc)
	if trimmed := truncateRunes(clean, maxSkillDescriptionChars); len(trimmed) < len(clean) {
		return strings.TrimSpace(trimmed) + "..."
	}
	return clean
}

func isValidContentHash(raw string) bool {
	if len(raw) != 64 {
		return false
	}
	for i := range len(raw) {
		ch := raw[i]
		if (ch < '0' || ch > '9') && (ch < 'a' || ch > 'f') {
			return false
		}
	}
	return true
}

func removeReadOnlyTree(dir string) {
	info, err := os.Lstat(dir)
	if err == nil && info.IsDir() {
		if root, openErr := os.OpenRoot(dir); openErr == nil {
			_ = root.Chmod(".", 0o700)
			chmodReadOnlyRoot(root, ".")
			_ = root.Close()
		}
	}
	_ = os.RemoveAll(dir)
}

func chmodReadOnlyRoot(root *os.Root, rel string) {
	entries, err := fs.ReadDir(root.FS(), rel)
	if err != nil {
		return
	}
	for _, d := range entries {
		if d.Type()&os.ModeSymlink != 0 {
			continue
		}
		childSlash := path.Join(rel, d.Name())
		childPath := filepath.FromSlash(childSlash)
		if d.IsDir() {
			_ = root.Chmod(childPath, 0o700)
			chmodReadOnlyRoot(root, childSlash)
			continue
		}
		_ = root.Chmod(childPath, 0o600)
	}
}

func materializeDBSkills(
	ctx context.Context,
	apiClient *apiclient.Client,
	baseRoot string,
	dbSkills []store.ReviewSkill,
) ([]string, []hostSkillEntry, error) {
	if len(dbSkills) == 0 || apiClient == nil {
		return nil, nil, nil
	}
	cacheRoot := filepath.Join(baseRoot, skillCacheDirName)
	if err := os.MkdirAll(cacheRoot, 0o700); err != nil {
		return nil, nil, fmt.Errorf("create skills cache dir: %w", err)
	}

	skillCacheMu.Lock()
	defer skillCacheMu.Unlock()

	dirs := make([]string, 0, len(dbSkills))
	entries := make([]hostSkillEntry, 0, len(dbSkills))
	succeeded := false
	defer func() {
		if !succeeded {
			releaseDBSkillDirsLocked(dirs)
		}
	}()
	for i := range dbSkills {
		sk := &dbSkills[i]
		name, err := store.NormalizeReviewSkillName(sk.Name)
		if err != nil {
			return nil, nil, err
		}
		hash := strings.TrimSpace(sk.ContentHash)
		if !isValidContentHash(hash) {
			return nil, nil, fmt.Errorf("invalid content hash %q for review skill %q", sk.ContentHash, name)
		}
		targetDir, desc, err := ensureCachedDBSkill(ctx, apiClient, cacheRoot, name, hash, sk.Description)
		if err != nil {
			return nil, nil, err
		}
		skillCacheLatestDir[filepath.Dir(targetDir)] = targetDir
		skillCacheActiveRefs[targetDir]++
		dirs = append(dirs, targetDir)
		entries = append(entries, hostSkillEntry{
			Name:           name,
			Description:    truncateDescription(desc),
			SkillFile:      filepath.Join(targetDir, store.ReviewSkillMainFile),
			SkillDir:       targetDir,
			DirName:        name,
			FromUserAgents: false,
		})
	}
	succeeded = true
	return dirs, entries, nil
}

func releaseDBSkillDirs(dirs []string) {
	if len(dirs) == 0 {
		return
	}
	skillCacheMu.Lock()
	defer skillCacheMu.Unlock()
	releaseDBSkillDirsLocked(dirs)
}

func releaseDBSkillDirsLocked(dirs []string) {
	for _, dir := range dirs {
		if n := skillCacheActiveRefs[dir] - 1; n > 0 {
			skillCacheActiveRefs[dir] = n
			continue
		}
		delete(skillCacheActiveRefs, dir)
		if latest, ok := skillCacheLatestDir[filepath.Dir(dir)]; ok && latest != dir {
			removeReadOnlyTree(dir)
		}
	}
}

func ensureCachedDBSkill(
	ctx context.Context,
	apiClient *apiclient.Client,
	cacheRoot string,
	name string,
	hash string,
	fallbackDesc string,
) (string, string, error) {
	skillParent := filepath.Join(cacheRoot, name)
	targetDir := filepath.Join(skillParent, hash)
	completeMarker := filepath.Join(targetDir, skillCacheCompleteMarker)
	if _, err := os.Stat(completeMarker); err == nil {
		return targetDir, fallbackDesc, nil
	}

	detail, err := apiClient.GetReviewSkill(ctx, name)
	if err != nil {
		return "", "", fmt.Errorf("fetch review skill %q: %w", name, err)
	}
	activeHash := strings.TrimSpace(detail.Skill.ContentHash)
	if !isValidContentHash(activeHash) {
		return "", "", fmt.Errorf("invalid content hash %q returned for review skill %q", detail.Skill.ContentHash, name)
	}
	targetDir = filepath.Join(skillParent, activeHash)
	completeMarker = filepath.Join(targetDir, skillCacheCompleteMarker)
	if _, err := os.Stat(completeMarker); err == nil {
		pruneStaleSkillHashDirs(skillParent, activeHash)
		return targetDir, cmp.Or(detail.Skill.Description, fallbackDesc), nil
	}

	if err := os.MkdirAll(skillParent, 0o700); err != nil {
		return "", "", fmt.Errorf("create skill cache parent %q: %w", name, err)
	}
	tmpDir, err := os.MkdirTemp(skillParent, ".tmp-*")
	if err != nil {
		return "", "", err
	}
	cleanupTmp := true
	defer func() {
		if cleanupTmp {
			removeReadOnlyTree(tmpDir)
		}
	}()

	overlay := strings.TrimSpace(detail.Skill.OverlayMD)
	for i := range detail.Files {
		f := &detail.Files[i]
		if gotHash := store.SHA256Hex(f.Content); gotHash != f.SHA256 {
			return "", "", fmt.Errorf("review skill %q file %q sha256 mismatch: got %s want %s", name, f.RelPath, gotHash, f.SHA256)
		}
		content := f.Content
		if overlay != "" && f.RelPath == store.ReviewSkillMainFile {
			content = append(slices.Clone(content), []byte(reviewSkillOverlayHeading+overlay+"\n")...)
		}
		mode := os.FileMode(0o400)
		if f.Executable {
			mode = 0o500
		}
		if err := safefs.WriteUnderRoot(tmpDir, f.RelPath, content, mode); err != nil {
			return "", "", fmt.Errorf("write review skill %q file %q: %w", name, f.RelPath, err)
		}
	}
	if gotBundleHash := store.ComputeReviewSkillContentHash(detail.Files, detail.Skill.OverlayMD); gotBundleHash != activeHash {
		return "", "", fmt.Errorf("review skill %q content hash mismatch: got %s want %s", name, gotBundleHash, activeHash)
	}
	if err := safefs.WriteUnderRoot(tmpDir, skillCacheCompleteMarker, []byte(activeHash+"\n"), 0o400); err != nil {
		return "", "", err
	}

	if err := os.Rename(tmpDir, targetDir); err != nil {
		if _, statErr := os.Stat(completeMarker); statErr != nil {
			removeReadOnlyTree(targetDir)
			if retryErr := os.Rename(tmpDir, targetDir); retryErr != nil {
				return "", "", fmt.Errorf("commit review skill cache %q: %w", name, retryErr)
			}
			cleanupTmp = false
		}
	} else {
		cleanupTmp = false
	}
	pruneStaleSkillHashDirs(skillParent, activeHash)
	return targetDir, cmp.Or(detail.Skill.Description, fallbackDesc), nil
}

func pruneStaleSkillHashDirs(skillParent, activeHash string) {
	items, err := os.ReadDir(skillParent)
	if err != nil {
		return
	}
	for _, it := range items {
		name := it.Name()
		if name == activeHash || strings.HasPrefix(name, ".tmp-") {
			continue
		}
		dirPath := filepath.Join(skillParent, name)
		if skillCacheActiveRefs[dirPath] > 0 {
			continue
		}
		removeReadOnlyTree(dirPath)
	}
}

func mergeSkillEntries(
	dbDirs []string,
	dbEntries []hostSkillEntry,
	hostDirs []string,
	hostEntries []hostSkillEntry,
) ([]string, []hostSkillEntry) {
	seenDirs := make(map[string]struct{}, len(dbDirs)+len(hostDirs))
	dirs := make([]string, 0, len(dbDirs)+len(hostDirs))
	for _, list := range [][]string{dbDirs, hostDirs} {
		for _, dir := range list {
			canonical := dir
			if resolved, err := filepath.EvalSymlinks(dir); err == nil {
				canonical = resolved
			}
			if _, dup := seenDirs[canonical]; dup {
				continue
			}
			seenDirs[canonical] = struct{}{}
			dirs = append(dirs, dir)
		}
	}

	byName := make(map[string]hostSkillEntry, len(dbEntries)+len(hostEntries))
	for _, e := range dbEntries {
		byName[strings.ToLower(strings.TrimSpace(e.Name))] = e
	}
	for _, e := range hostEntries {
		key := strings.ToLower(strings.TrimSpace(e.Name))
		if _, exists := byName[key]; exists {
			continue
		}
		byName[key] = e
	}
	merged := slices.Collect(maps.Values(byName))
	slices.SortFunc(merged, func(a, b hostSkillEntry) int {
		return cmp.Compare(strings.ToLower(a.Name), strings.ToLower(b.Name))
	})
	return dirs, merged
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

func removeReadOnlyFile(filePath string) {
	_ = os.Chmod(filePath, 0o600)
	_ = os.Remove(filePath)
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

// syncCodexExtraHostSkills symlinks cached DB skills and host skills located outside ~/.agents/skills
// into <WorkDir>/.agents/skills/ and prunes stale symlinks so Codex discovers the active skill set natively.
func syncCodexExtraHostSkills(stableReviewDir string, entries []hostSkillEntry) {
	skillsBase := filepath.Join(stableReviewDir, ".agents", "skills")
	if err := os.MkdirAll(skillsBase, 0o700); err != nil {
		return
	}
	desired := make(map[string]struct{}, len(entries))
	for _, entry := range entries {
		if entry.FromUserAgents || entry.DirName == "" || entry.DirName == "krakozhia" {
			continue
		}
		if _, err := storeValidateSkillDirName(entry.DirName); err != nil {
			continue
		}
		desired[entry.DirName] = struct{}{}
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
	items, err := os.ReadDir(skillsBase)
	if err != nil {
		return
	}
	for _, it := range items {
		name := it.Name()
		if name == "krakozhia" {
			continue
		}
		if _, keep := desired[name]; keep {
			continue
		}
		p := filepath.Join(skillsBase, name)
		if info, err := os.Lstat(p); err == nil && info.Mode()&os.ModeSymlink != 0 {
			_ = os.Remove(p)
		}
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
