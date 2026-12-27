use super::{Entry, LedgerError, Result, change_balance};
use crate::repo::MAX_POINTS;
use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection, SqlitePool};

mod receipts;
pub(crate) use receipts::charge_fingerprint;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CostFilter {
    pub offset: i64,
    pub member_id: String,
    pub from: Option<DateTime<FixedOffset>>,
    pub until: Option<DateTime<FixedOffset>>,
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Charge {
    id: String,
    team_id: String,
    member_id: String,
    task_id: String,
    canvas_id: String,
    node_id: String,
    kind: String,
    model_key: String,
    resolution: String,
    aspect_ratio: String,
    generate_audio: bool,
    has_mask: bool,
    transparent_background: bool,
    quality: String,
    audio_voice: String,
    audio_format: String,
    audio_speed: String,
    audio_pitch: String,
    audio_volume: String,
    text_characters: i64,
    points_per_thousand: i64,
    duration_ms: i64,
    points: i64,
    points_per_second: i64,
    status: String,
    rate_revision: i64,
    config_revision: i64,
    canvas_revision: i64,
    created_at: String,
    updated_at: String,
}

#[derive(FromRow)]
struct Review {
    #[sqlx(flatten)]
    charge: Charge,
    route_run: i64,
    api_cost_micros: i64,
    api_cost_micros_per_sec: i64,
    api_cost_micros_per_thousand: i64,
    image_reference_key: String,
    task_status: String,
    task_route: Option<i64>,
    usage: Option<String>,
    billing: Option<String>,
    provider_request_id: String,
    not_started: bool,
    stage: String,
    migration_hold: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cost {
    charge: Charge,
    api_cost_micros: Option<i64>,
    api_cost_micros_per_second: Option<i64>,
    api_cost_micros_per_thousand: Option<i64>,
    image_reference: bool,
    reference_images: usize,
    task_status: String,
    reviewable: bool,
}

const REVIEW:&str="SELECT c.id,c.team_id,c.member_id,c.task_id,c.canvas_id,c.node_id,c.kind,
    c.model_key,c.resolution,c.aspect_ratio,c.generate_audio,c.has_mask,c.transparent_background,c.quality,
    c.audio_voice,c.audio_format,c.audio_speed,c.audio_pitch,c.audio_volume,c.text_characters,
    c.points_per_thousand,c.duration_ms,c.points,c.points_per_second,c.status,c.rate_revision,
    c.config_revision,c.canvas_revision,CAST(c.created_at AS TEXT) created_at,CAST(c.updated_at AS TEXT) updated_at,
    c.route_run,c.api_cost_micros,c.api_cost_micros_per_sec,c.api_cost_micros_per_thousand,c.image_reference_key,
    COALESCE(t.status,'') task_status,t.route_run task_route,LOWER(TRIM(t.beef_usage_state)) usage,
    LOWER(TRIM(t.beef_billing_state)) billing,COALESCE(t.provider_request_id,'') provider_request_id,
    (t.started_at IS NULL) not_started,COALESCE(t.stage,'') stage,
    EXISTS(SELECT 1 FROM rs_legacy_holds h WHERE h.kind='charge' AND h.owner_id=c.team_id AND h.identity=c.id) migration_hold
    FROM dxtv_team_generation_charges c LEFT JOIN tasks t ON t.id=c.task_id AND t.user_id=c.team_id
    WHERE c.team_id=?";

impl Review {
    fn ready(&self) -> bool {
        !self.migration_hold && self.charge.status == "reserved"
            && matches!(
                self.charge.kind.as_str(),
                "image" | "video" | "audio" | "text" | "upscale" | "transcription"
            )
            && self.task_route == Some(self.route_run)
            && !matches!(self.usage.as_deref(), Some("pending" | "reserved"))
            && !matches!(
                self.billing.as_deref(),
                Some("" | "reserved" | "precharged")
            )
    }

    fn reviewable(&self) -> bool {
        self.ready() && matches!(self.task_status.as_str(), "failed" | "cancelled")
    }

    fn cost(self) -> Cost {
        let media = matches!(
            self.charge.kind.as_str(),
            "image" | "audio" | "video" | "upscale"
        );
        let known = media || self.charge.kind == "art-critique";
        let image_reference = self.charge.kind == "image" && !self.image_reference_key.is_empty();
        let reference_images = self
            .image_reference_key
            .split_once(':')
            .filter(|(_, hash)| hash.len() == 64)
            .and_then(|(n, _)| n.parse().ok())
            .unwrap_or(0);
        Cost {
            reviewable: self.reviewable(),
            charge: self.charge,
            task_status: self.task_status,
            api_cost_micros: known.then_some(self.api_cost_micros),
            api_cost_micros_per_second: media.then_some(self.api_cost_micros_per_sec),
            api_cost_micros_per_thousand: media.then_some(self.api_cost_micros_per_thousand),
            image_reference,
            reference_images,
        }
    }
}

pub async fn generation_costs(pool: &SqlitePool, team: &str, actor: &super::Principal, q: CostFilter) -> Result<Vec<Cost>> {
    if !(0..=10_000_000).contains(&q.offset)
        || q.member_id.len() > 36
        || q.from.zip(q.until).is_some_and(|(a, b)| a >= b)
    {
        return Err(LedgerError::Invalid);
    }
    let mut tx = pool.begin().await?;
    actor.admin(&mut tx, Some(team)).await?;
    let rows=sqlx::query_as::<_,Review>(&format!(
        "{REVIEW} AND (?2='' OR c.member_id=?2)
          AND (?3 IS NULL OR julianday(c.created_at)>=julianday(?3))
          AND (?4 IS NULL OR julianday(c.created_at)<julianday(?4))
          ORDER BY (c.status='reserved') DESC,CASE WHEN c.status='reserved' THEN c.created_at END ASC,
            c.created_at DESC,c.id DESC LIMIT 100 OFFSET ?5"
    )).bind(team).bind(q.member_id).bind(q.from.map(|v|v.to_rfc3339()))
        .bind(q.until.map(|v|v.to_rfc3339())).bind(q.offset).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(Review::cost).collect())
}

async fn has_table(db: &mut SqliteConnection, table: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
    )
    .bind(table)
    .fetch_one(db)
    .await?)
}

