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
)

const (
	repoOverlayDirName        = "repo"
	repoOverlayCompleteMarker = ".krakozhia-overlay-complete"
	repoFetchTimeout          = 2 * time.Minute
	repoTmpPrefix             = ".repo-tmp-"
	repoTrashPrefix           = ".repo-trash-"
	repoTmpOrphanAge          = 5 * time.Minute
	defaultGitHubBaseURL      = "https://github.com"
)

type repoFetchConfig struct {
	gitBin            string
	token             string
	ownerTokens       map[string]string
	repoBaseURL       string
	allowFileProtocol bool
}

func (c repoFetchConfig) tokenForOwner(owner string) string {
	return cmp.Or(c.ownerTokens[strings.ToLower(strings.TrimSpace(owner))], c.token)
}

func isValidRepoSegment(seg string) bool {
	if seg == "" || seg == "." || seg == ".." || strings.HasPrefix(seg, "-") {
		return false
	}
	for i := range len(seg) {
		ch := seg[i]
		isValid := (ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') ||
			(ch >= '0' && ch <= '9') || ch == '.' || ch == '_' || ch == '-'
		if !isValid {
			return false
		}
	}
	return true
}

func parseGitHubRepoFullName(raw string) (owner, repo string, ok bool) {
	trimmed := strings.TrimSpace(raw)
	trimmed = strings.TrimSuffix(trimmed, ".git")
	o, r, found := strings.Cut(trimmed, "/")
	if !found || strings.Contains(r, "/") {
		return "", "", false
	}
	if !isValidRepoSegment(o) || !isValidRepoSegment(r) {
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

	removeReadOnlyTree(filepath.Join(dstDir, ".git"))
	return nil
}

func applyReviewOverlay(repoDir string, files []store.ReviewFile) error {
	root, err := os.OpenRoot(repoDir)
	if err != nil {
		return err
	}
	defer func() { _ = root.Close() }()

	removeIfPresent := func(relPath string) error {
		clean, cleanErr := store.ValidateRelativePath(relPath)
		if cleanErr != nil {
			return cleanErr
		}
		osRel := filepath.FromSlash(clean)
		_ = root.Chmod(osRel, 0o600)
		if err := root.Remove(osRel); err != nil && !errors.Is(err, os.ErrNotExist) {
			return err
		}
		return nil
	}

	for i := range files {
		f := &files[i]
		cleanPath, cleanErr := store.ValidateRelativePath(f.Path)
		if cleanErr != nil {
			return cleanErr
		}
		if f.ChangeType == store.FileChangeRenamed && strings.TrimSpace(f.OldPath) != "" {
			if err := removeIfPresent(f.OldPath); err != nil {
				return fmt.Errorf("remove renamed old path %q: %w", f.OldPath, err)
			}
		}
		if f.ChangeType == store.FileChangeDeleted || strings.TrimSpace(f.OmittedReason) != "" {
			if err := removeIfPresent(cleanPath); err != nil {
				return fmt.Errorf("remove overlaid path %q: %w", cleanPath, err)
			}
			continue
		}
		// Ensure existing read-only files from base checkout can be replaced atomically on all platforms.
		if err := removeIfPresent(cleanPath); err != nil {
			return fmt.Errorf("prepare overlay path %q: %w", cleanPath, err)
		}
		if err := safefs.WriteUnderRoot(repoDir, cleanPath, []byte(f.AfterContent), 0o400); err != nil {
			return fmt.Errorf("write overlay file %q: %w", cleanPath, err)
		}
	}

	setRepoFilesReadOnly(root, ".")
	return nil
}

func setRepoFilesReadOnly(root *os.Root, rel string) {
	entries, err := fs.ReadDir(root.FS(), rel)
	if err != nil {
		return
	}
	for _, d := range entries {
		if d.Type()&os.ModeSymlink != 0 {
			continue
		}
		childSlash := path.Join(rel, d.Name())
		if d.IsDir() {
			setRepoFilesReadOnly(root, childSlash)
			continue
		}
		_ = root.Chmod(filepath.FromSlash(childSlash), 0o400)
	}
}

func stageOldRepoTempDirsLocked(stableReviewDir string) []string {
	items, err := os.ReadDir(stableReviewDir)
	if err != nil {
		return nil
	}
	now := time.Now()
	var toRemove []string
	for _, it := range items {
		name := it.Name()
		if !strings.HasPrefix(name, repoTmpPrefix) && !strings.HasPrefix(name, repoTrashPrefix) {
			continue
		}
		if info, statErr := it.Info(); statErr == nil && now.Sub(info.ModTime()) > repoTmpOrphanAge {
			toRemove = append(toRemove, filepath.Join(stableReviewDir, name))
		}
	}
	return toRemove
}

func materializeGitHubRepoOverlay(
	ctx context.Context,
	cfg repoFetchConfig,
	stableReviewDir string,
	refDir string,
	detail *store.ReviewDetail,
) string {
	if detail == nil || cfg.gitBin == "" {
		return ""
	}
	owner, repo, ok := parseGitHubRepoFullName(detail.Review.RepoFullName)
	baseSHA := strings.ToLower(strings.TrimSpace(detail.Revision.BaseSHA))
	if !ok || !isValidGitCommitSHA(baseSHA) {
		return ""
	}

	wantSig := computeRepoOverlaySignature(detail.Review.RepoFullName, baseSHA, detail.Revision.Revision, detail.Files)
	targetDir := filepath.Join(refDir, repoOverlayDirName+"-"+wantSig[:12])
	markerPath := filepath.Join(targetDir, repoOverlayCompleteMarker)
	if raw, err := os.ReadFile(markerPath); err == nil && strings.TrimSpace(string(raw)) == wantSig {
		return targetDir
	}

	tmpDir, err := os.MkdirTemp(stableReviewDir, repoTmpPrefix+"*")
	if err != nil {
		slog.Warn("github base_sha overlay temp dir failed; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "error", err)
		return ""
	}
	cleanupTmp := true
	defer func() {
		if cleanupTmp {
			removeReadOnlyTree(tmpDir)
		}
	}()

	if err := fetchBaseCommitToDir(ctx, cfg, tmpDir, owner, repo, baseSHA); err != nil {
		slog.Warn("github base_sha overlay unavailable; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "base_sha", baseSHA,
			"error", secrets.FormatRedactedError(err, "", secrets.DefaultErrorExcerptRunes))
		return ""
	}
	if err := applyReviewOverlay(tmpDir, detail.Files); err != nil {
		slog.Warn("github base_sha overlay apply failed; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "base_sha", baseSHA, "error", err)
		return ""
	}
	if err := safefs.WriteUnderRoot(tmpDir, repoOverlayCompleteMarker, []byte(wantSig+"\n"), 0o400); err != nil {
		slog.Warn("github base_sha overlay marker failed; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName, "error", err)
		return ""
	}

	var trashDirs []string
	reviewWorkspaceMu.Lock()
	if err := os.MkdirAll(refDir, 0o700); err == nil {
		if raw, readErr := os.ReadFile(markerPath); readErr == nil && strings.TrimSpace(string(raw)) == wantSig {
			reviewWorkspaceMu.Unlock()
			return targetDir
		}
		var movedExisting string
		if _, statErr := os.Stat(targetDir); statErr == nil {
			trashPath := filepath.Join(stableReviewDir, repoTrashPrefix+rand.Text())
			if mvErr := os.Rename(targetDir, trashPath); mvErr == nil {
				movedExisting = trashPath
			}
		}
		if mvErr := os.Rename(tmpDir, targetDir); mvErr == nil {
			cleanupTmp = false
			if movedExisting != "" {
				trashDirs = append(trashDirs, movedExisting)
			}
		} else if movedExisting != "" {
			_ = os.Rename(movedExisting, targetDir)
		}
	}
	trashDirs = append(trashDirs, stageOldRepoTempDirsLocked(stableReviewDir)...)
	reviewWorkspaceMu.Unlock()

	for _, trashPath := range trashDirs {
		removeReadOnlyTree(trashPath)
	}
	if cleanupTmp {
		slog.Warn("github base_sha overlay commit failed; falling back to snapshot-only mode",
			"review_id", detail.Review.ID, "repo_full_name", detail.Review.RepoFullName)
		return ""
	}
	return targetDir
}
