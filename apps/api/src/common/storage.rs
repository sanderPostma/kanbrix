//! Pluggable blob storage for user uploads.
//!
//! * `STORAGE_BACKEND=local` (default): files under `STORAGE_LOCAL_PATH` (default `uploads`).
//! * `STORAGE_BACKEND=s3`: any S3-compatible service via `S3_BUCKET`, `S3_REGION`,
//!   optional `S3_ENDPOINT` (MinIO, R2, ...), `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`.
//!
//! The local backend re-reads `STORAGE_LOCAL_PATH` on every call (cheap) so the root can be
//! changed at runtime / in tests; the S3 client is built once and cached.

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{stream::BoxStream, StreamExt, TryStreamExt};
use std::{
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("object not found")]
    NotFound,
    #[error("invalid storage key")]
    InvalidKey,
    #[error("storage configuration error: {0}")]
    Config(String),
    #[error("storage I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("storage backend error: {0}")]
    Backend(String),
}

pub type StorageResult<T> = Result<T, StorageError>;

/// A streaming object body plus its size when the backend knows it.
pub struct ObjectStream {
    pub size: Option<u64>,
    pub stream: BoxStream<'static, io::Result<Bytes>>,
}

#[async_trait]
pub trait Storage: Send + Sync {
    /// Store (or overwrite) an object.
    async fn put(&self, key: &str, bytes: Bytes) -> StorageResult<()>;
    /// Open an object for streaming reads. `Err(NotFound)` if it does not exist.
    async fn get_stream(&self, key: &str) -> StorageResult<ObjectStream>;
    /// Size of an object in bytes. `Err(NotFound)` if it does not exist.
    async fn size(&self, key: &str) -> StorageResult<u64>;
    /// Open part of an object for streaming reads. `range` must be non-empty and start
    /// within the object; an end past the object is clamped. `size` is that of the part.
    async fn get_range_stream(&self, key: &str, range: Range<u64>) -> StorageResult<ObjectStream>;
    /// Delete an object. Deleting a missing object is not an error.
    async fn delete(&self, key: &str) -> StorageResult<()>;
    /// Filesystem path for the object when the backend is local, otherwise `None`.
    fn local_path(&self, key: &str) -> Option<PathBuf>;
}

/// Keys are flat identifiers (UUIDs); reject anything that could escape the root.
fn validate_key(key: &str) -> StorageResult<()> {
    let bad = key.is_empty()
        || key.len() > 512
        || key.starts_with('/')
        || key.contains(['\\', '\0'])
        || key
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..");
    if bad {
        Err(StorageError::InvalidKey)
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------- local

pub struct LocalFilesystem {
    root: PathBuf,
}

impl LocalFilesystem {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn from_env() -> Self {
        Self::new(local_root_from_env())
    }

    fn path(&self, key: &str) -> StorageResult<PathBuf> {
        validate_key(key)?;
        Ok(self.root.join(key))
    }
}

fn local_root_from_env() -> PathBuf {
    std::env::var_os("STORAGE_LOCAL_PATH")
        .unwrap_or_else(|| "uploads".into())
        .into()
}

fn map_io(e: io::Error) -> StorageError {
    if e.kind() == io::ErrorKind::NotFound {
        StorageError::NotFound
    } else {
        StorageError::Io(e)
    }
}

#[async_trait]
impl Storage for LocalFilesystem {
    async fn put(&self, key: &str, bytes: Bytes) -> StorageResult<()> {
        let path = self.path(key)?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        // Write to a temp sibling then rename so readers never see partial files.
        let tmp = tmp_path(&path);
        if let Err(e) = tokio::fs::write(&tmp, &bytes).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e.into());
        }
        if let Err(e) = tokio::fs::rename(&tmp, &path).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e.into());
        }
        Ok(())
    }

    async fn get_stream(&self, key: &str) -> StorageResult<ObjectStream> {
        let path = self.path(key)?;
        let file = tokio::fs::File::open(&path).await.map_err(map_io)?;
        let size = file.metadata().await.ok().map(|m| m.len());
        Ok(ObjectStream {
            size,
            stream: ReaderStream::new(file).boxed(),
        })
    }

    async fn size(&self, key: &str) -> StorageResult<u64> {
        let metadata = tokio::fs::metadata(self.path(key)?).await.map_err(map_io)?;
        Ok(metadata.len())
    }

    async fn get_range_stream(&self, key: &str, range: Range<u64>) -> StorageResult<ObjectStream> {
        let path = self.path(key)?;
        let mut file = tokio::fs::File::open(&path).await.map_err(map_io)?;
        let end = range.end.min(file.metadata().await?.len());
        let size = end.saturating_sub(range.start);
        file.seek(io::SeekFrom::Start(range.start)).await?;
        Ok(ObjectStream {
            size: Some(size),
            stream: ReaderStream::new(file.take(size)).boxed(),
        })
    }

    async fn delete(&self, key: &str) -> StorageResult<()> {
        match tokio::fs::remove_file(self.path(key)?).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn local_path(&self, key: &str) -> Option<PathBuf> {
        self.path(key).ok()
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    path.with_file_name(name)
}

// ------------------------------------------------------------------ s3

pub struct S3Storage {
    store: object_store::aws::AmazonS3,
}

impl S3Storage {
    pub fn from_env() -> StorageResult<Self> {
        fn var(name: &str) -> Option<String> {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        }
        let need = |name: &str| {
            var(name).ok_or_else(|| {
                StorageError::Config(format!("{name} is required when STORAGE_BACKEND=s3"))
            })
        };

        let mut builder = object_store::aws::AmazonS3Builder::new()
            .with_bucket_name(need("S3_BUCKET")?)
            .with_region(var("S3_REGION").unwrap_or_else(|| "us-east-1".into()))
            .with_access_key_id(need("AWS_ACCESS_KEY_ID")?)
            .with_secret_access_key(need("AWS_SECRET_ACCESS_KEY")?);
        if let Some(endpoint) = var("S3_ENDPOINT") {
            // Custom endpoints (MinIO etc.) use path-style addressing, which is the
            // object_store default; allow plain http for local/dev endpoints.
            builder = builder
                .with_allow_http(endpoint.starts_with("http://"))
                .with_endpoint(endpoint);
        }
        let store = builder
            .build()
            .map_err(|e| StorageError::Config(e.to_string()))?;
        Ok(Self { store })
    }

    fn path(key: &str) -> StorageResult<object_store::path::Path> {
        validate_key(key)?;
        object_store::path::Path::parse(key).map_err(|_| StorageError::InvalidKey)
    }
}

fn map_os(e: object_store::Error) -> StorageError {
    match e {
        object_store::Error::NotFound { .. } => StorageError::NotFound,
        other => StorageError::Backend(other.to_string()),
    }
}

#[async_trait]
impl Storage for S3Storage {
    async fn put(&self, key: &str, bytes: Bytes) -> StorageResult<()> {
        use object_store::ObjectStoreExt;
        self.store
            .put(&Self::path(key)?, object_store::PutPayload::from(bytes))
            .await
            .map(|_| ())
            .map_err(map_os)
    }

    async fn get_stream(&self, key: &str) -> StorageResult<ObjectStream> {
        use object_store::ObjectStoreExt;
        let result = self.store.get(&Self::path(key)?).await.map_err(map_os)?;
        let size = Some(result.meta.size as u64);
        let stream = result.into_stream().map_err(io::Error::other).boxed();
        Ok(ObjectStream { size, stream })
    }

    async fn size(&self, key: &str) -> StorageResult<u64> {
        use object_store::ObjectStoreExt;
        let meta = self.store.head(&Self::path(key)?).await.map_err(map_os)?;
        Ok(meta.size)
    }

    async fn get_range_stream(&self, key: &str, range: Range<u64>) -> StorageResult<ObjectStream> {
        use object_store::ObjectStore;
        let options = object_store::GetOptions::new().with_range(Some(range));
        let result = self
            .store
            .get_opts(&Self::path(key)?, options)
            .await
            .map_err(map_os)?;
        let size = Some(result.range.end - result.range.start);
        let stream = result.into_stream().map_err(io::Error::other).boxed();
        Ok(ObjectStream { size, stream })
    }

    async fn delete(&self, key: &str) -> StorageResult<()> {
        use object_store::ObjectStoreExt;
        match self.store.delete(&Self::path(key)?).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(map_os(e)),
        }
    }

    fn local_path(&self, _key: &str) -> Option<PathBuf> {
        None
    }
}

