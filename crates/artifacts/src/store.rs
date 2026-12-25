//! RustFS (S3-compatible) client wrapper built on `object_store`.

use std::fmt;
use std::io::Read as _;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::StreamExt as _;
use object_store::aws::AmazonS3Builder;
use object_store::memory::InMemory;
use object_store::path::Path as ObjectPath;
use object_store::{ObjectStore, ObjectStoreExt as _, PutPayload};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::ArtifactError;
use crate::keys::ArtifactKey;

/// Default RustFS bucket name for Krakozhia artifacts.
pub const DEFAULT_S3_BUCKET: &str = "krakozhia";
/// Default S3 signing region for RustFS requests.
pub const DEFAULT_S3_REGION: &str = "us-east-1";

const ZSTD_LEVEL: i32 = 3;
const MAX_ZSTD_JSON_BYTES: u64 = 64 * 1024 * 1024;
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
    /// Reads S3 configuration from `KRAKOZHIA_S3_*` environment variables.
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
        let access_key = non_empty(lookup("KRAKOZHIA_S3_ACCESS_KEY")).ok_or_else(|| {
            ArtifactError::Config("KRAKOZHIA_S3_ACCESS_KEY is required".to_string())
        })?;
        let secret_key = non_empty(lookup("KRAKOZHIA_S3_SECRET_KEY")).ok_or_else(|| {
            ArtifactError::Config("KRAKOZHIA_S3_SECRET_KEY is required".to_string())
        })?;
        Ok(Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            bucket,
            region,
            access_key,
            secret_key,
        })
    }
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

    /// Uploads raw bytes to `key`.
    pub async fn put_bytes(&self, key: &ArtifactKey, data: Bytes) -> Result<(), ArtifactError> {
        self.inner
            .put(&key.to_object_path(), PutPayload::from(data))
            .await?;
        Ok(())
    }

    /// Downloads raw bytes stored at `key`, enforcing [`MAX_ARTIFACT_BYTES`].
    pub async fn get_bytes(&self, key: &ArtifactKey) -> Result<Bytes, ArtifactError> {
        self.get_bytes_bounded(key, MAX_ARTIFACT_BYTES).await
    }

    /// Downloads raw bytes stored at `key`, failing when the payload exceeds `max_bytes`.
    pub async fn get_bytes_bounded(
        &self,
        key: &ArtifactKey,
        max_bytes: usize,
    ) -> Result<Bytes, ArtifactError> {
        let result = self
            .inner
            .get(&key.to_object_path())
            .await
            .map_err(|err| map_not_found(key, err))?;
        let mut stream = result.into_stream();
        let mut buf = Vec::new();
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

    /// Returns true if `key` exists in the store.
    pub async fn head(&self, key: &ArtifactKey) -> Result<bool, ArtifactError> {
        match self.inner.head(&key.to_object_path()).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// Deletes `key`, succeeding if the object is already absent.
    pub async fn delete(&self, key: &ArtifactKey) -> Result<(), ArtifactError> {
        match self.inner.delete(&key.to_object_path()).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    /// Deletes all objects matching `prefix`, returning the count removed.
    pub async fn delete_prefix(&self, prefix: &str) -> Result<usize, ArtifactError> {
        let clean = prefix.trim().trim_matches('/').trim();
        if clean.is_empty() {
            return Err(ArtifactError::InvalidKey(
                "delete prefix must not be empty".to_string(),
            ));
        }
        let obj_prefix = ObjectPath::from(clean);
        let mut stream = self.inner.list(Some(&obj_prefix));
        let mut deleted = 0usize;
        while let Some(item) = stream.next().await {
            let meta = item?;
            match self.inner.delete(&meta.location).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {
                    deleted += 1;
                }
                Err(err) => return Err(err.into()),
            }
        }
        Ok(deleted)
    }

    /// Serializes `value` as JSON and uploads it to `key`.
    pub async fn put_json<T: Serialize>(
        &self,
        key: &ArtifactKey,
        value: &T,
    ) -> Result<(), ArtifactError> {
        let raw = serde_json::to_vec(value)?;
        self.put_bytes(key, Bytes::from(raw)).await
    }

    /// Downloads and deserializes JSON from `key` on a blocking thread.
    pub async fn get_json<T: DeserializeOwned + Send + 'static>(
        &self,
        key: &ArtifactKey,
    ) -> Result<T, ArtifactError> {
        let bytes = self
            .get_bytes_bounded(key, MAX_ZSTD_JSON_BYTES as usize)
            .await?;
        tokio::task::spawn_blocking(move || Ok(serde_json::from_slice(&bytes)?)).await?
    }

    /// Serializes `value` as zstd-compressed JSON on a blocking thread and uploads it.
    pub async fn put_json_zst<T: Serialize + Send + 'static>(
        &self,
        key: &ArtifactKey,
        value: T,
    ) -> Result<(), ArtifactError> {
        let compressed = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, ArtifactError> {
            let mut encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
            serde_json::to_writer(&mut encoder, &value)?;
            Ok(encoder.finish()?)
        })
        .await??;
        self.put_bytes(key, Bytes::from(compressed)).await
    }

    /// Downloads, decompresses, and parses bounded zstd JSON on a blocking thread.
    pub async fn get_json_zst<T: DeserializeOwned + Send + 'static>(
        &self,
        key: &ArtifactKey,
    ) -> Result<T, ArtifactError> {
        let bytes = self
            .get_bytes_bounded(key, MAX_ZSTD_JSON_BYTES as usize)
            .await?;
        tokio::task::spawn_blocking(move || {
            let decoded = decode_bounded_json(&bytes)?;
            Ok(serde_json::from_slice(&decoded)?)
        })
        .await?
    }
}

