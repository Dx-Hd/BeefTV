use super::{
    settings::{CATALOG, normalize, selected},
    *,
};
use axum::{
    body::to_bytes,
    extract::{Path, Query},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use beeftv_db::{
    models::ResourceRow,
    repo,
    repo_features::{SLOTS, Setting},
};
use beeftv_media::r2;
use chrono::{Datelike, Utc};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use tokio::io::AsyncReadExt;

fn mime(row: &ResourceRow) -> String {
    row.mime_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}
fn valid(slot: &str, row: &ResourceRow) -> bool {
    if row.status != "ready" || row.size <= 0 {
        return false;
    }
    let kind = mime(row);
    match slot {
        "video" => {
            row.kind == "video"
                && row.size <= 256 << 20
                && matches!(kind.as_str(), "video/mp4" | "video/webm")
        }
        "logo" | "logo-dark" | "poster" => {
            row.kind == "image"
                && row.size <= if slot == "poster" { 10 << 20 } else { 5 << 20 }
                && matches!(kind.as_str(), "image/png" | "image/jpeg" | "image/webp")
        }
        _ => false,
    }
}

async fn available(s: &AppState, row: &ResourceRow) -> bool {
    if row.provider == "s3" {
        let Ok(cfg) = r2::load_config(s.db.data_dir()) else {
            return false;
        };
        if !cfg.enabled
            || cfg.bucket != row.bucket
            || cfg.endpoint.trim_end_matches('/') != row.endpoint.trim_end_matches('/')
            || !row
                .object_key
                .starts_with(&format!("beeftv/resources/{}/", s.workspace_id))
        {
            return false;
        }
        let Ok(url) = r2::resolve_read_url(&cfg, &row.object_key) else {
            return false;
        };
        return row.public_url.is_empty()
            || row.public_url.starts_with("/api/resources/")
            || row.public_url == url;
    }
    if row.provider != "local" {
        return false;
    }
    let Ok(path) = s.storage.resolve_path(&row.object_key) else {
        return false;
    };
    let Ok(root) = tokio::fs::canonicalize(s.db.data_dir()).await else {
        return false;
    };
    let Ok(canonical) = tokio::fs::canonicalize(&path).await else {
        return false;
    };
    if canonical != root.join("resources").join(&row.object_key)
        || !tokio::fs::symlink_metadata(path)
            .await
            .is_ok_and(|m| m.file_type().is_file())
    {
        return false;
    }
    let Ok((mut file, size)) = s.storage.open_file(&row.object_key).await else {
        return false;
    };
    if size != row.size as u64 {
        return false;
    }
    let mut prefix = [0u8; 12];
    if file.read_exact(&mut prefix).await.is_err() {
        return false;
    }
    match mime(row).as_str() {
        "image/png" => prefix.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => prefix.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => prefix.starts_with(b"RIFF") && &prefix[8..] == b"WEBP",
        "video/mp4" => {
            let n = u32::from_be_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]);
            &prefix[4..8] == b"ftyp" && n >= 12 && n.is_multiple_of(4) && u64::from(n) <= size
        }
        "video/webm" => prefix.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        _ => false,
    }
}

async fn read(s: &AppState) -> Result<(Value, Option<Setting>), ApiError> {
    let stored = repo_features::setting(s.db.pool(), "appearance").await?;
    let doc = if let Some(row) = &stored {
        let raw = serde_json::from_str(&row.raw).map_err(AppError::internal)?;
        normalize(&raw, false).map_err(|_| AppError::new(500, "站点外观配置损坏"))?
    } else {
        CATALOG["settings"].clone()
    };
    Ok((doc, stored))
}
type Media = BTreeMap<&'static str, ResourceRow>;
async fn media(s: &AppState, doc: &Value, writing: bool) -> Result<Media, ApiError> {
    let mut active = Media::new();
    for (slot, key) in SLOTS {
        let Some(id) = doc[key].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        if let Some(row) = repo::get_resource(s.db.pool(), &s.workspace_id, id).await?
            && valid(slot, &row)
            && available(s, &row).await
        {
            active.insert(slot, row);
        } else if writing {
            return Err(AppError::bad_request("请选择本工作区已就绪的品牌图片或视频").into());
        }
    }
    Ok(active)
}

