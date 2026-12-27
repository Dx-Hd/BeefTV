//! 只把实际挂载的 HTTP 操作放进规范。共享的字段说明也用于业务工具发现。
mod canvas;
mod pricing;
mod transport;
use super::Catalog;
use crate::{ApiError, AppState, access, security};
use axum::{
    Extension,
    body::Bytes,
    extract::State,
    http::{Method, header},
    response::{IntoResponse, Response},
};
use beeftv_core::AppError;
use beeftv_domain::pricing::Kind;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn parameters(path: &str) -> Vec<&str> {
    path.split('/')
        .filter_map(|p| p.strip_prefix('{')?.strip_suffix('}'))
        .map(|s| s.trim_start_matches('*'))
        .collect()
}

pub(crate) fn body_schema(method: &str, path: &str) -> Value {
    if let Some(body) = canvas::body(method, path) {
        return body;
    }
    let mut properties = json!({});
    let mut required = vec![];
    let fields: &[(&str, &str, bool)] = match (method, path) {
        ("PATCH", "/resources/storage-usage") => &[("canvasDocumentMB", "integer", true)],
        ("POST", "/agent-clients") => &[
            ("kind", "string", true),
            ("mode", "string", false),
            ("label", "string", false),
            ("approvalMode", "string", false),
        ],
        ("POST", "/beeftv/connection/topup/checkout") => &[
            ("paymentMethod", "string", true),
            ("amount", "integer", false),
            ("amountUsd", "string", false),
            ("tradeNo", "string", false),
        ],
        ("POST", "/beeftv/connection/topup/reconcile") => &[("tradeNo", "string", true)],
        ("POST", "/style-profiles") | ("PATCH", "/style-profiles/{id}") => &[
            ("profileJson", "string", true),
            ("expectedRevision", "integer", false),
        ],
        ("PATCH", "/style-profiles/{id}/favorite" | "/style-presets/{id}/favorite") => {
            &[("favorite", "boolean", true)]
        }
        ("PATCH", "/settings/prompt-templates/{operation}") => &[
            ("mode", "string", false),
            ("content", "string", false),
            ("hidden", "boolean", false),
            ("baseTemplateId", "string", false),
        ],
        ("POST", "/tasks") => &[
            ("type", "string", true),
            ("projectId", "string", false),
            ("operation", "string", false),
            ("clientOperationId", "string", false),
            ("model", "string", false),
            ("provider", "string", false),
            ("input", "object", false),
            ("prompt", "string", false),
        ],
        ("POST", "/projects") => &[
            ("name", "string", true),
            ("description", "string", false),
            ("type", "string", false),
            ("aspectRatio", "string", false),
        ],
        ("POST", "/canvas-projects") | ("PUT", "/canvas-projects/{id}") => &[
            ("document", "object", false),
            ("project", "object", false),
            ("expectedRevision", "integer", false),
        ],
        ("POST", "/ops/{op}") => &[("opId", "string", false), ("params", "object", false), ("projectionRevision","integer",false)],
        ("PUT", "/settings/ark-private-assets") => &[
            ("enabled", "boolean", true),
            ("region", "string", false),
            ("projectName", "string", false),
            ("accessKeyId", "string", false),
            ("accessKeySecret", "string", false),
        ],
        ("POST", "/team/art-critique/submit") => &[
            ("confirmed", "boolean", true),
            ("quote", "object", true),
            ("request", "object", true),
        ],
        _ => &[],
    };
    for (key, ty, mandatory) in fields {
        properties[*key] = json!({"type":ty});
        if *mandatory {
            required.push(*key);
        }
    }
    if path == "/resources/storage-usage" {
        properties["canvasDocumentMB"] = json!({"type":"integer","minimum":0,"maximum":512,"description":"单画布文档容量，单位为 MB。0 关闭文档容量限制。"});
    }
    let mut schema = json!({"type":"object","properties":properties,"additionalProperties":true});
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

pub(crate) fn summary(method: &str, path: &str) -> String {
    let action = match (method, path) {
        ("PATCH", "/canvas-projects/{id}" | "/team/canvases/{id}") => "按版本保存画布增量",
        ("POST", "/task-batches/{id}") => "受理已确认的普通画布批次",
        ("POST", "/task-batches/{id}/changes") => "等待批次任务变化",
        ("POST", "/task-batches/{id}/control") => "控制已确认的画布批次",
        ("POST", "/team/generation/batch/status") => "按画布读取成员任务和积分结算",
        ("GET", "/resources/{id}/thumbnail" | "/team/resources/{id}/thumbnail") => "读取图片缩略图或视频封面",
        ("POST", "/team/resources/{id}/playback-access") => "申请当前成员的短时播放授权",
        ("POST", "/canvas-workflow-runs/changes") => "等待工作流状态变化",
        ("GET", "/health/live") => "检查 HTTP 进程存活",
        ("GET", "/health/startup") => "检查服务启动状态",
        ("GET", "/health" | "/health/ready") => "检查存储、任务进程、数据库和迁移状态",
        ("GET", "/system/version") => "查看构建与数据库版本",
        ("GET", "/features") => "读取当前账号可用功能",
        ("POST", "/diagnostics/preview") => "预览脱敏诊断资料",
        ("POST", "/diagnostics/export") => "导出诊断压缩包",
        ("GET", "/user-data/snapshot") => "读取全部个人素材和画布文档",
        ("GET", "/resources/storage-usage") => "读取去重容量统计和单画布上限",
        ("PATCH", "/resources/storage-usage") => "设置单画布容量上限",
        ("GET", "/business/tools") => "列出客户端当前可用的业务工具",
        ("POST", "/agent-clients") => "登记外部客户端并一次性返回接入配置",
        ("DELETE", "/agent-clients/{id}") => "撤销客户端凭据",
        ("POST", "/beeftv/connection/topup/checkout") => "发起充值或重开指定订单",
        ("POST", "/beeftv/connection/topup/reconcile") => "核对原订单到账情况",
        ("GET", "/style-profiles") => "列出个人画风与内置画风使用记录",
        ("GET", "/settings/prompt-templates") => "读取提示词模板和个人偏好",
        ("POST", "/resources/{id}/ark-private-asset") => "按素材归属同步方舟私有资产",
        _ => return format!("{method} {path}"),
    };
    action.into()
}

fn binary(path: &str) -> Option<&'static str> {
    if path == "/diagnostics/export" || path.ends_with("/archive") || path.ends_with("/download") {
        return Some("application/zip");
    }
    if path.ends_with("/events") || path.ends_with("/text-events") {
        return Some("text/event-stream");
    }
    if matches!(path, "/resources/{id}/thumbnail" | "/team/resources/{id}/thumbnail") {
        return Some("image/jpeg");
    }
    if path == "/openapi.yaml" {
        return Some("application/yaml");
    }
    if path.ends_with("/file")
        || path.ends_with("/file/raw")
        || path.ends_with("/ark-source")
        || path.contains("/files/{*")
        || path.starts_with("/public/appearance/assets/")
    {
        return Some("application/octet-stream");
    }
    None
}

