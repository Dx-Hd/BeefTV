//! 本地媒体资源安全存储：支持流式原子写入、增量 SHA-256 ETag、流式读取/Range 支持与路径穿越防护。

use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use thiserror::Error;
use tokio::fs;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("非法的资源对象路径")]
    InvalidObjectKey,
    #[error("资源文件不存在")]
    NotFound,
    #[error("存储 IO 错误: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct StoredObject {
    pub object_key: String,
    pub absolute_path: PathBuf,
    pub size: i64,
    pub etag: String,
    pub mime_type: String,
    pub kind: String,
}

/// 增量流式写入句柄，写满后调用 `finish()` 原子发布并计算 SHA-256 ETag。
pub struct StreamingWriter {
    file: Option<fs::File>,
    tmp_path: PathBuf,
    target_path: PathBuf,
    object_key: String,
    mime_type: String,
    kind: String,
    hasher: Sha256,
    size: i64,
    committed: bool,
}

impl StreamingWriter {
    pub fn staged_path(&self) -> &Path {
        &self.tmp_path
    }
    pub fn written(&self) -> usize {
        self.size as usize
    }
    pub fn digest(&self) -> [u8; 32] {
        self.hasher.clone().finalize().into()
    }

    pub async fn flush(&mut self) -> Result<(), StorageError> {
        self.file
            .as_mut()
            .ok_or(StorageError::NotFound)?
            .flush()
            .await?;
        Ok(())
    }

    pub async fn restart(&mut self) -> Result<(), StorageError> {
        let file = self.file.as_mut().ok_or(StorageError::NotFound)?;
        file.flush().await?;
        file.set_len(0).await?;
        file.rewind().await?;
        self.hasher = Sha256::new();
        self.size = 0;
        Ok(())
    }

    /// The validated decoder, not an untrusted server filename, selects the
    /// extension before the staged file becomes visible.
    pub fn set_media_type(&mut self, mime: &str) {
        let ext = resolve_extension(None, Some(mime));
        self.target_path.set_extension(&ext);
        if let Some((prefix, file)) = self.object_key.rsplit_once('/') {
            let stem = file.split('.').next().unwrap_or(file);
            self.object_key = if ext.is_empty() {
                format!("{prefix}/{stem}")
            } else {
                format!("{prefix}/{stem}.{ext}")
            };
        }
        self.kind = infer_kind(mime).to_owned();
        self.mime_type = mime.to_owned();
    }

    pub async fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), StorageError> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| StorageError::Io(std::io::Error::other("writer already finalized")))?;
        file.write_all(bytes).await?;
        self.hasher.update(bytes);
        self.size += bytes.len() as i64;
        Ok(())
    }

    pub async fn finish(mut self) -> Result<StoredObject, StorageError> {
        if let Some(file) = self.file.take() {
            file.sync_all().await?;
            drop(file);
        }
        if let Err(err) = fs::rename(&self.tmp_path, &self.target_path).await {
            let _ = fs::remove_file(&self.tmp_path).await;
            return Err(StorageError::Io(err));
        }
        self.committed = true;
        let digest = hex::encode(self.hasher.finalize_reset());
        Ok(StoredObject {
            object_key: self.object_key.clone(),
            absolute_path: self.target_path.clone(),
            size: self.size,
            etag: format!("\"{digest}\""),
            mime_type: self.mime_type.clone(),
            kind: self.kind.clone(),
        })
    }
}

