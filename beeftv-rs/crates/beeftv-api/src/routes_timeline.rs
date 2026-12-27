//! 时间线规划不创建任务。实际渲染只从资源标识取源，转写只使用个人连接。
use crate::{
    ApiError, ApiResult, AppState, ok, routes_connection,
    routes_tasks::{TaskView, operation_id, view},
};
use axum::{
    Json,
    extract::{DefaultBodyLimit, State},
    routing::post,
};
use beeftv_core::{AppError, password::sha256_hex, timeline};
use beeftv_db::repo::{self, CreateTaskInput};
use beeftv_domain::pricing::transcription_models;
use beeftv_tasks::worker::transcription;
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, AppError>;

fn field(body: &Value, key: &str) -> Result<String> {
    let v = match &body[key] {
        Value::Null => "",
        Value::String(v) => v.trim(),
        _ => return Err(AppError::bad_request("时间线请求字段类型不符")),
    };
    if v.chars().any(char::is_control) || v.len() > 240 {
        return Err(AppError::bad_request("时间线请求字段无效"));
    }
    Ok(v.to_owned())
}

pub(crate) fn keep(src: &Value, fields: &[&str]) -> Value {
    let mut out = json!({});
    for key in fields {
        if let Some(v) = src.get(*key) {
            out[*key] = v.clone()
        }
    }
    out
}
pub(crate) fn output(v: &Value) -> Value {
    keep(
        v,
        &["width", "height", "fps", "sampleRate", "burnSubtitles"],
    )
}
fn render_input(body: &Value, scope: &str) -> Result<Value> {
    if !body["sources"].is_null() {
        return Err(AppError::bad_request("导出请在片段中提供已保存的资源"));
    }
    let src = &body["timeline"];
    let mut timeline = keep(src, &["version", "durationMs"]);
    timeline["output"] = output(&src["output"]);
    let tracks = src["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| keep(t, &["id", "visible", "muted"]))
        .collect::<Vec<_>>();
    timeline["tracks"] = json!(tracks);
    let mut clips = vec![];
    for clip in src["clips"].as_array().into_iter().flatten() {
        let mut selected = keep(
            clip,
            &[
                "id",
                "trackId",
                "kind",
                "nodeId",
                "startMs",
                "durationMs",
                "sourceStartMs",
                "volume",
                "fadeInMs",
                "fadeOutMs",
            ],
        );
        if clip["kind"] == "subtitle" {
            selected["text"] = clip["text"].clone()
        }
        if !clip["directMedia"].is_null() {
            selected["directMedia"] = keep(
                &clip["directMedia"],
                &["id", "assetId", "kind", "storageKey"],
            )
        }
        clips.push(selected);
    }
    timeline["clips"] = json!(clips);
    let mut input =
        json!({"projectId":scope,"timeline":timeline,"options":output(&body["options"])});
    let plan = timeline::compile(&input).map_err(AppError::bad_request)?;
    input["renderSources"] = json!(timeline::render_sources(&plan).map_err(AppError::bad_request)?);
    Ok(input)
}
async fn plan(Json(body): Json<Value>) -> ApiResult<Value> {
    Ok(ok(timeline::compile(&body).map_err(AppError::bad_request)?))
}

async fn submit(
    s: &AppState,
    mut request: CreateTaskInput,
    mut input: Value,
) -> ApiResult<TaskView> {
    input.sort_all_objects();
    let fingerprint =
        sha256_hex(&json!([request.task_type, request.project_id, input]).to_string());
    if let Some(op) = &request.client_operation_id {
        if let Some(prior) = repo::task_by_operation(s.db.pool(), &s.workspace_id, op).await? {
            if prior.client_operation_hash != fingerprint || prior.task_type != request.task_type {
                return Err(AppError::conflict("操作号对应其他任务或输入已改变").into());
            }
            return Ok(ok(view(prior)));
        }
        input["metadata"] = json!({"clientOperationId":op});
    }
    if request.task_type == "timeline_transcription" {
        bind_speech(s, &mut input).await?;
    }
    request.input_json = input.to_string();
    let task = repo::admit_task(
        s.db.pool(),
        &s.workspace_id,
        request,
        &fingerprint,
        vec![],
        None,
    )
    .await?;
    s.worker.notify();
    Ok(ok(view(task)))
}

async fn bind_speech(s: &AppState, input: &mut Value) -> std::result::Result<(), ApiError> {
    let model = field(input, "model")?;
    let mut speech = json!({"workspaceId":s.workspace_id,"resourceId":input["resourceId"],
        "language":input["language"],"model":model});
    let (_, fingerprint) = transcription::target(&s.db, &speech)
        .await
        .map_err(AppError::bad_request)?;
    speech["resourceFingerprint"] = json!(fingerprint);
    if model.is_empty() {
        let service = transcription::local_config().map_err(AppError::bad_request)?;
        speech["serviceFingerprint"] = json!(sha256_hex(&service));
    } else {
        let dir = s.db.data_dir();
        let catalog = match routes_connection::cached_catalog(dir)? {
            Some(c) => c,
            None => routes_connection::refresh_catalog(dir).await?,
        };
        let (connection, target) = routes_connection::current_fingerprints(dir)?;
        if catalog["connectionFingerprint"] != connection
            || catalog["targetFingerprint"] != target
            || !transcription_models(&catalog)
                .iter()
                .any(|v| v["id"] == model)
        {
            return Err(AppError::conflict("当前个人连接未提供所选转写模型，请刷新后重试").into());
        }
        speech["connectionFingerprint"] = json!(connection);
        speech["targetFingerprint"] = json!(target);
    }
    input["speech"] = speech;
    Ok(())
}

pub(crate) async fn render(State(s): State<AppState>, Json(body): Json<Value>) -> ApiResult<TaskView> {
    let scope = field(&body, "projectId")?;
    let input = render_input(&body, &scope)?;
    let task = CreateTaskInput {
        project_id: scope,
        client_operation_id: operation_id(body.get("clientOperationId"))?,
        task_type: "timeline_render".into(),
        operation: "timeline_render".into(),
        provider: "local".into(),
        model: "ffmpeg".into(),
        prompt: "时间线渲染".into(),
        input_json: String::new(),
    };
    submit(&s, task, input).await
}
async fn transcribe(State(s): State<AppState>, Json(body): Json<Value>) -> ApiResult<TaskView> {
    let scope = field(&body, "projectId")?;
    let language = field(&body, "language")?;
    let model = field(&body, "model")?;
    let resource = field(&body, "resourceId")?;
    if language.len() > 32 || resource.is_empty() {
        return Err(AppError::bad_request("请检查转写语言和源文件").into());
    }
    let input = json!({"resourceId":resource,"model":model,"language":language});
    let task = CreateTaskInput {
        project_id: scope,
        client_operation_id: operation_id(body.get("clientOperationId"))?,
        task_type: "timeline_transcription".into(),
        operation: "timeline_transcription".into(),
        provider: if model.is_empty() { "local" } else { "beeftv" }.into(),
        model: if model.is_empty() {
            "whisper.cpp".into()
        } else {
            model
        },
        prompt: "字幕转写".into(),
        input_json: String::new(),
    };
    submit(&s, task, input).await
}
pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/timeline/render-plan", post(plan))
        .route("/timeline/renders", post(render))
        .route("/timeline/transcriptions", post(transcribe))
        .layer(DefaultBodyLimit::max(64 << 20))
}