fn revision(setting: Option<&Setting>, media: &Media) -> String {
    let Some(row) = setting else {
        return "builtin".into();
    };
    let mut digest = Sha256::new();
    digest.update(row.raw.as_bytes());
    digest.update(row.updated_at.as_bytes());
    for (slot, file) in media {
        digest.update(json!([slot, file.id, file.etag, file.size, file.updated_at]).to_string());
    }
    hex::encode(&digest.finalize()[..16])
}
fn converted(mut doc: Value, setting: Option<&Setting>, media: &Media) -> Value {
    let rev = revision(setting, media);
    let url = |slot: &str| json!(format!("/api/public/appearance/assets/{slot}?v={rev}"));
    let logo = media.contains_key("logo");
    let dark = media.contains_key("logo-dark");
    let video = media.contains_key("video");
    let poster = media.contains_key("poster");
    let theme = selected(&doc);
    let brand = doc["brandName"].as_str().unwrap_or("DXTV").to_owned();
    for (field, fallback) in [
        ("seoTitle", brand.clone()),
        (
            "seoDescription",
            format!("{brand}，面向 AI 影视与短剧创作的工作台。"),
        ),
        (
            "footerCopyright",
            format!("© {} {brand}. All rights reserved.", Utc::now().year()),
        ),
    ] {
        if doc[field] == "" {
            doc[field] = json!(fallback)
        }
    }
    doc["icpFilingEnabled"] =
        json!(doc["icpFilingEnabled"] == true && doc["icpFilingNumber"] != "");
    if let Some(map) = doc.as_object_mut() {
        map.remove("skinThemes");
        for (_, key) in SLOTS {
            map.remove(key);
        }
    }
    doc["configured"] = json!(setting.is_some());
    doc["revision"] = json!(rev);
    if let Some(row) = setting {
        doc["updatedAt"] = json!(row.updated_at)
    }
    doc["logoConfigured"] = json!(logo || dark);
    doc["darkLogoConfigured"] = json!(dark);
    doc["authVideoConfigured"] = json!(video);
    doc["authVideoPosterConfigured"] = json!(poster);
    doc["logoUrl"] = if logo {
        url("logo")
    } else if dark {
        url("logo-dark")
    } else {
        CATALOG["logo"].clone()
    };
    doc["darkLogoUrl"] = if dark {
        url("logo-dark")
    } else {
        doc["logoUrl"].clone()
    };
    doc["authVideoUrl"] = if video {
        url("video")
    } else {
        CATALOG["video"].clone()
    };
    doc["authVideoPosterUrl"] = if poster {
        url("poster")
    } else if video {
        json!("")
    } else {
        CATALOG["poster"].clone()
    };
    doc["skinId"] = theme["id"].clone();
    doc["activeSkin"] = theme;
    doc
}

pub(super) async fn public(State(s): State<AppState>) -> Result<Response, ApiError> {
    let (doc, setting) = read(&s).await?;
    let active = media(&s, &doc, false).await?;
    let value = converted(doc, setting.as_ref(), &active);
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        ok(json!({"appearance":value})),
    )
        .into_response())
}

#[derive(Deserialize)]
pub(super) struct Version {
    v: Option<String>,
}

fn valid_storage_response(response: &Response, row: &ResourceRow) -> bool {
    let header = |name| response.headers().get(name).and_then(|v| v.to_str().ok());
    let Some(size) = header(header::CONTENT_LENGTH).and_then(|v| v.parse::<u64>().ok()) else {
        return false;
    };
    let ct = header(header::CONTENT_TYPE)
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim();
    if !ct.eq_ignore_ascii_case(&mime(row)) {
        return false;
    }
    if response.status() == StatusCode::OK {
        return size == row.size as u64 && !response.headers().contains_key(header::CONTENT_RANGE);
    }
    let Some((range, total)) = header(header::CONTENT_RANGE)
        .and_then(|v| v.strip_prefix("bytes "))
        .and_then(|v| v.split_once('/'))
    else {
        return false;
    };
    let Some((start, end)) = range
        .split_once('-')
        .and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)))
    else {
        return false;
    };
    total.parse::<u64>().ok() == Some(row.size as u64)
        && start <= end
        && end < row.size as u64
        && size == end - start + 1
}