impl Drop for StreamingWriter {
    fn drop(&mut self) {
        if !self.committed {
            drop(self.file.take());
            let _ = std::fs::remove_file(&self.tmp_path);
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocalResourceStore {
    root: PathBuf,
}

impl LocalResourceStore {
    pub fn from_data_dir(data_dir: impl AsRef<Path>) -> Self {
        Self {
            root: data_dir.as_ref().join("resources"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 创建流式写入句柄，避免大文件整块载入内存。
    pub async fn begin_stream_write(
        &self,
        user_id: &str,
        resource_id: &str,
        original_filename: Option<&str>,
        declared_mime: Option<&str>,
    ) -> Result<StreamingWriter, StorageError> {
        let safe_user = sanitize_segment(user_id)?;
        let safe_id = sanitize_segment(resource_id)?;
        let ext = resolve_extension(original_filename, declared_mime);
        let object_key = if ext.is_empty() {
            format!("{safe_user}/{safe_id}")
        } else {
            format!("{safe_user}/{safe_id}.{ext}")
        };

        let target_path = self.resolve_path(&object_key)?;
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent).await?;
        }
        let tmp_name = format!(".tmp-{}-{}", safe_id, Uuid::new_v4());
        let tmp_path = target_path.parent().unwrap_or(&self.root).join(tmp_name);
        let file = fs::File::create(&tmp_path).await?;
        let mime_type = resolve_mime_type(declared_mime, &ext);
        let kind = infer_kind(&mime_type).to_string();

        Ok(StreamingWriter {
            file: Some(file),
            tmp_path,
            target_path,
            object_key,
            mime_type,
            kind,
            hasher: Sha256::new(),
            size: 0,
            committed: false,
        })
    }

    pub async fn put_bytes(
        &self,
        user_id: &str,
        resource_id: &str,
        original_filename: Option<&str>,
        declared_mime: Option<&str>,
        bytes: &[u8],
    ) -> Result<StoredObject, StorageError> {
        let mut writer = self
            .begin_stream_write(user_id, resource_id, original_filename, declared_mime)
            .await?;
        writer.write_chunk(bytes).await?;
        writer.finish().await
    }

    pub async fn open_file(&self, object_key: &str) -> Result<(fs::File, u64), StorageError> {
        let path = self.resolve_path(object_key)?;
        let file = match fs::File::open(&path).await {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(StorageError::NotFound);
            }
            Err(err) => return Err(StorageError::Io(err)),
        };
        let meta = file.metadata().await?;
        Ok((file, meta.len()))
    }

    /// 向工具和第三方传递内容前核对本地文件身份与长度。链接不能把工作区外文件当作参考素材。
    pub async fn open_verified(
        &self,
        object_key: &str,
        expected_size: i64,
    ) -> Result<fs::File, StorageError> {
        let path = self.resolve_path(object_key)?;
        let root = fs::canonicalize(self.root()).await?;
        if expected_size <= 0
            || !fs::symlink_metadata(self.root()).await?.is_dir()
            || !fs::symlink_metadata(&path).await?.is_file()
            || fs::canonicalize(&path).await? != root.join(object_key)
        {
            return Err(StorageError::InvalidObjectKey);
        }
        let (file, len) = self.open_file(object_key).await?;
        if len != expected_size as u64 {
            return Err(StorageError::InvalidObjectKey);
        }
        Ok(file)
    }

    pub async fn read_bytes(&self, object_key: &str) -> Result<Vec<u8>, StorageError> {
        let path = self.resolve_path(object_key)?;
        match fs::read(&path).await {
            Ok(data) => Ok(data),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(StorageError::NotFound),
            Err(err) => Err(StorageError::Io(err)),
        }
    }

    /// Validate both the Go and Rust layouts. A missing regular file is an
    /// idempotent retry. Never follow a symlink, including a parent directory.
    pub async fn check_owned_object(
        &self,
        user: &str,
        object_key: &str,
    ) -> Result<(), StorageError> {
        if sanitize_segment(user)? != user
            || !(object_key.starts_with(&format!("{user}/"))
                || object_key.starts_with(&format!("users/{user}/")))
        {
            return Err(StorageError::InvalidObjectKey);
        }
        self.check_local_path(object_key).await
    }

    /// Only validates the storage boundary. The caller must already have
    /// verified ownership of any historical key with no workspace prefix.
    pub async fn check_local_path(&self, object_key: &str) -> Result<(), StorageError> {
        if object_key.trim() != object_key
            || object_key
                .split('/')
                .any(|part| matches!(part, "" | "." | "..") || part.contains(':'))
        {
            return Err(StorageError::InvalidObjectKey);
        }
        let path = self.resolve_path(object_key)?;
        let mut prefix = self.root().to_path_buf();
        let mut parts = object_key.split('/');
        loop {
            let meta = match fs::symlink_metadata(&prefix).await {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(err) => return Err(StorageError::Io(err)),
            };
            let Some(part) = parts.next() else {
                if meta.is_file()
                    && fs::canonicalize(&path).await?
                        == fs::canonicalize(self.root()).await?.join(object_key)
                {
                    return Ok(());
                }
                return Err(StorageError::InvalidObjectKey);
            };
            if !meta.is_dir() {
                return Err(StorageError::InvalidObjectKey);
            }
            prefix.push(part);
        }
    }

    pub async fn delete_object(&self, object_key: &str) -> Result<bool, StorageError> {
        let path = self.resolve_path(object_key)?;
        match fs::remove_file(&path).await {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(StorageError::Io(err)),
        }
    }

    pub fn resolve_path(&self, object_key: &str) -> Result<PathBuf, StorageError> {
        let trimmed = object_key.trim();
        if trimmed.is_empty() || trimmed.contains('\\') || trimmed.starts_with('/') {
            return Err(StorageError::InvalidObjectKey);
        }
        let rel = Path::new(trimmed);
        let mut full = self.root.clone();
        let mut has_normal = false;
        for comp in rel.components() {
            match comp {
                Component::Normal(part) => {
                    has_normal = true;
                    full.push(part);
                }
                _ => return Err(StorageError::InvalidObjectKey),
            }
        }
        if !has_normal {
            return Err(StorageError::InvalidObjectKey);
        }
        Ok(full)
    }
}

fn sanitize_segment(raw: &str) -> Result<String, StorageError> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        return Err(StorageError::InvalidObjectKey);
    }
    Ok(cleaned)
}

fn resolve_extension(filename: Option<&str>, mime: Option<&str>) -> String {
    if let Some(name) = filename
        && let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str())
    {
        let clean: String = ext
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(10)
            .collect();
        if !clean.is_empty() {
            return clean;
        }
    }

