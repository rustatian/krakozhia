package reviewworker

import (
	"bytes"
	"cmp"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"log/slog"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/workerenv"
	"github.com/rustatian/krakozhia/internal/workerskills"
)

const (
	repoOverlayDirName             = "repo"
	repoOverlayCompleteMarker      = ".krakozhia-overlay-complete"
	repoOverlayLeasePrefix         = ".repo-inuse-"
	repoOverlayLeaseMaxAge         = 2 * time.Hour
	defaultMaxRetainedRepoOverlays = 4
	repoFetchTimeout               = 2 * time.Minute
	repoTmpPrefix                  = ".repo-tmp-"
	repoTrashPrefix                = ".repo-trash-"
	repoTmpOrphanAge               = 5 * time.Minute
	defaultGitHubBaseURL           = "https://github.com"
)

type pinnedRepoOverlay struct {
	dir       string
	leaseFile string
}

type repoFetchConfig struct {
	gitBin              string
	token               string
	ownerTokens         map[string]string
	repoBaseURL         string
	allowFileProtocol   bool
	maxRetainedOverlays int
}

func (c repoFetchConfig) retentionLimit() int {
	if c.maxRetainedOverlays > 0 {
		return c.maxRetainedOverlays
	}
	return defaultMaxRetainedRepoOverlays
}

func (c repoFetchConfig) tokenForOwner(owner string) string {
	return cmp.Or(c.ownerTokens[strings.ToLower(strings.TrimSpace(owner))], c.token)
}

func parseGitHubRepoFullName(raw string) (owner, repo string, ok bool) {
	norm := store.NormalizeRepoFullName(raw)
	if norm == "" {
		return "", "", false
	}
	o, r, found := strings.Cut(norm, "/")
	if !found || strings.HasPrefix(o, "-") || strings.HasPrefix(r, "-") {
		return "", "", false
	}
	return o, r, true
}

func isValidGitCommitSHA(raw string) bool {
	trimmed := strings.TrimSpace(raw)
	if len(trimmed) < 40 || len(trimmed) > 64 {
		return false
	}
	for i := range len(trimmed) {
		ch := trimmed[i]
		if (ch < '0' || ch > '9') && (ch < 'a' || ch > 'f') {
			return false
		}
	}
	return true
}

type overlaySigEntry struct {
	path          string
	oldPath       string
	changeType    string
	omittedReason string
	afterSHA256   string
}

func computeRepoOverlaySignature(repoFullName, baseSHA string, revision int, files []store.ReviewFile) string {
	entries := make([]overlaySigEntry, len(files))
	for i := range files {
		f := &files[i]
		entries[i] = overlaySigEntry{
			path:          f.Path,
			oldPath:       f.OldPath,
			changeType:    f.ChangeType,
			omittedReason: f.OmittedReason,
			afterSHA256:   store.SHA256Hex([]byte(f.AfterContent)),
		}
	}
	slices.SortFunc(entries, func(a, b overlaySigEntry) int {
		return cmp.Compare(a.path, b.path)
	})
	h := sha256.New()
	_, _ = fmt.Fprintf(h, "repo-overlay-v1\nrepo:%s\nbase:%s\nrev:%d\n", strings.TrimSpace(repoFullName), strings.TrimSpace(baseSHA), revision)
	for i := range entries {
		e := &entries[i]
		_, _ = fmt.Fprintf(h, "%s\x00%s\x00%s\x00%s\x00%s\n", e.path, e.oldPath, e.changeType, e.omittedReason, e.afterSHA256)
	}
	return hex.EncodeToString(h.Sum(nil))
}

