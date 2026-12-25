//! RustFS (S3-compatible) artifact storage, typed keys, and safe `tar.zst` archive codecs.

pub mod archive;
pub mod error;
pub mod fs;
pub mod keys;
pub mod store;

pub use archive::{
    MAX_SNAPSHOT_ENTRIES, MAX_SNAPSHOT_FILE_BYTES, MAX_SNAPSHOT_METADATA_BYTES,
    MAX_SNAPSHOT_TOTAL_BYTES, RepoSnapshotInput, SkillBundleInput, SnapshotFileEntry,
    extract_repo_snapshot, extract_repo_snapshot_async, extract_skills_bundle,
    extract_skills_bundle_async, pack_repo_snapshot_tar_zst, pack_repo_snapshot_tar_zst_async,
    pack_skills_bundle_tar_zst, pack_skills_bundle_tar_zst_async,
};
pub use error::ArtifactError;
pub use fs::{
    create_dir_all_private, remove_read_only_file, remove_read_only_tree, validate_relative_path,
    write_file_atomic, write_under_root,
};
pub use keys::ArtifactKey;
pub use store::{ArtifactStore, S3Config};
