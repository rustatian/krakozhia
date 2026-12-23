package reviewworker

import (
	"crypto/rand"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"

	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/store"
)

const isolatedHomeDirName = "_isolated_home"

// isolatedHomeMu serializes symlink preparation and auth sync-back across concurrent worker activities.
var isolatedHomeMu sync.Mutex

var hostAgentConfigEnvKeys = map[string]struct{}{
	"ANTIGRAVITY_HOME":  {},
	"CLAUDE_CONFIG_DIR": {},
	"CODEX_HOME":        {},
	"XDG_CONFIG_HOME":   {},
	"XDG_CACHE_HOME":    {},
	"XDG_DATA_HOME":     {},
	"XDG_STATE_HOME":    {},
}

type isolatedAuthLink struct {
	isolatedPath string
	hostPath     string
}

// IsolatedReviewerHome describes an isolated HOME and auth symlink mapping for a reviewer CLI subprocess.
type IsolatedReviewerHome struct {
	Env       []string
	codexHome string
	authLinks []isolatedAuthLink
}

// PrepareIsolatedReviewerEnv creates an isolated home directory under workRoot for agy or codex
// and symlinks only the host auth files required for CLI authentication.
func PrepareIsolatedReviewerEnv(workRoot, hostHome, reviewer string) (*IsolatedReviewerHome, error) {
	if strings.TrimSpace(workRoot) == "" {
		return nil, errors.New("work root is required for isolated reviewer home")
	}
	absWorkRoot, err := filepath.Abs(strings.TrimSpace(workRoot))
	if err != nil {
		return nil, fmt.Errorf("resolve work root: %w", err)
	}
	if strings.TrimSpace(hostHome) == "" {
		hostHome, err = os.UserHomeDir()
		if err != nil {
			return nil, fmt.Errorf("resolve host home directory: %w", err)
		}
	}
	absHostHome, err := filepath.Abs(strings.TrimSpace(hostHome))
	if err != nil {
		return nil, fmt.Errorf("resolve host home: %w", err)
	}

	var (
		homeDir   string
		codexHome string
		dirs      []string
		authRels  []string
		env       []string
	)
	switch norm := strings.ToLower(strings.TrimSpace(reviewer)); norm {
	case store.ReviewerAgy:
		homeDir = filepath.Join(absWorkRoot, isolatedHomeDirName, store.ReviewerAgy)
		xdgConfigHome := filepath.Join(homeDir, ".config")
		dirs = []string{
			homeDir,
			xdgConfigHome,
			filepath.Join(homeDir, ".gemini", "config"),
		}
		authRels = []string{".gemini/antigravity-cli/antigravity-oauth-token"}
		env = []string{"HOME=" + homeDir, "XDG_CONFIG_HOME=" + xdgConfigHome}
	case store.ReviewerCodex:
		homeDir = filepath.Join(absWorkRoot, isolatedHomeDirName, store.ReviewerCodex)
		codexHome = filepath.Join(homeDir, ".codex")
		dirs = []string{
			homeDir,
			codexHome,
			filepath.Join(codexHome, "sessions"),
		}
		authRels = []string{".codex/auth.json", ".codex/auth.json.lock"}
		env = []string{"HOME=" + homeDir, "CODEX_HOME=" + codexHome}
	default:
		return nil, fmt.Errorf("unsupported isolated reviewer %q", reviewer)
	}

	isolatedHomeMu.Lock()
	defer isolatedHomeMu.Unlock()

	for _, dir := range dirs {
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return nil, fmt.Errorf("create isolated directory %s: %w", dir, err)
		}
	}

	authLinks := make([]isolatedAuthLink, 0, len(authRels))
	for _, rel := range authRels {
		hostPath := filepath.Join(absHostHome, filepath.FromSlash(rel))
		info, statErr := os.Stat(hostPath)
		if errors.Is(statErr, os.ErrNotExist) {
			continue
		}
		if statErr != nil {
			return nil, fmt.Errorf("stat host auth file %s: %w", hostPath, statErr)
		}
		if info.IsDir() {
			continue
		}
		isoPath := filepath.Join(homeDir, filepath.FromSlash(rel))
		if err := ensureAuthSymlinkLocked(hostPath, isoPath); err != nil {
			return nil, err
		}
		authLinks = append(authLinks, isolatedAuthLink{
			isolatedPath: isoPath,
			hostPath:     hostPath,
		})
	}

	return &IsolatedReviewerHome{
		Env:       env,
		codexHome: codexHome,
		authLinks: authLinks,
	}, nil
}

// CodexProfileDir returns the isolated CODEX_HOME directory for codex profiles, or empty for non-codex reviewers.
func (h *IsolatedReviewerHome) CodexProfileDir() string {
	if h == nil {
		return ""
	}
	return h.codexHome
}

