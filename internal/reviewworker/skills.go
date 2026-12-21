package reviewworker

import (
	"cmp"
	"context"
	"crypto/rand"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"log/slog"
	"maps"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"google.golang.org/grpc/codes"

	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/skills"
)

const (
	maxSkillDescriptionChars = 240
	// MaxAlwaysOnContextBytes warns when always-on AGENTS.md text approaches Codex's 32 KiB silent truncation limit.
	MaxAlwaysOnContextBytes   = 32 << 10
	skillCacheCompleteMarker  = ".complete"
	skillCacheDirName         = "_skills_cache"
	skillCacheLeasePrefix     = ".inuse-"
	skillCacheTmpPrefix       = ".tmp-"
	skillCacheTrashPrefix     = ".trash-"
	skillCacheOrphanAge       = 5 * time.Minute
	skillCacheLeaseMaxAge     = reviewActivityWorkerStopTimeout + 5*time.Minute
	reviewSkillOverlayHeading = "\n\n## Krakozhia Review Overlay\n\n"
)

var (
	errReviewSkillChanged = errors.New("review skill changed since audit context")
	skillCacheMu          sync.Mutex
	skillCacheLatestDir   = map[string]string{}
)

type pinnedSkillDir struct {
	dir       string
	leaseFile string
}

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
	Source         string
	ContentHash    string
	OverlayMD      string
	PathPatterns   []string
	Lenses         []string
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
			if strings.HasPrefix(entryName, ".") || strings.EqualFold(entryName, "krakozhia") {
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

			name, desc, validErr := validateHostSkillFrontmatter(skillFile, entryName)
			if validErr != nil {
				slog.Warn("skipping invalid host skill", "dir", entryDir, "name", entryName, "error", validErr)
				continue
			}
			key := name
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
				Source:         "host",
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

func validateHostSkillFrontmatter(skillPath, dirName string) (name, description string, err error) {
	f, err := os.Open(skillPath)
	if err != nil {
		return "", "", err
	}
	defer func() { _ = f.Close() }()

	raw, err := io.ReadAll(io.LimitReader(f, store.MaxSkillFrontmatterBytes+64))
	if err != nil {
		return "", "", err
	}
	fm, err := store.ValidateSkillFrontmatter(dirName, raw)
	if err != nil {
		return "", "", err
	}
	return fm.Name, truncateDescription(fm.Description), nil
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
) ([]pinnedSkillDir, []hostSkillEntry, error) {
	if len(dbSkills) == 0 || apiClient == nil {
		return nil, nil, nil
	}
	cacheRoot := filepath.Join(baseRoot, skillCacheDirName)
	if err := os.MkdirAll(cacheRoot, 0o700); err != nil {
		return nil, nil, fmt.Errorf("create skills cache dir: %w", err)
	}

	pins := make([]pinnedSkillDir, 0, len(dbSkills))
	entries := make([]hostSkillEntry, 0, len(dbSkills))
	succeeded := false
	defer func() {
		if !succeeded {
			releaseDBSkillPins(pins)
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
		pin, desc, err := ensureCachedDBSkill(ctx, apiClient, cacheRoot, name, hash, sk.Description)
		if err != nil {
			return nil, nil, err
		}
		pins = append(pins, pin)
		entries = append(entries, hostSkillEntry{
			Name:           name,
			Description:    truncateDescription(desc),
			SkillFile:      filepath.Join(pin.dir, store.ReviewSkillMainFile),
			SkillDir:       pin.dir,
			DirName:        name,
			FromUserAgents: false,
			Source:         "db",
			ContentHash:    hash,
			OverlayMD:      sk.OverlayMD,
			PathPatterns:   slices.Clone(sk.PathPatterns),
			Lenses:         slices.Clone(sk.Lenses),
		})
	}
	succeeded = true
	return pins, entries, nil
}

func createSkillLease(skillParent, hash string) (string, error) {
	leasePath := filepath.Join(skillParent, skillCacheLeasePrefix+hash+"-"+rand.Text())
	f, err := os.OpenFile(leasePath, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		return "", err
	}
	_ = f.Close()
	return leasePath, nil
}

func hasCompleteMarker(completeMarker string) bool {
	_, err := os.Stat(completeMarker)
	return err == nil
}

func tryPinCachedSkill(skillParent, hash string) (pinnedSkillDir, bool, error) {
	targetDir := filepath.Join(skillParent, hash)
	completeMarker := filepath.Join(targetDir, skillCacheCompleteMarker)
	if !hasCompleteMarker(completeMarker) {
		return pinnedSkillDir{}, false, nil
	}
	leasePath, err := createSkillLease(skillParent, hash)
	if err != nil {
		return pinnedSkillDir{}, false, err
	}
	if !hasCompleteMarker(completeMarker) {
		_ = os.Remove(leasePath)
		return pinnedSkillDir{}, false, nil
	}
	skillCacheMu.Lock()
	if skillCacheLatestDir[skillParent] == "" {
		skillCacheLatestDir[skillParent] = targetDir
	}
	skillCacheMu.Unlock()
	return pinnedSkillDir{dir: targetDir, leaseFile: leasePath}, true, nil
}

func releaseDBSkillPins(pins []pinnedSkillDir) {
	if len(pins) == 0 {
		return
	}
	parents := make(map[string]string, len(pins))
	for _, pin := range pins {
		if pin.leaseFile != "" {
			_ = os.Remove(pin.leaseFile)
		}
		if pin.dir != "" {
			parents[filepath.Dir(pin.dir)] = pin.dir
		}
	}
	var trashDirs []string
	skillCacheMu.Lock()
	for parent, dir := range parents {
		latest := skillCacheLatestDir[parent]
		if latest != "" && latest != dir {
			trashDirs = append(trashDirs, stageStaleSkillTrashLocked(parent, filepath.Base(latest))...)
		}
	}
	skillCacheMu.Unlock()
	for _, trashPath := range trashDirs {
		removeReadOnlyTree(trashPath)
	}
}

func ensureCachedDBSkill(
	ctx context.Context,
	apiClient *apiclient.Client,
	cacheRoot string,
	name string,
	hash string,
	fallbackDesc string,
) (pinnedSkillDir, string, error) {
	skillParent := filepath.Join(cacheRoot, name)
	if err := os.MkdirAll(skillParent, 0o700); err != nil {
		return pinnedSkillDir{}, "", fmt.Errorf("create skill cache parent %q: %w", name, err)
	}
	if pin, ok, err := tryPinCachedSkill(skillParent, hash); err != nil {
		return pinnedSkillDir{}, "", err
	} else if ok {
		return pin, fallbackDesc, nil
	}

	detail, err := apiClient.GetReviewSkill(ctx, name)
	if err != nil {
		if apiErr, ok := errors.AsType[*apiclient.APIError](err); (ok && apiErr.Code == codes.NotFound) || errors.Is(err, store.ErrNotFound) {
			return pinnedSkillDir{}, "", fmt.Errorf("%w: review skill %q not found", errReviewSkillChanged, name)
		}
		return pinnedSkillDir{}, "", fmt.Errorf("fetch review skill %q: %w", name, err)
	}
	activeHash := strings.TrimSpace(detail.Skill.ContentHash)
	if !isValidContentHash(activeHash) {
		return pinnedSkillDir{}, "", fmt.Errorf("invalid content hash %q returned for review skill %q", detail.Skill.ContentHash, name)
	}
	if !detail.Skill.Enabled || activeHash != hash {
		return pinnedSkillDir{}, "", fmt.Errorf("%w: review skill %q enabled=%t hash=%s want=%s", errReviewSkillChanged, name, detail.Skill.Enabled, activeHash, hash)
	}

	tmpDir, err := os.MkdirTemp(skillParent, skillCacheTmpPrefix+"*")
	if err != nil {
		return pinnedSkillDir{}, "", err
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
			return pinnedSkillDir{}, "", fmt.Errorf("review skill %q file %q sha256 mismatch: got %s want %s", name, f.RelPath, gotHash, f.SHA256)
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
			return pinnedSkillDir{}, "", fmt.Errorf("write review skill %q file %q: %w", name, f.RelPath, err)
		}
	}
	if gotBundleHash := store.ComputeReviewSkillContentHash(detail.Files, detail.Skill.OverlayMD); gotBundleHash != activeHash {
		return pinnedSkillDir{}, "", fmt.Errorf("review skill %q content hash mismatch: got %s want %s", name, gotBundleHash, activeHash)
	}
	if err := safefs.WriteUnderRoot(tmpDir, skillCacheCompleteMarker, []byte(activeHash+"\n"), 0o400); err != nil {
		return pinnedSkillDir{}, "", err
	}

	leasePath, err := createSkillLease(skillParent, activeHash)
	if err != nil {
		return pinnedSkillDir{}, "", err
	}
	targetDir := filepath.Join(skillParent, activeHash)
	completeMarker := filepath.Join(targetDir, skillCacheCompleteMarker)

	var (
		publishErr error
		trashDirs  []string
	)
	skillCacheMu.Lock()
	if err := os.Rename(tmpDir, targetDir); err != nil {
		if _, statErr := os.Stat(completeMarker); statErr != nil {
			stalePath := filepath.Join(skillParent, skillCacheTrashPrefix+rand.Text())
			if mvErr := os.Rename(targetDir, stalePath); mvErr == nil {
				trashDirs = append(trashDirs, stalePath)
			}
			if retryErr := os.Rename(tmpDir, targetDir); retryErr != nil {
				publishErr = fmt.Errorf("commit review skill cache %q: %w", name, retryErr)
			} else {
				cleanupTmp = false
			}
		}
	} else {
		cleanupTmp = false
	}
	if publishErr == nil {
		skillCacheLatestDir[skillParent] = targetDir
		trashDirs = append(trashDirs, stageStaleSkillTrashLocked(skillParent, activeHash)...)
	}
	skillCacheMu.Unlock()

	for _, trashPath := range trashDirs {
		removeReadOnlyTree(trashPath)
	}
	if publishErr != nil {
		_ = os.Remove(leasePath)
		return pinnedSkillDir{}, "", publishErr
	}
	return pinnedSkillDir{dir: targetDir, leaseFile: leasePath}, cmp.Or(detail.Skill.Description, fallbackDesc), nil
}

func stageStaleSkillTrashLocked(skillParent, activeHash string) []string {
	items, err := os.ReadDir(skillParent)
	if err != nil {
		return nil
	}
	now := time.Now()
	leasedHashes := make(map[string]struct{})
	for _, it := range items {
		name := it.Name()
		if !strings.HasPrefix(name, skillCacheLeasePrefix) {
			continue
		}
		rest := strings.TrimPrefix(name, skillCacheLeasePrefix)
		hash, _, ok := strings.Cut(rest, "-")
		if !ok || !isValidContentHash(hash) {
			continue
		}
		leasePath := filepath.Join(skillParent, name)
		if info, statErr := it.Info(); statErr == nil && now.Sub(info.ModTime()) > skillCacheLeaseMaxAge {
			_ = os.Remove(leasePath)
			continue
		}
		leasedHashes[hash] = struct{}{}
	}
	var toRemove []string
	for _, it := range items {
		name := it.Name()
		if name == activeHash || strings.HasPrefix(name, skillCacheLeasePrefix) {
			continue
		}
		entryPath := filepath.Join(skillParent, name)
		if strings.HasPrefix(name, skillCacheTmpPrefix) || strings.HasPrefix(name, skillCacheTrashPrefix) {
			if info, statErr := it.Info(); statErr == nil && now.Sub(info.ModTime()) > skillCacheOrphanAge {
				toRemove = append(toRemove, entryPath)
			}
			continue
		}
		if _, leased := leasedHashes[name]; leased {
			continue
		}
		trashPath := filepath.Join(skillParent, skillCacheTrashPrefix+rand.Text())
		if err := os.Rename(entryPath, trashPath); err == nil {
			toRemove = append(toRemove, trashPath)
		}
	}
	return toRemove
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
	for i := range dbEntries {
		e := &dbEntries[i]
		byName[strings.ToLower(strings.TrimSpace(e.Name))] = *e
	}
	for i := range hostEntries {
		e := &hostEntries[i]
		key := strings.ToLower(strings.TrimSpace(e.Name))
		if _, exists := byName[key]; exists {
			continue
		}
		byName[key] = *e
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
	for i := range entries {
		entry := &entries[i]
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
) (string, error) {
	if globalInstructions != "" {
		content := []byte(globalInstructions + "\n")
		if len(content) > MaxAlwaysOnContextBytes {
			slog.Warn("global AGENTS.md exceeds always-on context budget", "bytes", len(content), "limit_bytes", MaxAlwaysOnContextBytes)
		}
		if err := safefs.WriteUnderRoot(stableReviewDir, "AGENTS.md", content, 0o400); err != nil {
			return "", err
		}
		if err := safefs.WriteUnderRoot(reviewSnapshotDir, "GLOBAL_AGENTS.md", content, 0o400); err != nil {
			return "", err
		}
	} else {
		removeReadOnlyFile(filepath.Join(stableReviewDir, "AGENTS.md"))
		removeReadOnlyFile(filepath.Join(reviewSnapshotDir, "GLOBAL_AGENTS.md"))
	}

	krakozhiaSkill := []byte(strings.TrimSpace(skills.KrakozhiaSkillMD) + "\n")
	if err := safefs.WriteUnderRoot(stableReviewDir, ".agents/skills/krakozhia/SKILL.md", krakozhiaSkill, 0o400); err != nil {
		return "", err
	}
	if err := safefs.WriteUnderRoot(reviewSnapshotDir, "KRAKOZHIA_SKILL.md", krakozhiaSkill, 0o400); err != nil {
		return "", err
	}

	catalog := renderHostSkillsCatalog(filepath.Join(reviewSnapshotDir, "KRAKOZHIA_SKILL.md"), skillDirs, entries)
	if err := safefs.WriteUnderRoot(reviewSnapshotDir, "HOST_SKILLS.md", []byte(catalog), 0o400); err != nil {
		return "", err
	}

	syncCodexExtraHostSkills(stableReviewDir, entries)
	return strings.TrimSpace(catalog), nil
}

// syncCodexExtraHostSkills symlinks cached DB skills and host skills located outside ~/.agents/skills
// into <WorkDir>/.agents/skills/ and prunes stale symlinks so Codex discovers the active skill set natively.
func syncCodexExtraHostSkills(stableReviewDir string, entries []hostSkillEntry) {
	skillsBase := filepath.Join(stableReviewDir, ".agents", "skills")
	if err := os.MkdirAll(skillsBase, 0o700); err != nil {
		return
	}
	desired := make(map[string]struct{}, len(entries))
	for i := range entries {
		entry := &entries[i]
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
