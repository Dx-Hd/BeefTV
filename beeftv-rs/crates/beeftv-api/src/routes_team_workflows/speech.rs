use super::*;
use crate::{access::SystemModels, routes_connection};
use beeftv_db::models::TaskRow;
use beeftv_domain::pricing::{Kind, transcription_models};
use beeftv_tasks::worker::transcription;

fn changed() -> AppError {
    AppError::conflict("团队画布、素材或转写报价已变化，请重新确认")
        .with_reason(ErrorReason::Custom("team_transcription_changed".into()))
}
fn not_found() -> AppError {
    AppError::not_found("原转写操作不存在")
}
fn key(operation: &Value) -> Result<&str, AppError> {
    let id = identifier(operation, 128)?;
    if id.len() < 8
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b':' | b'-'))
    {
        return Err(AppError::bad_request("转写操作号无效"));
    }
    Ok(id)
}
fn request(m: &TeamMemberRow, canvas: &str, body: &Value, cloud: bool) -> Result<Value, AppError> {
    if identifier(&body["canvasId"], 80)? != canvas || (!cloud && !string(&body["model"]).is_empty()) {
        return Err(AppError::bad_request("转写参数与画布不符"));
    }
    let language = string(&body["language"]);
    if (!body["language"].is_null() && !body["language"].is_string())
        || language.len() > 32
        || language.trim() != language
        || language.chars().any(char::is_control)
    {
        return Err(AppError::bad_request("转写语言无效"));
    }
    let mut speech = json!({"teamId":m.team_id,"memberId":m.id,"canvasId":canvas,"canvasRevision":revision(&body["canvasRevision"])?,
        "nodeId":identifier(&body["nodeId"],80)?,"resourceId":identifier(&body["resourceId"],80)?,
        "language":language,"operationId":key(&body["operationId"])?});
    if cloud {
        speech["model"] = json!(identifier(&body["model"], 160)?)
    }
    Ok(speech)
}

async fn previous(
    s: &AppState,
    m: &TeamMemberRow,
    canvas: &str,
    op: &str,
    cloud: bool,
) -> Result<Option<TaskRow>, ApiError> {
    let pool = s.db.pool();
    let Some(id) = journal::speech_task(pool, &m.team_id, &m.id, canvas, op, cloud).await? else {
        return Ok(None);
    };
    Ok(repo::get_task(pool, &m.team_id, &id).await?)
}

fn operation(m: &TeamMemberRow, op: &str) -> String {
    format!(
        "team-transcription:{}",
        sha256_hex(&json!([m.team_id, m.id, op]).to_string())
    )
}

async fn pending(s: &AppState, m: &TeamMemberRow, speech: &Value) -> Result<(), ApiError> {
    if let Some((raw, status)) = journal::pending_speech(
        s.db.pool(),
        &m.team_id,
        &m.id,
        string(&speech["canvasId"]),
        string(&speech["nodeId"]),
    )
    .await?
    {
        let input: Value = serde_json::from_str(&raw).map_err(AppError::internal)?;
        let prior = &input["speech"];
        if prior["operationId"] == speech["operationId"] && prior["model"] == speech["model"] {
            return Ok(());
        }
        if matches!(status.as_str(), "failed" | "cancelled") {
            if speech["model"].is_null() {
                return Ok(());
            }
            return Err(
                AppError::conflict("该节点的云端转写尚未完成扣费核对，请联系工作区所有者")
                    .with_reason(ErrorReason::Custom("team_transcription_uncertain".into()))
                    .into(),
            );
        }
        let mut err = AppError::conflict("该节点已有未完成的转写，请先恢复原任务")
            .with_reason(ErrorReason::Custom("team_transcription_pending".into()));
        if prior["model"].is_null() {
            err = err.with_details(
                [
                    "operationId",
                    "canvasId",
                    "canvasRevision",
                    "nodeId",
                    "resourceId",
                    "language",
                ]
                .iter()
                .map(|k| ((*k).to_owned(), prior[*k].clone()))
                .collect(),
            );
        }
        return Err(err.into());
    }
    Ok(())
}

