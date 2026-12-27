use super::{Entry, LedgerError, Result, balance, settlement};
use crate::repo::MAX_POINTS;
use chrono::Utc;
use serde::Serialize;
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub member_id: String,
    pub limit: Option<i64>,
    pub limit_revision: i64,
    #[sqlx(skip)]
    pub settled: i64,
    #[sqlx(skip)]
    pub reserved: i64,
    #[sqlx(skip)]
    pub refunded: i64,
    #[sqlx(skip)]
    pub settled_capped: bool,
    #[sqlx(skip)]
    pub reserved_capped: bool,
    #[sqlx(skip)]
    pub refunded_capped: bool,
}

impl Usage {
    fn remaining(&self) -> Option<i64> {
        self.limit
            .map(|max| (max - self.settled - self.reserved).max(0))
    }

    fn add(&mut self, status: &str, points: i64) -> Result<()> {
        if !(0..=MAX_POINTS).contains(&points) {
            return Err(LedgerError::Overflow);
        }
        let (total, capped) = match status {
            "reserved" => (&mut self.reserved, &mut self.reserved_capped),
            "settled" => (&mut self.settled, &mut self.settled_capped),
            "refunded" => (&mut self.refunded, &mut self.refunded_capped),
            _ => return Err(LedgerError::Review),
        };
        *capped |= points > MAX_POINTS - *total;
        *total = (*total + points).min(MAX_POINTS);
        Ok(())
    }
}

pub(super) async fn usage(
    db: &mut SqliteConnection,
    team: &str,
    member: Option<&str>,
) -> Result<Vec<Usage>> {
    let mut rows = sqlx::query_as::<_, Usage>(
        "SELECT m.id member_id,l.point_limit AS [limit],COALESCE(l.revision,0) limit_revision
         FROM dxtv_team_members m LEFT JOIN dxtv_team_member_point_limits l
         ON l.team_id=m.team_id AND l.member_id=m.id
         WHERE m.team_id=? AND (? IS NULL OR m.id=?) ORDER BY m.created_at,m.id",
    )
    .bind(team)
    .bind(member)
    .bind(member)
    .fetch_all(&mut *db)
    .await?;
    if rows
        .iter()
        .any(|u| u.limit.is_some_and(|v| !(0..=MAX_POINTS).contains(&v)))
    {
        return Err(LedgerError::Overflow);
    }
    let positions: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.member_id.clone(), i))
        .collect();
    let charges: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT member_id,status,points FROM dxtv_team_generation_charges
         WHERE team_id=? AND (? IS NULL OR member_id=?)",
    )
    .bind(team)
    .bind(member)
    .bind(member)
    .fetch_all(db)
    .await?;
    for (id, status, points) in charges {
        if let Some(position) = positions.get(&id) {
            rows[*position].add(&status, points)?;
        }
    }
    Ok(rows)
}