// ------------------------------------------------------------- factory

static S3: OnceLock<Arc<dyn Storage>> = OnceLock::new();

fn s3_selected() -> bool {
    std::env::var("STORAGE_BACKEND")
        .map(|v| v.trim().eq_ignore_ascii_case("s3"))
        .unwrap_or(false)
}

/// Storage backend selected by `STORAGE_BACKEND` (`local` by default, or `s3`).
pub fn from_env() -> StorageResult<Arc<dyn Storage>> {
    if s3_selected() {
        if let Some(s) = S3.get() {
            return Ok(s.clone());
        }
        let built: Arc<dyn Storage> = Arc::new(S3Storage::from_env()?);
        Ok(S3.get_or_init(|| built).clone())
    } else {
        Ok(Arc::new(LocalFilesystem::from_env()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_cannot_escape_root() {
        for bad in ["", "/etc/passwd", "../x", "a/../b", "a\\b", "a//b", "."] {
            assert!(
                matches!(validate_key(bad), Err(StorageError::InvalidKey)),
                "{bad}"
            );
        }
        assert!(validate_key("8f14e45f-ceea-467a-9575-6f0f3b5c1f00").is_ok());
        assert!(validate_key("backups/a.tar.gz").is_ok());
    }

    #[tokio::test]
    async fn local_put_get_delete_roundtrip() {
        let root = std::env::temp_dir().join(format!("kanbrix-storage-{}", uuid::Uuid::new_v4()));
        let store = LocalFilesystem::new(&root);
        store.put("k1", Bytes::from_static(b"hello")).await.unwrap();
        assert_eq!(store.local_path("k1"), Some(root.join("k1")));

        let obj = store.get_stream("k1").await.unwrap();
        assert_eq!(obj.size, Some(5));
        let chunks: Vec<Bytes> = obj.stream.try_collect().await.unwrap();
        assert_eq!(chunks.concat(), b"hello");

        assert_eq!(store.size("k1").await.unwrap(), 5);
        for (range, expected) in [(1..3, "el"), (3..99, "lo")] {
            let part = store.get_range_stream("k1", range).await.unwrap();
            assert_eq!(part.size, Some(expected.len() as u64));
            let chunks: Vec<Bytes> = part.stream.try_collect().await.unwrap();
            assert_eq!(chunks.concat(), expected.as_bytes());
        }

        store.delete("k1").await.unwrap();
        store.delete("k1").await.unwrap();
        assert!(matches!(
            store.get_stream("k1").await,
            Err(StorageError::NotFound)
        ));
        assert!(matches!(
            store.size("k1").await,
            Err(StorageError::NotFound)
        ));
        assert!(matches!(
            store.get_range_stream("k1", 0..1).await,
            Err(StorageError::NotFound)
        ));
        let _ = tokio::fs::remove_dir_all(&root).await;
    }
}
