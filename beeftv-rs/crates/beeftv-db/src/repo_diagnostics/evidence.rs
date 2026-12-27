use crate::DbError;
use serde_json::Value;
use sqlx::{SqliteConnection, SqlitePool};

pub struct Scope {
    pub task: String,
    pub project: String,
    pub from: String,
    pub to: String,
}

pub struct Source {
    pub key: &'static str,
    pub file: &'static str,
    pub scope: &'static str,
    pub limit: usize,
    pub status: &'static str,
    pub rows: Vec<Value>,
}

pub struct Snapshot {
    pub sources: Vec<Source>,
    pub project: String,
}

async fn authorize(db: &mut SqliteConnection, user: &str, q: &Scope) -> Result<String, DbError> {
    if user.trim().is_empty() || q.project.len() > 96 || q.task.len() > 96 {
        return Err(DbError::Invalid("诊断上下文无效".into()));
    }
    if !q.task.is_empty() {
        let project: Option<String> = sqlx::query_scalar(
            "SELECT coalesce(project_id,'') FROM tasks WHERE user_id=? AND id=?",
        )
        .bind(user)
        .bind(&q.task)
        .fetch_optional(&mut *db)
        .await?;
        let project = project.ok_or_else(|| DbError::Invalid("任务不存在或无权访问".into()))?;
        if !q.project.is_empty() && q.project != project {
            return Err(DbError::Invalid("任务不属于当前项目".into()));
        }
        return Ok(project);
    }
    if !q.project.is_empty() {
        let own: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM canvas_projects WHERE user_id=? AND id=?)",
        )
        .bind(user)
        .bind(&q.project)
        .fetch_one(db)
        .await?;
        if !own {
            return Err(DbError::Invalid("画布不存在或无权访问".into()));
        }
    }
    Ok(q.project.clone())
}

// 所有查询共用同一只读快照。仅 taskId 指定的任务本身及相应日志允许超出时间窗口。
struct Reader<'a> {
    db: &'a mut SqliteConnection,
    user: &'a str,
    q: &'a Scope,
    project: &'a str,
}
impl Reader<'_> {
    async fn has(&mut self, table: &str) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
        )
        .bind(table)
        .fetch_one(&mut *self.db)
        .await?)
    }

    async fn fetch(&mut self, table: Source, sql: &str, ids: &str) -> Source {
        let mut source = table;
        if sql.is_empty() {
            source.status = "unavailable";
            return source;
        }
        let rows = sqlx::query_scalar::<_, String>(sql)
            .bind(self.user)
            .bind(&self.q.task)
            .bind(self.project)
            .bind(&self.q.from)
            .bind(&self.q.to)
            .bind(source.limit as i64 + 1)
            .bind(ids)
            .fetch_all(&mut *self.db)
            .await;
        let Ok(rows) = rows else {
            source.status = "failed";
            return source;
        };
        if rows.len() > source.limit {
            source.status = "truncated";
        }
        for row in rows.into_iter().take(source.limit).rev() {
            match serde_json::from_str(&row) {
                Ok(doc) => source.rows.push(doc),
                Err(_) => source.status = "partial",
            }
        }
        source
    }
}
impl Source {
    fn new(key: &'static str, file: &'static str, scope: &'static str, limit: usize) -> Self {
        Self {
            key,
            file,
            scope,
            limit,
            status: "complete",
            rows: vec![],
        }
    }
    fn ids(&self) -> String {
        Value::Array(self.rows.iter().map(|r| r["id"].clone()).collect()).to_string()
    }
}

pub async fn read(pool: &SqlitePool, user: &str, q: &Scope) -> Result<Snapshot, DbError> {
    let mut tx = pool.begin().await?;
    let project = authorize(&mut tx, user, q).await?;
    let mut r = Reader {
        db: &mut tx,
        user,
        q,
        project: &project,
    };
    let scope = if q.task.is_empty() {
        "window"
    } else {
        "task_history"
    };
    let tasks = r
        .fetch(Source::new("tasks", "tasks", scope, 100), TASKS, "")
        .await;
    let task_ids = tasks.ids();
    let logs = r
        .fetch(
            Source::new("taskLogs", "task-logs", scope, 2000),
            &format!("{LOGS}{LOG_SCOPE}"),
            "",
        )
        .await;
    let api = if r.has("api_call_logs").await? {
        format!("{CALLS}{LOG_SCOPE}")
    } else {
        String::new()
    };
    let calls = r
        .fetch(
            Source::new("upstreamCalls", "upstream-calls", scope, 1000),
            &api,
            "",
        )
        .await;
    let bindings = r
        .fetch(
            Source::new("canvasBindings", "canvas-bindings", "current_state", 1000),
            BINDINGS,
            &task_ids,
        )
        .await;
    let resources = r
        .fetch(
            Source::new(
                "resources",
                "resources",
                "materialized_outputs_current_state",
                1000,
            ),
            RESOURCES,
            &task_ids,
        )
        .await;
    let legacy = if r.has("assistant_turns").await? {
        GO_TURNS
    } else {
        ""
    };
    let turns = r
        .fetch(
            Source::new("assistantTurns", "assistant-turns", "window", 100),
            &format!("{TURNS}{legacy}{TURN_SCOPE}"),
            "",
        )
        .await;
    let runtime = r
        .fetch(
            Source::new(
                "assistantRuntime",
                "assistant-runtime",
                "continuations",
                500,
            ),
            RUNTIME,
            &turns.ids(),
        )
        .await;
    tx.commit().await?;
    Ok(Snapshot {
        project,
        sources: vec![tasks, logs, calls, bindings, resources, turns, runtime],
    })
}

