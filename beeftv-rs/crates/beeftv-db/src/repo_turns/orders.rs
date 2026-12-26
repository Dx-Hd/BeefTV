//! Assistant and external callers share one immutable generation order.
use super::*;
use crate::repo_operations::invalidate_turn_orders as invalidate_inner;

pub(super) async fn invalidate(db: &mut SqliteConnection, user: &str, turn: &str) -> Result<()> {
    invalidate_inner(db, user, turn).await
}
pub(super) async fn expire_session(
    db: &mut SqliteConnection,
    user: &str,
    session: &str,
) -> Result<()> {
    let turns:Vec<String>=sqlx::query_scalar("SELECT DISTINCT t.id FROM rs_assistant_turns t JOIN operation_generation_orders g ON g.turn_id=t.id AND g.user_id=t.user_id WHERE t.user_id=? AND t.session_id=? AND g.status='pending'")
        .bind(user).bind(session).fetch_all(&mut *db).await?;
    for turn in turns {
        invalidate_inner(db, user, &turn).await?;
    }
    Ok(())
}
pub async fn turn_orders(pool: &SqlitePool, user: &str, turn: &str) -> Result<Vec<Value>> {
    let rows:Vec<String>=sqlx::query_scalar("SELECT order_json FROM operation_generation_orders WHERE user_id=? AND turn_id=? ORDER BY created_at,id")
        .bind(user).bind(turn).fetch_all(pool).await?;
    rows.iter().map(|v| parse(v)).collect()
}

pub(crate) async fn mark_undo(
    db: &mut SqliteConnection,
    user: &str,
    turn: &str,
    canvas: &str,
    receipt: &Value,
) -> Result<()> {
    let n=sqlx::query("UPDATE rs_assistant_turns SET intent_revoked=1,output_json=json_set(output_json,'$.undone',json('true'),'$.undoReceipt',json(?)),updated_at=? WHERE user_id=? AND id=? AND canvas_id=? AND permission_mode!='read-only' AND status NOT IN ('running','finalizing')")
        .bind(receipt.to_string()).bind(now()).bind(user).bind(turn).bind(canvas).execute(&mut *db).await?;
    if n.rows_affected() != 1 {
        return Err(changed());
    }
    invalidate_inner(db, user, turn).await?;
    continuations::expire_turn(db, user, turn).await?;
    Ok(())
}
