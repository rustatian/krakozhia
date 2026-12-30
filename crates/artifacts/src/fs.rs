//! Safe relative path validation and private atomic filesystem helpers.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use uuid::Uuid;

use crate::error::ArtifactError;

/// Validates and normalizes a repository- or skill-relative POSIX path.
pub fn validate_relative_path(raw: &str) -> Result<String, ArtifactError> {
    if raw.contains('\0') {
        return Err(ArtifactError::InvalidPath(
            "relative path must not contain NUL bytes".to_string(),
        ));
    }
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(ArtifactError::InvalidPath(
            "relative path is required".to_string(),
        ));
    }
    if trimmed.starts_with('/') {
        return Err(ArtifactError::InvalidPath(format!(
            "absolute path {raw:?} is not allowed"
        )));
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ArtifactError::InvalidPath(format!(
            "drive-prefixed path {raw:?} is not allowed"
        )));
    }

    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(ArtifactError::InvalidPath(format!(
                "invalid path segment in {raw:?}"
            )));
        }
    }
    Ok(trimmed.to_string())
}

/// Resolves `rel_path` strictly inside `root`, rejecting traversal and symlink escapes.
pub(crate) fn contained_target(root: &Path, rel_path: &str) -> Result<PathBuf, ArtifactError> {
    let clean = validate_relative_path(rel_path)?;
    let abs_root = absolutize(root)?;
    let mut current = abs_root.clone();
    for seg in clean.split('/') {
        current.push(seg);
        if let Ok(meta) = fs::symlink_metadata(&current)
            && meta.file_type().is_symlink()
        {
            return Err(ArtifactError::InvalidPath(format!(
                "path {rel_path:?} traverses a symlink"
            )));
        }
    }
    if !current.starts_with(&abs_root) || current == abs_root {
        return Err(ArtifactError::InvalidPath(format!(
            "path {rel_path:?} escapes root directory"
        )));
    }
    Ok(current)
}

pub(crate) fn absolutize(path: &Path) -> io::Result<PathBuf> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    Ok(normalized)
}

/// Creates `dir` and missing parents with mode `0700` on Unix without changing existing dirs.
pub fn create_dir_all_private(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// Writes `data` atomically to `target` with `mode`.
pub fn write_file_atomic(
    target: &Path,
    data: &[u8],
    mode: u32,
    replace_read_only: bool,
) -> io::Result<()> {
    write_file_via_temp(target, data, mode, replace_read_only, true)
}

/// Writes `data` to disposable cache file `target` with `mode` without per-file `fsync`.
pub(crate) fn write_file_unsynced(
    target: &Path,
    data: &[u8],
    mode: u32,
    is_new: bool,
) -> io::Result<()> {
    if is_new {
        let mut file = create_new_file_with_mode(target, mode)?;
        if let Err(err) = file.write_all(data) {
            drop(file);
            let _ = set_mode(target, 0o600);
            let _ = fs::remove_file(target);
            return Err(err);
        }
        return Ok(());
    }
    write_file_via_temp(target, data, mode, true, false)
}

fn write_file_via_temp(
    target: &Path,
    data: &[u8],
    mode: u32,
    replace_read_only: bool,
    sync: bool,
) -> io::Result<()> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "target path has no parent dir")
    })?;
    let tmp_path = parent.join(format!(".krakozhia-tmp-{}", Uuid::new_v4().simple()));
    let create_mode = if sync { 0o600 } else { mode };
    let write_res = (|| -> io::Result<()> {
        let mut file = create_new_file_with_mode(&tmp_path, create_mode)?;
        file.write_all(data)?;
        if sync {
            file.sync_all()?;
        }
        drop(file);
        if create_mode != mode {
            set_mode(&tmp_path, mode)?;
        }
        if let Err(err) = fs::rename(&tmp_path, target) {
            if !replace_read_only {
                return Err(err);
            }
            let _ = set_mode(target, 0o600);
            let _ = fs::remove_file(target);
            fs::rename(&tmp_path, target)?;
        }
        Ok(())
    })();
    if write_res.is_err() {
        let _ = set_mode(&tmp_path, 0o600);
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

/// Fast extraction writer for fresh directories that avoids per-file fsync and temp renames.
pub(crate) struct FastExtractor {
    abs_root: PathBuf,
    created_dirs: HashSet<PathBuf>,
}

impl FastExtractor {
    /// Resolves `root` once and prepares a cached directory tracker for extraction.
    pub(crate) fn new(root: &Path) -> Result<Self, ArtifactError> {
        create_dir_all_private(root)?;
        let abs_root = absolutize(root)?;
        let mut created_dirs = HashSet::new();
        created_dirs.insert(abs_root.clone());
        Ok(Self {
            abs_root,
            created_dirs,
        })
    }

    /// Writes `data` directly to an already-validated relative path inside `abs_root` with `mode`.
    pub(crate) fn write_new_validated(
        &mut self,
        clean_rel_path: &str,
        data: &[u8],
        mode: u32,
    ) -> Result<(), ArtifactError> {
        let target = self.abs_root.join(clean_rel_path);
        if let Some(parent) = target.parent()
            && !self.created_dirs.contains(parent)
        {
            self.ensure_parent_dir(parent, clean_rel_path)?;
        }
        let mut file = match create_new_file_with_mode(&target, mode) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = fs::symlink_metadata(&target)
                    && meta.file_type().is_symlink()
                {
                    return Err(ArtifactError::InvalidPath(format!(
                        "path {clean_rel_path:?} traverses a symlink"
                    )));
                }
                return Err(err.into());
            }
            Err(err) => return Err(err.into()),
        };
        file.write_all(data)?;
        Ok(())
    }

    fn ensure_parent_dir(&mut self, parent: &Path, rel_path: &str) -> Result<(), ArtifactError> {
        let rel_parent = parent.strip_prefix(&self.abs_root).map_err(|_| {
            ArtifactError::InvalidPath(format!("path {rel_path:?} escapes root directory"))
        })?;
        let mut current = self.abs_root.clone();
        for comp in rel_parent.components() {
            current.push(comp);
            if self.created_dirs.contains(&current) {
                continue;
            }
            match fs::symlink_metadata(&current) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                        return Err(ArtifactError::InvalidPath(format!(
                            "path {rel_path:?} traverses a non-directory or symlink"
                        )));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    create_dir_private(&current)?;
                }
                Err(err) => return Err(err.into()),
            }
            self.created_dirs.insert(current.clone());
        }
        Ok(())
    }
}