fn decode_bounded_json(compressed: &[u8]) -> Result<Vec<u8>, ArtifactError> {
    let decoder = zstd::stream::Decoder::new(compressed)?;
    let mut limited = decoder.take(MAX_ZSTD_JSON_BYTES + 1);
    let mut out = Vec::new();
    limited.read_to_end(&mut out)?;
    if out.len() as u64 > MAX_ZSTD_JSON_BYTES {
        return Err(ArtifactError::ArchiveLimit(format!(
            "compressed json exceeded {MAX_ZSTD_JSON_BYTES} bytes"
        )));
    }
    Ok(out)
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

    use serde::{Deserialize, Serialize};

    use super::*;

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Sample {
        note: String,
    }

    #[test]
    fn s3_config_defaults_and_redacts_secrets() {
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
    }

    #[test]
    fn s3_config_rejects_missing_or_invalid_fields() {
        let base = HashMap::from([
            ("KRAKOZHIA_S3_ENDPOINT", "http://127.0.0.1:9000"),
            ("KRAKOZHIA_S3_ACCESS_KEY", "ak-value"),
            ("KRAKOZHIA_S3_SECRET_KEY", "sk-value"),
        ]);
        for (drop_key, want_substr) in [
            ("KRAKOZHIA_S3_ENDPOINT", "KRAKOZHIA_S3_ENDPOINT is required"),
            (
                "KRAKOZHIA_S3_ACCESS_KEY",
                "KRAKOZHIA_S3_ACCESS_KEY is required",
            ),
            (
                "KRAKOZHIA_S3_SECRET_KEY",
                "KRAKOZHIA_S3_SECRET_KEY is required",
            ),
        ] {
            let mut vars = base.clone();
            vars.remove(drop_key);
            let err = S3Config::from_lookup(|k| vars.get(k).map(|v| (*v).to_string())).unwrap_err();
            assert!(
                err.to_string().contains(want_substr),
                "drop={drop_key} got {err}"
            );
        }

        let mut bad_scheme = base;
        bad_scheme.insert("KRAKOZHIA_S3_ENDPOINT", "ftp://127.0.0.1:9000");
        let err =
            S3Config::from_lookup(|k| bad_scheme.get(k).map(|v| (*v).to_string())).unwrap_err();
        assert!(err.to_string().contains("http:// or https://"), "got {err}");
    }

    #[tokio::test]
    async fn artifact_store_round_trips_json_and_zst() {
        let store = ArtifactStore::in_memory();
        let json_key = ArtifactKey::audit_manifest("aud-1").unwrap();
        let zst_key = ArtifactKey::prompt_archive("aud-1", "codex:full", 1, "tok1").unwrap();
        let sample = Sample {
            note: "hello rustfs".to_string(),
        };

        assert!(!store.head(&json_key).await.unwrap());
        store.put_json(&json_key, &sample).await.unwrap();
        assert!(store.head(&json_key).await.unwrap());
        assert_eq!(store.get_json::<Sample>(&json_key).await.unwrap(), sample);

        store
            .put_json_zst(
                &zst_key,
                Sample {
                    note: "hello rustfs".to_string(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store.get_json_zst::<Sample>(&zst_key).await.unwrap(),
            sample
        );

        store.delete(&json_key).await.unwrap();
        assert!(store.get_bytes(&json_key).await.unwrap_err().is_not_found());
        store.delete(&json_key).await.unwrap();
    }

    #[test]
    fn decode_bounded_json_rejects_corrupt_and_oversized_payloads() {
        assert!(decode_bounded_json(b"not-valid-zstd").is_err());

        let bad_json = zstd::stream::encode_all(b"{invalid".as_slice(), ZSTD_LEVEL).unwrap();
        let decoded = decode_bounded_json(&bad_json).unwrap();
        assert!(serde_json::from_slice::<Sample>(&decoded).is_err());

        let mut encoder = zstd::stream::Encoder::new(Vec::new(), 1).unwrap();
        let chunk = vec![b'a'; 1024 * 1024];
        for _ in 0..65 {
            std::io::Write::write_all(&mut encoder, &chunk).unwrap();
        }
        let oversized = encoder.finish().unwrap();
        let err = decode_bounded_json(&oversized).unwrap_err();
        assert!(matches!(err, ArtifactError::ArchiveLimit(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn bounded_get_and_delete_prefix_enforce_limits_and_scope() {
        let store = ArtifactStore::in_memory();
        let rev_key = ArtifactKey::revision_snapshot("rev-1", 1).unwrap();
        let aud_key = ArtifactKey::audit_manifest("aud-1").unwrap();
        let skill_key = ArtifactKey::skill_bundle("rust-rules", &"a".repeat(64)).unwrap();

        store
            .put_bytes(&rev_key, Bytes::from_static(b"0123456789"))
            .await
            .unwrap();
        store
            .put_bytes(&aud_key, Bytes::from_static(b"ok"))
            .await
            .unwrap();
        store
            .put_bytes(&skill_key, Bytes::from_static(b"keep"))
            .await
            .unwrap();

        let err = store.get_bytes_bounded(&rev_key, 5).await.unwrap_err();
        assert!(matches!(err, ArtifactError::ArchiveLimit(_)), "got {err:?}");

        assert!(matches!(
            store.delete_prefix(" / ").await.unwrap_err(),
            ArtifactError::InvalidKey(_)
        ));
        assert_eq!(store.delete_prefix("revisions/rev-1/").await.unwrap(), 1);
        assert_eq!(store.delete_prefix("audits/aud-1/").await.unwrap(), 1);
        assert!(store.get_bytes(&rev_key).await.unwrap_err().is_not_found());
        assert!(store.get_bytes(&aud_key).await.unwrap_err().is_not_found());
        assert_eq!(
            store.get_bytes(&skill_key).await.unwrap(),
            Bytes::from_static(b"keep")
        );
    }

    #[tokio::test]
    async fn s3_propagates_non_not_found_http_errors() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let resp =
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let cfg = S3Config {
            endpoint: format!("http://{addr}"),
            bucket: "krakozhia".to_string(),
            region: DEFAULT_S3_REGION.to_string(),
            access_key: "test-ak".to_string(),
            secret_key: "test-sk".to_string(),
        };
        let store = ArtifactStore::from_s3(&cfg).unwrap();
        let key = ArtifactKey::audit_manifest("aud-err").unwrap();

        let get_err = store.get_bytes(&key).await.unwrap_err();
        assert!(!get_err.is_not_found(), "expected non-404, got {get_err:?}");
        let head_err = store.head(&key).await.unwrap_err();
        assert!(
            !head_err.is_not_found(),
            "expected non-404, got {head_err:?}"
        );
        let del_err = store.delete(&key).await.unwrap_err();
        assert!(!del_err.is_not_found(), "expected non-404, got {del_err:?}");
        server.abort();
    }
}
