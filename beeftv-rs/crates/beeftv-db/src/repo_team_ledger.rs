//! 团队积分使用团队 ID 分账。预留时扣减可用余额，结算只记状态，退款才回增余额。

mod authority;
mod history;
pub mod jobs;
mod schema;
mod settlement;
mod usage;

pub use authority::Principal;
pub use history::{Correction, LedgerFilter, correct_grant, ledger};
pub use schema::ensure_schema;
pub use settlement::{CostFilter, generation_costs, resolve_generation};
pub(crate) use settlement::{charge_fingerprint, finalize_art};
pub use usage::{Availability, available, check_budget, member_usage, set_limit};

use crate::{models::{TeamMemberRow, TeamPointEventRow, TeamRow}, repo::MAX_POINTS};
use chrono::Utc;
use serde::Serialize;
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    #[error("积分请求参数无效")]
    Invalid,
    #[error("团队、成员或流水不存在")]
    NotFound,
    #[error("无权执行此项积分操作")]
    Forbidden,
    #[error("积分操作编号已用于其他操作")]
    OperationConflict,
    #[error("原发放单已变更，请刷新流水后重试")]
    GrantChanged,
    #[error("团队可用余额不足，无法扣回这笔积分")]
    CorrectionFunds,
    #[error("成员积分上限已变化，请刷新后重试")]
    LimitChanged,
    #[error("积分金额超出允许范围")]
    Overflow,
    #[error("团队可用积分不足")]
    Funds,
    #[error("成员累计积分额度不足")]
    Quota,
    #[error("任务仍在处理或结算状态已变化，请刷新后核对")]
    Review,
    #[error("积分账本读写失败")]
    Sql(#[from] sqlx::Error),
}

type Result<T> = std::result::Result<T, LedgerError>;

async fn balance(db: &mut SqliteConnection, team: &str) -> Result<i64> {
    let amount = sqlx::query_scalar("SELECT balance FROM dxtv_team_point_accounts WHERE team_id=?")
        .bind(team)
        .fetch_optional(db)
        .await?
        .ok_or(LedgerError::NotFound)?;
    if !(0..=MAX_POINTS).contains(&amount) {
        return Err(LedgerError::Overflow);
    }
    Ok(amount)
}

// 团队总积分还包含已预留金额。发放和更正都要给可能的退款保留空间。
pub(super) async fn fits_balance(
    db: &mut SqliteConnection,
    team: &str,
    next: i64,
) -> std::result::Result<bool, sqlx::Error> {
    let held: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(points),0) FROM dxtv_team_generation_charges WHERE team_id=? AND status='reserved'",
    ).bind(team).fetch_one(db).await?;
    Ok((0..=MAX_POINTS).contains(&held) && (0..=MAX_POINTS - held).contains(&next))
}

async fn change_balance(db: &mut SqliteConnection, team: &str, delta: i64) -> Result<()> {
    let before = balance(db, team).await?;
    let after = before.checked_add(delta).ok_or(LedgerError::Overflow)?;
    if after < 0 {
        return Err(LedgerError::CorrectionFunds);
    }
    if delta > 0 && !fits_balance(db, team, after).await? {
        return Err(LedgerError::Overflow);
    }
    if sqlx::query(
        "UPDATE dxtv_team_point_accounts SET balance=?,updated_at=? WHERE team_id=? AND balance=?",
    )
    .bind(after)
    .bind(Utc::now().to_rfc3339())
    .bind(team)
    .bind(before)
    .execute(db)
    .await?
    .rows_affected()
        != 1
    {
        return Err(LedgerError::GrantChanged);
    }
    Ok(())
}

struct Entry<'a> {
    operation: &'a str,
    kind: &'a str,
    actor: &'a str,
    amount: i64,
    note: &'a str,
    member: &'a str,
    charge: &'a str,
    source: &'a str,
    corrected: Option<i64>,
}

