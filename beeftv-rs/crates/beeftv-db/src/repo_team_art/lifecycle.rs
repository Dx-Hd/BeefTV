use super::receipts::{history, payload, stored};
use super::*;
use crate::repo_team_ledger;

/// A token is returned to the winning dispatcher only. A lost connection after
/// this commit must never lead to a second upstream request.
pub struct SendToken {
    pub task_id: String,
    run: Run,
    stage_id: String,
    token: String,
}

pub async fn claim(
    pool: &SqlitePool,
    actor: &Actor,
    r: &Request,
    p: &Prepared,
) -> Result<Option<SendToken>> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    actor.check(&mut tx, true).await?;
    verify_schema(&mut tx).await?;
    let (run, stage, _) = stored(&mut tx, actor, r).await?.ok_or(Error::Missing)?;
    if stage.state != "ready" {
        return Ok(None);
    }
    stage.mutable(&mut tx).await?;
    if !run.admissible(actor, r, &p.quote)
        || stage.quote(&run) != p.quote
        || stage.request_sha256 != p.request_sha256
        || stage.target_sha256 != p.target_sha256
        || stage.headers_sha256 != p.headers_sha256
    {
        return Err(Error::Changed);
    }
    let title = p.recheck(&mut tx, actor, r).await?;
    let prefix = history(&mut tx, &run, Some(&title)).await?;
    if !prefix.last.is_some_and(|(last, _)| last == *r) {
        return Err(Error::Review);
    }
    let token = Uuid::new_v4().to_string();
    let changed = sqlx::query(
        "UPDATE dxtv_team_art_critique_stages SET state='sending',send_token=?,updated_at=?
        WHERE team_id=? AND id=? AND state='ready' AND send_token=''",
    )
    .bind(&token)
    .bind(Utc::now().to_rfc3339())
    .bind(&actor.team)
    .bind(&stage.id)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Review);
    }
    tx.commit().await?;
    Ok(Some(SendToken {
        task_id: stage.task_id,
        run,
        stage_id: stage.id,
        token,
    }))
}

async fn settle(db: &mut SqliteConnection, stage: &Stage, refund: bool, now: &str) -> Result<()> {
    let updated=sqlx::query("UPDATE tasks SET status=?,updated_at=?,completed_at=?,progress=?
        WHERE id=? AND user_id=? AND type='team_art_critique' AND status='art_critique_pending' AND route_run=1")
        .bind(if refund{"cancelled"}else{"succeeded"}).bind(now).bind(now).bind(if refund{0}else{100})
        .bind(&stage.task_id).bind(&stage.team_id).execute(&mut *db).await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Review);
    }
    repo_team_ledger::finalize_art(db, &stage.team_id, &stage.member_id, &stage.charge_id, refund)
        .await?;
    Ok(())
}

pub async fn finish(pool: &SqlitePool, send: SendToken, response: Option<Value>) -> Result<Value> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    verify_schema(&mut tx).await?;
    let run = send.run;
    let mut stage = sqlx::query_as::<_, Stage>(
        "SELECT * FROM dxtv_team_art_critique_stages WHERE id=? AND team_id=?
        AND member_id=? AND run_id=? AND state='sending' AND send_token=?",
    )
    .bind(&send.stage_id)
    .bind(&run.team_id)
    .bind(&run.member_id)
    .bind(&run.id)
    .bind(&send.token)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Review)?;
    stage.mutable(&mut tx).await?;
    stage.view(&mut tx, &run).await?;
    stage.send_token.clear();
    let now = Utc::now().to_rfc3339();
    if let Some(view) = response.filter(|resp| payload(resp, &stage.name).is_ok()) {
        stage.state = "received".into();
        stage.response_json = go_json(&view)?;
        stage.response_sha256 = digest(&stage.response_json);
        settle(&mut tx, &stage, false, &now).await?;
        sqlx::query(
            "UPDATE dxtv_team_art_critique_runs SET status='cancelled',updated_at=?
            WHERE id=? AND team_id=? AND status='review'",
        )
        .bind(&now)
        .bind(&run.id)
        .bind(&run.team_id)
        .execute(&mut *tx)
        .await?;
    } else {
        stage.state = "unknown".into();
    }
    let changed=sqlx::query("UPDATE dxtv_team_art_critique_stages SET state=?,send_token='',response_json=?,response_sha256=?,updated_at=?
        WHERE id=? AND state='sending' AND send_token=?")
        .bind(&stage.state).bind(&stage.response_json).bind(&stage.response_sha256).bind(&now)
        .bind(&stage.id).bind(&send.token).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Review);
    }
    let view = stage.view(&mut tx, &run).await?;
    tx.commit().await?;
    Ok(view)
}

pub async fn cancel(pool: &SqlitePool, actor: &Actor, r: &Request) -> Result<Value> {
    r.validate()?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    actor.check(&mut tx, true).await?;
    verify_schema(&mut tx).await?;
    let (run, mut stage, _) = stored(&mut tx, actor, r).await?.ok_or(Error::Missing)?;
    let other: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dxtv_team_art_critique_stages
        WHERE run_id=? AND id<>? AND state IN ('ready','sending','unknown'))",
    )
    .bind(&run.id)
    .bind(&stage.id)
    .fetch_one(&mut *tx)
    .await?;
    if other {
        return Err(Error::Review);
    }
    let now = Utc::now().to_rfc3339();
    if stage.state == "ready" {
        stage.mutable(&mut tx).await?;
        if run.status != "open" {
            return Err(Error::Review);
        }
        let changed=sqlx::query("UPDATE dxtv_team_art_critique_stages SET state='not_sent',updated_at=? WHERE id=? AND state='ready'")
            .bind(&now).bind(&stage.id).execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
            return Err(Error::Review);
        }
        stage.state = "not_sent".into();
        settle(&mut tx, &stage, true, &now).await?;
    }
    if run.status == "open" {
        let status = if matches!(stage.state.as_str(), "sending" | "unknown") {
            "review"
        } else {
            "cancelled"
        };
        sqlx::query(
            "UPDATE dxtv_team_art_critique_runs SET status=?,updated_at=? WHERE id=? AND status='open'",
        )
        .bind(status)
        .bind(&now)
        .bind(&run.id)
        .execute(&mut *tx)
        .await?;
    }
    let view = stage.view(&mut tx, &run).await?;
    tx.commit().await?;
    Ok(view)
}
