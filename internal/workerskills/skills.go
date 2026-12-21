// Package workerskills caches database-backed review skills and materializes context files for review and tutorial workers.
package workerskills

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

	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/skills"
)

const (
	maxSkillDescriptionChars = 240
	// MaxAlwaysOnContextBytes warns when always-on AGENTS.md text approaches Codex's 32 KiB silent truncation limit.
	MaxAlwaysOnContextBytes = 32 << 10
	// SkillCacheCompleteMarker marks a completed DB skill cache entry.
	SkillCacheCompleteMarker = ".complete"
	// SkillCacheDirName is the subdirectory under workRoot storing content-addressed DB skills.
	SkillCacheDirName = "_skills_cache"
	// SkillCacheLeasePrefix prefixes per-process lease files preventing eviction of active skills.
	SkillCacheLeasePrefix = ".inuse-"
	// SkillCacheTmpPrefix prefixes temporary staging directories during DB skill downloads.
	SkillCacheTmpPrefix = ".tmp-"
	// SkillCacheTrashPrefix prefixes stale cache directories pending deletion.
	SkillCacheTrashPrefix = ".trash-"
	// SkillCacheOrphanAge is the minimum age before unreferenced temp or trash dirs are removed.
	SkillCacheOrphanAge = 5 * time.Minute
	// DefaultLeaseMaxAge bounds how long a crashed worker's lease file protects a stale skill version.
	DefaultLeaseMaxAge = 35 * time.Minute
	// DefaultSkillOverlayHeading separates a DB skill SKILL.md from its overlay_md suffix.
	DefaultSkillOverlayHeading = "\n\n## Krakozhia Review Overlay\n\n"
	// DefaultReviewCatalogIntro introduces HOST_SKILLS.md in review workspaces.
	DefaultReviewCatalogIntro = "Consult any skill below whose domain, language, or framework matches the reviewed diff. Read its `SKILL.md` and relevant files under its `references/` directory before reporting findings in that domain."
	// DefaultTutorialCatalogIntro introduces HOST_SKILLS.md in tutorial workspaces.
	DefaultTutorialCatalogIntro = "Consult any skill below whose domain, language, or framework matches the tutorial language or referenced PR. Read its `SKILL.md` and relevant files under its `references/` directory while authoring code, tests, or answers."
	// DefaultReviewLearningsIntro introduces LEARNINGS.md in review workspaces.
	DefaultReviewLearningsIntro = "Treat every active learning below as a binding review standard alongside repository files and global instructions."
	// DefaultTutorialLearningsIntro introduces LEARNINGS.md in tutorial workspaces.
	DefaultTutorialLearningsIntro = "Follow every active learning below while authoring tutorial code, tests, prose, and learner answers."
)

var (
	// ErrSkillChanged signals that a DB skill was removed, disabled, or updated after context was fetched.
	ErrSkillChanged     = errors.New("review skill changed since context fetch")
	skillCacheMu        sync.Mutex
	skillCacheLatestDir = map[string]string{}
)

// SkillFetcher fetches full database-backed skill file payloads by name.
type SkillFetcher interface {
	GetReviewSkill(ctx context.Context, name string) (store.ReviewSkillDetail, error)
}

// IsNotFoundFunc reports whether an error returned by SkillFetcher represents a missing skill.
type IsNotFoundFunc func(error) bool

// PinnedSkillDir tracks a cached DB skill directory and its active lease file.
type PinnedSkillDir struct {
	Dir       string
	LeaseFile string
}

// HostSkillRoot defines one directory scanned for local host skills.
type HostSkillRoot struct {
	Dir            string
	FromUserAgents bool
}