impl Entry<'_> {
    async fn record(&self, db: &mut SqliteConnection, team: &str) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let inserted = sqlx::query(
            "INSERT INTO dxtv_team_point_events
             (id,team_id,operation_id,actor_id,member_id,charge_id,kind,amount,note,source_event_id,corrected_total,created_at)
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(team_id,operation_id) DO NOTHING",
        ).bind(&id).bind(team).bind(self.operation).bind(self.actor).bind(self.member).bind(self.charge)
            .bind(self.kind).bind(self.amount).bind(self.note).bind(self.source).bind(self.corrected)
            .bind(Utc::now().to_rfc3339()).execute(db).await?;
        if inserted.rows_affected() == 0 {
            return Err(LedgerError::OperationConflict);
        }
        Ok(id)
    }
}

pub(crate) async fn reserve_art(
    db: &mut SqliteConnection, team: &str, member: &str, charge: &str, points: i64,
) -> Result<()> {
    check_budget(db, team, member, points).await?;
    change_balance(db, team, -points).await?;
    Entry {
        operation: &format!("generation-reserve:{charge}"),
        kind: "reserve", actor: member, amount: -points, note: "",
        member, charge, source: "", corrected: None,
    }.record(db, team).await?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PointAccount {
    pub team_id: String,
    pub balance: i64,
}

#[derive(Serialize)]
pub struct PointView {
    pub account: PointAccount,
    pub events: Vec<TeamPointEventRow>,
}

async fn read_account(
    db: &mut SqliteConnection,
    team: &str,
    member_view: bool,
) -> Result<PointView> {
    settlement::reconcile(db, team).await?;
    let account = PointAccount {
        team_id: team.to_owned(),
        balance: balance(db, team).await?,
    };
    let mut events = sqlx::query_as::<_, TeamPointEventRow>(
        "SELECT id,team_id,operation_id,actor_id,COALESCE(member_id,'') member_id,kind,amount,
         COALESCE(note,'') note,CAST(created_at AS TEXT) created_at FROM dxtv_team_point_events
         WHERE team_id=? ORDER BY created_at DESC,id DESC LIMIT 100",
    )
    .bind(team)
    .fetch_all(db)
    .await?;
    for event in &mut events {
        event.member_id.clear();
        if member_view {
            event.actor_id.clear();
            event.operation_id.clear();
            event.note.clear();
        }
    }
    Ok(PointView { account, events })
}

pub async fn teams(pool: &SqlitePool, actor: &Principal) -> Result<Vec<TeamRow>> {
    let mut tx = pool.begin().await?;
    actor.admin(&mut tx, None).await?;
    let teams = crate::repo_team::teams_in(&mut tx, actor.workspace()).await?;
    tx.commit().await?;
    Ok(teams)
}

pub async fn account(pool: &SqlitePool, team: &str, actor: &Principal) -> Result<PointView> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let member_view = actor.member_scope(&mut tx, team).await?.is_some();
    let result = read_account(&mut tx, team, member_view).await?;
    tx.commit().await?;
    Ok(result)
}

pub async fn administration(
    pool: &SqlitePool,
    team: &str,
    actor: &Principal,
) -> Result<(PointView, Vec<usage::Usage>, Vec<TeamMemberRow>)> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    actor.admin(&mut tx, Some(team)).await?;
    let members = crate::repo_team::members_in(&mut tx, team).await?;
    let points = read_account(&mut tx, team, false).await?;
    let totals = usage::usage(&mut tx, team, None).await?;
    tx.commit().await?;
    Ok((points, totals, members))
}

pub(super) async fn reconcile_for_grant(
    db: &mut SqliteConnection,
    team: &str,
) -> std::result::Result<(), crate::DbError> {
    settlement::reconcile(db, team)
        .await
        .map_err(|err| match err {
            LedgerError::Sql(sql) => crate::DbError::Sqlx(sql),
            other => crate::DbError::Conflict(other.to_string()),
        })
}
