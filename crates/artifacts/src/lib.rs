//! RustFS (S3-compatible) artifact storage, typed keys, and safe `tar.zst` archive codecs.

pub mod archive;
pub mod error;
pub mod fs;
pub mod keys;
pub mod store;

pub use archive::{
    ArchiveLimits, MAX_SNAPSHOT_SOURCE_BYTES, PackedSkillBundle, extract_skill_tar_zst,
    extract_skill_tar_zst_async, extract_snapshot_tar_zst, extract_snapshot_tar_zst_async,
    pack_revision_files_tar_zst, pack_revision_files_tar_zst_async, pack_skill_bundle_tar_zst,
    pack_skill_bundle_tar_zst_async, pack_skill_tar_zst, pack_skill_tar_zst_async,
    unpack_revision_files, unpack_revision_files_async, unpack_skill_files,
};
pub use error::ArtifactError;
pub use fs::{
    contained_target, create_dir_all_private, remove_read_only_file, remove_read_only_tree,
    set_mode, validate_relative_path, write_file_atomic, write_under_root,
};
pub use keys::ArtifactKey;
pub use store::{
    ArtifactStore, DEFAULT_S3_BUCKET, DEFAULT_S3_REGION, MAX_ARTIFACT_BYTES, S3Config,
};
