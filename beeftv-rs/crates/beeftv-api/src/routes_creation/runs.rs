//! 创作提交使用账户已保存的渠道或已配对的官方模型，客户端不能在确认后替换凭据和地址。
use super::*;
use axum::{
    extract::MatchedPath,
    http::{HeaderMap, Method},
};
use beeftv_core::{AppError, model_config, password::sha256_hex};
use beeftv_db::repo_creation::{
    canvas_ops,
    runs::{self, Change},
    submissions::{self, Request},
};
use serde_json::json;

fn changed() -> DbError {
    DbError::Conflict("模型、渠道或执行配置已更新，请重新准备并确认".into())
}
fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("").trim()
}

fn resolve(s: &AppState, req: &mut Request) -> Result<String, DbError> {
    if !req.input.is_object() {
        return Err(DbError::Invalid("请提供创作输入".into()));
    }
    let raw = &req.input["config"];
    if !raw.is_null() && !raw.is_object() {
        return Err(DbError::Invalid("渠道参数格式无效".into()));
    }
    let mut config = json!({});
    for k in [
        "channelId",
        "channelModelKey",
        "model",
        "variantId",
        "apiFormat",
        "interfaceType",
        "credentialRef",
        "size",
        "quality",
        "transparentBackground",
        "count",
        "videoSeconds",
        "vquality",
        "videoGenerateAudio",
        "videoWatermark",
        "videoDraft",
        "videoReturnLastFrame",
        "videoArkPrivateAssetUpload",
        "systemPrompt",
        "maxTokens",
    ] {
        if let Some(value) = raw.get(k).filter(|v| !v.is_null()) {
            config[k] = value.clone()
        }
    }
    let dir = s.db.data_dir();
    let model = req
        .model
        .split_once("::")
        .map_or(req.model.as_str(), |(_, m)| m)
        .trim();
    let named = field(&config, "model");
    if model.is_empty() || (!named.is_empty() && named != model && named != req.model) {
        return Err(changed());
    }
    config["model"] = json!(model);
    let mode = field(&req.input, "mode");
    let declared = field(&config, "channelId");
    let channel_id = if declared.is_empty() {
        req.model.split_once("::").map(|(c, _)| c).unwrap_or("")
    } else {
        declared
    };
    if req
        .model
        .split_once("::")
        .is_some_and(|(source, _)| source != channel_id)
    {
        return Err(changed());
    }
    if config["credentialRef"] == "beeftv" || channel_id == "beeftv" {
        config["credentialRef"] = json!("beeftv");
        req.input["config"] = config;
        beeftv_tasks::worker::bind_managed_task(dir, &req.task_type, &req.model, &mut req.input)
            .map_err(|_| changed())?;
        return Ok(sha256_hex(
            &req.input["config"]["managedReceipt"].to_string(),
        ));
    }
    if !field(&config, "credentialRef").is_empty() {
        return Err(changed());
    }
    let saved = model_config::load(dir).map_err(|_| changed())?;
    let channels = saved.config["channels"].as_array().ok_or_else(changed)?;
    let mut selected = None;
    for channel in channels {
        let id = field(channel, "id");
        if id.is_empty()
            || channel["enabled"] == false
            || field(channel, "baseUrl").is_empty()
            || (!channel_id.is_empty() && id != channel_id)
        {
            continue;
        }
        let profile = channel["modelProfiles"]
            .as_array()
            .and_then(|p| p.iter().find(|v| field(v, "model") == model));
        if let Some(p) = profile
            && (p["enabled"] == false
                || (!field(p, "capability").is_empty() && p["capability"] != mode))
        {
            continue;
        }
        if !req.logical_model_id.is_empty() {
            if profile.is_none_or(|p| p["logicalModelId"] != req.logical_model_id) {
                continue;
            }
        } else if channel_id.is_empty() {
            continue;
        }
        if let Some(models) = channel["models"].as_array().filter(|m| !m.is_empty())
            && profile.is_none()
            && !models.iter().any(|v| v == model || v["model"] == model)
        {
            continue;
        }
        if selected.is_some() {
            return Err(changed());
        }
        selected = Some((channel, profile));
    }
    let (channel, profile) = selected.ok_or_else(changed)?;
    let requested = field(&config, "interfaceType");
    let protocol = profile
        .map(|v| field(v, "protocol"))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| field(channel, "interfaceType"));
    if !protocol.is_empty()
        && (!requested.is_empty() && requested != protocol
            || !field(&req.input, "pluginId").is_empty() && req.input["pluginId"] != protocol)
    {
        return Err(changed());
    }
    if let Some(v) = profile
        .and_then(|p| p.pointer("/capabilityConfig/text/references/maxImages"))
        .and_then(Value::as_u64)
        && req.input["referenceImages"]
            .as_array()
            .is_some_and(|imgs| imgs.len() as u64 > v)
    {
        return Err(DbError::Invalid(
            "当前文本渠道不支持本次参考图片数量".into(),
        ));
    }
    let id = field(channel, "id");
    config["channelId"] = json!(id);
    if !protocol.is_empty() {
        config["interfaceType"] = json!(protocol)
    }
    config["creationModelRevision"] = json!(saved.revision);
    req.input["config"] = config;
    Ok(sha256_hex(
        &json!([id, model, protocol, saved.revision]).to_string(),
    ))
}

