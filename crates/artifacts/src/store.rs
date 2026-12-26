//! RustFS (S3-compatible) client wrapper built on `object_store`.

use std::fmt;
use std::fs;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::StreamExt as _;
use object_store::aws::AmazonS3Builder;
use object_store::memory::InMemory;
use object_store::{ObjectStore, ObjectStoreExt as _, PutMode, PutOptions, PutPayload};

use crate::error::ArtifactError;
use crate::keys::ArtifactKey;

/// Default RustFS bucket name for Krakozhia artifacts.
pub const DEFAULT_S3_BUCKET: &str = "krakozhia";
/// Default S3 signing region for RustFS requests.
pub const DEFAULT_S3_REGION: &str = "us-east-1";
/// Maximum raw compressed or uncompressed object size buffered into memory (128 MiB).
pub const MAX_ARTIFACT_BYTES: usize = 128 * 1024 * 1024;

/// Configuration required to connect to RustFS over the S3 API.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Config {
    /// S3 endpoint URL (for example `http://rustfs.krakozhia.svc.cluster.local:9000`).
    pub endpoint: String,
    /// Bucket name.
    pub bucket: String,
    /// Signing region.
    pub region: String,
    /// Access key ID.
    pub access_key: String,
    /// Secret access key.
    pub secret_key: String,
}

impl fmt::Debug for S3Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("access_key", &"<redacted>")
            .field("secret_key", &"<redacted>")
            .finish()
    }
}

impl S3Config {
    /// Reads S3 configuration from `KRAKOZHIA_S3_*` environment variables and optional `*_FILE` paths.
    pub fn from_env() -> Result<Self, ArtifactError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Reads S3 configuration using a custom lookup callback for deterministic tests.
    pub fn from_lookup<F>(mut lookup: F) -> Result<Self, ArtifactError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let endpoint = non_empty(lookup("KRAKOZHIA_S3_ENDPOINT")).ok_or_else(|| {
            ArtifactError::Config("KRAKOZHIA_S3_ENDPOINT is required".to_string())
        })?;
        if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
            return Err(ArtifactError::Config(
                "KRAKOZHIA_S3_ENDPOINT must start with http:// or https://".to_string(),
            ));
        }
        let bucket = non_empty(lookup("KRAKOZHIA_S3_BUCKET"))
            .unwrap_or_else(|| DEFAULT_S3_BUCKET.to_string());
        let region = non_empty(lookup("KRAKOZHIA_S3_REGION"))
            .unwrap_or_else(|| DEFAULT_S3_REGION.to_string());
        let access_key = resolve_secret(
            &mut lookup,
            "KRAKOZHIA_S3_ACCESS_KEY",
            "KRAKOZHIA_S3_ACCESS_KEY_FILE",
        )?;
        let secret_key = resolve_secret(
            &mut lookup,
            "KRAKOZHIA_S3_SECRET_KEY",
            "KRAKOZHIA_S3_SECRET_KEY_FILE",
        )?;
        Ok(Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            bucket,
            region,
            access_key,
            secret_key,
        })
    }
}

fn resolve_secret<F>(lookup: &mut F, env_var: &str, file_var: &str) -> Result<String, ArtifactError>
where
    F: FnMut(&str) -> Option<String>,
{
    if let Some(value) = non_empty(lookup(env_var)) {
        return Ok(value);
    }
    let Some(path) = non_empty(lookup(file_var)) else {
        return Err(ArtifactError::Config(format!(
            "{env_var} or {file_var} is required"
        )));
    };
    let raw = fs::read_to_string(&path).map_err(|err| {
        ArtifactError::Config(format!("failed to read {file_var} ({path}): {err}"))
    })?;
    non_empty(Some(raw))
        .ok_or_else(|| ArtifactError::Config(format!("{file_var} ({path}) is empty")))
}