func writeAskpassHelper(dir string) (string, error) {
	if runtime.GOOS == "windows" {
		scriptPath := filepath.Join(dir, "askpass.cmd")
		content := "@echo off\r\n" +
			"setlocal EnableDelayedExpansion\r\n" +
			"echo(%~1|findstr /I \"username\" >nul\r\n" +
			"if %errorlevel%==0 (\r\n" +
			"  echo x-access-token\r\n" +
			") else (\r\n" +
			"  echo(!KRAKOZHIA_GIT_ASKPASS_TOKEN!\r\n" +
			")\r\n"
		if err := os.WriteFile(scriptPath, []byte(content), 0o700); err != nil { //nolint:gosec // git requires execute bit on the GIT_ASKPASS helper script (contains no secrets).
			return "", err
		}
		return scriptPath, nil
	}
	scriptPath := filepath.Join(dir, "askpass.sh")
	content := "#!/bin/sh\n" +
		"case \"$1\" in\n" +
		"  *Username*|*username*) printf '%s\\n' 'x-access-token' ;;\n" +
		"  *) printf '%s\\n' \"$KRAKOZHIA_GIT_ASKPASS_TOKEN\" ;;\n" +
		"esac\n"
	if err := os.WriteFile(scriptPath, []byte(content), 0o700); err != nil { //nolint:gosec // git requires execute bit on the GIT_ASKPASS helper script (contains no secrets).
		return "", err
	}
	return scriptPath, nil
}

func gitSecurityArgs(hooksDir string, allowFileProtocol bool) []string {
	args := []string{
		"-c", "core.hooksPath=" + hooksDir,
		"-c", "core.fsmonitor=false",
		"-c", "core.symlinks=false",
		"-c", "core.autocrlf=false",
		"-c", "filter.lfs.smudge=",
		"-c", "filter.lfs.process=",
		"-c", "filter.lfs.required=false",
		"-c", "submodule.recurse=false",
		"-c", "protocol.version=2",
	}
	if !allowFileProtocol {
		args = append(args, "-c", "protocol.file.allow=never")
	}
	return args
}

func runGitCommand(ctx context.Context, gitBin, workDir string, env []string, args ...string) error {
	cmd := exec.CommandContext(ctx, gitBin, args...)
	cmd.Dir = workDir
	cmd.Env = env
	workerenv.ConfigureAgentProcessGroup(cmd)
	var stderr limitedBuffer
	stderr.limit = maxReviewerStderrBytes
	cmd.Stderr = &stderr
	var stdout bytes.Buffer
	cmd.Stdout = &stdout
	if err := cmd.Run(); err != nil {
		msg := strings.TrimSpace(stderr.String())
		if msg == "" {
			msg = strings.TrimSpace(stdout.String())
		}
		return errors.New(secrets.FormatRedactedError(err, msg, secrets.DefaultErrorExcerptRunes))
	}
	return nil
}

func fetchBaseCommitToDir(ctx context.Context, cfg repoFetchConfig, dstDir, owner, repo, baseSHA string) error {
	if cfg.gitBin == "" {
		return errors.New("git executable is not available")
	}
	auxDir, err := os.MkdirTemp("", "krakozhia-git-*")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(auxDir) }()

	hooksDir := filepath.Join(auxDir, "hooks")
	if err := os.MkdirAll(hooksDir, 0o700); err != nil {
		return err
	}
	secArgs := gitSecurityArgs(hooksDir, cfg.allowFileProtocol)
	baseEnv := workerenv.FilterGitEnv(os.Environ())

	initArgs := append(slices.Clone(secArgs), "init", "--quiet")
	if err := runGitCommand(ctx, cfg.gitBin, dstDir, baseEnv, initArgs...); err != nil {
		return fmt.Errorf("git init: %w", err)
	}

	base := strings.TrimRight(cmp.Or(strings.TrimSpace(cfg.repoBaseURL), defaultGitHubBaseURL), "/")
	remoteURL := fmt.Sprintf("%s/%s/%s.git", base, owner, repo)

	fetchEnv := baseEnv
	if tok := strings.TrimSpace(cfg.tokenForOwner(owner)); tok != "" {
		askpass, err := writeAskpassHelper(auxDir)
		if err != nil {
			return fmt.Errorf("write git askpass helper: %w", err)
		}
		fetchEnv = workerenv.FilterGitEnv(
			os.Environ(),
			"GIT_ASKPASS="+askpass,
			"KRAKOZHIA_GIT_ASKPASS_TOKEN="+tok,
		)
	}

	fetchCtx, cancel := context.WithTimeout(ctx, repoFetchTimeout)
	defer cancel()
	fetchArgs := append(slices.Clone(secArgs), "fetch", "--no-tags", "--depth=1", "--", remoteURL, baseSHA)
	if err := runGitCommand(fetchCtx, cfg.gitBin, dstDir, fetchEnv, fetchArgs...); err != nil {
		return fmt.Errorf("git fetch %s/%s@%s: %w", owner, repo, baseSHA[:min(12, len(baseSHA))], err)
	}

	checkoutArgs := append(slices.Clone(secArgs), "checkout", "--detach", "--force", "--quiet", "FETCH_HEAD")
	if err := runGitCommand(ctx, cfg.gitBin, dstDir, baseEnv, checkoutArgs...); err != nil {
		return fmt.Errorf("git checkout FETCH_HEAD: %w", err)
	}

	workerskills.RemoveReadOnlyTree(filepath.Join(dstDir, ".git"))
	return nil
}