async fn list_runs(State(s): State<AppState>) -> ApiResult<Value> {
    Ok(ok(runs::list(s.db.pool(), &s.workspace_id).await?))
}
async fn get_run(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(ok(runs::get(s.db.pool(), &s.workspace_id, &id).await?))
}
async fn snapshot(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(ok(
        canvas_ops::snapshot(s.db.pool(), &s.workspace_id, &id).await?
    ))
}

fn parse<T: serde::de::DeserializeOwned>(body: Value) -> Result<T, AppError> {
    serde_json::from_value(body).map_err(|_| AppError::bad_request("创作请求字段不完整或格式错误"))
}
fn trusted(headers: &HeaderMap) -> Result<(), AppError> {
    if headers.contains_key("x-beeftv-client")
        || headers.contains_key("x-beeftv-ui-session")
        || (headers.contains_key("x-desktop-token")
            && !headers.contains_key("x-beeftv-ui-bootstrap"))
    {
        return Err(AppError::forbidden("请通过当前账号的创作界面完成此操作"));
    }
    Ok(())
}
async fn create_run(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    trusted(&headers)?;
    Ok(ok(
        runs::create(s.db.pool(), &s.workspace_id, parse(body)?).await?
    ))
}

async fn dispatch(
    State(s): State<AppState>,
    Path(id): Path<String>,
    route: MatchedPath,
    headers: HeaderMap,
    method: Method,
    Json(body): Json<Value>,
) -> ApiResult<Value> {
    trusted(&headers)?;
    let pool = s.db.pool();
    let user = &s.workspace_id;
    let resolve = |req: &mut Request| resolve(&s, req);
    let action = if method == Method::PATCH {
        "save"
    } else {
        route.as_str().rsplit('/').next().unwrap_or("")
    };
    let change = match action {
        "save" => Change::Save(parse(body)?),
        "claim" => Change::Claim(parse(body)?),
        "heartbeat" => Change::Heartbeat(parse(body)?),
        "release" => Change::Release(parse(body)?),
        "proposal-approve" => Change::Approve(parse(body)?),
        "proposal-invalidate" => Change::Revoke(parse(body)?),
        "canvas" => Change::Canvas(parse(body)?),
        "canvas-commit" => return Ok(ok(canvas_ops::commit(pool, user, &id, parse(body)?).await?)),
        "prepare" => {
            return Ok(ok(submissions::prepare(
                pool,
                user,
                &id,
                parse(body)?,
                &resolve,
            )
            .await?));
        }
        "approve" => {
            return Ok(ok(submissions::approve(
                pool,
                user,
                &id,
                parse(body)?,
                &resolve,
            )
            .await?));
        }
        "execute" => {
            let task = submissions::execute(pool, user, &id, parse(body)?, &resolve).await?;
            s.worker.notify();
            return Ok(ok(json!(crate::routes_tasks::view(task))));
        }
        _ => return Err(AppError::bad_request("无效的创作动作").into()),
    };
    Ok(ok(runs::change(pool, user, &id, change).await?))
}
pub(super) fn routes() -> crate::ApiRoutes {
    let mut routes = crate::ApiRoutes::new()
        .route("/creation-runs", get(list_runs).post(create_run))
        .route("/creation-runs/{id}", get(get_run).patch(dispatch))
        .route("/creation-runs/{id}/canvas-snapshot", get(snapshot));
    for name in [
        "claim",
        "heartbeat",
        "release",
        "proposal-approve",
        "proposal-invalidate",
        "canvas",
        "canvas-commit",
        "submissions/prepare",
        "submissions/approve",
        "execute",
    ] {
        routes = routes.route(&format!("/creation-runs/{{id}}/{name}"), post(dispatch));
    }
    routes
}