async fn view(
    s: &AppState,
    m: &TeamMemberRow,
    task: TaskRow,
    expected: Option<&str>,
) -> ApiResult<Value> {
    let input: Value = serde_json::from_str(&task.input_json).map_err(AppError::internal)?;
    let speech = &input["speech"];
    let cloud = task.task_type == "team_transcription";
    if speech["teamId"] != m.team_id
        || speech["memberId"] != m.id
        || speech["canvasId"] != task.project_id
        || task.user_id != m.team_id
        || expected.is_some_and(|h| speech["requestHash"] != h)
    {
        return Err(changed().into());
    }
    let stale = !transcription::target(&s.db, speech)
        .await
        .is_ok_and(|(_, fingerprint)| speech["receipt"]["resourceFingerprint"] == fingerprint);
    let uncertain = cloud && matches!(task.error_code.as_str(), "SUBMISSION_UNKNOWN" | "INTERRUPTED");
    let mut result = json!({"taskId":task.id,"operationId":speech["operationId"],"canvasId":speech["canvasId"],
        "canvasRevision":speech["canvasRevision"],"nodeId":speech["nodeId"],"resourceId":speech["resourceId"],
        "status":task.status,"stage":task.stage,"progress":task.progress,"stale":stale,"uncertain":uncertain});
    if stale {
        result["error"] = json!("画布或素材已变化，原转写结果未写入")
    } else if uncertain {
        result["error"] = json!("云端转写结果尚未确认，请核对原任务")
    } else if task.status == "succeeded" {
        let output: Value = serde_json::from_str(&task.result_json).map_err(AppError::internal)?;
        if output["segments"].as_array().is_none_or(|items| items.is_empty()) {
            return Err(changed().into());
        }
        result["result"] =
            json!({"segments":output["segments"],"language":output["language"],"srt":output["srt"]});
    } else if task.status == "failed" {
        result["error"] = json!("转写未完成，请检查服务、音轨和素材权限")
    }
    Ok(ok(result))
}

pub(super) async fn local(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(canvas): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let m = member(&s, &h, true).await?;
    let mut speech = request(&m, &canvas, &body, false)?;
    let op = key(&body["operationId"])?;
    let hash = sha256_hex(&speech.to_string());
    if let Some(task) = previous(&s, &m, &canvas, op, false).await? {
        return view(&s, &m, task, Some(&hash)).await;
    }
    pending(&s, &m, &speech).await?;
    let service = transcription::local_config().map_err(AppError::bad_request)?;
    speech["receipt"] = transcription::probe(&s.db, &s.storage, &speech)
        .await
        .map_err(AppError::bad_request)?;
    speech["serviceFingerprint"] = json!(sha256_hex(&service));
    speech["requestHash"] = json!(hash);
    let input = repo::CreateTaskInput {
        project_id: canvas.clone(),
        client_operation_id: Some(operation(&m, op)),
        task_type: "team_local_transcription".into(),
        operation: "team_transcription".into(),
        provider: "local".into(),
        prompt: String::new(),
        model: String::new(),
        input_json: json!({"speech":speech}).to_string(),
    };
    let admitted = repo::admit_task(s.db.pool(), &m.team_id, input, &hash, Vec::new(), None).await;
    if admitted.is_err() {
        pending(&s, &m, &speech).await?;
    }
    let task = admitted?;
    s.worker.notify();
    view(&s, &m, task, Some(&hash)).await
}

async fn read(s: AppState, h: HeaderMap, path: (String, String), cloud: bool) -> ApiResult<Value> {
    let m = member(&s, &h, false).await?;
    let task = previous(&s, &m, &path.0, &path.1, cloud)
        .await?
        .ok_or_else(not_found)?;
    view(&s, &m, task, None).await
}

pub(super) async fn local_status(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(path): Path<(String, String)>,
) -> ApiResult<Value> {
    read(s, h, path, false).await
}
pub(super) async fn cloud_status(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(path): Path<(String, String)>,
) -> ApiResult<Value> {
    read(s, h, path, true).await
}

async fn pricing(s: &AppState, model: &str) -> Result<Value, ApiError> {
    let dir = SystemModels::directory(s);
    let catalog = routes_connection::cached_catalog(&dir)?.ok_or_else(changed)?;
    let raw = repo::get_system_setting(s.db.pool(), "team_transcription_model_catalog")
        .await?
        .ok_or_else(changed)?;
    let rates = Kind::Transcription.load(&s.db).await?;
    let saved: Value = serde_json::from_str(&raw).map_err(AppError::internal)?;
    let (connection, target) = routes_connection::current_fingerprints(&dir)?;
    if saved["connectionFingerprint"] != connection
        || saved["targetFingerprint"] != target
        || catalog["connectionFingerprint"] != connection
        || catalog["targetFingerprint"] != target
        || !transcription_models(&catalog).iter().any(|v| v["id"] == model)
        || !saved["models"]
            .as_array()
            .is_some_and(|items| items.iter().any(|v| v["id"] == model))
    {
        return Err(changed().into());
    }
    let price = rates["items"]
        .as_array()
        .and_then(|rows| rows.iter().find(|v| v["modelId"] == model))
        .and_then(|v| v["pointsPerMinute"].as_i64())
        .filter(|n| *n > 0)
        .ok_or_else(|| AppError::bad_request("请先配置该模型的转写费率"))?;
    Ok(
        json!({"pointsPerMinute":price,"rateRevision":revision(&rates["revision"])?,"configRevision":revision(&saved["revision"])?,
        "connectionFingerprint":connection,"targetFingerprint":target}),
    )
}