func pruneEmptyParentDirs(root *os.Root, slashRel string) {
	dir := path.Dir(slashRel)
	for dir != "." && dir != "/" && dir != "" {
		osDir := filepath.FromSlash(dir)
		_ = root.Chmod(osDir, 0o700)
		if err := root.Remove(osDir); err != nil {
			return
		}
		dir = path.Dir(dir)
	}
}

func applyReviewOverlay(repoDir string, files []store.ReviewFile) error {
	root, err := os.OpenRoot(repoDir)
	if err != nil {
		return err
	}
	defer func() { _ = root.Close() }()

	removeIfPresent := func(relPath string) error {
		osRel := filepath.FromSlash(relPath)
		_ = root.Chmod(osRel, 0o600)
		if err := root.Remove(osRel); err != nil && !errors.Is(err, os.ErrNotExist) {
			return err
		}
		return nil
	}

	type validatedOverlayFile struct {
		cleanPath string
		oldPath   string
		skipWrite bool
		content   string
	}
	validated := make([]validatedOverlayFile, len(files))
	for i := range files {
		f := &files[i]
		cleanPath, cleanErr := store.ValidateRelativePath(f.Path)
		if cleanErr != nil {
			return cleanErr
		}
		oldPath := ""
		if f.ChangeType == store.FileChangeRenamed && strings.TrimSpace(f.OldPath) != "" {
			oldPath, cleanErr = store.ValidateRelativePath(f.OldPath)
			if cleanErr != nil {
				return cleanErr
			}
		}
		validated[i] = validatedOverlayFile{
			cleanPath: cleanPath,
			oldPath:   oldPath,
			skipWrite: f.ChangeType == store.FileChangeDeleted || strings.TrimSpace(f.OmittedReason) != "",
			content:   f.AfterContent,
		}
	}

	// Pass 1 removes renamed old paths, deleted paths, and omitted files before any write so swaps,
	// chained renames, rename-plus-add, and directory-to-file replacements never delete new files.
	for i := range validated {
		vf := &validated[i]
		if vf.oldPath != "" {
			if err := removeIfPresent(vf.oldPath); err != nil {
				return fmt.Errorf("remove renamed old path %q: %w", vf.oldPath, err)
			}
			pruneEmptyParentDirs(root, vf.oldPath)
		}
		if vf.skipWrite {
			if err := removeIfPresent(vf.cleanPath); err != nil {
				return fmt.Errorf("remove overlaid path %q: %w", vf.cleanPath, err)
			}
			pruneEmptyParentDirs(root, vf.cleanPath)
		}
	}

	// Pass 2 removes any remaining base file at the destination path and writes the overlaid content.
	for i := range validated {
		vf := &validated[i]
		if vf.skipWrite {
			continue
		}
		if err := removeIfPresent(vf.cleanPath); err != nil {
			return fmt.Errorf("prepare overlay path %q: %w", vf.cleanPath, err)
		}
		if err := safefs.WriteUnderRoot(repoDir, vf.cleanPath, []byte(vf.content), 0o400); err != nil {
			return fmt.Errorf("write overlay file %q: %w", vf.cleanPath, err)
		}
	}
	return nil
}

func lockRepoTreeReadOnly(repoDir string, lockRoot bool) error {
	root, err := os.OpenRoot(repoDir)
	if err != nil {
		return err
	}
	defer func() { _ = root.Close() }()
	if err := lockRepoDirReadOnly(root, "."); err != nil {
		return err
	}
	if lockRoot && runtime.GOOS != "windows" {
		if err := root.Chmod(".", 0o500); err != nil {
			return err
		}
	}
	return nil
}