fn create_dir_private(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(dir)
    }
}

fn create_new_file_with_mode(path: &Path, mode: u32) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode).custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// Writes `data` atomically to `rel_path` strictly inside `root` with `mode`.
pub fn write_under_root(
    root: &Path,
    rel_path: &str,
    data: &[u8],
    mode: u32,
) -> Result<(), ArtifactError> {
    let target = contained_target(root, rel_path)?;
    if let Some(parent) = target.parent() {
        create_dir_all_private(parent)?;
    }
    write_file_atomic(&target, data, mode, true)?;
    Ok(())
}

/// Removes `dir`, restoring directory write permissions without following symlinks on `PermissionDenied`.
pub fn remove_read_only_tree(dir: &Path) {
    match fs::remove_dir_all(dir) {
        Ok(()) => return,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {}
        Err(_) => return,
    }
    if let Ok(meta) = fs::symlink_metadata(dir)
        && meta.file_type().is_dir()
    {
        let _ = set_mode(dir, 0o700);
        chmod_tree_writable(dir);
    }
    let _ = fs::remove_dir_all(dir);
}

fn chmod_tree_writable(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            let _ = set_mode(&path, 0o700);
            chmod_tree_writable(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn validate_relative_path_rejects_unsafe_inputs_and_normalizes_slashes() {
        assert_eq!(validate_relative_path("a\\b\\c.rs").unwrap(), "a/b/c.rs");
        for bad in [
            "",
            "   ",
            "/abs/path",
            "C:\\Windows\\System32",
            "a/../b",
            "a/./b",
            "a//b",
            "a\0b",
        ] {
            assert!(
                matches!(
                    validate_relative_path(bad),
                    Err(ArtifactError::InvalidPath(_))
                ),
                "expected InvalidPath for {bad:?}"
            );
        }
    }

    #[test]
    fn contained_target_and_remove_tree_do_not_follow_symlinks() {
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("keep.txt");
        fs::write(&secret, b"keep").unwrap();
        symlink(&secret, tmp.path().join("link.txt")).unwrap();
        symlink(outside.path(), tmp.path().join("linkdir")).unwrap();

        assert!(matches!(
            contained_target(tmp.path(), "link.txt"),
            Err(ArtifactError::InvalidPath(_))
        ));
        assert!(matches!(
            contained_target(tmp.path(), "linkdir/keep.txt"),
            Err(ArtifactError::InvalidPath(_))
        ));
        let mut extractor = FastExtractor::new(tmp.path()).unwrap();
        assert!(matches!(
            extractor.write_new_validated("link.txt", b"overwrite", 0o400),
            Err(ArtifactError::InvalidPath(_))
        ));

        let tree = tmp.path().join("ro-tree");
        create_dir_all_private(&tree).unwrap();
        assert_eq!(
            fs::metadata(&tree).unwrap().permissions().mode() & 0o777,
            0o700
        );
        write_file_atomic(&tree.join("f.txt"), b"v1", 0o400, true).unwrap();
        symlink(outside.path(), tree.join("ext-link")).unwrap();
        set_mode(&tree, 0o500).unwrap();

        remove_read_only_tree(&tree);
        assert!(!tree.exists());
        assert_eq!(fs::read(&secret).unwrap(), b"keep");
    }

    #[test]
    fn create_dir_all_private_keeps_existing_mode_and_atomic_write_handles_ro() {
        let tmp = TempDir::new().unwrap();
        let existing = tmp.path().join("existing");
        fs::create_dir(&existing).unwrap();
        set_mode(&existing, 0o755).unwrap();
        create_dir_all_private(&existing).unwrap();
        assert_eq!(
            fs::metadata(&existing).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let target = existing.join("data.txt");
        write_file_atomic(&target, b"one", 0o400, false).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"one");
        write_file_atomic(&target, b"two", 0o400, true).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"two");

        let unsynced = existing.join("unsynced.txt");
        write_file_unsynced(&unsynced, b"first", 0o400, true).unwrap();
        assert_eq!(fs::read(&unsynced).unwrap(), b"first");
        write_file_unsynced(&unsynced, b"second", 0o600, false).unwrap();
        assert_eq!(fs::read(&unsynced).unwrap(), b"second");
        assert_eq!(
            fs::metadata(&unsynced).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
