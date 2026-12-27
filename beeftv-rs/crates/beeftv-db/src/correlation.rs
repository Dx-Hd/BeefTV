//! Correlation follows the accepted task across workers and process restarts.
//! Only bounded, non-secret identifiers may cross a diagnostic boundary.
use crate::DbError;
use chrono::{DateTime, Utc};
use sqlx::{SqliteConnection, SqlitePool};
use std::future::Future;
use uuid::Uuid;

tokio::task_local! { static CURRENT: Ids; }

#[derive(Clone, Debug)]
pub struct Ids {
    pub request: String,
    pub trace: String,
}

pub fn hidden(value: &str) -> bool {
    if !(1..=96).contains(&value.len())
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'))
    {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    lower.starts_with("eyj") && lower.matches('.').count() >= 2
        || [
            "sk-",
            "sk_",
            "bearer.",
            "bearer:",
            "api-key",
            "api_key",
            "x-amz-",
            "ghp_",
            "github_pat_",
            "authorization",
            "cookie:",
            "token:",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn clean(value: &str) -> &str {
    if hidden(value) { "" } else { value }
}

impl Ids {
    pub fn new(trace: &str) -> Self {
        let trace = if hidden(trace) {
            Uuid::new_v4().simple().to_string()
        } else {
            trace.to_owned()
        };
        Self {
            request: format!("req-{}", &Uuid::new_v4().simple().to_string()[..24]),
            trace,
        }
    }

    pub fn current() -> Self {
        CURRENT
            .try_with(Clone::clone)
            .unwrap_or_else(|_| Self::new(""))
    }

    pub fn task(request: &str, trace: &str) -> Self {
        if hidden(request) || hidden(trace) {
            Self::new(trace)
        } else {
            Self {
                request: request.to_owned(),
                trace: trace.to_owned(),
            }
        }
    }

    pub async fn scope<F: Future>(self, f: F) -> F::Output {
        CURRENT.scope(self, f).await
    }
}

pub(crate) async fn ensure(db: &mut SqliteConnection) -> Result<(), DbError> {
    // Go v59 may have populated these columns. Install only absent structures;
    // the old rows and their redaction rules are kept.
    for sql in [
        "CREATE TABLE IF NOT EXISTS api_call_logs (
           id TEXT PRIMARY KEY,user_id TEXT,trace_id TEXT,request_id TEXT,channel_id TEXT,task_id TEXT,
           source TEXT,capability TEXT,operation TEXT,request_kind TEXT,api_format TEXT,method TEXT,
           path TEXT,model TEXT,status TEXT,status_code INTEGER,duration_ms INTEGER,poll_count INTEGER,
           provider_status TEXT,input_tokens INTEGER,output_tokens INTEGER,cached_tokens INTEGER,usage_available NUMERIC,
           media_count INTEGER,video_seconds INTEGER,provider_request_id TEXT,estimated_cost_micros INTEGER,
           cost_available NUMERIC,currency TEXT,error_code TEXT,error TEXT,concurrency_limit INTEGER,
           upstream_url TEXT,request_content_type TEXT,request_body TEXT,response_body TEXT,started_at DATETIME,created_at DATETIME)",
        "CREATE INDEX IF NOT EXISTS rs_api_call_task ON api_call_logs(user_id,task_id,created_at)",
        "CREATE INDEX IF NOT EXISTS rs_api_call_window ON api_call_logs(user_id,created_at)",
        "CREATE INDEX IF NOT EXISTS idx_api_call_logs_request_id ON api_call_logs(request_id)",
        "CREATE INDEX IF NOT EXISTS idx_api_call_logs_trace_id ON api_call_logs(trace_id)",
        "CREATE INDEX IF NOT EXISTS rs_api_call_prune ON api_call_logs(user_id,created_at) WHERE id GLOB 'rs-call-*'",
        "CREATE TRIGGER IF NOT EXISTS rs_task_log_ids AFTER INSERT ON task_logs
           WHEN NEW.request_id IS NULL AND NEW.trace_id IS NULL
           BEGIN UPDATE task_logs SET (request_id,trace_id)=(SELECT request_id,trace_id FROM tasks WHERE user_id=NEW.user_id AND id=NEW.task_id)
             WHERE id=NEW.id; END",
    ] {sqlx::query(sql).execute(&mut *db).await?;}
    Ok(())
}

#[derive(Clone)]
pub struct Attribution {
    pub ids: Ids,
    pub user: String,
    pub task: String,
    pub capability: String,
    pub operation: String,
    pub model: String,
    pub channel: String,
    pub provider_id: String,
}

pub struct Upstream<'a> {
    pub method: &'a str,
    pub kind: &'a str,
    pub format: &'a str,
    pub path: &'a str,
    pub status_code: u16,
    pub duration_ms: i64,
    pub started_at: &'a str,
    pub provider_id: &'a str,
    pub error_code: &'a str,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cached_tokens: Option<i64>,
}

fn code(value: &str) -> &str {
    if value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        clean(value)
    } else {
        ""
    }
}

