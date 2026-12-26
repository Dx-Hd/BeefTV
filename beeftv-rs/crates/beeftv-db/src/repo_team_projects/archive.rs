use super::{ProjectError, Result, drawings};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::HashMap;
use uuid::Uuid;

pub struct Media {
    pub id: String,
    pub kind: String,
    pub mime: String,
    pub size: i64,
    pub width: i64,
    pub height: i64,
    pub duration_ms: i64,
    pub has_audio: bool,
    pub key: String,
    pub etag: String,
    pub endpoint: String,
    pub bucket: String,
    pub public_url: String,
}

pub struct Canvas {
    pub id: String,
    pub document: Value,
    pub drawings: Vec<(String, Value)>,
}

#[derive(Default)]
pub struct Plan {
    pub media: Vec<Media>,
    pub assets: Vec<Value>,
    pub canvases: Vec<Canvas>,
}

async fn receipt(
    db: &mut SqliteConnection,
    team: &str,
    member: &str,
    op: &str,
    hash: Option<&str>,
) -> Result<Option<Value>> {
    let record: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT content_hash,status,result_json,staging_json FROM team_canvas_imports
         WHERE team_id=? AND member_id=? AND operation_id=?",
    )
    .bind(team)
    .bind(member)
    .bind(op)
    .fetch_optional(db)
    .await?;
    let Some((prior, status, raw, staging)) = record else {
        return Ok(None);
    };
    if hash.is_some_and(|s| s != prior) {
        return Err(ProjectError::Conflict("操作编号已用于另一份归档"));
    }
    let mut result = if status == "committed" {
        serde_json::from_str::<Value>(&raw)?
    } else {
        if hash.is_some() {
            return Err(ProjectError::Conflict("原导入操作仍在暂存，请先核对"));
        }
        json!({"status":"staging","projectIds":[],"resourceIds":[],"assetIds":[]})
    };
    result["hasStaging"] =
        json!(!serde_json::from_str::<Vec<Value>>(&staging).is_ok_and(|a| a.is_empty()));
    Ok(Some(result))
}

pub async fn status(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    op: &str,
    hash: Option<&str>,
) -> Result<Option<Value>> {
    receipt(&mut *pool.acquire().await?, team, member, op, hash).await
}

/// 文件使用本次尝试独有的对象 ID。若另一请求已经提交，返回旧回执并让调用方回收本次对象。
pub async fn commit(
    pool: &SqlitePool,
    team: &str,
    member: &str,
    op: &str,
    hash: &str,
    plan: &mut Plan,
) -> Result<(Value, bool)> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let editable: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dxtv_team_members WHERE id=? AND team_id=?
        AND active=1 AND role IN ('admin','owner','member','editor'))",
    )
    .bind(member)
    .bind(team)
    .fetch_one(&mut *tx)
    .await?;
    if !editable {
        return Err(ProjectError::Conflict("成员权限已变化，导入未写入"));
    }
    if let Some(saved) = receipt(&mut tx, team, member, op, Some(hash)).await? {
        tx.commit().await?;
        return Ok((saved, false));
    }
    let now = Utc::now().to_rfc3339();
    let mut resources = Vec::new();
    let mut assets = Vec::new();
    let mut canvases = Vec::new();
    for item in &plan.media {
        sqlx::query("INSERT INTO resources
            (id,user_id,kind,status,provider,endpoint,bucket,object_key,public_url,mime_type,size,width,height,
            duration_ms,e_tag,created_at,updated_at) VALUES(?,?,?,'ready',?,?,?,?,?,?,?,?,?,?,?,?,?)")
            .bind(&item.id).bind(team).bind(&item.kind).bind(if item.bucket.is_empty(){"local"}else{"s3"})
            .bind(&item.endpoint).bind(&item.bucket).bind(&item.key).bind(&item.public_url).bind(&item.mime)
            .bind(item.size).bind(item.width).bind(item.height).bind(item.duration_ms).bind(&item.etag)
            .bind(&now).bind(&now).execute(&mut *tx).await?;
        resources.push(&item.id);
    }
    for doc in &plan.assets {
        let field = |key: &str| {
            doc[key]
                .as_str()
                .ok_or(ProjectError::Invalid("归档素材缺少必要信息"))
        };
        let id = field("id")?;
        sqlx::query("INSERT INTO assets(id,user_id,kind,category,status,title,payload_json,created_at,updated_at)
            VALUES(?,?,?,?,'confirmed',?,?,?,?)").bind(id).bind(team).bind(field("kind")?)
            .bind(doc["category"].as_str().unwrap_or("other")).bind(field("title")?).bind(doc.to_string())
            .bind(&now).bind(&now).execute(&mut *tx).await?;
        assets.push(id);
    }
    for canvas in &mut plan.canvases {
        drawings::insert_canvas(&mut tx, team, &canvas.id, &canvas.document).await?;
        let mut saved = HashMap::new();
        for (old, d) in &canvas.drawings {
            let id = d["drawingId"]
                .as_str()
                .ok_or(ProjectError::Invalid("归档中的画板缺少编号"))?;
            let row = drawings::store(&mut tx, team, &canvas.id, id, d).await?;
            saved.insert(old.clone(), row);
        }
        drawings::finish_drawings(&mut tx, team, &canvas.id, &mut canvas.document, &saved).await?;
        canvases.push(&canvas.id);
    }
    let result = json!({"status":"committed","projectIds":canvases,"assetIds":assets,"resourceIds":resources,"hasStaging":false});
    sqlx::query("INSERT INTO team_canvas_imports
        (id,team_id,member_id,operation_id,content_hash,status,result_json,staging_json,created_at,updated_at)
        VALUES(?,?,?,?,?,'committed',?,'[]',?,?)")
        .bind(Uuid::new_v4().to_string()).bind(team).bind(member).bind(op).bind(hash)
        .bind(result.to_string()).bind(&now).bind(&now).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((result, true))
}