pub async fn member_usage(
    pool: &SqlitePool,
    team: &str,
    principal: &super::Principal,
) -> Result<Vec<Usage>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let member = match principal.member_scope(&mut tx, team).await? {
        Some((id, false)) => Some(id),
        _ => None,
    };
    settlement::reconcile(&mut tx, team).await?;
    let result = usage(&mut tx, team, member).await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn set_limit(
    pool: &SqlitePool,
    team: &str,
    principal: &super::Principal,
    member: &str,
    limit: Option<i64>,
    revision: i64,
) -> Result<()> {
    if member.is_empty()
        || !(0..MAX_POINTS).contains(&revision)
        || limit.is_some_and(|v| !(0..=MAX_POINTS).contains(&v))
    {
        return Err(LedgerError::Invalid);
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let actor = principal.admin(&mut tx, Some(team)).await?;
    balance(&mut tx, team).await?;
    let (previous, actual): (Option<i64>, i64) = sqlx::query_as(
        "SELECT l.point_limit,COALESCE(l.revision,0) FROM dxtv_team_members m
         LEFT JOIN dxtv_team_member_point_limits l ON l.member_id=m.id AND l.team_id=m.team_id
         WHERE m.team_id=? AND m.id=?",
    )
    .bind(team)
    .bind(member)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(LedgerError::NotFound)?;
    if actual != revision {
        return Err(LedgerError::LimitChanged);
    }
    if previous != limit {
        let stamp = Utc::now().to_rfc3339();
        let written=sqlx::query(
            "INSERT INTO dxtv_team_member_point_limits(member_id,team_id,point_limit,revision,created_at,updated_at)
             VALUES(?,?,?,?,?,?) ON CONFLICT(member_id) DO UPDATE SET
             point_limit=excluded.point_limit,revision=excluded.revision,updated_at=excluded.updated_at
             WHERE team_id=excluded.team_id AND revision=?",
        ).bind(member).bind(team).bind(limit).bind(revision+1).bind(&stamp).bind(&stamp).bind(revision)
            .execute(&mut *tx).await?;
        if written.rows_affected() != 1 {
            return Err(LedgerError::LimitChanged);
        }
        let display = |v: Option<i64>| v.map_or_else(|| "不限".into(), |n| n.to_string());
        let note = format!(
            "累计积分上限由{}调整为{}",
            display(previous),
            display(limit)
        );
        let op = format!("member-limit:{}", Uuid::new_v4());
        Entry {
            operation: &op,
            kind: "limit",
            actor,
            amount: 0,
            note: &note,
            member,
            charge: "",
            source: "",
            corrected: None,
        }
        .record(&mut tx, team)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Availability {
    pub required: i64,
    pub team_balance: i64,
    pub member_remaining: Option<i64>,
    pub available: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortage: Option<&'static str>,
}

async fn evaluate(
    db: &mut SqliteConnection,
    team: &str,
    member: &str,
    required: i64,
    write: bool,
) -> Result<Availability> {
    if !(0..=MAX_POINTS).contains(&required) {
        return Err(LedgerError::Invalid);
    }
    let role: String = sqlx::query_scalar(
        "SELECT role FROM dxtv_team_members WHERE team_id=? AND id=? AND active=1",
    )
    .bind(team)
    .bind(member)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(LedgerError::Forbidden)?;
    if !matches!(role.as_str(), "owner" | "admin" | "editor" | "member")
        && (write || role != "viewer")
    {
        return Err(LedgerError::Forbidden);
    }
    settlement::reconcile(db, team).await?;
    let team_balance = balance(db, team).await?;
    let member_remaining = usage(db, team, Some(member))
        .await?
        .first()
        .ok_or(LedgerError::Forbidden)?
        .remaining();
    let available = member_remaining.map_or(team_balance, |left| team_balance.min(left));
    let shortage = match (
        required > team_balance,
        member_remaining.is_some_and(|left| required > left),
    ) {
        (true, true) => Some("both"),
        (true, false) => Some("team"),
        (false, true) => Some("member"),
        _ => None,
    };
    Ok(Availability {
        required,
        team_balance,
        member_remaining,
        available,
        shortage,
    })
}

pub async fn available(
    pool: &SqlitePool,
    team: &str,
    principal: &super::Principal,
    member: &str,
    required: i64,
) -> Result<Availability> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if principal.member_scope(&mut tx, team).await?.is_some_and(|(id, _)| id != member) {
        return Err(LedgerError::Forbidden);
    }
    let result = evaluate(&mut tx, team, member, required, false).await?;
    tx.commit().await?;
    Ok(result)
}

/// 任务预留前必须在同一写事务里复核，不能复用报价阶段的可用额度。
pub async fn check_budget(
    tx: &mut SqliteConnection,
    team: &str,
    member: &str,
    required: i64,
) -> Result<()> {
    match evaluate(tx, team, member, required, true).await?.shortage {
        Some("member") => Err(LedgerError::Quota),
        Some(_) => Err(LedgerError::Funds),
        None => Ok(()),
    }
}
