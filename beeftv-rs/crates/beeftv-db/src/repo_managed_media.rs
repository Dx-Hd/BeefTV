//! 个人受管媒体回执。首次发送前固定传输协议，恢复只读取已确认的原单。
use crate::{DbError, models::TaskRow};
use chrono::Utc;
use sqlx::{SqliteConnection, SqlitePool};

pub(crate) async fn ensure(conn: &mut SqliteConnection) -> Result<(), DbError> {
    for name in [
        "beef_reconcile_deadline",
        "image_job_id",
        "rs_managed_media_wire",
    ] {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name=?)",
        )
        .bind(name)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            sqlx::query(&format!("ALTER TABLE tasks ADD COLUMN {name} TEXT"))
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Transport {
    Envelope,
    Video,
    Speech,
}
impl Transport {
    fn value(self) -> &'static str {
        match self {
            Self::Envelope => "managed-media-v1",
            Self::Video => "legacy-video",
            Self::Speech => "legacy-speech",
        }
    }
}

pub async fn transport(pool: &SqlitePool, task: &TaskRow) -> Result<Option<Transport>, DbError> {
    let value: String = sqlx::query_scalar(
        "SELECT coalesce(rs_managed_media_wire,'') FROM tasks WHERE id=? AND user_id=?",
    )
    .bind(&task.id)
    .bind(&task.user_id)
    .fetch_one(pool)
    .await?;
    match value.as_str() {
        "" => Ok(None),
        "managed-media-v1" => Ok(Some(Transport::Envelope)),
        "legacy-video" => Ok(Some(Transport::Video)),
        "legacy-speech" => Ok(Some(Transport::Speech)),
        _ => Err(DbError::Conflict("无法识别原单媒体协议".into())),
    }
}

// UPDATE 的比较和写入是同一条语句。最早一份认领之外的执行者不得再次发送。
// 旧接口不接受客户端编号查询。在拿到网关编号之前中断时不能假定请求可重试。
pub async fn begin(pool: &SqlitePool, task: &TaskRow, wire: Transport) -> Result<bool, DbError> {
    let reference = if wire == Transport::Envelope {
        task.id.as_str()
    } else {
        ""
    };
    let saved = sqlx::query(
        "UPDATE tasks SET rs_managed_media_wire=?,provider_request_id=?,stage='submitting',updated_at=?
         WHERE id=? AND user_id=? AND type=? AND status='running' AND attempts=?
         AND coalesce(provider_request_id,'')='' AND coalesce(rs_managed_media_wire,'')=''
         AND coalesce(input_json,'')=? AND coalesce(prompt,'')=?"
    ).bind(wire.value()).bind(reference).bind(Utc::now().to_rfc3339()).bind(&task.id)
        .bind(&task.user_id).bind(&task.task_type).bind(task.attempts)
        .bind(&task.input_json).bind(&task.prompt).execute(pool).await?;
    Ok(saved.rows_affected() == 1)
}

#[derive(Default, Debug, sqlx::FromRow)]
pub struct Settlement {
    pub billing: Option<String>,
    pub usage: Option<String>,
    pub deadline: Option<String>,
    pub job: Option<String>,
}

/// 仅更新已通过原单编号核对的字段。上游未携带的结算字段保留原值。
pub async fn record(
    pool: &SqlitePool,
    task: &TaskRow,
    reference: &str,
    value: &Settlement,
) -> Result<Settlement, DbError> {
    if reference.is_empty() {
        return Err(DbError::Invalid("媒体回执缺少原单号".into()));
    }
    sqlx::query_as::<_,Settlement>(
        "UPDATE tasks SET beef_billing_state=coalesce(?1,beef_billing_state),
         beef_usage_state=coalesce(?2,beef_usage_state),beef_reconcile_deadline=coalesce(?3,beef_reconcile_deadline),
         image_job_id=coalesce(?4,image_job_id),updated_at=?5
         WHERE id=?6 AND user_id=?7 AND provider_request_id=?8 AND status IN ('running','cancelled')
         AND (?4 IS NULL OR coalesce(image_job_id,'')='' OR image_job_id=?4)
         RETURNING beef_billing_state billing,beef_usage_state usage,beef_reconcile_deadline deadline,image_job_id job"
    ).bind(value.billing.as_deref()).bind(value.usage.as_deref()).bind(value.deadline.as_deref())
        .bind(value.job.as_deref()).bind(Utc::now().to_rfc3339()).bind(&task.id).bind(&task.user_id)
        .bind(reference).fetch_optional(pool).await?.ok_or_else(||DbError::Conflict("官方媒体回执与原单不一致".into()))
}