func lockRepoDirReadOnly(root *os.Root, rel string) error {
	entries, err := fs.ReadDir(root.FS(), rel)
	if err != nil {
		return err
	}
	for _, d := range entries {
		if d.Type()&os.ModeSymlink != 0 {
			continue
		}
		childSlash := path.Join(rel, d.Name())
		childOS := filepath.FromSlash(childSlash)
		if d.IsDir() {
			if err := lockRepoDirReadOnly(root, childSlash); err != nil {
				return err
			}
			if runtime.GOOS != "windows" {
				if err := root.Chmod(childOS, 0o500); err != nil {
					return err
				}
			}
			continue
		}
		if err := root.Chmod(childOS, 0o400); err != nil {
			return err
		}
	}
	return nil
}

func createRepoOverlayLease(refDir, overlayName string) (string, error) {
	leasePath := filepath.Join(refDir, repoOverlayLeasePrefix+overlayName+"-"+rand.Text())
	f, err := os.OpenFile(leasePath, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		return "", err
	}
	_ = f.Close()
	return leasePath, nil
}

func parseRepoOverlayLeaseName(entryName string) (string, bool) {
	if !strings.HasPrefix(entryName, repoOverlayLeasePrefix) {
		return "", false
	}
	rest := strings.TrimPrefix(entryName, repoOverlayLeasePrefix)
	idx := strings.LastIndexByte(rest, '-')
	if idx <= 0 {
		return "", false
	}
	overlayName := rest[:idx]
	if !strings.HasPrefix(overlayName, repoOverlayDirName+"-") {
		return "", false
	}
	return overlayName, true
}

func tryPinCachedRepoOverlay(refDir, overlayName, wantSig string) (pinnedRepoOverlay, bool) {
	targetDir := filepath.Join(refDir, overlayName)
	markerPath := filepath.Join(targetDir, repoOverlayCompleteMarker)
	reviewWorkspaceMu.Lock()
	defer reviewWorkspaceMu.Unlock()
	raw, err := os.ReadFile(markerPath)
	if err != nil || strings.TrimSpace(string(raw)) != wantSig {
		return pinnedRepoOverlay{}, false
	}
	leasePath, err := createRepoOverlayLease(refDir, overlayName)
	if err != nil {
		return pinnedRepoOverlay{}, false
	}
	return pinnedRepoOverlay{dir: targetDir, leaseFile: leasePath}, true
}

func releaseRepoOverlayPin(workRoot string, pin pinnedRepoOverlay, maxRetained int) {
	if pin.leaseFile != "" {
		_ = os.Remove(pin.leaseFile)
	}
	if workRoot == "" {
		return
	}
	reviewWorkspaceMu.Lock()
	trashDirs := stageRepoOverlayTrashLocked(workRoot, "", "", maxRetained)
	reviewWorkspaceMu.Unlock()
	for _, trashPath := range trashDirs {
		workerskills.RemoveReadOnlyTree(trashPath)
	}
}

type completedOverlayCandidate struct {
	path      string
	parentDir string
	modTime   time.Time
}