pub async fn record(pool: &SqlitePool, a: &Attribution, v: Upstream<'_>) -> Result<(), DbError> {
    if a.user.trim().is_empty() || hidden(&a.ids.request) || hidden(&a.ids.trace) {
        return Err(DbError::Invalid("诊断请求归属无效".into()));
    }
    let path = if v.path.len() <= 96
        && v.path.starts_with('/')
        && !v.path.contains("//")
        && v.path.bytes().all(|b| {
            b.is_ascii_alphabetic()
                || matches!(b, b'0'..=b'9' | b'/' | b'-' | b'_' | b'{' | b'}' | b':')
        }) {
        v.path
    } else {
        ""
    };
    let kind = code(v.kind);
    let error = code(v.error_code);
    let ok = (200..300).contains(&v.status_code) && v.error_code.is_empty();
    let status = if ok { "succeeded" } else { "failed" };
    let error = if !ok && error.is_empty() {
        if v.status_code == 0 {
            "transport_failed"
        } else {
            "upstream_failed"
        }
    } else {
        error
    };
    let provider = if hidden(v.provider_id) {
        clean(&a.provider_id)
    } else {
        v.provider_id
    };
    let started = DateTime::parse_from_rfc3339(v.started_at)
        .map(|t| t.to_rfc3339())
        .unwrap_or_default();
    let count = |n: Option<i64>| n.filter(|x| (0..=1_000_000_000).contains(x));
    let (input, output, cached) = (
        count(v.input_tokens),
        count(v.output_tokens),
        count(v.cached_tokens),
    );
    let source = if a.task.is_empty() {
        "backend-request"
    } else {
        "backend-task"
    };
    let inserted=sqlx::query("INSERT INTO api_call_logs(
       id,user_id,trace_id,request_id,channel_id,task_id,source,capability,operation,request_kind,
       api_format,method,path,model,status,status_code,duration_ms,poll_count,provider_request_id,error_code,
       input_tokens,output_tokens,cached_tokens,usage_available,started_at,created_at)
       SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26
       WHERE ?6='' OR EXISTS(SELECT 1 FROM tasks WHERE id=?6 AND user_id=?2)")
       .bind(format!("rs-call-{}",Uuid::new_v4().simple())).bind(&a.user).bind(&a.ids.trace).bind(&a.ids.request)
       .bind(clean(&a.channel)).bind(&a.task).bind(source).bind(code(&a.capability)).bind(code(&a.operation)).bind(kind)
       .bind(code(v.format)).bind(code(v.method)).bind(path).bind(clean(&a.model)).bind(status).bind(v.status_code as i64)
       .bind(v.duration_ms.max(0)).bind(i64::from(kind=="poll")).bind(provider).bind(error)
       .bind(input).bind(output).bind(cached).bind(input.is_some()||output.is_some())
       .bind(started).bind(Utc::now().to_rfc3339()).execute(pool).await?;
    // Bound only this writer's log, preserving pre-existing Go evidence and other users.
    if inserted.rows_affected() == 1 && inserted.last_insert_rowid() % 128 == 0 {
        sqlx::query(
            "DELETE FROM api_call_logs WHERE rowid IN (
           SELECT rowid FROM api_call_logs WHERE user_id=? AND id GLOB 'rs-call-*'
           ORDER BY created_at DESC,rowid DESC LIMIT 128 OFFSET 100000)",
        )
        .bind(&a.user)
        .execute(pool)
        .await?;
    }
    Ok(())
}
