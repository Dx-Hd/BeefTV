use super::{Entry, LedgerError, Result, change_balance, settlement};
use crate::repo::MAX_POINTS;
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LedgerFilter {
    pub from: Option<DateTime<FixedOffset>>,
    pub until: Option<DateTime<FixedOffset>>,
    pub member_id: String,
    pub kind: String,
    pub event_id: String,
    pub page: i64,
    pub size: i64,
    pub snapshot: i64,
}

impl Default for LedgerFilter {
    fn default() -> Self {
        Self {
            from: None,
            until: None,
            member_id: String::new(),
            kind: String::new(),
            event_id: String::new(),
            page: 1,
            size: 20,
            snapshot: 0,
        }
    }
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct LedgerItem {
    id: String,
    kind: String,
    amount: i64,
    note: String,
    created_at: String,
    actor_name: String,
    member_id: String,
    member_name: String,
    source_event_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    effective_total: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    corrected_total: Option<i64>,
    balance_before: i64,
    balance_after: i64,
    task_id: String,
    task_status: String,
    canvas_id: String,
    canvas_title: String,
    canvas_available: bool,
    node_id: String,
    model_key: String,
    charge_status: String,
    charge_points: i64,
}

#[derive(Serialize)]
pub struct LedgerPage {
    items: Vec<LedgerItem>,
    total: i64,
    snapshot: i64,
}

pub async fn ledger(
    pool: &SqlitePool,
    principal: &super::Principal,
    team: &str,
    q: LedgerFilter,
) -> Result<LedgerPage> {
    if !(1..=100_000_000).contains(&q.page)
        || !(1..=100).contains(&q.size)
        || q.snapshot < 0
        || q.member_id.len() > 36
        || q.event_id.len() > 36
        || q.from.zip(q.until).is_some_and(|(a, b)| a >= b)
        || !matches!(
            q.kind.as_str(),
            "" | "grant"
                | "grant_correction"
                | "limit"
                | "reserve"
                | "settled"
                | "refunded"
                | "deduct"
        )
    {
        return Err(LedgerError::Invalid);
    }
    let mut tx = pool.begin().await?;
    principal.admin(&mut tx, Some(team)).await?;
    let workspace = principal.workspace();
    let snapshot = if q.snapshot > 0 {
        q.snapshot
    } else {
        sqlx::query_scalar(
            "SELECT COALESCE(MAX(rowid),0) FROM dxtv_team_point_events WHERE team_id=?",
        )
        .bind(team)
        .fetch_one(&mut *tx)
        .await?
    };
    let from = q.from.map(|v| v.to_rfc3339());
    let until = q.until.map(|v| v.to_rfc3339());
    let predicate = "e.team_id=?1 AND e.rowid<=?2 AND (?3='' OR e.kind=?3)
        AND (?4='' OR e.member_id=?4) AND (?5='' OR e.id=?5)
        AND (?6 IS NULL OR julianday(e.created_at)>=julianday(?6))
        AND (?7 IS NULL OR julianday(e.created_at)<julianday(?7))";
    let total = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM dxtv_team_point_events e WHERE {predicate}"
    ))
    .bind(team)
    .bind(snapshot)
    .bind(&q.kind)
    .bind(&q.member_id)
    .bind(&q.event_id)
    .bind(&from)
    .bind(&until)
    .fetch_one(&mut *tx)
    .await?;
    // 余额按实际入账顺序回溯，不能按筛选后的子集累加；关联表必须同时匹配团队。
    let rows=sqlx::query_as::<_,LedgerItem>(&format!(
        "WITH running AS (
          SELECT id,COALESCE(SUM(amount) OVER (ORDER BY rowid DESC ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING),0) later
          FROM dxtv_team_point_events WHERE team_id=?1
         )
         SELECT e.id,e.kind,e.amount,COALESCE(e.note,'') note,CAST(e.created_at AS TEXT) created_at,
          COALESCE(NULLIF(u.display_name,''),NULLIF(a.display_name,''),CASE WHEN e.actor_id=?8 THEN '工作区所有者' ELSE e.actor_id END) actor_name,
          COALESCE(e.member_id,'') member_id,COALESCE(m.display_name,'') member_name,
          COALESCE(e.source_event_id,'') source_event_id,e.corrected_total,
          b.balance-r.later-e.amount balance_before,b.balance-r.later balance_after,
          COALESCE(c.task_id,'') task_id,COALESCE(t.status,'') task_status,
          COALESCE(c.canvas_id,'') canvas_id,COALESCE(p.title,'') canvas_title,(p.id IS NOT NULL) canvas_available,
          COALESCE(c.node_id,'') node_id,COALESCE(c.model_key,'') model_key,COALESCE(c.status,'') charge_status,
          COALESCE(c.points,0) charge_points,
          CASE WHEN e.kind='grant' THEN e.amount+(SELECT COALESCE(SUM(x.amount),0)
            FROM dxtv_team_point_events x WHERE x.team_id=e.team_id AND x.source_event_id=e.id AND x.kind='grant_correction')
          END effective_total
         FROM dxtv_team_point_events e JOIN running r ON r.id=e.id
         JOIN dxtv_team_point_accounts b ON b.team_id=e.team_id
         LEFT JOIN dxtv_team_members m ON m.team_id=e.team_id AND m.id=e.member_id
         LEFT JOIN dxtv_team_members a ON a.team_id=e.team_id AND a.id=e.actor_id
         LEFT JOIN dxtv_team_users u ON u.id=e.actor_id
         LEFT JOIN dxtv_team_generation_charges c ON c.team_id=e.team_id AND c.id=e.charge_id AND c.id<>''
         LEFT JOIN canvas_projects p ON p.user_id=e.team_id AND p.id=c.canvas_id
         LEFT JOIN tasks t ON t.user_id=e.team_id AND t.id=c.task_id
         WHERE {predicate} ORDER BY e.created_at DESC,e.id DESC LIMIT ?9 OFFSET ?10"
    )).bind(team).bind(snapshot).bind(q.kind).bind(q.member_id).bind(q.event_id).bind(from).bind(until)
        .bind(workspace).bind(q.size).bind((q.page-1)*q.size).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(LedgerPage {
        items: rows,
        total,
        snapshot,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Correction {
    pub operation_id: String,
    pub expected_total: i64,
    pub corrected_total: i64,
    pub reason: String,
}

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionReceipt {
    id: String,
    team_id: String,
    actor_id: String,
    operation_id: String,
    kind: String,
    amount: i64,
    note: String,
    source_event_id: String,
    corrected_total: Option<i64>,
    created_at: String,
}

const RECEIPT:&str="SELECT id,team_id,actor_id,operation_id,kind,amount,COALESCE(note,'') note,
      COALESCE(source_event_id,'') source_event_id,corrected_total,CAST(created_at AS TEXT) created_at
      FROM dxtv_team_point_events WHERE team_id=? AND operation_id=?";

pub async fn correct_grant(
    pool: &SqlitePool,
    team: &str,
    principal: &super::Principal,
    source: &str,
    req: Correction,
) -> Result<CorrectionReceipt> {
    let operation = req.operation_id.trim();
    let note = req.reason.trim();
    if operation.is_empty()
        || operation.len() > 128
        || operation.chars().any(char::is_control)
        || note.is_empty()
        || note.chars().count() > 200
        || note.chars().any(char::is_control)
        || !(0..=MAX_POINTS).contains(&req.expected_total)
        || !(0..=MAX_POINTS).contains(&req.corrected_total)
        || req.expected_total == req.corrected_total
        || source.is_empty()
    {
        return Err(LedgerError::Invalid);
    }
    let amount = req.corrected_total - req.expected_total;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let actor = principal.admin(&mut tx, Some(team)).await?;
    let effective = sqlx::query_scalar::<_, i64>(
        "SELECT e.amount+(SELECT COALESCE(SUM(x.amount),0) FROM dxtv_team_point_events x
            WHERE x.team_id=e.team_id AND x.source_event_id=e.id AND x.kind='grant_correction')
         FROM dxtv_team_point_events e WHERE e.team_id=? AND e.id=? AND e.kind='grant'",
    )
    .bind(team)
    .bind(source)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(LedgerError::NotFound)?;
    if let Some(event) = sqlx::query_as::<_, CorrectionReceipt>(RECEIPT)
        .bind(team)
        .bind(operation)
        .fetch_optional(&mut *tx)
        .await?
    {
        if event.kind != "grant_correction"
            || event.source_event_id != source
            || event.actor_id != actor
            || event.amount != amount
            || event.corrected_total != Some(req.corrected_total)
            || event.note != note
        {
            return Err(LedgerError::OperationConflict);
        }
        tx.commit().await?;
        return Ok(event);
    }
    if effective != req.expected_total {
        return Err(LedgerError::GrantChanged);
    }
    settlement::reconcile(&mut tx, team).await?;
    change_balance(&mut tx, team, amount).await?;
    Entry {
        operation,
        kind: "grant_correction",
        actor,
        amount,
        note,
        member: "",
        charge: "",
        source,
        corrected: Some(req.corrected_total),
    }
    .record(&mut tx, team)
    .await?;
    let receipt = sqlx::query_as::<_, CorrectionReceipt>(RECEIPT)
        .bind(team)
        .bind(operation)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(receipt)
}
