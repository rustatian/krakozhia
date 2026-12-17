// Package safefs provides atomic and root-contained filesystem writes.
package safefs

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/rustatian/krakozhia/internal/store"
)

// ContainedTarget resolves relPath inside rootDir and rejects paths that escape rootDir.
func ContainedTarget(rootDir, relPath string) (string, error) {
	cleanRel, err := store.ValidateRelativePath(relPath)
	if err != nil {
		return "", err
	}
	absRoot, err := filepath.Abs(rootDir)
	if err != nil {
		return "", err
	}
	target := filepath.Join(absRoot, filepath.FromSlash(cleanRel))
	if err := EnsureContainedDir(absRoot, target); err != nil {
		return "", fmt.Errorf("path %q escapes workspace root: %w", relPath, err)
	}
	return target, nil
}

// EnsureContainedDir reports an error when dir is equal to or outside rootDir.
func EnsureContainedDir(rootDir, dir string) error {
	absRoot, err := filepath.Abs(rootDir)
	if err != nil {
		return err
	}
	absDir, err := filepath.Abs(dir)
	if err != nil {
		return err
	}
	rel, err := filepath.Rel(absRoot, absDir)
	if err != nil || rel == "." || strings.HasPrefix(rel, "..") || filepath.IsAbs(rel) {
		return fmt.Errorf("directory %q escapes root", dir)
	}
	return nil
}

// WriteUnderRoot writes data atomically to relPath inside rootDir with the given file mode.
func WriteUnderRoot(rootDir, relPath string, data []byte, mode os.FileMode) error {
	target, err := ContainedTarget(rootDir, relPath)
	if err != nil {
		return err
	}
	dir := filepath.Dir(target)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(dir, ".tmp-*")
	if err != nil {
		return err
	}
	tmpName := tmp.Name()
	cleanup := true
	defer func() {
		if cleanup {
			_ = os.Chmod(tmpName, 0o600)
			_ = os.Remove(tmpName)
		}
	}()
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Chmod(mode); err != nil {
		_ = tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	if err := os.Rename(tmpName, target); err != nil {
		// Windows cannot rename over an existing read-only file.
		_ = os.Chmod(target, 0o600)
		_ = os.Remove(target)
		if retryErr := os.Rename(tmpName, target); retryErr != nil {
			return retryErr
		}
	}
	cleanup = false
	return nil
}

// WriteFileAtomicFollowSymlink writes data atomically to path, resolving a symlink target first.
func WriteFileAtomicFollowSymlink(path string, data []byte, perm os.FileMode) error {
	target := path
	if info, err := os.Lstat(path); err == nil && info.Mode()&os.ModeSymlink != 0 {
		resolved, err := filepath.EvalSymlinks(path)
		switch {
		case err == nil:
			target = resolved
		case errors.Is(err, os.ErrNotExist):
			dest, rErr := os.Readlink(path)
			if rErr != nil {
				return rErr
			}
			if !filepath.IsAbs(dest) {
				dest = filepath.Join(filepath.Dir(path), dest)
			}
			target = dest
		default:
			return err
		}
	}
	dir := filepath.Dir(target)
	if err := os.MkdirAll(dir, 0o750); err != nil {
		return err
	}
	return WriteFileAtomic(target, data, perm)
}

// WriteFileAtomic writes data to a temporary file in target's directory and renames it into place.
func WriteFileAtomic(target string, data []byte, perm os.FileMode) error {
	dir := filepath.Dir(target)
	tmp, err := os.CreateTemp(dir, ".krakozhia-tmp-*")
	if err != nil {
		return err
	}
	tmpPath := tmp.Name()
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return err
	}
	if err := tmp.Chmod(perm); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return err
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	if err := os.Rename(tmpPath, target); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	return nil
}
