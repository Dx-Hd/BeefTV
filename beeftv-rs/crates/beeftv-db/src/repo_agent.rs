//! Phase 4 Durable Agent 持久化仓储：`agent_sessions`、`agent_messages`、`agent_proposals`。

use crate::DbError;
use crate::models::{AgentMessageRow, AgentProposalRow, AgentSessionRow};
use chrono::Utc;
use sqlx::SqlitePool;
use uuid::Uuid;

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

pub async fn create_agent_session(
    pool: &SqlitePool,
    user_id: &str,
    title: String,
    canvas_project_id: String,
    provider: String,
    model: String,
    max_budget_cents: i64,
) -> Result<AgentSessionRow, DbError> {
    let now = now_rfc3339();
    let row = AgentSessionRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        title: if title.trim().is_empty() {
            "新创作会话".to_string()
        } else {
            title
        },
        canvas_project_id,
        provider,
        model,
        status: "active".to_string(),
        max_budget_cents: max_budget_cents.max(0),
        spent_budget_cents: 0,
        last_seq: 0,
        created_at: now.clone(),
        updated_at: now,
    };
    sqlx::query(
        "INSERT INTO agent_sessions \
         (id, user_id, title, canvas_project_id, provider, model, status, \
          max_budget_cents, spent_budget_cents, last_seq, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.title)
    .bind(&row.canvas_project_id)
    .bind(&row.provider)
    .bind(&row.model)
    .bind(&row.status)
    .bind(row.max_budget_cents)
    .bind(row.spent_budget_cents)
    .bind(row.last_seq)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;
    Ok(row)
}