fn success(description: &str, data: Value) -> Value {
    json!({"description":description,"content":{"application/json":{"schema":{
        "type":"object","required":["code","data","msg"],
        "properties":{"code":{"type":"integer","enum":[0]},"data":data,"msg":{"type":"string"}}
    }}}})
}

fn failure(description: &str) -> Value {
    json!({"description":description,"content":{"application/json":{"schema":{"$ref":"#/components/schemas/Envelope"}}}})
}

fn operation(path: &str, method: &str, hosted: bool) -> Value {
    let raw = path.strip_prefix("/system-config").unwrap_or(path);
    let mut parameters = parameters(path)
        .iter()
        .map(|k| json!({"in":"path","name":k,"required":true,"schema":{"type":"string"}}))
        .collect::<Vec<_>>();
    parameters.extend(transport::parameters());
    parameters.extend(canvas::query(method, raw));
    if path.ends_with("/text-events") {
        parameters
            .push(json!({"in":"query","name":"after","schema":{"type":"integer","minimum":0}}));
    }
    if path.ends_with("/ark-source") {
        parameters
            .push(json!({"in":"query","name":"ticket","required":true,"schema":{"type":"string"}}));
    }
    let method_id = Method::from_bytes(method.as_bytes()).unwrap();
    let public = security::is_public_api_path(&method_id, path)
        || path == "/public/appearance/assets/{slot}";
    let security = if !hosted || public {
        json!([])
    } else if path.starts_with("/agent-clients") {
        json!([{"sessionCookie":[],"uiSession":[]},{"bearer":[],"uiSession":[]}])
    } else if path == "/business/tools" {
        json!([{"bearer":[],"clientId":[]}])
    } else if path == "/team/resources/{id}/file" && matches!(method, "GET" | "HEAD") {
        json!([{"bearer":[]},{"mediaCookie":[]}])
    } else if path.starts_with("/team/") && !path.starts_with("/team/account/") {
        json!([{"bearer":[]}])
    } else {
        json!([{"sessionCookie":[]},{"bearer":[]}])
    };
    let success = if method == "HEAD" {
        json!({"description":"响应头"})
    } else if let Some(content) = binary(path) {
        json!({"description":"原始响应","content":{(content):{"schema":{"type":"string","format":"binary"}}}})
    } else {
        json!({"$ref":"#/components/responses/Envelope"})
    };
    let mut entry = json!({"summary":summary(method,raw),"security":security,"parameters":parameters,
        "tags":[path.split('/').nth(1).unwrap_or("api")],
        "responses":{"200":success,"default":{"$ref":"#/components/responses/Failure"}}});
    if matches!(method, "POST" | "PATCH" | "PUT") {
        let (mime, body) = if path.contains("/chunks/") {
            (
                "application/octet-stream",
                json!({"type":"string","format":"binary"}),
            )
        } else if matches!(path, "/resources" | "/resources/upload" | "/team/resources") {
            (
                "multipart/form-data",
                json!({"type":"object","properties":{"file":{"type":"string","format":"binary"}}}),
            )
        } else {
            ("application/json", body_schema(method, raw))
        };
        entry["requestBody"] = json!({"content":{(mime):{"schema":body}}});
    }
    if let Some(kind) = raw.strip_prefix("/settings/").and_then(Kind::for_path) {
        pricing::describe(&mut entry, method, kind);
    } else if matches!(method, "HEAD" | "GET")
        && matches!(path, "/canvas-workflows" | "/team/canvas-workflows")
    {
        transport::workflows(&mut entry, method, path.starts_with("/team/"));
    } else if method == "DELETE" && path == "/resources/uploads/{id}" {
        transport::cancel_upload(&mut entry);
    }
    for response in entry["responses"].as_object_mut().unwrap().values_mut() {
        transport::response_headers(response);
    }
    entry
}