fn quoted(q: journal::Quote, hash: &str) -> ApiResult<Value> {
    if q.request_hash != hash || q.expires_at <= Utc::now().to_rfc3339() {
        return Err(changed().into());
    }
    let stored: Value = serde_json::from_str(&q.payload_json).map_err(AppError::internal)?;
    Ok(ok(stored["quote"].clone()))
}

pub(super) async fn quote(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(canvas): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let m = member(&s, &h, true).await?;
    let mut speech = request(&m, &canvas, &body, true)?;
    let hash = sha256_hex(&speech.to_string());
    let op = key(&body["operationId"])?;
    if let Some(q) = journal::quote(s.db.pool(), &m.team_id, &m.id, op).await? {
        return quoted(q, &hash);
    }
    pending(&s, &m, &speech).await?;
    let price = pricing(&s, string(&speech["model"])).await?;
    let receipt = transcription::probe(&s.db, &s.storage, &speech)
        .await
        .map_err(AppError::bad_request)?;
    let samples = revision(&receipt["samples"])?;
    let points = samples
        .checked_mul(revision(&price["pointsPerMinute"])?)
        .and_then(|n| n.checked_add(959999))
        .ok_or_else(changed)?
        / 960000;
    let id = Uuid::new_v4().to_string();
    let expires = (Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
    speech["receipt"] = receipt;
    speech["quoteId"] = json!(id);
    speech["hosted"] = json!(s.security.require_auth);
    speech["connectionFingerprint"] = price["connectionFingerprint"].clone();
    speech["targetFingerprint"] = price["targetFingerprint"].clone();
    let quote = json!({"quoteId":id,"operationId":op,"modelId":speech["model"],"durationMs":(samples+15)/16,
        "pointsPerMinute":price["pointsPerMinute"],"points":points,"expiresAt":expires});
    let q = journal::Quote {
        id,
        expires_at: expires,
        request_hash: hash.clone(),
        payload_json: json!({"speech":speech,"pricing":price,"quote":quote}).to_string(),
    };
    quoted(
        journal::add_quote(s.db.pool(), &m.team_id, &m.id, op, &q).await?,
        &hash,
    )
}

pub(super) async fn confirm(
    State(s): State<AppState>,
    h: HeaderMap,
    Path(canvas): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    let m = member(&s, &h, true).await?;
    let op = key(&body["operationId"])?;
    let quote_id = identifier(&body["quoteId"], 80)?;
    if body["canvasId"] != canvas {
        return Err(changed().into());
    }
    let hash = sha256_hex(&json!([m.team_id, m.id, canvas, op, quote_id]).to_string());
    if let Some(task) = previous(&s, &m, &canvas, op, true).await? {
        return view(&s, &m, task, Some(&hash)).await;
    }
    let q = journal::quote(s.db.pool(), &m.team_id, &m.id, op)
        .await?
        .ok_or_else(not_found)?;
    if q.id != quote_id || q.expires_at <= Utc::now().to_rfc3339() {
        return Err(changed().into());
    }
    let saved: Value = serde_json::from_str(&q.payload_json).map_err(AppError::internal)?;
    let mut speech = saved["speech"].clone();
    if speech["teamId"] != m.team_id
        || speech["memberId"] != m.id
        || speech["operationId"] != op
        || speech["canvasId"] != canvas
        || speech["quoteId"] != quote_id
        || speech["hosted"] != s.security.require_auth
    {
        return Err(changed().into());
    }
    pending(&s, &m, &speech).await?;
    if transcription::probe(&s.db, &s.storage, &speech)
        .await
        .map_err(|_| changed())?
        != speech["receipt"]
    {
        return Err(changed().into());
    }
    let p = pricing(&s, string(&speech["model"])).await?;
    if p != saved["pricing"] || q.expires_at <= Utc::now().to_rfc3339() {
        return Err(changed().into());
    }
    speech["requestHash"] = json!(hash);
    let sub = json!({"operationId":operation(&m,op),"requestHash":hash,"canvasId":canvas,"nodeId":speech["nodeId"],"canvasRevision":speech["canvasRevision"],
        "rateRevision":p["rateRevision"],"configRevision":p["configRevision"],"modelKey":speech["model"],"points":saved["quote"]["points"],
        "durationMs":saved["quote"]["durationMs"],"input":{"speech":speech}});
    let accepted = team_generation::submit_transcription(&s, &h, sub).await?;
    let task = previous(&s, &m, &canvas, op, true).await?.ok_or_else(changed)?;
    if accepted["charge"]["taskId"] != task.id {
        return Err(changed().into());
    }
    view(&s, &m, task, Some(&hash)).await
}
