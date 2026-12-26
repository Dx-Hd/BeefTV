use super::*;
use chrono::{DateTime, Utc};
use sqlx::SqliteConnection;
use std::collections::HashSet;

fn bad(message: &str) -> DbError {
    DbError::Invalid(message.into())
}

fn resource_id(value: &str) -> Option<&str> {
    let raw = value.trim();
    let id = if let Some(key) = raw.strip_prefix("resource:") {
        key.trim()
    } else {
        let (_, path) = raw.split_once("/api/resources/")?;
        path.split(['/', '?', '#']).next()?
    };
    valid_resource_id(id).then_some(id)
}

fn valid_resource_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

// 历史画布会保留未上传的草稿标识，写入素材时仍需拒绝无效定位符。
pub(crate) fn references<'a>(
    value: &'a Value,
    key: &str,
    ids: &mut HashSet<&'a str>,
    strict: bool,
) -> Result<(), DbError> {
    match value {
        Value::Object(fields) => {
            for (field, v) in fields {
                references(v, field, ids, strict)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                references(item, key, ids, strict)?;
            }
        }
        Value::String(s) if !s.trim().is_empty() => match key {
            "resourceId"
            | "resourceIds"
            | "sampleResourceId"
            | "referenceResourceId"
            | "referenceResourceIds" => {
                if strict || valid_resource_id(s.trim()) {
                    ids.insert(s.trim());
                }
            }
            "storageKey"
            | "content"
            | "previewContent"
            | "drawingPreviewStorageKey"
            | "drawingPreviewUrl"
            | "url"
            | "dataUrl"
            | "coverUrl"
            | "imageUrl"
            | "videoUrl"
            | "audioUrl"
            | "referenceUrl"
            | "referenceUrls"
            | "artifactRef"
            | "providerArtifactRef" => {
                if let Some(id) = resource_id(s) {
                    ids.insert(id);
                } else if strict && s.trim().starts_with("resource:") && key != "content" {
                    return Err(bad("素材资源标识无效"));
                }
            }
            _ => {}
        },
        _ => {}
    }
    Ok(())
}

async fn require_folder(
    db: &mut SqliteConnection,
    user: &str,
    folder: &str,
) -> Result<(), DbError> {
    if !folder.is_empty()
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM asset_folders WHERE user_id=? AND id=?)",
        )
        .bind(user)
        .bind(folder)
        .fetch_one(db)
        .await?
    {
        return Err(bad("目标素材分类不存在或不属于当前工作区"));
    }
    Ok(())
}

