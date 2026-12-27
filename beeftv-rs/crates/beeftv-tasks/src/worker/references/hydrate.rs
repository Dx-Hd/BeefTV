use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use beeftv_media::storage::LocalResourceStore;
use beeftv_providers::client::SafeHttpClient;
use tokio::io::AsyncReadExt;

fn mime(row: &ResourceRow) -> Result<&str> {
    let mime = row.mime_type.split(';').next().unwrap_or_default().trim();
    if mime.is_empty() || mime == "application/octet-stream" {
        return Ok("application/octet-stream");
    }
    if !mime.starts_with(&format!("{}/", row.kind)) || mime.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(mime)
}

async fn bytes(
    store: &LocalResourceStore,
    row: &ResourceRow,
    remote: Option<&str>,
    http: &SafeHttpClient,
) -> Result<Vec<u8>> {
    let size = usize::try_from(row.size).map_err(|_| invalid())?;
    if size == 0 || size > crate::delivery::MAX_REMOTE_MEDIA_BYTES {
        return Err(invalid());
    }
    let data = if let Some(source) = remote {
        http.for_origin(source)
            .map_err(|_| storage_error())?
            .download_bytes_limited(source, size)
            .await
            .map_err(|_| storage_error())?
            .0
    } else {
        let file = store
            .open_verified(&row.object_key, row.size)
            .await
            .map_err(|_| invalid())?;
        let mut data = Vec::with_capacity(size);
        file.take(size as u64 + 1)
            .read_to_end(&mut data)
            .await
            .map_err(|_| invalid())?;
        data
    };
    if data.len() != size {
        return Err(invalid());
    }
    Ok(data)
}

async fn materialize(
    store: &LocalResourceStore,
    http: &SafeHttpClient,
    config: Option<&ReferenceStorageConfig>,
    row: &ResourceRow,
    transport: MediaTransport,
) -> Result<(String, Option<r2::ReferenceLease>)> {
    let mime = mime(row)?;
    let remote = if row.provider == "s3" {
        Some(
            r2::bound_read_url(
                config.ok_or_else(storage_error)?,
                &row.endpoint,
                &row.bucket,
                &row.object_key,
                &row.public_url,
            )
            .map_err(|_| storage_error())?,
        )
    } else {
        None
    };
    if transport == MediaTransport::Link {
        return Err(invalid());
    }
    if transport != MediaTransport::Inline
        && let Some(link) = remote.as_ref()
    {
        return Ok((link.clone(), None));
    }
    if transport == MediaTransport::Url {
        let (url, lease) = r2::prepare_reference(
            http,
            config.ok_or_else(storage_error)?,
            store,
            r2::ReferenceSource {
                owner: &row.user_id,
                resource_id: &row.id,
                object_key: &row.object_key,
                content_type: mime,
                size: row.size,
                etag: &row.etag,
            },
        )
        .await
        .map_err(|_| storage_error())?;
        return Ok((url, Some(lease)));
    }
    let raw = bytes(store, row, remote.as_deref(), http).await?;
    Ok((
        format!("data:{mime};base64,{}", STANDARD.encode(&raw)),
        None,
    ))
}

fn assign(media: &mut Value, url: String, row: Option<&ResourceRow>, pos: Position) -> Result<()> {
    if media.is_string() {
        *media = json!({});
    }
    let map = media.as_object_mut().ok_or_else(invalid)?;
    // 正式请求只保留经过核验的产物，避免某个插件优先读取过期 value 或预览内容。
    for key in [
        "storageKey",
        "resourceId",
        "dataUrl",
        "dataURL",
        "previewUrl",
    ] {
        map.remove(key);
    }
    if let Some(r) = row {
        map.insert("mimeType".into(), json!(mime(r)?));
        map.insert("bytes".into(), json!(r.size));
        for (k, n) in [
            ("width", r.width),
            ("height", r.height),
            ("durationMs", r.duration_ms),
        ] {
            if n > 0 {
                map.insert(k.to_owned(), json!(n));
            }
        }
    }
    if pos.mask {
        map.insert("role".into(), json!("mask"));
    }
    map.insert("url".into(), Value::String(url.clone()));
    map.insert("value".into(), Value::String(url));
    Ok(())
}

impl Plan {
    /// 显式选择 inline、url、link 的素材不能先交给方舟私有上传。仅自动模式的本地素材参与既有审核。
    pub(in crate::worker) async fn prepare(
        &self,
        input: &mut Value,
        store: &LocalResourceStore,
        http: &SafeHttpClient,
    ) -> Result<Vec<r2::ReferenceLease>> {
        let mut leases = Vec::new();
        for slot in &self.slots {
            let pos = slot.pos;
            if slot.ark_auto
                && let Some(r) = &slot.row
            {
                let node = pos.take(input);
                node["storageKey"] = json!(format!("resource:{}", r.id));
                continue;
            }
            let url = match &slot.row {
                Some(row) => {
                    let (url, lease) =
                        materialize(store, http, self.storage.as_ref(), row, slot.transport)
                            .await?;
                    leases.extend(lease);
                    url
                }
                None => supplied(pos.get(input)).to_owned(),
            };
            assign(pos.take(input), url, slot.row.as_ref(), pos)?;
        }
        Ok(leases)
    }

    pub(in crate::worker) async fn finish(
        self,
        kind: &str,
        input: &mut Value,
        store: &LocalResourceStore,
        http: &SafeHttpClient,
    ) -> Result<()> {
        for slot in self.slots {
            if !slot.ark_auto {
                continue;
            }
            let Some(row) = slot.row else {
                continue;
            };
            let pos = slot.pos;
            if field(pos.get(input), "storageKey").is_empty() {
                continue;
            }
            let (url, _) = materialize(
                store,
                http,
                self.storage.as_ref(),
                &row,
                MediaTransport::Auto,
            )
            .await?;
            assign(pos.take(input), url, Some(&row), pos)?;
        }
        if kind == "image" {
            // 仅变换发送副本。任务正文保持网页单列 mask，重试时不会重复追加。
            let mask = input
                .as_object_mut()
                .and_then(|map| map.remove("mask"))
                .filter(|v| !v.is_null());
            if let Some(images) = input["referenceImages"].as_array_mut() {
                if let Some(mut mask) = mask {
                    mask["order"] = json!(images.len());
                    images.push(mask);
                }
                if images.iter().any(|item| item["role"] == "mask") {
                    for item in images {
                        if item["role"] != "mask" {
                            item["role"] = json!("edit_source");
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