pub(super) async fn asset(
    State(s): State<AppState>,
    Path(slot): Path<String>,
    Query(version): Query<Version>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let missing = || AppError::not_found("未配置可用的品牌资源");
    if !SLOTS.iter().any(|v| v.0 == slot) {
        return Err(missing().into());
    }
    let (doc, setting) = read(&s).await?;
    let active = media(&s, &doc, false).await?;
    let row = active.get(slot.as_str()).ok_or_else(missing)?;
    let rev = revision(setting.as_ref(), &active);
    let public_tag = format!("\"{rev}-{slot}\"");
    let etag = row.etag.trim_matches('"');
    let versioned = matches!(etag.len(), 32 | 64)
        && etag.bytes().all(|c| c.is_ascii_hexdigit())
        && etag != row.id;
    if versioned
        && headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(',')
                    .any(|s| s.trim() == "*" || s.trim().trim_start_matches("W/") == public_tag)
            })
    {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, public_tag)]).into_response());
    }
    let mut forwarded = HeaderMap::new();
    if let Some(range) = headers.get(header::RANGE)
        && headers
            .get(header::IF_RANGE)
            .is_none_or(|v| versioned && v.as_bytes() == public_tag.as_bytes())
    {
        forwarded.insert(header::RANGE, range.clone());
    }
    // 只代理明确选中的就绪资源；不重定向到存储地址，不透传对象 ID、Cookie 或签名。
    let mut upstream = crate::routes_resources::serve_resource(&s, &row.id, &forwarded, true)
        .await
        .map_err(|err| {
            if row.provider == "s3" {
                ApiError(AppError::new(502, "读取品牌资源失败"))
            } else {
                err
            }
        })?;
    let status = upstream.status();
    if !matches!(
        status,
        StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE
    ) {
        return Err(missing().into());
    }
    if row.provider == "s3" && !valid_storage_response(&upstream, row) {
        return Err(AppError::new(502, "品牌资源类型或长度与保存记录不匹配").into());
    }
    let immutable = version.v.as_deref() == Some(rev.as_str()) && versioned;
    let cache = if !status.is_success() {
        "no-store"
    } else if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "public, no-cache"
    };
    let mut out = HeaderMap::new();
    if status.is_success() {
        out.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&mime(row)).map_err(AppError::internal)?,
        );
        if versioned {
            out.insert(
                header::ETAG,
                HeaderValue::from_str(&public_tag).map_err(AppError::internal)?,
            );
        }
    }
    for k in [
        header::CONTENT_RANGE,
        header::CONTENT_LENGTH,
        header::LAST_MODIFIED,
    ] {
        if let Some(value) = upstream.headers().get(&k) {
            out.insert(k, value.clone());
        }
    }
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    out.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    out.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    out.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    *upstream.headers_mut() = out;
    Ok(upstream)
}
fn admin<'a>(s: &'a AppState, actor: Option<&'a Account>) -> Result<(&'a str, bool), ApiError> {
    if !s.security.require_auth {
        return Ok((&s.workspace_id, true));
    }
    let actor = actor
        .filter(|a| a.is_admin)
        .ok_or_else(|| AppError::forbidden("仅最高管理员可管理站点外观"))?;
    Ok((&actor.id, actor.owns_primary))
}
pub(super) async fn get_config(
    State(s): State<AppState>,
    account: Option<Extension<Account>>,
) -> ApiResult<Value> {
    admin(&s, account.as_deref())?;
    let (data, row) = read(&s).await?;
    Ok(ok(if row.is_some() { data } else { json!({}) }))
}
pub(super) async fn save(
    State(s): State<AppState>,
    account: Option<Extension<Account>>,
    req: Request,
) -> ApiResult<Value> {
    let (actor, select) = admin(&s, account.as_deref())?;
    let bytes = to_bytes(req.into_body(), 512 << 10)
        .await
        .map_err(|_| AppError::new(413, "外观配置过大"))?;
    let invalid = || AppError::bad_request("请提交有效的外观配置");
    if !beeftv_providers::client::validate_json_keys(&bytes) {
        return Err(invalid().into());
    }
    let raw: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let value = normalize(&raw, true)?;
    if !select && SLOTS.iter().any(|(_, key)| value[*key] != "") {
        let (old, _) = read(&s).await?;
        for (_, key) in SLOTS {
            if value[key] != "" && value[key] != old[key] {
                return Err(AppError::forbidden("不可选用其他账号的站点资源").into());
            }
        }
    }
    // 删除方先确认引用再删文件。共用删除和上传的锁直到绑定成功，避免中途文件被删除。
    let ids: Vec<_> = SLOTS
        .iter()
        .filter_map(|(_, k)| value[*k].as_str().filter(|s| !s.is_empty()))
        .collect();
    let _locks = crate::routes_resources::upload::lock_resources(&s, &ids).await?;
    let active = media(&s, &value, true).await?;
    repo_features::save_appearance(
        s.db.pool(),
        &s.workspace_id,
        actor,
        &value,
        select,
        s.security.require_auth,
        &active.into_values().collect::<Vec<_>>(),
    )
    .await?;
    Ok(ok(value))
}