// 画布媒体节点及时间线直接引用的资源，不能通过替换素材正文偷偷换成另一个文件。
async fn guard_canvas(
    db: &mut SqliteConnection,
    user: &str,
    asset: &str,
    ids: &HashSet<&str>,
) -> Result<(), DbError> {
    let media:Vec<Json<Value>>=sqlx::query_scalar(
        "WITH docs AS (SELECT payload_json doc FROM canvas_projects WHERE user_id=?1),
         refs AS (
          SELECT json_extract(n.value,'$.metadata') item FROM docs,json_each(docs.doc,'$.nodes') n
             WHERE json_extract(n.value,'$.type') IN ('image','audio','video','model')
          UNION ALL
          SELECT json_extract(c.value,'$.directMedia') FROM docs,json_each(docs.doc,'$.timeline.clips') c
             WHERE json_extract(c.value,'$.directMedia.kind') IN ('image','audio','video','model')
         )
         SELECT item FROM refs WHERE trim(json_extract(item,'$.assetId'))=?2")
         .bind(user).bind(asset).fetch_all(db).await?;
    for item in media {
        let linked = ["storageKey", "url", "dataUrl", "content"]
            .iter()
            .find_map(|key| item[*key].as_str().and_then(resource_id));
        if linked.is_some_and(|id| !ids.contains(id)) {
            return Err(DbError::Conflict(
                "素材仍被画布引用，不能替换为其他资源".into(),
            ));
        }
    }
    Ok(())
}

fn client_time(doc: &Value, key: &str) -> Option<String> {
    doc[key]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|t| t.with_timezone(&Utc).to_rfc3339())
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_asset(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    kind: String,
    category: String,
    status: String,
    title: String,
    folder_id: String,
    primary_version_id: String,
    payload_json: String,
) -> Result<AssetRow, DbError> {
    let doc = serde_json::from_str::<Value>(&payload_json).map_err(|_| bad("素材数据无法解析"))?;
    if !doc.is_object()
        || id.trim().is_empty()
        || id.trim() != id
        || id.chars().count() > 80
        || primary_version_id.chars().count() > 36
    {
        return Err(bad("素材或主版本标识无效"));
    }
    let folder = folder_id.trim();
    let mut ids = HashSet::new();
    references(&doc, "", &mut ids, true)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    require_folder(&mut tx, user_id, folder).await?;
    let existing: Option<(String, String)> =
        sqlx::query_as("SELECT user_id,COALESCE(primary_version_id,'') FROM assets WHERE id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    if existing.as_ref().is_some_and(|(owner, _)| owner != user_id) {
        return Err(DbError::Conflict("素材 ID 已被其他工作区占用".into()));
    }
    let version = if primary_version_id.trim().is_empty() {
        existing.as_ref().map(|(_, v)| v.as_str()).unwrap_or("")
    } else {
        primary_version_id.trim()
    };
    if !version.is_empty()
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM asset_versions v JOIN assets a ON a.id=v.asset_id
         WHERE a.user_id=? AND a.id=? AND v.id=?)",
        )
        .bind(user_id)
        .bind(id)
        .bind(version)
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(bad("素材主版本不属于当前素材"));
    }
    if !ids.is_empty()
        && crate::repo_team_canvas::missing_resource(&mut tx, user_id, &json!(ids).to_string())
            .await?
    {
        return Err(bad("引用的素材资源不存在、尚未就绪或不属于当前工作区"));
    }
    if existing.is_some() {
        guard_canvas(&mut tx, user_id, id, &ids).await?;
    }
    let created = client_time(&doc, "createdAt").unwrap_or_else(|| Utc::now().to_rfc3339());
    let updated = client_time(&doc, "updatedAt").unwrap_or_else(|| created.clone());
    sqlx::query("INSERT INTO assets(id,user_id,folder_id,kind,category,status,primary_version_id,title,payload_json,created_at,updated_at)
        VALUES (?,?,?,?,COALESCE(NULLIF(?,''),'other'),COALESCE(NULLIF(?,''),'confirmed'),?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET folder_id=excluded.folder_id,kind=excluded.kind,category=excluded.category,
            status=excluded.status,primary_version_id=excluded.primary_version_id,title=excluded.title,
            payload_json=excluded.payload_json,updated_at=excluded.updated_at WHERE assets.user_id=excluded.user_id")
        .bind(id).bind(user_id).bind(folder).bind(kind.trim()).bind(category.trim()).bind(status.trim())
        .bind(version).bind(title.trim()).bind(payload_json).bind(created).bind(updated).execute(&mut *tx).await?;
    let row = selected(&mut tx, user_id, &json!([id]).to_string())
        .await?
        .pop()
        .ok_or_else(|| DbError::Conflict("素材未保存".into()))?;
    tx.commit().await?;
    Ok(row)
}

pub async fn move_assets_folder(
    pool: &SqlitePool,
    user_id: &str,
    asset_ids: &[String],
    folder_id: &str,
) -> Result<Vec<String>, DbError> {
    let mut seen = HashSet::new();
    let ids: Vec<String> = asset_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && seen.insert(*s))
        .map(str::to_owned)
        .collect();
    if !(1..=200).contains(&ids.len()) {
        return Err(bad("每次请选择 1 到 200 个素材"));
    }
    let folder = folder_id.trim();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    require_folder(&mut tx, user_id, folder).await?;
    let result = sqlx::query(
        "UPDATE assets SET folder_id=?1,updated_at=?2,payload_json=CASE WHEN ?1='' THEN
         json_set(json_remove(payload_json,'$.folderId'),'$.updatedAt',?2)
         ELSE json_set(payload_json,'$.folderId',?1,'$.updatedAt',?2) END
         WHERE user_id=?3 AND id IN (SELECT value FROM json_each(?4)) AND json_valid(payload_json)",
    )
    .bind(folder)
    .bind(Utc::now().to_rfc3339())
    .bind(user_id)
    .bind(json!(ids).to_string())
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != ids.len() as u64 {
        return Err(bad("部分素材不存在、不属于当前工作区或内容无效"));
    }
    tx.commit().await?;
    Ok(ids)
}

pub async fn delete_if_unchanged(pool: &SqlitePool, asset: &AssetRow) -> Result<(), DbError> {
    let changed=sqlx::query("DELETE FROM assets WHERE id=? AND user_id=? AND COALESCE(status,'draft')=? AND CAST(updated_at AS TEXT)=? AND COALESCE(payload_json,'{}')=?")
        .bind(&asset.id).bind(&asset.user_id).bind(&asset.status).bind(&asset.updated_at).bind(&asset.payload_json)
        .execute(pool).await?;
    if changed.rows_affected() != 1 {
        return Err(DbError::Conflict("素材已变化，请刷新后重新核对".into()));
    }
    Ok(())
}
