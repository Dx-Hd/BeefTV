use super::*;
use beeftv_media::{r2, storage::LocalResourceStore};
use tokio::fs::{self, File};
use uuid::Uuid;

pub(super) fn kind(r: &ResourceRow) -> Result<&'static str> {
    match r.mime_type.trim().to_ascii_lowercase().split('/').next() {
        Some("image") if r.mime_type.contains('/') => Ok("Image"),
        Some("video") if r.mime_type.contains('/') => Ok("Video"),
        Some("audio") if r.mime_type.contains('/') => Ok("Audio"),
        _ => Err(error(
            "ark_reference_type",
            "方舟仅支持图片、视频或音频参考素材",
        )),
    }
}
pub(super) fn tag(r: &ResourceRow) -> String {
    sha256_hex(
        &json!([
            r.id,
            r.user_id,
            r.provider,
            r.endpoint,
            r.bucket,
            r.object_key,
            r.mime_type,
            r.size,
            r.etag,
            r.created_at
        ])
        .to_string(),
    )
}

pub(super) async fn resource(s: &Session, id: &str) -> Result<ResourceRow> {
    if !valid_id(id) {
        return Err(missing());
    }
    let r = repo::get_resource(s.workspace.db.pool(), &s.owner, id)
        .await
        .map_err(db_error)?
        .ok_or_else(missing)?;
    if r.status != "ready" || r.size < 1 {
        return Err(error("ark_resource_not_ready", "方舟参考素材未就绪"));
    }
    kind(&r)?;
    Ok(r)
}

async fn local(s: &Session, r: &ResourceRow) -> Result<File> {
    if r.provider != "local"
        || !(r.object_key.starts_with(&format!("{}/", s.owner))
            || r.object_key.starts_with(&format!("users/{}/", s.owner)))
    {
        return Err(missing());
    }
    let storage = LocalResourceStore::from_data_dir(s.workspace.db.data_dir());
    let path = storage.resolve_path(&r.object_key).map_err(|_| missing())?;
    let mut check = storage.root().to_path_buf();
    if check.is_symlink() {
        return Err(missing());
    }
    for part in r.object_key.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains([':', '\\']) {
            return Err(missing());
        }
        check.push(part);
        if fs::symlink_metadata(&check)
            .await
            .map_err(|_| missing())?
            .is_symlink()
        {
            return Err(missing());
        }
    }
    let root = fs::canonicalize(storage.root())
        .await
        .map_err(|_| missing())?;
    if !fs::canonicalize(path)
        .await
        .map_err(|_| missing())?
        .starts_with(root)
    {
        return Err(missing());
    }
    let (file, size) = storage
        .open_file(&r.object_key)
        .await
        .map_err(|_| missing())?;
    if size != r.size as u64 || !file.metadata().await.map_err(|_| missing())?.is_file() {
        return Err(missing());
    }
    Ok(file)
}

fn proof(token: &str, resource: &str) -> String {
    sha256_hex(&format!("ark-private-source-v1\n{resource}\n{token}"))
}
impl Host {
    pub(super) async fn url(&self, s: &Session, r: &ResourceRow) -> Result<String> {
        if r.provider == "s3" {
            let cfg = r2::load_config(s.workspace.db.data_dir()).map_err(|_| missing())?;
            if !cfg.enabled
                || !s.endpoint.accepts_storage(&cfg.endpoint)
                || cfg.endpoint.trim_end_matches('/') != r.endpoint.trim_end_matches('/')
                || cfg.bucket != r.bucket
                || !r
                    .object_key
                    .starts_with(&format!("beeftv/resources/{}/", s.owner))
                || r.object_key
                    .split('/')
                    .any(|part| matches!(part, "" | ".." | "."))
            {
                return Err(missing());
            }
            return r2::presign_s3_get_url(&cfg, &r.object_key, 3600, chrono::Utc::now())
                .map_err(|_| missing());
        }
        local(s, r).await?;
        let ticket = format!("{}.{}", self.locator, Uuid::new_v4().simple());
        let url = s.endpoint.source_url(&r.id, &ticket).ok_or_else(|| {
            error(
                "ark_public_address",
                "请配置方舟可访问的 HTTPS 地址 CANVAS_PUBLIC_BASE_URL",
            )
        })?;
        db::grant(
            s.workspace.db.pool(),
            &proof(&ticket, &r.id),
            db::Grant {
                user_id: s.owner.clone(),
                resource_id: r.id.clone(),
                scope_key: s.scope.clone(),
                resource_tag: tag(r),
                task_id: s.task_id.clone(),
            },
        )
        .await
        .map_err(db_error)?;
        Ok(url)
    }

    pub async fn source(&self, id: &str, ticket: &str) -> Result<(File, String, u64)> {
        let (locator, nonce) = ticket.split_once('.').ok_or_else(missing)?;
        if !valid_id(id)
            || locator.len() != 64
            || nonce.len() != 32
            || !locator
                .bytes()
                .chain(nonce.bytes())
                .all(|b| b.is_ascii_hexdigit())
        {
            return Err(missing());
        }
        // 仅在已由工作区网关注册的数据库句柄中查找，不从 URL 推断任何本地路径。
        let host = Self {
            site: self.site.clone(),
            locator: locator.into(),
        };
        let workspace = host.workspace()?;
        let granted = db::resolve_grant(workspace.db.pool(), &proof(ticket, id), id)
            .await
            .map_err(|_| missing())?
            .ok_or_else(missing)?;
        let config = self.load().await.map_err(|_| missing())?;
        let s = host
            .session(&granted.user_id, &granted.task_id, config)
            .await
            .map_err(|_| missing())?;
        if s.scope != granted.scope_key {
            return Err(missing());
        }
        let r = resource(&s, id).await.map_err(|_| missing())?;
        if tag(&r) != granted.resource_tag {
            return Err(missing());
        }
        Ok((local(&s, &r).await?, r.mime_type, r.size as u64))
    }
}