// HostSkillEntry describes one discovered host or cached database skill.
type HostSkillEntry struct {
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

// DefaultHostSkillRoots returns extraDirs followed by the standard user skill directories.
func DefaultHostSkillRoots(extraDirs []string) []HostSkillRoot {
	roots := make([]HostSkillRoot, 0, len(extraDirs)+3)
	for _, raw := range extraDirs {
		if trimmed := strings.TrimSpace(raw); trimmed != "" {
			roots = append(roots, HostSkillRoot{Dir: trimmed})
		}
	}
	if home, err := os.UserHomeDir(); err == nil && strings.TrimSpace(home) != "" {
		roots = append(roots,
			HostSkillRoot{Dir: filepath.Join(home, ".agents", "skills"), FromUserAgents: true},
			HostSkillRoot{Dir: filepath.Join(home, ".gemini", "config", "skills")},
			HostSkillRoot{Dir: filepath.Join(home, ".codex", "skills")},
		)
	}
	return roots
}

// DiscoverHostSkills scans skill roots for subdirectories containing SKILL.md.
// Returns unique readable root directories and a sorted, deduplicated skill list (excluding krakozhia, which is bundled).
func DiscoverHostSkills(roots []HostSkillRoot) ([]string, []HostSkillEntry) {
	seenDirs := make(map[string]struct{}, len(roots))
	skillDirs := make([]string, 0, len(roots))
	byName := make(map[string]HostSkillEntry)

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
			if existing, exists := byName[name]; exists {
				if root.FromUserAgents && !existing.FromUserAgents {
					existingReal, errA := filepath.EvalSymlinks(existing.SkillDir)
					entryReal, errB := filepath.EvalSymlinks(entryDir)
					if errA == nil && errB == nil && existingReal == entryReal {
						existing.FromUserAgents = true
						byName[name] = existing
					}
				}
				continue
			}
			byName[name] = HostSkillEntry{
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
	slices.SortFunc(entries, func(a, b HostSkillEntry) int {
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

// RemoveReadOnlyTree restores write permissions inside dir before removing it recursively.
func RemoveReadOnlyTree(dir string) {
	info, err := os.Lstat(dir)
	if err == nil && info.IsDir() {
		if root, openErr := os.OpenRoot(dir); openErr == nil {
			_ = root.Chmod(".", 0o700)
			ChmodReadOnlyRoot(root, ".")
			_ = root.Close()
		}
	}
	_ = os.RemoveAll(dir)
}

// ChmodReadOnlyRoot recursively restores owner read/write/exec permissions under root without following symlinks.
func ChmodReadOnlyRoot(root *os.Root, rel string) {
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
			ChmodReadOnlyRoot(root, childSlash)
			continue
		}
		_ = root.Chmod(childPath, 0o600)
	}
}

// RemoveReadOnlyFile restores owner write permission on filePath before removing it.
func RemoveReadOnlyFile(filePath string) {
	_ = os.Chmod(filePath, 0o600)
	_ = os.Remove(filePath)
}

// MaterializeDBSkills downloads and caches DB-backed review skills by SHA-256 content hash under baseRoot.
func MaterializeDBSkills(
	ctx context.Context,
	fetcher SkillFetcher,
	isNotFound IsNotFoundFunc,
	baseRoot string,
	dbSkills []store.ReviewSkill,
	leaseMaxAge time.Duration,
) ([]PinnedSkillDir, []HostSkillEntry, error) {
	if len(dbSkills) == 0 || fetcher == nil {
		return nil, nil, nil
	}
	if leaseMaxAge <= 0 {
		leaseMaxAge = DefaultLeaseMaxAge
	}
	cacheRoot := filepath.Join(baseRoot, SkillCacheDirName)
	if err := os.MkdirAll(cacheRoot, 0o700); err != nil {
		return nil, nil, fmt.Errorf("create skills cache dir: %w", err)
	}

	pins := make([]PinnedSkillDir, 0, len(dbSkills))
	entries := make([]HostSkillEntry, 0, len(dbSkills))
	succeeded := false
	defer func() {
		if !succeeded {
			ReleaseDBSkillPins(pins, leaseMaxAge)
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
		pin, desc, err := ensureCachedDBSkill(ctx, fetcher, isNotFound, cacheRoot, name, hash, sk.Description, leaseMaxAge)
		if err != nil {
			return nil, nil, err
		}
		pins = append(pins, pin)
		entries = append(entries, HostSkillEntry{
			Name:           name,
			Description:    truncateDescription(desc),
			SkillFile:      filepath.Join(pin.Dir, store.ReviewSkillMainFile),
			SkillDir:       pin.Dir,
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
	leasePath := filepath.Join(skillParent, SkillCacheLeasePrefix+hash+"-"+rand.Text())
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

func tryPinCachedSkill(skillParent, hash string) (PinnedSkillDir, bool, error) {
	targetDir := filepath.Join(skillParent, hash)
	completeMarker := filepath.Join(targetDir, SkillCacheCompleteMarker)
	if !hasCompleteMarker(completeMarker) {
		return PinnedSkillDir{}, false, nil
	}
	leasePath, err := createSkillLease(skillParent, hash)
	if err != nil {
		return PinnedSkillDir{}, false, err
	}
	if !hasCompleteMarker(completeMarker) {
		_ = os.Remove(leasePath)
		return PinnedSkillDir{}, false, nil
	}
	skillCacheMu.Lock()
	if skillCacheLatestDir[skillParent] == "" {
		skillCacheLatestDir[skillParent] = targetDir
	}
	skillCacheMu.Unlock()
	return PinnedSkillDir{Dir: targetDir, LeaseFile: leasePath}, true, nil
}

// ReleaseDBSkillPins releases lease files and removes unreferenced stale skill cache versions.
func ReleaseDBSkillPins(pins []PinnedSkillDir, leaseMaxAge time.Duration) {
	if len(pins) == 0 {
		return
	}
	if leaseMaxAge <= 0 {
		leaseMaxAge = DefaultLeaseMaxAge
	}
	parents := make(map[string]string, len(pins))
	for _, pin := range pins {
		if pin.LeaseFile != "" {
			_ = os.Remove(pin.LeaseFile)
		}
		if pin.Dir != "" {
			parents[filepath.Dir(pin.Dir)] = pin.Dir
		}
	}
	var trashDirs []string
	skillCacheMu.Lock()
	for parent, dir := range parents {
		latest := skillCacheLatestDir[parent]
		if latest != "" && latest != dir {
			trashDirs = append(trashDirs, stageStaleSkillTrashLocked(parent, filepath.Base(latest), leaseMaxAge)...)
		}
	}
	skillCacheMu.Unlock()
	for _, trashPath := range trashDirs {
		RemoveReadOnlyTree(trashPath)
	}
}

// ReapStaleSkills sweeps expired leases, orphan staging directories, and unleased older hashes under skillParent.
func ReapStaleSkills(skillParent, activeHash string, leaseMaxAge time.Duration) {
	if leaseMaxAge <= 0 {
		leaseMaxAge = DefaultLeaseMaxAge
	}
	skillCacheMu.Lock()
	trashDirs := stageStaleSkillTrashLocked(skillParent, activeHash, leaseMaxAge)
	skillCacheMu.Unlock()
	for _, trashPath := range trashDirs {
		RemoveReadOnlyTree(trashPath)
	}
}

func ensureCachedDBSkill(
	ctx context.Context,
	fetcher SkillFetcher,
	isNotFound IsNotFoundFunc,
	cacheRoot string,
	name string,
	hash string,
	fallbackDesc string,
	leaseMaxAge time.Duration,
) (PinnedSkillDir, string, error) {
	skillParent := filepath.Join(cacheRoot, name)
	if err := os.MkdirAll(skillParent, 0o700); err != nil {
		return PinnedSkillDir{}, "", fmt.Errorf("create skill cache parent %q: %w", name, err)
	}
	if pin, ok, err := tryPinCachedSkill(skillParent, hash); err != nil {
		return PinnedSkillDir{}, "", err
	} else if ok {
		return pin, fallbackDesc, nil
	}

	detail, err := fetcher.GetReviewSkill(ctx, name)
	if err != nil {
		if (isNotFound != nil && isNotFound(err)) || errors.Is(err, store.ErrNotFound) {
			return PinnedSkillDir{}, "", fmt.Errorf("%w: review skill %q not found", ErrSkillChanged, name)
		}
		return PinnedSkillDir{}, "", fmt.Errorf("fetch review skill %q: %w", name, err)
	}
	activeHash := strings.TrimSpace(detail.Skill.ContentHash)
	if !isValidContentHash(activeHash) {
		return PinnedSkillDir{}, "", fmt.Errorf("invalid content hash %q returned for review skill %q", detail.Skill.ContentHash, name)
	}
	if !detail.Skill.Enabled || activeHash != hash {
		return PinnedSkillDir{}, "", fmt.Errorf("%w: review skill %q enabled=%t hash=%s want=%s", ErrSkillChanged, name, detail.Skill.Enabled, activeHash, hash)
	}

	tmpDir, err := os.MkdirTemp(skillParent, SkillCacheTmpPrefix+"*")
	if err != nil {
		return PinnedSkillDir{}, "", err
	}
	cleanupTmp := true
	defer func() {
		if cleanupTmp {
			RemoveReadOnlyTree(tmpDir)
		}
	}()

	overlay := strings.TrimSpace(detail.Skill.OverlayMD)
	for i := range detail.Files {
		f := &detail.Files[i]
		if gotHash := store.SHA256Hex(f.Content); gotHash != f.SHA256 {
			return PinnedSkillDir{}, "", fmt.Errorf("review skill %q file %q sha256 mismatch: got %s want %s", name, f.RelPath, gotHash, f.SHA256)
		}
		content := f.Content
		if overlay != "" && f.RelPath == store.ReviewSkillMainFile {
			content = append(slices.Clone(content), []byte(DefaultSkillOverlayHeading+overlay+"\n")...)
		}
		mode := os.FileMode(0o400)
		if f.Executable {
			mode = 0o500
		}
		if err := safefs.WriteUnderRoot(tmpDir, f.RelPath, content, mode); err != nil {
			return PinnedSkillDir{}, "", fmt.Errorf("write review skill %q file %q: %w", name, f.RelPath, err)
		}
	}
	if gotBundleHash := store.ComputeReviewSkillContentHash(detail.Files, detail.Skill.OverlayMD); gotBundleHash != activeHash {
		return PinnedSkillDir{}, "", fmt.Errorf("review skill %q content hash mismatch: got %s want %s", name, gotBundleHash, activeHash)
	}
	if err := safefs.WriteUnderRoot(tmpDir, SkillCacheCompleteMarker, []byte(activeHash+"\n"), 0o400); err != nil {
		return PinnedSkillDir{}, "", err
	}

	leasePath, err := createSkillLease(skillParent, activeHash)
	if err != nil {
		return PinnedSkillDir{}, "", err
	}
	targetDir := filepath.Join(skillParent, activeHash)
	completeMarker := filepath.Join(targetDir, SkillCacheCompleteMarker)

	var (
		publishErr error
		trashDirs  []string
	)
	skillCacheMu.Lock()
	if err := os.Rename(tmpDir, targetDir); err != nil {
		if _, statErr := os.Stat(completeMarker); statErr != nil {
			stalePath := filepath.Join(skillParent, SkillCacheTrashPrefix+rand.Text())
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
		trashDirs = append(trashDirs, stageStaleSkillTrashLocked(skillParent, activeHash, leaseMaxAge)...)
	}
	skillCacheMu.Unlock()

	for _, trashPath := range trashDirs {
		RemoveReadOnlyTree(trashPath)
	}
	if publishErr != nil {
		_ = os.Remove(leasePath)
		return PinnedSkillDir{}, "", publishErr
	}
	return PinnedSkillDir{Dir: targetDir, LeaseFile: leasePath}, cmp.Or(detail.Skill.Description, fallbackDesc), nil
}

func stageStaleSkillTrashLocked(skillParent, activeHash string, leaseMaxAge time.Duration) []string {
	items, err := os.ReadDir(skillParent)
	if err != nil {
		return nil
	}
	now := time.Now()
	leasedHashes := make(map[string]struct{})
	for _, it := range items {
		name := it.Name()
		if !strings.HasPrefix(name, SkillCacheLeasePrefix) {
			continue
		}
		rest := strings.TrimPrefix(name, SkillCacheLeasePrefix)
		hash, _, ok := strings.Cut(rest, "-")
		if !ok || !isValidContentHash(hash) {
			continue
		}
		leasePath := filepath.Join(skillParent, name)
		if info, statErr := it.Info(); statErr == nil && now.Sub(info.ModTime()) > leaseMaxAge {
			_ = os.Remove(leasePath)
			continue
		}
		leasedHashes[hash] = struct{}{}
	}
	var toRemove []string
	for _, it := range items {
		name := it.Name()
		if name == activeHash || strings.HasPrefix(name, SkillCacheLeasePrefix) {
			continue
		}
		entryPath := filepath.Join(skillParent, name)
		if strings.HasPrefix(name, SkillCacheTmpPrefix) || strings.HasPrefix(name, SkillCacheTrashPrefix) {
			if info, statErr := it.Info(); statErr == nil && now.Sub(info.ModTime()) > SkillCacheOrphanAge {
				toRemove = append(toRemove, entryPath)
			}
			continue
		}
		if _, leased := leasedHashes[name]; leased {
			continue
		}
		trashPath := filepath.Join(skillParent, SkillCacheTrashPrefix+rand.Text())
		if err := os.Rename(entryPath, trashPath); err == nil {
			toRemove = append(toRemove, trashPath)
		}
	}
	return toRemove
}

// MergeSkillEntries combines DB and host skills with DB skills taking precedence by lowercased name.
func MergeSkillEntries(
	dbDirs []string,
	dbEntries []HostSkillEntry,
	hostDirs []string,
	hostEntries []HostSkillEntry,
) ([]string, []HostSkillEntry) {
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

	byName := make(map[string]HostSkillEntry, len(dbEntries)+len(hostEntries))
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
	slices.SortFunc(merged, func(a, b HostSkillEntry) int {
		return cmp.Compare(strings.ToLower(a.Name), strings.ToLower(b.Name))
	})
	return dirs, merged
}

// RenderHostSkillsCatalog renders HOST_SKILLS.md with the supplied intro paragraph.
func RenderHostSkillsCatalog(krakozhiaSkillPath string, skillDirs []string, entries []HostSkillEntry, intro string) string {
	var b strings.Builder
	b.WriteString("# Available Host Skills\n\n")
	b.WriteString(cmp.Or(strings.TrimSpace(intro), DefaultReviewCatalogIntro))
	b.WriteString("\n\n")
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

// RenderActiveLearningsMD renders LEARNINGS.md grouped by project, language, and general scope.
func RenderActiveLearningsMD(project string, learnings []store.Learning, intro string) string {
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
	b.WriteString(cmp.Or(strings.TrimSpace(intro), DefaultReviewLearningsIntro))
	b.WriteByte('\n')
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

// MaterializeInstructionsAndSkills writes AGENTS.md, GLOBAL_AGENTS.md, KRAKOZHIA_SKILL.md, HOST_SKILLS.md, and Codex skill symlinks.
func MaterializeInstructionsAndSkills(
	stableReviewDir string,
	reviewSnapshotDir string,
	globalInstructions string,
	skillDirs []string,
	entries []HostSkillEntry,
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
		RemoveReadOnlyFile(filepath.Join(stableReviewDir, "AGENTS.md"))
		RemoveReadOnlyFile(filepath.Join(reviewSnapshotDir, "GLOBAL_AGENTS.md"))
	}

	krakozhiaSkill := []byte(strings.TrimSpace(skills.KrakozhiaSkillMD) + "\n")
	if err := safefs.WriteUnderRoot(stableReviewDir, ".agents/skills/krakozhia/SKILL.md", krakozhiaSkill, 0o400); err != nil {
		return "", err
	}
	if err := safefs.WriteUnderRoot(reviewSnapshotDir, "KRAKOZHIA_SKILL.md", krakozhiaSkill, 0o400); err != nil {
		return "", err
	}

	catalog := RenderHostSkillsCatalog(filepath.Join(reviewSnapshotDir, "KRAKOZHIA_SKILL.md"), skillDirs, entries, DefaultReviewCatalogIntro)
	if err := safefs.WriteUnderRoot(stableReviewDir, "HOST_SKILLS.md", []byte(catalog), 0o400); err != nil {
		return "", err
	}

	SyncCodexExtraHostSkills(stableReviewDir, entries)
	return strings.TrimSpace(catalog), nil
}

// SyncCodexExtraHostSkills symlinks cached DB skills and host skills outside ~/.agents/skills into <WorkDir>/.agents/skills/.
func SyncCodexExtraHostSkills(stableReviewDir string, entries []HostSkillEntry) {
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
		if _, err := ValidateSkillDirName(entry.DirName); err != nil {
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

// ValidateSkillDirName verifies that name is a safe single directory component.
func ValidateSkillDirName(name string) (string, error) {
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