const TASKS:&str="SELECT json_object(
    'id',substr(id,1,128),'traceId',substr(trace_id,1,96),'requestId',substr(request_id,1,96),
    'projectId',substr(project_id,1,128),'clientOperationId',substr(client_operation_id,1,128),
    'type',substr(type,1,40),'status',substr(status,1,48),'stage',substr(stage,1,48),
    'operation',substr(operation,1,48),'progress',CAST(progress AS INTEGER),'attempts',CAST(attempts AS INTEGER),
    'provider',substr(provider,1,128),'model',substr(model,1,128),'providerRequestId',substr(provider_request_id,1,128),
    'errorCode',substr(error_code,1,80),'startedAt',substr(started_at,1,42),'completedAt',substr(completed_at,1,42),
    'createdAt',substr(created_at,1,42),'updatedAt',substr(updated_at,1,42))
    FROM tasks WHERE user_id=?1 AND ((?2<>'' AND id=?2) OR
    (?2='' AND (?3='' OR project_id=?3) AND
    (julianday(created_at) BETWEEN julianday(?4) AND julianday(?5)
      OR julianday(updated_at) BETWEEN julianday(?4) AND julianday(?5))))
    ORDER BY max(coalesce(julianday(updated_at),0),coalesce(julianday(created_at),0)) DESC,id DESC LIMIT ?6";

const LOGS:&str="SELECT json_object('id',substr(id,1,128),'taskId',substr(task_id,1,128),
    'traceId',substr(trace_id,1,128),'requestId',substr(request_id,1,128),'level',substr(level,1,16),
    'stage',CASE WHEN message IN ('queued','processing','running','streaming','generating','submitted','submitting',
    'submission_unknown','polling','finalizing','completed','failed','cancelled','retry_delivery','text_replay',
    'cancel_requested','cancel_confirmed','cancel_uncertain') THEN message END,
    'createdAt',substr(created_at,1,42)) FROM task_logs";
const CALLS:&str="SELECT json_object('id',substr(id,1,128),'taskId',substr(task_id,1,128),
    'traceId',substr(trace_id,1,128),'requestId',substr(request_id,1,128),'capability',substr(capability,1,40),
    'model',substr(model,1,128),'providerRequestId',substr(provider_request_id,1,128),
    'status',substr(status,1,40),'statusCode',CAST(status_code AS INTEGER),'durationMs',CAST(duration_ms AS INTEGER),
    'pollCount',CAST(poll_count AS INTEGER),'errorCode',substr(error_code,1,80),
    'operation',substr(operation,1,48),'kind',substr(request_kind,1,24),'source',substr(source,1,32),
    'inputTokens',CAST(input_tokens AS INTEGER),'outputTokens',CAST(output_tokens AS INTEGER),'cachedTokens',CAST(cached_tokens AS INTEGER),
    'startedAt',substr(started_at,1,42),'createdAt',substr(created_at,1,42)) FROM api_call_logs";
const LOG_SCOPE: &str = " WHERE user_id=?1 AND ((?2<>'' AND task_id=?2) OR
    (?2='' AND julianday(created_at) BETWEEN julianday(?4) AND julianday(?5)
    AND (?3='' OR task_id IN (SELECT id FROM tasks WHERE user_id=?1 AND project_id=?3))))
    ORDER BY julianday(created_at) DESC,id DESC LIMIT ?6";

const BINDINGS:&str="SELECT json_object('id',substr(b.id,1,128),'taskId',b.task_id,'canvasId',substr(b.canvas_project_id,1,128),
    'nodeId',substr(b.node_id,1,128),'targetType',substr(b.target_type,1,48),'status',substr(b.status,1,48),
    'resourceId',substr(b.delivered_resource_id,1,128),'assetId',substr(b.delivered_asset_id,1,128),
    'canvasStatus',CASE WHEN c.id IS NULL THEN 'unavailable' ELSE 'available' END,
    'createdAt',substr(b.created_at,1,42),'updatedAt',substr(b.updated_at,1,42))
    FROM task_bindings b LEFT JOIN canvas_projects c ON c.user_id=b.user_id AND c.id=b.canvas_project_id
    WHERE b.user_id=?1 AND b.task_id IN (SELECT value FROM json_each(?7))
    ORDER BY julianday(b.updated_at) DESC,b.id DESC LIMIT ?6";