func stageRepoOverlayTrashLocked(workRoot, activeRefDir, activeOverlayName string, maxRetained int) []string {
	if workRoot == "" {
		return nil
	}
	reviewEntries, err := os.ReadDir(workRoot)
	if err != nil {
		return nil
	}
	now := time.Now()
	cleanActiveRef := ""
	if activeRefDir != "" {
		cleanActiveRef = filepath.Clean(activeRefDir)
	}
	var (
		toRemove       []string
		candidates     []completedOverlayCandidate
		protectedCount int
	)

	for _, revEntry := range reviewEntries {
		if !revEntry.IsDir() {
			continue
		}
		reviewDir := filepath.Join(workRoot, revEntry.Name())
		items, readErr := os.ReadDir(reviewDir)
		if readErr != nil {
			continue
		}
		for _, it := range items {
			name := it.Name()
			entryPath := filepath.Join(reviewDir, name)
			if strings.HasPrefix(name, repoTmpPrefix) || strings.HasPrefix(name, repoTrashPrefix) {
				if info, statErr := it.Info(); statErr == nil && now.Sub(info.ModTime()) > repoTmpOrphanAge {
					toRemove = append(toRemove, entryPath)
				}
				continue
			}
			if !it.IsDir() || !strings.HasPrefix(name, "rev-") {
				continue
			}
			revItems, revErr := os.ReadDir(entryPath)
			if revErr != nil {
				continue
			}
			leased := make(map[string]struct{})
			for _, ri := range revItems {
				overlayName, ok := parseRepoOverlayLeaseName(ri.Name())
				if !ok {
					continue
				}
				leasePath := filepath.Join(entryPath, ri.Name())
				if info, statErr := ri.Info(); statErr == nil && now.Sub(info.ModTime()) > repoOverlayLeaseMaxAge {
					_ = os.Remove(leasePath)
					continue
				}
				leased[overlayName] = struct{}{}
			}
			isActiveRef := cleanActiveRef != "" && filepath.Clean(entryPath) == cleanActiveRef
			for _, ri := range revItems {
				name := ri.Name()
				if strings.HasPrefix(name, repoTrashPrefix) {
					if info, statErr := ri.Info(); statErr == nil && now.Sub(info.ModTime()) > repoTmpOrphanAge {
						toRemove = append(toRemove, filepath.Join(entryPath, name))
					}
					continue
				}
				if !ri.IsDir() || !strings.HasPrefix(name, repoOverlayDirName+"-") {
					continue
				}
				overlayPath := filepath.Join(entryPath, name)
				if isActiveRef && name == activeOverlayName {
					protectedCount++
					continue
				}
				if _, isLeased := leased[name]; isLeased {
					protectedCount++
					continue
				}
				if isActiveRef {
					// Rename inside the same rev-* directory so moving a 0500 overlay never updates "..".
					trashPath := filepath.Join(entryPath, repoTrashPrefix+rand.Text())
					if mvErr := os.Rename(overlayPath, trashPath); mvErr == nil {
						toRemove = append(toRemove, trashPath)
					}
					continue
				}
				markerInfo, statErr := os.Stat(filepath.Join(overlayPath, repoOverlayCompleteMarker))
				if statErr != nil {
					continue
				}
				candidates = append(candidates, completedOverlayCandidate{
					path:      overlayPath,
					parentDir: entryPath,
					modTime:   markerInfo.ModTime(),
				})
			}
		}
	}

	slices.SortFunc(candidates, func(a, b completedOverlayCandidate) int {
		return b.modTime.Compare(a.modTime)
	})
	allowUnleased := max(0, maxRetained-protectedCount)
	for i := allowUnleased; i < len(candidates); i++ {
		trashPath := filepath.Join(candidates[i].parentDir, repoTrashPrefix+rand.Text())
		if mvErr := os.Rename(candidates[i].path, trashPath); mvErr == nil {
			toRemove = append(toRemove, trashPath)
		}
	}
	return toRemove
}

