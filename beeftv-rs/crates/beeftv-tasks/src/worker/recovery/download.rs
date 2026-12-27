//! 取回只重试已保存的产物 GET。恢复凭据需重验原任务、工作区、渠道和协议版本。
use super::{Database, PluginRegistry, SafeHttpClient, TaskRow, folder, prefix, sha256_hex};
use crate::delivery::MAX_REMOTE_MEDIA_BYTES as LIMIT;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use beeftv_core::crypto;
use beeftv_media::storage::StreamingWriter;
use beeftv_providers::{client::PartialDownload, media_protocol::artifact_headers};
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const BLOCK: usize = 512 * 1024;
const MAX_LINE: u64 = 1024 * 1024;

async fn headers(
    db: &Database,
    plugins: &PluginRegistry,
    task: &TaskRow,
    source: &str,
    input: &Value,
    kind: &str,
) -> Option<HeaderMap> {
    let provider = super::super::resolve_task_provider(db, task, input)
        .await
        .ok()?;
    if provider.provider_label == "beeftv" {
        return None;
    }
    let protocol = provider.protocol(kind);
    let (pinned, digest, active) =
        plugins.pin_media(protocol, &provider.base_url, kind, &provider.model)?;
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
    async fn restore(&self, w: &mut StreamingWriter) -> Option<PartialDownload> {
        let meta = fs::symlink_metadata(&self.file).ok()?;
        if !self.safe()
            || !meta.is_file()
            || meta.len() > 2 * LIMIT as u64
            || meta.modified().ok()?.elapsed().ok()? >= super::MAX_AGE
        {
            return None;
        }
        let mut reader = BufReader::new(tokio::fs::File::open(&self.file).await.ok()?);
        let state = read_line(&self.root, &mut reader).await?;
        let meta: Metadata = serde_json::from_str(&state).ok()?;
        if meta.scope != self.scope || !meta.state.resumable_at(meta.length, LIMIT) {
            return None;
        }
        while w.written() < meta.length {
            let text = read_line(&self.root, &mut reader).await?;
            let data = STANDARD.decode(text).ok()?;
            if data.len() != (meta.length - w.written()).min(BLOCK) {
                return None;
            }
            w.write_chunk(&data).await.ok()?;
        }
        (w.digest() == meta.hash).then_some(meta.state)
    }

    async fn preserve(&self, w: &mut StreamingWriter, state: PartialDownload) -> Option<()> {
        if !state.resumable_at(w.written(), LIMIT) {
            return None;
        }
        w.flush().await.ok()?;
        let dir = self.file.parent()?;
        tokio::fs::create_dir_all(dir).await.ok()?;
        if !self.safe() {
            return None;
        }
        let mut src = tokio::fs::File::open(w.staged_path()).await.ok()?;
        let meta = Metadata {
            scope: self.scope.clone(),
            hash: w.digest(),
            length: w.written(),
            state,
        };
        let tmp = Pending(dir.join(format!(".{}.tmp", uuid::Uuid::new_v4())));
        let mut file = tokio::fs::File::create_new(&tmp.0).await.ok()?;
        let first = serde_json::to_string(&meta).ok()?;
        append(&self.root, &mut file, &first).await?;
        let mut block = vec![0; BLOCK];
        let mut remaining = meta.length;
        while remaining > 0 {
            let n = remaining.min(BLOCK);
            src.read_exact(&mut block[..n]).await.ok()?;
            append(&self.root, &mut file, &STANDARD.encode(&block[..n])).await?;
            remaining -= n;
        }
        file.sync_data().await.ok()?;
        drop(file);
        tokio::fs::rename(&tmp.0, &self.file).await.ok()
    }
}

struct Pending(PathBuf);
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

async fn read_line(root: &Path, reader: &mut BufReader<tokio::fs::File>) -> Option<String> {
    let mut line = String::new();
    reader.take(MAX_LINE).read_line(&mut line).await.ok()?;
    crypto::decrypt(root, line.strip_suffix('\n')?).ok()
}

async fn append(root: &Path, file: &mut tokio::fs::File, text: &str) -> Option<()> {
    let mut line = crypto::encrypt(root, text).ok()?;
    line.push('\n');
    file.write_all(line.as_bytes()).await.ok()
}

async fn transfer(
    client: &SafeHttpClient,
    source: &str,
    headers: &HeaderMap,
    progress: &mut PartialDownload,
    w: &mut StreamingWriter,
    mut initial: Option<reqwest::Response>,
) -> Option<()> {
    if w.written() > 0 {
        initial = None;
    }
    for _ in 0..3 {
        let mut response = if let Some(response) = initial.take() {
            if !progress.start(&response, LIMIT) {
                return None;
            }
            response
        } else {
            client
                .open_partial(source, headers, progress, w.written(), LIMIT)
                .await?
        };
        if response.status() == reqwest::StatusCode::OK && w.written() != 0 {
            w.restart().await.ok()?;
        }
        let before = w.written();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let next = w.written().checked_add(chunk.len())?;
                    if next > LIMIT || progress.expected_length().is_some_and(|size| next > size) {
                        *progress = PartialDownload::default();
                        return None;
                    }
                    w.write_chunk(&chunk).await.ok()?;
                }
                Ok(None) if progress.complete(w.written()) => return Some(()),
                _ => break,
            }
        }
        if w.written() <= before || !progress.resumable_at(w.written(), LIMIT) {
            return None;
        }
    }
    None
}

pub(super) async fn into_file(
    ctx: &super::Context<'_>,
    index: usize,
    out: &beeftv_providers::plugin_runtime::MediaOutput,
    w: &mut StreamingWriter,
    binary: Option<beeftv_providers::client::Transfer>,
) -> Option<String> {
    use beeftv_providers::evidence::{Kind, capture};
    let (db, task) = (ctx.db, ctx.task);
    let input: Value = serde_json::from_str(&task.input_json).ok()?;
    let (client, source, auth, initial, _slot) = if let Some(binary) = binary {
        (
            binary.client,
            binary.source,
            binary.headers,
            Some(binary.response),
            Some(binary.slot),
        )
    } else if out.url.trim().is_empty() && super::super::team_media::is_personal_upscale(task) {
        let (source, auth) = super::super::team_media::legacy_source(db, task).await?;
        (ctx.client.clone(), source, auth, None, None)
    } else {
        let source = out.url.trim().to_string();
        let auth = if input["config"]["credentialRef"] == "beeftv"
            || task.task_type.starts_with("team_")
            || super::super::team_media::is_personal_upscale(task)
        {
            HeaderMap::new()
        } else {
            headers(db, ctx.plugins, task, &source, &input, &out.kind)
                .await
                .unwrap_or_default()
        };
        (ctx.client.clone(), source, auth, None, None)
    };
    let cache = Cache::new(db, task, index, &source);
    let mut progress = if let Some(state) = cache.restore(w).await {
        state
    } else {
        if w.written() != 0 {
            w.restart().await.ok()?;
        }
        PartialDownload::default()
    };
    let success = capture(Kind::Download, async {
        transfer(&client, &source, &auth, &mut progress, w, initial)
            .await
            .ok_or(())
    })
    .await
    .is_ok();
    if !success && progress.resumable_at(w.written(), LIMIT) {
        let _ = cache.preserve(w, progress).await;
        return None;
    }
    if cache.safe() {
        let _ = tokio::fs::remove_file(&cache.file).await;
    }
    if !success {
        return None;
    }
    Some(progress.mime().unwrap_or_default().to_owned())
}