// 旧 Go 数据库可能另有正在发送或正在恢复的请求。缺少专属凭证时不代替文本、转写和评审服务批准退款。
async fn refund_allowed(db: &mut SqliteConnection, row: &Review, automatic: bool) -> Result<bool> {
    if !matches!(
        row.charge.kind.as_str(),
        "image" | "video" | "audio" | "upscale"
    ) {
        return Ok(false);
    }
    let team = &row.charge.team_id;
    let task = &row.charge.task_id;
    let confirmed = row.billing.as_deref() == Some("refunded");
    if has_table(db, "image_submissions").await? {
        let blocked:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM image_submissions s LEFT JOIN route_attempts a ON a.id=s.attempt_id
             WHERE s.task_id=? AND s.user_id=? AND (a.id IS NULL OR a.route_run=?) AND (
             (s.team_send_token<>'' AND julianday(s.team_send_expires_at)>julianday('now')) OR
             (?=0 AND s.team_send_state<>'' AND s.team_send_state<>'not_sent')))",
        ).bind(task).bind(team).bind(row.route_run).bind(confirmed).fetch_one(&mut *db).await?;
        let recovering: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=? AND user_id=? AND
             (lease_owner LIKE 'manual-recovery:%' AND julianday(lease_expires_at)>julianday('now')
             OR (? AND COALESCE(image_job_id,'')<>'')))",
        )
        .bind(task)
        .bind(team)
        .bind(automatic && !confirmed)
        .fetch_one(&mut *db)
        .await?;
        if blocked || recovering {
            return Ok(false);
        }
    }
    if confirmed || !automatic {
        return Ok(true);
    }
    if !row.provider_request_id.is_empty()
        || !(row.stage == "请求尚未提交" || (row.task_status == "cancelled" && row.not_started))
    {
        return Ok(false);
    }
    if has_table(db, "route_attempts").await?
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM route_attempts WHERE task_id=? AND route_run=?
         AND (dispatch_state IN ('accepted','submission_unknown') OR provider_request_id<>''))",
        )
        .bind(task)
        .bind(row.route_run)
        .fetch_one(&mut *db)
        .await?
    {
        return Ok(false);
    }
    if has_table(db,"api_call_logs").await? && sqlx::query_scalar::<_,bool>(
        "SELECT EXISTS(SELECT 1 FROM api_call_logs WHERE task_id=? AND user_id=? AND request_kind='create' AND method='POST')",
    ).bind(task).bind(team).fetch_one(db).await? {
        return Ok(false);
    }
    Ok(true)
}