func materializeGitHubRepoOverlay(
	ctx context.Context,
	cfg repoFetchConfig,
	workRoot string,
	stableReviewDir string,
	refDir string,
	detail *store.ReviewDetail,
) pinnedRepoOverlay {
	if detail == nil || cfg.gitBin == "" {
		return pinnedRepoOverlay{}
	}
	owner, repo, ok := parseGitHubRepoFullName(detail.Review.RepoFullName)
	baseSHA := strings.ToLower(strings.TrimSpace(detail.Revision.BaseSHA))
	if !ok || !isValidGitCommitSHA(baseSHA) {
		return pinnedRepoOverlay{}
	}

	wantSig := computeRepoOverlaySignature(detail.Review.RepoFullName, baseSHA, detail.Revision.Revision, detail.Files)
	overlayName := repoOverlayDirName + "-" + wantSig[:12]
	targetDir := filepath.Join(refDir, overlayName)
	markerPath := filepath.Join(targetDir, repoOverlayCompleteMarker)
	if pin, hit := tryPinCachedRepoOverlay(refDir, overlayName, wantSig); hit {
		return pin
	}

	tmpDir, err := os.MkdirTemp(stableReviewDir, repoTmpPrefix+"*")
	if err != nil {
		slog.Warn("github base_sha overlay temp dir failed; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "error", err)
		return pinnedRepoOverlay{}
	}
	cleanupTmp := true
	defer func() {
		if cleanupTmp {
			workerskills.RemoveReadOnlyTree(tmpDir)
		}
	}()

	if err := fetchBaseCommitToDir(ctx, cfg, tmpDir, owner, repo, baseSHA); err != nil {
		slog.Warn("github base_sha overlay unavailable; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "base_sha", baseSHA,
			"error", secrets.FormatRedactedError(err, "", secrets.DefaultErrorExcerptRunes))
		return pinnedRepoOverlay{}
	}
	if err := applyReviewOverlay(tmpDir, detail.Files); err != nil {
		slog.Warn("github base_sha overlay apply failed; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "base_sha", baseSHA, "error", err)
		return pinnedRepoOverlay{}
	}
	if err := safefs.WriteUnderRoot(tmpDir, repoOverlayCompleteMarker, []byte(wantSig+"\n"), 0o400); err != nil {
		slog.Warn("github base_sha overlay marker failed; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "error", err)
		return pinnedRepoOverlay{}
	}
	// Lock files (0400) and nested directories (0500) before rename; keep the staging root writable until
	// after os.Rename because macOS rejects moving a 0500 directory across parent directories.
	if err := lockRepoTreeReadOnly(tmpDir, false); err != nil {
		slog.Warn("github base_sha overlay permission lock failed; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "error", err)
		return pinnedRepoOverlay{}
	}

	var (
		leasePath string
		commitErr error
		trashDirs []string
	)
	reviewWorkspaceMu.Lock()
	if err := os.MkdirAll(refDir, 0o700); err != nil {
		commitErr = err
	} else if lp, leaseErr := createRepoOverlayLease(refDir, overlayName); leaseErr != nil {
		commitErr = leaseErr
	} else {
		if raw, readErr := os.ReadFile(markerPath); readErr == nil && strings.TrimSpace(string(raw)) == wantSig {
			reviewWorkspaceMu.Unlock()
			return pinnedRepoOverlay{dir: targetDir, leaseFile: lp}
		}
		var movedExisting string
		if _, statErr := os.Stat(targetDir); statErr == nil {
			trashPath := filepath.Join(refDir, repoTrashPrefix+rand.Text())
			if mvErr := os.Rename(targetDir, trashPath); mvErr == nil {
				movedExisting = trashPath
			}
		}
		if mvErr := os.Rename(tmpDir, targetDir); mvErr != nil {
			commitErr = mvErr
			_ = os.Remove(lp)
			if movedExisting != "" {
				_ = os.Rename(movedExisting, targetDir)
			}
		} else {
			cleanupTmp = false
			if runtime.GOOS != "windows" {
				if chmodErr := os.Chmod(targetDir, 0o500); chmodErr != nil { //nolint:gosec // read-only directory requires 0500 (traverse bit, no write bit).
					commitErr = chmodErr
					_ = os.Remove(lp)
					failedPath := filepath.Join(refDir, repoTrashPrefix+rand.Text())
					if mvErr := os.Rename(targetDir, failedPath); mvErr == nil {
						trashDirs = append(trashDirs, failedPath)
					}
					if movedExisting != "" {
						_ = os.Rename(movedExisting, targetDir)
					}
				} else {
					leasePath = lp
					if movedExisting != "" {
						trashDirs = append(trashDirs, movedExisting)
					}
				}
			} else {
				leasePath = lp
				if movedExisting != "" {
					trashDirs = append(trashDirs, movedExisting)
				}
			}
		}
	}
	if leasePath != "" {
		trashDirs = append(trashDirs, stageRepoOverlayTrashLocked(workRoot, refDir, overlayName, cfg.retentionLimit())...)
	} else {
		trashDirs = append(trashDirs, stageRepoOverlayTrashLocked(workRoot, "", "", cfg.retentionLimit())...)
	}
	reviewWorkspaceMu.Unlock()

	for _, trashPath := range trashDirs {
		workerskills.RemoveReadOnlyTree(trashPath)
	}
	if leasePath == "" {
		slog.Warn("github base_sha overlay commit failed; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "error", commitErr)
		return pinnedRepoOverlay{}
	}
	return pinnedRepoOverlay{dir: targetDir, leaseFile: leasePath}
}
