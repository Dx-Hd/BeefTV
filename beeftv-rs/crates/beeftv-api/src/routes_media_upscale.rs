//! 个人画布超分使用官方账号的人民币预估，任务和目标绑定按确认号共同受理。
use crate::{
    ApiError, ApiResult, AppState, ok,
    routes_tasks::{self, TaskView, view},
};
use axum::{
    Json,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    routing::post,
};
use beeftv_core::{AppError, password::sha256_hex};
use beeftv_db::{
    models::ResourceRow,
    repo::{self, CreateTaskBindingInput, CreateTaskInput},
};
use beeftv_domain::pricing;
use beeftv_tasks::worker::team_media::{self, UPSCALE};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    resource_id: String,
    channel_id: String,
    mode: String,
    model: String,
    scale: f64,
    #[serde(default)]
    output_format: String,
    #[serde(default)]
    enhancement_strength: String,
    #[serde(default)]
    client_operation_id: Option<Value>,
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    node_id: String,
}

fn invalid() -> AppError {
    AppError::bad_request("请选择素材、官方算力和匹配的超分模式、格式及整数倍率")
}

struct Options {
    model: &'static str,
    scale: i64,
    format: String,
    kind: &'static str,
}

impl Request {
    fn options(&self) -> Result<Options, AppError> {
        if self.channel_id != "beeftv"
            || !(1..=128).contains(&self.resource_id.len())
            || !self
                .resource_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !matches!(self.enhancement_strength.as_str(), "" | "low")
            || !(1.0..=4.0).contains(&self.scale)
            || self.scale.fract() != 0.0
        {
            return Err(invalid());
        }
        let model = pricing::upscale_model_id(&self.model).ok_or_else(invalid)?;
        let scale = self.scale as i64;
        let entry = pricing::upscale_modes()
            .iter()
            .find(|row| {
                row["mode"] == self.mode
                    && row["models"]
                        .as_array()
                        .is_some_and(|values| values.iter().any(|n| n == &self.model))
                    && row["scales"]
                        .as_array()
                        .is_some_and(|values| values.iter().any(|n| n == scale))
            })
            .ok_or_else(invalid)?;
        let kind = entry["mediaType"].as_str().ok_or_else(invalid)?;
        let formats = entry["outputFormats"].as_array().ok_or_else(invalid)?;
        let format = if self.output_format.is_empty() {
            formats
                .first()
                .and_then(Value::as_str)
                .ok_or_else(invalid)?
                .to_owned()
        } else {
            if !formats.iter().any(|n| n == &self.output_format) {
                return Err(invalid());
            }
            self.output_format.clone()
        };
        Ok(Options {
            model,
            kind,
            format,
            scale,
        })
    }
}

async fn prepare(
    s: &AppState,
    req: &Request,
    spec: &Options,
    submit: bool,
) -> Result<(ResourceRow, Vec<u8>, Value), ApiError> {
    let mut resource = repo::get_resource(s.db.pool(), &s.workspace_id, &req.resource_id)
        .await?
        .filter(|r| r.status == "ready")
        .ok_or_else(|| AppError::not_found("素材不存在或未就绪"))?;
    if resource.kind != spec.kind {
        return Err(invalid().into());
    }
    let raw = team_media::source(&s.db, &s.storage, &resource).await?;
    let (data, info) =
        team_media::inspect_upscale(s.db.data_dir(), &resource, raw, spec.scale).await?;
    resource.width = i64::from(info.width);
    resource.height = i64::from(info.height);
    resource.duration_ms = info.duration_ms;
    let config = team_media::bind_upscale(s.db.data_dir(), spec.model, submit).await?;
    let mut input = json!({"mode":spec.kind,"config":config,
        "upscale":{"resourceId":req.resource_id,"sha256":hex::encode(Sha256::digest(&data)),
            "scale":spec.scale,"format":spec.format,"factor":spec.scale}});
    let references = if spec.kind == "image" {
        input["upscale"]["outputFormat"] = json!(spec.format);
        "referenceImages"
    } else {
        "referenceVideos"
    };
    input[references] = json!([{"storageKey":format!("resource:{}",resource.id),"mimeType":resource.mime_type,
        "width":resource.width,"height":resource.height,"durationMs":resource.duration_ms}]);
    Ok((resource, data, input))
}

type Body = Result<Json<Request>, JsonRejection>;

fn workflow_request(node: &Value, resource: &str) -> Result<(Request, Options), AppError> {
    let cfg = &node["config"];
    let (mode, model) = cfg["preset"]
        .as_str()
        .and_then(|v| v.split_once('|'))
        .ok_or_else(invalid)?;
    let request: Request = serde_json::from_value(
        json!({"resourceId":resource,"channelId":cfg["channelId"],"mode":mode,"model":model,
        "scale":cfg["scale"],"outputFormat":cfg["outputFormat"].as_str().unwrap_or_default()}),
    )
    .map_err(|_| invalid())?;
    let spec = request.options()?;
    if spec.kind != node["mediaType"] {
        return Err(invalid());
    }
    Ok((request, spec))
}

pub(crate) fn validate_workflow(node: &Value) -> Result<(), AppError> {
    workflow_request(node, "workflow-input").map(|_| ())
}

fn task_input(
    req: Request,
    spec: Options,
    op: String,
    mut input: Value,
    source: &str,
) -> CreateTaskInput {
    input["metadata"] =
        json!({"source":source,"operation":UPSCALE,"nodeId":req.node_id,"clientOperationId":op});
    CreateTaskInput {
        project_id: req.project_id,
        client_operation_id: Some(op),
        task_type: format!("canvas_{}", spec.kind),
        prompt: "AI 超分".to_owned(),
        operation: UPSCALE.to_owned(),
        provider: "beeftv".to_owned(),
        model: spec.model.to_owned(),
        input_json: input.to_string(),
    }
}

