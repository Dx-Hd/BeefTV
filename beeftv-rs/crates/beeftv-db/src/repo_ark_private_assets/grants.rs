use super::*;

#[derive(FromRow)]
pub struct Grant {
    pub user_id: String,
    pub resource_id: String,
    pub scope_key: String,
    pub resource_tag: String,
    pub task_id: String,
}

// 主库只记不可逆的素材 ID 摘要和权限范围，原始上游 ID 留在所属工作区。
pub async fn remember(pool: &SqlitePool, digest: &str, scope: &str) -> Result<(), DbError> {
    sqlx::query("INSERT INTO rs_ark_asset_owners(asset_digest,scope_key) VALUES(?,?) ON CONFLICT DO NOTHING")
        .bind(digest).bind(scope).execute(pool).await?;
    Ok(())
}
pub async fn scopes(pool: &SqlitePool, digest: &str) -> Result<Vec<String>, DbError> {
    Ok(
        sqlx::query_scalar("SELECT scope_key FROM rs_ark_asset_owners WHERE asset_digest=?")
            .bind(digest)
            .fetch_all(pool)
            .await?,
    )
}
pub async fn active_resource(
    pool: &SqlitePool,
    owner: &str,
    scope: &str,
    asset: &str,
) -> Result<Option<(String, String)>, DbError> {
    Ok(sqlx::query_as(
        "SELECT resource_id,resource_tag FROM ark_private_asset_bindings
        WHERE user_id=? AND scope_key=? AND ark_asset_id=? AND status='active' LIMIT 1",
    )
    .bind(owner)
    .bind(scope)
    .bind(asset)
    .fetch_optional(pool)
    .await?)
}
pub async fn grant(pool: &SqlitePool, hash: &str, g: Grant) -> Result<(), DbError> {
    let now = Utc::now().timestamp();
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM rs_ark_source_grants WHERE expires_at<=? OR (scope_key=? AND user_id=? AND resource_id=?)")
        .bind(now).bind(&g.scope_key).bind(&g.user_id).bind(&g.resource_id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO rs_ark_source_grants(ticket_hash,user_id,resource_id,scope_key,resource_tag,task_id,expires_at)
        VALUES(?,?,?,?,?,?,?)").bind(hash).bind(g.user_id).bind(g.resource_id).bind(g.scope_key)
        .bind(g.resource_tag).bind(g.task_id).bind(now+3600).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
pub async fn resolve_grant(
    pool: &SqlitePool,
    hash: &str,
    resource: &str,
) -> Result<Option<Grant>, DbError> {
    Ok(sqlx::query_as("UPDATE rs_ark_source_grants AS g SET read_count=read_count+1
        WHERE g.ticket_hash=? AND g.resource_id=? AND g.expires_at>? AND g.read_count<4
        AND EXISTS(SELECT 1 FROM ark_private_asset_bindings b
            WHERE g.user_id=b.user_id AND g.scope_key=b.scope_key AND g.resource_tag=b.resource_tag
            AND g.resource_id=b.resource_id AND b.status IN ('creating','processing') AND b.sync_phase IN ('sent','polling'))
        RETURNING user_id,resource_id,scope_key,resource_tag,task_id")
        .bind(hash).bind(resource).bind(Utc::now().timestamp()).fetch_optional(pool).await?)
}

pub async fn start_review(
    pool: &SqlitePool,
    user: &str,
    task: &str,
    scope: &str,
    tag: &str,
) -> Result<(), DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let claim = sqlx::query(
        "INSERT INTO rs_ark_preparations(task_id,user_id,scope_key,request_tag) VALUES(?,?,?,?)
        ON CONFLICT(task_id) DO UPDATE SET task_id=excluded.task_id WHERE user_id=excluded.user_id
        AND scope_key=excluded.scope_key AND request_tag=excluded.request_tag",
    )
    .bind(task)
    .bind(user)
    .bind(scope)
    .bind(tag)
    .execute(&mut *tx)
    .await?;
    if claim.rows_affected() != 1 {
        return Err(conflict());
    }
    let running = sqlx::query(
        "UPDATE tasks SET stage='ark_asset_review',progress=20,updated_at=?
        WHERE user_id=? AND id=? AND status='running' AND coalesce(provider_request_id,'')=''",
    )
    .bind(Utc::now().to_rfc3339())
    .bind(user)
    .bind(task)
    .execute(&mut *tx)
    .await?;
    if running.rows_affected() != 1 {
        return Err(conflict());
    }
    tx.commit().await?;
    Ok(())
}
pub async fn preparing(pool: &SqlitePool, user: &str, task: &str) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM rs_ark_preparations WHERE task_id=? AND user_id=?)",
    )
    .bind(task)
    .bind(user)
    .fetch_one(pool)
    .await?)
}

/// 仅在模型派发之前、且已经登记了原始素材请求的任务可安全重入审核阶段。
pub async fn resume_reviews(pool: &SqlitePool) -> Result<(), DbError> {
    let native = crate::migration::NATIVE_TASK;
    sqlx::query(&format!("UPDATE tasks SET status='queued',stage='ark_asset_review',error_code='RETRY_AUTHORIZED',updated_at=?
        WHERE status='running' AND stage='ark_asset_review' AND coalesce(provider_request_id,'')=''
        AND {native} AND EXISTS(SELECT 1 FROM rs_ark_preparations p WHERE p.task_id=tasks.id AND p.user_id=tasks.user_id)"))
        .bind(Utc::now().to_rfc3339()).execute(pool).await?;
    Ok(())
}