    match mime.unwrap_or_default().to_ascii_lowercase().as_str() {
        "image/png" => "png".to_string(),
        "image/jpeg" | "image/jpg" => "jpg".to_string(),
        "image/webp" => "webp".to_string(),
        "image/gif" => "gif".to_string(),
        "video/mp4" => "mp4".to_string(),
        "video/webm" => "webm".to_string(),
        "video/quicktime" => "mov".to_string(),
        "audio/mpeg" => "mp3".to_string(),
        "audio/wav" | "audio/x-wav" => "wav".to_string(),
        "audio/mp4" | "audio/aac" => "m4a".to_string(),
        "application/json" => "json".to_string(),
        "text/plain" => "txt".to_string(),
        _ => String::new(),
    }
}

fn resolve_mime_type(declared: Option<&str>, ext: &str) -> String {
    if let Some(m) = declared
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "application/octet-stream")
    {
        return m.to_string();
    }
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" | "aac" => "audio/mp4",
        "json" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
    .to_string()
}

pub fn infer_kind(mime_type: &str) -> &'static str {
    let lower = mime_type.to_ascii_lowercase();
    if lower.starts_with("image/") {
        "image"
    } else if lower.starts_with("video/") {
        "video"
    } else if lower.starts_with("audio/") {
        "audio"
    } else {
        "file"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn put_read_delete_and_reject_traversal() {
        let dir = std::env::temp_dir().join(format!("beeftv-store-test-{}", Uuid::new_v4()));
        let store = LocalResourceStore::from_data_dir(&dir);

        assert!(store.resolve_path("../etc/passwd").is_err());
        assert!(store.resolve_path("/abs/path.png").is_err());
        assert!(store.resolve_path("a\\b.png").is_err());

        let stored = store
            .put_bytes(
                "ws-1",
                "res-1",
                Some("frame.png"),
                Some("image/png"),
                b"png-bytes",
            )
            .await
            .unwrap();
        assert_eq!(stored.object_key, "ws-1/res-1.png");
        assert_eq!(stored.kind, "image");
        assert_eq!(stored.size, 9);
        assert_eq!(stored.etag.len(), 66); // quoted sha256 hex

        let loaded = store.read_bytes(&stored.object_key).await.unwrap();
        assert_eq!(loaded, b"png-bytes");

        assert!(store.delete_object(&stored.object_key).await.unwrap());
        assert!(matches!(
            store.read_bytes(&stored.object_key).await,
            Err(StorageError::NotFound)
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
