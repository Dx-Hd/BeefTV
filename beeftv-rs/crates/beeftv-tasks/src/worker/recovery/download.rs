//! 取回只重试已保存的产物 GET。恢复凭据需重验原任务、工作区、渠道和协议版本。
use super::{Database, PluginRegistry, SafeHttpClient, TaskRow, folder, prefix, sha256_hex};
use crate::delivery::MAX_REMOTE_MEDIA_BYTES as LIMIT;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use beeftv_core::crypto;
use beeftv_providers::{client::PartialDownload, media_protocol::artifact_headers};
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
};

const BLOCK: usize = 512 * 1024;
const MAX_LINE: u64 = 1024 * 1024;

async fn headers(
    db: &Database,
    plugins: &PluginRegistry,
    task: &TaskRow,
    source: &str,
    input: &Value,
) -> Option<HeaderMap> {
    let provider = super::super::resolve_task_provider(db, task, input)
        .await
        .ok()?;
    if provider.provider_label == "beeftv" {
        return None;
    }
    let protocol = provider.protocol("image");
    let (pinned, digest, active) =
        plugins.pin_media(protocol, &provider.base_url, "image", &provider.model)?;
    // 停用后仍允许公开产物取回，但不会借此获取新的渠道授权。
    if !active
        || !beeftv_db::repo_plugins::matches_binding(db.pool(), &task.user_id, &task.id, &digest)
            .await
            .ok()?
    {
        return None;
    }
    artifact_headers(
        &pinned.get(protocol)?,
        &provider.base_url,
        &provider.api_key,
        &provider.secret_key,
        &provider.extra_headers,
        source,
    )
    .ok()
}

#[derive(Serialize, Deserialize)]
struct Metadata {
    scope: String,
    hash: [u8; 32],
    length: usize,
    state: PartialDownload,
}

struct Cache {
    root: PathBuf,
    file: PathBuf,
    scope: String,
}
impl Cache {
    fn new(db: &Database, t: &TaskRow, slot: usize, source: &str) -> Self {
        let name = format!("{}-{slot}.part.enc", prefix(t));
        Self {
            root: db.data_dir().to_path_buf(),
            file: folder(db).join(&name),
            scope: sha256_hex(&format!("{name}\0{source}")),
        }
    }
    fn safe(&self) -> bool {
        self.file.parent().is_some_and(|dir| {
            fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
                && fs::canonicalize(&self.root)
                    .ok()
                    .zip(fs::canonicalize(dir).ok())
                    .is_some_and(|(root, path)| path == root.join("pending-media"))
        })
    }
    fn read(&self) -> Option<PartialDownload> {
        let meta = fs::symlink_metadata(&self.file).ok()?;
        if !self.safe()
            || !meta.is_file()
            || meta.len() > 2 * LIMIT as u64
            || meta.modified().ok()?.elapsed().ok()? >= super::MAX_AGE
        {
            return None;
        }
        let mut reader = BufReader::new(fs::File::open(&self.file).ok()?);
        let state = read_line(&self.root, &mut reader)?;
        let mut meta: Metadata = serde_json::from_str(&state).ok()?;
        if meta.scope != self.scope || meta.length == 0 || meta.length > LIMIT {
            return None;
        }
        while meta.state.bytes.len() < meta.length {
            let data = STANDARD.decode(read_line(&self.root, &mut reader)?).ok()?;
            if data.len() != (meta.length - meta.state.bytes.len()).min(BLOCK) {
                return None;
            }
            meta.state.bytes.extend_from_slice(&data);
        }
        if !meta.state.resumable(LIMIT)
            || <[u8; 32]>::from(Sha256::digest(&meta.state.bytes)) != meta.hash
        {
            return None;
        }
        Some(meta.state)
    }
    fn write(self, mut progress: PartialDownload) -> Option<()> {
        if !progress.resumable(LIMIT) {
            return None;
        }
        let dir = self.file.parent()?;
        fs::create_dir_all(dir).ok()?;
        if !self.safe() {
            return None;
        }
        let bytes = std::mem::take(&mut progress.bytes);
        let meta = Metadata {
            scope: self.scope,
            length: bytes.len(),
            hash: Sha256::digest(&bytes).into(),
            state: progress,
        };
        let mut file = fs::File::create_new(&self.file).ok()?;
        let mut append = |text: &str| {
            let cipher = crypto::encrypt(&self.root, text).ok()?;
            writeln!(file, "{cipher}").ok()
        };
        append(&serde_json::to_string(&meta).ok()?)?;
        for chunk in bytes.chunks(BLOCK) {
            append(&STANDARD.encode(chunk))?;
        }
        file.sync_data().ok()
    }
}

fn read_line(root: &Path, reader: &mut impl BufRead) -> Option<String> {
    let mut line = String::new();
    reader.take(MAX_LINE).read_line(&mut line).ok()?;
    crypto::decrypt(root, line.strip_suffix('\n')?).ok()
}

pub(super) async fn image(
    db: &Database,
    client: &SafeHttpClient,
    plugins: &PluginRegistry,
    task: &TaskRow,
    index: usize,
    source: &str,
) -> Option<(Vec<u8>, Option<String>)> {
    let input: Value = serde_json::from_str(&task.input_json).ok()?;
    if input["config"]["credentialRef"] == "beeftv" {
        return client.download_bytes_limited(source, LIMIT).await.ok();
    }
    let headers = headers(db, plugins, task, source, &input)
        .await
        .unwrap_or_default();
    let cache = Cache::new(db, task, index, source);
    let (cache, mut progress) = tokio::task::spawn_blocking(move || {
        let previous = cache.read().unwrap_or_default();
        (cache, previous)
    })
    .await
    .ok()?;
    let output = client
        .download_image(source, &headers, &mut progress, LIMIT)
        .await;
    let _ = tokio::task::spawn_blocking(move || {
        if cache.safe() {
            let _ = fs::remove_file(&cache.file);
        }
        if progress.resumable(LIMIT) {
            let _ = cache.write(progress);
        }
    })
    .await;
    output
}
