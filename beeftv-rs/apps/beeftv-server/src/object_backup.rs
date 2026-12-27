//! 从单个工作区的受信备份副本读取历史对象。文件名由资源 ID 决定，端点和签名不写入清单。
use anyhow::{Result, anyhow, ensure};
use axum::http::{HeaderMap, Method};
use beeftv_db::{DbConfig, models::ResourceRow, repo};
use beeftv_media::{r2, storage::LocalResourceStore};
use beeftv_providers::client::SafeHttpClient;
use std::{fs, path::Path};

fn segment(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn validate(row: &ResourceRow, cfg: &r2::ReferenceStorageConfig) -> Result<()> {
    let digest = row.etag.trim_matches('"');
    ensure!(
        row.status == "ready"
            && row.size > 0
            && segment(&row.user_id)
            && segment(&row.id)
            && row
                .object_key
                .starts_with(&format!("beeftv/resources/{}/", row.user_id))
            && digest.len() == 64
            && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "资源记录不完整，无法校验副本"
    );
    r2::validate_binding(cfg, &row.endpoint, &row.bucket, &row.object_key)?;
    Ok(())
}

async fn copy(
    row: &ResourceRow,
    cfg: &r2::ReferenceStorageConfig,
    store: &LocalResourceStore,
    client: &SafeHttpClient,
) -> Result<String> {
    let url = r2::bound_read_url(cfg, &row.endpoint, &row.bucket, &row.object_key, "")?;
    let failed = || anyhow!("从原存储读取备份失败，未修改远端对象");
    let mut response = client
        .for_origin(&url)
        .map_err(|_| failed())?
        .send_json(Method::GET, &url, HeaderMap::new(), None)
        .await
        .map_err(|_| failed())?;
    ensure!(
        response.status() == 200,
        "原存储拒绝读取（HTTP {}）",
        response.status().as_u16()
    );
    let mut writer = store
        .begin_stream_write(&row.user_id, &row.id, None, Some(&row.mime_type))
        .await?;
    let mut length = 0;
    while let Some(bytes) = response.chunk().await.map_err(|_| failed())? {
        length += bytes.len() as i64;
        ensure!(length <= row.size, "对象尺寸与登记不符");
        writer.write_chunk(&bytes).await?;
    }
    ensure!(length == row.size, "备份未完整读取");
    let data = writer.finish().await?;
    let digest = data.etag.trim_matches('"');
    if !digest.eq_ignore_ascii_case(row.etag.trim_matches('"')) {
        store.delete_object(&data.object_key).await?;
        anyhow::bail!("远端对象与工作区记录校验不符");
    }
    Ok(format!("{digest}  resources/{}\n", data.object_key))
}

pub async fn archive(source: &Path, target: &Path) -> Result<usize> {
    let root = source.canonicalize()?;
    ensure!(
        !target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?
            .starts_with(&root),
        "备份输出目录不能位于工作区内"
    );
    let rows = repo::archived_s3_rows(&DbConfig::from_data_dir(&root)).await?;
    if rows.is_empty() {
        return Ok(0);
    }
    for name in [".settings-key", r2::CONFIG_FILENAME] {
        let meta = fs::symlink_metadata(root.join(name))?;
        ensure!(meta.is_file(), "存储配置必须是原始文件");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if name == ".settings-key" {
                ensure!(meta.permissions().mode() & 0o077 == 0, "工作区密钥权限过宽");
            }
        }
    }
    let cfg = r2::load_config(&root)?;
    for row in &rows {
        validate(row, &cfg)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(target)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(target)?;
    let store = LocalResourceStore::from_data_dir(target);
    let client = SafeHttpClient::from_env()?;
    let mut manifest = String::new();
    for row in &rows {
        manifest.push_str(&copy(row, &cfg, &store, &client).await?);
    }
    fs::write(target.join("SHA256SUMS"), manifest)?;
    Ok(rows.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::Uri, routing::get};
    use beeftv_db::{Database, repo::CreateResourceInput};
    use beeftv_providers::cloud_sign::sha256_hex;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[tokio::test]
    async fn signed_download_requires_original_bucket_and_verified_bytes() {
        let scratch = std::env::temp_dir().join(format!("remote-backup-{}", uuid::Uuid::new_v4()));
        let root = scratch.join("snapshot");
        let config = DbConfig::from_data_dir(&root);
        let db = Database::open(&config).await.unwrap();
        db.ensure_core_tables().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let app = Router::new().route(
            "/old-bucket/beeftv/resources/u/object",
            get(move |url: Uri| async move {
                assert!(url.query().unwrap().contains("X-Amz-Signature="));
                if count.fetch_add(1, Ordering::SeqCst) == 0 {
                    "source"
                } else {
                    "broken"
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut cfg = r2::ReferenceStorageConfig {
            enabled: true,
            endpoint: endpoint.clone(),
            bucket: "old-bucket".into(),
            access_key_id: "local".into(),
            secret_access_key: "test-only".into(),
            ..Default::default()
        };
        r2::save_config(&root, cfg.clone()).unwrap();
        let digest = sha256_hex(b"source");
        repo::create_stored_resource(
            db.pool(),
            "u",
            CreateResourceInput {
                id: Some("test".into()),
                kind: "image".into(),
                provider: "s3".into(),
                object_key: "beeftv/resources/u/object".into(),
                public_url: String::new(),
                mime_type: "image/png".into(),
                size: 6,
                width: 0,
                height: 0,
                duration_ms: 0,
                etag: format!("\"{digest}\""),
            },
            &endpoint,
            "old-bucket",
        )
        .await
        .unwrap();
        db.pool().close().await;
        let original = fs::read(config.db_path()).unwrap();
        let out = scratch.join("archive");
        assert_eq!(archive(&root, &out).await.unwrap(), 1);
        assert_eq!(
            fs::read(out.join("resources/u/test.png")).unwrap(),
            b"source"
        );
        assert_eq!(
            fs::read_to_string(out.join("SHA256SUMS")).unwrap(),
            format!("{digest}  resources/u/test.png\n")
        );
        assert!(archive(&root, &out).await.is_err());
        let damaged = scratch.join("damaged");
        assert!(archive(&root, &damaged).await.is_err());
        assert!(!damaged.join("SHA256SUMS").exists());
        assert!(!damaged.join("resources/u/test.png").exists());
        cfg.bucket = "other-bucket".into();
        r2::save_config(&root, cfg).unwrap();
        assert!(archive(&root, &scratch.join("changed")).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(fs::read(config.db_path()).unwrap(), original);
        server.abort();
        fs::remove_dir_all(scratch).unwrap();
    }
}