// SyncBackAuth detects isolated auth symlinks replaced by regular files via atomic rename,
// atomically writes refreshed bytes back to the host auth path with mode 0600, and restores the symlink.
func (h *IsolatedReviewerHome) SyncBackAuth() error {
	if h == nil || len(h.authLinks) == 0 {
		return nil
	}
	isolatedHomeMu.Lock()
	defer isolatedHomeMu.Unlock()

	var errs []error
	for _, link := range h.authLinks {
		info, err := os.Lstat(link.isolatedPath)
		if errors.Is(err, os.ErrNotExist) {
			if hostInfo, hostErr := os.Stat(link.hostPath); hostErr == nil && !hostInfo.IsDir() {
				if linkErr := replaceWithSymlinkLocked(link.hostPath, link.isolatedPath); linkErr != nil {
					errs = append(errs, linkErr)
				}
			}
			continue
		}
		if err != nil {
			errs = append(errs, fmt.Errorf("lstat isolated auth file %s: %w", link.isolatedPath, err))
			continue
		}
		if !info.Mode().IsRegular() {
			continue
		}
		if syncErr := syncBackAuthFileLocked(link); syncErr != nil {
			errs = append(errs, syncErr)
		}
	}
	return errors.Join(errs...)
}

func syncBackAuthFileLocked(link isolatedAuthLink) error {
	isoInfo, err := os.Lstat(link.isolatedPath)
	if err != nil {
		return fmt.Errorf("lstat isolated auth file %s: %w", link.isolatedPath, err)
	}
	if !isoInfo.Mode().IsRegular() {
		return nil
	}
	if strings.HasSuffix(link.isolatedPath, ".lock") {
		return replaceWithSymlinkLocked(link.hostPath, link.isolatedPath)
	}
	if hostInfo, hostErr := os.Stat(link.hostPath); hostErr == nil && isoInfo.ModTime().Before(hostInfo.ModTime()) {
		return replaceWithSymlinkLocked(link.hostPath, link.isolatedPath)
	}
	data, readErr := os.ReadFile(link.isolatedPath)
	if readErr != nil {
		return fmt.Errorf("read refreshed auth file %s: %w", link.isolatedPath, readErr)
	}
	if len(data) == 0 {
		return fmt.Errorf("refusing to overwrite %s with empty refreshed auth file", link.hostPath)
	}
	if writeErr := safefs.WriteFileAtomic(link.hostPath, data, 0o600); writeErr != nil {
		return fmt.Errorf("sync back host auth file %s: %w", link.hostPath, writeErr)
	}
	return replaceWithSymlinkLocked(link.hostPath, link.isolatedPath)
}

func ensureAuthSymlinkLocked(hostPath, isoPath string) error {
	info, err := os.Lstat(isoPath)
	if errors.Is(err, os.ErrNotExist) {
		return replaceWithSymlinkLocked(hostPath, isoPath)
	}
	if err != nil {
		return fmt.Errorf("lstat isolated auth symlink %s: %w", isoPath, err)
	}
	if info.Mode()&os.ModeSymlink != 0 {
		if target, readErr := os.Readlink(isoPath); readErr == nil && target == hostPath {
			return nil
		}
		return replaceWithSymlinkLocked(hostPath, isoPath)
	}
	if info.Mode().IsRegular() {
		if info.Size() == 0 || strings.HasSuffix(isoPath, ".lock") {
			return replaceWithSymlinkLocked(hostPath, isoPath)
		}
		return syncBackAuthFileLocked(isolatedAuthLink{
			isolatedPath: isoPath,
			hostPath:     hostPath,
		})
	}
	return replaceWithSymlinkLocked(hostPath, isoPath)
}

func replaceWithSymlinkLocked(target, linkPath string) error {
	dir := filepath.Dir(linkPath)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("create isolated auth dir %s: %w", dir, err)
	}
	tmpLink := filepath.Join(dir, ".link-"+rand.Text())
	if err := os.Symlink(target, tmpLink); err != nil {
		return fmt.Errorf("create auth symlink %s -> %s: %w", linkPath, target, err)
	}
	if err := os.Rename(tmpLink, linkPath); err != nil {
		_ = os.Remove(tmpLink)
		return fmt.Errorf("replace auth symlink %s: %w", linkPath, err)
	}
	return nil
}

func stripHostAgentConfigEnv(environ []string) []string {
	out := make([]string, 0, len(environ))
	for _, entry := range environ {
		key, _, ok := strings.Cut(entry, "=")
		if !ok {
			continue
		}
		if _, blocked := hostAgentConfigEnvKeys[strings.ToUpper(key)]; blocked {
			continue
		}
		out = append(out, entry)
	}
	return out
}

func resolveLocalRepoDir(project string, repoMap map[string]string, repoRoots []string) string {
	cleanProject := strings.TrimSpace(project)
	if cleanProject == "" || cleanProject == "." || strings.Contains(cleanProject, "..") || strings.ContainsAny(cleanProject, `/\`) {
		return ""
	}
	if mapped, ok := repoMap[cleanProject]; ok {
		cleanMapped := filepath.Clean(strings.TrimSpace(mapped))
		if strings.TrimSpace(mapped) != "" {
			if info, err := os.Stat(cleanMapped); err == nil && info.IsDir() {
				return cleanMapped
			}
		}
	}
	for _, rawRoot := range repoRoots {
		root := strings.TrimSpace(rawRoot)
		if root == "" {
			continue
		}
		candidate := filepath.Join(root, cleanProject)
		if safefs.EnsureContainedDir(root, candidate) != nil {
			continue
		}
		if info, err := os.Stat(candidate); err == nil && info.IsDir() {
			return filepath.Clean(candidate)
		}
	}
	return ""
}