/// Shared handle to the RustFS artifact bucket.
#[derive(Clone)]
pub struct ArtifactStore {
    inner: Arc<dyn ObjectStore>,
}

impl fmt::Debug for ArtifactStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArtifactStore").finish_non_exhaustive()
    }
}

impl ArtifactStore {
    /// Connects to a RustFS or S3-compatible endpoint using path-style requests.
    pub fn from_s3(cfg: &S3Config) -> Result<Self, ArtifactError> {
        let allow_http = cfg.endpoint.starts_with("http://");
        let store = AmazonS3Builder::new()
            .with_endpoint(&cfg.endpoint)
            .with_bucket_name(&cfg.bucket)
            .with_region(&cfg.region)
            .with_access_key_id(&cfg.access_key)
            .with_secret_access_key(&cfg.secret_key)
            .with_virtual_hosted_style_request(false)
            .with_allow_http(allow_http)
            .build()?;
        Ok(Self {
            inner: Arc::new(store),
        })
    }

    /// Creates an in-memory artifact store for unit and integration tests.
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(InMemory::new()),
        }
    }

    /// Uploads raw bytes to `key`, overwriting any existing value.
    pub async fn put_bytes(&self, key: &ArtifactKey, data: Bytes) -> Result<(), ArtifactError> {
        self.inner
            .put(&key.to_object_path(), PutPayload::from(data))
            .await?;
        Ok(())
    }

    /// Uploads raw bytes to `key` only when it does not already exist (`If-None-Match: *`).
    pub async fn put_bytes_create(
        &self,
        key: &ArtifactKey,
        data: Bytes,
    ) -> Result<(), ArtifactError> {
        self.inner
            .put_opts(
                &key.to_object_path(),
                PutPayload::from(data),
                PutOptions::from(PutMode::Create),
            )
            .await
            .map_err(|err| match err {
                object_store::Error::AlreadyExists { .. } => {
                    ArtifactError::AlreadyExists(key.to_string())
                }
                other => other.into(),
            })?;
        Ok(())
    }

    /// Deletes one object key, ignoring missing keys.
    pub async fn delete_key(&self, key: &ArtifactKey) -> Result<(), ArtifactError> {
        match self.inner.delete(&key.to_object_path()).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    /// Downloads raw bytes stored at `key`, enforcing [`MAX_ARTIFACT_BYTES`].
    pub async fn get_bytes(&self, key: &ArtifactKey) -> Result<Bytes, ArtifactError> {
        self.get_bytes_bounded(key, MAX_ARTIFACT_BYTES).await
    }

    /// Returns the object's ETag string, or `None` when the object does not exist.
    pub async fn head_etag(&self, key: &ArtifactKey) -> Result<Option<String>, ArtifactError> {
        match self.inner.head(&key.to_object_path()).await {
            Ok(meta) => Ok(meta.e_tag.or_else(|| Some(meta.last_modified.to_rfc3339()))),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Downloads raw bytes stored at `key`, failing when the payload exceeds `max_bytes`.
    async fn get_bytes_bounded(
        &self,
        key: &ArtifactKey,
        max_bytes: usize,
    ) -> Result<Bytes, ArtifactError> {
        let result = self
            .inner
            .get(&key.to_object_path())
            .await
            .map_err(|err| map_not_found(key, err))?;
        if u64::try_from(max_bytes).is_ok_and(|limit| result.meta.size > limit) {
            return Err(ArtifactError::ArchiveLimit(format!(
                "artifact {key} exceeded {max_bytes} bytes"
            )));
        }
        let reserve = usize::try_from(result.meta.size)
            .ok()
            .map(|size| size.min(max_bytes))
            .unwrap_or(0);
        let mut stream = result.into_stream();
        let mut buf = Vec::with_capacity(reserve);
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            let next_len = buf.len().saturating_add(chunk.len());
            if next_len > max_bytes {
                return Err(ArtifactError::ArchiveLimit(format!(
                    "artifact {key} exceeded {max_bytes} bytes"
                )));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(Bytes::from(buf))
    }
}

fn map_not_found(key: &ArtifactKey, err: object_store::Error) -> ArtifactError {
    match err {
        object_store::Error::NotFound { .. } => ArtifactError::NotFound(key.to_string()),
        other => other.into(),
    }
}

fn non_empty(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn s3_config_loads_env_or_files_and_redacts_secrets() {
        let vars = HashMap::from([
            (
                "KRAKOZHIA_S3_ENDPOINT",
                "http://rustfs.krakozhia.svc.cluster.local:9000/",
            ),
            ("KRAKOZHIA_S3_ACCESS_KEY", "ak-test-value"),
            ("KRAKOZHIA_S3_SECRET_KEY", "sk-test-value"),
        ]);
        let cfg = S3Config::from_lookup(|k| vars.get(k).map(|v| (*v).to_string())).unwrap();
        assert_eq!(
            cfg.endpoint,
            "http://rustfs.krakozhia.svc.cluster.local:9000"
        );
        assert_eq!(cfg.bucket, DEFAULT_S3_BUCKET);
        assert_eq!(cfg.region, DEFAULT_S3_REGION);

        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("ak-test-value"));
        assert!(!dbg.contains("sk-test-value"));
        assert!(dbg.contains("<redacted>"));

        let tmp = TempDir::new().unwrap();
        let ak_path = tmp.path().join("ak");
        let sk_path = tmp.path().join("sk");
        fs::write(&ak_path, "  file-ak \n").unwrap();
        fs::write(&sk_path, "file-sk\n").unwrap();
        let file_vars = HashMap::from([
            (
                "KRAKOZHIA_S3_ENDPOINT",
                "https://s3.lab.rustatian.me".to_string(),
            ),
            (
                "KRAKOZHIA_S3_ACCESS_KEY_FILE",
                ak_path.display().to_string(),
            ),
            (
                "KRAKOZHIA_S3_SECRET_KEY_FILE",
                sk_path.display().to_string(),
            ),
        ]);
        let from_files = S3Config::from_lookup(|k| file_vars.get(k).cloned()).unwrap();
        assert_eq!(from_files.access_key, "file-ak");
        assert_eq!(from_files.secret_key, "file-sk");

        fs::write(&sk_path, "   \n").unwrap();
        assert!(matches!(
            S3Config::from_lookup(|k| file_vars.get(k).cloned()),
            Err(ArtifactError::Config(_))
        ));
    }

    #[tokio::test]
    async fn head_etag_put_create_delete_and_bounded_get_work() {
        let store = ArtifactStore::in_memory();
        let rev_key = ArtifactKey::revision_snapshot_attempt("rev-1", 1, "attempt1").unwrap();
        let bundle_key = ArtifactKey::skills_bundle();

        assert_eq!(store.head_etag(&bundle_key).await.unwrap(), None);
        store
            .put_bytes_create(&rev_key, Bytes::from_static(b"0123456789"))
            .await
            .unwrap();
        assert!(matches!(
            store
                .put_bytes_create(&rev_key, Bytes::from_static(b"overwrite"))
                .await,
            Err(ArtifactError::AlreadyExists(_))
        ));
        store
            .put_bytes(&bundle_key, Bytes::from_static(b"bundle"))
            .await
            .unwrap();
        assert!(store.head_etag(&bundle_key).await.unwrap().is_some());

        let err = store.get_bytes_bounded(&rev_key, 5).await.unwrap_err();
        assert!(matches!(err, ArtifactError::ArchiveLimit(_)));

        store.delete_key(&rev_key).await.unwrap();
        assert!(matches!(
            store.get_bytes(&rev_key).await,
            Err(ArtifactError::NotFound(_))
        ));
        assert_eq!(
            store.get_bytes(&bundle_key).await.unwrap(),
            Bytes::from_static(b"bundle")
        );
    }
}