fn document(tree: &Catalog, hosted: bool) -> Value {
    let mut paths = json!({});
    for (template, methods) in &tree.paths {
        let mut register = |path: &str| {
            let open_path = path.replace("{*", "{");
            for method in methods {
                let key = method.to_ascii_lowercase();
                paths[&open_path][&key] = operation(path, method, hosted);
                if hosted && access::config_permission(path).is_some() {
                    let alias = format!("/system-config{open_path}");
                    paths[&alias][&key] = operation(&alias, method, hosted);
                }
            }
        };
        if template == crate::routes_pricing::RATE_PATH {
            for (name, _) in Kind::SETTINGS {
                register(&template.replace("{kind}", name));
            }
        } else {
            register(template);
        }
    }
    let mut doc = json!({"openapi":"3.0.3","info":{"title":"BeefTV Rust HTTP API","version":env!("CARGO_PKG_VERSION"),
        "description":"路由来自运行中的 Rust 服务。成功时业务 code 为 0。工作区账号、团队会话、管理员权限、短时票据及外部工具授权按路径分别校验。"},
        "servers":[{"url":"/api"}],"paths":paths,
        "components":{"securitySchemes":{
            "sessionCookie":{"type":"apiKey","in":"cookie","name":security::TEAM_SESSION_COOKIE},
            "mediaCookie":{"type":"apiKey","in":"cookie","name":crate::routes_team_media::playback_access::NAME},
            "bearer":{"type":"http","scheme":"bearer"},
            "uiSession":{"type":"apiKey","in":"header","name":"X-Beeftv-Ui-Session"},
            "clientId":{"type":"apiKey","in":"header","name":"X-Beeftv-Client"}},
        "schemas":{"Envelope":{"type":"object","properties":{"code":{"type":"integer"},"data":{},"msg":{"type":"string"},"reason":{"type":"string"}}}},
        "responses":{"Envelope":{"description":"业务结果","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Envelope"}}}},
        "Failure":{"description":"请求错误或服务不可用","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Envelope"}}}}}}});
    if tree.paths.contains_key(crate::routes_pricing::RATE_PATH) {
        pricing::add_schemas(&mut doc["components"]["schemas"]);
    }
    transport::register(&mut doc["components"]);
    doc
}

pub(crate) async fn yaml(
    State(state): State<AppState>,
    Extension(catalog): Extension<Arc<Catalog>>,
) -> Result<Response, ApiError> {
    if catalog.yaml.get().is_none() {
        let raw = serde_yaml_ng::to_string(&document(&catalog, state.security.require_auth))
            .map_err(AppError::internal)?;
        let _ = catalog.yaml.set(Bytes::from(raw));
    }
    Ok((
        [(header::CONTENT_TYPE, "application/yaml; charset=utf-8")],
        catalog.yaml.get().unwrap().clone(),
    )
        .into_response())
}