pub(crate) async fn workflow_task(
    s: &AppState,
    node: &Value,
    resource: &str,
    op: String,
) -> Result<CreateTaskInput, String> {
    let (mut req, spec) =
        workflow_request(node, resource).map_err(|e| e.public_message().to_string())?;
    req.node_id = node["id"].as_str().unwrap_or_default().to_owned();
    let (_, _, input) = prepare(s, &req, &spec, true)
        .await
        .map_err(|_| "工作流超分素材或官方算力不可用")?;
    Ok(task_input(req, spec, op, input, "canvas-workflow"))
}

async fn estimate(State(s): State<AppState>, body: Body) -> ApiResult<Value> {
    let Json(req) = body.map_err(|_| invalid())?;
    let spec = req.options()?;
    let (r, data, input) = prepare(&s, &req, &spec, false).await?;
    let reservation = team_media::estimate_upscale(s.db.data_dir(), &r, &data, &input).await?;
    Ok(ok(
        json!({"mediaType":r.kind,"reservation":reservation,"currency":"CNY","generationSubmitted":false,
        "cloudProcessing":true,"source":{"width":r.width,"height":r.height,"durationMs":r.duration_ms},
        "output":{"width":r.width*spec.scale,"height":r.height*spec.scale,"durationMs":r.duration_ms}}),
    ))
}

async fn target(
    s: &AppState,
    req: &Request,
    kind: &str,
    op: &str,
) -> Result<CreateTaskBindingInput, ApiError> {
    let canvas = repo::get_canvas_project(s.db.pool(), &s.workspace_id, &req.project_id)
        .await?
        .ok_or_else(|| AppError::not_found("目标画布不存在"))?;
    let changed = || AppError::conflict("超分输出节点已变化，请重新确认");
    let doc: Value = serde_json::from_str(&canvas.payload_json).map_err(|_| changed())?;
    let mut nodes = doc["nodes"]
        .as_array()
        .ok_or_else(changed)?
        .iter()
        .filter(|n| n["id"] == req.node_id);
    let node = nodes.next().ok_or_else(changed)?;
    let task = &node["metadata"]["taskId"];
    if nodes.next().is_some()
        || (!task.is_null() && task != "")
        || !team_media::upscale_target_matches(node, kind, op, &req.resource_id)
    {
        return Err(changed().into());
    }
    Ok(CreateTaskBindingInput {
        task_id: String::new(),
        canvas_project_id: canvas.id,
        node_id: req.node_id.clone(),
        target_type: "canvas_node".to_owned(),
        target_field: "result".to_owned(),
    })
}

async fn create(State(s): State<AppState>, body: Body) -> ApiResult<TaskView> {
    let Json(req) = body.map_err(|_| invalid())?;
    let spec = req.options()?;
    let op = routes_tasks::operation_id(req.client_operation_id.as_ref())?
        .ok_or_else(|| AppError::bad_request("缺少本次确认的操作 ID"))?;
    if [&req.node_id, &req.project_id]
        .iter()
        .any(|s| s.trim().is_empty() || s.len() > 256 || s.chars().any(char::is_control))
    {
        return Err(AppError::bad_request("请选择画布和超分输出节点").into());
    }
    let fingerprint = sha256_hex(
        &json!([
            UPSCALE,
            req.project_id,
            req.node_id,
            req.resource_id,
            req.mode,
            spec.kind,
            spec.model,
            spec.format,
            spec.scale
        ])
        .to_string(),
    );
    if let Some(row) = repo::task_by_operation(s.db.pool(), &s.workspace_id, &op).await? {
        if !team_media::is_personal_upscale(&row) || row.client_operation_hash != fingerprint {
            return Err(AppError::conflict("同一操作已用于其他生成内容，未重复提交").into());
        }
        return Ok(ok(view(row)));
    }
    let binding = target(&s, &req, spec.kind, &op).await?;
    let (_, _, input) = prepare(&s, &req, &spec, true).await?;
    let task = repo::admit_task(
        s.db.pool(),
        &s.workspace_id,
        task_input(req, spec, op, input, "canvas"),
        &fingerprint,
        vec![binding],
        None,
    )
    .await?;
    s.worker.notify();
    Ok(ok(view(task)))
}

async fn recover(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<TaskView> {
    let row = repo::get_task(s.db.pool(), &s.workspace_id, &id)
        .await?
        .ok_or_else(|| AppError::not_found("任务不存在"))?;
    if !team_media::is_personal_upscale(&row) {
        return Err(AppError::bad_request("请选择个人超分任务").into());
    }
    let task = match row.status.as_str() {
        "cancelled" => {
            return Err(AppError::conflict("原超分任务已取消，请核对任务详情和扣费状态").into());
        }
        "failed" => routes_tasks::resume(&s, &row, true).await?,
        "queued" | "running" => row,
        "succeeded" if row.disposition().0.phase == "ready" => row,
        _ => return Err(AppError::conflict("当前无法取回原结果，请核对任务详情").into()),
    };
    Ok(ok(view(task)))
}

pub(crate) fn routes() -> crate::ApiRoutes {
    crate::ApiRoutes::new()
        .route("/media-upscale/estimate", post(estimate))
        .route("/media-upscale/tasks", post(create))
        .route("/media-upscale/tasks/{id}/recover", post(recover))
        .layer(DefaultBodyLimit::max(1 << 20))
}