pub async fn list_agent_sessions(
    pool: &SqlitePool,
    user_id: &str,
    limit: i64,
) -> Result<Vec<AgentSessionRow>, DbError> {
    let limit = limit.clamp(1, 200);
    let rows = sqlx::query_as::<_, AgentSessionRow>(
        "SELECT id, user_id, title, COALESCE(canvas_project_id, '') AS canvas_project_id, \
         COALESCE(provider, '') AS provider, COALESCE(model, '') AS model, status, \
         max_budget_cents, spent_budget_cents, last_seq, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM agent_sessions WHERE user_id = ? ORDER BY updated_at DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn get_agent_session(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<AgentSessionRow>, DbError> {
    let row = sqlx::query_as::<_, AgentSessionRow>(
        "SELECT id, user_id, title, COALESCE(canvas_project_id, '') AS canvas_project_id, \
         COALESCE(provider, '') AS provider, COALESCE(model, '') AS model, status, \
         max_budget_cents, spent_budget_cents, last_seq, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM agent_sessions WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentSessionSummaryRow {
    pub id: String,
    pub title: String,
    pub canvas_project_id: String,
    pub updated_at: String,
    pub turn_count: i64,
}

pub async fn list_agent_sessions_for_canvas(
    pool: &SqlitePool,
    user_id: &str,
    canvas_project_id: &str,
    limit: i64,
) -> Result<Vec<AgentSessionSummaryRow>, DbError> {
    let limit = limit.clamp(1, 200);
    let rows = sqlx::query_as::<_, AgentSessionSummaryRow>(
        "SELECT s.id, s.title, COALESCE(s.canvas_project_id, '') AS canvas_project_id, \
         CAST(s.updated_at AS TEXT) AS updated_at, \
         COALESCE((SELECT COUNT(*) FROM agent_messages m WHERE m.session_id = s.id AND m.role = 'user'), 0) AS turn_count \
         FROM agent_sessions s \
         WHERE s.user_id = ? AND s.canvas_project_id = ? \
         ORDER BY s.updated_at DESC \
         LIMIT ?",
    )
    .bind(user_id)
    .bind(canvas_project_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn update_agent_session_title(
    pool: &SqlitePool,
    user_id: &str,
    session_id: &str,
    title: &str,
) -> Result<bool, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE agent_sessions SET title = ?, updated_at = ? WHERE id = ? AND user_id = ?",
    )
    .bind(title)
    .bind(&now)
    .bind(session_id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn delete_agent_session(
    pool: &SqlitePool,
    user_id: &str,
    session_id: &str,
) -> Result<bool, DbError> {
    let mut tx = pool.begin().await?;
    crate::repo_turns::purge_session(&mut tx, user_id, session_id).await?;
    let res = sqlx::query("DELETE FROM agent_sessions WHERE id = ? AND user_id = ?")
        .bind(session_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    if res.rows_affected() == 0 {
        return Ok(false);
    }
    sqlx::query("DELETE FROM agent_messages WHERE session_id = ?")
        .bind(session_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM agent_proposals WHERE session_id = ? AND user_id = ?")
        .bind(session_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    let skill_key = format!("assistant_session_skills:{session_id}");
    sqlx::query("DELETE FROM system_settings WHERE key = ?")
        .bind(&skill_key)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn append_agent_message(
    pool: &SqlitePool,
    user_id: &str,
    session_id: &str,
    role: &str,
    content: String,
    cost_cents: i64,
) -> Result<Option<AgentMessageRow>, DbError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let result = append_in(
        &mut tx, user_id, session_id, role, content, cost_cents, None,
    )
    .await?;
    tx.commit().await?;
    Ok(result)
}

pub(crate) async fn append_in(
    db: &mut sqlx::SqliteConnection,
    user_id: &str,
    session_id: &str,
    role: &str,
    content: String,
    cost_cents: i64,
    message_id: Option<&str>,
) -> Result<Option<AgentMessageRow>, DbError> {
    let Some(session) = sqlx::query_as::<_, AgentSessionRow>(
        "SELECT id, user_id, title, COALESCE(canvas_project_id, '') AS canvas_project_id, \
         COALESCE(provider, '') AS provider, COALESCE(model, '') AS model, status, \
         max_budget_cents, spent_budget_cents, last_seq, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM agent_sessions WHERE id = ? AND user_id = ?",
    )
    .bind(session_id)
    .bind(user_id)
    .fetch_optional(&mut *db)
    .await?
    else {
        return Ok(None);
    };
    let next_seq = session.last_seq + 1;
    let next_spent = session.spent_budget_cents + cost_cents.max(0);
    let now = now_rfc3339();

    let msg = AgentMessageRow {
        id: message_id
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        session_id: session_id.to_string(),
        seq: next_seq,
        role: role.to_string(),
        content,
        cost_cents: cost_cents.max(0),
        created_at: now.clone(),
    };

    sqlx::query(
        "INSERT INTO agent_messages (id, session_id, seq, role, content, cost_cents, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&msg.id)
    .bind(&msg.session_id)
    .bind(msg.seq)
    .bind(&msg.role)
    .bind(&msg.content)
    .bind(msg.cost_cents)
    .bind(&msg.created_at)
    .execute(&mut *db)
    .await?;

    sqlx::query(
        "UPDATE agent_sessions SET last_seq = ?, spent_budget_cents = ?, updated_at = ? \
         WHERE id = ? AND user_id = ?",
    )
    .bind(next_seq)
    .bind(next_spent)
    .bind(&now)
    .bind(session_id)
    .bind(user_id)
    .execute(&mut *db)
    .await?;

    Ok(Some(msg))
}

pub async fn list_agent_messages_after(
    pool: &SqlitePool,
    session_id: &str,
    after_seq: i64,
) -> Result<Vec<AgentMessageRow>, DbError> {
    let rows = sqlx::query_as::<_, AgentMessageRow>(
        "SELECT id, session_id, seq, role, content, cost_cents, \
         CAST(created_at AS TEXT) AS created_at \
         FROM agent_messages WHERE session_id = ? AND seq > ? ORDER BY seq ASC",
    )
    .bind(session_id)
    .bind(after_seq)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn create_agent_proposal(
    pool: &SqlitePool,
    user_id: &str,
    session_id: &str,
    canvas_project_id: String,
    action_type: String,
    summary: String,
    patch_json: String,
) -> Result<AgentProposalRow, DbError> {
    let now = now_rfc3339();
    let row = AgentProposalRow {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.to_string(),
        session_id: session_id.to_string(),
        canvas_project_id,
        action_type,
        summary,
        patch_json: if patch_json.trim().is_empty() {
            "{}".to_string()
        } else {
            patch_json
        },
        status: "pending".to_string(),
        result_json: String::new(),
        created_at: now.clone(),
        updated_at: now,
    };
    sqlx::query(
        "INSERT INTO agent_proposals \
         (id, user_id, session_id, canvas_project_id, action_type, summary, patch_json, status, result_json, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.user_id)
    .bind(&row.session_id)
    .bind(&row.canvas_project_id)
    .bind(&row.action_type)
    .bind(&row.summary)
    .bind(&row.patch_json)
    .bind(&row.status)
    .bind(&row.result_json)
    .bind(&row.created_at)
    .bind(&row.updated_at)
    .execute(pool)
    .await?;
    Ok(row)
}

pub async fn get_agent_proposal(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
) -> Result<Option<AgentProposalRow>, DbError> {
    let row = sqlx::query_as::<_, AgentProposalRow>(
        "SELECT id, user_id, session_id, COALESCE(canvas_project_id, '') AS canvas_project_id, \
         action_type, summary, COALESCE(patch_json, '{}') AS patch_json, status, \
         COALESCE(result_json, '') AS result_json, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM agent_proposals WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn list_agent_proposals(
    pool: &SqlitePool,
    user_id: &str,
    session_id: &str,
) -> Result<Vec<AgentProposalRow>, DbError> {
    let rows = sqlx::query_as::<_, AgentProposalRow>(
        "SELECT id, user_id, session_id, COALESCE(canvas_project_id, '') AS canvas_project_id, \
         action_type, summary, COALESCE(patch_json, '{}') AS patch_json, status, \
         COALESCE(result_json, '') AS result_json, \
         CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at \
         FROM agent_proposals WHERE user_id = ? AND session_id = ? ORDER BY created_at DESC",
    )
    .bind(user_id)
    .bind(session_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn update_agent_proposal_status(
    pool: &SqlitePool,
    user_id: &str,
    id: &str,
    status: &str,
    result_json: &str,
) -> Result<Option<AgentProposalRow>, DbError> {
    let now = now_rfc3339();
    let res = sqlx::query(
        "UPDATE agent_proposals SET status = ?, result_json = ?, updated_at = ? \
         WHERE id = ? AND user_id = ?",
    )
    .bind(status)
    .bind(result_json)
    .bind(&now)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(None);
    }
    get_agent_proposal(pool, user_id, id).await
}