// 只抽取已物化交付物。对象键仅供磁盘 stat，必须在领域层剔除。
const RESOURCES:&str="WITH selected AS (
      SELECT id, CASE WHEN length(CAST(result_json AS BLOB))<=524288 AND json_valid(result_json)
                  THEN result_json ELSE '{}' END body
      FROM tasks WHERE user_id=?1 AND id IN (SELECT value FROM json_each(?7))
    ), outputs AS (
      SELECT a.id,a.task_id,a.resource_id,v.asset_id,a.asset_version_id
      FROM asset_representations a LEFT JOIN asset_versions v ON v.id=a.asset_version_id
      WHERE a.task_id IN (SELECT id FROM selected)
      UNION ALL SELECT b.id,b.task_id,b.delivered_resource_id,b.delivered_asset_id,''
      FROM task_bindings b WHERE b.user_id=?1 AND b.task_id IN (SELECT id FROM selected) AND b.delivered_resource_id<>''
      UNION ALL SELECT s.id,s.id,CASE WHEN j.value LIKE 'resource:%' THEN substr(j.value,10) ELSE j.value END,'',''
      FROM selected s,json_tree(s.body) j WHERE j.type='text' AND length(j.value) BETWEEN 1 AND 128
        AND (j.key='resourceId' OR j.value LIKE 'resource:%')
    )
    SELECT json_object('id',substr(o.id,1,128),'resourceId',substr(o.resource_id,1,128),'taskId',o.task_id,
       'assetId',substr(o.asset_id,1,128),'assetVersionId',substr(o.asset_version_id,1,128),
       'kind',substr(r.kind,1,32),'status',substr(r.status,1,32),'playbackStatus',substr(r.playback_status,1,32),
       'storage',CASE WHEN r.id IS NULL THEN 'unknown' WHEN r.provider='local' THEN 'local' ELSE 'remote' END,
       'recordedSize',CAST(r.size AS INTEGER),'objectKey',CASE WHEN length(r.object_key)<=1024 THEN r.object_key END)
    FROM outputs o LEFT JOIN resources r ON r.id=o.resource_id AND r.user_id=?1
    GROUP BY o.task_id,o.resource_id ORDER BY julianday(r.updated_at) DESC,o.task_id,o.resource_id LIMIT ?6";

const TURNS:&str="WITH turns AS (
    SELECT id,session_id,canvas_id,status,scope_rev AS rev,created_at,updated_at,intent_revoked AS invalidated
    FROM rs_assistant_turns t WHERE user_id=?1 AND (?2='' OR EXISTS (
      SELECT 1 FROM rs_assistant_continuations c,json_each(CASE WHEN json_valid(c.task_json) THEN c.task_json ELSE '[]' END) item
      WHERE c.user_id=t.user_id AND c.canvas_id=t.canvas_id AND c.session_id=t.session_id
      AND t.id IN (c.source_turn_id,c.turn_id) AND item.value=?2))";
const GO_TURNS:&str=" UNION ALL
    SELECT turn_id,durable_session_id,canvas_id,state,revision_before,created_at,updated_at,continuation_invalidated
    FROM assistant_turns t WHERE user_id=?1 AND (?2='' OR EXISTS (
       SELECT 1 FROM json_each(CASE WHEN json_valid(t.associated_task_ids) THEN t.associated_task_ids ELSE '[]' END) WHERE value=?2))
    AND NOT EXISTS(SELECT 1 FROM rs_assistant_turns r WHERE r.user_id=t.user_id AND r.id=t.turn_id)";
const TURN_SCOPE:&str=") SELECT json_object('id',substr(id,1,128),'sessionId',substr(session_id,1,128),
    'canvasId',substr(canvas_id,1,128),'state',substr(status,1,40),'revisionBefore',CAST(rev AS INTEGER),
    'continuationInvalidated',CAST(invalidated AS INTEGER),'createdAt',substr(created_at,1,42),'updatedAt',substr(updated_at,1,42))
    FROM turns WHERE (?3='' OR canvas_id=?3) AND
    (julianday(created_at) BETWEEN julianday(?4) AND julianday(?5)
    OR julianday(updated_at) BETWEEN julianday(?4) AND julianday(?5))
    ORDER BY julianday(updated_at) DESC,id DESC LIMIT ?6";
const RUNTIME:&str="SELECT json_object('id',substr(id,1,128),'sessionId',substr(session_id,1,128),
    'turnId',substr(source_turn_id,1,128),'canvasId',substr(canvas_id,1,128),
    'kind','recovery','status',substr(state,1,40),'timestamp',substr(updated_at,1,42),'requestId',substr(request_id,1,128))
    FROM rs_assistant_continuations
    WHERE user_id=?1 AND source_turn_id IN (SELECT value FROM json_each(?7))
    AND julianday(updated_at) BETWEEN julianday(?4) AND julianday(?5)
    ORDER BY julianday(updated_at) DESC,id DESC LIMIT ?6";