async fn finalize(
    db: &mut SqliteConnection,
    charge: &mut Charge,
    status: &str,
    op: &str,
    actor: &str,
    note: &str,
) -> Result<()> {
    if !(0..=MAX_POINTS).contains(&charge.points) {
        return Err(LedgerError::Overflow);
    }
    let stamp = Utc::now().to_rfc3339();
    let result = sqlx::query(
        "UPDATE dxtv_team_generation_charges SET status=?,updated_at=?
         WHERE id=? AND team_id=? AND status='reserved'",
    )
    .bind(status)
    .bind(&stamp)
    .bind(&charge.id)
    .bind(&charge.team_id)
    .execute(&mut *db)
    .await?;
    if result.rows_affected() != 1 {
        return Err(LedgerError::Review);
    }
    let amount = if status == "refunded" {
        change_balance(db, &charge.team_id, charge.points).await?;
        charge.points
    } else {
        0
    };
    Entry {
        operation: op,
        kind: status,
        actor,
        amount,
        note,
        member: &charge.member_id,
        charge: &charge.id,
        source: "",
        corrected: None,
    }
    .record(db, &charge.team_id)
    .await?;
    charge.status = status.to_owned();
    charge.updated_at = stamp;
    Ok(())
}

async fn sync_failure(
    db: &mut SqliteConnection,
    t: &crate::models::TaskRow,
    c: &Charge,
) -> Result<()> {
    let node:Option<i64>=sqlx::query_scalar(
        "SELECT CAST(n.key AS INTEGER) FROM canvas_projects p, json_each(p.payload_json,'$.nodes') n
        WHERE p.user_id=? AND p.id=? AND n.value->>'id'=? AND n.value->>'$.metadata.taskId'=?
        AND COALESCE(n.value->>'$.metadata.taskStatus','')<>?")
        .bind(&c.team_id).bind(&c.canvas_id).bind(&c.node_id).bind(&t.id).bind(&t.status).fetch_optional(&mut *db).await?;
    let Some(idx) = node else { return Ok(()) };
    let prefix = format!("$.nodes[{idx}].metadata");
    let verdict = t.disposition().0;
    sqlx::query("UPDATE canvas_projects SET payload_json=json_set(payload_json,?,'error',?,?,?,json(?),?,?,?,?),
        revision=revision+1,updated_at=? WHERE user_id=? AND id=?")
        .bind(format!("{prefix}.status")).bind(format!("{prefix}.taskStatus")).bind(&t.status)
        .bind(format!("{prefix}.taskOutcome")).bind(serde_json::json!(verdict).to_string())
        .bind(format!("{prefix}.taskError")).bind(&t.error).bind(format!("{prefix}.taskErrorCode")).bind(&t.error_code)
        .bind(Utc::now().to_rfc3339()).bind(&c.team_id).bind(&c.canvas_id).execute(db).await?;
    Ok(())
}

// Only the review-specific send token or a still-unsent reservation may settle
// this category. The generic media reconciliation deliberately excludes it.
pub(crate) async fn finalize_art(
    db: &mut SqliteConnection, team: &str, member: &str, charge: &str, refund: bool,
) -> Result<()> {
    let mut row = sqlx::query_as::<_, Review>(&format!(
        "{REVIEW} AND c.id=? AND c.member_id=? AND c.kind='art-critique' AND c.status='reserved'"
    ))
    .bind(team).bind(charge).bind(member).fetch_optional(&mut *db).await?
    .ok_or(LedgerError::Review)?;
    if row.migration_hold {
        return Err(LedgerError::Review);
    }
    let status = if refund { "refunded" } else { "settled" };
    finalize(db, &mut row.charge, status, &format!("generation-{status}:{charge}"), member, "").await
}

async fn automatic(db: &mut SqliteConnection, row: &mut Review) -> Result<bool> {
    if !row.ready()
        || !matches!(
            row.task_status.as_str(),
            "succeeded" | "failed" | "cancelled"
        )
    {
        return Ok(false);
    }
    let refunded = row.billing.as_deref() == Some("refunded");
    let native: Option<bool> = sqlx::query_scalar(
        "SELECT bind FROM rs_team_jobs WHERE team_id=? AND member_id=? AND task_id=?",
    )
    .bind(&row.charge.team_id)
    .bind(&row.charge.member_id)
    .bind(&row.charge.task_id)
    .fetch_optional(&mut *db)
    .await?;
    let status = if let Some(bound) = native {
        let task = sqlx::query_as::<_, crate::models::TaskRow>(&format!(
            "{} WHERE user_id=? AND id=?",
            crate::repo::TASK_SELECT
        ))
        .bind(&row.charge.team_id)
        .bind(&row.charge.task_id)
        .fetch_one(&mut *db)
        .await?;
        if bound && task.status != "succeeded" {
            sync_failure(db, &task, &row.charge).await?
        }
        // 只有本服务的明确回执才可用于自动结算。超时、交付待取回、取消待确认均保留预留。
        match task.status.as_str() {
            "succeeded" if !refunded => "settled",
            "cancelled"
                if task.provider_cancel_status == "confirmed"
                    || (task.provider_cancel_status.is_empty()
                        && task.provider_request_id.is_empty()
                        && task.error_code.is_empty()
                        && task.result_json.is_empty()) =>
            {
                "refunded"
            }
            "failed"
                if task.error_code == "UPSTREAM_FAILED"
                    || (task.provider_request_id.is_empty()
                        && matches!(
                            task.error_code.as_str(),
                            "REQUEST_NOT_SENT"
                                | "CONFIG_INVALID"
                                | "PROVIDER_NOT_CONFIGURED"
                                | "MODEL_NOT_CONFIGURED"
                                | "PLUGIN_NOT_FOUND"
                                | "KEY_DECRYPT_FAILED"
                                | "UPSTREAM_400"
                                | "UPSTREAM_401"
                                | "UPSTREAM_403"
                                | "UPSTREAM_422"
                                | "UPSTREAM_429"
                        )) =>
            {
                "refunded"
            }
            _ => return Ok(false),
        }
    } else if matches!(row.charge.kind.as_str(), "text" | "transcription") {
        let Some(verdict) = receipts::verdict(db, row).await? else {
            return Ok(false);
        };
        verdict
    } else if !refunded
        && (row.task_status == "succeeded"
            || row.billing.as_deref() == Some("settled")
            || row.usage.as_deref() == Some("completed"))
    {
        "settled"
    } else if row.task_status != "succeeded" && refund_allowed(db, row, true).await? {
        "refunded"
    } else {
        return Ok(false);
    };
    let op = format!("generation-{status}:{}", row.charge.id);
    let actor = row.charge.member_id.clone();
    finalize(db, &mut row.charge, status, &op, &actor, "").await?;
    Ok(true)
}

pub(super) async fn reconcile(db: &mut SqliteConnection, team: &str) -> Result<()> {
    let rows=sqlx::query_as::<_,Review>(&format!(
        "{REVIEW} AND c.status='reserved' AND c.kind IN ('image','video','audio','upscale','text','transcription')
         AND t.route_run=c.route_run AND t.status IN ('succeeded','failed','cancelled')"
    )).bind(team).fetch_all(&mut *db).await?;
    for mut row in rows {
        automatic(db, &mut row).await?;
    }
    Ok(())
}

pub async fn resolve_generation(
    pool: &SqlitePool,
    team: &str,
    id: &str,
    principal: &super::Principal,
    status: &str,
    note: &str,
) -> Result<Charge> {
    let note = note.trim();
    if !matches!(status, "settled" | "refunded")
        || id.is_empty()
        || id.len() > 80
        || note.is_empty()
        || note.chars().count() > 200
        || note.chars().any(char::is_control)
    {
        return Err(LedgerError::Invalid);
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let actor = principal.admin(&mut tx, Some(team)).await?;
    super::balance(&mut tx, team).await?;
    let mut row = sqlx::query_as::<_, Review>(&format!("{REVIEW} AND c.id=?"))
        .bind(team)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(LedgerError::NotFound)?;
    let op = format!("generation-manual:{id}");
    let previous: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT actor_id,kind,COALESCE(note,''),COALESCE(charge_id,'') FROM dxtv_team_point_events
         WHERE team_id=? AND operation_id=?",
    )
    .bind(team)
    .bind(&op)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((who, kind, why, charge_id)) = previous {
        if who != actor
            || kind != status
            || why != note
            || row.charge.status != status
            || charge_id != id
        {
            return Err(LedgerError::OperationConflict);
        }
    } else {
        if automatic(&mut tx, &mut row).await? {
            tx.commit().await?;
            return Err(LedgerError::Review);
        }
        if !row.reviewable()
            || (status == "refunded" && !refund_allowed(&mut tx, &row, false).await?)
        {
            return Err(LedgerError::Review);
        }
        finalize(&mut tx, &mut row.charge, status, &op, actor, note).await?;
    }
    tx.commit().await?;
    Ok(row.charge)
}
